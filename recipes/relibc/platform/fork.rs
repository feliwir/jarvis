//! `fork` for the pattern Unix programs use it for: fork, adjust files,
//! exec.
//!
//! Jarvis does not copy processes. `fork` instead works like `vfork`: the
//! child's branch runs in the parent, on the parent's stack, until it
//! calls `exec` or `_exit`. Its file descriptor changes go to a copy of
//! the descriptor table, so the parent's stays as it was. `exec` then
//! starts the program as a new process with that table, and `_exit`
//! records an already-ended child; either way the parent's stack and
//! registers as they were in `fork` come back, and `fork` returns the new
//! child's process id.
//!
//! What does not work is a child that keeps running the parent's code
//! after `fork`; programs that need that cannot run on Jarvis. Other
//! threads of the parent see the child's descriptor table while its branch
//! runs. Its changes of user and group ids are kept the same way (see
//! `ids`).

use alloc::vec::Vec;
use core::{
    arch::global_asm,
    cell::Cell,
    sync::atomic::{AtomicBool, Ordering},
};

use super::{fd, kernel};
use crate::{
    error::{Errno, Result},
    header::errno::{EAGAIN, ENOMEM},
    platform::types::{c_char, pid_t},
};

/// Registers that survive a call, and where `fork_save` returns to.
#[repr(C)]
struct Context {
    rbx: u64,
    rbp: u64,
    r12: u64,
    r13: u64,
    r14: u64,
    r15: u64,
    rsp: u64,
    rip: u64,
    /// Bytes of stack saved, from `rsp` up.
    length: u64,
}

global_asm!(
    "
    .globl __relibc_jarvis_fork_save
    .type __relibc_jarvis_fork_save, @function
// rdi: context, rsi: buffer, rdx: stack top, rcx: buffer capacity.
// Returns 0 having saved the caller's state and stack, u64::MAX if the
// stack does not fit, or later, through resume, a process id.
__relibc_jarvis_fork_save:
    mov [rdi], rbx
    mov [rdi + 8], rbp
    mov [rdi + 16], r12
    mov [rdi + 24], r13
    mov [rdi + 32], r14
    mov [rdi + 40], r15
    lea rax, [rsp + 8]
    mov [rdi + 48], rax
    mov r8, [rsp]
    mov [rdi + 56], r8
    mov r8, rdx
    sub r8, rax
    cmp r8, rcx
    ja 2f
    mov [rdi + 64], r8
    mov r9, rdi
    mov rdi, rsi
    mov rsi, rax
    mov rcx, r8
    rep movsb
    xor eax, eax
    ret
2:
    mov rax, -1
    ret
    .size __relibc_jarvis_fork_save, . - __relibc_jarvis_fork_save

    .globl __relibc_jarvis_fork_resume
    .type __relibc_jarvis_fork_resume, @function
// rdi: context, rsi: saved stack, rdx: process id. Puts the stack back,
// working from a stack of its own, and returns from fork_save with the id.
__relibc_jarvis_fork_resume:
    lea rsp, [rip + __relibc_jarvis_fork_stack_top]
    mov r9, rdi
    mov r10, rdx
    mov rdi, [r9 + 48]
    mov rcx, [r9 + 64]
    rep movsb
    mov rbx, [r9]
    mov rbp, [r9 + 8]
    mov r12, [r9 + 16]
    mov r13, [r9 + 24]
    mov r14, [r9 + 32]
    mov r15, [r9 + 40]
    mov rsp, [r9 + 48]
    mov rax, r10
    jmp qword ptr [r9 + 56]
    .size __relibc_jarvis_fork_resume, . - __relibc_jarvis_fork_resume

    .pushsection .bss
    .balign 16
    .space 4096
__relibc_jarvis_fork_stack_top:
    .popsection
    "
);

unsafe extern "C" {
    fn __relibc_jarvis_fork_save(
        context: *mut Context,
        buffer: *mut u8,
        top: usize,
        capacity: usize,
    ) -> u64;
    fn __relibc_jarvis_fork_resume(context: *const Context, stack: *const u8, pid: u64) -> !;
}

/// Where the main thread's stack ends: the kernel's, unless `crt0` moved
/// to a larger one.
static MAIN_STACK_TOP: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0x0000_7fff_ffff_f000);

pub fn set_main_stack_top(top: usize) {
    MAIN_STACK_TOP.store(top, Ordering::Relaxed);
}

static mut CONTEXT: Context = Context {
    rbx: 0,
    rbp: 0,
    r12: 0,
    r13: 0,
    r14: 0,
    r15: 0,
    rsp: 0,
    rip: 0,
    length: 0,
};
/// The saved stack, while a child's branch runs.
static mut STACK: Vec<u8> = Vec::new();
/// The parent's descriptor table and working directory, while the child's
/// copy stands in.
static mut PARENT: Option<(Vec<Option<fd::Fd>>, alloc::string::String)> = None;
static mut ENVIRON: *mut *mut c_char = core::ptr::null_mut();
static BUSY: AtomicBool = AtomicBool::new(false);

/// Whether this thread runs a child's branch.
#[thread_local]
static IN_CHILD: Cell<bool> = Cell::new(false);

pub fn in_child() -> bool {
    IN_CHILD.get()
}

/// The top of the calling thread's stack.
fn stack_top() -> usize {
    match unsafe { crate::ld_so::tcb::Tcb::current() } {
        Some(tcb) if !tcb.pthread.stack_base.is_null() => {
            tcb.pthread.stack_base as usize + tcb.pthread.stack_size
        }
        _ => MAIN_STACK_TOP.load(Ordering::Relaxed),
    }
}

pub fn fork() -> Result<pid_t> {
    if BUSY.swap(true, Ordering::Acquire) {
        return Err(Errno(EAGAIN));
    }
    let top = stack_top();
    let here = core::ptr::addr_of!(top) as usize;
    // The saved stack reaches from fork_save's caller to the top; a page
    // of slack covers the frames between here and there.
    let capacity = top.saturating_sub(here) + 4096;
    let mut buffer: Vec<u8> = Vec::new();
    if buffer.try_reserve_exact(capacity).is_err() {
        BUSY.store(false, Ordering::Release);
        return Err(Errno(ENOMEM));
    }
    // SAFETY: the buffer has `capacity` bytes; fork_save writes at most
    // that many and records how many.
    let result = unsafe {
        __relibc_jarvis_fork_save(
            core::ptr::addr_of_mut!(CONTEXT),
            buffer.as_mut_ptr(),
            top,
            capacity,
        )
    };
    match result {
        0 => {
            // The child's branch: a table of its own, of copies.
            unsafe {
                buffer.set_len(CONTEXT.length as usize);
                STACK = buffer;
                ENVIRON = crate::platform::environ;
            }
            let mut state = fd::STATE.lock();
            let copies: Vec<Option<fd::Fd>> = state
                .table
                .iter()
                .map(|slot| slot.as_ref().and_then(|entry| fd::duplicate_keeping(entry).ok()))
                .collect();
            let parent_table = core::mem::replace(&mut state.table, copies);
            let parent_cwd = state.cwd.clone();
            drop(state);
            unsafe { PARENT = Some((parent_table, parent_cwd)) };
            super::ids::fork_enter();
            IN_CHILD.set(true);
            Ok(0)
        }
        u64::MAX => {
            BUSY.store(false, Ordering::Release);
            Err(Errno(ENOMEM))
        }
        pid => {
            // Back in the parent, after the child's exec or exit. The stack
            // is as it was when saved, so `buffer` is live again and owns
            // the allocation; the copy in `STACK` must not free it too.
            unsafe { core::mem::forget(core::mem::take(&mut *core::ptr::addr_of_mut!(STACK))) };
            BUSY.store(false, Ordering::Release);
            Ok(pid as pid_t)
        }
    }
}

/// Ends the child's branch: the parent continues from `fork`, which
/// returns `pid`.
pub fn resume(pid: pid_t) -> ! {
    IN_CHILD.set(false);
    super::ids::fork_leave();
    let mut state = fd::STATE.lock();
    // SAFETY: set by `fork` for this branch, which only this thread runs.
    let (table, cwd) = unsafe { (*core::ptr::addr_of_mut!(PARENT)).take() }
        .expect("a child's branch has the parent's table");
    let copies = core::mem::replace(&mut state.table, table);
    state.cwd = cwd;
    drop(state);
    for entry in copies.into_iter().flatten() {
        super::share::forget(entry.cap);
        kernel::cap_delete(entry.cap);
    }
    unsafe {
        crate::platform::environ = ENVIRON;
        let stack = (*core::ptr::addr_of!(STACK)).as_ptr();
        __relibc_jarvis_fork_resume(core::ptr::addr_of!(CONTEXT), stack, pid as u64)
    }
}

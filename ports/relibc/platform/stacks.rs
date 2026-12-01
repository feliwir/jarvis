//! Memory of threads that have ended: their stacks and their thread
//! control blocks (with the thread-local storage).
//!
//! A thread uses both until its very last instruction, so it cannot unmap
//! them itself. It puts them on a list instead and has the kernel clear a
//! word once the thread is gone; any thread that starts or ends later
//! unmaps what belongs to threads whose word is clear.
//!
//! The control block also holds the thread's `pthread` record, which the
//! thread joining it reads after it is gone. So it is unmapped only once
//! relibc has released the record too (`dealloc_thread`): by the joining
//! thread, or by a detached thread itself before it ends. Either may come
//! first.

use alloc::{boxed::Box, vec::Vec};
use core::sync::atomic::{AtomicU32, Ordering};

use super::vm;
use crate::sync::Mutex;

struct Retired {
    /// Address and length of the stack, unless the program provided it.
    stack: Option<(u64, usize)>,
    /// Address and length of the thread control block's mapping.
    control: Option<(u64, usize)>,
    /// Whether relibc has released the control block.
    released: bool,
    /// 1 until the kernel clears it: the thread is gone.
    running: AtomicU32,
}

struct List {
    retired: Vec<Box<Retired>>,
    /// Control blocks released before their thread retired them.
    released_early: Vec<u64>,
}

static LIST: Mutex<List> = Mutex::new(List {
    retired: Vec::new(),
    released_early: Vec::new(),
});

/// Unmaps what threads that are gone no longer need.
pub fn reap() {
    let mut free = Vec::new();
    {
        let mut list = LIST.lock();
        let mut index = 0;
        while index < list.retired.len() {
            let thread = &mut list.retired[index];
            if thread.running.load(Ordering::Acquire) != 0 {
                index += 1;
                continue;
            }
            free.extend(thread.stack.take());
            if thread.released {
                free.extend(thread.control.take());
                list.retired.swap_remove(index);
            } else {
                index += 1;
            }
        }
    }
    for (address, size) in free {
        let _ = vm::unmap(address, size);
    }
}

/// Puts the calling thread's stack and control block on the list. Returns
/// the word for the kernel to clear when the thread is gone.
pub fn retire(stack: Option<(u64, usize)>, control: Option<(u64, usize)>) -> *const u32 {
    reap();
    let mut list = LIST.lock();
    let released = control.is_some_and(|(address, _)| {
        let early = list.released_early.iter().position(|&a| a == address);
        early.map(|index| list.released_early.swap_remove(index)).is_some()
    });
    let thread = Box::new(Retired {
        stack,
        control,
        released,
        running: AtomicU32::new(1),
    });
    let word = thread.running.as_ptr() as *const u32;
    list.retired.push(thread);
    word
}

/// relibc is done with the control block mapped at `address`.
pub fn release(address: u64) {
    {
        let mut list = LIST.lock();
        match list
            .retired
            .iter_mut()
            .find(|thread| thread.control.is_some_and(|(a, _)| a == address))
        {
            Some(thread) => thread.released = true,
            None => list.released_early.push(address),
        }
    }
    reap();
}

/// The mapping of the thread control block `tcb`: a page, the thread-local
/// storage, the block's own page.
pub fn control_block(tcb: &crate::ld_so::tcb::Tcb) -> (u64, usize) {
    let page = vm::PAGE;
    let start = tcb.tls_end as u64 - tcb.tls_len as u64 - page as u64;
    (start, page + tcb.tls_len + tcb.tcb_len)
}

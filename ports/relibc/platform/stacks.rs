//! Stacks of threads that have ended.
//!
//! A thread uses its stack until its very last instruction, so it cannot
//! unmap it itself. It puts the stack on a list instead and has the kernel
//! clear a word once the thread is gone; any thread that starts or ends
//! later unmaps the stacks whose word is clear.

use alloc::{boxed::Box, vec::Vec};
use core::sync::atomic::{AtomicU32, Ordering};

use super::vm;
use crate::sync::Mutex;

struct Retired {
    address: u64,
    size: usize,
    /// 1 until the kernel clears it: the thread is gone.
    running: AtomicU32,
}

static RETIRED: Mutex<Vec<Box<Retired>>> = Mutex::new(Vec::new());

/// Unmaps the stacks of threads that are gone.
pub fn reap() {
    let mut gone = Vec::new();
    {
        let mut retired = RETIRED.lock();
        let mut index = 0;
        while index < retired.len() {
            if retired[index].running.load(Ordering::Acquire) == 0 {
                gone.push(retired.swap_remove(index));
            } else {
                index += 1;
            }
        }
    }
    for stack in gone {
        let _ = vm::unmap(stack.address, stack.size);
    }
}

/// Puts the calling thread's stack on the list. Returns the word for the
/// kernel to clear when the thread is gone.
pub fn retire(address: u64, size: usize) -> *const u32 {
    reap();
    let stack = Box::new(Retired {
        address,
        size,
        running: AtomicU32::new(1),
    });
    let word = stack.running.as_ptr() as *const u32;
    RETIRED.lock().push(stack);
    word
}

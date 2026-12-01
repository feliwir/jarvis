//! The Jarvis microkernel.
//!
//! Built for a machine (`target_os = "none"`) it is the kernel. Built for
//! the development machine it is an empty program whose tests run the
//! kernel's logic on simulated memory (see `arch::host`).
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
// The host build leaves out the machine's side, and with it much that only
// that side uses.
#![cfg_attr(not(target_os = "none"), allow(dead_code, unused_imports))]

extern crate alloc;

mod arch;
#[cfg(target_os = "none")]
mod boot;
mod console;
mod mm;
mod sys;
mod time;

#[cfg(not(target_os = "none"))]
fn main() {}

#[cfg(target_os = "none")]
use machine::kmain;

/// The kernel's entry and self-checks on a machine.
#[cfg(target_os = "none")]
mod machine {
    use super::*;
    use alloc::boxed::Box;
    use alloc::vec::Vec;

    use arch::paging::AddressSpace;
    use arch::{BootInfo, MapFlags, PAGE_SIZE};

    /// Portable kernel entry, called by the architecture's boot code.
    pub(super) fn kmain(boot: &BootInfo) -> ! {
        kprintln!("Jarvis {} on {}", env!("CARGO_PKG_VERSION"), arch::NAME);
        mm::init(boot);
        kprintln!(
            "memory: {} MiB free in {} regions, {} KiB heap",
            mm::free_frames() as u64 * PAGE_SIZE / (1024 * 1024),
            boot.usable().len(),
            mm::heap_mapped_bytes() / 1024
        );
        self_check();

        boot::run(boot)
    }

    /// Checks memory management and trap handling on the real target, before
    /// anything depends on them.
    fn self_check() {
        memory_check();
        kprintln!("memory: frames, paging and heap ok");
        arch::self_check();
        kprintln!("traps: exception round trip ok");
    }

    fn memory_check() {
        let frames_before = mm::free_frames();
        let heap_before = mm::heap_free_bytes();

        // Frames: two allocations differ, and a freed frame is counted again.
        let a = mm::alloc_frame().expect("free frame");
        let b = mm::alloc_frame().expect("free frame");
        assert_ne!(a, b);
        assert_eq!(mm::free_frames(), frames_before - 2);
        mm::free_frame(b);

        // Paging: map a frame at a fresh address, see the same memory through
        // the new mapping and the direct map, then unmap it again. The address
        // is in the heap's reserved range, past the part the heap uses.
        let virt = arch::KERNEL_HEAP_BASE + 64 * mm::HEAP_SIZE;
        let space = AddressSpace::active();
        assert_eq!(space.translate(virt), None);
        // SAFETY: `a` is owned by this function and `virt` is otherwise unused.
        unsafe {
            space
                .map_page(virt, a, MapFlags::KERNEL_DATA)
                .expect("map test page");
            assert_eq!(
                space.map_page(virt, a, MapFlags::KERNEL_DATA),
                Err(arch::MapError::AlreadyMapped)
            );
            assert_eq!(space.translate(virt + 0x123), Some(a + 0x123));
            (virt as *mut u64).write_volatile(0x6a61_7276_6973);
            assert_eq!(
                mm::phys_to_virt(a).cast::<u64>().read_volatile(),
                0x6a61_7276_6973
            );
            assert_eq!(space.unmap_page(virt), Some(a));
        }
        assert_eq!(space.translate(virt), None);
        mm::free_frame(a);

        // Heap: allocations hold their contents and everything is returned.
        {
            let boxed = Box::new(0x5eed_u64);
            let mut numbers: Vec<u64> = (0..1000).collect();
            numbers.extend(1000..5000);
            assert_eq!(*boxed, 0x5eed);
            assert_eq!(numbers.iter().sum::<u64>(), 4999 * 5000 / 2);
            assert!(mm::heap_free_bytes() < heap_before);
        }
        assert_eq!(mm::heap_free_bytes(), heap_before);
        // The heap grows when a request does not fit, and keeps what it got.
        {
            let mapped_before = mm::heap_mapped_bytes();
            let mut large: Vec<u8> = Vec::new();
            large
                .try_reserve_exact(heap_before + 1)
                .expect("the heap grows");
            large.push(1);
            assert!(mm::heap_mapped_bytes() > mapped_before);
        }
        assert!(mm::heap_free_bytes() > heap_before);
    }

    #[panic_handler]
    fn panic(info: &core::panic::PanicInfo) -> ! {
        kprintln!("KERNEL PANIC: {info}");
        arch::shutdown(false)
    }
}

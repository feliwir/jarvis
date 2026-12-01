//! The ELF parser on arbitrary bytes: the kernel runs it on program images
//! any process may hand it, so it must refuse what it cannot use without
//! panicking, and what it accepts must be what the loader relies on.
#![no_main]

use jarvis_kcore::elf::{Elf, MACHINE_X86_64};
use libfuzzer_sys::fuzz_target;

fn check(image: &[u8]) {
    let Ok(elf) = Elf::parse(image, MACHINE_X86_64) else {
        return;
    };
    let _ = elf.entry();
    let within = image.as_ptr_range();
    for segment in elf.segments().flatten() {
        // The loader adds these and copies `data` into `size` bytes.
        assert!(segment.address.checked_add(segment.size).is_some());
        assert!(segment.data.len() as u64 <= segment.size);
        let data = segment.data.as_ptr_range();
        assert!(segment.data.is_empty() || (within.start <= data.start && data.end <= within.end));
    }
}

fuzz_target!(|image: &[u8]| {
    check(image);
    // Guessing the fixed parts of the header takes the fuzzer forever, and
    // what is worth its time lies behind them: the same bytes again as an
    // x86_64 executable with program headers of the right size.
    if image.len() >= 64 {
        let mut image = image.to_vec();
        image[..6].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1]);
        image[16..18].copy_from_slice(&2u16.to_le_bytes());
        image[18..20].copy_from_slice(&MACHINE_X86_64.to_le_bytes());
        image[54..56].copy_from_slice(&56u16.to_le_bytes());
        check(&image);
    }
});

//! Proofs, checked with Kani (`cargo kani -p jarvis-abi`), that what the
//! kernel and programs pack into system-call registers comes out again as
//! it went in, for every value there is, and that nothing that was not
//! packed is taken for a capability or a right.

use crate::syscall::{
    MESSAGE_DATA_MAX, pack_message, pack_received, pack_transfer, unpack_message, unpack_received,
    unpack_transfer,
};
use crate::{CapId, Rights};

fn any_cap() -> CapId {
    CapId {
        index: kani::any(),
        generation: kani::any(),
    }
}

/// A handle that can be put in a message. The one whose bits are all ones
/// stands for "no capability" there; the capability store never hands it
/// out, as it holds fewer than 65535 capabilities.
fn any_sendable_cap() -> CapId {
    let cap = any_cap();
    kani::assume(cap.to_raw() != u32::MAX as u64);
    cap
}

fn any_rights() -> Rights {
    let bits: u32 = kani::any();
    kani::assume(bits & !Rights::ALL.bits() == 0);
    Rights::from_bits_truncate(bits)
}

#[kani::proof]
fn handles_round_trip() {
    let cap = any_cap();
    assert_eq!(CapId::from_raw(cap.to_raw()), Some(cap));
    // And whatever is taken for a handle is exactly that handle.
    let raw: u64 = kani::any();
    if let Some(cap) = CapId::from_raw(raw) {
        assert_eq!(cap.to_raw(), raw);
    }
}

#[kani::proof]
fn rights_never_exceed_all() {
    let rights = Rights::from_bits_truncate(kani::any());
    assert!(Rights::ALL.contains(rights));
    let other = Rights::from_bits_truncate(kani::any());
    // Containment is what attenuation checks rest on.
    assert_eq!(rights.contains(other), other.bits() & !rights.bits() == 0);
    assert!(rights.union(other).contains(rights));
}

#[kani::proof]
fn transfers_round_trip() {
    let (cap, rights) = (any_cap(), any_rights());
    assert_eq!(
        unpack_transfer(pack_transfer(cap, rights)),
        Some((cap, rights))
    );
    // No bit pattern is taken for rights that do not exist.
    if let Some((_, rights)) = unpack_transfer(kani::any()) {
        assert!(Rights::ALL.contains(rights));
    }
}

#[kani::proof]
fn messages_round_trip() {
    let transfer = if kani::any() {
        Some((any_sendable_cap(), any_rights()))
    } else {
        None
    };
    let length: usize = kani::any();
    match pack_message(transfer, length) {
        Some(raw) => {
            assert!(length <= MESSAGE_DATA_MAX);
            assert_eq!(unpack_message(raw), Some((transfer, length)));
        }
        None => assert!(length > MESSAGE_DATA_MAX),
    }
}

/// Whatever a program puts in the register, the kernel reads at most a
/// message buffer's worth of data and only rights that exist.
#[kani::proof]
fn any_message_description_is_safe() {
    if let Some((transfer, length)) = unpack_message(kani::any()) {
        assert!(length <= MESSAGE_DATA_MAX);
        if let Some((_, rights)) = transfer {
            assert!(Rights::ALL.contains(rights));
        }
    }
}

#[kani::proof]
fn received_descriptions_round_trip() {
    let cap = if kani::any() {
        Some(any_sendable_cap())
    } else {
        None
    };
    let flags: u16 = kani::any();
    let length: usize = kani::any();
    kani::assume(length <= u16::MAX as usize);
    assert_eq!(
        unpack_received(pack_received(cap, flags, length)),
        (cap, flags, length)
    );
}

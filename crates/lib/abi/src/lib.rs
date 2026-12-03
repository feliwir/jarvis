//! Types shared between the kernel and userspace.
//!
//! Everything here is plain data with a stable layout: it crosses the
//! kernel/user boundary and, for [`AuditEvent`], is what the AI daemon reads.
#![no_std]

/// Identifies a process (an address space, a set of capabilities, and
/// threads). Task 0 is the kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct TaskId(pub u32);

/// Identifies a kernel object. Never handed to userspace as authority: tasks
/// name objects only through capabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct ObjectId(pub u64);

impl ObjectId {
    /// Placeholder where an event concerns no particular object.
    pub const NONE: Self = Self(u64::MAX);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ObjectKind {
    /// IPC rendezvous point.
    Endpoint = 0,
    /// A range of physical frames.
    Memory = 1,
    Task = 2,
    /// The kernel's audit log. Holding this with [`Rights::OBSERVE`] is what
    /// makes a task "the AI daemon"; nothing else is special about it.
    AuditStream = 3,
    /// The kernel's debug console.
    Console = 4,
    /// A hardware interrupt line.
    Irq = 5,
    /// A range of I/O ports.
    IoPorts = 6,
    /// Authority to create interrupt capabilities for single lines.
    IrqControl = 7,
    /// A word of bits for waking a waiter without a message.
    Notification = 8,
    /// A saved call, answered once.
    Reply = 9,
    /// Authority over devices: map their registers, and learn where memory
    /// is so they can reach it directly (DMA).
    DeviceAuthority = 10,
    /// The system's wall-clock time. Holding it with [`Rights::WRITE`] is
    /// the right to set that time.
    Clock = 11,
}

pub mod boot;
pub mod elf;
pub mod info;
pub mod syscall;

#[cfg(kani)]
mod proofs;

/// What a capability lets its holder do.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct Rights(u32);

impl Rights {
    pub const NONE: Self = Self(0);
    pub const READ: Self = Self(1 << 0);
    pub const WRITE: Self = Self(1 << 1);
    pub const SEND: Self = Self(1 << 2);
    pub const RECV: Self = Self(1 << 3);
    /// May derive (attenuated) copies of this capability.
    pub const GRANT: Self = Self(1 << 4);
    /// May read audit events about the object.
    pub const OBSERVE: Self = Self(1 << 5);
    pub const ALL: Self = Self((1 << 6) - 1);

    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Unknown bits are dropped, so rights from userspace are safe to parse.
    pub const fn from_bits_truncate(bits: u32) -> Self {
        Self(bits & Self::ALL.0)
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl core::ops::BitOr for Rights {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}

impl core::fmt::Debug for Rights {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        use core::fmt::Write as _;
        const NAMES: [(Rights, char); 6] = [
            (Rights::READ, 'r'),
            (Rights::WRITE, 'w'),
            (Rights::SEND, 's'),
            (Rights::RECV, 'v'),
            (Rights::GRANT, 'g'),
            (Rights::OBSERVE, 'o'),
        ];
        for (right, c) in NAMES {
            f.write_char(if self.contains(right) { c } else { '-' })?;
        }
        Ok(())
    }
}

/// An unforgeable reference to a kernel object plus the rights held on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capability {
    pub object: ObjectId,
    pub kind: ObjectKind,
    pub rights: Rights,
    /// Chosen by whoever derived the capability; delivered to the receiver on
    /// IPC so a server can tell its clients apart.
    pub badge: u64,
}

/// A task's handle to a slot in its own capability space. Meaningless in any
/// other task. The generation makes handles to freed slots fail instead of
/// silently naming whatever reused the slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapId {
    pub index: u16,
    pub generation: u16,
}

impl CapId {
    /// The handle as it travels in a system-call register.
    pub const fn to_raw(self) -> u64 {
        self.index as u64 | (self.generation as u64) << 16
    }

    /// `None` if `raw` is not a handle, which includes [`syscall::NO_CAP`].
    pub const fn from_raw(raw: u64) -> Option<Self> {
        if raw > u32::MAX as u64 {
            return None;
        }
        Some(Self {
            index: raw as u16,
            generation: (raw >> 16) as u16,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum AuditKind {
    TaskSpawn = 0,
    TaskExit = 1,
    IpcSend = 2,
    IpcRecv = 3,
    CapDerive = 4,
    CapRevoke = 5,
    /// A capability check failed. `detail` holds the rights that were asked for.
    CapDenied = 6,
    /// The kernel stopped a task that misbehaved. `detail` is the
    /// architecture's fault number.
    TaskFault = 7,
    /// Memory a task could write became executable (with `PROTECT`):
    /// it made code at run time, as a dynamic linker or a compiler does.
    /// `detail` is the address.
    CodeMade = 8,
}

impl AuditKind {
    const ALL: [Self; 9] = [
        Self::TaskSpawn,
        Self::TaskExit,
        Self::IpcSend,
        Self::IpcRecv,
        Self::CapDerive,
        Self::CapRevoke,
        Self::CapDenied,
        Self::TaskFault,
        Self::CodeMade,
    ];

    /// How many kinds there are: their numbers are below it.
    pub const COUNT: usize = Self::ALL.len();

    /// The kind with this number, as the kernel reports it.
    pub fn from_raw(raw: u64) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| *kind as u64 == raw)
    }
}

/// One record in the kernel audit stream.
///
/// The kernel emits these itself on every security-relevant operation, so a
/// task cannot opt out of being observed and cannot forge another's record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuditEvent {
    /// Strictly increasing. A gap means the reader fell behind and events
    /// were overwritten.
    pub seq: u64,
    pub subject: TaskId,
    pub kind: AuditKind,
    pub object: ObjectId,
    /// Meaning depends on `kind`.
    pub detail: u64,
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::format;

    #[test]
    fn rights_containment() {
        let rw = Rights::READ | Rights::WRITE;
        assert!(rw.contains(Rights::READ));
        assert!(!rw.contains(Rights::READ | Rights::GRANT));
        assert!(rw.contains(Rights::NONE));
    }

    #[test]
    fn unknown_bits_are_dropped() {
        assert_eq!(Rights::from_bits_truncate(u32::MAX), Rights::ALL);
    }

    #[test]
    fn cap_id_round_trips_through_a_register() {
        let id = CapId {
            index: 0xbeef,
            generation: 0x1234,
        };
        assert_eq!(CapId::from_raw(id.to_raw()), Some(id));
        assert_eq!(CapId::from_raw(syscall::NO_CAP), None);
        assert_eq!(CapId::from_raw(1 << 32), None);
    }

    #[test]
    fn audit_kinds_round_trip() {
        for kind in AuditKind::ALL {
            assert_eq!(AuditKind::from_raw(kind as u64), Some(kind));
        }
        assert_eq!(AuditKind::from_raw(99), None);
    }

    #[test]
    fn rights_debug() {
        assert_eq!(format!("{:?}", Rights::READ | Rights::GRANT), "r---g-");
    }
}

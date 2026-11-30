//! The kernel audit stream: the AI daemon's view of the system.

use jarvis_abi::{AuditEvent, AuditKind, ObjectId, TaskId};

/// Bounded ring of audit events.
///
/// Recording never blocks and never fails: when the reader falls behind, the
/// oldest events are overwritten. The reader sees that as a gap in
/// [`AuditEvent::seq`], so a slow or dead AI daemon can neither stall the
/// kernel nor miss events without knowing.
pub struct AuditRing<const N: usize> {
    events: [Option<AuditEvent>; N],
    /// Sequence number of the next event to record.
    next_seq: u64,
    /// Sequence number of the next event to hand to the reader.
    read_seq: u64,
}

impl<const N: usize> Default for AuditRing<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> AuditRing<N> {
    pub const fn new() -> Self {
        assert!(N > 0);
        Self {
            events: [None; N],
            next_seq: 0,
            read_seq: 0,
        }
    }

    pub fn record(&mut self, subject: TaskId, kind: AuditKind, object: ObjectId, detail: u64) {
        let seq = self.next_seq;
        self.events[(seq % N as u64) as usize] = Some(AuditEvent {
            seq,
            subject,
            kind,
            object,
            detail,
        });
        self.next_seq += 1;
        // Skip the reader past anything just overwritten.
        self.read_seq = self.read_seq.max(self.next_seq.saturating_sub(N as u64));
    }

    /// Takes the oldest unread event.
    pub fn pop(&mut self) -> Option<AuditEvent> {
        if self.read_seq == self.next_seq {
            return None;
        }
        let event = self.events[(self.read_seq % N as u64) as usize];
        self.read_seq += 1;
        event
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(ring: &mut AuditRing<4>, n: u64) {
        ring.record(TaskId(1), AuditKind::IpcSend, ObjectId(n), n);
    }

    #[test]
    fn fifo_order() {
        let mut ring = AuditRing::<4>::new();
        for n in 0..3 {
            record(&mut ring, n);
        }
        for n in 0..3 {
            let e = ring.pop().unwrap();
            assert_eq!((e.seq, e.detail), (n, n));
        }
        assert_eq!(ring.pop(), None);
    }

    #[test]
    fn overflow_drops_oldest_and_leaves_a_seq_gap() {
        let mut ring = AuditRing::<4>::new();
        record(&mut ring, 0);
        assert_eq!(ring.pop().unwrap().seq, 0);
        for n in 1..=6 {
            record(&mut ring, n);
        }
        // 1 and 2 were overwritten; the reader jumps from 0 to 3.
        let seqs: [u64; 4] = core::array::from_fn(|_| ring.pop().unwrap().seq);
        assert_eq!(seqs, [3, 4, 5, 6]);
        assert_eq!(ring.pop(), None);
    }

    #[test]
    fn interleaved_read_write_wraps() {
        let mut ring = AuditRing::<4>::new();
        for n in 0..20 {
            record(&mut ring, n);
            assert_eq!(ring.pop().unwrap().seq, n);
        }
        assert_eq!(ring.pop(), None);
    }
}

//! The kernel audit stream: the AI daemon's view of the system.

use alloc::vec;
use alloc::vec::Vec;

use jarvis_abi::{AuditEvent, AuditKind, ObjectId, TaskId};

/// Bounded ring of audit events.
///
/// Recording never blocks and never fails: when the reader falls behind, the
/// oldest events are overwritten. The reader sees that as a gap in
/// [`AuditEvent::seq`], so a slow or dead AI daemon can neither stall the
/// kernel nor miss events without knowing.
pub struct AuditRing {
    events: Vec<Option<AuditEvent>>,
    /// Sequence number of the next event to record.
    next_seq: u64,
    /// Sequence number of the next event to hand to the reader.
    read_seq: u64,
}

impl AuditRing {
    /// A ring holding the last `capacity` events.
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self {
            events: vec![None; capacity],
            next_seq: 0,
            read_seq: 0,
        }
    }

    fn slot(&self, seq: u64) -> usize {
        (seq % self.events.len() as u64) as usize
    }

    pub fn record(&mut self, subject: TaskId, kind: AuditKind, object: ObjectId, detail: u64) {
        let seq = self.next_seq;
        let slot = self.slot(seq);
        self.events[slot] = Some(AuditEvent {
            seq,
            subject,
            kind,
            object,
            detail,
        });
        self.next_seq += 1;
        // Skip the reader past anything just overwritten.
        let oldest = self.next_seq.saturating_sub(self.events.len() as u64);
        self.read_seq = self.read_seq.max(oldest);
    }

    /// Takes the oldest unread event.
    pub fn pop(&mut self) -> Option<AuditEvent> {
        if self.read_seq == self.next_seq {
            return None;
        }
        let event = self.events[self.slot(self.read_seq)];
        self.read_seq += 1;
        event
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(ring: &mut AuditRing, n: u64) {
        ring.record(TaskId(1), AuditKind::IpcSend, ObjectId(n), n);
    }

    #[test]
    fn fifo_order() {
        let mut ring = AuditRing::new(4);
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
        let mut ring = AuditRing::new(4);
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
        let mut ring = AuditRing::new(4);
        for n in 0..20 {
            record(&mut ring, n);
            assert_eq!(ring.pop().unwrap().seq, n);
        }
        assert_eq!(ring.pop(), None);
    }
}

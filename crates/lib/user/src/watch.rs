//! Watchers of one file, for servers that answer `jarvis_proto::file::WATCH`.
//!
//! A watcher is a notification capability and the events it waits for. It
//! is signalled once, when one of them becomes ready, and then let go.
//! Clients ask again after each wake-up, so a server only has to call
//! [`Watchers::ready`] whenever a file's state may have changed.

use crate::{CapId, cap_delete, signal};

/// Most watchers one file keeps; the oldest goes first. Watchers a client
/// stopped caring about are only let go when they fire or are pushed out.
const MAX: usize = 16;

pub struct Watchers {
    list: [Option<(u64, CapId)>; MAX],
}

impl Default for Watchers {
    fn default() -> Self {
        Self::new()
    }
}

impl Watchers {
    pub const fn new() -> Self {
        Self { list: [None; MAX] }
    }

    /// A `WATCH` for `events` with `notification`, on a file for which
    /// `ready` events are ready now. Returns what to answer: the ready
    /// events among those asked for. Keeps the notification only if none
    /// is ready; otherwise lets go of it.
    pub fn watch(&mut self, events: u64, notification: CapId, ready: u64) -> u64 {
        let now = events & ready;
        if now != 0 || events == 0 {
            let _ = cap_delete(notification);
            return now;
        }
        let slot = match self.list.iter().position(Option::is_none) {
            Some(free) => free,
            None => {
                // Full: the oldest goes.
                if let Some((_, old)) = self.list[0].take() {
                    let _ = cap_delete(old);
                }
                self.list.rotate_left(1);
                MAX - 1
            }
        };
        self.list[slot] = Some((events, notification));
        0
    }

    /// The file's state changed: `ready` events are ready. Signals and
    /// lets go of every watcher waiting for one of them.
    pub fn ready(&mut self, ready: u64) {
        for slot in &mut self.list {
            if let Some((events, notification)) = *slot
                && events & ready != 0
            {
                let _ = signal(notification);
                let _ = cap_delete(notification);
                *slot = None;
            }
        }
    }

    /// The file is closed: signals every watcher, so the waiters look
    /// again (and find the file gone), and lets go of them.
    pub fn close(&mut self) {
        self.ready(u64::MAX);
    }
}

impl Drop for Watchers {
    fn drop(&mut self) {
        for (_, notification) in self.list.iter_mut().filter_map(Option::take) {
            let _ = cap_delete(notification);
        }
    }
}

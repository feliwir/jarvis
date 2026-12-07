//! The byte-range locks of [`LOCK`](crate::file::LOCK) and
//! [`TEST_LOCK`](crate::file::TEST_LOCK), as a file server keeps them:
//! POSIX record locks, a process's, taken through an open file and given
//! back when it closes.

use alloc::vec::Vec;

use crate::file::{Error, READ_LOCK, UNLOCK, WRITE_LOCK};

/// One lock held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lock {
    /// The file (the server's own number for it).
    pub file: u64,
    /// The process that holds it.
    pub owner: u64,
    /// The open file it was taken through (its badge).
    pub handle: u64,
    pub start: u64,
    /// One past its last byte; `u64::MAX` for to the end and past it.
    pub end: u64,
    pub write: bool,
}

/// A request's words: `[kind | owner << 8, start, length]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asked {
    pub kind: u64,
    pub owner: u64,
    pub start: u64,
    pub end: u64,
}

impl Asked {
    pub fn from_words(a: u64, start: u64, length: u64) -> Result<Self, Error> {
        let kind = a & 0xff;
        if kind > WRITE_LOCK {
            return Err(Error::BadRequest);
        }
        let end = if length == 0 {
            u64::MAX
        } else {
            start.checked_add(length).ok_or(Error::BadRequest)?
        };
        Ok(Asked {
            kind,
            owner: a >> 8,
            start,
            end,
        })
    }
}

/// The words of an answer to [`TEST_LOCK`](crate::file::TEST_LOCK).
pub fn answer(lock: Option<Lock>) -> [u64; 3] {
    match lock {
        None => [UNLOCK, 0, 0],
        Some(lock) => [
            if lock.write { WRITE_LOCK } else { READ_LOCK } | lock.owner << 8,
            lock.start,
            if lock.end == u64::MAX {
                0
            } else {
                lock.end - lock.start
            },
        ],
    }
}

/// Every lock a server holds for its clients.
#[derive(Default)]
pub struct Locks {
    held: Vec<Lock>,
}

impl Locks {
    pub const fn new() -> Self {
        Locks { held: Vec::new() }
    }

    /// The first lock of another owner in the way of `asked` on `file`.
    pub fn test(&self, file: u64, asked: &Asked) -> Option<Lock> {
        if asked.kind == UNLOCK {
            return None;
        }
        let write = asked.kind == WRITE_LOCK;
        self.held
            .iter()
            .find(|lock| {
                lock.file == file
                    && lock.owner != asked.owner
                    && lock.start < asked.end
                    && asked.start < lock.end
                    && (write || lock.write)
            })
            .copied()
    }

    /// Takes, changes or gives back a lock, as `asked`, through `handle`.
    pub fn set(&mut self, file: u64, handle: u64, asked: &Asked) -> Result<(), Error> {
        if self.test(file, asked).is_some() {
            return Err(Error::WouldBlock);
        }
        // The owner's own locks in the range are cut out of it.
        let mut kept = Vec::with_capacity(self.held.len() + 2);
        for lock in self.held.drain(..) {
            let overlaps = lock.start < asked.end && asked.start < lock.end;
            if lock.file != file || lock.owner != asked.owner || !overlaps {
                kept.push(lock);
                continue;
            }
            if lock.start < asked.start {
                kept.push(Lock {
                    end: asked.start,
                    ..lock
                });
            }
            if asked.end < lock.end {
                kept.push(Lock {
                    start: asked.end,
                    ..lock
                });
            }
        }
        self.held = kept;
        if asked.kind != UNLOCK {
            self.held.push(Lock {
                file,
                owner: asked.owner,
                handle,
                start: asked.start,
                end: asked.end,
                write: asked.kind == WRITE_LOCK,
            });
        }
        Ok(())
    }

    /// The open file `handle` closed: the locks taken through it go.
    pub fn closed(&mut self, handle: u64) {
        self.held.retain(|lock| lock.handle != handle);
    }

    pub fn len(&self) -> usize {
        self.held.len()
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(kind: u64, owner: u64, start: u64, length: u64) -> Asked {
        Asked::from_words(kind | owner << 8, start, length).unwrap()
    }

    #[test]
    fn readers_share_and_writers_do_not() {
        let mut locks = Locks::new();
        locks.set(1, 10, &asked(READ_LOCK, 1, 0, 100)).unwrap();
        locks.set(1, 20, &asked(READ_LOCK, 2, 50, 10)).unwrap();
        assert_eq!(
            locks.set(1, 20, &asked(WRITE_LOCK, 2, 0, 1)),
            Err(Error::WouldBlock)
        );
        // Other files and other bytes are not in the way.
        locks.set(2, 20, &asked(WRITE_LOCK, 2, 0, 0)).unwrap();
        locks.set(1, 20, &asked(WRITE_LOCK, 2, 100, 0)).unwrap();
        // An owner's own lock is no obstacle: it is changed.
        locks.set(1, 10, &asked(WRITE_LOCK, 1, 0, 50)).unwrap();
        let holder = locks.test(1, &asked(READ_LOCK, 3, 10, 1)).unwrap();
        assert_eq!((holder.owner, holder.write), (1, true));
        assert_eq!(answer(Some(holder)), [WRITE_LOCK | 1 << 8, 0, 50]);
        assert_eq!(answer(None), [UNLOCK, 0, 0]);
    }

    #[test]
    fn unlocking_a_middle_leaves_both_ends() {
        let mut locks = Locks::new();
        locks.set(1, 10, &asked(WRITE_LOCK, 1, 0, 0)).unwrap();
        locks.set(1, 10, &asked(UNLOCK, 1, 10, 5)).unwrap();
        assert_eq!(locks.len(), 2);
        assert!(locks.test(1, &asked(WRITE_LOCK, 2, 10, 5)).is_none());
        assert!(locks.test(1, &asked(READ_LOCK, 2, 9, 1)).is_some());
        let past = locks.test(1, &asked(READ_LOCK, 2, 1 << 40, 1)).unwrap();
        assert_eq!(answer(Some(past)), [WRITE_LOCK | 1 << 8, 15, 0]);
    }

    #[test]
    fn closing_gives_back_what_was_taken_through_it() {
        let mut locks = Locks::new();
        locks.set(1, 10, &asked(WRITE_LOCK, 1, 0, 1)).unwrap();
        locks.set(1, 11, &asked(READ_LOCK, 1, 5, 1)).unwrap();
        locks.set(1, 20, &asked(READ_LOCK, 2, 5, 1)).unwrap();
        locks.closed(10);
        assert!(locks.test(1, &asked(WRITE_LOCK, 2, 0, 1)).is_none());
        assert_eq!(locks.len(), 2);
        locks.closed(11);
        locks.closed(20);
        assert!(locks.is_empty());
    }

    #[test]
    fn bad_requests_are_refused() {
        assert_eq!(Asked::from_words(3, 0, 0), Err(Error::BadRequest));
        assert_eq!(Asked::from_words(1, u64::MAX, 2), Err(Error::BadRequest));
    }
}

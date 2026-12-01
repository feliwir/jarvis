//! The capability store against a model that is too simple to be wrong.
//!
//! The input is a sequence of operations. The model keeps a plain list of
//! who holds what and what each capability was derived from; after every
//! operation the store must agree with it. What that checks:
//!
//! - Authority never grows: a copy is made only from a capability that may
//!   be passed on, with rights it has, and a badge is never changed.
//! - Revoking removes exactly what was derived, in every space, and
//!   nothing else; deleting removes one capability and keeps what was
//!   derived from it revocable from further up.
//! - A handle names its capability only in its own space, and names
//!   nothing once the capability is gone.
//! - The limits hold, and the counts the kernel asks for are right.
#![no_main]

use jarvis_abi::{CapId, Capability, ObjectId, ObjectKind, Rights};
use jarvis_kcore::cspace::{CapStore, SpaceId};
use libfuzzer_sys::fuzz_target;

const CAPACITY: usize = 24;
const PER_SPACE: usize = 10;
const SPACES: u8 = 3;
const OBJECTS: u8 = 3;
const BADGES: u8 = 3;
/// Far fewer than it takes for a slot's generation to come round again.
const MAX_OPERATIONS: usize = 2048;

#[derive(Clone, Copy)]
struct Held {
    /// Names this capability in the model, across slot reuse.
    serial: u64,
    parent: Option<u64>,
    space: SpaceId,
    id: CapId,
    cap: Capability,
}

#[derive(Default)]
struct Model {
    held: Vec<Held>,
    gone: Vec<(SpaceId, CapId)>,
    next_serial: u64,
}

impl Model {
    fn count(&self, space: SpaceId) -> usize {
        self.held.iter().filter(|h| h.space == space).count()
    }

    fn has_room(&self, space: SpaceId) -> bool {
        self.held.len() < CAPACITY && self.count(space) < PER_SPACE
    }

    fn add(&mut self, parent: Option<u64>, space: SpaceId, id: CapId, cap: Capability) {
        assert!(
            self.held.iter().all(|h| h.id != id),
            "a handle in use was handed out again"
        );
        self.held.push(Held {
            serial: self.next_serial,
            parent,
            space,
            id,
            cap,
        });
        self.next_serial += 1;
    }

    /// Takes one capability out; what was derived from it now counts as
    /// derived from its parent.
    fn delete(&mut self, serial: u64) -> Held {
        let index = self
            .held
            .iter()
            .position(|h| h.serial == serial)
            .expect("deleting a capability the model holds");
        let removed = self.held.swap_remove(index);
        for held in &mut self.held {
            if held.parent == Some(serial) {
                held.parent = removed.parent;
            }
        }
        self.gone.push((removed.space, removed.id));
        removed
    }

    fn descends_from(&self, held: &Held, ancestor: u64) -> bool {
        let mut parent = held.parent;
        while let Some(serial) = parent {
            if serial == ancestor {
                return true;
            }
            parent = self
                .held
                .iter()
                .find(|h| h.serial == serial)
                .expect("a parent is held")
                .parent;
        }
        false
    }
}

fn rights(byte: u8) -> Rights {
    Rights::from_bits_truncate(byte as u32)
}

/// The handles in `removed` are exactly those of `expected`.
fn same(mut removed: Vec<(SpaceId, CapId)>, expected: &[Held]) {
    let key = |&(space, id): &(SpaceId, CapId)| (space, id.to_raw());
    let mut expected: Vec<_> = expected.iter().map(|h| (h.space, h.id)).collect();
    removed.sort_by_key(key);
    expected.sort_by_key(key);
    assert_eq!(removed, expected);
}

fn agree(caps: &CapStore, model: &Model) {
    for held in &model.held {
        let cap = caps.get(held.space, held.id).expect("a held capability");
        assert_eq!(
            (cap.object, cap.rights, cap.badge),
            (held.cap.object, held.cap.rights, held.cap.badge)
        );
        for space in 1..=SPACES as SpaceId {
            assert!(space == held.space || caps.get(space, held.id).is_err());
        }
        if let Some(parent) = held.parent {
            let parent = model
                .held
                .iter()
                .find(|h| h.serial == parent)
                .expect("a parent is held");
            assert_eq!(parent.cap.object, held.cap.object);
            assert!(parent.cap.rights.contains(held.cap.rights));
            assert!(parent.cap.badge == 0 || parent.cap.badge == held.cap.badge);
        }
    }
    for &(space, id) in &model.gone {
        assert!(caps.get(space, id).is_err(), "a removed handle works again");
    }
    for space in 1..=SPACES as SpaceId {
        assert_eq!(caps.count(space), model.count(space));
    }
    for object in 0..OBJECTS as u64 {
        let any = |test: &dyn Fn(&Capability) -> bool| {
            model
                .held
                .iter()
                .any(|h| h.cap.object == ObjectId(object) && test(&h.cap))
        };
        assert_eq!(caps.refers_to(ObjectId(object)), any(&|_| true));
        assert_eq!(
            caps.refers_with_rights(ObjectId(object), Rights::RECV),
            any(&|cap| cap.rights.contains(Rights::RECV))
        );
        for badge in 0..BADGES as u64 {
            assert_eq!(
                caps.refers_to_badge(ObjectId(object), badge),
                any(&|cap| cap.badge == badge)
            );
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let mut caps = CapStore::new(CAPACITY, PER_SPACE);
    let mut model = Model::default();
    for step in data.chunks_exact(4).take(MAX_OPERATIONS) {
        let [op, a, b, c] = [step[0], step[1], step[2], step[3]];
        let space = (a % SPACES) as SpaceId + 1;
        let picked = (!model.held.is_empty()).then(|| model.held[a as usize % model.held.len()]);
        match (op % 6, picked) {
            (0, _) => {
                let cap = Capability {
                    object: ObjectId((b % OBJECTS) as u64),
                    kind: ObjectKind::Endpoint,
                    rights: rights(c),
                    badge: (b / OBJECTS % BADGES) as u64,
                };
                let room = model.has_room(space);
                match caps.insert_root(space, cap) {
                    Ok(id) => {
                        assert!(room);
                        model.add(None, space, id, cap);
                    }
                    Err(_) => assert!(!room),
                }
            }
            (1 | 2, Some(source)) => {
                let wanted = rights(c);
                let badge = (b % BADGES) as u64;
                let to = (b / BADGES % SPACES) as SpaceId + 1;
                let derive = op % 6 == 1;
                // Now and then through a space that does not hold it.
                let through = if c & 0xc0 == 0xc0 {
                    source.space % SPACES as SpaceId + 1
                } else {
                    source.space
                };
                let target = if derive { through } else { to };
                let allowed = through == source.space
                    && source.cap.rights.contains(Rights::GRANT)
                    && source.cap.rights.contains(wanted)
                    && (!derive
                        || source.cap.badge == 0
                        || badge == 0
                        || badge == source.cap.badge)
                    && model.has_room(target);
                let made = if derive {
                    caps.derive(through, source.id, wanted, badge)
                } else {
                    caps.grant(through, source.id, wanted, to)
                };
                match made {
                    Ok(id) => {
                        assert!(allowed, "a copy was made that should have been refused");
                        let badge = match source.cap.badge {
                            0 if derive => badge,
                            kept => kept,
                        };
                        let cap = Capability {
                            rights: wanted,
                            badge,
                            ..source.cap
                        };
                        model.add(Some(source.serial), target, id, cap);
                    }
                    Err(_) => assert!(!allowed, "a copy was refused that should have been made"),
                }
            }
            (3, Some(target)) => {
                let Ok(removed) = caps.delete(target.space, target.id) else {
                    panic!("a held capability could not be deleted");
                };
                assert_eq!((removed.space, removed.id), (target.space, target.id));
                model.delete(target.serial);
            }
            (4, Some(target)) => {
                let doomed: Vec<Held> = model
                    .held
                    .iter()
                    .filter(|h| model.descends_from(h, target.serial))
                    .copied()
                    .collect();
                let mut removed = Vec::new();
                let count = caps
                    .revoke(target.space, target.id, |r| removed.push((r.space, r.id)))
                    .expect("revoking a held capability");
                assert_eq!(count, doomed.len());
                same(removed, &doomed);
                model
                    .held
                    .retain(|h| doomed.iter().all(|d| d.serial != h.serial));
                model.gone.extend(doomed.iter().map(|d| (d.space, d.id)));
            }
            (5, _) => {
                let doomed: Vec<Held> = model
                    .held
                    .iter()
                    .filter(|h| h.space == space)
                    .copied()
                    .collect();
                let mut removed = Vec::new();
                caps.delete_space(space, |r| removed.push((r.space, r.id)));
                same(removed, &doomed);
                for held in &doomed {
                    model.delete(held.serial);
                }
            }
            _ => {}
        }
        agree(&caps, &model);
    }
});

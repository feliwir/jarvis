//! Per-task capability space.

use jarvis_abi::{CapId, Capability, Rights};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapError {
    /// The capability space is full.
    NoSlot,
    /// The handle names an empty slot or one that has been reused.
    Stale,
    /// The source capability lacks [`Rights::GRANT`].
    MissingGrant,
    /// The requested rights are not a subset of the source's.
    RightsEscalation,
}

#[derive(Clone, Copy)]
struct Slot {
    generation: u16,
    entry: Option<Entry>,
}

#[derive(Clone, Copy)]
struct Entry {
    cap: Capability,
    /// Slot index this capability was derived from.
    parent: Option<u16>,
}

/// A fixed-size table of capabilities with a derivation tree, so revoking a
/// capability also revokes everything derived from it.
pub struct CSpace<const N: usize> {
    slots: [Slot; N],
}

impl<const N: usize> Default for CSpace<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> CSpace<N> {
    pub const fn new() -> Self {
        assert!(N <= u16::MAX as usize);
        Self {
            slots: [Slot {
                generation: 0,
                entry: None,
            }; N],
        }
    }

    /// Installs a capability with no parent. Only the kernel calls this, when
    /// it creates an object; tasks can only [`derive`](Self::derive).
    pub fn insert_root(&mut self, cap: Capability) -> Result<CapId, CapError> {
        self.insert(Entry { cap, parent: None })
    }

    pub fn get(&self, id: CapId) -> Result<&Capability, CapError> {
        let slot = self.slots.get(id.index as usize).ok_or(CapError::Stale)?;
        match &slot.entry {
            Some(entry) if slot.generation == id.generation => Ok(&entry.cap),
            _ => Err(CapError::Stale),
        }
    }

    /// Looks up a capability and checks it carries all of `needed`.
    pub fn check(&self, id: CapId, needed: Rights) -> Result<&Capability, CapError> {
        let cap = self.get(id)?;
        if cap.rights.contains(needed) {
            Ok(cap)
        } else {
            Err(CapError::RightsEscalation)
        }
    }

    /// Creates a copy of `src` with equal or fewer rights. This is the only
    /// way authority spreads, so rights can never grow.
    pub fn derive(&mut self, src: CapId, rights: Rights, badge: u64) -> Result<CapId, CapError> {
        let parent = *self.get(src)?;
        if !parent.rights.contains(Rights::GRANT) {
            return Err(CapError::MissingGrant);
        }
        if !parent.rights.contains(rights) {
            return Err(CapError::RightsEscalation);
        }
        self.insert(Entry {
            cap: Capability {
                rights,
                badge,
                ..parent
            },
            parent: Some(src.index),
        })
    }

    /// Removes `id` and every capability derived from it. Returns how many
    /// capabilities were removed.
    pub fn revoke(&mut self, id: CapId) -> Result<usize, CapError> {
        self.get(id)?;
        self.clear(id.index);
        let mut removed = 1;
        // Children always sit behind a live parent, so sweep until no slot
        // points at a dead one. Quadratic, but N is small and bounded.
        loop {
            let orphan = (0..N).find(|&i| {
                self.slots[i]
                    .entry
                    .and_then(|e| e.parent)
                    .is_some_and(|p| self.slots[p as usize].entry.is_none())
            });
            match orphan {
                Some(i) => {
                    self.clear(i as u16);
                    removed += 1;
                }
                None => return Ok(removed),
            }
        }
    }

    fn insert(&mut self, entry: Entry) -> Result<CapId, CapError> {
        let index = self
            .slots
            .iter()
            .position(|s| s.entry.is_none())
            .ok_or(CapError::NoSlot)?;
        let slot = &mut self.slots[index];
        slot.entry = Some(entry);
        Ok(CapId {
            index: index as u16,
            generation: slot.generation,
        })
    }

    fn clear(&mut self, index: u16) {
        let slot = &mut self.slots[index as usize];
        slot.entry = None;
        slot.generation = slot.generation.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jarvis_abi::{ObjectId, ObjectKind};

    fn endpoint(rights: Rights) -> Capability {
        Capability {
            object: ObjectId(7),
            kind: ObjectKind::Endpoint,
            rights,
            badge: 0,
        }
    }

    #[test]
    fn derive_attenuates() {
        let mut cs = CSpace::<8>::new();
        let root = cs.insert_root(endpoint(Rights::ALL)).unwrap();
        let child = cs.derive(root, Rights::SEND, 42).unwrap();
        let cap = cs.get(child).unwrap();
        assert_eq!(cap.rights, Rights::SEND);
        assert_eq!(cap.badge, 42);
        assert_eq!(cap.object, ObjectId(7));
    }

    #[test]
    fn derive_cannot_escalate() {
        let mut cs = CSpace::<8>::new();
        let root = cs
            .insert_root(endpoint(Rights::SEND | Rights::GRANT))
            .unwrap();
        assert_eq!(
            cs.derive(root, Rights::SEND | Rights::RECV, 0),
            Err(CapError::RightsEscalation)
        );
    }

    #[test]
    fn derive_needs_grant() {
        let mut cs = CSpace::<8>::new();
        let root = cs.insert_root(endpoint(Rights::ALL)).unwrap();
        let no_grant = cs.derive(root, Rights::SEND, 0).unwrap();
        assert_eq!(
            cs.derive(no_grant, Rights::SEND, 0),
            Err(CapError::MissingGrant)
        );
    }

    #[test]
    fn revoke_takes_descendants_but_not_siblings() {
        let mut cs = CSpace::<8>::new();
        let root = cs.insert_root(endpoint(Rights::ALL)).unwrap();
        let a = cs.derive(root, Rights::SEND | Rights::GRANT, 1).unwrap();
        let a1 = cs.derive(a, Rights::SEND | Rights::GRANT, 2).unwrap();
        let a2 = cs.derive(a1, Rights::SEND, 3).unwrap();
        let b = cs.derive(root, Rights::RECV, 4).unwrap();

        assert_eq!(cs.revoke(a), Ok(3));
        for dead in [a, a1, a2] {
            assert_eq!(cs.get(dead), Err(CapError::Stale));
        }
        assert!(cs.get(root).is_ok());
        assert!(cs.get(b).is_ok());
    }

    #[test]
    fn stale_handle_does_not_name_reused_slot() {
        let mut cs = CSpace::<8>::new();
        let old = cs.insert_root(endpoint(Rights::ALL)).unwrap();
        cs.revoke(old).unwrap();
        let new = cs.insert_root(endpoint(Rights::READ)).unwrap();
        assert_eq!(new.index, old.index);
        assert_eq!(cs.get(old), Err(CapError::Stale));
        assert!(cs.get(new).is_ok());
    }

    #[test]
    fn check_rights() {
        let mut cs = CSpace::<8>::new();
        let cap = cs.insert_root(endpoint(Rights::SEND)).unwrap();
        assert!(cs.check(cap, Rights::SEND).is_ok());
        assert_eq!(cs.check(cap, Rights::RECV), Err(CapError::RightsEscalation));
    }

    #[test]
    fn full_table() {
        let mut cs = CSpace::<2>::new();
        cs.insert_root(endpoint(Rights::ALL)).unwrap();
        cs.insert_root(endpoint(Rights::ALL)).unwrap();
        assert_eq!(cs.insert_root(endpoint(Rights::ALL)), Err(CapError::NoSlot));
    }

    #[test]
    fn out_of_range_handle() {
        let cs = CSpace::<2>::new();
        assert_eq!(
            cs.get(CapId {
                index: 9,
                generation: 0
            }),
            Err(CapError::Stale)
        );
    }
}

//! The system-wide capability store.
//!
//! Every capability in the system lives here, tagged with the capability
//! space (one per process) that owns it. A handle is only valid in its own
//! space. Capabilities form a derivation tree across spaces: each one
//! remembers what it was derived from, so revoking a capability reaches
//! every copy made of it, wherever those copies ended up.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use jarvis_abi::{CapId, Capability, ObjectId, ObjectKind, Rights};

/// Identifies a capability space.
pub type SpaceId = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapError {
    /// The store is full.
    NoSlot,
    /// The space already holds as many capabilities as one space may.
    QuotaExceeded,
    /// The handle names nothing in this space: never valid, already
    /// removed, or belonging to another space.
    Stale,
    /// The source capability lacks [`Rights::GRANT`].
    MissingGrant,
    /// The requested rights are not a subset of the source's.
    RightsEscalation,
    /// The source carries a badge, and a copy may not change it: the badge
    /// tells the issuer who is calling.
    BadgeLocked,
}

#[derive(Clone, Copy)]
struct Slot {
    generation: u16,
    entry: Option<Entry>,
}

#[derive(Clone, Copy)]
struct Entry {
    cap: Capability,
    owner: SpaceId,
    /// Slot this capability was derived from. Always a live slot: removing
    /// a capability either removes or re-parents its children.
    parent: Option<u16>,
    /// The capabilities derived from this one, as a list through
    /// `next_sibling` and `prev_sibling`.
    first_child: Option<u16>,
    next_sibling: Option<u16>,
    prev_sibling: Option<u16>,
}

/// A capability that was just removed, as reported to the caller.
pub struct Removed {
    pub space: SpaceId,
    pub id: CapId,
    pub cap: Capability,
}

/// `capacity` capabilities in total, at most `per_space` in any one space.
///
/// Every operation costs in proportion to what it touches, not to the size
/// of the store: free slots are kept on a list, each capability knows the
/// ones derived from it, and the questions the kernel asks often (how many
/// a space holds, whether anything still refers to an object, with a
/// badge, or with the right to receive) are kept counted.
pub struct CapStore {
    slots: Vec<Slot>,
    /// Free slots, the next to use last.
    free: Vec<u16>,
    per_space: usize,
    spaces: BTreeMap<SpaceId, usize>,
    objects: BTreeMap<u64, usize>,
    badges: BTreeMap<(u64, u64), usize>,
    receivers: BTreeMap<u64, usize>,
}

/// Adds `delta` (+1 or -1) to the count under `key`, dropping zeros.
fn adjust<K: Ord>(counts: &mut BTreeMap<K, usize>, key: K, add: bool) {
    if add {
        *counts.entry(key).or_insert(0) += 1;
    } else if let Some(count) = counts.get_mut(&key) {
        *count -= 1;
        if *count == 0 {
            counts.remove(&key);
        }
    }
}

impl CapStore {
    pub fn new(capacity: usize, per_space: usize) -> Self {
        assert!(capacity <= u16::MAX as usize);
        let empty = Slot {
            generation: 0,
            entry: None,
        };
        Self {
            slots: vec![empty; capacity],
            free: (0..capacity as u16).rev().collect(),
            per_space,
            spaces: BTreeMap::new(),
            objects: BTreeMap::new(),
            badges: BTreeMap::new(),
            receivers: BTreeMap::new(),
        }
    }

    /// Whether any capability refers to `object`.
    pub fn refers_to(&self, object: ObjectId) -> bool {
        self.objects.contains_key(&object.0)
    }

    /// Whether any capability refers to `object` with `badge`.
    pub fn refers_to_badge(&self, object: ObjectId, badge: u64) -> bool {
        self.badges.contains_key(&(object.0, badge))
    }

    /// Whether any capability to `object` carries all of `rights`. Counted
    /// for the right to receive alone, which the kernel asks about; other
    /// rights cost a look at every slot.
    pub fn refers_with_rights(&self, object: ObjectId, rights: Rights) -> bool {
        if rights == Rights::RECV {
            return self.receivers.contains_key(&object.0);
        }
        self.slots.iter().any(|slot| {
            slot.entry
                .is_some_and(|e| e.cap.object == object && e.cap.rights.contains(rights))
        })
    }

    /// Number of capabilities `space` holds.
    pub fn count(&self, space: SpaceId) -> usize {
        self.spaces.get(&space).copied().unwrap_or(0)
    }

    /// Installs a capability with no parent. Only the kernel does this,
    /// when it creates an object.
    pub fn insert_root(&mut self, space: SpaceId, cap: Capability) -> Result<CapId, CapError> {
        self.insert(cap, space, None)
    }

    pub fn get(&self, space: SpaceId, id: CapId) -> Result<&Capability, CapError> {
        self.entry(space, id).map(|entry| &entry.cap)
    }

    /// Looks up a capability and checks it carries all of `needed`.
    pub fn check(
        &self,
        space: SpaceId,
        id: CapId,
        needed: Rights,
    ) -> Result<&Capability, CapError> {
        let cap = self.get(space, id)?;
        if cap.rights.contains(needed) {
            Ok(cap)
        } else {
            Err(CapError::RightsEscalation)
        }
    }

    /// Creates a copy of `source` in the same space, with equal or fewer
    /// rights. An unbadged capability can be given any badge; a badged one
    /// only its own.
    pub fn derive(
        &mut self,
        space: SpaceId,
        source: CapId,
        rights: Rights,
        badge: u64,
    ) -> Result<CapId, CapError> {
        let cap = self.derivable(space, source, rights)?;
        // A badged capability keeps its badge: 0 asks for that, anything
        // else must match it.
        let badge = match (cap.badge, badge) {
            (0, badge) => badge,
            (kept, 0) => kept,
            (kept, asked) if asked == kept => kept,
            _ => return Err(CapError::BadgeLocked),
        };
        self.insert(
            Capability {
                rights,
                badge,
                ..cap
            },
            space,
            Some(source.index),
        )
    }

    /// Creates a copy of `source` in space `to`, with equal or fewer rights.
    /// The badge is kept: it identifies the holder to whoever issued it.
    pub fn grant(
        &mut self,
        space: SpaceId,
        source: CapId,
        rights: Rights,
        to: SpaceId,
    ) -> Result<CapId, CapError> {
        let cap = self.derivable(space, source, rights)?;
        self.insert(Capability { rights, ..cap }, to, Some(source.index))
    }

    /// Creates a capability in the same space for a different object that
    /// the kernel carved out of the source's, such as part of a port range.
    /// It counts as derived from `source`, so revoking `source` reaches it.
    pub fn derive_object(
        &mut self,
        space: SpaceId,
        source: CapId,
        object: ObjectId,
        kind: ObjectKind,
        rights: Rights,
    ) -> Result<CapId, CapError> {
        self.derivable(space, source, rights)?;
        self.insert(
            Capability {
                object,
                kind,
                rights,
                badge: 0,
            },
            space,
            Some(source.index),
        )
    }

    /// Removes everything derived from `id`, in every space. `id` itself
    /// stays. Calls `removed` for each capability taken away.
    pub fn revoke(
        &mut self,
        space: SpaceId,
        id: CapId,
        mut removed: impl FnMut(Removed),
    ) -> Result<usize, CapError> {
        let first = self.entry(space, id)?.first_child;
        // Every descendant, parents before their children...
        let mut doomed = Vec::new();
        let mut next = first;
        while let Some(index) = next {
            doomed.push(index);
            let entry = self.live(index);
            next = entry.first_child.or_else(|| self.next_up(index, id.index));
        }
        // ...cleared children first, so each is a leaf when it goes.
        for &index in doomed.iter().rev() {
            removed(self.clear(index as usize));
        }
        Ok(doomed.len())
    }

    /// Removes `id` alone. Capabilities derived from it stay and now count
    /// as derived from its parent, so they remain revocable from further up.
    pub fn delete(&mut self, space: SpaceId, id: CapId) -> Result<Removed, CapError> {
        self.entry(space, id)?;
        Ok(self.delete_slot(id.index as usize))
    }

    /// Removes every capability `space` holds, as [`delete`](Self::delete)
    /// does. Calls `removed` for each.
    pub fn delete_space(&mut self, space: SpaceId, mut removed: impl FnMut(Removed)) {
        if self.count(space) == 0 {
            return;
        }
        for index in 0..self.slots.len() {
            if self.slots[index].entry.is_some_and(|e| e.owner == space) {
                removed(self.delete_slot(index));
            }
        }
    }

    fn entry(&self, space: SpaceId, id: CapId) -> Result<&Entry, CapError> {
        let slot = self.slots.get(id.index as usize).ok_or(CapError::Stale)?;
        match &slot.entry {
            Some(entry) if slot.generation == id.generation && entry.owner == space => Ok(entry),
            _ => Err(CapError::Stale),
        }
    }

    fn live(&self, index: u16) -> &Entry {
        self.slots[index as usize]
            .entry
            .as_ref()
            .expect("a linked slot is live")
    }

    fn live_mut(&mut self, index: u16) -> &mut Entry {
        self.slots[index as usize]
            .entry
            .as_mut()
            .expect("a linked slot is live")
    }

    /// In a walk of the descendants of `top`: the next one after `index`
    /// and its descendants. `None` once the walk is back at `top`.
    fn next_up(&self, mut index: u16, top: u16) -> Option<u16> {
        loop {
            let entry = self.live(index);
            if let Some(sibling) = entry.next_sibling {
                return Some(sibling);
            }
            match entry.parent {
                Some(parent) if parent != top => index = parent,
                _ => return None,
            }
        }
    }

    /// The capability behind `source` if it may be copied with `rights`.
    fn derivable(
        &self,
        space: SpaceId,
        source: CapId,
        rights: Rights,
    ) -> Result<Capability, CapError> {
        let cap = *self.get(space, source)?;
        if !cap.rights.contains(Rights::GRANT) {
            return Err(CapError::MissingGrant);
        }
        if !cap.rights.contains(rights) {
            return Err(CapError::RightsEscalation);
        }
        Ok(cap)
    }

    /// Keeps the counts in step with `cap` (held by `owner`) appearing or
    /// going away.
    fn account(&mut self, cap: &Capability, owner: SpaceId, add: bool) {
        adjust(&mut self.spaces, owner, add);
        adjust(&mut self.objects, cap.object.0, add);
        adjust(&mut self.badges, (cap.object.0, cap.badge), add);
        if cap.rights.contains(Rights::RECV) {
            adjust(&mut self.receivers, cap.object.0, add);
        }
    }

    fn insert(
        &mut self,
        cap: Capability,
        owner: SpaceId,
        parent: Option<u16>,
    ) -> Result<CapId, CapError> {
        if self.count(owner) >= self.per_space {
            return Err(CapError::QuotaExceeded);
        }
        let index = self.free.pop().ok_or(CapError::NoSlot)?;
        self.slots[index as usize].entry = Some(Entry {
            cap,
            owner,
            parent: None,
            first_child: None,
            next_sibling: None,
            prev_sibling: None,
        });
        self.attach(index, parent);
        self.account(&cap, owner, true);
        Ok(CapId {
            index,
            generation: self.slots[index as usize].generation,
        })
    }

    /// Makes `index` the first child of `parent`, or a root.
    fn attach(&mut self, index: u16, parent: Option<u16>) {
        let next = parent.and_then(|p| self.live(p).first_child);
        let entry = self.live_mut(index);
        entry.parent = parent;
        entry.prev_sibling = None;
        entry.next_sibling = next;
        if let Some(next) = next {
            self.live_mut(next).prev_sibling = Some(index);
        }
        if let Some(parent) = parent {
            self.live_mut(parent).first_child = Some(index);
        }
    }

    /// Takes `index` out of its parent's list of children.
    fn detach(&mut self, index: u16) {
        let Entry {
            parent,
            prev_sibling,
            next_sibling,
            ..
        } = *self.live(index);
        match prev_sibling {
            Some(prev) => self.live_mut(prev).next_sibling = next_sibling,
            None => {
                if let Some(parent) = parent {
                    self.live_mut(parent).first_child = next_sibling;
                }
            }
        }
        if let Some(next) = next_sibling {
            self.live_mut(next).prev_sibling = prev_sibling;
        }
        let entry = self.live_mut(index);
        entry.parent = None;
        entry.prev_sibling = None;
        entry.next_sibling = None;
    }

    fn delete_slot(&mut self, index: usize) -> Removed {
        let parent = self.live(index as u16).parent;
        // Its children move up to its parent.
        while let Some(child) = self.live(index as u16).first_child {
            self.detach(child);
            self.attach(child, parent);
        }
        self.clear(index)
    }

    /// Empties a live slot that has no children and reports what was in it.
    fn clear(&mut self, index: usize) -> Removed {
        debug_assert!(self.live(index as u16).first_child.is_none());
        self.detach(index as u16);
        let slot = &mut self.slots[index];
        let entry = slot.entry.take().expect("clearing a live slot");
        let id = CapId {
            index: index as u16,
            generation: slot.generation,
        };
        slot.generation = slot.generation.wrapping_add(1);
        self.free.push(index as u16);
        self.account(&entry.cap, entry.owner, false);
        Removed {
            space: entry.owner,
            id,
            cap: entry.cap,
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    const A: SpaceId = 1;
    const B: SpaceId = 2;
    const C: SpaceId = 3;

    fn endpoint(rights: Rights) -> Capability {
        Capability {
            object: ObjectId(7),
            kind: ObjectKind::Endpoint,
            rights,
            badge: 0,
        }
    }

    fn store() -> CapStore {
        CapStore::new(16, 8)
    }

    fn revoke(caps: &mut CapStore, space: SpaceId, id: CapId) -> Result<usize, CapError> {
        caps.revoke(space, id, |_| {})
    }

    #[test]
    fn derive_attenuates_and_sets_the_badge() {
        let mut caps = store();
        let root = caps.insert_root(A, endpoint(Rights::ALL)).unwrap();
        let child = caps.derive(A, root, Rights::SEND, 42).unwrap();
        let cap = caps.get(A, child).unwrap();
        assert_eq!(
            (cap.rights, cap.badge, cap.object),
            (Rights::SEND, 42, ObjectId(7))
        );
    }

    #[test]
    fn derive_cannot_escalate_and_needs_grant() {
        let mut caps = store();
        let root = caps
            .insert_root(A, endpoint(Rights::SEND | Rights::GRANT))
            .unwrap();
        assert_eq!(
            caps.derive(A, root, Rights::SEND | Rights::RECV, 0),
            Err(CapError::RightsEscalation)
        );
        let plain = caps.derive(A, root, Rights::SEND, 0).unwrap();
        assert_eq!(
            caps.derive(A, plain, Rights::SEND, 0),
            Err(CapError::MissingGrant)
        );
        assert_eq!(
            caps.grant(A, plain, Rights::SEND, B),
            Err(CapError::MissingGrant)
        );
    }

    #[test]
    fn handles_are_only_valid_in_their_own_space() {
        let mut caps = store();
        let root = caps.insert_root(A, endpoint(Rights::ALL)).unwrap();
        assert_eq!(caps.get(B, root), Err(CapError::Stale));
        assert_eq!(caps.derive(B, root, Rights::SEND, 0), Err(CapError::Stale));
        assert_eq!(revoke(&mut caps, B, root), Err(CapError::Stale));
        assert!(matches!(caps.delete(B, root), Err(CapError::Stale)));
        assert!(caps.get(A, root).is_ok());
    }

    #[test]
    fn grant_keeps_the_badge_and_lands_in_the_other_space() {
        let mut caps = store();
        let root = caps.insert_root(A, endpoint(Rights::ALL)).unwrap();
        let badged = caps
            .derive(A, root, Rights::SEND | Rights::GRANT, 9)
            .unwrap();
        let theirs = caps.grant(A, badged, Rights::SEND, B).unwrap();
        let cap = caps.get(B, theirs).unwrap();
        assert_eq!((cap.rights, cap.badge), (Rights::SEND, 9));
        assert_eq!(caps.get(A, theirs), Err(CapError::Stale));
    }

    #[test]
    fn revoke_reaches_copies_in_other_spaces_but_keeps_the_original() {
        let mut caps = store();
        let root = caps.insert_root(A, endpoint(Rights::ALL)).unwrap();
        let in_b = caps
            .grant(A, root, Rights::SEND | Rights::GRANT, B)
            .unwrap();
        let in_c = caps.grant(B, in_b, Rights::SEND, C).unwrap();
        let sibling = caps.derive(A, root, Rights::RECV, 0).unwrap();
        let unrelated = caps.insert_root(B, endpoint(Rights::ALL)).unwrap();

        let mut reported = std::vec::Vec::new();
        assert_eq!(
            caps.revoke(B, in_b, |r| reported.push((r.space, r.id))),
            Ok(1)
        );
        assert_eq!(reported, [(C, in_c)]);
        assert_eq!(caps.get(C, in_c), Err(CapError::Stale));
        assert!(caps.get(B, in_b).is_ok());

        assert_eq!(revoke(&mut caps, A, root), Ok(2));
        assert_eq!(caps.get(B, in_b), Err(CapError::Stale));
        assert_eq!(caps.get(A, sibling), Err(CapError::Stale));
        assert!(caps.get(A, root).is_ok());
        assert!(caps.get(B, unrelated).is_ok());
    }

    #[test]
    fn delete_leaves_children_revocable_from_further_up() {
        let mut caps = store();
        let root = caps.insert_root(A, endpoint(Rights::ALL)).unwrap();
        let middle = caps
            .grant(A, root, Rights::SEND | Rights::GRANT, B)
            .unwrap();
        let leaf = caps.grant(B, middle, Rights::SEND, C).unwrap();

        let removed = caps.delete(B, middle).unwrap();
        assert_eq!((removed.space, removed.id), (B, middle));
        assert_eq!(caps.get(B, middle), Err(CapError::Stale));
        assert!(caps.get(C, leaf).is_ok());

        assert_eq!(revoke(&mut caps, A, root), Ok(1));
        assert_eq!(caps.get(C, leaf), Err(CapError::Stale));
    }

    #[test]
    fn deleting_a_space_keeps_what_it_gave_away() {
        let mut caps = store();
        let root = caps.insert_root(A, endpoint(Rights::ALL)).unwrap();
        let in_b = caps.grant(A, root, Rights::ALL, B).unwrap();
        let in_c = caps.grant(B, in_b, Rights::SEND, C).unwrap();
        caps.derive(B, in_b, Rights::SEND, 1).unwrap();

        let mut removed = 0;
        caps.delete_space(B, |r| {
            assert_eq!(r.space, B);
            removed += 1;
        });
        assert_eq!(removed, 2);
        assert_eq!(caps.count(B), 0);
        assert!(caps.get(C, in_c).is_ok());
        assert_eq!(revoke(&mut caps, A, root), Ok(1));
        assert_eq!(caps.get(C, in_c), Err(CapError::Stale));
    }

    #[test]
    fn stale_handle_does_not_name_a_reused_slot() {
        let mut caps = store();
        let old = caps.insert_root(A, endpoint(Rights::ALL)).unwrap();
        caps.delete(A, old).ok().unwrap();
        let new = caps.insert_root(A, endpoint(Rights::READ)).unwrap();
        assert_eq!(new.index, old.index);
        assert_eq!(caps.get(A, old), Err(CapError::Stale));
        assert!(caps.get(A, new).is_ok());
    }

    #[test]
    fn one_space_cannot_fill_the_store() {
        let mut caps = store();
        for _ in 0..8 {
            caps.insert_root(A, endpoint(Rights::ALL)).unwrap();
        }
        assert_eq!(
            caps.insert_root(A, endpoint(Rights::ALL)),
            Err(CapError::QuotaExceeded)
        );
        // Nor can it be filled on A's behalf by granting to it.
        let theirs = caps.insert_root(B, endpoint(Rights::ALL)).unwrap();
        assert_eq!(
            caps.grant(B, theirs, Rights::SEND, A),
            Err(CapError::QuotaExceeded)
        );
        for _ in 0..7 {
            caps.insert_root(B, endpoint(Rights::ALL)).unwrap();
        }
        assert_eq!(
            caps.insert_root(C, endpoint(Rights::ALL)),
            Err(CapError::NoSlot)
        );
    }

    #[test]
    fn carved_objects_are_revoked_with_their_source() {
        let mut caps = store();
        let all = caps
            .insert_root(A, endpoint(Rights::READ | Rights::GRANT))
            .unwrap();
        let part = caps
            .derive_object(A, all, ObjectId(9), ObjectKind::IoPorts, Rights::READ)
            .unwrap();
        assert_eq!(caps.get(A, part).unwrap().object, ObjectId(9));
        assert_eq!(
            caps.derive_object(A, part, ObjectId(10), ObjectKind::IoPorts, Rights::READ),
            Err(CapError::MissingGrant)
        );
        assert_eq!(revoke(&mut caps, A, all), Ok(1));
        assert_eq!(caps.get(A, part), Err(CapError::Stale));
    }

    #[test]
    fn badges_cannot_be_changed_once_set() {
        let mut caps = store();
        let root = caps.insert_root(A, endpoint(Rights::ALL)).unwrap();
        let badged = caps.derive(A, root, Rights::ALL, 5).unwrap();
        assert_eq!(
            caps.derive(A, badged, Rights::SEND, 6),
            Err(CapError::BadgeLocked)
        );
        // Asking for no badge keeps the one there.
        let copy = caps.derive(A, badged, Rights::SEND, 0).unwrap();
        assert_eq!(caps.get(A, copy).unwrap().badge, 5);
        assert!(caps.derive(A, badged, Rights::SEND, 5).is_ok());
    }

    #[test]
    fn tracks_references_to_objects() {
        let mut caps = store();
        let root = caps.insert_root(A, endpoint(Rights::ALL)).unwrap();
        assert!(caps.refers_to(ObjectId(7)));
        assert!(!caps.refers_to(ObjectId(8)));
        caps.delete(A, root).ok().unwrap();
        assert!(!caps.refers_to(ObjectId(7)));
    }

    #[test]
    fn tracks_rights_held_on_an_object() {
        let mut caps = store();
        let root = caps.insert_root(A, endpoint(Rights::ALL)).unwrap();
        let send = caps
            .derive(A, root, Rights::SEND | Rights::GRANT, 0)
            .unwrap();
        caps.grant(A, send, Rights::SEND, B).unwrap();
        assert!(caps.refers_with_rights(ObjectId(7), Rights::RECV));
        caps.delete(A, root).ok().unwrap();
        assert!(!caps.refers_with_rights(ObjectId(7), Rights::RECV));
        assert!(caps.refers_with_rights(ObjectId(7), Rights::SEND));
    }

    #[test]
    fn tracks_badges_until_the_last_copy_is_gone() {
        let mut caps = store();
        let root = caps.insert_root(A, endpoint(Rights::ALL)).unwrap();
        let badged = caps
            .derive(A, root, Rights::SEND | Rights::GRANT, 3)
            .unwrap();
        let theirs = caps.grant(A, badged, Rights::SEND, B).unwrap();
        caps.delete(A, badged).ok().unwrap();
        assert!(caps.refers_to_badge(ObjectId(7), 3));
        assert!(!caps.refers_to_badge(ObjectId(7), 4));
        caps.delete(B, theirs).ok().unwrap();
        assert!(!caps.refers_to_badge(ObjectId(7), 3));
        assert!(caps.refers_to_badge(ObjectId(7), 0));
    }

    #[test]
    fn check_rights_and_bad_handles() {
        let mut caps = store();
        let cap = caps.insert_root(A, endpoint(Rights::SEND)).unwrap();
        assert!(caps.check(A, cap, Rights::SEND).is_ok());
        assert_eq!(
            caps.check(A, cap, Rights::RECV),
            Err(CapError::RightsEscalation)
        );
        assert_eq!(
            caps.get(
                A,
                CapId {
                    index: 99,
                    generation: 0
                }
            ),
            Err(CapError::Stale)
        );
    }

    /// Thousands of random operations; after each, the counted answers
    /// match a look at every slot, and the tree is consistent.
    #[test]
    fn counts_and_tree_stay_in_step() {
        let mut caps = CapStore::new(64, 40);
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut random = |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        let mut live: std::vec::Vec<(SpaceId, CapId)> = std::vec::Vec::new();
        for _ in 0..if cfg!(miri) { 300 } else { 20_000 } {
            match random(6) {
                0 | 1 if live.len() < 60 => {
                    let space = random(3) as SpaceId + 1;
                    let cap = Capability {
                        object: ObjectId(random(4)),
                        kind: ObjectKind::Endpoint,
                        rights: if random(2) == 0 {
                            Rights::ALL
                        } else {
                            Rights::SEND | Rights::GRANT
                        },
                        badge: random(3),
                    };
                    if let Ok(id) = caps.insert_root(space, cap) {
                        live.push((space, id));
                    }
                }
                2 if !live.is_empty() => {
                    let (space, id) = live[random(live.len() as u64) as usize];
                    let rights = if random(2) == 0 {
                        Rights::SEND | Rights::GRANT
                    } else {
                        Rights::ALL
                    };
                    let to = random(3) as SpaceId + 1;
                    let made = if random(2) == 0 {
                        caps.derive(space, id, rights, 0).map(|c| (space, c))
                    } else {
                        caps.grant(space, id, rights, to).map(|c| (to, c))
                    };
                    if let Ok(made) = made {
                        live.push(made);
                    }
                }
                3 if !live.is_empty() => {
                    let index = random(live.len() as u64) as usize;
                    let (space, id) = live.swap_remove(index);
                    assert!(caps.delete(space, id).is_ok());
                }
                4 if !live.is_empty() => {
                    let (space, id) = live[random(live.len() as u64) as usize];
                    caps.revoke(space, id, |_| {}).unwrap();
                    live.retain(|&(s, c)| caps.get(s, c).is_ok());
                }
                _ => {}
            }
            for object in 0..4 {
                let object = ObjectId(object);
                let scan = |test: &dyn Fn(&Entry) -> bool| {
                    caps.slots
                        .iter()
                        .any(|slot| slot.entry.as_ref().is_some_and(|e| test(e)))
                };
                assert_eq!(caps.refers_to(object), scan(&|e| e.cap.object == object));
                for badge in 0..3 {
                    assert_eq!(
                        caps.refers_to_badge(object, badge),
                        scan(&|e| e.cap.object == object && e.cap.badge == badge)
                    );
                }
                assert_eq!(
                    caps.refers_with_rights(object, Rights::RECV),
                    scan(&|e| e.cap.object == object && e.cap.rights.contains(Rights::RECV))
                );
            }
            for space in 1..4 {
                let held = caps
                    .slots
                    .iter()
                    .filter(|s| s.entry.is_some_and(|e| e.owner == space))
                    .count();
                assert_eq!(caps.count(space), held);
            }
            assert_eq!(
                caps.slots.iter().filter(|s| s.entry.is_none()).count(),
                caps.free.len()
            );
            // Every live capability is in its parent's list of children.
            for (index, slot) in caps.slots.iter().enumerate() {
                let Some(entry) = slot.entry else { continue };
                if let Some(parent) = entry.parent {
                    let mut child = caps.live(parent).first_child;
                    let mut found = false;
                    while let Some(c) = child {
                        found |= c as usize == index;
                        child = caps.live(c).next_sibling;
                    }
                    assert!(found, "slot {index} missing from its parent's children");
                }
            }
        }
    }
}

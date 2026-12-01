//! User and group ids.
//!
//! The process manager keeps a process's ids (`jarvis_proto::process::Ids`)
//! and allows only the changes Unix allows. What the process may do with
//! files is in the directory capabilities it holds, which carry
//! credentials of their own; so when its effective ids change, the root
//! directory is swapped for a view of it as the new user
//! (`jarvis_proto::file::AS_USER`). Only a view held as root can make one.
//!
//! A process whose effective user id is no longer root but whose real or
//! saved one still is may become root again (`seteuid(0)` after
//! `seteuid(1000)`); for that it keeps the root view it had, here. Once no
//! id is root, that view is let go and nothing brings it back.
//!
//! Open files and directories keep the credentials they were opened
//! with, as Unix keeps an open file's access.
//!
//! In a child's branch after `fork` (see `fork`), changes stay here until
//! `exec`, which starts the child with them (`SPAWN_IDS`); the parent's
//! ids and views come back when the branch ends.

use jarvis_abi::CapId;
use jarvis_proto::{
    file::{self as file_proto, Credentials},
    process::{self as proto, EFFECTIVE, Ids},
};

use super::{fd, ipc, kernel, process};
use crate::{
    error::{Errno, Result},
    header::errno::EPERM,
};

struct Identity {
    ids: Ids,
    /// A root view kept to become root again (see the module comment).
    privileged: Option<CapId>,
}

/// `None` until first asked for.
static IDENTITY: spin::Mutex<Option<Identity>> = spin::Mutex::new(None);
/// The parent's ids, root view and kept root view while a child's branch
/// runs.
static PARENT: spin::Mutex<Option<(Ids, Option<CapId>, Option<CapId>)>> = spin::Mutex::new(None);

fn fetch() -> Ids {
    process::call(proto::IDS, [0; 3], &[], None)
        .ok()
        .and_then(|reply| Ids::parse(reply.data()))
        // Started by something other than the process manager: nobody
        // made it anyone else.
        .unwrap_or(Ids::ROOT)
}

fn with<T>(f: impl FnOnce(&mut Identity) -> T) -> T {
    let mut identity = IDENTITY.lock();
    let identity = identity.get_or_insert_with(|| Identity {
        ids: fetch(),
        privileged: None,
    });
    f(identity)
}

/// The process's ids.
pub fn current() -> Ids {
    with(|identity| identity.ids)
}

/// A view of `directory` as `user`; `directory` must be held as root.
fn view_as(directory: CapId, user: &Credentials) -> Result<CapId> {
    let mut groups = [0u8; 4 * Credentials::GROUPS_MAX];
    let length = user.groups_data(&mut groups);
    let reply = ipc::file_call(
        directory,
        file_proto::AS_USER,
        [user.uid as u64, user.gid as u64, 0],
        &groups[..length],
    )?;
    reply.cap.ok_or(Errno(EPERM))
}

/// Applies `change` to the process's ids, if Unix allows the result.
pub fn change(change: impl FnOnce(&mut Ids) -> Result<()>) -> Result<()> {
    let mut identity = IDENTITY.lock();
    let identity = identity.get_or_insert_with(|| Identity {
        ids: fetch(),
        privileged: None,
    });
    let old = identity.ids;
    let mut new = old;
    change(&mut new)?;
    if !old.may_become(&new) {
        return Err(Errno(EPERM));
    }
    if new == old {
        return Ok(());
    }
    let root = fd::STATE.lock().root;
    // The view held as root, if any: the root directory itself while the
    // effective id is root, or the one kept.
    let as_root = if old.uid[EFFECTIVE] == 0 {
        root
    } else {
        identity.privileged
    };
    let new_root = if old.effective() != new.effective() {
        match (as_root, root) {
            (Some(directory), Some(_)) => Some(view_as(directory, &new.effective())?),
            // Without a root directory there is nothing to swap.
            (_, None) => None,
            (None, Some(_)) => return Err(Errno(EPERM)),
        }
    } else {
        None
    };
    let in_child = super::fork::in_child();
    if !in_child {
        let mut record = [0u8; Ids::SIZE];
        let length = new.write(&mut record);
        if let Err(error) = process::call(proto::SET_IDS, [0; 3], &record[..length], None) {
            if let Some(cap) = new_root {
                kernel::cap_delete(cap);
            }
            return Err(error);
        }
    }
    identity.ids = new;
    let keep = new.uid.contains(&0) && new.uid[EFFECTIVE] != 0;
    let privileged = if keep { as_root } else { None };
    let mut unused = [None, None];
    if let Some(view) = new_root {
        fd::STATE.lock().root = Some(view);
        unused[0] = root;
    }
    if identity.privileged != privileged {
        unused[1] = identity.privileged;
    }
    identity.privileged = privileged;
    // The parent's views stay while a child's branch runs.
    let parent = PARENT.lock();
    let parents = parent.as_ref().map_or([None, None], |&(_, root, kept)| [root, kept]);
    for cap in unused.into_iter().flatten() {
        if Some(cap) != privileged && Some(cap) != fd::STATE.lock().root && !parents.contains(&Some(cap)) {
            kernel::cap_delete(cap);
        }
    }
    Ok(())
}

/// A child's branch begins: remember the parent's ids and views.
pub fn fork_enter() {
    let ids = current();
    let kept = with(|identity| identity.privileged);
    *PARENT.lock() = Some((ids, fd::STATE.lock().root, kept));
}

/// The ids the child starts with, if its branch changed them.
pub fn for_child() -> Option<Ids> {
    let parent = PARENT.lock().as_ref().map(|&(ids, _, _)| ids)?;
    let ids = current();
    (ids != parent).then_some(ids)
}

/// A child's branch ends: the parent's ids and views come back; the
/// views the branch made go.
pub fn fork_leave() {
    let Some((ids, root, kept)) = PARENT.lock().take() else {
        return;
    };
    let child_root = core::mem::replace(&mut fd::STATE.lock().root, root);
    let child_kept = with(|identity| {
        identity.ids = ids;
        core::mem::replace(&mut identity.privileged, kept)
    });
    for cap in [child_root, child_kept].into_iter().flatten() {
        if Some(cap) != root && Some(cap) != kept {
            kernel::cap_delete(cap);
        }
    }
}

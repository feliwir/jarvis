//! Memory files (`memfd_create`): file descriptors whose capability is a
//! memory object. Mapping one shares the memory itself, so processes that
//! pass it to each other (over a Unix socket) see the same bytes; Wayland
//! hands window contents and keymaps over this way.
//!
//! A memory file starts as one page and grows by moving to a larger
//! memory object (contents copied) while nobody else has it; once it is
//! mapped or sent, it keeps its size limit (see `fd::MemoryFile`).
//!
//! Seals that keep it from shrinking or growing are kept per process: a
//! process that seals a file it maps (as Mesa does) cannot resize it, but
//! the seals do not travel with the file to another process. Write seals
//! are not supported.

use core::sync::atomic::Ordering;

use jarvis_abi::CapId;

use super::{fd, kernel, vm};
use crate::{
    error::{Errno, Result},
    header::{
        errno::{EFBIG, EINVAL, EPERM},
        fcntl::{F_SEAL_GROW, F_SEAL_SEAL, F_SEAL_SHRINK},
        unistd::{SEEK_CUR, SEEK_END, SEEK_SET},
    },
    platform::types::{c_char, c_int, c_uint, off_t},
};
use jarvis_proto::file as proto;

const PAGE: usize = 4096;
const MFD_CLOEXEC: c_uint = 1;
const MFD_ALLOW_SEALING: c_uint = 2;

/// `memfd_create(name, flags)`: a new, empty memory file.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memfd_create(_name: *const c_char, flags: c_uint) -> c_int {
    let result = (|| {
        let memory = kernel::memory_create(1)?;
        fd::insert(
            fd::Fd {
                cap: memory,
                cloexec: flags & MFD_CLOEXEC != 0,
                path: None,
                memory: Some(alloc::sync::Arc::new({
                    let file = fd::MemoryFile::new(0, PAGE as u64, false);
                    // As on Linux: sealing only when asked for.
                    if flags & MFD_ALLOW_SEALING == 0 {
                        file.seals.store(F_SEAL_SEAL, Ordering::Release);
                    }
                    file
                })),
            },
            0,
        )
    })();
    match result {
        Ok(fd) => fd,
        Err(Errno(errno)) => {
            crate::platform::ERRNO.set(errno);
            -1
        }
    }
}

/// A memory file received from another process: its size and the size
/// of its object travel along.
pub fn adopt(memory: CapId, size: u64, capacity: u64, cloexec: bool) -> Result<c_int> {
    fd::insert(
        fd::Fd {
            cap: memory,
            cloexec,
            path: None,
            memory: Some(alloc::sync::Arc::new(fd::MemoryFile::new(size, capacity, true))),
        },
        0,
    )
}

/// Makes room for `needed` bytes: moves the file to a larger memory object
/// if it is not shared yet. Returns the file's (perhaps new) capability.
fn grow(cap: CapId, file: &alloc::sync::Arc<fd::MemoryFile>, needed: usize) -> Result<CapId> {
    let capacity = file.capacity.load(Ordering::Acquire) as usize;
    if needed <= capacity {
        return Ok(cap);
    }
    if file.shared.load(Ordering::Acquire) {
        return Err(Errno(EFBIG));
    }
    let new_capacity = needed.next_multiple_of(PAGE).max(capacity * 2);
    let new = kernel::memory_create((new_capacity / PAGE) as u64)?;
    // The contents move along.
    let copy = kernel::cap_derive(new, fd::memory_rights(), 0)?;
    let target = match vm::map_memory(copy, new_capacity) {
        Ok(target) => target,
        Err(error) => {
            kernel::cap_delete(copy);
            kernel::cap_delete(new);
            return Err(error);
        }
    };
    let size = file.size.load(Ordering::Acquire) as usize;
    if size > 0 {
        let old = file.bytes(cap)?;
        // SAFETY: just mapped, `new_capacity` bytes, larger than `size`.
        unsafe { core::ptr::copy_nonoverlapping(old.as_ptr(), target as *mut u8, size) };
    }
    let old_address = file.address.swap(target, Ordering::AcqRel);
    if old_address != 0 {
        let _ = vm::unmap(old_address, capacity);
    }
    file.capacity.store(new_capacity as u64, Ordering::Release);
    // Every descriptor of this file in this process takes the new object.
    {
        let mut state = fd::STATE.lock();
        for entry in state.table.iter_mut().flatten() {
            if entry.memory.as_ref().is_some_and(|m| alloc::sync::Arc::ptr_eq(m, file)) {
                kernel::cap_delete(entry.cap);
                entry.cap = kernel::cap_derive(new, fd::memory_rights(), 0)?;
            }
        }
    }
    kernel::cap_delete(new);
    let _ = cap;
    Ok(fd::STATE
        .lock()
        .table
        .iter()
        .flatten()
        .find(|entry| entry.memory.as_ref().is_some_and(|m| alloc::sync::Arc::ptr_eq(m, file)))
        .map(|entry| entry.cap)
        .unwrap_or(cap))
}

pub fn read(cap: CapId, file: &alloc::sync::Arc<fd::MemoryFile>, out: &mut [u8]) -> Result<usize> {
    let size = file.size.load(Ordering::Acquire) as usize;
    let at = file.position.load(Ordering::Acquire) as usize;
    let n = out.len().min(size.saturating_sub(at));
    if n > 0 {
        out[..n].copy_from_slice(&file.bytes(cap)?[at..at + n]);
    }
    file.position.store((at + n) as u64, Ordering::Release);
    Ok(n)
}

pub fn write(cap: CapId, file: &alloc::sync::Arc<fd::MemoryFile>, bytes: &[u8]) -> Result<usize> {
    let at = file.position.load(Ordering::Acquire) as usize;
    let end = at.checked_add(bytes.len()).ok_or(Errno(EFBIG))?;
    if end as u64 > file.size.load(Ordering::Acquire) && sealed(file, F_SEAL_GROW) {
        return Err(Errno(EPERM));
    }
    let cap = grow(cap, file, end)?;
    file.bytes(cap)?[at..end].copy_from_slice(bytes);
    file.position.store(end as u64, Ordering::Release);
    file.size.fetch_max(end as u64, Ordering::AcqRel);
    Ok(bytes.len())
}

pub fn seek(file: &fd::MemoryFile, offset: off_t, whence: c_int) -> Result<off_t> {
    let base = match whence {
        SEEK_SET => 0,
        SEEK_CUR => file.position.load(Ordering::Acquire) as i64,
        SEEK_END => file.size.load(Ordering::Acquire) as i64,
        _ => return Err(Errno(EINVAL)),
    };
    let position = base.checked_add(offset as i64).filter(|&p| p >= 0).ok_or(Errno(EINVAL))?;
    file.position.store(position as u64, Ordering::Release);
    Ok(position as off_t)
}

pub fn truncate(cap: CapId, file: &alloc::sync::Arc<fd::MemoryFile>, length: off_t) -> Result<()> {
    if length < 0 {
        return Err(Errno(EINVAL));
    }
    let size = file.size.load(Ordering::Acquire);
    if ((length as u64) < size && sealed(file, F_SEAL_SHRINK))
        || ((length as u64) > size && sealed(file, F_SEAL_GROW))
    {
        return Err(Errno(EPERM));
    }
    let cap = grow(cap, file, length as usize)?;
    let old = file.size.swap(length as u64, Ordering::AcqRel) as usize;
    // Bytes beyond the end read as zero when it grows again.
    if (length as usize) < old {
        file.bytes(cap)?[length as usize..old].fill(0);
    }
    Ok(())
}

fn sealed(file: &fd::MemoryFile, seal: c_int) -> bool {
    file.seals.load(Ordering::Acquire) & seal != 0
}

/// `fcntl(F_ADD_SEALS)`.
pub fn add_seals(file: &fd::MemoryFile, seals: c_int) -> Result<()> {
    if seals & !(F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW) != 0 {
        return Err(Errno(EINVAL));
    }
    file.seals
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            (current & F_SEAL_SEAL == 0).then_some(current | seals)
        })
        .map(drop)
        .map_err(|_| Errno(EPERM))
}

/// `fcntl(F_GET_SEALS)`.
pub fn seals(file: &fd::MemoryFile) -> c_int {
    file.seals.load(Ordering::Acquire)
}

pub fn stat(file: &fd::MemoryFile) -> proto::Stat {
    proto::Stat {
        kind: proto::Kind::File as u32,
        mode: 0o600,
        size: file.size.load(Ordering::Acquire),
        links: 1,
        ..proto::Stat::default()
    }
}

/// Maps the memory file shared, from its start; `len` must fit its
/// object. From then on the file does not move to another object.
pub fn map(memory: CapId, file: &fd::MemoryFile, len: usize, offset: off_t) -> Result<u64> {
    let capacity = file.capacity.load(Ordering::Acquire) as usize;
    if offset != 0 || len == 0 || len > capacity {
        return Err(Errno(EINVAL));
    }
    file.shared.store(true, Ordering::Release);
    // The mapping owns a copy, deleted when it is unmapped. The whole
    // object is mapped, as the kernel maps objects whole.
    let copy = kernel::cap_derive(memory, fd::memory_rights(), 0)?;
    let address = vm::map_memory(copy, capacity).inspect_err(|_| kernel::cap_delete(copy))?;
    MAPPED.lock().push((address, capacity));
    Ok(address)
}

/// Where memory files are mapped: `munmap` gives such a mapping back
/// whole, whatever length the caller names (it asked for less than the
/// whole object, which is what is mapped).
static MAPPED: crate::sync::Mutex<alloc::vec::Vec<(u64, usize)>> = crate::sync::Mutex::new(alloc::vec::Vec::new());

/// If `address` is where a memory file is mapped, unmaps it and says so.
pub fn unmap(address: u64) -> bool {
    let mut mapped = MAPPED.lock();
    let Some(index) = mapped.iter().position(|&(a, _)| a == address) else {
        return false;
    };
    let (_, length) = mapped.swap_remove(index);
    drop(mapped);
    // The mapping is the whole object, whatever length the caller named.
    let _ = vm::unmap(address, length);
    true
}

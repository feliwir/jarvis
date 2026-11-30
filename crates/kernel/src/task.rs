//! Tasks and loading programs into them.

use jarvis_abi::TaskId;
use jarvis_abi::syscall::MESSAGE_WORDS;
use jarvis_abi::{Capability, ObjectId};
use jarvis_kcore::cspace::CSpace;
use jarvis_kcore::elf::{Elf, ElfError, Segment};

use crate::arch::paging::AddressSpace;
use crate::arch::{self, Context, Fault, MapError, MapFlags, PAGE_SIZE};
use crate::mm;

const STACK_PAGES: u64 = 16;
const STACK_BOTTOM: u64 = arch::USER_STACK_TOP - STACK_PAGES * PAGE_SIZE;
/// Capability slots per task.
pub const CSPACE_SLOTS: usize = 32;

pub struct Task {
    pub id: TaskId,
    pub name: &'static str,
    /// Saved state while the task is not running.
    pub context: Context,
    /// `None` once the task has exited and its memory is freed.
    pub space: Option<AddressSpace>,
    pub cspace: CSpace<CSPACE_SLOTS>,
    pub state: State,
}

pub enum State {
    /// Running or waiting for the CPU.
    Ready,
    /// Waiting for a receiver on an endpoint.
    Sending(Message),
    /// Waiting for a sender on an endpoint.
    Receiving,
    Exited(Exit),
}

/// A message in transit.
pub struct Message {
    pub endpoint: ObjectId,
    /// Badge of the capability the sender used.
    pub badge: u64,
    pub words: [u64; MESSAGE_WORDS],
    /// Capability to install in the receiver, already reduced to the rights
    /// the sender chose to pass on.
    pub cap: Option<Capability>,
}

#[derive(Clone, Copy, Debug)]
pub enum Exit {
    /// The task asked to exit.
    Code(u64),
    /// The kernel stopped the task.
    Fault(Fault),
}

#[derive(Debug)]
pub enum SpawnError {
    Elf(#[expect(dead_code, reason = "shown through Debug when a spawn fails")] ElfError),
    OutOfMemory,
    /// A segment lies outside user memory, overlaps another, or asks to be
    /// both writable and executable.
    BadSegment,
    TooManyCaps,
}

impl From<ElfError> for SpawnError {
    fn from(error: ElfError) -> Self {
        Self::Elf(error)
    }
}

/// Builds an address space containing the program in `image` and a stack.
/// Returns it with the program's entry point.
pub fn load(image: &[u8]) -> Result<(AddressSpace, u64), SpawnError> {
    let elf = Elf::parse(image, arch::ELF_MACHINE)?;
    let space = AddressSpace::new_user().ok_or(SpawnError::OutOfMemory)?;
    let populate = || {
        for segment in elf.segments() {
            map_segment(&space, &segment?)?;
        }
        let stack = MapFlags {
            writable: true,
            executable: false,
            user: true,
        };
        for page in (STACK_BOTTOM..arch::USER_STACK_TOP).step_by(PAGE_SIZE as usize) {
            map_zeroed(&space, page, stack)?;
        }
        Ok(())
    };
    match populate() {
        Ok(()) => Ok((space, elf.entry())),
        Err(error) => {
            // SAFETY: the space was never activated and holds only frames
            // mapped by `map_zeroed`.
            unsafe { space.destroy() };
            Err(error)
        }
    }
}

fn map_segment(space: &AddressSpace, segment: &Segment) -> Result<(), SpawnError> {
    // The parser guarantees `address + size` does not overflow.
    let end = segment.address + segment.size;
    // Keep page 0 unmapped so null pointers fault, and stay below the stack.
    let in_bounds = segment.address >= PAGE_SIZE && end <= STACK_BOTTOM;
    if !in_bounds || (segment.writable && segment.executable) {
        return Err(SpawnError::BadSegment);
    }
    let flags = MapFlags {
        writable: segment.writable,
        executable: segment.executable,
        user: true,
    };
    let data_end = segment.address + segment.data.len() as u64;
    let first_page = segment.address - segment.address % PAGE_SIZE;
    for page in (first_page..end).step_by(PAGE_SIZE as usize) {
        let frame = map_zeroed(space, page, flags)?;
        // Copy the part of the file contents that falls on this page.
        let (from, to) = (page.max(segment.address), (page + PAGE_SIZE).min(data_end));
        if from < to {
            let source =
                &segment.data[(from - segment.address) as usize..(to - segment.address) as usize];
            // SAFETY: the frame was just allocated for this page, and the
            // destination range lies within it.
            unsafe {
                frame
                    .add((from - page) as usize)
                    .copy_from_nonoverlapping(source.as_ptr(), source.len())
            };
        }
    }
    Ok(())
}

/// Maps a fresh zero-filled frame at `virt` and returns a kernel pointer to
/// it. Zeroing matters: the frame may hold another task's old data.
fn map_zeroed(space: &AddressSpace, virt: u64, flags: MapFlags) -> Result<*mut u8, SpawnError> {
    let frame = mm::alloc_frame().ok_or(SpawnError::OutOfMemory)?;
    let pointer = mm::phys_to_virt(frame);
    // SAFETY: the frame is fresh from the allocator and in the direct map.
    unsafe { pointer.write_bytes(0, PAGE_SIZE as usize) };
    // SAFETY: a user mapping of a frame nothing else refers to.
    match unsafe { space.map_page(virt, frame, flags) } {
        Ok(()) => Ok(pointer),
        Err(error) => {
            mm::free_frame(frame);
            Err(match error {
                MapError::OutOfFrames => SpawnError::OutOfMemory,
                MapError::AlreadyMapped | MapError::LargePage => SpawnError::BadSegment,
            })
        }
    }
}

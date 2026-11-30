//! Creating processes from program images.

use alloc::vec::Vec;

use jarvis_abi::syscall::{NO_CAP, SysError};
use jarvis_abi::{AuditKind, Capability, ObjectId};
use jarvis_kcore::elf::{Elf, Segment};

use super::{Exit, Name, Object, Pid, Process, System, Tid, cap_error};
use crate::arch::paging::AddressSpace;
use crate::arch::{self, Context, MapFlags, PAGE_SIZE};
use crate::mm;

/// Size of a new process's stack.
const STACK_PAGES: u64 = 32;
const STACK_BOTTOM: u64 = arch::USER_STACK_TOP - STACK_PAGES * PAGE_SIZE;

impl System {
    /// Starts a process the kernel itself runs, from `image`. Its entry
    /// point is called with `arg` and handles to the first four of `caps`.
    /// It may charge up to `budget` frames, including its image and stack.
    pub fn spawn(
        &mut self,
        name: &str,
        image: &[u8],
        arg: u64,
        caps: &[Capability],
        budget: u64,
    ) -> Result<Pid, SysError> {
        let pid = self.create_process(Name::new(name), None, budget, true)?;
        let result = (|| {
            let entry = self.load(pid, image)?;
            let mut handles = [NO_CAP; 4];
            for (index, cap) in caps.iter().enumerate() {
                let id = self.caps.insert_root(pid, *cap).map_err(cap_error)?;
                if let Some(handle) = handles.get_mut(index) {
                    *handle = id.to_raw();
                }
            }
            let [first, second, third, fourth] = handles;
            self.start_thread(pid, entry, [arg, first, second, third, fourth])
        })();
        self.finish_spawn(pid, result)
    }

    /// Creates an empty process. Its budget must already have been taken
    /// from wherever it comes from.
    pub(super) fn create_process(
        &mut self,
        name: Name,
        parent: Option<Pid>,
        budget: u64,
        kernel_held: bool,
    ) -> Result<Pid, SysError> {
        let space = AddressSpace::new_user().ok_or(SysError::OutOfMemory)?;
        let pid = self.fresh_id() as Pid;
        let object = self.add_object(Object::Process(pid));
        let process = Process {
            name,
            parent,
            object,
            space: Some(space),
            budget,
            mappings: Vec::new(),
            threads: 0,
            exit: None,
            waiters: Vec::new(),
            kernel_held,
        };
        self.processes.insert(pid, process);
        Ok(pid)
    }

    /// Starts the first thread of a process, on its initial stack.
    pub(super) fn start_thread(
        &mut self,
        pid: Pid,
        entry: u64,
        args: [u64; 5],
    ) -> Result<Tid, SysError> {
        self.add_thread(pid, Context::user(entry, arch::USER_STACK_TOP, args))
    }

    /// Completes a spawn: on success the process is announced, on failure
    /// everything it was given is returned and its record removed.
    pub(super) fn finish_spawn(
        &mut self,
        pid: Pid,
        result: Result<Tid, SysError>,
    ) -> Result<Pid, SysError> {
        match result {
            Ok(_) => {
                self.audit(pid, AuditKind::TaskSpawn, ObjectId::NONE, 0);
                Ok(pid)
            }
            Err(error) => {
                self.terminate(pid, Exit::Code(0), true);
                // Nothing refers to the process yet, so terminating it may
                // already have removed the record; a kernel-held one stays.
                if let Some(process) = self.processes.remove(&pid) {
                    self.objects.remove(&process.object.0);
                }
                Err(error)
            }
        }
    }

    /// Maps the program in `image` and a stack into `pid`, charging both to
    /// it. Returns the entry point.
    pub(super) fn load(&mut self, pid: Pid, image: &[u8]) -> Result<u64, SysError> {
        let elf = Elf::parse(image, arch::ELF_MACHINE).map_err(|_| SysError::InvalidArgument)?;
        for segment in elf.segments() {
            let segment = segment.map_err(|_| SysError::InvalidArgument)?;
            self.load_segment(pid, &segment)?;
        }
        let stack = self.create_memory(pid, STACK_PAGES)?;
        let flags = MapFlags {
            writable: true,
            executable: false,
            user: true,
        };
        self.map(pid, stack, STACK_BOTTOM, flags, None)
            .inspect_err(|_| self.collect(stack))?;
        Ok(elf.entry())
    }

    fn load_segment(&mut self, pid: Pid, segment: &Segment) -> Result<(), SysError> {
        // The parser guarantees `address + size` does not overflow.
        let end = segment.address + segment.size;
        let first = segment.address - segment.address % PAGE_SIZE;
        let last = end.next_multiple_of(PAGE_SIZE);
        // Keep page 0 unmapped so null pointers fault, and stay below the
        // stack. A page is never both writable and executable.
        if first < PAGE_SIZE || last > STACK_BOTTOM || (segment.writable && segment.executable) {
            return Err(SysError::InvalidArgument);
        }
        let pages = (last - first) / PAGE_SIZE;
        if pages == 0 {
            return Ok(());
        }
        let object = self.create_memory(pid, pages)?;
        let frames = &self.memory(object).frames;
        let offset = (segment.address - first) as usize;
        let mut copied = 0;
        while copied < segment.data.len() {
            let at = offset + copied;
            let chunk =
                (PAGE_SIZE as usize - at % PAGE_SIZE as usize).min(segment.data.len() - copied);
            let frame = frames[at / PAGE_SIZE as usize];
            // SAFETY: the frame belongs to the new memory object and is in
            // the direct map; the chunk stays within it.
            unsafe {
                mm::phys_to_virt(frame)
                    .add(at % PAGE_SIZE as usize)
                    .copy_from_nonoverlapping(segment.data[copied..].as_ptr(), chunk)
            };
            copied += chunk;
        }
        let flags = MapFlags {
            writable: segment.writable,
            executable: segment.executable,
            user: true,
        };
        self.map(pid, object, first, flags, None)
            .inspect_err(|_| self.collect(object))
    }
}

//! Creating processes, and loading init.
//!
//! Only init is loaded by the kernel: there is nobody else to do it. Every
//! other process is put together by the one that starts it, with the
//! `PROCESS_*` calls (`calls.rs`).

use alloc::vec::Vec;

use jarvis_abi::boot::{self, BootEntry, BootTable};
use jarvis_abi::elf::{Elf, Segment};
use jarvis_abi::info;
use jarvis_abi::syscall::{NO_CAP, SysError};
use jarvis_abi::{AuditKind, Capability, ObjectId};

use super::{Exit, Name, Object, Pid, Process, System, Tid, cap_error};
use crate::arch::paging::AddressSpace;
use crate::arch::{self, Context, MapFlags, PAGE_SIZE};
use crate::mm;

/// A capability init starts with, as its boot table lists it.
pub struct InitialCap<'a> {
    pub name: &'a str,
    pub cap: Capability,
    /// For a boot program, its length in bytes.
    pub size: u64,
}

/// Size of a new process's stack.
const STACK_PAGES: u64 = 32;
const STACK_BOTTOM: u64 = arch::USER_STACK_TOP - STACK_PAGES * PAGE_SIZE;

impl System {
    /// Starts init from `image`. It holds every capability in `caps`, and
    /// its entry point is called with the address of a read-only table
    /// listing them. It may charge up to `budget` frames.
    pub fn start_init(
        &mut self,
        image: &[u8],
        caps: &[InitialCap],
        budget: u64,
        command_line: &str,
        framebuffer: boot::Framebuffer,
    ) -> Result<Pid, SysError> {
        // Init loads the system's programs: it may make code.
        let pid = self.create_process(Name::new("init"), None, budget, true)?;
        let result = (|| {
            let entry = self.load(pid, image)?;
            let mut table = BootTable {
                count: 0,
                entries: [BootEntry::EMPTY; boot::MAX_ENTRIES],
                command_line: [0; boot::COMMAND_LINE_MAX],
                command_line_len: 0,
                framebuffer,
            };
            let mut len = command_line.len().min(boot::COMMAND_LINE_MAX);
            while !command_line.is_char_boundary(len) {
                len -= 1;
            }
            table.command_line[..len].copy_from_slice(&command_line.as_bytes()[..len]);
            table.command_line_len = len as u64;
            for initial in caps.iter().take(boot::MAX_ENTRIES) {
                let id = self.caps.insert_root(pid, initial.cap).map_err(cap_error)?;
                table.entries[table.count as usize] =
                    BootEntry::new(initial.name, initial.cap.kind, id, initial.size);
                table.count += 1;
            }
            // The table gets a page of its own, charged to init.
            let page = self.create_memory(pid, 1)?;
            let frame = self.populate(page, 0)?;
            // SAFETY: the frame belongs to the new memory object, which
            // nothing has mapped yet, and the table fits a page.
            unsafe { mm::phys_to_virt(frame).cast::<BootTable>().write(table) };
            let flags = MapFlags {
                writable: false,
                executable: false,
                user: true,
                device: false,
                write_combining: false,
                cached: false,
            };
            self.map(pid, page, boot::TABLE_ADDRESS, flags, None)
                .inspect_err(|_| self.collect(page))?;
            self.start_thread(
                pid,
                entry,
                [boot::TABLE_ADDRESS, NO_CAP, NO_CAP, NO_CAP, NO_CAP],
            )
        })();
        let pid = self.finish_spawn(pid, result)?;
        self.init = Some(pid);
        self.issued = budget;
        Ok(pid)
    }

    /// Creates an empty process. Its budget must already have been taken
    /// from wherever it comes from.
    pub(super) fn create_process(
        &mut self,
        name: Name,
        parent: Option<Pid>,
        budget: u64,
        code: bool,
    ) -> Result<Pid, SysError> {
        let space = AddressSpace::new_user().ok_or(SysError::OutOfMemory)?;
        let flags = MapFlags {
            writable: false,
            executable: false,
            user: true,
            device: false,
            write_combining: false,
            cached: false,
        };
        // The process pays for its page tables, the first of them here:
        // the root, and those for the information page.
        let info_end = info::ADDRESS + PAGE_SIZE;
        // SAFETY: nothing else knows the new space yet.
        let (created, made) = unsafe { space.create_tables(info::ADDRESS, info_end) };
        let tables = 1 + created;
        // SAFETY: the information page is the kernel's; user code can only
        // read it. Being outside every memory object, it is never freed with
        // the process.
        if made.is_err()
            || tables > budget
            || unsafe { space.map_page(info::ADDRESS, self.info_frame, flags) }.is_err()
        {
            // SAFETY: the space was never used.
            unsafe { space.destroy() };
            return Err(SysError::OutOfMemory);
        }
        let pid = self.fresh_id() as Pid;
        let object = self.add_object(Object::Process(pid));
        let process = Process {
            name,
            parent,
            object,
            space: Some(space),
            budget: budget - tables,
            tables,
            small: 0,
            mappings: Vec::new(),
            threads: 0,
            started: false,
            ending: false,
            exit: None,
            waiters: Vec::new(),
            code,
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
        let tid = self.add_thread(pid, Context::user(entry, arch::USER_STACK_TOP, args))?;
        self.processes.get_mut(&pid).expect("live process").started = true;
        Ok(tid)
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
                // Nothing refers to the process yet, so terminating it has
                // usually removed the record already.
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
        // Init is linked statically, at fixed addresses.
        if elf.position_independent() || !matches!(elf.interpreter(), Ok(None)) {
            return Err(SysError::InvalidArgument);
        }
        for segment in elf.segments() {
            let segment = segment.map_err(|_| SysError::InvalidArgument)?;
            self.load_segment(pid, &segment)?;
        }
        let stack = self.create_memory(pid, STACK_PAGES)?;
        // A stack this small is used whole, sooner or later: its frames
        // now, rather than at a fault each.
        if let Err(error) = self.all_frames(stack) {
            self.collect(stack);
            return Err(error);
        }
        let flags = MapFlags {
            writable: true,
            executable: false,
            user: true,
            device: false,
            write_combining: false,
            cached: false,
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
        let offset = (segment.address - first) as usize;
        let mut copied = 0;
        // Pages with data get frames now; the rest (zeroed data) when used.
        while copied < segment.data.len() {
            let at = offset + copied;
            let chunk =
                (PAGE_SIZE as usize - at % PAGE_SIZE as usize).min(segment.data.len() - copied);
            let frame = self.populate(object, at / PAGE_SIZE as usize)?;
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
            device: false,
            write_combining: false,
            cached: false,
        };
        self.map(pid, object, first, flags, None)
            .inspect_err(|_| self.collect(object))
    }
}

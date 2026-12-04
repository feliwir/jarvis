//! The device's 3D side: the host's Vulkan, for programs.
//!
//! With Venus the host runs Vulkan commands that a program's Vulkan
//! driver (Mesa's, built for Jarvis) encodes. The driver here carries
//! them and knows nothing of what they say. A program gets a context:
//!
//! - commands go to the host's renderer as they are ([`Device::submit`]);
//! - blobs are memory of the host: what the program's Vulkan memory is
//!   made of, and the rings it shares with the renderer. The device maps
//!   a blob into its window of host memory (a memory BAR that init finds),
//!   and the program gets that part of the window as device memory;
//! - syncs are counters. A submission can name syncs to set once the host
//!   has run what was submitted so far: the device answers such a command
//!   only then, long after the others, so it stays in the queue while the
//!   driver goes on, and the device's interrupt says when to look.

use alloc::vec::Vec;

use jarvis_proto::file::Error;
use jarvis_proto::gpu::{self as proto, unpack};
use jarvis_user::server::Answer;
use jarvis_user::syscall::MAP_WRITE;
use jarvis_user::{
    CapId, MessageBuffer, Received, Rights, cap_delete, cap_derive, cap_revoke, device_memory, map,
    memory_create, memory_physical, reply_save, reply_to, yield_now,
};
use jarvis_virtio::{read, write};

use crate::{Device, HEADER, OK_NODATA, PAGE, RESOURCE_UNREF, share};

// Feature bits: the host renders (virgl), resources can be blobs, and a
// context says which of the host's renderers it talks to.
pub const VIRGL: u64 = 1 << 0;
pub const RESOURCE_BLOB: u64 = 1 << 3;
pub const CONTEXT_INIT: u64 = 1 << 4;
pub const FEATURES: u64 = VIRGL | RESOURCE_BLOB | CONTEXT_INIT;

const GET_CAPSET_INFO: u32 = 0x0108;
const GET_CAPSET: u32 = 0x0109;
const RESOURCE_CREATE_BLOB: u32 = 0x010c;
const CTX_CREATE: u32 = 0x0200;
const CTX_DESTROY: u32 = 0x0201;
const CTX_ATTACH_RESOURCE: u32 = 0x0202;
const CTX_DETACH_RESOURCE: u32 = 0x0203;
const SUBMIT_3D: u32 = 0x0207;
const RESOURCE_MAP_BLOB: u32 = 0x0208;
const RESOURCE_UNMAP_BLOB: u32 = 0x0209;
const SET_SCANOUT_BLOB: u32 = 0x010d;
const OK_CAPSET_INFO: u32 = 0x1102;
const OK_CAPSET: u32 = 0x1103;
const OK_MAP_INFO: u32 = 0x1106;

/// Header flags: answer when the fence has passed, on the ring named.
const FLAG_FENCE: u32 = 1;
const FLAG_RING: u32 = 2;

/// The capability set of Venus, and its number in a context's making.
const CAPSET_VENUS: u32 = 4;
/// Blob memory that is the host's.
const BLOB_HOST3D: u32 = 2;

/// Where a submission's commands are written for the device.
const COMMANDS: u64 = 0x0000_0030_3000_0000;
const COMMAND_PAGES: u64 = (proto::COMMANDS_MAX as u64) / PAGE;
/// Where commands that wait for a fence live, each with room for its
/// answer.
const FENCES: u64 = 0x0000_0030_4000_0000;
const FENCE_PAGES: u64 = 2;
const SLOT: u64 = 128;
const SLOTS: u64 = FENCE_PAGES * PAGE / SLOT;
/// A slot's answer, after the command.
const SLOT_ANSWER: u64 = 96;
/// Commands this short go with their fence; longer ones go first.
const SLOT_COMMANDS: usize = (SLOT_ANSWER - HEADER - 8) as usize;

/// Contexts' badges start here; the device counts contexts from 1.
pub const CONTEXT_BADGE: u64 = 16;
const CONTEXTS_MAX: usize = 32;
/// The device's names for blobs start above the screen's two frames.
const FIRST_BLOB: u32 = 16;

/// A command that waits in the queue for its fence.
struct Fence {
    head: u16,
    slot: u64,
    badge: u64,
    points: Vec<(u32, u64)>,
}

/// A caller waiting for syncs to reach values.
struct Waiter {
    reply: CapId,
    any: bool,
    points: Vec<(u32, u64)>,
}

/// The pixel formats a blob may be shown in.
const SCANOUT_FORMATS: [u64; 8] = [
    proto::FORMAT_BGRA,
    proto::FORMAT_BGRX,
    proto::FORMAT_ARGB,
    proto::FORMAT_XRGB,
    proto::FORMAT_RGBA,
    proto::FORMAT_XBGR,
    proto::FORMAT_ABGR,
    proto::FORMAT_RGBX,
];

struct Blob {
    resource: u32,
    /// Where it is mapped in the window, and its capability.
    mapped: Option<(u64, u64, CapId)>,
    /// The picture it is copied into to be shown
    /// ([`proto::RENDER_SCANOUT_COPY`]).
    copy: Option<Copied>,
}

/// A 2D resource of the host's renderer whose memory is a blob's: what
/// the host's display shows when it cannot show the blob itself.
#[derive(Clone, Copy, PartialEq)]
struct Copied {
    resource: u32,
    /// In pixels: the blob's bytes per line over 4.
    width: u32,
    height: u32,
    format: u32,
}

struct Context {
    badge: u64,
    /// Opened on the screen's capability: may show its blobs.
    screen: bool,
    /// The device's number for it.
    id: u32,
    syncs: Vec<Option<u64>>,
    waiters: Vec<Waiter>,
    blobs: Vec<Blob>,
    /// Commands of [`proto::SUBMIT_MORE`], for the next submission.
    pending: Vec<u8>,
}

impl Context {
    fn reached(&self, points: &[(u32, u64)], any: bool) -> bool {
        // A sync that is gone holds nobody up.
        let reached = |&(sync, value): &(u32, u64)| {
            self.syncs
                .get(sync as usize)
                .copied()
                .flatten()
                .is_none_or(|now| now >= value)
        };
        if any {
            points.iter().any(reached)
        } else {
            points.iter().all(reached)
        }
    }

    fn set(&mut self, sync: u32, value: u64) {
        if let Some(Some(now)) = self.syncs.get_mut(sync as usize) {
            *now = value;
        }
    }

    /// Answers the waiters whose syncs have arrived.
    fn wake(&mut self) {
        let mut index = 0;
        while index < self.waiters.len() {
            let waiter = &self.waiters[index];
            if self.reached(&waiter.points, waiter.any) {
                let waiter = self.waiters.swap_remove(index);
                let _ = reply_to(waiter.reply, [proto::OK, 0, 0, 0], None);
            } else {
                index += 1;
            }
        }
    }
}

/// The 3D side's state.
pub struct Render {
    /// The device's window of host memory: physical address and pages.
    window: (u64, u64),
    /// Free parts of the window (first page, pages), in order.
    free: Vec<(u64, u64)>,
    capset: Vec<u8>,
    contexts: Vec<Context>,
    fences: Vec<Fence>,
    free_slots: Vec<u64>,
    slot_phys: [u64; FENCE_PAGES as usize],
    command_phys: Vec<u64>,
    next_badge: u64,
    next_resource: u32,
    next_fence: u64,
    /// The blob on the screen, if one is: its context's badge and name.
    pub scanned: Option<(u64, u32)>,
}

fn sync_points(data: &[u8], count: usize) -> Option<Vec<(u32, u64)>> {
    if count > proto::SYNC_POINTS_MAX {
        return None;
    }
    let bytes = data.get(..count * proto::SYNC_POINT)?;
    Some(
        bytes
            .as_chunks::<{ proto::SYNC_POINT }>()
            .0
            .iter()
            .map(|point| {
                let sync = u32::from_le_bytes([point[0], point[1], point[2], point[3]]);
                let mut value = [0; 8];
                value.copy_from_slice(&point[8..]);
                (sync, u64::from_le_bytes(value))
            })
            .collect(),
    )
}

impl Device {
    /// Sets the 3D side up, if the device has Venus and init found its
    /// window of host memory.
    pub fn start_render(&mut self, features: u64, window: (u64, u64)) {
        if features & FEATURES != FEATURES || window.1 < PAGE {
            return;
        }
        let Some(capset) = self.venus_capset() else {
            return;
        };
        let mut slot_phys = [0; FENCE_PAGES as usize];
        for (index, phys) in slot_phys.iter_mut().enumerate() {
            let Some(page) = jarvis_virtio::dma_page(self.authority, FENCES + index as u64 * PAGE)
            else {
                return;
            };
            *phys = page;
        }
        let Ok(commands) = memory_create(COMMAND_PAGES) else {
            return;
        };
        if map(commands, COMMANDS, MAP_WRITE).is_err() {
            return;
        }
        let mut command_phys = Vec::with_capacity(COMMAND_PAGES as usize);
        for page in 0..COMMAND_PAGES {
            let Ok(phys) = memory_physical(self.authority, commands, page) else {
                return;
            };
            command_phys.push(phys);
        }
        let pages = window.1 / PAGE;
        self.render = Some(Render {
            window: (window.0, pages),
            free: alloc::vec![(0, pages)],
            capset,
            contexts: Vec::new(),
            fences: Vec::new(),
            free_slots: (0..SLOTS).rev().collect(),
            slot_phys,
            command_phys,
            next_badge: CONTEXT_BADGE,
            next_resource: FIRST_BLOB,
            next_fence: 1,
            scanned: None,
        });
    }

    /// What the host's Venus renderer can do, if the device has one.
    fn venus_capset(&mut self) -> Option<Vec<u8>> {
        // The device configuration counts capability sets at offset 12.
        let sets: u32 = self.transport.config(12);
        for index in 0..sets.min(16) {
            self.command(GET_CAPSET_INFO, &[index, 0], &[], 40, OK_CAPSET_INFO)
                .ok()?;
            // SAFETY: the response page is mapped and the device has
            // answered: the set's number, its newest version, its size.
            let (id, size) = unsafe {
                (
                    read::<u32>(crate::RESPONSE_PAGE + HEADER),
                    read::<u32>(crate::RESPONSE_PAGE + HEADER + 8),
                )
            };
            if id != CAPSET_VENUS {
                continue;
            }
            if size == 0 || size as u64 > PAGE - HEADER {
                return None;
            }
            self.command(
                GET_CAPSET,
                &[CAPSET_VENUS, 0],
                &[],
                HEADER as u32 + size,
                OK_CAPSET,
            )
            .ok()?;
            let mut capset = alloc::vec![0u8; size as usize];
            for (offset, byte) in capset.iter_mut().enumerate() {
                // SAFETY: as above; the set follows the header.
                *byte = unsafe { read::<u8>(crate::RESPONSE_PAGE + HEADER + offset as u64) };
            }
            return Some(capset);
        }
        None
    }

    fn render_mut(&mut self) -> Result<&mut Render, Error> {
        self.render.as_mut().ok_or(Error::NotSupported)
    }

    /// Opens a context and returns its capability; with `screen` one that
    /// may show its blobs on the screen.
    pub fn open(&mut self, screen: bool) -> Result<CapId, Error> {
        let endpoint = self.endpoint;
        let render = self.render_mut()?;
        if render.contexts.len() >= CONTEXTS_MAX {
            return Err(Error::Busy);
        }
        let id = (1..=CONTEXTS_MAX as u32)
            .find(|id| render.contexts.iter().all(|context| context.id != *id))
            .ok_or(Error::Busy)?;
        let badge = render.next_badge;
        render.next_badge += 1;
        // The name's length, the renderer, and a name for the host's logs.
        let mut body = [0u32; 18];
        body[0] = 6;
        body[1] = CAPSET_VENUS;
        body[2] = u32::from_le_bytes(*b"jarv");
        body[3] = u32::from_le_bytes(*b"is\0\0");
        self.command_in(id, CTX_CREATE, &body, &[], HEADER as u32, OK_NODATA)?;
        // Grant, to hand it over: the caller gets it without.
        let cap =
            cap_derive(endpoint, Rights::SEND | Rights::GRANT, badge).map_err(|_| Error::NoSpace);
        if cap.is_err() {
            let _ = self.command_in(id, CTX_DESTROY, &[], &[], HEADER as u32, OK_NODATA);
        }
        let cap = cap?;
        self.render_mut()?.contexts.push(Context {
            badge,
            screen,
            id,
            syncs: Vec::new(),
            waiters: Vec::new(),
            blobs: Vec::new(),
            pending: Vec::new(),
        });
        Ok(cap)
    }

    /// A context's capability is gone: so is everything it had.
    fn close(&mut self, badge: u64) {
        let Some(render) = self.render.as_mut() else {
            return;
        };
        let Some(index) = render.contexts.iter().position(|c| c.badge == badge) else {
            return;
        };
        let context = render.contexts.swap_remove(index);
        if render.scanned.is_some_and(|(owner, _)| owner == badge) {
            self.unscan();
        }
        for waiter in context.waiters {
            let _ = cap_delete(waiter.reply);
        }
        for blob in context.blobs {
            self.drop_blob(context.id, blob);
        }
        let _ = self.command_in(context.id, CTX_DESTROY, &[], &[], HEADER as u32, OK_NODATA);
    }

    /// Hands `commands` to the host's renderer and waits until it has
    /// taken them.
    fn submit_now(&mut self, context: u32, commands: &[u8]) -> Result<(), Error> {
        if commands.is_empty() {
            return Ok(());
        }
        if commands.len() > proto::COMMANDS_MAX {
            return Err(Error::TooLarge);
        }
        // SAFETY: the command pages are mapped, `COMMANDS_MAX` bytes long,
        // and the device reads them only during the command below.
        unsafe {
            core::ptr::copy_nonoverlapping(commands.as_ptr(), COMMANDS as *mut u8, commands.len());
        }
        let render = self.render_mut()?;
        let more: Vec<(u64, u32)> = commands
            .chunks(PAGE as usize)
            .zip(&render.command_phys)
            .map(|(chunk, &phys)| (phys, chunk.len() as u32))
            .collect();
        self.command_in(
            context,
            SUBMIT_3D,
            &[commands.len() as u32, 0],
            &more,
            HEADER as u32,
            OK_NODATA,
        )
    }

    /// Hands `commands` (short) to the host's renderer with a fence on
    /// `ring`: the device answers once the host has run everything
    /// submitted on the ring so far, and `points` are set then.
    fn submit_fenced(
        &mut self,
        badge: u64,
        context: u32,
        ring: u8,
        commands: &[u8],
        points: Vec<(u32, u64)>,
    ) -> Result<(), Error> {
        debug_assert!(commands.len() <= SLOT_COMMANDS);
        // A slot, and two descriptors: the host frees them as fences pass.
        let slot = loop {
            self.settle();
            let free = self.control.free();
            let render = self.render_mut()?;
            if free >= 2
                && let Some(slot) = render.free_slots.pop()
            {
                break slot;
            }
            yield_now();
        };
        let render = self.render_mut()?;
        let fence = render.next_fence;
        render.next_fence += 1;
        let at = FENCES + slot * SLOT;
        let phys = render.slot_phys[(slot * SLOT / PAGE) as usize] + slot * SLOT % PAGE;
        // SAFETY: the slot is mapped and free: the device has answered
        // whatever was in it before.
        unsafe {
            write::<u32>(at, SUBMIT_3D);
            write::<u32>(at + 4, FLAG_FENCE | FLAG_RING);
            write::<u64>(at + 8, fence);
            write::<u32>(at + 16, context);
            write::<u32>(at + 20, ring as u32);
            write::<u32>(at + 24, commands.len() as u32);
            write::<u32>(at + 28, 0);
            core::ptr::copy_nonoverlapping(
                commands.as_ptr(),
                (at + HEADER + 8) as *mut u8,
                commands.len(),
            );
        }
        let length = HEADER as u32 + 8 + commands.len() as u32;
        // The answer is late: the device must say when it comes.
        self.control.interrupts(true);
        let chain = [
            (phys, length, false),
            (phys + SLOT_ANSWER, HEADER as u32, true),
        ];
        let Some(head) = self.control.submit(&chain) else {
            self.render_mut()?.free_slots.push(slot);
            return Err(Error::NoSpace);
        };
        self.control.notify();
        self.render_mut()?.fences.push(Fence {
            head,
            slot,
            badge,
            points,
        });
        Ok(())
    }

    /// Looks at what the device has answered since: fences that passed
    /// set their syncs, and whoever waited for those is answered.
    pub fn settle(&mut self) {
        while let Some((head, _)) = self.control.take_used() {
            self.finished.push(head);
        }
        let Some(render) = self.render.as_mut() else {
            self.finished.clear();
            return;
        };
        for head in self.finished.drain(..) {
            let Some(index) = render.fences.iter().position(|fence| fence.head == head) else {
                continue;
            };
            let fence = render.fences.swap_remove(index);
            render.free_slots.push(fence.slot);
            let Some(context) = render.contexts.iter_mut().find(|c| c.badge == fence.badge) else {
                continue;
            };
            for (sync, value) in fence.points {
                context.set(sync, value);
            }
            context.wake();
        }
        if render.fences.is_empty() {
            self.control.interrupts(false);
        }
    }

    /// Takes `pages` of the window. Returns the first page.
    fn take_window(&mut self, pages: u64) -> Result<u64, Error> {
        let render = self.render_mut()?;
        let index = render
            .free
            .iter()
            .position(|&(_, length)| length >= pages)
            .ok_or(Error::NoSpace)?;
        let (start, length) = render.free[index];
        if length == pages {
            render.free.remove(index);
        } else {
            render.free[index] = (start + pages, length - pages);
        }
        Ok(start)
    }

    fn give_window(&mut self, start: u64, pages: u64) {
        let Some(render) = self.render.as_mut() else {
            return;
        };
        let index = render.free.partition_point(|&(at, _)| at < start);
        render.free.insert(index, (start, pages));
        // Joins what lies next to each other.
        if index + 1 < render.free.len() && start + pages == render.free[index + 1].0 {
            render.free[index].1 += render.free[index + 1].1;
            render.free.remove(index + 1);
        }
        if index > 0 && render.free[index - 1].0 + render.free[index - 1].1 == start {
            render.free[index - 1].1 += render.free[index].1;
            render.free.remove(index);
        }
    }

    /// Makes a blob of `size` bytes for the context, mapped if `flags`
    /// say so. Returns its name, how to cache it, and its memory.
    fn blob(
        &mut self,
        context: u32,
        size: u64,
        blob_id: u64,
        flags: u64,
    ) -> Result<(Blob, u32, Option<CapId>), Error> {
        let pages = size.div_ceil(PAGE);
        let window = self.render_mut()?.window;
        if size == 0 || pages > window.1 {
            return Err(Error::BadRequest);
        }
        // Whole pages: the host maps no part of a page.
        let size = pages * PAGE;
        let render = self.render_mut()?;
        let resource = render.next_resource;
        render.next_resource = resource.checked_add(1).ok_or(Error::NoSpace)?;
        // The blob's name, whose memory it is, flags, no pages of ours,
        // then what the host calls it and its size.
        self.command_in(
            context,
            RESOURCE_CREATE_BLOB,
            &[
                resource,
                BLOB_HOST3D,
                flags as u32,
                0,
                blob_id as u32,
                (blob_id >> 32) as u32,
                size as u32,
                (size >> 32) as u32,
            ],
            &[],
            HEADER as u32,
            OK_NODATA,
        )?;
        let mut blob = Blob {
            resource,
            mapped: None,
            copy: None,
        };
        let mapped = self.map_blob(context, &mut blob, pages, flags);
        match mapped {
            Ok((caching, shared)) => Ok((blob, caching, shared)),
            Err(error) => {
                self.drop_blob(context, blob);
                Err(error)
            }
        }
    }

    /// Maps a new blob into the window, if it is to be mapped, and makes
    /// it the context's.
    fn map_blob(
        &mut self,
        context: u32,
        blob: &mut Blob,
        pages: u64,
        flags: u64,
    ) -> Result<(u32, Option<CapId>), Error> {
        let mut caching = 0;
        let mut shared = None;
        if flags & proto::BLOB_MAPPABLE != 0 {
            let start = self.take_window(pages)?;
            let offset = start * PAGE;
            let answered = self.command(
                RESOURCE_MAP_BLOB,
                &[blob.resource, 0, offset as u32, (offset >> 32) as u32],
                &[],
                HEADER as u32 + 8,
                OK_MAP_INFO,
            );
            if let Err(error) = answered {
                self.give_window(start, pages);
                return Err(error);
            }
            // SAFETY: the response page is mapped and the device has
            // answered: how the memory wants to be cached.
            caching = unsafe { read::<u32>(crate::RESPONSE_PAGE + HEADER) };
            let window = self.render_mut()?.window;
            let memory = device_memory(self.authority, window.0 + offset, pages);
            let Ok(memory) = memory else {
                let _ = self.simple(RESOURCE_UNMAP_BLOB, &[blob.resource, 0]);
                self.give_window(start, pages);
                return Err(Error::NoSpace);
            };
            blob.mapped = Some((start, pages, memory));
            shared = Some(share(memory)?);
        }
        let attached = self.command_in(
            context,
            CTX_ATTACH_RESOURCE,
            &[blob.resource, 0],
            &[],
            HEADER as u32,
            OK_NODATA,
        );
        if let Err(error) = attached {
            if let Some(shared) = shared {
                let _ = cap_delete(shared);
            }
            return Err(error);
        }
        Ok((caching, shared))
    }

    /// The context lets go of a blob: whoever has it mapped loses it, and
    /// its part of the window is free again.
    fn drop_blob(&mut self, context: u32, blob: Blob) {
        if self
            .render
            .as_ref()
            .and_then(|render| render.scanned)
            .is_some_and(|(_, resource)| resource == blob.resource)
        {
            self.unscan();
        }
        // The copy's memory is the blob's: it goes first.
        if let Some(copy) = blob.copy {
            let _ = self.simple(crate::RESOURCE_UNREF, &[copy.resource, 0]);
        }
        if let Some((start, pages, memory)) = blob.mapped {
            let _ = cap_revoke(memory);
            let _ = cap_delete(memory);
            let _ = self.simple(RESOURCE_UNMAP_BLOB, &[blob.resource, 0]);
            self.give_window(start, pages);
        }
        let _ = self.command_in(
            context,
            CTX_DETACH_RESOURCE,
            &[blob.resource, 0],
            &[],
            HEADER as u32,
            OK_NODATA,
        );
        let _ = self.simple(RESOURCE_UNREF, &[blob.resource, 0]);
    }

    /// The blob on the screen goes: the frame comes back, or nothing is
    /// shown.
    fn unscan(&mut self) {
        if let Some(render) = self.render.as_mut() {
            render.scanned = None;
        }
        let frame = self.frame.as_ref().map(|frame| (frame.width, frame.height));
        let _ = match frame {
            Some((width, height)) => {
                self.simple(crate::SET_SCANOUT, &[0, 0, width, height, 0, crate::FRAME])
            }
            None => self.simple(crate::SET_SCANOUT, &[0, 0, 0, 0, 0, 0]),
        };
    }

    /// Shows the context's blob `resource` on the screen: a `width` by
    /// `height` picture, `stride` bytes per line, in `format`.
    fn scanout(
        &mut self,
        badge: u64,
        resource: u32,
        (width, height): (u32, u32),
        (stride, format): (u32, u32),
    ) -> Result<(), Error> {
        if !SCANOUT_FORMATS.contains(&(format as u64))
            || width == 0
            || height == 0
            || width > proto::MAX_WIDTH
            || height > proto::MAX_HEIGHT
            || stride < width * 4
        {
            return Err(Error::BadRequest);
        }
        // The rectangle shown, the screen, the blob, its size and format,
        // then where each plane's lines start and how long they are.
        let mut body = [0u32; 18];
        body[2] = width;
        body[3] = height;
        body[5] = resource;
        body[6] = width;
        body[7] = height;
        body[8] = format;
        body[10] = stride;
        self.simple(SET_SCANOUT_BLOB, &body)?;
        self.render_mut()?.scanned = Some((badge, resource));
        self.simple(crate::RESOURCE_FLUSH, &[0, 0, width, height, resource, 0])?;
        self.shown += 1;
        Ok(())
    }

    /// Shows the context's blob `resource` through a copy: the host's
    /// renderer takes the blob's memory into a picture of its own, which
    /// the host's display can show whatever it takes.
    fn scanout_copy(
        &mut self,
        badge: u64,
        resource: u32,
        (width, height): (u32, u32),
        (stride, format): (u32, u32),
    ) -> Result<(), Error> {
        if !SCANOUT_FORMATS.contains(&(format as u64))
            || width == 0
            || height == 0
            || width > proto::MAX_WIDTH
            || height > proto::MAX_HEIGHT
            || stride < width * 4
            || stride % 4 != 0
        {
            return Err(Error::BadRequest);
        }
        let render = self.render_mut()?;
        let blob = render
            .contexts
            .iter_mut()
            .find(|context| context.badge == badge)
            .and_then(|context| context.blobs.iter_mut().find(|b| b.resource == resource))
            .ok_or(Error::BadRequest)?;
        let Some((_, mapped_pages, memory)) = blob.mapped else {
            return Err(Error::BadRequest);
        };
        let pages = (stride as u64 * height as u64).div_ceil(PAGE);
        if pages > mapped_pages {
            return Err(Error::BadRequest);
        }
        let wanted = Copied {
            resource: 0,
            width: stride / 4,
            height,
            format,
        };
        let old = blob.copy.take();
        let reused = old.filter(|copy| {
            Copied {
                resource: 0,
                ..*copy
            } == wanted
        });
        let copy = match reused {
            Some(copy) => copy,
            None => {
                if let Some(old) = old {
                    if render.scanned == Some((badge, resource)) {
                        self.unscan();
                    }
                    let _ = self.simple(crate::RESOURCE_UNREF, &[old.resource, 0]);
                }
                self.copy_resource(wanted, memory, pages)?
            }
        };
        let shown = self.render_mut()?.scanned == Some((badge, resource)) && reused.is_some();
        // Back on the blob before anything can fail, so it is dropped with it.
        self.put_copy(badge, resource, copy)?;
        // The blob's lines into the picture, from the start of its memory.
        self.simple(
            crate::TRANSFER_TO_HOST_2D,
            &[0, 0, width, height, 0, 0, copy.resource, 0],
        )?;
        if !shown {
            self.simple(crate::SET_SCANOUT, &[0, 0, width, height, 0, copy.resource])?;
            self.render_mut()?.scanned = Some((badge, resource));
        }
        self.simple(
            crate::RESOURCE_FLUSH,
            &[0, 0, width, height, copy.resource, 0],
        )?;
        self.shown += 1;
        Ok(())
    }

    /// Makes the 2D resource `copy` (its number aside) on the first
    /// `pages` pages of `memory`.
    fn copy_resource(&mut self, copy: Copied, memory: CapId, pages: u64) -> Result<Copied, Error> {
        let render = self.render_mut()?;
        let resource = render.next_resource;
        render.next_resource = resource.checked_add(1).ok_or(Error::NoSpace)?;
        self.simple(
            crate::RESOURCE_CREATE_2D,
            &[resource, copy.format, copy.width, copy.height],
        )?;
        if let Err(error) = self.attach(resource, memory, pages) {
            let _ = self.simple(crate::RESOURCE_UNREF, &[resource, 0]);
            return Err(error);
        }
        Ok(Copied { resource, ..copy })
    }

    /// Gives the blob `resource` of the context `badge` its copy back.
    fn put_copy(&mut self, badge: u64, resource: u32, copy: Copied) -> Result<(), Error> {
        let blob = self
            .render_mut()?
            .contexts
            .iter_mut()
            .find(|context| context.badge == badge)
            .and_then(|context| context.blobs.iter_mut().find(|b| b.resource == resource));
        match blob {
            Some(blob) => {
                blob.copy = Some(copy);
                Ok(())
            }
            None => {
                let _ = self.simple(crate::RESOURCE_UNREF, &[copy.resource, 0]);
                Err(Error::BadRequest)
            }
        }
    }

    /// A message on the render capability.
    pub fn handle_render(&mut self, request: &Received) -> Answer {
        match request.words[0] {
            proto::RENDER_OPEN => match self.open(false) {
                Ok(cap) => Answer::ReplyWith {
                    words: [proto::OK, 0, 0, 0],
                    cap,
                    rights: Rights::SEND,
                },
                Err(error) => Answer::status(error as u64),
            },
            _ => Answer::status(Error::NotSupported as u64),
        }
    }

    /// A message from a context.
    pub fn handle_context(&mut self, buffer: &mut MessageBuffer, request: &Received) -> Answer {
        if request.closed {
            self.close(request.badge);
            return Answer::Later;
        }
        match self.context_call(buffer, request) {
            Ok(answer) => answer,
            Err(error) => Answer::status(error as u64),
        }
    }

    fn context_call(
        &mut self,
        buffer: &mut MessageBuffer,
        request: &Received,
    ) -> Result<Answer, Error> {
        let badge = request.badge;
        let [op, a, b, c] = request.words;
        let data = &buffer.data()[..request.length];
        let render = self.render_mut()?;
        let index = render
            .contexts
            .iter()
            .position(|context| context.badge == badge)
            .ok_or(Error::BadRequest)?;
        let context = &mut render.contexts[index];
        let id = context.id;
        let screen = context.screen;
        match op {
            proto::RENDER_SCREEN if screen => {
                let (width, height) = match &self.frame {
                    Some(frame) => (frame.width, frame.height),
                    None => self.preferred(),
                };
                Ok(Answer::words([proto::OK, width as u64, height as u64, 0]))
            }
            proto::RENDER_SCANOUT if screen => {
                if !context.blobs.iter().any(|blob| blob.resource as u64 == a) {
                    return Err(Error::BadRequest);
                }
                self.scanout(badge, a as u32, unpack(b), unpack(c))?;
                Ok(Answer::status(proto::OK))
            }
            proto::RENDER_SCANOUT_COPY if screen => {
                self.scanout_copy(badge, a as u32, unpack(b), unpack(c))?;
                Ok(Answer::status(proto::OK))
            }
            proto::RENDER_INFO => {
                let window = render.window.1 * PAGE;
                let capset = core::mem::take(&mut render.capset);
                let length = buffer.put(&capset).unwrap_or(0);
                self.render_mut()?.capset = capset;
                Ok(Answer::Reply {
                    words: [proto::OK, window, 0, 0],
                    cap: None,
                    length,
                })
            }
            proto::RENDER_SUBMIT if c & proto::SUBMIT_MORE != 0 => {
                if context.pending.len() + data.len() > proto::COMMANDS_MAX {
                    context.pending.clear();
                    return Err(Error::TooLarge);
                }
                context.pending.extend_from_slice(data);
                Ok(Answer::status(proto::OK))
            }
            proto::RENDER_SUBMIT => {
                let points = sync_points(data, b as usize).ok_or(Error::BadRequest)?;
                let mut commands = core::mem::take(&mut context.pending);
                commands.extend_from_slice(&data[points.len() * proto::SYNC_POINT..]);
                if points.is_empty() {
                    self.submit_now(id, &commands)?;
                } else if commands.len() <= SLOT_COMMANDS {
                    self.submit_fenced(badge, id, a as u8, &commands, points)?;
                } else {
                    self.submit_now(id, &commands)?;
                    self.submit_fenced(badge, id, a as u8, &[], points)?;
                }
                Ok(Answer::status(proto::OK))
            }
            proto::RENDER_BLOB => {
                let mut commands = core::mem::take(&mut context.pending);
                commands.extend_from_slice(data);
                self.submit_now(id, &commands)?;
                let (blob, caching, shared) = self.blob(id, a, b, c)?;
                let resource = blob.resource;
                let render = self.render_mut()?;
                match render.contexts.iter_mut().find(|c| c.badge == badge) {
                    Some(context) => context.blobs.push(blob),
                    None => return Err(Error::BadRequest),
                }
                let words = [proto::OK, resource as u64, caching as u64, 0];
                Ok(match shared {
                    Some(cap) => Answer::ReplyWith {
                        words,
                        cap,
                        rights: Rights::READ | Rights::WRITE,
                    },
                    None => Answer::words(words),
                })
            }
            proto::RENDER_UNREF => {
                let at = context
                    .blobs
                    .iter()
                    .position(|blob| blob.resource as u64 == a)
                    .ok_or(Error::BadRequest)?;
                let blob = context.blobs.swap_remove(at);
                self.drop_blob(id, blob);
                Ok(Answer::status(proto::OK))
            }
            proto::SYNC_CREATE => {
                let sync = match context.syncs.iter().position(Option::is_none) {
                    Some(free) => free,
                    None => {
                        context.syncs.push(None);
                        context.syncs.len() - 1
                    }
                };
                context.syncs[sync] = Some(a);
                Ok(Answer::words([proto::OK, sync as u64, 0, 0]))
            }
            proto::SYNC_DESTROY => {
                *context.syncs.get_mut(a as usize).ok_or(Error::BadRequest)? = None;
                context.wake();
                Ok(Answer::status(proto::OK))
            }
            proto::SYNC_READ => {
                let value = context
                    .syncs
                    .get(a as usize)
                    .copied()
                    .flatten()
                    .ok_or(Error::BadRequest)?;
                Ok(Answer::words([proto::OK, value, 0, 0]))
            }
            proto::SYNC_WRITE => {
                context.set(a as u32, b);
                context.wake();
                Ok(Answer::status(proto::OK))
            }
            proto::SYNC_WAIT => {
                let points =
                    sync_points(data, data.len() / proto::SYNC_POINT).ok_or(Error::BadRequest)?;
                let any = a & proto::WAIT_ANY != 0;
                if context.reached(&points, any) {
                    return Ok(Answer::status(proto::OK));
                }
                if a & proto::WAIT_POLL != 0 {
                    return Err(Error::WouldBlock);
                }
                let reply = reply_save().map_err(|_| Error::NoSpace)?;
                context.waiters.push(Waiter { reply, any, points });
                Ok(Answer::Later)
            }
            _ => Err(Error::NotSupported),
        }
    }
}

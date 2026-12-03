//! The virtio GPU driver.
//!
//! Drives one modern virtio GPU device. The screen is a frame of memory
//! the driver makes and shares with the display server, which draws into
//! it and says which part to show (protocol in `jarvis_proto::gpu`). The
//! device copies that part to the host and shows it. The pointer's
//! picture is a second, small frame the host draws itself, so moving the
//! pointer draws nothing here.
//!
//! Where the device offers the host's Vulkan, programs get that too: see
//! [`render`].
//!
//! The frame's pages need not follow each other in physical memory: the
//! device is told where each run of them is.
//!
//! Commands complete by polling the used ring, but for those that wait
//! for the host's GPU (see [`render`]). A thread acknowledges every
//! interrupt (reading the status), as the line is shared with other
//! devices, and wakes the serving thread to look at the ring.
//!
//! Started by init with its endpoint (all rights) and the device
//! authority. Init then sends [`CONFIGURE`] with where the registers are
//! and the device's interrupt. Badge 1 is the screen; init holds it and
//! hands it to the display server. Badge 2 is the render capability,
//! which opens contexts; each context has a badge of its own.
#![no_std]
#![no_main]

extern crate alloc;

mod render;

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use jarvis_proto::file::Error;
use jarvis_proto::gpu::{self as proto, CURSOR_SIZE, MAX_HEIGHT, MAX_WIDTH, unpack};
use jarvis_user::server::{Answer, serve};
use jarvis_user::syscall::MAP_WRITE;
use jarvis_user::{
    CapId, MessageBuffer, Received, Rights, cap_delete, cap_derive, cap_revoke, exit, irq_wait,
    map, memory_create, memory_physical, recv, reply, set_name, thread_create, unmap, yield_now,
};
use jarvis_virtio::{Layout, Queue, Transport, dma_page, read, write};

/// `[CONFIGURE, BAR address, BAR size, layout]`, data: the interrupt
/// status offset (`u16`), then, if the device has one, its window of host
/// memory (physical address and length, `u64`s); capability: the
/// interrupt → `[OK, width, height, rendering]`, the size the screen
/// would like and whether the host's Vulkan is there.
pub const CONFIGURE: u64 = 100;

const MESSAGE_BUFFER: u64 = 0x0000_0020_0000_0000;
const REGISTERS: u64 = 0x0000_0030_0000_0000;
const CONTROL_RING: u64 = 0x0000_0030_1000_0000;
const CURSOR_RING: u64 = 0x0000_0030_1000_2000;
const REQUEST_PAGE: u64 = 0x0000_0030_1000_4000;
const RESPONSE_PAGE: u64 = 0x0000_0030_1000_5000;
/// Where the list of a frame's pages is written, while it is attached.
const ENTRIES: u64 = 0x0000_0030_2000_0000;
const IRQ_STACK: u64 = 0x0000_0040_0000_0000;
const IRQ_MESSAGE_BUFFER: u64 = 0x0000_0040_1000_0000;
const STACK_PAGES: u64 = 4;
const PAGE: u64 = 4096;

const DEVICE_BADGE: u64 = 1;
const RENDER_BADGE: u64 = 2;
const IRQ_BADGE: u64 = 3;

// Commands, and the device's answers to them.
const GET_DISPLAY_INFO: u32 = 0x0100;
const RESOURCE_CREATE_2D: u32 = 0x0101;
const RESOURCE_UNREF: u32 = 0x0102;
const SET_SCANOUT: u32 = 0x0103;
const RESOURCE_FLUSH: u32 = 0x0104;
const TRANSFER_TO_HOST_2D: u32 = 0x0105;
const RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const UPDATE_CURSOR: u32 = 0x0300;
const MOVE_CURSOR: u32 = 0x0301;
const OK_NODATA: u32 = 0x1100;
const OK_DISPLAY_INFO: u32 = 0x1101;

/// Every command and answer starts with this many bytes: the type, then
/// flags, a fence and a context, all unused here.
const HEADER: u64 = 24;
/// The answer to [`GET_DISPLAY_INFO`]: the header and 16 screens of 24
/// bytes.
const DISPLAY_INFO: u32 = 24 + 16 * 24;
/// One run of a frame's pages: address (`u64`), length and padding
/// (`u32`s).
const ENTRY: u64 = 16;
/// The device takes no more runs than this for one frame.
const ENTRIES_MAX: u64 = 16384;

// Pixel formats: blue first, with alpha or with a byte unused.
const BGRA: u32 = 1;
const BGRX: u32 = 2;

// The device's names for the two frames.
const FRAME: u32 = 1;
const CURSOR: u32 = 2;

/// What the screen is taken to like when the device does not say.
const FALLBACK: (u32, u32) = (1280, 800);

static IRQ_ENDPOINT: AtomicU64 = AtomicU64::new(u64::MAX);
static IRQ: AtomicU64 = AtomicU64::new(u64::MAX);
static ISR: AtomicU64 = AtomicU64::new(0);

/// Waits for the device's interrupts and acknowledges each by reading the
/// status (the line would stay raised for the other devices on it). When
/// the device has used buffers, wakes the serving thread: a command that
/// waited for the host's GPU is answered.
extern "C" fn irq_main(_: u64) -> ! {
    let endpoint = CapId::from_raw(IRQ_ENDPOINT.load(Ordering::Relaxed)).expect("set first");
    let irq = CapId::from_raw(IRQ.load(Ordering::Relaxed)).expect("set first");
    let isr = ISR.load(Ordering::Relaxed);
    let Ok(mut buffer) = MessageBuffer::install(IRQ_MESSAGE_BUFFER) else {
        jarvis_user::thread_exit(core::ptr::null())
    };
    loop {
        if irq_wait(irq).is_err() {
            jarvis_user::thread_exit(core::ptr::null())
        }
        // SAFETY: the registers stay mapped.
        if unsafe { read::<u8>(isr) } & 1 != 0 {
            let _ = buffer.send(endpoint, [0; 4], None, 0);
        }
    }
}

/// The frame on the screen.
struct Frame {
    memory: CapId,
    width: u32,
    height: u32,
}

struct Device {
    transport: Transport,
    control: Queue,
    cursor: Queue,
    authority: CapId,
    request_phys: u64,
    response_phys: u64,
    frame: Option<Frame>,
    cursor_memory: Option<CapId>,
    /// Parts of a frame shown so far.
    shown: u64,
    /// The driver's endpoint, for the capabilities it hands out.
    endpoint: CapId,
    /// Commands the device answered while another was waited for: those
    /// that waited for the host's GPU (see `render`).
    finished: Vec<u16>,
    /// The 3D side, where the device has it.
    render: Option<render::Render>,
}

impl Device {
    fn start(
        endpoint: CapId,
        authority: CapId,
        layout: &Layout,
        window: (u64, u64),
    ) -> Option<Self> {
        let transport = Transport::map(authority, layout, REGISTERS)?;
        let features = transport.negotiate(render::FEATURES)?;
        let control = Queue::new(&transport, authority, 0, Queue::MAX, CONTROL_RING)?;
        let cursor = Queue::new(&transport, authority, 1, 16, CURSOR_RING)?;
        if control.size() < 3 {
            return None;
        }
        // Polled.
        control.quiet();
        cursor.quiet();
        let request_phys = dma_page(authority, REQUEST_PAGE)?;
        let response_phys = dma_page(authority, RESPONSE_PAGE)?;
        transport.ready();
        let mut device = Self {
            transport,
            control,
            cursor,
            authority,
            request_phys,
            response_phys,
            frame: None,
            cursor_memory: None,
            shown: 0,
            endpoint,
            finished: Vec::new(),
            render: None,
        };
        device.start_render(features, window);
        Some(device)
    }

    /// Writes a command to the request page: its header (the type, and
    /// which context it is about; no flags, no fence), then `body`.
    /// Returns its length.
    fn write_command(context: u32, kind: u32, body: &[u32]) -> u32 {
        // SAFETY: the request page is mapped and shared only with the
        // device, which reads it after the notification; a command is
        // far shorter than the page.
        unsafe {
            write::<u32>(REQUEST_PAGE, kind);
            for offset in (4..HEADER).step_by(4) {
                write::<u32>(REQUEST_PAGE + offset, 0);
            }
            write::<u32>(REQUEST_PAGE + 16, context);
            for (index, &word) in body.iter().enumerate() {
                write::<u32>(REQUEST_PAGE + HEADER + index as u64 * 4, word);
            }
        }
        HEADER as u32 + body.len() as u32 * 4
    }

    /// Sends a command with `body`, and after it what is at the physical
    /// addresses in `more` (address, length). Waits for the answer, of
    /// `answer` bytes and kind `expected`.
    fn command(
        &mut self,
        kind: u32,
        body: &[u32],
        more: &[(u64, u32)],
        answer: u32,
        expected: u32,
    ) -> Result<(), Error> {
        self.command_in(0, kind, body, more, answer, expected)
    }

    /// [`Self::command`] about a context of the 3D side.
    fn command_in(
        &mut self,
        context: u32,
        kind: u32,
        body: &[u32],
        more: &[(u64, u32)],
        answer: u32,
        expected: u32,
    ) -> Result<(), Error> {
        let length = Self::write_command(context, kind, body);
        let mut chain = Vec::with_capacity(more.len() + 2);
        chain.push((self.request_phys, length, false));
        chain.extend(
            more.iter()
                .map(|&(address, length)| (address, length, false)),
        );
        chain.push((self.response_phys, answer, true));
        if chain.len() > self.control.size() as usize {
            return Err(Error::TooLarge);
        }
        // SAFETY: the response page is mapped; the device writes it.
        unsafe { write::<u32>(RESPONSE_PAGE, 0) };
        self.run(&chain).ok_or(Error::NoSpace)?;
        // SAFETY: as above; the device has answered.
        match unsafe { read::<u32>(RESPONSE_PAGE) } {
            kind if kind == expected => Ok(()),
            _ => Err(Error::NotSupported),
        }
    }

    /// Hands `chain` to the device and waits for its answer. Others that
    /// are answered meanwhile are kept for [`Self::settle`].
    fn run(&mut self, chain: &[(u64, u32, bool)]) -> Option<u32> {
        let head = self.control.submit(chain)?;
        self.control.notify();
        loop {
            match self.control.take_used() {
                Some((done, length)) if done == head => return Some(length),
                Some((done, _)) => self.finished.push(done),
                None => yield_now(),
            }
        }
    }

    /// A command that is answered with nothing but success.
    fn simple(&mut self, kind: u32, body: &[u32]) -> Result<(), Error> {
        self.command(kind, body, &[], HEADER as u32, OK_NODATA)
    }

    /// The size the first screen would like.
    fn preferred(&mut self) -> (u32, u32) {
        if self
            .command(GET_DISPLAY_INFO, &[], &[], DISPLAY_INFO, OK_DISPLAY_INFO)
            .is_err()
        {
            return FALLBACK;
        }
        // The first screen: a rectangle (x, y, width, height), then
        // whether it is on.
        // SAFETY: the response page is mapped and the device has answered.
        let (width, height, enabled) = unsafe {
            (
                read::<u32>(RESPONSE_PAGE + HEADER + 8),
                read::<u32>(RESPONSE_PAGE + HEADER + 12),
                read::<u32>(RESPONSE_PAGE + HEADER + 16),
            )
        };
        if enabled == 0 || width == 0 || height == 0 {
            return FALLBACK;
        }
        (width.min(MAX_WIDTH), height.min(MAX_HEIGHT))
    }

    /// Tells the device where the `pages` pages of `memory` are, as the
    /// memory of its frame `resource`.
    fn attach(&mut self, resource: u32, memory: CapId, pages: u64) -> Result<(), Error> {
        // Room for a run per page, though pages mostly follow each other.
        let list = memory_create((pages * ENTRY).div_ceil(PAGE)).map_err(|_| Error::NoSpace)?;
        let result = self.attach_listed(resource, memory, pages, list);
        let _ = unmap(ENTRIES);
        let _ = cap_delete(list);
        result
    }

    fn attach_listed(
        &mut self,
        resource: u32,
        memory: CapId,
        pages: u64,
        list: CapId,
    ) -> Result<(), Error> {
        map(list, ENTRIES, MAP_WRITE).map_err(|_| Error::NoSpace)?;
        let mut count = 0u64;
        let put = |index: u64, (address, length): (u64, u64)| {
            // SAFETY: the list is mapped, with room for an entry per page.
            unsafe {
                write::<u64>(ENTRIES + index * ENTRY, address);
                write::<u32>(ENTRIES + index * ENTRY + 8, length as u32);
                write::<u32>(ENTRIES + index * ENTRY + 12, 0);
            }
        };
        let mut run: Option<(u64, u64)> = None;
        for page in 0..pages {
            let address =
                memory_physical(self.authority, memory, page).map_err(|_| Error::NoSpace)?;
            run = match run {
                // The length is a `u32`.
                Some((start, length)) if start + length == address && length < 1 << 31 => {
                    Some((start, length + PAGE))
                }
                Some(ended) => {
                    put(count, ended);
                    count += 1;
                    Some((address, PAGE))
                }
                None => Some((address, PAGE)),
            };
        }
        if let Some(ended) = run {
            put(count, ended);
            count += 1;
        }
        if count > ENTRIES_MAX {
            return Err(Error::TooLarge);
        }
        // The list goes page by page: its pages need not follow each
        // other either.
        let bytes = count * ENTRY;
        let mut more = Vec::new();
        for page in 0..bytes.div_ceil(PAGE) {
            let address =
                memory_physical(self.authority, list, page).map_err(|_| Error::NoSpace)?;
            more.push((address, (bytes - page * PAGE).min(PAGE) as u32));
        }
        self.command(
            RESOURCE_ATTACH_BACKING,
            &[resource, count as u32],
            &more,
            HEADER as u32,
            OK_NODATA,
        )
    }

    /// Drops the frame on the screen, if there is one, and its memory:
    /// whoever has it mapped loses it.
    fn drop_frame(&mut self) {
        if let Some(render) = self.render.as_mut() {
            render.scanned = None;
        }
        if let Some(frame) = self.frame.take() {
            // The screen shows nothing, then the device forgets the frame.
            let _ = self.simple(SET_SCANOUT, &[0, 0, 0, 0, 0, 0]);
            let _ = self.simple(RESOURCE_UNREF, &[FRAME, 0]);
            let _ = cap_revoke(frame.memory);
            let _ = cap_delete(frame.memory);
        }
    }

    /// Makes a frame of `width` by `height` pixels and puts it on the
    /// screen. Returns its memory, for the caller.
    fn create(&mut self, width: u32, height: u32) -> Result<CapId, Error> {
        if width == 0 || height == 0 || width > MAX_WIDTH || height > MAX_HEIGHT {
            return Err(Error::BadRequest);
        }
        self.drop_frame();
        let pages = (width as u64 * 4 * height as u64).div_ceil(PAGE);
        let memory = memory_create(pages).map_err(|_| Error::NoSpace)?;
        let made = self
            .simple(RESOURCE_CREATE_2D, &[FRAME, BGRX, width, height])
            .and_then(|()| {
                self.attach(FRAME, memory, pages)
                    .and_then(|()| self.simple(SET_SCANOUT, &[0, 0, width, height, 0, FRAME]))
                    .inspect_err(|_| {
                        let _ = self.simple(RESOURCE_UNREF, &[FRAME, 0]);
                    })
            })
            .and_then(|()| share(memory));
        match made {
            Ok(shared) => {
                // The frame went on the screen in place of any blob.
                if let Some(render) = self.render.as_mut() {
                    render.scanned = None;
                }
                self.frame = Some(Frame {
                    memory,
                    width,
                    height,
                });
                Ok(shared)
            }
            Err(error) => {
                let _ = cap_delete(memory);
                Err(error)
            }
        }
    }

    /// Shows the part of the frame at `x, y`, `width` by `height`, as it
    /// is now.
    fn present(&mut self, x: u32, y: u32, width: u32, height: u32) -> Result<(), Error> {
        let Some(frame) = &self.frame else {
            return Err(Error::BadRequest);
        };
        let (x, y) = (x.min(frame.width), y.min(frame.height));
        let width = width.min(frame.width - x);
        let height = height.min(frame.height - y);
        if width == 0 || height == 0 {
            return Ok(());
        }
        // Where the part starts in the frame's memory.
        let offset = (y as u64 * frame.width as u64 + x as u64) * 4;
        self.simple(
            TRANSFER_TO_HOST_2D,
            &[
                x,
                y,
                width,
                height,
                offset as u32,
                (offset >> 32) as u32,
                FRAME,
                0,
            ],
        )?;
        self.simple(RESOURCE_FLUSH, &[x, y, width, height, FRAME, 0])?;
        self.shown += 1;
        Ok(())
    }

    /// The memory of the pointer's picture, made the first time.
    fn cursor_memory(&mut self) -> Result<CapId, Error> {
        if let Some(memory) = self.cursor_memory {
            return share(memory);
        }
        let pages = (CURSOR_SIZE as u64 * CURSOR_SIZE as u64 * 4).div_ceil(PAGE);
        let memory = memory_create(pages).map_err(|_| Error::NoSpace)?;
        let made = self
            .simple(
                RESOURCE_CREATE_2D,
                &[CURSOR, BGRA, CURSOR_SIZE, CURSOR_SIZE],
            )
            .and_then(|()| {
                self.attach(CURSOR, memory, pages).inspect_err(|_| {
                    let _ = self.simple(RESOURCE_UNREF, &[CURSOR, 0]);
                })
            })
            .and_then(|()| share(memory));
        match made {
            Ok(shared) => {
                self.cursor_memory = Some(memory);
                Ok(shared)
            }
            Err(error) => {
                let _ = cap_delete(memory);
                Err(error)
            }
        }
    }

    /// A command about the pointer's picture: where its top left corner
    /// is, and where its tip is in it.
    fn cursor_command(&mut self, kind: u32, at: (u32, u32), hot: (u32, u32)) -> Result<(), Error> {
        if self.cursor_memory.is_none() {
            return Err(Error::BadRequest);
        }
        // The first screen, the place, then the picture and its tip.
        let length = Self::write_command(0, kind, &[0, at.0, at.1, 0, CURSOR, hot.0, hot.1, 0]);
        self.cursor
            .run(&[(self.request_phys, length, false)])
            .map(drop)
            .ok_or(Error::NoSpace)
    }

    /// Takes the pointer's picture as it is now and shows it.
    fn cursor_set(&mut self, at: (u32, u32), hot: (u32, u32)) -> Result<(), Error> {
        if self.cursor_memory.is_none() {
            return Err(Error::BadRequest);
        }
        self.simple(
            TRANSFER_TO_HOST_2D,
            &[0, 0, CURSOR_SIZE, CURSOR_SIZE, 0, 0, CURSOR, 0],
        )?;
        self.cursor_command(UPDATE_CURSOR, at, hot)
    }
}

/// A capability to `memory` to hand to a client: it is deleted here once
/// sent.
fn share(memory: CapId) -> Result<CapId, Error> {
    cap_derive(memory, Rights::READ | Rights::WRITE | Rights::GRANT, 0).map_err(|_| Error::NoSpace)
}

fn handle(device: &mut Device, buffer: &mut MessageBuffer, request: Received) -> Answer {
    // No request brings a capability.
    if let Some(cap) = request.cap {
        let _ = cap_delete(cap);
    }
    match request.badge {
        DEVICE_BADGE if !request.closed => {}
        RENDER_BADGE if !request.closed => return device.handle_render(&request),
        badge if badge >= render::CONTEXT_BADGE => return device.handle_context(buffer, &request),
        // The interrupt thread: the serving loop looks at the ring.
        _ => return Answer::Later,
    }
    let [op, a, b, c] = request.words;
    let memory = |shared: CapId, words: [u64; 4]| Answer::ReplyWith {
        words,
        cap: shared,
        rights: Rights::READ | Rights::WRITE,
    };
    let done = |result: Result<(), Error>| match result {
        Ok(()) => Answer::status(proto::OK),
        Err(error) => Answer::status(error as u64),
    };
    match op {
        proto::INFO => {
            let (width, height) = device.preferred();
            Answer::words([proto::OK, width as u64, height as u64, device.shown])
        }
        proto::CREATE => match device.create(a as u32, b as u32) {
            Ok(shared) => memory(shared, [proto::OK, (a as u32 as u64) * 4, 0, 0]),
            Err(error) => Answer::status(error as u64),
        },
        proto::PRESENT => {
            let ((x, y), (width, height)) = (unpack(a), unpack(b));
            done(device.present(x, y, width, height))
        }
        proto::CURSOR_CREATE => match device.cursor_memory() {
            Ok(shared) => memory(shared, [proto::OK, 0, 0, 0]),
            Err(error) => Answer::status(error as u64),
        },
        proto::CURSOR_SET => done(device.cursor_set(unpack(c), (a as u32, b as u32))),
        proto::CURSOR_MOVE => done(device.cursor_command(MOVE_CURSOR, unpack(a), (0, 0))),
        // A context that may show its memory on the screen.
        proto::RENDER_OPEN => match device.open(true) {
            Ok(cap) => Answer::ReplyWith {
                words: [proto::OK, 0, 0, 0],
                cap,
                rights: Rights::SEND,
            },
            Err(error) => Answer::status(error as u64),
        },
        proto::RENDER if device.render.is_some() => {
            match cap_derive(device.endpoint, Rights::SEND | Rights::GRANT, RENDER_BADGE) {
                Ok(cap) => Answer::Reply {
                    words: [proto::OK, 0, 0, 0],
                    cap: Some(cap),
                    length: 0,
                },
                Err(_) => Answer::status(Error::NoSpace as u64),
            }
        }
        _ => Answer::status(Error::NotSupported as u64),
    }
}

fn start_thread(entry: extern "C" fn(u64) -> !, stack: u64) -> Option<()> {
    let memory = memory_create(STACK_PAGES).ok()?;
    map(memory, stack, MAP_WRITE).ok()?;
    thread_create(entry, stack + STACK_PAGES * PAGE, 0).ok()?;
    Some(())
}

#[unsafe(no_mangle)]
extern "C" fn _start(_arg: u64, endpoint: u64, authority: u64) -> ! {
    let _ = set_name("virtio-gpu");
    let (Some(endpoint), Some(authority)) = (CapId::from_raw(endpoint), CapId::from_raw(authority))
    else {
        exit(1)
    };
    let Ok(mut buffer) = MessageBuffer::install(MESSAGE_BUFFER) else {
        exit(2)
    };
    // The first call says where the device is.
    let (mut device, irq) = loop {
        let Ok(request) = recv(endpoint) else {
            continue;
        };
        let [op, bar, size, packed] = request.words;
        if op != CONFIGURE || request.length < 2 || request.badge != DEVICE_BADGE {
            let _ = reply([Error::BadRequest as u64, 0, 0, 0], None);
            continue;
        }
        let data = buffer.data();
        let isr = u16::from_le_bytes([data[0], data[1]]);
        let word = |at: usize| {
            let mut bytes = [0; 8];
            bytes.copy_from_slice(&data[at..at + 8]);
            u64::from_le_bytes(bytes)
        };
        let window = if request.length >= 18 {
            (word(2), word(10))
        } else {
            (0, 0)
        };
        let layout = Layout::unpack(bar, size, packed, isr);
        match Device::start(endpoint, authority, &layout, window) {
            Some(mut device) => {
                let (width, height) = device.preferred();
                let rendering = device.render.is_some() as u64;
                let _ = reply([proto::OK, width as u64, height as u64, rendering], None);
                break (device, request.cap);
            }
            None => {
                let _ = reply([Error::NotSupported as u64, 0, 0, 0], None);
                exit(3)
            }
        }
    };
    if let Some(irq) = irq {
        let Ok(wake) = cap_derive(endpoint, Rights::SEND, IRQ_BADGE) else {
            exit(4)
        };
        IRQ_ENDPOINT.store(wake.to_raw(), Ordering::Relaxed);
        IRQ.store(irq.to_raw(), Ordering::Relaxed);
        ISR.store(
            device.transport.interrupt_status_address(),
            Ordering::Relaxed,
        );
        if start_thread(irq_main, IRQ_STACK).is_none() {
            exit(5)
        }
    }
    serve(endpoint, &mut buffer, |buffer, request| {
        let answer = handle(&mut device, buffer, request);
        // Whatever the device has answered meanwhile.
        device.settle();
        answer
    })
}

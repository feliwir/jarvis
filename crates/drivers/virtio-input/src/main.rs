//! The virtio input driver.
//!
//! Drives one modern virtio input device (a keyboard, a mouse or a
//! tablet) and offers it as a file of event records (protocol in
//! `jarvis_proto::input`): READ gives whole records, waiting for one;
//! WATCH reports when one is there; INFO says what the device is. Badge 1
//! is the device; init holds it and hands it to the display server.
//!
//! The device writes each event into a buffer the driver keeps offered.
//! An interrupt thread waits for the device's interrupt, acknowledges it
//! and wakes the serving thread with a message; all state stays with the
//! serving thread.
//!
//! Started by init with its endpoint (all rights) and the device
//! authority. Init then sends [`CONFIGURE`] with where the registers are
//! and the device's interrupt.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::VecDeque;
use core::sync::atomic::{AtomicU64, Ordering};

use jarvis_proto::file::{self as proto, Error, Kind, Stat};
use jarvis_proto::input::{self, Event, Info};
use jarvis_user::server::{Answer, serve};
use jarvis_user::syscall::MAP_WRITE;
use jarvis_user::watch::Watchers;
use jarvis_user::{
    CapId, MessageBuffer, Received, Rights, cap_delete, cap_derive, exit, irq_wait, map,
    memory_create, recv, reply, reply_save, set_name, thread_create,
};
use jarvis_virtio::{Layout, Queue, Transport, dma_page};

/// `[CONFIGURE, BAR address, BAR size, layout]`, data: the interrupt
/// status offset (`u16`); capability: the interrupt → `[OK, kind]`.
pub const CONFIGURE: u64 = 100;

const MESSAGE_BUFFER: u64 = 0x0000_0020_0000_0000;
const IRQ_MESSAGE_BUFFER: u64 = 0x0000_0020_0001_0000;
const REGISTERS: u64 = 0x0000_0030_0000_0000;
const EVENT_RING: u64 = 0x0000_0030_1000_0000;
const EVENT_PAGE: u64 = 0x0000_0030_1000_2000;
const IRQ_STACK: u64 = 0x0000_0040_0000_0000;
const STACK_PAGES: u64 = 4;

const DEVICE_BADGE: u64 = 1;
const IRQ_BADGE: u64 = 1 << 62;
/// Events the device can have written at once.
const BUFFERS: usize = 64;
/// Events kept for a reader that is behind; older ones go first.
const BACKLOG: usize = 1024;

// Device configuration: what to read (`select`, `subsel`), how long it is
// (`size`), and the answer from offset 8.
const SELECT: u64 = 0;
const SUBSEL: u64 = 1;
const SIZE: u64 = 2;
const ANSWER: u64 = 8;
const ID_NAME: u8 = 0x01;
const EV_BITS: u8 = 0x11;
const ABS_INFO: u8 = 0x12;

static IRQ_ENDPOINT: AtomicU64 = AtomicU64::new(u64::MAX);
static IRQ: AtomicU64 = AtomicU64::new(u64::MAX);
static ISR: AtomicU64 = AtomicU64::new(0);

/// Waits for the device's interrupts: acknowledges each (reading the
/// status) and wakes the serving thread.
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
        if unsafe { jarvis_virtio::read::<u8>(isr) } != 0 {
            let _ = buffer.send(endpoint, [0; 4], None, 0);
        }
    }
}

struct Device {
    transport: Transport,
    queue: Queue,
    /// Physical address of the page holding the event buffers.
    events_phys: u64,
    /// Which buffer a chain's head carries.
    carried: [u8; Queue::MAX as usize],
    info: Info,
}

impl Device {
    fn start(authority: CapId, layout: &Layout) -> Option<Self> {
        let transport = Transport::map(authority, layout, REGISTERS)?;
        transport.negotiate(0)?;
        let queue = Queue::new(&transport, authority, 0, BUFFERS as u16, EVENT_RING)?;
        let events_phys = dma_page(authority, EVENT_PAGE)?;
        let mut device = Self {
            transport,
            queue,
            events_phys,
            carried: [0; Queue::MAX as usize],
            info: Info::new(0, 0, 0, b""),
        };
        device.info = device.read_info();
        for index in 0..BUFFERS.min(device.queue.size() as usize) {
            device.offer(index);
        }
        device.transport.ready();
        device.queue.notify();
        Some(device)
    }

    /// Asks the device configuration: `select` and `subsel`, then the
    /// answer's bytes.
    fn ask(&self, select: u8, subsel: u8, out: &mut [u8; 128]) -> usize {
        self.transport.set_config::<u8>(SELECT, select);
        self.transport.set_config::<u8>(SUBSEL, subsel);
        let size = (self.transport.config::<u8>(SIZE) as usize).min(out.len());
        for (index, byte) in out[..size].iter_mut().enumerate() {
            *byte = self.transport.config::<u8>(ANSWER + index as u64);
        }
        size
    }

    fn read_info(&self) -> Info {
        let mut answer = [0u8; 128];
        let name_len = self.ask(ID_NAME, 0, &mut answer);
        let name = answer;
        let has = |device: &Self, kind: u16| {
            let mut bits = [0u8; 128];
            device.ask(EV_BITS, kind as u8, &mut bits) > 0
        };
        let (kind, max_x, max_y) = if has(self, input::EV_ABS) {
            let axis = |code: u16| {
                let mut info = [0u8; 128];
                // min, max, fuzz, flat, resolution: u32 each.
                if self.ask(ABS_INFO, code as u8, &mut info) >= 8 {
                    u32::from_le_bytes(info[4..8].try_into().unwrap())
                } else {
                    0
                }
            };
            (input::TABLET, axis(input::ABS_X), axis(input::ABS_Y))
        } else if has(self, input::EV_REL) {
            (input::MOUSE, 0, 0)
        } else {
            (input::KEYBOARD, 0, 0)
        };
        // QEMU counts a closing NUL in the name's size.
        let name = &name[..name_len];
        let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
        Info::new(kind, max_x, max_y, name)
    }

    fn offer(&mut self, index: usize) {
        let chain = [(
            self.events_phys + (index * Event::SIZE) as u64,
            Event::SIZE as u32,
            true,
        )];
        if let Some(head) = self.queue.submit(&chain) {
            self.carried[head as usize] = index as u8;
        }
    }

    /// The events the device has written, in order; their buffers are
    /// offered again.
    fn take(&mut self, backlog: &mut VecDeque<Event>) {
        let mut any = false;
        while let Some((head, length)) = self.queue.take_used() {
            let index = self.carried[head as usize] as usize;
            // SAFETY: the event page is mapped; the device is done with
            // this buffer until it is offered again.
            let bytes = unsafe {
                core::slice::from_raw_parts(
                    (EVENT_PAGE + (index * Event::SIZE) as u64) as *const u8,
                    Event::SIZE,
                )
            };
            if length as usize >= Event::SIZE
                && let Some(event) = Event::from_bytes(bytes)
            {
                if backlog.len() >= BACKLOG {
                    backlog.pop_front();
                }
                backlog.push_back(event);
            }
            self.offer(index);
            any = true;
        }
        if any {
            self.queue.notify();
        }
    }
}

struct Driver {
    device: Device,
    events: VecDeque<Event>,
    /// A read waiting for events: the reply and how many bytes it takes.
    waiting: Option<(CapId, usize)>,
    nonblocking: bool,
    watchers: Watchers,
}

impl Driver {
    fn handle(&mut self, buffer: &mut MessageBuffer, request: Received) -> Answer {
        if request.closed {
            return Answer::Later;
        }
        let answer = if request.badge == IRQ_BADGE {
            Answer::Later
        } else {
            match self.request(buffer, &request) {
                Ok(answer) => answer,
                Err(error) => {
                    if let Some(cap) = request.cap {
                        let _ = cap_delete(cap);
                    }
                    Answer::status(error as u64)
                }
            }
        };
        // Whatever woke the driver, the device may have written events.
        self.device.take(&mut self.events);
        if !self.events.is_empty()
            && let Some((reply, max)) = self.waiting.take()
        {
            let n = self.fill(buffer, max);
            let _ = buffer.reply_to(reply, [proto::OK, n as u64, 0, 0], None, n);
            let _ = cap_delete(reply);
        }
        if !self.events.is_empty() {
            self.watchers.ready(proto::READABLE);
        }
        answer
    }

    /// Moves whole records, up to `max` bytes, into the buffer.
    fn fill(&mut self, buffer: &mut MessageBuffer, max: usize) -> usize {
        let records = (max / Event::SIZE).min(self.events.len());
        for index in 0..records {
            let event = self.events.pop_front().expect("counted");
            buffer.data_mut()[index * Event::SIZE..(index + 1) * Event::SIZE]
                .copy_from_slice(&event.to_bytes());
        }
        records * Event::SIZE
    }

    fn request(&mut self, buffer: &mut MessageBuffer, request: &Received) -> Result<Answer, Error> {
        let [op, a, _, _] = request.words;
        match op {
            proto::READ => {
                let max = (a as usize).min(proto::IO_MAX);
                if max < Event::SIZE {
                    return Err(Error::BadRequest);
                }
                self.device.take(&mut self.events);
                if !self.events.is_empty() {
                    let n = self.fill(buffer, max);
                    return Ok(Answer::Reply {
                        words: [proto::OK, n as u64, 0, 0],
                        cap: None,
                        length: n,
                    });
                }
                if self.nonblocking {
                    return Err(Error::WouldBlock);
                }
                if self.waiting.is_some() {
                    return Err(Error::Busy);
                }
                let reply = reply_save().map_err(|_| Error::NoSpace)?;
                self.waiting = Some((reply, max));
                Ok(Answer::Later)
            }
            input::INFO => {
                let bytes = self.device.info.to_bytes();
                buffer.data_mut()[..bytes.len()].copy_from_slice(&bytes);
                Ok(Answer::Reply {
                    words: [proto::OK, 0, 0, 0],
                    cap: None,
                    length: bytes.len(),
                })
            }
            proto::WATCH => {
                let notification = request.cap.ok_or(Error::BadRequest)?;
                self.device.take(&mut self.events);
                let ready = if self.events.is_empty() {
                    0
                } else {
                    proto::READABLE
                };
                let now = self.watchers.watch(a, notification, ready);
                Ok(Answer::words([proto::OK, now, 0, 0]))
            }
            proto::STAT => {
                let stat = Stat {
                    kind: Kind::Terminal as u32,
                    mode: 0o600,
                    links: 1,
                    ..Stat::default()
                };
                buffer.data_mut()[..Stat::SIZE].copy_from_slice(&stat.to_bytes());
                Ok(Answer::Reply {
                    words: [proto::OK, 0, 0, 0],
                    cap: None,
                    length: Stat::SIZE,
                })
            }
            proto::GET_FLAGS => {
                let flags = proto::READ_ACCESS | if self.nonblocking { proto::NONBLOCK } else { 0 };
                Ok(Answer::words([proto::OK, flags, 0, 0]))
            }
            proto::SET_FLAGS => {
                self.nonblocking = a & proto::NONBLOCK != 0;
                Ok(Answer::status(proto::OK))
            }
            _ => Err(Error::NotSupported),
        }
    }
}

fn start_thread(entry: extern "C" fn(u64) -> !, stack: u64) -> Option<()> {
    let memory = memory_create(STACK_PAGES).ok()?;
    map(memory, stack, MAP_WRITE).ok()?;
    thread_create(entry, stack + STACK_PAGES * 4096, 0).ok()?;
    Some(())
}

#[unsafe(no_mangle)]
extern "C" fn _start(_arg: u64, endpoint: u64, authority: u64) -> ! {
    let _ = set_name("virtio-input");
    let (Some(endpoint), Some(authority)) = (CapId::from_raw(endpoint), CapId::from_raw(authority))
    else {
        exit(1)
    };
    let Ok(mut buffer) = MessageBuffer::install(MESSAGE_BUFFER) else {
        exit(2)
    };
    // The first call says where the device is.
    let (device, irq) = loop {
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
        match Device::start(authority, &Layout::unpack(bar, size, packed, isr)) {
            Some(device) => {
                let _ = reply([proto::OK, device.info.kind as u64, 0, 0], None);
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
    let mut driver = Driver {
        device,
        events: VecDeque::new(),
        waiting: None,
        nonblocking: false,
        watchers: Watchers::new(),
    };
    serve(endpoint, &mut buffer, |buffer, request| {
        driver.handle(buffer, request)
    })
}

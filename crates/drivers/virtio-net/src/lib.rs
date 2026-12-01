//! The virtio network driver: Ethernet frames in and out of a modern
//! virtio network device.
//!
//! A library: the network server links it and owns the device, so frames
//! go between driver and TCP/IP stack without a process in between.
//! Received frames land in buffers the driver keeps offered to the
//! device; frames to send are copied into buffers of their own. No
//! offloads are asked for, so every frame is a plain Ethernet frame of at
//! most [`MTU`] bytes plus its header.
#![no_std]

use jarvis_user::CapId;
use jarvis_virtio::{Layout, Queue, Transport, dma_page};

/// The device has a MAC address in its configuration.
const MAC_FEATURE: u64 = 1 << 5;
/// Largest Ethernet frame without its checksum: 1500 bytes of payload
/// and a 14-byte header.
pub const MTU: usize = 1514;
/// The virtio header in front of every frame (with VERSION_1, 12 bytes).
const HEADER: usize = 12;
/// One buffer: a header and a frame, two to a page.
const BUFFER: usize = 2048;
const PAGE: u64 = 4096;
/// Buffers per direction.
const BUFFERS: usize = 64;

const RECEIVE_QUEUE: u16 = 0;
const TRANSMIT_QUEUE: u16 = 1;

/// Where the driver maps what it needs, from a base address the caller
/// chooses: the registers, then the queues, then the buffers.
const REGISTERS: u64 = 0;
const RECEIVE_RING: u64 = 0x100_0000;
const TRANSMIT_RING: u64 = 0x100_2000;
const RECEIVE_BUFFERS: u64 = 0x200_0000;
const TRANSMIT_BUFFERS: u64 = 0x300_0000;

/// Buffers in DMA pages: virtual and physical address of each.
struct Buffers {
    base: u64,
    physical: [u64; BUFFERS],
}

impl Buffers {
    fn new(authority: CapId, base: u64) -> Option<Self> {
        let mut physical = [0; BUFFERS];
        for page in 0..(BUFFERS / 2) as u64 {
            let address = dma_page(authority, base + page * PAGE)?;
            physical[page as usize * 2] = address;
            physical[page as usize * 2 + 1] = address + BUFFER as u64;
        }
        Some(Self { base, physical })
    }

    fn bytes(&mut self, index: usize) -> &mut [u8; BUFFER] {
        // SAFETY: buffer `index` is mapped there for the life of the
        // driver; the device does not touch it while the driver holds it.
        unsafe { &mut *((self.base + (index * BUFFER) as u64) as *mut [u8; BUFFER]) }
    }
}

pub struct Net {
    transport: Transport,
    receive: Queue,
    transmit: Queue,
    received: Buffers,
    sent: Buffers,
    /// Which buffer the descriptor that heads a chain carries.
    receiving: [u8; Queue::MAX as usize],
    sending: [u8; Queue::MAX as usize],
    /// Transmit buffers not with the device, as a stack.
    free: [u8; BUFFERS],
    free_count: usize,
    mac: [u8; 6],
}

impl Net {
    /// Brings the device up with everything mapped from `base` on (some
    /// 64 MiB of address space).
    pub fn start(authority: CapId, layout: &Layout, base: u64) -> Option<Self> {
        let transport = Transport::map(authority, layout, base + REGISTERS)?;
        let features = transport.negotiate(MAC_FEATURE)?;
        let receive = Queue::new(
            &transport,
            authority,
            RECEIVE_QUEUE,
            BUFFERS as u16,
            base + RECEIVE_RING,
        )?;
        let transmit = Queue::new(
            &transport,
            authority,
            TRANSMIT_QUEUE,
            BUFFERS as u16,
            base + TRANSMIT_RING,
        )?;
        let mut mac = [0x52, 0x54, 0, 0x12, 0x34, 0x56];
        if features & MAC_FEATURE != 0 {
            for (index, byte) in mac.iter_mut().enumerate() {
                *byte = transport.config::<u8>(index as u64);
            }
        }
        let mut net = Self {
            received: Buffers::new(authority, base + RECEIVE_BUFFERS)?,
            sent: Buffers::new(authority, base + TRANSMIT_BUFFERS)?,
            transport,
            receive,
            transmit,
            receiving: [0; Queue::MAX as usize],
            sending: [0; Queue::MAX as usize],
            free: core::array::from_fn(|index| index as u8),
            free_count: BUFFERS,
            mac,
        };
        // Every receive buffer the queue has room for is offered at once.
        for index in 0..BUFFERS.min(net.receive.size() as usize) {
            net.offer(index);
        }
        net.transport.ready();
        net.receive.notify();
        Some(net)
    }

    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn offer(&mut self, index: usize) {
        let chain = [(self.received.physical[index], BUFFER as u32, true)];
        if let Some(head) = self.receive.submit(&chain) {
            self.receiving[head as usize] = index as u8;
        }
    }

    /// Hands the next received frame to `f`, then offers its buffer to the
    /// device again. `None` if no frame is waiting.
    pub fn receive<R>(&mut self, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
        let (head, length) = self.receive.take_used()?;
        let index = self.receiving[head as usize] as usize;
        let length = (length as usize).clamp(HEADER, BUFFER);
        let result = f(&self.received.bytes(index)[HEADER..length]);
        self.offer(index);
        self.receive.notify();
        Some(result)
    }

    /// Takes back the buffers of frames the device has sent.
    fn reclaim(&mut self) {
        while let Some((head, _)) = self.transmit.take_used() {
            self.free[self.free_count] = self.sending[head as usize];
            self.free_count += 1;
        }
    }

    /// Whether a frame can be sent now.
    pub fn can_send(&mut self) -> bool {
        self.reclaim();
        self.free_count > 0
    }

    /// Sends a frame of `length` bytes (at most [`MTU`]) that `fill`
    /// writes. Returns `None`, without calling `fill`, when no buffer is
    /// free.
    pub fn send<R>(&mut self, length: usize, fill: impl FnOnce(&mut [u8]) -> R) -> Option<R> {
        if length > MTU || !self.can_send() {
            return None;
        }
        self.free_count -= 1;
        let index = self.free[self.free_count] as usize;
        let buffer = self.sent.bytes(index);
        // No offloads: the header is all zero.
        buffer[..HEADER].fill(0);
        let result = fill(&mut buffer[HEADER..HEADER + length]);
        let chain = [(self.sent.physical[index], (HEADER + length) as u32, false)];
        match self.transmit.submit(&chain) {
            Some(head) => {
                self.sending[head as usize] = index as u8;
                self.transmit.notify();
            }
            None => {
                self.free[self.free_count] = index as u8;
                self.free_count += 1;
            }
        }
        Some(result)
    }

    /// Acknowledges the device's interrupt. Returns whether it was this
    /// device's (the line may be shared).
    pub fn acknowledge(&self) -> bool {
        self.transport.interrupt_status() != 0
    }

    /// Where the interrupt status register is mapped: reading it there
    /// acknowledges an interrupt as [`Self::acknowledge`] does, for a
    /// thread that waits for the interrupt while another uses the device.
    pub fn interrupt_status_address(&self) -> u64 {
        self.transport.interrupt_status_address()
    }
}

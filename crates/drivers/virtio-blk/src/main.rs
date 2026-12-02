//! The virtio block driver.
//!
//! Drives one modern (virtio 1.x) block device over PCI and offers the
//! whole disk as one file in the file protocol (`jarvis_proto::file`):
//! read and write at any byte offset, seek, stat. Badge 1 is the disk;
//! init holds it and hands it to the file system server that uses the
//! disk.
//!
//! Started by init with its endpoint (all rights) and the device
//! authority. Init then sends one [`CONFIGURE`] call saying where the
//! device's registers are; only then does the driver serve.
//!
//! Requests complete by polling the used ring; the device is asked not
//! to interrupt.
#![no_std]
#![no_main]

extern crate alloc;

use jarvis_proto::block;
use jarvis_proto::file::{self as proto, Error, Kind, Stat};
use jarvis_user::server::{Answer, serve};
use jarvis_user::{CapId, MessageBuffer, Received, exit, memory_physical, recv, reply, set_name};
use jarvis_virtio::{Layout, Queue, Transport, dma_page, read, write};

/// The configuration call: `[CONFIGURE, BAR address, BAR size, layout]`,
/// where layout packs the offsets of the common configuration (bits
/// 0-15), the notify area (16-31), the device configuration (32-47) and
/// the notify offset multiplier (48-63).
pub const CONFIGURE: u64 = 100;

const MESSAGE_BUFFER: u64 = 0x0000_0020_0000_0000;
const REGISTERS: u64 = 0x0000_0030_0000_0000;
const QUEUE_PAGES: u64 = 0x0000_0030_1000_0000;
const REQUEST_PAGE: u64 = 0x0000_0030_1000_2000;
const DATA_PAGE: u64 = 0x0000_0030_1000_3000;

const SECTOR: u64 = 512;

// Request types.
const IN: u32 = 0;
const OUT: u32 = 1;

struct Device {
    queue: Queue,
    /// Sectors on the disk.
    capacity: u64,
    /// Physical addresses of the DMA pages.
    request_phys: u64,
    data_phys: u64,
}

impl Device {
    /// Brings the device up: features, one queue, driver ready.
    fn start(authority: CapId, layout: &Layout) -> Option<Self> {
        let transport = Transport::map(authority, layout, REGISTERS)?;
        transport.negotiate(0)?;
        // Room for a request with a header, the most data pages one can
        // carry, and a status byte.
        let queue = Queue::new(&transport, authority, 0, Queue::MAX, QUEUE_PAGES)?;
        if queue.size() < 3 {
            return None;
        }
        // Polled: no interrupts, which would hold a shared line raised.
        queue.quiet();
        let request_phys = dma_page(authority, REQUEST_PAGE)?;
        let data_phys = dma_page(authority, DATA_PAGE)?;
        transport.ready();
        Some(Self {
            capacity: transport.config::<u64>(0),
            queue,
            request_phys,
            data_phys,
        })
    }

    /// Moves `count` sectors (at most a page) between the data page and
    /// the disk, from `sector` on.
    fn transfer(&mut self, kind: u32, sector: u64, count: u64) -> Result<(), Error> {
        if count * SECTOR > 4096 {
            return Err(Error::BadRequest);
        }
        let page = [self.data_phys];
        self.transfer_pages(kind, sector, count, &page)
    }

    /// Moves `count` sectors between the disk, from `sector` on, and the
    /// pages at the physical addresses in `pages`, in order.
    fn transfer_pages(
        &mut self,
        kind: u32,
        sector: u64,
        count: u64,
        pages: &[u64],
    ) -> Result<(), Error> {
        let bytes = count * SECTOR;
        let needed = bytes.div_ceil(4096) as usize;
        if count == 0
            || sector
                .checked_add(count)
                .is_none_or(|end| end > self.capacity)
            || needed > pages.len()
            || needed + 2 > self.queue.size() as usize
        {
            return Err(Error::BadRequest);
        }
        // SAFETY: the request page is mapped and shared only with the
        // device, which reads it after the notification.
        unsafe {
            // Header: type, reserved, sector. Status byte after it.
            write::<u32>(REQUEST_PAGE, kind);
            write::<u32>(REQUEST_PAGE + 4, 0);
            write::<u64>(REQUEST_PAGE + 8, sector);
            write::<u8>(REQUEST_PAGE + 16, 0xff);
        }
        // One descriptor per page: the pages need not be contiguous.
        let mut chain = alloc::vec::Vec::with_capacity(needed + 2);
        chain.push((self.request_phys, 16, false));
        for (index, &page) in pages[..needed].iter().enumerate() {
            let length = (bytes - index as u64 * 4096).min(4096) as u32;
            chain.push((page, length, kind == IN));
        }
        chain.push((self.request_phys + 16, 1, true));
        self.queue.run(&chain).ok_or(Error::BadRequest)?;
        // SAFETY: as above; the device has written the status.
        match unsafe { read::<u8>(REQUEST_PAGE + 16) } {
            0 => Ok(()),
            _ => Err(Error::NoSpace),
        }
    }

    fn data(&self) -> &'static mut [u8; 4096] {
        // SAFETY: the data page is mapped for the life of the driver and
        // only touched between requests.
        unsafe { &mut *(DATA_PAGE as *mut [u8; 4096]) }
    }

    fn size(&self) -> u64 {
        self.capacity * SECTOR
    }
}

struct Driver {
    device: Device,
    /// The disk file's position.
    position: u64,
    /// The device authority, for the physical addresses of shared memory.
    authority: CapId,
    /// Physical addresses of the client's shared pages, once attached.
    shared: alloc::vec::Vec<u64>,
}

impl Driver {
    fn handle(&mut self, buffer: &mut MessageBuffer, request: Received) -> Answer {
        if request.closed {
            return Answer::Later;
        }
        match self.request(buffer, &request) {
            Ok(answer) => answer,
            Err(error) => Answer::status(error as u64),
        }
    }

    fn request(&mut self, buffer: &mut MessageBuffer, request: &Received) -> Result<Answer, Error> {
        let [op, a, b, _] = request.words;
        match op {
            block::ATTACH => {
                let memory = request.cap.ok_or(Error::BadRequest)?;
                let pages = jarvis_user::memory_size(memory).map_err(|_| Error::BadRequest)?;
                if pages == 0 || pages > block::SHARED_PAGES || !self.shared.is_empty() {
                    let _ = jarvis_user::cap_delete(memory);
                    return Err(Error::BadRequest);
                }
                // The memory stays the client's; the driver only keeps its
                // capability so the pages stay where the device expects
                // them, and their addresses.
                let mut shared = alloc::vec::Vec::new();
                for page in 0..pages {
                    let address = memory_physical(self.authority, memory, page)
                        .map_err(|_| Error::NotPermitted)?;
                    shared.push(address);
                }
                self.shared = shared;
                Ok(Answer::status(proto::OK))
            }
            block::READ_BLOCKS | block::WRITE_BLOCKS => {
                if self.shared.is_empty() {
                    return Err(Error::BadRequest);
                }
                let kind = if op == block::READ_BLOCKS { IN } else { OUT };
                let shared = core::mem::take(&mut self.shared);
                let result = self.device.transfer_pages(kind, a, b, &shared);
                self.shared = shared;
                result?;
                Ok(Answer::status(proto::OK))
            }
            proto::READ => {
                let want = (a as usize).min(proto::IO_MAX);
                let end = (self.position + want as u64).min(self.device.size());
                let mut done = 0;
                while self.position + (done as u64) < end {
                    let at = self.position + done as u64;
                    let sector = at / SECTOR;
                    let within = (at % SECTOR) as usize;
                    let sectors = (4096 / SECTOR).min(self.device.capacity - sector);
                    self.device.transfer(IN, sector, sectors)?;
                    let available = (sectors * SECTOR) as usize - within;
                    let n = available.min((end - at) as usize);
                    buffer.data_mut()[done..done + n]
                        .copy_from_slice(&self.device.data()[within..within + n]);
                    done += n;
                }
                self.position += done as u64;
                Ok(Answer::Reply {
                    words: [proto::OK, done as u64, 0, 0],
                    cap: None,
                    length: done,
                })
            }
            proto::WRITE => {
                let data = &buffer.data()[..request.length];
                if self.position + data.len() as u64 > self.device.size() {
                    return Err(Error::NoSpace);
                }
                let mut done = 0;
                while done < data.len() {
                    let at = self.position + done as u64;
                    let sector = at / SECTOR;
                    let within = (at % SECTOR) as usize;
                    let n = (4096 - within).min(data.len() - done);
                    let sectors = ((within + n) as u64).div_ceil(SECTOR);
                    // Partial sectors are read first, so the rest stays.
                    if within != 0 || !n.is_multiple_of(SECTOR as usize) {
                        self.device.transfer(IN, sector, sectors)?;
                    }
                    self.device.data()[within..within + n].copy_from_slice(&data[done..done + n]);
                    self.device.transfer(OUT, sector, sectors)?;
                    done += n;
                }
                self.position += done as u64;
                Ok(Answer::words([proto::OK, done as u64, 0, 0]))
            }
            proto::SEEK => {
                let base = match b {
                    proto::SEEK_SET => 0,
                    proto::SEEK_CUR => self.position as i64,
                    proto::SEEK_END => self.device.size() as i64,
                    _ => return Err(Error::BadRequest),
                };
                let position = base
                    .checked_add(a as i64)
                    .filter(|&p| p >= 0)
                    .ok_or(Error::BadRequest)?;
                self.position = position as u64;
                Ok(Answer::words([proto::OK, position as u64, 0, 0]))
            }
            proto::STAT => {
                let stat = Stat {
                    kind: Kind::File as u32,
                    mode: 0o600,
                    size: self.device.size(),
                    inode: 1,
                    links: 1,
                    modified: 0,
                    uid: 0,
                    gid: 0,
                };
                buffer.data_mut()[..Stat::SIZE].copy_from_slice(&stat.to_bytes());
                Ok(Answer::Reply {
                    words: [proto::OK, 0, 0, 0],
                    cap: None,
                    length: Stat::SIZE,
                })
            }
            proto::GET_FLAGS => Ok(Answer::words([
                proto::OK,
                proto::READ_ACCESS | proto::WRITE_ACCESS,
                0,
                0,
            ])),
            // A disk never makes a reader or writer wait.
            proto::WATCH => {
                if let Some(cap) = request.cap {
                    let _ = jarvis_user::cap_delete(cap);
                }
                Ok(Answer::words([
                    proto::OK,
                    a & (proto::READABLE | proto::WRITABLE),
                    0,
                    0,
                ]))
            }
            _ => Err(Error::NotSupported),
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start(_arg: u64, endpoint: u64, authority: u64) -> ! {
    let _ = set_name("virtio-blk");
    let (Some(endpoint), Some(authority)) = (CapId::from_raw(endpoint), CapId::from_raw(authority))
    else {
        exit(1)
    };
    let Ok(mut buffer) = MessageBuffer::install(MESSAGE_BUFFER) else {
        exit(2)
    };
    // The first call says where the device is.
    let device = loop {
        let Ok(request) = recv(endpoint) else {
            continue;
        };
        let [op, bar, size, layout] = request.words;
        if op != CONFIGURE {
            let _ = reply([Error::BadRequest as u64, 0, 0, 0], None);
            continue;
        }
        match Device::start(authority, &Layout::unpack(bar, size, layout, 0)) {
            Some(device) => {
                let _ = reply([proto::OK, device.capacity, 0, 0], None);
                break device;
            }
            None => {
                let _ = reply([Error::NotSupported as u64, 0, 0, 0], None);
                exit(3)
            }
        }
    };
    let mut driver = Driver {
        device,
        position: 0,
        authority,
        shared: alloc::vec::Vec::new(),
    };
    serve(endpoint, &mut buffer, |buffer, request| {
        driver.handle(buffer, request)
    })
}

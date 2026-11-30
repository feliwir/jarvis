//! A stream of bytes, as for a Unix pipe.

use core::marker::PhantomData;
use core::sync::atomic::{AtomicU32, Ordering, fence};

use crate::{Closed, Waker};

#[repr(C)]
struct Header {
    /// Bytes written so far. Wraps.
    written: AtomicU32,
    /// Bytes read so far. Wraps.
    read: AtomicU32,
    reader_waiting: AtomicU32,
    writer_waiting: AtomicU32,
    writer_closed: AtomicU32,
    reader_closed: AtomicU32,
}

/// One end's view of a byte stream in shared memory: one writer, one
/// reader.
pub struct Pipe<'a> {
    header: &'a Header,
    data: *mut u8,
    /// Size of the data area minus one; the size is a power of two.
    mask: u32,
    _memory: PhantomData<&'a [u8]>,
}

// SAFETY: as for `Ring`.
unsafe impl Send for Pipe<'_> {}

impl<'a> Pipe<'a> {
    /// How many bytes a pipe in `bytes` of memory buffers.
    pub const fn capacity_for(bytes: usize) -> u32 {
        let space = bytes.saturating_sub(size_of::<Header>());
        if space == 0 {
            0
        } else {
            let space = if space > 1 << 31 {
                1 << 31
            } else {
                space as u32
            };
            1 << (31 - space.leading_zeros())
        }
    }

    /// Sets up an empty pipe in `memory`.
    ///
    /// # Safety
    /// As for [`attach`](Self::attach).
    pub unsafe fn create(memory: *mut u8, bytes: usize) -> Option<Self> {
        // SAFETY: forwarded to the caller.
        let pipe = unsafe { Self::attach(memory, bytes)? };
        let header = pipe.header;
        for word in [
            &header.written,
            &header.read,
            &header.reader_waiting,
            &header.writer_waiting,
        ] {
            word.store(0, Ordering::Relaxed);
        }
        header.reader_closed.store(0, Ordering::Relaxed);
        header.writer_closed.store(0, Ordering::Release);
        Some(pipe)
    }

    /// Views a pipe someone has set up in `memory`.
    ///
    /// # Safety
    /// `memory` must be valid for reads and writes of `bytes` for `'a`,
    /// and accessed by nothing but `Pipe`s.
    pub unsafe fn attach(memory: *mut u8, bytes: usize) -> Option<Self> {
        let capacity = Self::capacity_for(bytes);
        if capacity == 0 || !(memory as usize).is_multiple_of(align_of::<Header>()) {
            return None;
        }
        // SAFETY: the header fits and is aligned; the data follows it.
        unsafe {
            Some(Self {
                header: &*(memory as *const Header),
                data: memory.add(size_of::<Header>()),
                mask: capacity - 1,
                _memory: PhantomData,
            })
        }
    }

    pub fn capacity(&self) -> u32 {
        self.mask + 1
    }

    /// Bytes waiting to be read.
    fn buffered(&self) -> u32 {
        let written = self.header.written.load(Ordering::Acquire);
        let read = self.header.read.load(Ordering::Acquire);
        written.wrapping_sub(read).min(self.capacity())
    }

    /// Copies `len` bytes between the data area at `position` and `outside`,
    /// in up to two pieces where the area wraps.
    ///
    /// # Safety
    /// `outside` must be valid for `len` bytes, and `len` at most the
    /// capacity.
    unsafe fn copy(&self, position: u32, outside: *mut u8, len: usize, into_pipe: bool) {
        let start = (position & self.mask) as usize;
        let first = len.min(self.capacity() as usize - start);
        // SAFETY: both pieces stay within the data area and `outside`.
        unsafe {
            for (offset, at, count) in [(0, start, first), (first, 0, len - first)] {
                if into_pipe {
                    core::ptr::copy_nonoverlapping(outside.add(offset), self.data.add(at), count);
                } else {
                    core::ptr::copy_nonoverlapping(self.data.add(at), outside.add(offset), count);
                }
            }
        }
    }

    // ---- writer ----

    /// Writes as much of `bytes` as fits now. Returns how much that was.
    pub fn try_write(&self, bytes: &[u8]) -> Result<usize, Closed> {
        if self.header.reader_closed.load(Ordering::Acquire) != 0 {
            return Err(Closed);
        }
        let written = self.header.written.load(Ordering::Relaxed);
        let free = self.capacity() - self.buffered();
        let len = bytes.len().min(free as usize);
        // SAFETY: `len` fits the free space, which the reader does not
        // touch until `written` moves past it.
        unsafe { self.copy(written, bytes.as_ptr().cast_mut(), len, true) };
        self.header
            .written
            .store(written.wrapping_add(len as u32), Ordering::Release);
        Ok(len)
    }

    /// Writes all of `bytes`, sleeping while the pipe is full. Fails if the
    /// reader closes its end first.
    pub fn write(&self, bytes: &[u8], waker: &impl Waker) -> Result<(), Closed> {
        let mut rest = bytes;
        loop {
            let done = self.try_write(rest)?;
            if done > 0 {
                fence(Ordering::SeqCst);
                if self.header.reader_waiting.swap(0, Ordering::AcqRel) != 0 {
                    waker.wake(&self.header.written);
                }
            }
            rest = &rest[done..];
            if rest.is_empty() {
                return Ok(());
            }
            let read = self.header.read.load(Ordering::Acquire);
            self.header.writer_waiting.store(1, Ordering::Relaxed);
            fence(Ordering::SeqCst);
            let full = self.buffered() == self.capacity();
            if full && self.header.reader_closed.load(Ordering::Acquire) == 0 {
                waker.wait(&self.header.read, read);
            }
            self.header.writer_waiting.store(0, Ordering::Relaxed);
        }
    }

    /// Closes the writing end: once the reader has taken what is left, it
    /// sees the end of the stream.
    pub fn close_write(&self, waker: &impl Waker) {
        self.header.writer_closed.store(1, Ordering::Release);
        waker.wake(&self.header.written);
    }

    // ---- reader ----

    /// Reads what is there now, up to `buffer.len()` bytes.
    pub fn try_read(&self, buffer: &mut [u8]) -> usize {
        let read = self.header.read.load(Ordering::Relaxed);
        let len = buffer.len().min(self.buffered() as usize);
        // SAFETY: `len` bytes are buffered, and the writer does not touch
        // them until `read` moves past them.
        unsafe { self.copy(read, buffer.as_mut_ptr(), len, false) };
        self.header
            .read
            .store(read.wrapping_add(len as u32), Ordering::Release);
        len
    }

    /// Reads at least one byte, sleeping until there is one. Returns 0 at
    /// the end of the stream.
    pub fn read(&self, buffer: &mut [u8], waker: &impl Waker) -> usize {
        if buffer.is_empty() {
            return 0;
        }
        loop {
            let done = self.try_read(buffer);
            if done > 0 {
                fence(Ordering::SeqCst);
                if self.header.writer_waiting.load(Ordering::Relaxed) != 0 {
                    waker.wake(&self.header.read);
                }
                return done;
            }
            if self.header.writer_closed.load(Ordering::Acquire) != 0 {
                // Bytes written just before closing are still there.
                return self.try_read(buffer);
            }
            let written = self.header.written.load(Ordering::Acquire);
            self.header.reader_waiting.store(1, Ordering::Relaxed);
            fence(Ordering::SeqCst);
            if self.buffered() == 0 && self.header.writer_closed.load(Ordering::Acquire) == 0 {
                waker.wait(&self.header.written, written);
            }
            self.header.reader_waiting.store(0, Ordering::Relaxed);
        }
    }

    /// Closes the reading end: further writes fail.
    pub fn close_read(&self, waker: &impl Waker) {
        self.header.reader_closed.store(1, Ordering::Release);
        waker.wake(&self.header.read);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::boxed::Box;
    use std::thread;
    use std::vec;
    use std::vec::Vec;

    struct Yield;

    impl Waker for Yield {
        fn wait(&self, word: &AtomicU32, value: u32) {
            if word.load(Ordering::Acquire) == value {
                thread::yield_now();
            }
        }
        fn wake(&self, _word: &AtomicU32) {}
    }

    fn memory(bytes: usize) -> usize {
        Box::leak(vec![0u64; bytes / 8].into_boxed_slice()).as_mut_ptr() as usize
    }

    #[test]
    fn wraps_around_and_keeps_order() {
        let base = memory(256);
        let pipe = unsafe { Pipe::create(base as *mut u8, 256) }.unwrap();
        assert_eq!(pipe.capacity(), 128);
        let mut out = [0u8; 100];
        for round in 0..50u8 {
            let data: Vec<u8> = (0..100).map(|i| round.wrapping_add(i)).collect();
            assert_eq!(pipe.try_write(&data), Ok(100));
            assert_eq!(pipe.try_read(&mut out), 100);
            assert_eq!(&out[..], &data[..]);
        }
    }

    #[test]
    fn partial_writes_when_full() {
        let base = memory(256);
        let pipe = unsafe { Pipe::create(base as *mut u8, 256) }.unwrap();
        assert_eq!(pipe.try_write(&[1; 100]), Ok(100));
        assert_eq!(pipe.try_write(&[2; 100]), Ok(28));
        assert_eq!(pipe.try_write(&[3; 1]), Ok(0));
    }

    #[test]
    fn end_of_stream_after_the_last_bytes() {
        let base = memory(256);
        let pipe = unsafe { Pipe::create(base as *mut u8, 256) }.unwrap();
        pipe.write(b"bye", &Yield).unwrap();
        pipe.close_write(&Yield);
        let mut buffer = [0u8; 8];
        assert_eq!(pipe.read(&mut buffer, &Yield), 3);
        assert_eq!(&buffer[..3], b"bye");
        assert_eq!(pipe.read(&mut buffer, &Yield), 0);
    }

    #[test]
    fn writing_to_a_closed_reader_fails() {
        let base = memory(256);
        let pipe = unsafe { Pipe::create(base as *mut u8, 256) }.unwrap();
        pipe.close_read(&Yield);
        assert_eq!(pipe.write(b"x", &Yield), Err(Closed));
    }

    #[test]
    fn two_threads_stream_a_megabyte() {
        let base = memory(4096);
        let pipe = unsafe { Pipe::create(base as *mut u8, 4096) }.unwrap();
        let writer = thread::spawn(move || {
            let pipe = unsafe { Pipe::attach(base as *mut u8, 4096) }.unwrap();
            let data: Vec<u8> = (0..1 << 20).map(|i: u32| (i * 7 % 251) as u8).collect();
            for chunk in data.chunks(1000) {
                pipe.write(chunk, &Yield).unwrap();
            }
            pipe.close_write(&Yield);
        });
        let mut received = Vec::new();
        let mut buffer = [0u8; 777];
        loop {
            let n = pipe.read(&mut buffer, &Yield);
            if n == 0 {
                break;
            }
            received.extend_from_slice(&buffer[..n]);
        }
        writer.join().unwrap();
        assert_eq!(received.len(), 1 << 20);
        assert!(
            received
                .iter()
                .enumerate()
                .all(|(i, &b)| b == (i as u32 * 7 % 251) as u8)
        );
    }
}

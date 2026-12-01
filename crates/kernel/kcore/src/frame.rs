//! Physical frame allocator.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// The frame number lies beyond the memory this allocator tracks.
    OutOfRange,
    /// The frame is already free.
    DoubleFree,
}

/// Tracks which physical frames are free, one bit per frame.
///
/// Frames are named by number (physical address divided by the frame size),
/// starting at 0. The caller supplies the bitmap storage, so this works
/// before any heap exists.
pub struct FrameBitmap<'a> {
    /// A set bit means the frame is free.
    words: &'a mut [u64],
    frames: usize,
    free: usize,
    /// Word index where the last allocation succeeded.
    hint: usize,
}

impl<'a> FrameBitmap<'a> {
    /// Number of `u64` words needed to track `frames` frames.
    pub const fn words_for(frames: usize) -> usize {
        frames.div_ceil(64)
    }

    /// Creates an allocator tracking `frames` frames, all marked used.
    ///
    /// # Panics
    /// If `words` is shorter than [`words_for(frames)`](Self::words_for).
    pub fn new(words: &'a mut [u64], frames: usize) -> Self {
        assert!(
            words.len() >= Self::words_for(frames),
            "bitmap storage too small"
        );
        words.fill(0);
        Self {
            words,
            frames,
            free: 0,
            hint: 0,
        }
    }

    pub fn free_count(&self) -> usize {
        self.free
    }

    /// Marks `count` frames starting at `start` as free. Frames beyond the
    /// tracked range are ignored.
    pub fn mark_free(&mut self, start: usize, count: usize) {
        for frame in start..start.saturating_add(count).min(self.frames) {
            if !self.is_free(frame) {
                self.words[frame / 64] |= 1 << (frame % 64);
                self.free += 1;
            }
        }
    }

    /// Marks `count` frames starting at `start` as used.
    pub fn mark_used(&mut self, start: usize, count: usize) {
        for frame in start..start.saturating_add(count).min(self.frames) {
            if self.is_free(frame) {
                self.words[frame / 64] &= !(1 << (frame % 64));
                self.free -= 1;
            }
        }
    }

    /// Takes a free frame. Its contents are whatever was there before.
    pub fn alloc(&mut self) -> Option<usize> {
        let len = Self::words_for(self.frames);
        let index = (0..len)
            .map(|i| (self.hint + i) % len)
            .find(|&i| self.words[i] != 0)?;
        let bit = self.words[index].trailing_zeros() as usize;
        self.words[index] &= !(1 << bit);
        self.free -= 1;
        self.hint = index;
        Some(index * 64 + bit)
    }

    pub fn free(&mut self, frame: usize) -> Result<(), FrameError> {
        if frame >= self.frames {
            return Err(FrameError::OutOfRange);
        }
        if self.is_free(frame) {
            return Err(FrameError::DoubleFree);
        }
        self.words[frame / 64] |= 1 << (frame % 64);
        self.free += 1;
        Ok(())
    }

    fn is_free(&self, frame: usize) -> bool {
        self.words[frame / 64] & (1 << (frame % 64)) != 0
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn starts_with_nothing_free() {
        let mut words = [u64::MAX; 2];
        let mut frames = FrameBitmap::new(&mut words, 100);
        assert_eq!(frames.free_count(), 0);
        assert_eq!(frames.alloc(), None);
    }

    #[test]
    fn allocates_each_free_frame_once() {
        let mut words = [0; 2];
        let mut frames = FrameBitmap::new(&mut words, 100);
        frames.mark_free(10, 80);
        let mut seen = BTreeSet::new();
        while let Some(frame) = frames.alloc() {
            assert!((10..90).contains(&frame));
            assert!(seen.insert(frame), "frame {frame} handed out twice");
        }
        assert_eq!(seen.len(), 80);
        assert_eq!(frames.free_count(), 0);
    }

    #[test]
    fn never_allocates_past_the_tracked_range() {
        let mut words = [0; 2];
        let mut frames = FrameBitmap::new(&mut words, 70);
        frames.mark_free(0, usize::MAX);
        assert_eq!(frames.free_count(), 70);
        while let Some(frame) = frames.alloc() {
            assert!(frame < 70);
        }
    }

    #[test]
    fn marking_is_idempotent() {
        let mut words = [0; 1];
        let mut frames = FrameBitmap::new(&mut words, 64);
        frames.mark_free(0, 10);
        frames.mark_free(5, 10);
        assert_eq!(frames.free_count(), 15);
        frames.mark_used(0, 3);
        frames.mark_used(0, 3);
        assert_eq!(frames.free_count(), 12);
    }

    #[test]
    fn freed_frame_is_reused() {
        let mut words = [0; 1];
        let mut frames = FrameBitmap::new(&mut words, 64);
        frames.mark_free(7, 1);
        assert_eq!(frames.alloc(), Some(7));
        assert_eq!(frames.alloc(), None);
        assert_eq!(frames.free(7), Ok(()));
        assert_eq!(frames.alloc(), Some(7));
    }

    #[test]
    fn rejects_bad_frees() {
        let mut words = [0; 1];
        let mut frames = FrameBitmap::new(&mut words, 64);
        frames.mark_free(0, 1);
        assert_eq!(frames.free(0), Err(FrameError::DoubleFree));
        assert_eq!(frames.free(64), Err(FrameError::OutOfRange));
        assert_eq!(frames.free_count(), 1);
    }
}

//! Where frames go: the framebuffer, or (on a development machine) only
//! memory.

use std::os::fd::OwnedFd;

use gfx::Canvas;

/// Where the desktop maps the framebuffer: above what the C library
/// hands out (up to 0x6000_0000_0000).
#[cfg(target_os = "redox")]
const FRAMEBUFFER_ADDRESS: u64 = 0x0000_6800_0000_0000;

pub struct Screen {
    pub width: u32,
    pub height: u32,
    /// The frame as drawn, without the pointer: BGRA, `width * 4` bytes
    /// per line.
    back: Vec<u8>,
    /// The framebuffer, if there is one: its pixels and line length.
    framebuffer: Option<(&'static mut [u8], usize)>,
    /// The pointer's picture (premultiplied BGRA), its size, and where its
    /// tip is in it.
    cursor: Vec<u8>,
    cursor_size: (usize, usize),
    hotspot: (i32, i32),
    /// Where the pointer's picture is on the framebuffer now (top left).
    cursor_at: Option<(i32, i32)>,
}

impl Screen {
    /// The framebuffer init handed over, or a screen in memory with
    /// `DESKTOP_HEADLESS=WxH`.
    pub fn open() -> Result<Self, String> {
        if let Ok(size) = std::env::var("DESKTOP_HEADLESS") {
            let (width, height) = size
                .split_once('x')
                .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                .ok_or("DESKTOP_HEADLESS must be WIDTHxHEIGHT")?;
            return Ok(Self::new(width, height, None));
        }
        Self::framebuffer()
    }

    fn new(width: u32, height: u32, framebuffer: Option<(&'static mut [u8], usize)>) -> Self {
        Self {
            width,
            height,
            back: vec![0; width as usize * height as usize * 4],
            framebuffer,
            cursor: Vec::new(),
            cursor_size: (0, 0),
            hotspot: (0, 0),
            cursor_at: None,
        }
    }

    #[cfg(target_os = "redox")]
    fn framebuffer() -> Result<Self, String> {
        let geometry = std::env::var("JARVIS_FRAMEBUFFER").map_err(|_| "no JARVIS_FRAMEBUFFER")?;
        let numbers: Vec<u64> = geometry
            .split(',')
            .map(|n| {
                n.parse()
                    .map_err(|_| "JARVIS_FRAMEBUFFER is width,height,pitch,bpp")
            })
            .collect::<Result<_, _>>()?;
        let [width, height, pitch, bpp] = numbers[..] else {
            return Err("JARVIS_FRAMEBUFFER is width,height,pitch,bpp".into());
        };
        if bpp != 32 {
            return Err(format!("{bpp} bits per pixel; only 32 are drawn"));
        }
        let memory =
            jarvis_native::slot(jarvis_native::SLOT_FRAMEBUFFER).ok_or("no framebuffer")?;
        use jarvis_native::syscall::{MAP_WRITE, MAP_WRITE_COMBINE};
        jarvis_native::map(memory, FRAMEBUFFER_ADDRESS, MAP_WRITE | MAP_WRITE_COMBINE)
            .map_err(|e| format!("mapping the framebuffer: {e:?}"))?;
        // SAFETY: mapped just above, writable, at least pitch * height bytes,
        // and nothing else in this process uses it.
        let pixels = unsafe {
            std::slice::from_raw_parts_mut(
                FRAMEBUFFER_ADDRESS as *mut u8,
                (pitch * height) as usize,
            )
        };
        Ok(Self::new(
            width as u32,
            height as u32,
            Some((pixels, pitch as usize)),
        ))
    }

    #[cfg(not(target_os = "redox"))]
    fn framebuffer() -> Result<Self, String> {
        Err("no framebuffer here; set DESKTOP_HEADLESS=WIDTHxHEIGHT".into())
    }

    /// The pointer's picture: premultiplied BGRA, `width` by `height`,
    /// its tip at `hotspot`.
    pub fn set_cursor(&mut self, bgra: Vec<u8>, width: usize, height: usize, hotspot: (i32, i32)) {
        self.cursor = bgra;
        self.cursor_size = (width, height);
        self.hotspot = hotspot;
    }

    /// Renders `canvas` and shows it, with the pointer at `pointer`.
    pub fn present(&mut self, canvas: &mut Canvas, pointer: (i32, i32)) {
        let stride = self.width as usize * 4;
        canvas.finish_bgra(&mut self.back, stride);
        if let Some((pixels, pitch)) = &mut self.framebuffer {
            for (y, line) in self.back.chunks_exact(stride).enumerate() {
                pixels[y * *pitch..y * *pitch + stride].copy_from_slice(line);
            }
        }
        self.cursor_at = None;
        self.move_cursor(pointer);
    }

    /// Renders `canvas`, a frame of `region` only (see
    /// `Canvas::begin_region`), into the frame and shows that part, with
    /// the pointer at `pointer`.
    pub fn present_region(&mut self, canvas: &mut Canvas, region: gfx::Rect, pointer: (i32, i32)) {
        let stride = self.width as usize * 4;
        let (x0, y0) = (region.x0.max(0.0) as usize, region.y0.max(0.0) as usize);
        let x1 = (region.x1 as usize).min(self.width as usize);
        let y1 = (region.y1 as usize).min(self.height as usize);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        canvas.finish_bgra(&mut self.back[y0 * stride + x0 * 4..], stride);
        if let Some((pixels, pitch)) = &mut self.framebuffer {
            for y in y0..y1 {
                pixels[y * *pitch + x0 * 4..y * *pitch + x1 * 4]
                    .copy_from_slice(&self.back[y * stride + x0 * 4..y * stride + x1 * 4]);
            }
        }
        // The pointer, if the region covered it.
        let at = (pointer.0 - self.hotspot.0, pointer.1 - self.hotspot.1);
        let (cw, ch) = (self.cursor_size.0 as i32, self.cursor_size.1 as i32);
        let covered = self.cursor_at.is_none_or(|(x, y)| {
            x < x1 as i32 && x + cw > x0 as i32 && y < y1 as i32 && y + ch > y0 as i32
        });
        if covered || self.cursor_at != Some(at) {
            if let Some(old) = self.cursor_at.take()
                && !covered
            {
                self.blit(old, false);
            }
            self.blit(at, true);
            self.cursor_at = Some(at);
        }
    }

    /// Moves the pointer to `pointer` without drawing the frame again: the
    /// pixels under its old place come back from the frame, and it is
    /// drawn over the frame at the new one.
    pub fn move_cursor(&mut self, pointer: (i32, i32)) {
        let at = (pointer.0 - self.hotspot.0, pointer.1 - self.hotspot.1);
        if self.framebuffer.is_none() || self.cursor_at == Some(at) {
            return;
        }
        if let Some(old) = self.cursor_at.take() {
            self.blit(old, false);
        }
        self.blit(at, true);
        self.cursor_at = Some(at);
    }

    /// Copies the frame's pixels under the pointer's picture at `at` to
    /// the framebuffer, with the picture over them if `with_cursor`.
    fn blit(&mut self, at: (i32, i32), with_cursor: bool) {
        let Some((pixels, pitch)) = &mut self.framebuffer else {
            return;
        };
        let (width, height) = (self.width as i32, self.height as i32);
        let (cw, ch) = self.cursor_size;
        for row in 0..ch as i32 {
            let y = at.1 + row;
            if y < 0 || y >= height {
                continue;
            }
            for column in 0..cw as i32 {
                let x = at.0 + column;
                if x < 0 || x >= width {
                    continue;
                }
                let from = (y as usize * width as usize + x as usize) * 4;
                let to = y as usize * *pitch + x as usize * 4;
                let mut pixel = [
                    self.back[from],
                    self.back[from + 1],
                    self.back[from + 2],
                    self.back[from + 3],
                ];
                if with_cursor {
                    let c = (row as usize * cw + column as usize) * 4;
                    let sprite = &self.cursor[c..c + 4];
                    let keep = 255 - sprite[3] as u32;
                    for channel in 0..4 {
                        pixel[channel] = (sprite[channel] as u32
                            + (pixel[channel] as u32 * keep + 127) / 255)
                            .min(255) as u8;
                    }
                }
                pixels[to..to + 4].copy_from_slice(&pixel);
            }
        }
    }

    /// The last frame as RGBA, for screenshots.
    pub fn rgba(&self) -> Vec<u8> {
        let mut out = self.back.clone();
        for pixel in out.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        out
    }
}

/// A new, empty memory file.
#[cfg(not(target_os = "redox"))]
pub fn memory_file() -> std::io::Result<OwnedFd> {
    Ok(rustix::fs::memfd_create(
        "jarvis-desktop",
        rustix::fs::MemfdFlags::CLOEXEC,
    )?)
}

/// A new, empty memory file: Jarvis's C library has `memfd_create`, which
/// rustix offers only on Linux.
#[cfg(target_os = "redox")]
pub fn memory_file() -> std::io::Result<OwnedFd> {
    use std::os::fd::FromRawFd;
    unsafe extern "C" {
        fn memfd_create(name: *const std::ffi::c_char, flags: std::ffi::c_uint) -> std::ffi::c_int;
    }
    // SAFETY: a NUL-terminated name; the result is a new descriptor or -1.
    let fd = unsafe { memfd_create(c"jarvis-desktop".as_ptr(), 1) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: just made, owned by nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

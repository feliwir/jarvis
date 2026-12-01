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
    /// The frame as drawn, BGRA, `width * 4` bytes per line.
    back: Vec<u8>,
    /// The framebuffer, if there is one: its pixels and line length.
    framebuffer: Option<(&'static mut [u8], usize)>,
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

    /// Renders `canvas` and shows it.
    pub fn present(&mut self, canvas: &mut Canvas) {
        let stride = self.width as usize * 4;
        canvas.finish_bgra(&mut self.back, stride);
        if let Some((pixels, pitch)) = &mut self.framebuffer {
            for (y, line) in self.back.chunks_exact(stride).enumerate() {
                pixels[y * *pitch..y * *pitch + stride].copy_from_slice(line);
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

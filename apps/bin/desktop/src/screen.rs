//! Where frames go: the screen's driver, the framebuffer, or (on a
//! development machine) only memory.

use std::os::fd::OwnedFd;

use gfx::Canvas;

/// Where the desktop maps the framebuffer, or the frame the screen's
/// driver shows: above what the C library hands out (up to
/// 0x6000_0000_0000).
#[cfg(target_os = "redox")]
const FRAMEBUFFER_ADDRESS: u64 = 0x0000_6800_0000_0000;
/// Where it maps the pointer's picture, with the screen's driver.
#[cfg(target_os = "redox")]
const CURSOR_ADDRESS: u64 = 0x0000_6900_0000_0000;

pub struct Screen {
    /// In pixels.
    pub width: u32,
    pub height: u32,
    /// Pixels per unit: everything the desktop places and draws, and
    /// everything its clients are told, is in units. It starts as
    /// `DESKTOP_SCALE` or `JARVIS_SCALE` says (else 1) and can change
    /// while the desktop runs (`Desktop::set_scale`).
    pub scale: f64,
    /// The frame as drawn, without the pointer: BGRA, `width * 4` bytes
    /// per line. With the screen's driver, this is the memory it shows.
    back: &'static mut [u8],
    output: Output,
    /// The pointer's picture (premultiplied BGRA), its size, and where its
    /// tip is in it.
    cursor: Vec<u8>,
    cursor_size: (usize, usize),
    hotspot: (i32, i32),
    /// Where the pointer's picture is on the screen now (top left).
    cursor_at: Option<(i32, i32)>,
    /// The screen driven by the GPU, when frames are drawn there: they
    /// are shown without coming back to memory, and `back` is not used.
    display: Option<gfx::Display>,
    /// The GPU stopped showing frames: the next frame must be whole.
    lost_display: bool,
}

/// Where a drawn frame is shown.
enum Output {
    /// Nowhere: it stays in memory.
    Memory,
    /// Copied to the framebuffer (its pixels and line length), with the
    /// pointer's picture drawn over it.
    #[cfg_attr(not(target_os = "redox"), allow(dead_code))]
    Framebuffer(&'static mut [u8], usize),
    /// By the screen's driver, which shows the frame's memory and the
    /// pointer's picture itself.
    #[cfg(target_os = "redox")]
    Driver(Driver),
}

/// The screen's driver (`jarvis_proto::gpu`).
#[cfg(target_os = "redox")]
struct Driver {
    endpoint: jarvis_native::CapId,
    /// The pointer's picture as the driver takes it: `CURSOR_SIZE` pixels
    /// each way, BGRA, alpha not premultiplied.
    cursor: &'static mut [u8],
}

#[cfg(target_os = "redox")]
impl Driver {
    /// Calls the driver; an answer other than OK is an error.
    fn call(&self, words: [u64; 4]) -> Result<jarvis_native::Message, String> {
        use jarvis_native::gpu;
        let reply = jarvis_native::call_endpoint(self.endpoint, words, &[])
            .map_err(|error| format!("the screen's driver: {error:?}"))?;
        if reply.words[0] != gpu::OK {
            return Err(format!(
                "the screen's driver: operation {} failed ({})",
                words[0], reply.words[0]
            ));
        }
        Ok(reply)
    }

    /// Calls the driver for something that cannot be handed back: a
    /// failure is only reported.
    fn tell(&self, words: [u64; 4]) {
        if let Err(error) = self.call(words) {
            eprintln!("desktop: {error}");
        }
    }
}

impl Screen {
    /// The screen's driver or the framebuffer, as init handed them over,
    /// or a screen in memory with `DESKTOP_HEADLESS=WxH`.
    pub fn open() -> Result<Self, String> {
        if let Ok(size) = std::env::var("DESKTOP_HEADLESS") {
            let (width, height) =
                parse_size(&size).ok_or("DESKTOP_HEADLESS must be WIDTHxHEIGHT")?;
            return Ok(Self::new(width, height, None, Output::Memory));
        }
        #[cfg(target_os = "redox")]
        if let Some(endpoint) = jarvis_native::slot(jarvis_native::SLOT_GPU) {
            match Self::driver(endpoint) {
                Ok(screen) => return Ok(screen),
                // The framebuffer may still show.
                Err(error) => eprintln!("desktop: {error}; trying the framebuffer"),
            }
        }
        Self::framebuffer()
    }

    /// A screen of this size. Frames are drawn into `back`, or into
    /// memory of their own without one.
    fn new(width: u32, height: u32, back: Option<&'static mut [u8]>, output: Output) -> Self {
        let back = back.unwrap_or_else(|| vec![0; width as usize * height as usize * 4].leak());
        // Asked for when it started, else as it was left.
        let wanted = ["DESKTOP_SCALE", "JARVIS_SCALE"]
            .iter()
            .find_map(|name| std::env::var(name).ok())
            .and_then(|scale| scale.parse::<f64>().ok())
            .or_else(kept_scale)
            .unwrap_or(1.0);
        Self {
            width,
            height,
            scale: fit_scale(width, height, wanted),
            back,
            output,
            cursor: Vec::new(),
            cursor_size: (0, 0),
            hotspot: (0, 0),
            cursor_at: None,
            display: None,
            lost_display: false,
        }
    }

    /// The screen through its driver: a frame of the size
    /// `JARVIS_RESOLUTION` (WIDTHxHEIGHT) says, or the one the screen
    /// would like.
    #[cfg(target_os = "redox")]
    fn driver(endpoint: jarvis_native::CapId) -> Result<Self, String> {
        use jarvis_native::gpu;
        use jarvis_native::syscall::MAP_WRITE;
        let mut driver = Driver {
            endpoint,
            cursor: &mut [],
        };
        let (width, height) = match std::env::var("JARVIS_RESOLUTION") {
            Ok(size) => parse_size(&size).ok_or("JARVIS_RESOLUTION must be WIDTHxHEIGHT")?,
            Err(_) => {
                let info = driver.call([gpu::INFO, 0, 0, 0])?;
                (info.words[1] as u32, info.words[2] as u32)
            }
        };
        let frame = driver.call([gpu::CREATE, width as u64, height as u64, 0])?;
        let pitch = frame.words[1] as usize;
        if pitch != width as usize * 4 {
            return Err(format!(
                "the screen's lines are {pitch} bytes for {width} pixels"
            ));
        }
        let memory = frame.cap.ok_or("the screen's driver gave no frame")?;
        jarvis_native::map(memory, FRAMEBUFFER_ADDRESS, MAP_WRITE)
            .map_err(|e| format!("mapping the screen's frame: {e:?}"))?;
        // SAFETY: mapped just above, writable, pitch * height bytes (the
        // driver made it for this size), and nothing else in this process
        // uses it.
        let back = unsafe {
            std::slice::from_raw_parts_mut(FRAMEBUFFER_ADDRESS as *mut u8, pitch * height as usize)
        };
        // The pointer's picture. Without it the pointer is not shown, but
        // the screen works.
        let cursor = driver
            .call([gpu::CURSOR_CREATE, 0, 0, 0])
            .and_then(|reply| {
                let memory = reply.cap.ok_or("the screen's driver gave no pointer")?;
                jarvis_native::map(memory, CURSOR_ADDRESS, MAP_WRITE)
                    .map_err(|e| format!("mapping the pointer's picture: {e:?}"))
            });
        match cursor {
            // SAFETY: mapped just above, writable, CURSOR_SIZE pixels each
            // way, and nothing else in this process uses it.
            Ok(()) => {
                driver.cursor = unsafe {
                    std::slice::from_raw_parts_mut(
                        CURSOR_ADDRESS as *mut u8,
                        (gpu::CURSOR_SIZE * gpu::CURSOR_SIZE * 4) as usize,
                    )
                }
            }
            Err(error) => eprintln!("desktop: {error}"),
        }
        eprintln!("desktop: the screen through its driver, {width}x{height}");
        let mut screen = Self::new(width, height, Some(back), Output::Driver(driver));
        // The frame made above set the screen's size; the GPU shows frames
        // of that size there, if it can.
        match gfx::Display::open() {
            Ok(display) if (display.width(), display.height()) == (width as u16, height as u16) => {
                eprintln!("desktop: frames drawn and shown on the GPU");
                screen.display = Some(display);
            }
            Ok(display) => eprintln!(
                "desktop: the GPU's screen is {}x{}, not {width}x{height}",
                display.width(),
                display.height()
            ),
            Err(why) => eprintln!("desktop: frames through memory: {why}"),
        }
        Ok(screen)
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
            None,
            Output::Framebuffer(pixels, pitch as usize),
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
        #[cfg(target_os = "redox")]
        if let Output::Driver(driver) = &mut self.output
            && !driver.cursor.is_empty()
        {
            use jarvis_native::gpu;
            let size = gpu::CURSOR_SIZE as usize;
            driver.cursor.fill(0);
            for y in 0..height.min(size) {
                let columns = width.min(size);
                let from = &self.cursor[y * width * 4..(y * width + columns) * 4];
                let to = &mut driver.cursor[y * size * 4..(y * size + columns) * 4];
                for (from, to) in from
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(to.as_chunks_mut::<4>().0)
                {
                    *to = straight(*from);
                }
            }
            let at = self.cursor_at.unwrap_or((0, 0));
            driver.tell([
                gpu::CURSOR_SET,
                hotspot.0.max(0) as u64,
                hotspot.1.max(0) as u64,
                gpu::pack(at.0 as u32, at.1 as u32),
            ]);
        }
    }

    /// Renders `canvas` and shows it, with the pointer at `pointer`.
    pub fn present(&mut self, canvas: &mut Canvas, pointer: (i32, i32)) {
        if self.show(canvas, 0, 0) {
            self.move_cursor(pointer);
            return;
        }
        let stride = self.width as usize * 4;
        canvas.finish_bgra(self.back, stride);
        match &mut self.output {
            Output::Memory => {}
            Output::Framebuffer(pixels, pitch) => {
                for (y, line) in self.back.chunks_exact(stride).enumerate() {
                    pixels[y * *pitch..y * *pitch + stride].copy_from_slice(line);
                }
                // The frame went over the pointer's picture.
                self.cursor_at = None;
            }
            #[cfg(target_os = "redox")]
            Output::Driver(driver) => {
                use jarvis_native::gpu;
                driver.tell([gpu::PRESENT, 0, gpu::pack(self.width, self.height), 0]);
            }
        }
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
        if self.show(canvas, x0, y0) {
            self.move_cursor(pointer);
            return;
        }
        canvas.finish_bgra(&mut self.back[y0 * stride + x0 * 4..], stride);
        match &mut self.output {
            Output::Memory => return,
            Output::Framebuffer(pixels, pitch) => {
                for y in y0..y1 {
                    pixels[y * *pitch + x0 * 4..y * *pitch + x1 * 4]
                        .copy_from_slice(&self.back[y * stride + x0 * 4..y * stride + x1 * 4]);
                }
            }
            #[cfg(target_os = "redox")]
            Output::Driver(driver) => {
                use jarvis_native::gpu;
                driver.tell([
                    gpu::PRESENT,
                    gpu::pack(x0 as u32, y0 as u32),
                    gpu::pack((x1 - x0) as u32, (y1 - y0) as u32),
                    0,
                ]);
                // The driver shows the pointer's picture itself.
                self.move_cursor(pointer);
                return;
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

    /// Shows `canvas` at `x`, `y` through the GPU, if it drives the
    /// screen. When that fails, it no longer does: frames go through
    /// memory from then on, and the first of them must be whole (see
    /// [`Self::take_lost_display`]).
    fn show(&mut self, canvas: &mut Canvas, x: usize, y: usize) -> bool {
        let Some(display) = &mut self.display else {
            return false;
        };
        match display.show(canvas, x as u16, y as u16) {
            Ok(()) => true,
            Err(why) => {
                eprintln!("desktop: the GPU stopped showing frames: {why}");
                self.display = None;
                self.lost_display = true;
                false
            }
        }
    }

    /// Whether the GPU stopped showing frames since the last call: then
    /// the whole screen must be drawn again.
    pub fn take_lost_display(&mut self) -> bool {
        std::mem::take(&mut self.lost_display)
    }

    /// Moves the pointer to `pointer` without drawing the frame again. On
    /// the framebuffer the pixels under its old place come back from the
    /// frame, and it is drawn over the frame at the new one; the screen's
    /// driver is only told the place.
    pub fn move_cursor(&mut self, pointer: (i32, i32)) {
        let at = (pointer.0 - self.hotspot.0, pointer.1 - self.hotspot.1);
        if self.cursor_at == Some(at) {
            return;
        }
        match &self.output {
            Output::Memory => return,
            Output::Framebuffer(..) => {
                if let Some(old) = self.cursor_at.take() {
                    self.blit(old, false);
                }
                self.blit(at, true);
            }
            #[cfg(target_os = "redox")]
            Output::Driver(driver) => {
                use jarvis_native::gpu;
                if !driver.cursor.is_empty() {
                    driver.tell([gpu::CURSOR_MOVE, gpu::pack(at.0 as u32, at.1 as u32), 0, 0]);
                }
            }
        }
        self.cursor_at = Some(at);
    }

    /// Copies the frame's pixels under the pointer's picture at `at` to
    /// the framebuffer, with the picture over them if `with_cursor`.
    fn blit(&mut self, at: (i32, i32), with_cursor: bool) {
        let Output::Framebuffer(pixels, pitch) = &mut self.output else {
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
        if let Some(display) = &self.display {
            match display.rgba() {
                Ok(pixels) => return pixels,
                Err(why) => eprintln!("desktop: reading the screen back: {why}"),
            }
        }
        let mut out = self.back.to_vec();
        for pixel in out.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        out
    }
}

/// `WIDTHxHEIGHT` as numbers.
fn parse_size(size: &str) -> Option<(u32, u32)> {
    let (width, height) = size.split_once('x')?;
    Some((width.parse().ok()?, height.parse().ok()?))
}

/// A premultiplied pixel with its alpha taken out of its colours again.
#[cfg_attr(not(any(target_os = "redox", test)), allow(dead_code))]
fn straight(pixel: [u8; 4]) -> [u8; 4] {
    let alpha = pixel[3] as u32;
    if alpha == 0 {
        return [0; 4];
    }
    let colour = |c: u8| ((c as u32 * 255 + alpha / 2) / alpha).min(255) as u8;
    [
        colour(pixel[0]),
        colour(pixel[1]),
        colour(pixel[2]),
        pixel[3],
    ]
}

/// The scale it was left at (Settings, or the logo key with `=` or `-`),
/// in the desktop's state (`ui::keep`). Not on a screen of its own
/// (`DESKTOP_HEADLESS`), whose tests start as they ask.
pub fn kept_scale() -> Option<f64> {
    if std::env::var_os("DESKTOP_HEADLESS").is_some() {
        return None;
    }
    let kept = ui::keep::read_state("desktop")?;
    kept.lines()
        .find_map(|line| line.strip_prefix("scale\t"))
        .and_then(|scale| scale.parse::<f64>().ok())
}

/// Remembers `scale` for the next start.
pub fn keep_scale(scale: f64) {
    if std::env::var_os("DESKTOP_HEADLESS").is_some() {
        return;
    }
    if let Err(error) = ui::keep::write_state("desktop", &format!("scale\t{scale}\n")) {
        eprintln!("desktop: cannot remember the scale: {error}");
    }
}

/// The scale nearest `wanted` that a screen of this many pixels can
/// have: a step of a quarter (so the tokens' multiples of 4 units stay
/// whole pixels), from 1 to 4, and never so large that the screen has
/// fewer units than the smallest window a program must work in.
pub fn fit_scale(width: u32, height: u32, wanted: f64) -> f64 {
    let smallest = ui::SMALLEST_WINDOW;
    let room = (width as f64 / smallest.width).min((height as f64 - crate::BAR) / smallest.height);
    let most = ((room.min(4.0) * 4.0).floor() / 4.0).max(1.0);
    let wanted = if wanted.is_finite() { wanted } else { 1.0 };
    ((wanted * 4.0).round() / 4.0).clamp(1.0, most)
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

#[cfg(test)]
mod tests {
    use super::{fit_scale, parse_size, straight};

    #[test]
    fn a_scale_fits_the_screen() {
        // In quarters, from 1.
        assert_eq!(fit_scale(1920, 1080, 1.3), 1.25);
        assert_eq!(fit_scale(1920, 1080, 0.2), 1.0);
        assert_eq!(fit_scale(1920, 1080, f64::NAN), 1.0);
        // A phone's screen: 360 units wide at 2, and no fewer.
        assert_eq!(fit_scale(720, 1440, 2.0), 2.0);
        assert_eq!(fit_scale(720, 1440, 3.0), 2.0);
        // A small screen stays at 1; a large one stops at 4.
        assert_eq!(fit_scale(640, 480, 2.0), 1.5);
        assert_eq!(fit_scale(7680, 4320, 9.0), 4.0);
    }

    #[test]
    fn sizes_parse() {
        assert_eq!(parse_size("1920x1080"), Some((1920, 1080)));
        assert_eq!(parse_size("1920"), None);
        assert_eq!(parse_size("ax5"), None);
    }

    #[test]
    fn alpha_comes_out_of_the_colours() {
        assert_eq!(straight([0, 0, 0, 0]), [0; 4]);
        assert_eq!(straight([10, 20, 30, 255]), [10, 20, 30, 255]);
        // Half-covered white.
        assert_eq!(straight([128, 128, 128, 128]), [255, 255, 255, 128]);
    }
}

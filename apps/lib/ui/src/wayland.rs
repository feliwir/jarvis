//! Running an application in a Wayland window.
//!
//! [`run`] connects to the compositor (`WAYLAND_DISPLAY`), opens an
//! `xdg_toplevel` window and drives the application: input becomes
//! [`Event`]s, messages go to `update`, and whenever something changed
//! the view is rebuilt, drawn into a shared-memory buffer and committed,
//! paced by the compositor's frame callbacks. The window draws its own
//! frame (a [`title_bar`](crate::title_bar) in the view).
//!
//! Sizes are in units. Where the compositor says how many pixels a unit
//! is (`wp_fractional_scale_v1`, whole or not, and it may say so again at
//! any time), the frame is drawn that much finer into a larger buffer and
//! shown at the window's size in units (`wp_viewporter`); elsewhere a
//! unit is a pixel. The view is told the window's size
//! ([`crate::width_class`]) and built again whenever that changes.
//!
//! A server that shows the program inside another's window (see
//! [`crate::host`]) offers `jarvis_embedding_v1`: the program then shows
//! its compact view ([`crate::embedded`]), and when that server says
//! `move_to`, it connects to the server named and opens there as an
//! ordinary window. The application and what it keeps (its state, scroll
//! positions, text being typed) stay as they are; only the window is new.
//!
//! Only the pure-Rust side of `wayland-client` is used: no libwayland.

use std::os::fd::{AsFd, OwnedFd};
use std::time::{Duration, Instant};

use gfx::{Canvas, Fonts, Point, Size};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use crate::keys::{self, Modifiers};
use crate::protocols::client::jarvis_embedding_v1::{self, JarvisEmbeddingV1};
use crate::{App, Context, Event, Frame, Request, State};

/// The types text is copied in, the one asked for first.
const TEXT: [&str; 3] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"];

/// A window's size when the application does not say (`App::size`).
pub const DEFAULT_SIZE: (u32, u32) = (720, 480);
/// A compact view's size when the application does not say
/// (`App::embedded_size`).
pub const EMBEDDED_SIZE: (u32, u32) = (440, 260);
/// How often `App::tick` runs, and the longest wait for an event.
const TICK: Duration = Duration::from_millis(100);
/// Linux's left mouse button.
const BUTTON_LEFT: u32 = 0x110;

/// The pixels of a picture `size` units large at `scale`: rounded, and
/// never none.
pub fn pixels(size: (u32, u32), scale: f64) -> (u32, u32) {
    let side = |units: u32| ((units as f64 * scale).round() as u32).max(1);
    (side(size.0), side(size.1))
}

/// Why a window could not run.
#[derive(Debug)]
pub enum Error {
    /// No compositor to connect to.
    Connect(String),
    /// The compositor lacks something needed (named).
    Missing(&'static str),
    Protocol(String),
    Memory(String),
}

/// One of two pixel buffers, in one shared memory file.
struct Buffer {
    buffer: wl_buffer::WlBuffer,
    /// Byte offset in the mapping.
    offset: usize,
    busy: bool,
    /// The box around where its pixels are not the current frame's
    /// (`x, y, width, height`): what changed since it was last filled.
    stale: Option<Area>,
}

/// A box of pixels: `(x, y, width, height)`.
type Area = (usize, usize, usize, usize);

/// The box around both.
fn union(a: Option<Area>, b: Area) -> Area {
    let Some(a) = a else { return b };
    let (x, y) = (a.0.min(b.0), a.1.min(b.1));
    let right = (a.0 + a.2).max(b.0 + b.2);
    let bottom = (a.1 + a.3).max(b.1 + b.3);
    (x, y, right - x, bottom - y)
}

struct Window<A: App> {
    app: A,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    seat: Option<wl_seat::WlSeat>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    /// Offered where a unit need not be a pixel.
    scales: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    /// Says what size, in units, the window's buffer is shown at.
    viewport: Option<wp_viewport::WpViewport>,
    /// Pixels per unit, as the compositor last said.
    scale: f64,
    /// Offered when shown inside another program's window.
    embedding: Option<JarvisEmbeddingV1>,
    /// The server that showed it inside a window asked it to move here.
    move_to: Option<String>,
    surface: Option<wl_surface::WlSurface>,
    toplevel: Option<xdg_toplevel::XdgToplevel>,
    configured: bool,
    /// Size asked for by the compositor; 0 for ours to choose.
    asked: (u32, u32),
    /// The size the application would like (`App::size`).
    preferred: (u32, u32),
    /// The most room the compositor says a window has; 0 for unknown.
    bounds: (u32, u32),
    /// It fills the screen, as the desktop last said.
    maximized: bool,
    /// In units.
    size: (u32, u32),
    /// Buffers for `size` at `scale`, their memory and mapping.
    buffers: Vec<Buffer>,
    memory: Option<(OwnedFd, *mut u8, usize)>,
    /// In pixels.
    buffer_size: (u32, u32),
    canvas: Canvas,
    /// The last frame drawn, and the one being drawn (BGRA): compared to
    /// tell the desktop only what changed.
    last: Vec<u8>,
    next: Vec<u8>,
    fonts: Fonts,
    state: State,
    frame: Option<Frame<A::Message>>,
    /// The view must be built again (a message, a size change).
    dirty: bool,
    /// Something must be drawn again.
    repaint: bool,
    /// A frame callback is outstanding: draw when it comes.
    waiting_frame: bool,
    pointer: Point,
    last_press: u32,
    /// The serial of the last key or press: copying names it.
    last_input: u32,
    modifiers: Modifiers,
    closed: bool,
    /// The clipboard (see [`crate::clipboard`]): the desktop's device,
    /// what is on it as offered to this program, what this program put on
    /// it, and the clipboard's text coming in to be pasted.
    data_manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    data_device: Option<wl_data_device::WlDataDevice>,
    offer: Option<wl_data_offer::WlDataOffer>,
    source: Option<(wl_data_source::WlDataSource, String)>,
    pasting: Option<(std::io::PipeReader, Vec<u8>)>,
}

impl<A: App + 'static> Window<A> {
    fn handle_events(&mut self, events: Vec<Event>) {
        let mut requests = Vec::new();
        for event in &events {
            let Some(frame) = self.frame.as_mut() else {
                return;
            };
            let mut messages = Vec::new();
            let mut cx = Context {
                fonts: &mut self.fonts,
                state: &mut self.state,
                messages: &mut messages,
                repaint: false,
                requests: &mut requests,
            };
            frame.event(event, &mut cx);
            self.repaint |= cx.repaint;
            if messages.is_empty() {
                continue;
            }
            for message in messages {
                self.app.update(message);
            }
            // The next event must see what this one changed (each key
            // builds on the text the one before left), so the view is
            // built again now, not at the next frame.
            let (width, height) = self.size;
            crate::set_window_size(Size::new(width as f64, height as f64));
            let mut no_messages = Vec::new();
            let mut cx = Context {
                fonts: &mut self.fonts,
                state: &mut self.state,
                messages: &mut no_messages,
                repaint: false,
                requests: &mut requests,
            };
            self.frame = Some(Frame::new(
                self.app.view(),
                Size::new(width as f64, height as f64),
                &mut cx,
            ));
            self.repaint = true;
        }
        for request in requests {
            if self.embedding.is_some() && request != Request::Close {
                // Its host's window is moved, not it.
                continue;
            }
            match request {
                Request::Close => self.closed = true,
                Request::Move => {
                    if let (Some(toplevel), Some(seat)) = (&self.toplevel, &self.seat) {
                        toplevel._move(seat, self.last_press);
                    }
                }
                Request::Minimize => {
                    if let Some(toplevel) = &self.toplevel {
                        toplevel.set_minimized();
                    }
                }
                Request::ToggleMaximize => {
                    if let Some(toplevel) = &self.toplevel {
                        if self.maximized {
                            toplevel.unset_maximized();
                        } else {
                            toplevel.set_maximized();
                        }
                    }
                }
            }
        }
    }

    /// Does what was asked of the clipboard since the last look: puts text
    /// on it, or asks for its text to paste.
    fn clipboard(&mut self, qh: &QueueHandle<Self>) {
        let (copy, paste) = crate::clipboard::take();
        if let Some(text) = copy
            && let (Some(manager), Some(device)) = (&self.data_manager, &self.data_device)
        {
            let source = manager.create_data_source(qh, ());
            for kind in TEXT {
                source.offer(kind.into());
            }
            device.set_selection(Some(&source), self.last_input);
            if let Some((old, _)) = self.source.replace((source, text)) {
                old.destroy();
            }
        }
        if !paste {
            return;
        }
        // What this program copied, or all there is without the desktop's
        // clipboard: no need to ask.
        if self.source.is_some() || self.data_device.is_none() {
            if let Some(text) = crate::clipboard::own() {
                self.handle_events(vec![Event::Paste(text)]);
            }
            return;
        }
        let Some(offer) = &self.offer else {
            return;
        };
        let types = offer
            .data::<std::sync::Mutex<Vec<String>>>()
            .map(|types| types.lock().unwrap().clone())
            .unwrap_or_default();
        let Some(kind) = TEXT.iter().find(|t| types.iter().any(|o| o == *t)) else {
            return;
        };
        let Ok((reader, writer)) = std::io::pipe() else {
            return;
        };
        let _ = rustix::fs::fcntl_setfl(&reader, rustix::fs::OFlags::NONBLOCK);
        offer.receive(kind.to_string(), writer.as_fd());
        self.pasting = Some((reader, Vec::new()));
    }

    /// Reads what came of the clipboard's text; once all has, pastes it.
    fn read_paste(&mut self) {
        use std::io::Read;
        let Some((pipe, got)) = &mut self.pasting else {
            return;
        };
        let mut chunk = [0u8; 4096];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => got.extend_from_slice(&chunk[..n]),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let (_, got) = self.pasting.take().expect("pasting");
        let text = String::from_utf8_lossy(&got).into_owned();
        self.handle_events(vec![Event::Paste(text)]);
    }

    /// Makes buffers for the current size and scale, if they do not fit.
    fn ensure_buffers(&mut self, qh: &QueueHandle<Self>) -> Result<(), Error> {
        let wanted = pixels(self.size, self.scale);
        if self.buffer_size == wanted && !self.buffers.is_empty() {
            return Ok(());
        }
        for buffer in self.buffers.drain(..) {
            buffer.buffer.destroy();
        }
        if let Some((_, address, length)) = self.memory.take() {
            // SAFETY: mapped below, with this length, and no buffer uses it now.
            unsafe {
                let _ = rustix::mm::munmap(address.cast(), length);
            }
        }
        let (width, height) = wanted;
        let stride = width as usize * 4;
        let one = stride * height as usize;
        let length = one * 2;
        let fd = memory_file().map_err(|e| Error::Memory(e.to_string()))?;
        rustix::fs::ftruncate(&fd, length as u64).map_err(|e| Error::Memory(e.to_string()))?;
        // SAFETY: a fresh shared mapping of a file of this length.
        let address = unsafe {
            rustix::mm::mmap(
                std::ptr::null_mut(),
                length,
                rustix::mm::ProtFlags::READ | rustix::mm::ProtFlags::WRITE,
                rustix::mm::MapFlags::SHARED,
                &fd,
                0,
            )
        }
        .map_err(|e| Error::Memory(e.to_string()))?;
        let shm = self.shm.as_ref().ok_or(Error::Missing("wl_shm"))?;
        let pool = shm.create_pool(fd.as_fd(), length as i32, qh, ());
        for index in 0..2 {
            let buffer = pool.create_buffer(
                (index * one) as i32,
                width as i32,
                height as i32,
                stride as i32,
                wl_shm::Format::Argb8888,
                qh,
                index,
            );
            self.buffers.push(Buffer {
                buffer,
                offset: index * one,
                busy: false,
                // Nothing of the frame is in it yet.
                stale: Some((0, 0, width as usize, height as usize)),
            });
        }
        pool.destroy();
        self.memory = Some((fd, address.cast(), length));
        self.buffer_size = wanted;
        Ok(())
    }

    /// Builds, draws and commits a frame if one is due.
    fn draw(&mut self, qh: &QueueHandle<Self>) -> Result<(), Error> {
        if !self.configured || self.waiting_frame || !(self.dirty || self.repaint) {
            return Ok(());
        }
        self.ensure_buffers(qh)?;
        let Some(index) = self.buffers.iter().position(|b| !b.busy) else {
            return Ok(());
        };
        let units = self.size;
        let size = Size::new(units.0 as f64, units.1 as f64);
        // The frame, in pixels.
        let (width, height) = self.buffer_size;
        let mut messages = Vec::new();
        let mut requests = Vec::new();
        let mut cx = Context {
            fonts: &mut self.fonts,
            state: &mut self.state,
            messages: &mut messages,
            repaint: false,
            requests: &mut requests,
        };
        if self.dirty || self.frame.is_none() {
            crate::set_window_size(size);
            self.frame = Some(Frame::new(self.app.view(), size, &mut cx));
        }
        let frame = self.frame.as_mut().expect("built above");
        self.canvas.set_scale(self.scale);
        self.canvas.begin(width as u16, height as u16);
        frame.paint(&mut self.canvas, &mut cx);
        let stride = width as usize * 4;
        let one = stride * height as usize;
        self.next.resize(one, 0);
        self.canvas.finish_bgra(&mut self.next, stride);
        let changed = if self.last.len() == one {
            changed_area(&self.last, &self.next, stride)
        } else {
            Some((0, 0, width as usize, height as usize))
        };
        std::mem::swap(&mut self.last, &mut self.next);
        self.dirty = false;
        self.repaint = false;
        let Some((x, y, w, h)) = changed else {
            // Nothing to show: no commit.
            return Ok(());
        };
        let (_, address, length) = self.memory.as_ref().expect("made with the buffers");
        // SAFETY: the mapping is `length` bytes; this buffer is not with
        // the compositor (not busy).
        let memory = unsafe { std::slice::from_raw_parts_mut(*address, *length) };
        for buffer in &mut self.buffers {
            buffer.stale = Some(union(buffer.stale, (x, y, w, h)));
        }
        let buffer = &mut self.buffers[index];
        // This buffer holds an older frame: what changed since then.
        if let Some((x, y, w, h)) = buffer.stale.take() {
            let pixels = &mut memory[buffer.offset..buffer.offset + one];
            for row in y..(y + h).min(height as usize) {
                let range = row * stride + x * 4..row * stride + (x + w).min(width as usize) * 4;
                pixels[range.clone()].copy_from_slice(&self.last[range]);
            }
        }
        buffer.busy = true;
        let surface = self.surface.as_ref().expect("made at start");
        if let Some(viewport) = &self.viewport {
            viewport.set_destination(units.0 as i32, units.1 as i32);
        }
        surface.attach(Some(&buffer.buffer), 0, 0);
        surface.damage_buffer(x as i32, y as i32, w as i32, h as i32);
        surface.frame(qh, ());
        surface.commit();
        self.waiting_frame = true;
        Ok(())
    }
}

/// The box around the pixels that differ between two frames of `stride`
/// bytes a row: `(x, y, width, height)`, or `None` if they are the same.
fn changed_area(old: &[u8], new: &[u8], stride: usize) -> Option<(usize, usize, usize, usize)> {
    let rows = || old.chunks_exact(stride).zip(new.chunks_exact(stride));
    let top = rows().position(|(a, b)| a != b)?;
    let bottom = rows().rposition(|(a, b)| a != b)?;
    let (mut left, mut right) = (usize::MAX, 0);
    for (a, b) in rows().skip(top).take(bottom - top + 1) {
        let pixels = || a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0);
        if let Some(first) = pixels().position(|(p, q)| p != q) {
            left = left.min(first);
            right = right.max(pixels().rposition(|(p, q)| p != q).unwrap_or(first));
        }
    }
    Some((left, top, right - left + 1, bottom - top + 1))
}

/// A new, empty memory file for window contents.
#[cfg(not(target_os = "redox"))]
pub(crate) fn memory_file() -> std::io::Result<OwnedFd> {
    Ok(rustix::fs::memfd_create(
        "jarvis-window",
        rustix::fs::MemfdFlags::CLOEXEC,
    )?)
}

/// A new, empty memory file for window contents: Jarvis's C library has
/// `memfd_create`, which rustix offers only on Linux.
#[cfg(target_os = "redox")]
pub(crate) fn memory_file() -> std::io::Result<OwnedFd> {
    use std::os::fd::FromRawFd;
    unsafe extern "C" {
        fn memfd_create(name: *const std::ffi::c_char, flags: std::ffi::c_uint) -> std::ffi::c_int;
    }
    // SAFETY: a NUL-terminated name; the result is a new descriptor or -1.
    let fd = unsafe { memfd_create(c"jarvis-window".as_ptr(), 1) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: just made, owned by nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Runs `app` in a window until it is closed.
pub fn run<A: App + 'static>(app: A) -> Result<(), Error> {
    let mut kept = (app, State::default(), Fonts::new());
    // The environment's server first; then wherever it is asked to move.
    let mut display: Option<String> = None;
    loop {
        let connection = connect(display.as_deref())?;
        let (app, state, fonts) = kept;
        let (ended, app, state, fonts) = session(app, state, fonts, connection)?;
        kept = (app, state, fonts);
        match ended {
            Some(next) => display = Some(next),
            None => return Ok(()),
        }
    }
}

/// A connection to the server `display` names (a socket name in
/// `XDG_RUNTIME_DIR`, or a full path), or to `WAYLAND_DISPLAY`'s.
fn connect(display: Option<&str>) -> Result<Connection, Error> {
    let Some(display) = display else {
        return Connection::connect_to_env().map_err(|e| Error::Connect(e.to_string()));
    };
    let path = if display.starts_with('/') {
        std::path::PathBuf::from(display)
    } else {
        std::path::PathBuf::from(std::env::var("XDG_RUNTIME_DIR").unwrap_or_default()).join(display)
    };
    let stream = std::os::unix::net::UnixStream::connect(&path)
        .map_err(|e| Error::Connect(format!("{}: {e}", path.display())))?;
    Connection::from_socket(stream).map_err(|e| Error::Connect(e.to_string()))
}

/// Runs `app` in a window on `connection` until it is closed (`None`) or
/// asked to move to another server (its name).
#[allow(clippy::type_complexity)]
fn session<A: App + 'static>(
    app: A,
    state: State,
    fonts: Fonts,
    connection: Connection,
) -> Result<(Option<String>, A, State, Fonts), Error> {
    let mut queue: EventQueue<Window<A>> = connection.new_event_queue();
    let qh = queue.handle();
    connection.display().get_registry(&qh, ());
    let mut title = app.title();
    let mut window = Window {
        app,
        compositor: None,
        shm: None,
        seat: None,
        wm_base: None,
        scales: None,
        viewporter: None,
        viewport: None,
        scale: 1.0,
        embedding: None,
        move_to: None,
        surface: None,
        toplevel: None,
        configured: false,
        asked: (0, 0),
        preferred: (0, 0),
        bounds: (0, 0),
        maximized: false,
        size: (0, 0),
        buffers: Vec::new(),
        memory: None,
        buffer_size: (0, 0),
        canvas: Canvas::new(1, 1),
        last: Vec::new(),
        next: Vec::new(),
        fonts,
        state,
        frame: None,
        dirty: true,
        repaint: true,
        waiting_frame: false,
        pointer: Point::ORIGIN,
        last_press: 0,
        last_input: 0,
        modifiers: Modifiers::default(),
        closed: false,
        data_manager: None,
        data_device: None,
        offer: None,
        source: None,
        pasting: None,
    };
    let debug = std::env::var("UI_DEBUG").is_ok();
    if debug {
        eprintln!("ui: connected");
    }
    queue
        .roundtrip(&mut window)
        .map_err(|e| Error::Protocol(e.to_string()))?;
    if debug {
        eprintln!("ui: globals bound");
    }
    crate::set_embedded(window.embedding.is_some());
    if let (Some(manager), Some(seat)) = (&window.data_manager, &window.seat) {
        window.data_device = Some(manager.get_data_device(seat, &qh, ()));
    }
    // Back as it was left: once, in a window of its own.
    let mut keeper = (window.embedding.is_none()).then(Keeper::new);
    if let Some(keeper) = &keeper
        && !RESTORED.swap(true, std::sync::atomic::Ordering::Relaxed)
        && let Some(kept) = crate::keep::read_state(&keeper.program)
    {
        window.app.restore(&kept);
    }
    window.preferred = if window.embedding.is_some() {
        window.app.embedded_size()
    } else {
        window.app.size()
    };
    window.size = window.preferred;
    crate::set_scale(1.0);
    let compositor = window
        .compositor
        .clone()
        .ok_or(Error::Missing("wl_compositor"))?;
    let wm_base = window
        .wm_base
        .clone()
        .ok_or(Error::Missing("xdg_wm_base"))?;
    window.shm.as_ref().ok_or(Error::Missing("wl_shm"))?;
    let surface = compositor.create_surface(&qh, ());
    // Before the window, so its scale is known when it is first drawn.
    if let Some(scales) = &window.scales {
        scales.get_fractional_scale(&surface, &qh, ());
        window.viewport = window
            .viewporter
            .as_ref()
            .map(|viewporter| viewporter.get_viewport(&surface, &qh, ()));
    }
    let xdg = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    toplevel.set_title(title.clone());
    toplevel.set_app_id(crate::keep::program());
    surface.commit();
    window.surface = Some(surface);
    window.toplevel = Some(toplevel);

    let mut last_tick = Instant::now();
    let mut caret_shown = crate::caret_visible();
    while !window.closed && window.move_to.is_none() {
        let drew = window.dirty || window.repaint;
        let drawing = std::time::Instant::now();
        window.draw(&qh)?;
        if debug && drew && !window.dirty && !window.repaint {
            eprintln!(
                "ui: drew a frame of {:?} in {:.1} ms",
                window.size,
                drawing.elapsed().as_secs_f64() * 1000.0
            );
        }
        queue.flush().map_err(|e| Error::Protocol(e.to_string()))?;
        // Wait for events, at most until the next tick, and for the
        // application's own files.
        let mut woken = false;
        if let Some(guard) = queue.prepare_read() {
            let wait = TICK.saturating_sub(last_tick.elapsed());
            let fd = guard.connection_fd();
            let extra = window.app.wake_fds();
            // SAFETY: the application keeps its files open while it runs.
            let extra: Vec<_> = extra
                .iter()
                .map(|&raw| unsafe { std::os::fd::BorrowedFd::borrow_raw(raw) })
                .collect();
            let mut fds = vec![rustix::event::PollFd::new(
                &fd,
                rustix::event::PollFlags::IN,
            )];
            fds.extend(
                extra
                    .iter()
                    .map(|fd| rustix::event::PollFd::new(fd, rustix::event::PollFlags::IN)),
            );
            if let Some((pipe, _)) = &window.pasting {
                fds.push(rustix::event::PollFd::new(
                    pipe,
                    rustix::event::PollFlags::IN,
                ));
            }
            let timeout = rustix::event::Timespec::try_from(wait).ok();
            let ready = rustix::event::poll(&mut fds, timeout.as_ref()).unwrap_or(0);
            woken = fds[1..=extra.len()]
                .iter()
                .any(|fd| !fd.revents().is_empty());
            let window_ready = !fds[0].revents().is_empty();
            drop(fds);
            if ready > 0 && window_ready {
                guard.read().map_err(|e| Error::Protocol(e.to_string()))?;
            }
        }
        queue
            .dispatch_pending(&mut window)
            .map_err(|e| Error::Protocol(e.to_string()))?;
        window.read_paste();
        window.clipboard(&qh);
        if woken && window.app.tick() {
            window.dirty = true;
        }
        let now_title = window.app.title();
        if now_title != title {
            if let Some(toplevel) = &window.toplevel {
                toplevel.set_title(now_title.clone());
            }
            title = now_title;
        }
        if let Some(keeper) = &mut keeper {
            keeper.keep(&window.app, false);
        }
        if last_tick.elapsed() >= TICK {
            last_tick = Instant::now();
            if window.app.tick() {
                window.dirty = true;
            }
            // A caret blinks: draw again when it turns.
            let shown = crate::caret_visible();
            if window.state.focus.is_some() && shown != caret_shown {
                window.repaint = true;
            }
            caret_shown = shown;
        }
    }
    if window.closed {
        window.app.closing();
    }
    if let Some(keeper) = &mut keeper {
        keeper.keep(&window.app, true);
    }
    let Window {
        app,
        state,
        fonts,
        move_to,
        closed,
        ..
    } = window;
    if debug && let Some(display) = &move_to {
        eprintln!("ui: moving to {display}");
    }
    // The connection goes with the queue: the old server sees it leave.
    Ok((move_to.filter(|_| !closed), app, state, fonts))
}

/// The program's state was restored: once in its life, not again when it
/// moves to another server.
static RESTORED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// How often a program's state is written at most while it changes.
const KEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// Writes a program's state when it changes (see [`App::kept`]).
struct Keeper {
    program: String,
    written: Option<String>,
    /// What changed and is not written yet, and since when.
    waiting: Option<Instant>,
}

impl Keeper {
    fn new() -> Self {
        let program = crate::keep::program();
        Self {
            written: crate::keep::read_state(&program),
            program,
            waiting: None,
        }
    }

    /// Writes `app`'s state if it changed: at most once a second, or now
    /// (`now`) as the program ends.
    fn keep<A: App>(&mut self, app: &A, now: bool) {
        let Some(kept) = app.kept() else {
            return;
        };
        if self.written.as_deref() == Some(kept.as_str()) {
            self.waiting = None;
            return;
        }
        let since = *self.waiting.get_or_insert_with(Instant::now);
        if !now && since.elapsed() < KEEP_EVERY {
            return;
        }
        match crate::keep::write_state(&self.program, &kept) {
            Ok(()) => {
                self.written = Some(kept);
                self.waiting = None;
            }
            Err(error) => {
                eprintln!("ui: could not keep the state of {}: {error}", self.program);
                // Not again at once: at the next second.
                self.waiting = Some(Instant::now());
            }
        }
    }
}

// ---- protocol events ----

impl<A: App + 'static> Dispatch<wl_registry::WlRegistry, ()> for Window<A> {
    fn event(
        window: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    window.compositor = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "wl_shm" => window.shm = Some(registry.bind(name, 1, qh, ())),
                "wl_seat" => window.seat = Some(registry.bind(name, version.min(7), qh, ())),
                "xdg_wm_base" => {
                    window.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "wp_fractional_scale_manager_v1" => {
                    window.scales = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_viewporter" => window.viewporter = Some(registry.bind(name, 1, qh, ())),
                "wl_data_device_manager" => {
                    window.data_manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "jarvis_embedding_v1" => {
                    window.embedding = Some(registry.bind(name, 1, qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl<A: App + 'static> Dispatch<xdg_wm_base::XdgWmBase, ()> for Window<A> {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl<A: App + 'static> Dispatch<xdg_surface::XdgSurface, ()> for Window<A> {
    fn event(
        window: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            // Left to the application: the size it would like, as far
            // as there is room, and never less than a program must
            // work in.
            let fit = |wanted: u32, room: u32, least: f64| match room {
                0 => wanted,
                room => wanted.min(room.max(least as u32)),
            };
            let least = crate::SMALLEST_WINDOW;
            let (width, height) = window.asked;
            let size = (
                if width == 0 {
                    fit(window.preferred.0, window.bounds.0, least.width)
                } else {
                    width
                },
                if height == 0 {
                    fit(window.preferred.1, window.bounds.1, least.height)
                } else {
                    height
                },
            );
            if size != window.size || !window.configured {
                window.size = size;
                window.dirty = true;
            }
            window.configured = true;
        }
    }
}

impl<A: App + 'static> Dispatch<xdg_toplevel::XdgToplevel, ()> for Window<A> {
    fn event(
        window: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                window.asked = (width.max(0) as u32, height.max(0) as u32);
                // Maximized is 1, as xdg-shell numbers its states.
                window.maximized = numbers(&states).any(|state| state == 1);
            }
            xdg_toplevel::Event::WmCapabilities { capabilities } => {
                // Maximize is 2. The title bar shows a button for it.
                let can = numbers(&capabilities).any(|can| can == 2);
                if can != crate::can_fill() {
                    crate::set_can_fill(can);
                    window.dirty = true;
                }
            }
            xdg_toplevel::Event::ConfigureBounds { width, height } => {
                window.bounds = (width.max(0) as u32, height.max(0) as u32);
            }
            xdg_toplevel::Event::Close => window.closed = true,
            _ => {}
        }
    }
}

/// The numbers in an array as Wayland sends one.
fn numbers(bytes: &[u8]) -> impl Iterator<Item = u32> + '_ {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|four| u32::from_ne_bytes(*four))
}

impl<A: App + 'static> Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for Window<A> {
    fn event(
        window: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // In 120ths. The window keeps its size in units; its frame is
        // drawn again, finer or coarser, into buffers of the new size.
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            let scale = scale.max(1) as f64 / 120.0;
            // Without a viewport the buffer's pixels are the window's size.
            if window.viewport.is_some() && scale != window.scale {
                window.scale = scale;
                crate::set_scale(scale);
                window.dirty = true;
            }
        }
    }
}

impl<A: App + 'static> Dispatch<wl_callback::WlCallback, ()> for Window<A> {
    fn event(
        window: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            window.waiting_frame = false;
        }
    }
}

impl<A: App + 'static> Dispatch<wl_buffer::WlBuffer, usize> for Window<A> {
    fn event(
        window: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event
            && let Some(buffer) = window.buffers.get_mut(*index)
        {
            buffer.busy = false;
        }
    }
}

impl<A: App + 'static> Dispatch<wl_seat::WlSeat, ()> for Window<A> {
    fn event(
        _: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            if capabilities.contains(wl_seat::Capability::Pointer) {
                seat.get_pointer(qh, ());
            }
            if capabilities.contains(wl_seat::Capability::Keyboard) {
                seat.get_keyboard(qh, ());
            }
        }
    }
}

impl<A: App + 'static> Dispatch<wl_pointer::WlPointer, ()> for Window<A> {
    fn event(
        window: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let events = match event {
            wl_pointer::Event::Enter {
                surface_x,
                surface_y,
                ..
            }
            | wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                window.pointer = Point::new(surface_x, surface_y);
                vec![Event::PointerMove(window.pointer)]
            }
            wl_pointer::Event::Leave { .. } => vec![Event::PointerLeave],
            wl_pointer::Event::Button {
                serial,
                button: BUTTON_LEFT,
                state: WEnum::Value(state),
                ..
            } => {
                if state == wl_pointer::ButtonState::Pressed {
                    window.last_press = serial;
                    window.last_input = serial;
                    vec![Event::PointerDown(window.pointer)]
                } else {
                    vec![Event::PointerUp(window.pointer)]
                }
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
                value,
                ..
            } => vec![Event::Scroll(window.pointer, value * 2.0)],
            _ => Vec::new(),
        };
        window.handle_events(events);
    }
}

impl<A: App + 'static> Dispatch<wl_keyboard::WlKeyboard, ()> for Window<A> {
    fn event(
        window: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Key {
                serial,
                key,
                state: WEnum::Value(state),
                ..
            } => {
                let pressed = state == wl_keyboard::KeyState::Pressed;
                window.last_input = serial;
                window.handle_events(vec![Event::KeyCode { code: key, pressed }]);
                let modifier = window.modifiers.update(key, pressed);
                crate::set_modifiers(window.modifiers);
                if modifier || !pressed {
                    return;
                }
                let event = if let Some(special) = keys::key(key) {
                    Event::Key(special)
                } else if let Some(character) = keys::text(key, window.modifiers) {
                    Event::Text(character.to_string())
                } else if let Some(character) = keys::chord(key, window.modifiers) {
                    // Ctrl+W closes the window and Ctrl+Q ends the program,
                    // in every program but one that takes every key; and
                    // not inside another program's window.
                    let held = window.modifiers;
                    if held.control
                        && !held.alt
                        && !held.logo
                        && !held.shift
                        && matches!(character.to_ascii_lowercase(), 'w' | 'q')
                        && window.embedding.is_none()
                        && !window.app.takes_every_key()
                    {
                        window.closed = true;
                        return;
                    }
                    Event::Chord {
                        modifiers: window.modifiers,
                        character,
                    }
                } else {
                    return;
                };
                window.handle_events(vec![event]);
            }
            wl_keyboard::Event::Leave { .. } => {
                window.modifiers = Modifiers::default();
                crate::set_modifiers(window.modifiers);
            }
            _ => {}
        }
    }
}

impl<A: App + 'static> Dispatch<wl_data_device::WlDataDevice, ()> for Window<A> {
    fn event(
        window: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // What is on the clipboard now; nothing is dragged here yet.
        if let wl_data_device::Event::Selection { id } = event {
            if let Some(old) = window.offer.take()
                && Some(&old) != id.as_ref()
            {
                old.destroy();
            }
            window.offer = id;
        }
    }

    fn event_created_child(
        opcode: u16,
        qh: &QueueHandle<Self>,
    ) -> std::sync::Arc<dyn wayland_client::backend::ObjectData> {
        match opcode {
            wl_data_device::EVT_DATA_OFFER_OPCODE => qh.make_data::<wl_data_offer::WlDataOffer, _>(
                std::sync::Mutex::new(Vec::<String>::new()),
            ),
            _ => panic!("wl_data_device made an object with event {opcode}"),
        }
    }
}

impl<A: App + 'static> Dispatch<wl_data_offer::WlDataOffer, std::sync::Mutex<Vec<String>>>
    for Window<A>
{
    fn event(
        _: &mut Self,
        _: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        types: &std::sync::Mutex<Vec<String>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            types.lock().unwrap().push(mime_type);
        }
    }
}

impl<A: App + 'static> Dispatch<wl_data_source::WlDataSource, ()> for Window<A> {
    fn event(
        window: &mut Self,
        source: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            // Another program pastes: the text goes to it, beside, so a
            // slow reader holds the window up in nothing.
            wl_data_source::Event::Send { fd, .. } => {
                if let Some((_, text)) = window.source.as_ref().filter(|(s, _)| s == source) {
                    let text = text.clone();
                    std::thread::spawn(move || {
                        use std::io::Write;
                        let _ = std::fs::File::from(fd).write_all(text.as_bytes());
                    });
                }
            }
            // Something else was copied.
            wl_data_source::Event::Cancelled => {
                if window.source.as_ref().is_some_and(|(s, _)| s == source) {
                    window.source = None;
                }
                source.destroy();
            }
            _ => {}
        }
    }
}

impl<A: App + 'static> Dispatch<JarvisEmbeddingV1, ()> for Window<A> {
    fn event(
        window: &mut Self,
        _: &JarvisEmbeddingV1,
        event: jarvis_embedding_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let jarvis_embedding_v1::Event::MoveTo { display } = event;
        window.move_to = Some(display);
    }
}

delegate_noop!(@<A: App + 'static> Window<A>: ignore wl_compositor::WlCompositor);
delegate_noop!(@<A: App + 'static> Window<A>: ignore wl_surface::WlSurface);
delegate_noop!(@<A: App + 'static> Window<A>: ignore wl_shm::WlShm);
delegate_noop!(@<A: App + 'static> Window<A>: ignore wl_shm_pool::WlShmPool);
delegate_noop!(@<A: App + 'static> Window<A>: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
delegate_noop!(@<A: App + 'static> Window<A>: ignore wp_viewporter::WpViewporter);
delegate_noop!(@<A: App + 'static> Window<A>: ignore wp_viewport::WpViewport);
delegate_noop!(@<A: App + 'static> Window<A>: ignore wl_data_device_manager::WlDataDeviceManager);

#[cfg(test)]
mod tests {
    use super::{changed_area, pixels, union};

    #[test]
    fn a_size_in_units_has_pixels() {
        assert_eq!(pixels((720, 480), 1.0), (720, 480));
        assert_eq!(pixels((360, 688), 2.0), (720, 1376));
        // Rounded at a scale between; and never nothing.
        assert_eq!(pixels((731, 3), 1.75), (1279, 5));
        assert_eq!(pixels((0, 0), 1.5), (1, 1));
    }

    #[test]
    fn the_union_boxes_both() {
        assert_eq!(union(None, (3, 2, 4, 1)), (3, 2, 4, 1));
        assert_eq!(union(Some((3, 2, 4, 1)), (1, 5, 2, 2)), (1, 2, 6, 5));
    }

    #[test]
    fn the_changed_area_boxes_the_differences() {
        let (width, height) = (8, 6);
        let stride = width * 4;
        let old = vec![0u8; stride * height];
        assert_eq!(changed_area(&old, &old, stride), None);
        let mut new = old.clone();
        new[2 * stride + 3 * 4] = 1; // (3, 2)
        new[4 * stride + 5 * 4 + 2] = 1; // (5, 4)
        assert_eq!(changed_area(&old, &new, stride), Some((3, 2, 3, 3)));
    }
}

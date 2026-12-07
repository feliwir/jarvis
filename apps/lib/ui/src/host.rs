//! Showing other programs inside a window: the assistant's chat shows the
//! Weather program in an answer, live, and moves it to the desktop when
//! asked.
//!
//! A [`Host`] is a small Wayland server of the window's own. Each program
//! it [starts](Host::start) gets a socket of its own as its
//! `WAYLAND_DISPLAY`, and opens there as it would on the desktop: its
//! frames become a picture the window draws with [`embed`], and what the
//! user does on that picture goes back to the program as pointer and key
//! events. The server offers `jarvis_embedding_v1`, so a program built on
//! this toolkit knows it is shown this way ([`crate::embedded`]) and
//! draws a compact view; [`Host::move_out`] asks it to move to another
//! server (the desktop's), where it goes on as an ordinary window.
//!
//! Offered: `wl_compositor`, `wl_shm` (ARGB8888, XRGB8888), `wl_seat`
//! (pointer, keyboard), `xdg_wm_base` (toplevels only),
//! `wp_fractional_scale_manager_v1` with `wp_viewporter`, and
//! `jarvis_embedding_v1`. The program's first toplevel is what is shown.
//!
//! The programs are told the window's own scale ([`crate::scale`]), and
//! again when it changes, so their pictures are as fine as the window
//! around them; a picture's size in units is [`Host::size`].

use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use gfx::palette::{BODY, RADIUS_PANEL, SURFACE, TEXT_MUTED};
use gfx::{Canvas, Image, Point, Rect, Size, TextStyle};
use wayland_protocols::wp::fractional_scale::v1::server::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::wp::viewporter::server::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::shell::server::{
    xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};
use wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use wayland_server::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_pointer, wl_region, wl_seat, wl_shm,
    wl_shm_pool, wl_surface,
};
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, ListeningSocket, New,
    Resource, WEnum,
};

use crate::protocols::server::jarvis_embedding_v1::{self, JarvisEmbeddingV1};
use crate::{Context, Element, Event, Path, Widget};

/// Names a program shown by a [`Host`].
pub type GuestId = u32;

/// The next program's id: unique in the process, as it names its socket.
static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// Linux's left mouse button.
const BUTTON_LEFT: u32 = 0x110;

/// Where a program shown by a host is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Started; not shown yet.
    Starting,
    /// Shown in the window.
    Shown,
    /// Asked to move; gone from here once it has.
    Moving,
    /// On the other server now.
    Moved,
    /// Ended, or never came.
    Gone,
}

/// A program a host shows.
struct Guest {
    id: GuestId,
    /// Until the program connects.
    socket: Option<ListeningSocket>,
    child: Option<Child>,
    /// Set when its connection ends.
    left: Arc<AtomicBool>,
    status: Status,
    surface: Option<wl_surface::WlSurface>,
    toplevel: Option<xdg_toplevel::XdgToplevel>,
    embedding: Option<JarvisEmbeddingV1>,
    pointers: Vec<wl_pointer::WlPointer>,
    keyboards: Vec<wl_keyboard::WlKeyboard>,
    image: Option<Image>,
    /// The picture's size in units: what the program says its buffer is
    /// shown at, or the buffer's own size.
    size: Size,
    /// Where it is told the scale.
    scales: Vec<wp_fractional_scale_v1::WpFractionalScaleV1>,
    callbacks: Vec<wl_callback::WlCallback>,
    title: String,
    /// The pointer is on it, as it was told.
    hovered: bool,
    /// It has the keyboard, as it was told.
    focused: bool,
}

/// The server's state.
pub struct Server {
    guests: Vec<Guest>,
    serial: u32,
    started: Instant,
    /// A program's picture or title changed since the last poll.
    changed: bool,
    /// The scale the programs were last told, in 120ths.
    scale: u32,
    /// An empty file, as every keyboard's keymap: the toolkit reads raw
    /// key codes and needs none.
    keymap: Option<OwnedFd>,
}

impl Server {
    fn guest(&mut self, id: GuestId) -> Option<&mut Guest> {
        self.guests.iter_mut().find(|guest| guest.id == id)
    }

    fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1);
        self.serial
    }

    fn now(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }
}

/// Which program a connection is.
struct GuestClient {
    id: GuestId,
    left: Arc<AtomicBool>,
}

impl ClientData for GuestClient {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {
        self.left.store(true, Ordering::Relaxed);
    }
}

fn guest_of(client: &Client) -> Option<GuestId> {
    client.get_data::<GuestClient>().map(|data| data.id)
}

/// A Wayland server for programs shown inside a window.
pub struct Host {
    display: Display<Server>,
    server: Server,
}

impl Host {
    pub fn new() -> Result<Self, String> {
        Self::offering(true)
    }

    /// A server like a desktop's, which does not tell programs they are
    /// shown inside a window: they open as ordinary windows on it. For
    /// tests that play the desktop.
    pub fn plain() -> Result<Self, String> {
        Self::offering(false)
    }

    fn offering(embedding: bool) -> Result<Self, String> {
        let display = Display::<Server>::new().map_err(|e| e.to_string())?;
        let handle = display.handle();
        handle.create_global::<Server, wl_compositor::WlCompositor, ()>(5, ());
        handle.create_global::<Server, wl_shm::WlShm, ()>(1, ());
        handle.create_global::<Server, wl_seat::WlSeat, ()>(5, ());
        handle.create_global::<Server, xdg_wm_base::XdgWmBase, ()>(1, ());
        handle.create_global::<Server, wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, ()>(
            1,
            (),
        );
        handle.create_global::<Server, wp_viewporter::WpViewporter, ()>(1, ());
        if embedding {
            handle.create_global::<Server, JarvisEmbeddingV1, ()>(1, ());
        }
        let keymap = crate::wayland::memory_file().ok();
        Ok(Self {
            display,
            server: Server {
                guests: Vec::new(),
                serial: 0,
                started: Instant::now(),
                changed: false,
                scale: scale_now(),
                keymap,
            },
        })
    }

    /// A socket for a program to connect to, in `XDG_RUNTIME_DIR`: its
    /// id, and the `WAYLAND_DISPLAY` to give it.
    pub fn listen(&mut self) -> Result<(GuestId, String), String> {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("embed-{}-{id}", std::process::id());
        let socket = ListeningSocket::bind(&name).map_err(|e| format!("{name}: {e}"))?;
        self.server.guests.push(Guest {
            id,
            socket: Some(socket),
            child: None,
            left: Arc::new(AtomicBool::new(false)),
            status: Status::Starting,
            surface: None,
            toplevel: None,
            embedding: None,
            pointers: Vec::new(),
            keyboards: Vec::new(),
            image: None,
            size: Size::ZERO,
            scales: Vec::new(),
            callbacks: Vec::new(),
            title: String::new(),
            hovered: false,
            focused: false,
        });
        Ok((id, name))
    }

    /// Starts `command` shown here.
    pub fn start(&mut self, mut command: Command) -> Result<GuestId, String> {
        let (id, name) = self.listen()?;
        let child = command
            .env("WAYLAND_DISPLAY", &name)
            .spawn()
            .map_err(|e| format!("cannot start {:?}: {e}", command.get_program()));
        let guest = self.server.guest(id).expect("just added");
        match child {
            Ok(child) => guest.child = Some(child),
            Err(why) => {
                guest.status = Status::Gone;
                guest.socket = None;
                return Err(why);
            }
        }
        Ok(id)
    }

    /// Files to wait on: readable when a program connects or sends
    /// something (for `App::wake_fds`).
    pub fn fds(&mut self) -> Vec<RawFd> {
        let mut fds = vec![self.display.backend().poll_fd().as_raw_fd()];
        fds.extend(
            self.server
                .guests
                .iter()
                .filter_map(|guest| guest.socket.as_ref())
                .map(|socket| socket.as_fd().as_raw_fd()),
        );
        fds
    }

    /// Takes connections and requests, and tells programs their frames
    /// were shown. Returns whether anything shown changed.
    pub fn poll(&mut self) -> bool {
        let mut handle = self.display.handle();
        for guest in &mut self.server.guests {
            let Some(socket) = &guest.socket else {
                continue;
            };
            if let Ok(Some(stream)) = socket.accept() {
                let data = Arc::new(GuestClient {
                    id: guest.id,
                    left: guest.left.clone(),
                });
                if handle.insert_client(stream, data).is_ok() {
                    // One program per socket.
                    guest.socket = None;
                }
            }
        }
        let _ = self.display.dispatch_clients(&mut self.server);
        // The window's scale changed: the programs draw for the new one.
        let scale = scale_now();
        if scale != self.server.scale {
            self.server.scale = scale;
            for guest in &self.server.guests {
                for told in &guest.scales {
                    told.preferred_scale(scale);
                }
            }
        }
        let time = self.server.now();
        for guest in &mut self.server.guests {
            for callback in guest.callbacks.drain(..) {
                callback.done(time);
            }
            let ended = guest
                .child
                .as_mut()
                .is_some_and(|child| matches!(child.try_wait(), Ok(Some(_))));
            if guest.left.load(Ordering::Relaxed) || (ended && guest.status != Status::Moved) {
                let status = match guest.status {
                    Status::Moving | Status::Moved => Status::Moved,
                    _ => Status::Gone,
                };
                if status != guest.status {
                    guest.status = status;
                    guest.surface = None;
                    guest.toplevel = None;
                    guest.embedding = None;
                    guest.pointers.clear();
                    guest.keyboards.clear();
                    guest.scales.clear();
                    self.server.changed = true;
                }
            }
            if ended {
                // Reaped: the program is done here.
                guest.child = None;
            }
        }
        let _ = self.display.flush_clients();
        std::mem::take(&mut self.server.changed)
    }

    pub fn status(&self, id: GuestId) -> Status {
        self.server
            .guests
            .iter()
            .find(|guest| guest.id == id)
            .map_or(Status::Gone, |guest| guest.status)
    }

    /// The program's latest frame; after it moved or ended, its last.
    pub fn image(&self, id: GuestId) -> Option<Image> {
        self.server
            .guests
            .iter()
            .find(|guest| guest.id == id)
            .and_then(|guest| guest.image.clone())
    }

    /// The size of the program's picture in units, once it has one: the
    /// picture itself has as many pixels as the scale makes of that.
    pub fn size(&self, id: GuestId) -> Option<Size> {
        self.server
            .guests
            .iter()
            .find(|guest| guest.id == id && guest.image.is_some())
            .map(|guest| guest.size)
    }

    /// The title it gave its window.
    pub fn title(&self, id: GuestId) -> String {
        self.server
            .guests
            .iter()
            .find(|guest| guest.id == id)
            .map_or_else(String::new, |guest| guest.title.clone())
    }

    /// Whether the program can move to another server (it is built on
    /// this toolkit, which binds `jarvis_embedding_v1`).
    pub fn can_move(&self, id: GuestId) -> bool {
        self.server
            .guests
            .iter()
            .any(|guest| guest.id == id && guest.embedding.is_some())
    }

    /// Asks the program to open on the server `display` names (a
    /// `WAYLAND_DISPLAY`) and leave here. `false` if it cannot.
    pub fn move_out(&mut self, id: GuestId, display: &str) -> bool {
        let Some(guest) = self.server.guest(id) else {
            return false;
        };
        let Some(embedding) = &guest.embedding else {
            return false;
        };
        embedding.move_to(display.to_string());
        guest.status = Status::Moving;
        let _ = self.display.flush_clients();
        true
    }

    /// Asks the program to close; it is gone once it has.
    pub fn close(&mut self, id: GuestId) {
        if let Some(guest) = self.server.guest(id)
            && let Some(toplevel) = &guest.toplevel
        {
            toplevel.close();
        }
        let _ = self.display.flush_clients();
    }

    /// Something the user did on the program's picture.
    pub fn input(&mut self, id: GuestId, input: GuestInput) {
        let serial = self.server.next_serial();
        let time = self.server.now();
        let Some(guest) = self.server.guest(id) else {
            return;
        };
        let Some(surface) = guest.surface.clone() else {
            return;
        };
        let frame = |pointer: &wl_pointer::WlPointer| {
            if pointer.version() >= 5 {
                pointer.frame();
            }
        };
        match input {
            GuestInput::Pointer(Some(at)) => {
                for pointer in &guest.pointers {
                    if guest.hovered {
                        pointer.motion(time, at.x, at.y);
                    } else {
                        pointer.enter(serial, &surface, at.x, at.y);
                    }
                    frame(pointer);
                }
                guest.hovered = true;
            }
            GuestInput::Pointer(None) => {
                if guest.hovered {
                    for pointer in &guest.pointers {
                        pointer.leave(serial, &surface);
                        frame(pointer);
                    }
                }
                guest.hovered = false;
            }
            GuestInput::Button(pressed) => {
                let state = if pressed {
                    wl_pointer::ButtonState::Pressed
                } else {
                    wl_pointer::ButtonState::Released
                };
                for pointer in &guest.pointers {
                    pointer.button(serial, time, BUTTON_LEFT, state);
                    frame(pointer);
                }
            }
            GuestInput::Focus(on) => {
                if on != guest.focused {
                    for keyboard in &guest.keyboards {
                        if on {
                            keyboard.enter(serial, &surface, Vec::new());
                        } else {
                            keyboard.leave(serial, &surface);
                        }
                    }
                    guest.focused = on;
                }
            }
            GuestInput::Key { code, pressed } => {
                if guest.focused {
                    let state = if pressed {
                        wl_keyboard::KeyState::Pressed
                    } else {
                        wl_keyboard::KeyState::Released
                    };
                    for keyboard in &guest.keyboards {
                        keyboard.key(serial, time, code, state);
                    }
                }
            }
        }
        let _ = self.display.flush_clients();
    }
}

impl Drop for Host {
    /// Programs still shown here end with it; those that moved go on.
    fn drop(&mut self) {
        for guest in &mut self.server.guests {
            if let Some(toplevel) = &guest.toplevel
                && guest.status == Status::Shown
            {
                toplevel.close();
            }
        }
        let _ = self.display.flush_clients();
    }
}

/// What the user did on a program's picture, in its coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GuestInput {
    /// The pointer is at a point on it, or left it.
    Pointer(Option<Point>),
    /// The left button went down or up.
    Button(bool),
    /// It got the keyboard, or lost it.
    Focus(bool),
    /// A key went down or up (Linux's `KEY_*`).
    Key { code: u32, pressed: bool },
}

// ---- the widget ----

/// A program's picture (`image`, from [`Host::image`]) shown `size`
/// units large ([`Host::size`]; until it has a picture, the size to keep
/// free for it). What the user does on it becomes messages through
/// `on_input`, for [`Host::input`].
pub fn embed<M: 'static>(
    image: Option<Image>,
    size: Size,
    on_input: impl Fn(GuestInput) -> M + 'static,
) -> Element<M> {
    Element::new(Embed {
        size,
        image,
        on_input: Box::new(on_input),
        rect: Rect::ZERO,
    })
}

struct Embed<M> {
    image: Option<Image>,
    size: Size,
    on_input: Box<dyn Fn(GuestInput) -> M>,
    rect: Rect,
}

/// What an embedded picture keeps between frames.
#[derive(Default)]
struct EmbedState {
    hovered: bool,
    /// The button went down on it and is not up yet.
    pressed: bool,
    focused: bool,
}

impl<M: 'static> Widget<M> for Embed<M> {
    fn layout(&mut self, _cx: &mut Context<M>, _path: &Path, max: Size) -> Size {
        let size = Size::new(self.size.width.min(max.width), self.size.height);
        self.rect = Rect::from_origin_size(Point::ORIGIN, size);
        size
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, _path: &Path) {
        match &self.image {
            Some(image) => {
                // Its picture is `self.size` units large, whatever it has
                // in pixels; the window may leave it less width.
                canvas.push_clip(self.rect);
                canvas.image_in(image, Rect::from_origin_size(self.rect.origin(), self.size));
                canvas.pop_clip();
            }
            None => {
                canvas.fill_rounded(self.rect, RADIUS_PANEL, SURFACE);
                let text = cx.fonts.layout("…", &TextStyle::sans(BODY), None);
                let at = self.rect.center() - text.size().to_vec2() / 2.0;
                canvas.text(&text, at, TEXT_MUTED);
            }
        }
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        let local = |at: Point| Point::new(at.x - self.rect.x0, at.y - self.rect.y0);
        let state = cx.state.get::<EmbedState>(path);
        let mut out = Vec::new();
        let mut took = false;
        match event {
            Event::PointerMove(at) => {
                let inside = self.rect.contains(*at);
                if inside || state.pressed {
                    out.push(GuestInput::Pointer(Some(local(*at))));
                    state.hovered = true;
                } else if state.hovered {
                    out.push(GuestInput::Pointer(None));
                    state.hovered = false;
                }
            }
            Event::PointerLeave => {
                if state.hovered {
                    out.push(GuestInput::Pointer(None));
                    state.hovered = false;
                }
            }
            Event::PointerDown(at) => {
                if self.rect.contains(*at) {
                    state.pressed = true;
                    if !state.focused {
                        state.focused = true;
                        out.push(GuestInput::Focus(true));
                    }
                    out.push(GuestInput::Pointer(Some(local(*at))));
                    out.push(GuestInput::Button(true));
                    took = true;
                } else if state.focused {
                    state.focused = false;
                    out.push(GuestInput::Focus(false));
                }
            }
            Event::PointerUp(at) => {
                if state.pressed {
                    state.pressed = false;
                    out.push(GuestInput::Pointer(Some(local(*at))));
                    out.push(GuestInput::Button(false));
                    if !self.rect.contains(*at) {
                        state.hovered = false;
                        out.push(GuestInput::Pointer(None));
                    }
                    took = true;
                }
            }
            Event::KeyCode { code, pressed } if state.focused => {
                out.push(GuestInput::Key {
                    code: *code,
                    pressed: *pressed,
                });
                took = true;
            }
            // Keys as text are the program's, not the window's, while it
            // has the keyboard.
            Event::Key(_) | Event::Text(_) | Event::Chord { .. } if state.focused => took = true,
            _ => {}
        }
        if took && matches!(event, Event::PointerDown(_)) {
            // Text fields elsewhere let go of the keyboard.
            cx.state.focus = Some(path.clone());
        }
        for input in out {
            cx.messages.push((self.on_input)(input));
        }
        took
    }
}

// ---- the protocol ----

impl GlobalDispatch<wl_compositor::WlCompositor, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_compositor::WlCompositor>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_compositor::WlCompositor,
        request: wl_compositor::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_compositor::Request::CreateSurface { id } => {
                data_init.init(id, Mutex::new(Pending::default()));
            }
            wl_compositor::Request::CreateRegion { id } => {
                data_init.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_region::WlRegion, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_region::WlRegion,
        _: wl_region::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

/// What a surface has been given since its last commit.
#[derive(Default)]
struct Pending {
    buffer: Option<Option<wl_buffer::WlBuffer>>,
    callbacks: Vec<wl_callback::WlCallback>,
    /// What changed, in the buffer's pixels and in the surface's units.
    damage: Option<Rect>,
    damage_units: Option<Rect>,
    /// The size its buffer is shown at, in units (`wp_viewport`); it
    /// stays until changed.
    shown_at: Option<Size>,
}

/// The scale to tell programs: the window's own, in 120ths.
fn scale_now() -> u32 {
    (crate::scale() * 120.0).round().max(1.0) as u32
}

/// The box `x, y, width, height` as a rectangle.
fn boxed(x: i32, y: i32, width: i32, height: i32) -> Rect {
    Rect::new(
        x as f64,
        y as f64,
        x as f64 + width as f64,
        y as f64 + height as f64,
    )
}

impl Dispatch<wl_surface::WlSurface, Mutex<Pending>> for Server {
    fn request(
        server: &mut Self,
        client: &Client,
        surface: &wl_surface::WlSurface,
        request: wl_surface::Request,
        pending: &Mutex<Pending>,
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let mut pending = pending.lock().unwrap();
        match request {
            wl_surface::Request::Attach { buffer, .. } => pending.buffer = Some(buffer),
            wl_surface::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                let rect = boxed(x, y, width, height);
                pending.damage = Some(pending.damage.map_or(rect, |d| d.union(rect)));
            }
            wl_surface::Request::Damage {
                x,
                y,
                width,
                height,
            } => {
                let rect = boxed(x, y, width, height);
                pending.damage_units = Some(pending.damage_units.map_or(rect, |d| d.union(rect)));
            }
            wl_surface::Request::Frame { callback } => {
                pending.callbacks.push(data_init.init(callback, ()));
            }
            wl_surface::Request::Commit => {
                let callbacks = std::mem::take(&mut pending.callbacks);
                // Damage in units cannot be placed in the buffer without
                // more care than it is worth here: the whole picture then.
                let damage = pending
                    .damage
                    .take()
                    .filter(|_| pending.damage_units.is_none());
                pending.damage_units = None;
                let shown_at = pending.shown_at;
                let buffer = pending.buffer.take();
                let Some(guest) = guest_of(client).and_then(|id| server.guest(id)) else {
                    return;
                };
                guest.callbacks.extend(callbacks);
                // Only the program's window is shown.
                if guest.surface.as_ref() != Some(surface) {
                    if let Some(Some(buffer)) = buffer {
                        buffer.release();
                    }
                    return;
                }
                if let Some(buffer) = buffer {
                    let kept = guest.image.take().zip(damage);
                    guest.image = buffer.as_ref().and_then(|b| read_buffer(b, kept));
                    if let Some(buffer) = &buffer {
                        buffer.release();
                    }
                    if let Some(image) = &guest.image {
                        guest.size = shown_at.unwrap_or(image.size());
                    }
                    if guest.image.is_some() && guest.status == Status::Starting {
                        guest.status = Status::Shown;
                    }
                    server.changed = true;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_callback::WlCallback,
        _: wl_callback::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

// ---- shared memory ----

/// A program's memory, mapped here.
struct Pool {
    fd: OwnedFd,
    map: Mutex<(*mut u8, usize)>,
}

// SAFETY: the mapping is only read, and changed under the lock.
unsafe impl Send for Pool {}
unsafe impl Sync for Pool {}

impl Drop for Pool {
    fn drop(&mut self) {
        let (address, length) = *self.map.lock().unwrap();
        if !address.is_null() {
            // SAFETY: mapped by `map`, with this length.
            unsafe {
                let _ = rustix::mm::munmap(address.cast(), length);
            }
        }
    }
}

fn map(fd: &OwnedFd, size: usize) -> *mut u8 {
    // SAFETY: a fresh read-only shared mapping of the program's file.
    unsafe {
        rustix::mm::mmap(
            std::ptr::null_mut(),
            size,
            rustix::mm::ProtFlags::READ,
            rustix::mm::MapFlags::SHARED,
            fd,
            0,
        )
    }
    .map_or(std::ptr::null_mut(), |address| address.cast())
}

struct BufferData {
    pool: Arc<Pool>,
    offset: usize,
    width: u32,
    height: u32,
    stride: usize,
    opaque: bool,
}

/// A buffer's pixels as a picture; with the picture before it and what
/// changed since (`kept`), only that part is read.
fn read_buffer(buffer: &wl_buffer::WlBuffer, kept: Option<(Image, Rect)>) -> Option<Image> {
    let data = buffer.data::<BufferData>()?;
    let (address, length) = *data.pool.map.lock().unwrap();
    let needed = data.offset + data.stride * data.height as usize;
    if address.is_null() || needed > length || data.width == 0 || data.height == 0 {
        return None;
    }
    // SAFETY: mapped, `length` bytes; the program may change them while
    // they are read, which only spoils the picture.
    let bytes =
        unsafe { std::slice::from_raw_parts(address.add(data.offset), needed - data.offset) };
    let width = data.width.min(u16::MAX as u32) as u16;
    let height = data.height.min(u16::MAX as u32) as u16;
    if let Some((mut image, changed)) = kept
        && image.size() == Size::new(width as f64, height as f64)
        && image.opaque() == data.opaque
    {
        image.update_bgra(data.stride, bytes, changed);
        return Some(image);
    }
    Some(Image::from_bgra(
        width,
        height,
        data.stride,
        bytes,
        data.opaque,
    ))
}

impl GlobalDispatch<wl_shm::WlShm, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_shm::WlShm>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let shm = data_init.init(resource, ());
        shm.format(wl_shm::Format::Argb8888);
        shm.format(wl_shm::Format::Xrgb8888);
    }
}

impl Dispatch<wl_shm::WlShm, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_shm::WlShm,
        request: wl_shm::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wl_shm::Request::CreatePool { id, fd, size } = request {
            let size = size.max(0) as usize;
            let address = map(&fd, size);
            data_init.init(
                id,
                Arc::new(Pool {
                    fd,
                    map: Mutex::new((address, size)),
                }),
            );
        }
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, Arc<Pool>> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_shm_pool::WlShmPool,
        request: wl_shm_pool::Request,
        pool: &Arc<Pool>,
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_shm_pool::Request::CreateBuffer {
                id,
                offset,
                width,
                height,
                stride,
                format,
            } => {
                data_init.init(
                    id,
                    BufferData {
                        pool: pool.clone(),
                        offset: offset.max(0) as usize,
                        width: width.max(0) as u32,
                        height: height.max(0) as u32,
                        stride: stride.max(0) as usize,
                        opaque: format == WEnum::Value(wl_shm::Format::Xrgb8888),
                    },
                );
            }
            wl_shm_pool::Request::Resize { size } => {
                let mut map_ = pool.map.lock().unwrap();
                let (address, length) = *map_;
                if !address.is_null() {
                    // SAFETY: mapped by `map`, with this length.
                    unsafe {
                        let _ = rustix::mm::munmap(address.cast(), length);
                    }
                }
                let size = size.max(0) as usize;
                *map_ = (map(&pool.fd, size), size);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, BufferData> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Request,
        _: &BufferData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

// ---- input ----

impl GlobalDispatch<wl_seat::WlSeat, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_seat::WlSeat>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let seat = data_init.init(resource, ());
        seat.capabilities(wl_seat::Capability::Pointer | wl_seat::Capability::Keyboard);
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Server {
    fn request(
        server: &mut Self,
        client: &Client,
        _: &wl_seat::WlSeat,
        request: wl_seat::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let id = guest_of(client);
        match request {
            wl_seat::Request::GetPointer { id: new } => {
                let pointer = data_init.init(new, ());
                if let Some(guest) = id.and_then(|id| server.guest(id)) {
                    guest.pointers.push(pointer);
                }
            }
            wl_seat::Request::GetKeyboard { id: new } => {
                let keyboard = data_init.init(new, ());
                if let Some(keymap) = &server.keymap {
                    keyboard.keymap(wl_keyboard::KeymapFormat::NoKeymap, keymap.as_fd(), 0);
                }
                if let Some(guest) = id.and_then(|id| server.guest(id)) {
                    guest.keyboards.push(keyboard);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_pointer::WlPointer,
        _: wl_pointer::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_keyboard::WlKeyboard,
        _: wl_keyboard::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

// ---- windows ----

impl GlobalDispatch<xdg_wm_base::XdgWmBase, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<xdg_wm_base::XdgWmBase>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &xdg_wm_base::XdgWmBase,
        request: xdg_wm_base::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_wm_base::Request::GetXdgSurface { id, surface } => {
                data_init.init(id, surface);
            }
            xdg_wm_base::Request::CreatePositioner { id } => {
                data_init.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_positioner::XdgPositioner, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &xdg_positioner::XdgPositioner,
        _: xdg_positioner::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<xdg_surface::XdgSurface, wl_surface::WlSurface> for Server {
    fn request(
        server: &mut Self,
        client: &Client,
        xdg: &xdg_surface::XdgSurface,
        request: xdg_surface::Request,
        surface: &wl_surface::WlSurface,
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_surface::Request::GetToplevel { id } => {
                let toplevel = data_init.init(id, ());
                let serial = server.next_serial();
                let Some(guest) = guest_of(client).and_then(|id| server.guest(id)) else {
                    return;
                };
                // The first is shown; others are left alone.
                if guest.toplevel.is_none() {
                    guest.toplevel = Some(toplevel.clone());
                    guest.surface = Some(surface.clone());
                }
                // Its own size: its compact view's.
                toplevel.configure(0, 0, Vec::new());
                xdg.configure(serial);
            }
            xdg_surface::Request::GetPopup { .. } => {
                xdg.post_error(
                    xdg_wm_base::Error::InvalidPopupParent,
                    "no popups inside another window",
                );
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Server {
    fn request(
        server: &mut Self,
        client: &Client,
        toplevel: &xdg_toplevel::XdgToplevel,
        request: xdg_toplevel::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let xdg_toplevel::Request::SetTitle { title } = request
            && let Some(guest) = guest_of(client).and_then(|id| server.guest(id))
            && guest.toplevel.as_ref() == Some(toplevel)
        {
            guest.title = title;
            server.changed = true;
        }
    }
}

// ---- scale ----

impl GlobalDispatch<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, ()> for Server {
    fn request(
        server: &mut Self,
        client: &Client,
        _: &wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        request: wp_fractional_scale_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_fractional_scale_manager_v1::Request::GetFractionalScale { id, .. } = request {
            let told = data_init.init(id, ());
            told.preferred_scale(server.scale);
            if let Some(guest) = guest_of(client).and_then(|id| server.guest(id)) {
                guest.scales.push(told);
            }
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        _: wp_fractional_scale_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        server: &mut Self,
        _: ClientId,
        told: &wp_fractional_scale_v1::WpFractionalScaleV1,
        _: &(),
    ) {
        for guest in &mut server.guests {
            guest.scales.retain(|one| one != told);
        }
    }
}

impl GlobalDispatch<wp_viewporter::WpViewporter, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wp_viewporter::WpViewporter>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<wp_viewporter::WpViewporter, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wp_viewporter::WpViewporter,
        request: wp_viewporter::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_viewporter::Request::GetViewport { id, surface } = request {
            data_init.init(id, surface);
        }
    }
}

impl Dispatch<wp_viewport::WpViewport, wl_surface::WlSurface> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wp_viewport::WpViewport,
        request: wp_viewport::Request,
        surface: &wl_surface::WlSurface,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(pending) = surface.data::<Mutex<Pending>>() else {
            return;
        };
        let mut pending = pending.lock().unwrap();
        match request {
            // -1, -1 unsets it. A source rectangle is not taken: the
            // whole buffer is shown.
            wp_viewport::Request::SetDestination { width, height } => {
                pending.shown_at =
                    (width > 0 && height > 0).then(|| Size::new(width as f64, height as f64));
            }
            wp_viewport::Request::Destroy => pending.shown_at = None,
            _ => {}
        }
    }
}

impl GlobalDispatch<JarvisEmbeddingV1, ()> for Server {
    fn bind(
        server: &mut Self,
        _: &DisplayHandle,
        client: &Client,
        resource: New<JarvisEmbeddingV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let embedding = data_init.init(resource, ());
        if let Some(guest) = guest_of(client).and_then(|id| server.guest(id)) {
            guest.embedding = Some(embedding);
        }
    }
}

impl Dispatch<JarvisEmbeddingV1, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &JarvisEmbeddingV1,
        _: jarvis_embedding_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

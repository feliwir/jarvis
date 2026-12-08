//! The Wayland protocol, server side: the globals the desktop offers and
//! what it does with each request.
//!
//! Offered: `wl_compositor`, `wl_subcompositor` (see `subsurfaces`),
//! `wl_shm` (ARGB8888 and XRGB8888), `wl_seat` (pointer and keyboard),
//! `wl_output`, `xdg_wm_base` (toplevel windows; popups are refused
//! for now), and `wp_fractional_scale_manager_v1` with `wp_viewporter`;
//! `wl_data_device_manager`, the clipboard, is in `clipboard`.
//! A surface's contents are copied out of its buffer at commit and the
//! buffer released at once, so clients may reuse it straight away.
//!
//! Everything a client is told and tells is in units, as Wayland has it
//! (its "surface coordinates"); only buffers are in pixels. A client
//! that takes the screen's scale (`wp_fractional_scale_v1`, or the whole
//! number `wl_output` gives) draws a buffer that many times finer and
//! says what size it is shown at (`wp_viewport`, `set_buffer_scale`);
//! one that does not is shown a unit for each pixel, stretched.

use std::os::fd::{AsFd, OwnedFd};
use std::sync::Mutex;

use gfx::{Image, Point, Rect, Size};
use wayland_protocols::wp::fractional_scale::v1::server::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::wp::viewporter::server::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::shell::server::{
    xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};
use wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use wayland_server::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_region, wl_seat,
    wl_shm, wl_shm_pool, wl_surface,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
};

use crate::screen::Screen;
use crate::{Desktop, Edges, Window};

pub struct ClientState;

impl ClientData for ClientState {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {}
}

pub fn create_globals(handle: &DisplayHandle, screen: &Screen) {
    handle.create_global::<Desktop, wl_compositor::WlCompositor, ()>(5, ());
    handle
        .create_global::<Desktop, wayland_server::protocol::wl_subcompositor::WlSubcompositor, ()>(
            1,
            (),
        );
    handle.create_global::<Desktop, wl_shm::WlShm, ()>(1, ());
    handle.create_global::<Desktop, wl_seat::WlSeat, ()>(7, ());
    handle.create_global::<Desktop, wl_output::WlOutput, (u32, u32)>(
        3,
        (screen.width, screen.height),
    );
    // 4: windows are told how much room there is (`configure_bounds`).
    handle.create_global::<Desktop, xdg_wm_base::XdgWmBase, ()>(5, ());
    handle
        .create_global::<Desktop, wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, ()>(
            1,
            (),
        );
    handle.create_global::<Desktop, wp_viewporter::WpViewporter, ()>(1, ());
}

/// How a surface's buffer is shown: what the client said of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    /// The size in units (`wp_viewport.set_destination`), if it said.
    destination: Option<Size>,
    /// Else: this many pixels of the buffer a unit
    /// (`wl_surface.set_buffer_scale`).
    buffer_scale: f64,
}

impl Default for Shown {
    fn default() -> Self {
        Self {
            destination: None,
            buffer_scale: 1.0,
        }
    }
}

impl Shown {
    /// The size in units of a surface whose buffer is `pixels` large.
    pub fn size(&self, pixels: Size) -> Size {
        self.destination
            .unwrap_or(Size::new(pixels.width, pixels.height) / self.buffer_scale)
    }

    /// `rect`, a part of a buffer `pixels` large, in the surface's units.
    pub fn units(&self, rect: Rect, pixels: Size) -> Rect {
        let size = self.size(pixels);
        if pixels.is_zero_area() {
            return Rect::ZERO;
        }
        let (x, y) = (size.width / pixels.width, size.height / pixels.height);
        Rect::new(rect.x0 * x, rect.y0 * y, rect.x1 * x, rect.y1 * y)
    }

    /// `rect`, in the surface's units, in the pixels of its buffer.
    fn pixels(&self, rect: Rect, pixels: Size) -> Rect {
        let size = self.size(pixels);
        if size.is_zero_area() {
            return Rect::ZERO;
        }
        let (x, y) = (pixels.width / size.width, pixels.height / size.height);
        Rect::new(rect.x0 * x, rect.y0 * y, rect.x1 * x, rect.y1 * y).expand()
    }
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

// ---- surfaces ----

/// What a surface has been given since its last commit.
#[derive(Default)]
pub struct Pending {
    buffer: Option<Option<wl_buffer::WlBuffer>>,
    callbacks: Vec<wl_callback::WlCallback>,
    /// What changed, in the buffer's pixels (`damage_buffer`).
    damage: Option<Rect>,
    /// What changed, in the surface's units (`damage`).
    damage_units: Option<Rect>,
    /// How its buffer is shown; this stays from commit to commit.
    shown: Shown,
}

pub struct SurfaceData(Mutex<Pending>);

impl GlobalDispatch<wl_compositor::WlCompositor, ()> for Desktop {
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

impl Dispatch<wl_compositor::WlCompositor, ()> for Desktop {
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
                data_init.init(id, SurfaceData(Mutex::new(Pending::default())));
            }
            wl_compositor::Request::CreateRegion { id } => {
                data_init.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_region::WlRegion, ()> for Desktop {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_region::WlRegion,
        _: wl_region::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // Regions (opaque, input) are not used: every window is a rectangle.
    }
}

impl Dispatch<wl_surface::WlSurface, SurfaceData> for Desktop {
    fn request(
        desktop: &mut Self,
        _: &Client,
        surface: &wl_surface::WlSurface,
        request: wl_surface::Request,
        data: &SurfaceData,
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let mut pending = data.0.lock().unwrap();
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
            wl_surface::Request::SetBufferScale { scale } => {
                pending.shown.buffer_scale = scale.max(1) as f64;
            }
            wl_surface::Request::Frame { callback } => {
                pending.callbacks.push(data_init.init(callback, ()));
            }
            wl_surface::Request::Commit => {
                let callbacks = std::mem::take(&mut pending.callbacks);
                desktop
                    .callbacks
                    .entry(surface.id())
                    .or_default()
                    .extend(callbacks);
                let shown = pending.shown;
                let buffer = pending.buffer.take();
                // All that changed, in the buffer's pixels.
                let mut damage = pending.damage.take();
                if let Some(units) = pending.damage_units.take()
                    && let Some(pixels) = buffer
                        .as_ref()
                        .and_then(|b| b.as_ref())
                        .and_then(buffer_size)
                {
                    let rect = shown.pixels(units, pixels);
                    damage = Some(damage.map_or(rect, |d| d.union(rect)));
                }
                drop(pending);
                if desktop.commit_subsurface(surface, buffer.clone(), damage, shown) {
                    return;
                }
                if let Some(buffer) = buffer {
                    let before = desktop
                        .window_mut(&surface.id())
                        .filter(|w| w.visible())
                        .map(|w| w.rect());
                    // The picture the window has, to change only where
                    // the client says it did.
                    let kept = desktop
                        .window_mut(&surface.id())
                        .and_then(|w| w.image.take())
                        .zip(damage);
                    let image = buffer.as_ref().and_then(|b| read_buffer(b, kept));
                    if let Some(buffer) = &buffer {
                        buffer.release();
                    }
                    let pixels = image.as_ref().map_or(Size::ZERO, Image::size);
                    if let Some(window) = desktop.window_mut(&surface.id()) {
                        window.mapped = image.is_some();
                        window.image = image;
                        window.shown = shown;
                    }
                    // A window of a new size stays on the screen, or, its
                    // edges dragged, where its other edges were.
                    let resized = desktop
                        .window_mut(&surface.id())
                        .filter(|w| w.visible())
                        .is_some_and(|w| Some(w.rect().size()) != before.map(|r| r.size()));
                    if resized {
                        desktop.resized(&surface.id());
                    }
                    let after = desktop
                        .window_mut(&surface.id())
                        .filter(|w| w.visible())
                        .map(|w| w.rect());
                    match (before, after, damage) {
                        // Same place and size: only what the client changed.
                        (Some(before), Some(after), Some(damage)) if before == after => {
                            // A pixel more: a stretched picture's pixels
                            // reach into their neighbours.
                            let changed = shown
                                .units(damage, pixels)
                                .inflate(1.0, 1.0)
                                .intersect(Rect::from_origin_size(Point::ORIGIN, after.size()));
                            if !changed.is_zero_area() {
                                desktop.damage(changed + after.origin().to_vec2());
                            }
                        }
                        // Where it was, and where it is now, with the shadow.
                        _ => {
                            for rect in before.into_iter().chain(after) {
                                desktop
                                    .damage(rect.inflate(crate::SHADOW_ROOM, crate::SHADOW_ROOM));
                            }
                        }
                    }
                }
                // What its subsurfaces waited for shows with it.
                desktop.apply_children(&surface.id());
            }
            wl_surface::Request::Destroy => desktop.remove_surface(&surface.id()),
            _ => {}
        }
    }

    fn destroyed(
        desktop: &mut Self,
        _: ClientId,
        surface: &wl_surface::WlSurface,
        _: &SurfaceData,
    ) {
        desktop.remove_surface(&surface.id());
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Desktop {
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

/// A pool of client memory, mapped here.
pub struct Pool {
    _fd: OwnedFd,
    map: Mutex<(*mut u8, usize)>,
}

// SAFETY: the mapping is only read, under the mutex.
unsafe impl Send for Pool {}
unsafe impl Sync for Pool {}

impl Drop for Pool {
    fn drop(&mut self) {
        let (address, length) = *self.map.lock().unwrap();
        if !address.is_null() {
            // SAFETY: mapped in `map_pool` with this length.
            unsafe {
                let _ = rustix::mm::munmap(address.cast(), length);
            }
        }
    }
}

fn map_pool(fd: &OwnedFd, size: usize) -> *mut u8 {
    // SAFETY: a shared, read-only mapping of the client's file.
    unsafe {
        rustix::mm::mmap(
            std::ptr::null_mut(),
            size,
            rustix::mm::ProtFlags::READ,
            rustix::mm::MapFlags::SHARED,
            fd.as_fd(),
            0,
        )
    }
    .map_or(std::ptr::null_mut(), |p| p.cast())
}

pub struct BufferData {
    pool: std::sync::Arc<Pool>,
    offset: usize,
    width: u32,
    height: u32,
    stride: usize,
    opaque: bool,
}

/// A buffer's size in pixels.
fn buffer_size(buffer: &wl_buffer::WlBuffer) -> Option<Size> {
    let data = buffer.data::<BufferData>()?;
    Some(Size::new(data.width as f64, data.height as f64))
}

/// A buffer's pixels as a picture, if they are where it says. With the
/// picture of the buffer before it (`kept`) and what changed since, only
/// that part is read, if the two are alike.
pub fn read_buffer(buffer: &wl_buffer::WlBuffer, kept: Option<(Image, Rect)>) -> Option<Image> {
    let data = buffer.data::<BufferData>()?;
    let (address, length) = *data.pool.map.lock().unwrap();
    let needed = data.offset + data.stride * data.height as usize;
    if address.is_null() || needed > length || data.width == 0 || data.height == 0 {
        return None;
    }
    // SAFETY: mapped, `length` bytes; the client may change them while
    // they are read, which only spoils the picture.
    let bytes =
        unsafe { std::slice::from_raw_parts(address.add(data.offset), needed - data.offset) };
    let width = data.width.min(u16::MAX as u32) as u16;
    let height = data.height.min(u16::MAX as u32) as u16;
    if let Some((mut image, changed)) = kept
        && image.size() == gfx::Size::new(width as f64, height as f64)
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

impl GlobalDispatch<wl_shm::WlShm, ()> for Desktop {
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

impl Dispatch<wl_shm::WlShm, ()> for Desktop {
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
            let map = map_pool(&fd, size);
            data_init.init(
                id,
                std::sync::Arc::new(Pool {
                    _fd: fd,
                    map: Mutex::new((map, size)),
                }),
            );
        }
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, std::sync::Arc<Pool>> for Desktop {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_shm_pool::WlShmPool,
        request: wl_shm_pool::Request,
        pool: &std::sync::Arc<Pool>,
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
                let opaque = matches!(format, WEnum::Value(wl_shm::Format::Xrgb8888));
                data_init.init(
                    id,
                    BufferData {
                        pool: pool.clone(),
                        offset: offset.max(0) as usize,
                        width: width.max(0) as u32,
                        height: height.max(0) as u32,
                        stride: stride.max(0) as usize,
                        opaque,
                    },
                );
            }
            wl_shm_pool::Request::Resize { size } => {
                let mut map = pool.map.lock().unwrap();
                if !map.0.is_null() {
                    // SAFETY: mapped with this length.
                    unsafe {
                        let _ = rustix::mm::munmap(map.0.cast(), map.1);
                    }
                }
                let size = size.max(0) as usize;
                *map = (map_pool(&pool._fd, size), size);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, BufferData> for Desktop {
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

impl GlobalDispatch<wl_seat::WlSeat, ()> for Desktop {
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
        if seat.version() >= 2 {
            seat.name("seat0".into());
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Desktop {
    fn request(
        desktop: &mut Self,
        _: &Client,
        _: &wl_seat::WlSeat,
        request: wl_seat::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_seat::Request::GetPointer { id } => {
                let pointer = data_init.init(id, ());
                desktop.pointers.push(pointer);
            }
            wl_seat::Request::GetKeyboard { id } => {
                let keyboard = data_init.init(id, ());
                if let Some((fd, size)) = &desktop.keymap {
                    keyboard.keymap(wl_keyboard::KeymapFormat::XkbV1, fd.as_fd(), *size);
                }
                if keyboard.version() >= 4 {
                    keyboard.repeat_info(25, 500);
                }
                desktop.keyboards.push(keyboard);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Desktop {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_pointer::WlPointer,
        _: wl_pointer::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // Cursor images are not taken: the desktop draws its own arrow.
    }

    fn destroyed(desktop: &mut Self, _: ClientId, pointer: &wl_pointer::WlPointer, _: &()) {
        desktop.pointers.retain(|p| p != pointer);
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Desktop {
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

    fn destroyed(desktop: &mut Self, _: ClientId, keyboard: &wl_keyboard::WlKeyboard, _: &()) {
        desktop.keyboards.retain(|k| k != keyboard);
    }
}

// ---- output ----

impl GlobalDispatch<wl_output::WlOutput, (u32, u32)> for Desktop {
    fn bind(
        desktop: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_output::WlOutput>,
        &(width, height): &(u32, u32),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let output = data_init.init(resource, ());
        output.geometry(
            0,
            0,
            0,
            0,
            wl_output::Subpixel::Unknown,
            "Jarvis".into(),
            "Screen".into(),
            wl_output::Transform::Normal,
        );
        output.mode(
            wl_output::Mode::Current | wl_output::Mode::Preferred,
            width as i32,
            height as i32,
            60_000,
        );
        if output.version() >= 2 {
            output.scale(whole_scale(desktop.screen.scale));
            output.done();
        }
        desktop.outputs.push(output);
    }
}

/// The scale for clients that take only whole ones: the next above, so
/// what they draw is made smaller, not larger, to fit.
pub fn whole_scale(scale: f64) -> i32 {
    scale.ceil().max(1.0) as i32
}

/// A scale as `wp_fractional_scale_v1` sends it: in 120ths.
pub fn scale_in_120ths(scale: f64) -> u32 {
    (scale * 120.0).round().max(1.0) as u32
}

impl Dispatch<wl_output::WlOutput, ()> for Desktop {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_output::WlOutput,
        _: wl_output::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(desktop: &mut Self, _: ClientId, output: &wl_output::WlOutput, _: &()) {
        desktop.outputs.retain(|one| one != output);
    }
}

// ---- scale ----

impl GlobalDispatch<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, ()> for Desktop {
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

impl Dispatch<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, ()> for Desktop {
    fn request(
        desktop: &mut Self,
        _: &Client,
        _: &wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        request: wp_fractional_scale_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        // One screen: every surface is told its scale, now and whenever
        // it changes (`Desktop::set_scale`).
        if let wp_fractional_scale_manager_v1::Request::GetFractionalScale { id, .. } = request {
            let told = data_init.init(id, ());
            told.preferred_scale(scale_in_120ths(desktop.screen.scale));
            desktop.scales.push(told);
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for Desktop {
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
        desktop: &mut Self,
        _: ClientId,
        told: &wp_fractional_scale_v1::WpFractionalScaleV1,
        _: &(),
    ) {
        desktop.scales.retain(|one| one != told);
    }
}

impl GlobalDispatch<wp_viewporter::WpViewporter, ()> for Desktop {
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

impl Dispatch<wp_viewporter::WpViewporter, ()> for Desktop {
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

impl Dispatch<wp_viewport::WpViewport, wl_surface::WlSurface> for Desktop {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wp_viewport::WpViewport,
        request: wp_viewport::Request,
        surface: &wl_surface::WlSurface,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(data) = surface.data::<SurfaceData>() else {
            return;
        };
        let mut pending = data.0.lock().unwrap();
        match request {
            // -1, -1 unsets it. A source rectangle is not taken: the
            // whole buffer is shown. It holds from the next commit.
            wp_viewport::Request::SetDestination { width, height } => {
                pending.shown.destination =
                    (width > 0 && height > 0).then(|| Size::new(width as f64, height as f64));
            }
            wp_viewport::Request::Destroy => pending.shown.destination = None,
            _ => {}
        }
    }
}

// ---- windows ----

impl GlobalDispatch<xdg_wm_base::XdgWmBase, ()> for Desktop {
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

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Desktop {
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

impl Dispatch<xdg_positioner::XdgPositioner, ()> for Desktop {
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

impl Dispatch<xdg_surface::XdgSurface, wl_surface::WlSurface> for Desktop {
    fn request(
        desktop: &mut Self,
        _: &Client,
        xdg: &xdg_surface::XdgSurface,
        request: xdg_surface::Request,
        surface: &wl_surface::WlSurface,
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_surface::Request::GetToplevel { id } => {
                let toplevel = data_init.init(id, surface.clone());
                if desktop.subsurfaces.get(&surface.id()).is_some() {
                    xdg.post_error(xdg_wm_base::Error::Role, "the surface is a subsurface");
                    return;
                }
                let born = desktop.next_serial();
                desktop.add_window(Window {
                    surface: surface.clone(),
                    xdg: xdg.clone(),
                    toplevel: toplevel.clone(),
                    title: String::new(),
                    position: gfx::Point::ORIGIN,
                    image: None,
                    shown: Shown::default(),
                    filled: false,
                    mapped: false,
                    hidden: false,
                    maximized: false,
                    wanted: None,
                    restore: None,
                    anchor: None,
                    born,
                    app_id: String::new(),
                });
                // Any size the client likes, or the screen's on a small
                // one; then it draws.
                desktop.configure(&surface.id());
                desktop.focus(surface);
            }
            xdg_surface::Request::GetPopup { .. } => {
                xdg.post_error(
                    xdg_wm_base::Error::InvalidPopupParent,
                    "popups are not supported yet",
                );
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, wl_surface::WlSurface> for Desktop {
    fn request(
        desktop: &mut Self,
        _: &Client,
        _: &xdg_toplevel::XdgToplevel,
        request: xdg_toplevel::Request,
        surface: &wl_surface::WlSurface,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel::Request::SetTitle { title } => {
                if let Some(window) = desktop.window_mut(&surface.id()) {
                    window.title = title;
                }
                desktop.damage_bar();
            }
            xdg_toplevel::Request::SetAppId { app_id } => {
                if let Some(window) = desktop.window_mut(&surface.id()) {
                    window.app_id = app_id;
                }
            }
            xdg_toplevel::Request::Move { .. } => desktop.start_move(surface),
            xdg_toplevel::Request::Resize { edges, .. } => {
                // Bits, as xdg-shell numbers them: top, bottom, left, right.
                let bits = u32::from(edges);
                let side = |low: u32, high: u32| match (bits & low != 0, bits & high != 0) {
                    (true, _) => -1,
                    (_, true) => 1,
                    _ => 0,
                };
                desktop.start_resize(
                    surface,
                    Edges {
                        x: side(4, 8),
                        y: side(1, 2),
                    },
                );
            }
            xdg_toplevel::Request::SetMaximized => desktop.set_maximized(&surface.id(), true),
            xdg_toplevel::Request::UnsetMaximized => desktop.set_maximized(&surface.id(), false),
            xdg_toplevel::Request::SetMinimized => desktop.hide(&surface.id()),
            xdg_toplevel::Request::Destroy => desktop.remove_surface(&surface.id()),
            _ => {}
        }
    }

    fn destroyed(
        desktop: &mut Self,
        _: ClientId,
        _: &xdg_toplevel::XdgToplevel,
        surface: &wl_surface::WlSurface,
    ) {
        desktop.remove_surface(&surface.id());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_buffer_is_shown_at_a_size_in_units() {
        let pixels = Size::new(1080.0, 720.0);
        // Nothing said: a unit a pixel.
        assert_eq!(Shown::default().size(pixels), pixels);
        // A whole scale; and a size said outright, which wins.
        let twice = Shown {
            destination: None,
            buffer_scale: 2.0,
        };
        assert_eq!(twice.size(pixels), Size::new(540.0, 360.0));
        let said = Shown {
            destination: Some(Size::new(720.0, 480.0)),
            buffer_scale: 2.0,
        };
        assert_eq!(said.size(pixels), Size::new(720.0, 480.0));
        // What changed, from pixels to units and back.
        let changed = Rect::new(150.0, 30.0, 300.0, 60.0);
        assert_eq!(
            said.units(changed, pixels),
            Rect::new(100.0, 20.0, 200.0, 40.0)
        );
        assert_eq!(
            said.pixels(Rect::new(100.0, 20.0, 200.0, 40.0), pixels),
            changed
        );
    }

    #[test]
    fn scales_go_out_whole_and_in_120ths() {
        assert_eq!(whole_scale(1.0), 1);
        assert_eq!(whole_scale(1.25), 2);
        assert_eq!(whole_scale(2.0), 2);
        assert_eq!(scale_in_120ths(1.5), 180);
        assert_eq!(scale_in_120ths(1.75), 210);
    }
}

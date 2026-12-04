//! The Wayland protocol, server side: the globals the desktop offers and
//! what it does with each request.
//!
//! Offered: `wl_compositor`, `wl_subcompositor` (see `subsurfaces`),
//! `wl_shm` (ARGB8888 and XRGB8888), `wl_seat` (pointer and keyboard),
//! `wl_output` and `xdg_wm_base` (toplevel windows; popups are refused
//! for now). A surface's contents are copied
//! out of its buffer at commit and the buffer released at once, so
//! clients may reuse it straight away.

use std::os::fd::{AsFd, OwnedFd};
use std::sync::Mutex;

use gfx::{Image, Point, Rect};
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
use crate::{Desktop, Window};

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
    handle.create_global::<Desktop, xdg_wm_base::XdgWmBase, ()>(2, ());
}

// ---- surfaces ----

/// What a surface has been given since its last commit.
#[derive(Default)]
pub struct Pending {
    buffer: Option<Option<wl_buffer::WlBuffer>>,
    callbacks: Vec<wl_callback::WlCallback>,
    /// What changed in the surface, in its own coordinates.
    damage: Option<Rect>,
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
            // Surface and buffer coordinates are the same: no scaling.
            wl_surface::Request::Damage {
                x,
                y,
                width,
                height,
            }
            | wl_surface::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                let rect = Rect::new(
                    x as f64,
                    y as f64,
                    x as f64 + width as f64,
                    y as f64 + height as f64,
                );
                pending.damage = Some(pending.damage.map_or(rect, |d| d.union(rect)));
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
                let damage = pending.damage.take();
                let buffer = pending.buffer.take();
                drop(pending);
                if desktop.commit_subsurface(surface, buffer.clone(), damage) {
                    return;
                }
                if let Some(buffer) = buffer {
                    let before = desktop
                        .window_mut(&surface.id())
                        .filter(|w| w.mapped)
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
                    if let Some(window) = desktop.window_mut(&surface.id()) {
                        window.mapped = image.is_some();
                        window.image = image;
                    }
                    let after = desktop
                        .window_mut(&surface.id())
                        .filter(|w| w.mapped)
                        .map(|w| w.rect());
                    match (before, after, damage) {
                        // Same place and size: only what the client changed.
                        (Some(before), Some(after), Some(damage)) if before == after => {
                            let changed = damage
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
        _: &mut Self,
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
            output.scale(1);
            output.done();
        }
    }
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
                desktop.add_window(Window {
                    surface: surface.clone(),
                    xdg: xdg.clone(),
                    toplevel: toplevel.clone(),
                    title: String::new(),
                    position: gfx::Point::ORIGIN,
                    image: None,
                    mapped: false,
                });
                // Any size the client likes; then it draws.
                toplevel.configure(0, 0, Vec::new());
                let serial = desktop.next_serial();
                xdg.configure(serial);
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
            xdg_toplevel::Request::Move { .. } => desktop.start_move(surface),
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

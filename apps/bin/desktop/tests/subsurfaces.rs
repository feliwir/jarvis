//! Subsurfaces, end to end: a headless desktop, a client with a window
//! and subsurfaces in it, and what the screen shows.

use std::io::Write;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::process::Command;
use std::time::Duration;

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface,
    wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const WIDTH: usize = 1024;
const HEIGHT: usize = 768;

#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    shm: Option<wl_shm::WlShm>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    configured: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        client: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => client.compositor = Some(registry.bind(name, 4, qh, ())),
                "wl_subcompositor" => client.subcompositor = Some(registry.bind(name, 1, qh, ())),
                "wl_shm" => client.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => client.wm = Some(registry.bind(name, 2, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Client {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(
        client: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            client.configured = true;
        }
    }
}

delegate_noop!(Client: wl_compositor::WlCompositor);
delegate_noop!(Client: wl_subcompositor::WlSubcompositor);
delegate_noop!(Client: wl_subsurface::WlSubsurface);
delegate_noop!(Client: wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore xdg_toplevel::XdgToplevel);

unsafe extern "C" {
    fn memfd_create(name: *const std::ffi::c_char, flags: std::ffi::c_uint) -> std::ffi::c_int;
}

/// A buffer of one colour (`0xRRGGBB`), `size` pixels square.
fn solid(client: &Client, qh: &QueueHandle<Client>, size: i32, rgb: u32) -> wl_buffer::WlBuffer {
    // SAFETY: a name and no flags.
    let fd = unsafe { memfd_create(c"test".as_ptr(), 0) };
    assert!(fd >= 0);
    // SAFETY: just made, ours.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let pixels: Vec<u8> = (0..size * size)
        .flat_map(|_| (0xff00_0000 | rgb).to_le_bytes())
        .collect();
    std::fs::File::from(fd.try_clone().unwrap())
        .write_all(&pixels)
        .unwrap();
    let pool = client
        .shm
        .as_ref()
        .unwrap()
        .create_pool(fd.as_fd(), pixels.len() as i32, qh, ());
    let buffer = pool.create_buffer(0, size, size, size * 4, wl_shm::Format::Xrgb8888, qh, ());
    pool.destroy();
    buffer
}

const RED: u32 = 0xff0000;
const BLUE: u32 = 0x0000ff;
const GREEN: u32 = 0x00ff00;
const YELLOW: u32 = 0xffff00;
const MAGENTA: u32 = 0xff00ff;
const CYAN: u32 = 0x00ffff;

#[test]
fn subsurfaces_show_with_their_window() {
    let runtime = std::env::temp_dir().join(format!("desktop-subsurfaces-{}", std::process::id()));
    std::fs::create_dir_all(&runtime).unwrap();
    let shot = runtime.join("screen.rgba");
    let mut desktop = Command::new(env!("CARGO_BIN_EXE_desktop"))
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("DESKTOP_SOCKET", "wayland-test")
        .env("DESKTOP_HEADLESS", format!("{WIDTH}x{HEIGHT}"))
        .env("DESKTOP_SCREENSHOT", &shot)
        .env("DESKTOP_SCREENSHOT_AFTER", "4")
        .spawn()
        .unwrap();
    let socket = runtime.join("wayland-test");
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let stream = std::os::unix::net::UnixStream::connect(&socket).unwrap();
    let connection = Connection::from_socket(stream).unwrap();
    let mut queue = connection.new_event_queue();
    let qh = queue.handle();
    connection.display().get_registry(&qh, ());
    let mut client = Client::default();
    queue.roundtrip(&mut client).unwrap();

    let compositor = client.compositor.clone().unwrap();
    let subcompositor = client
        .subcompositor
        .clone()
        .expect("wl_subcompositor offered");
    let window = compositor.create_surface(&qh, ());
    let xdg = client
        .wm
        .as_ref()
        .unwrap()
        .get_xdg_surface(&window, &qh, ());
    let _toplevel = xdg.get_toplevel(&qh, ());
    window.commit();
    while !client.configured {
        queue.blocking_dispatch(&mut client).unwrap();
    }

    let sub = |parent: &wl_surface::WlSurface, x: i32, y: i32| {
        let surface = compositor.create_surface(&qh, ());
        let role = subcompositor.get_subsurface(&surface, parent, &qh, ());
        role.set_position(x, y);
        (surface, role)
    };
    // In the window's corner, reaching out of it, with one of its own.
    let (a, _a) = sub(&window, 80, 80);
    let (e, _e) = sub(&a, 30, 30);
    // Under the window: hidden by it.
    let (b, b_role) = sub(&window, 10, 10);
    b_role.place_below(&window);
    // Desynchronized: shows when it commits.
    let (c, c_role) = sub(&window, 40, 10);
    c_role.set_desync();
    // Synchronized, committed after its parent's last commit: waits.
    let (d, _d) = sub(&window, 10, 50);

    for (surface, size, colour) in [(&e, 10, CYAN), (&a, 40, BLUE), (&b, 20, GREEN)] {
        surface.attach(Some(&solid(&client, &qh, size, colour)), 0, 0);
        surface.commit();
    }
    window.attach(Some(&solid(&client, &qh, 100, RED)), 0, 0);
    window.commit();
    for (surface, colour) in [(&c, YELLOW), (&d, MAGENTA)] {
        surface.attach(Some(&solid(&client, &qh, 20, colour)), 0, 0);
        surface.commit();
    }
    queue.roundtrip(&mut client).unwrap();

    let status = desktop.wait().unwrap();
    assert!(status.success());
    let screen = std::fs::read(&shot).unwrap();
    std::fs::remove_dir_all(&runtime).unwrap();
    assert_eq!(screen.len(), WIDTH * HEIGHT * 4);
    let at = |x: usize, y: usize| {
        let i = (y * WIDTH + x) * 4;
        u32::from_be_bytes([0, screen[i], screen[i + 1], screen[i + 2]])
    };
    // The window: where its red is, inside its border.
    let reds: Vec<(usize, usize)> = (0..HEIGHT)
        .flat_map(|y| (0..WIDTH).map(move |x| (x, y)))
        .filter(|&(x, y)| at(x, y) == RED)
        .collect();
    assert!(!reds.is_empty(), "the window is shown");
    let left = reds.iter().map(|p| p.0).min().unwrap() - 1;
    let top = reds.iter().map(|p| p.1).min().unwrap() - 1;
    let seen = |x: usize, y: usize| at(left + x, top + y);
    assert_eq!(seen(50, 50), RED);
    assert_eq!(
        seen(100, 100),
        BLUE,
        "a subsurface over the window's corner"
    );
    assert_eq!(seen(115, 95), BLUE, "and beyond the window");
    assert_eq!(seen(115, 115), CYAN, "a subsurface of a subsurface");
    assert_eq!(seen(20, 20), RED, "placed below the window: hidden");
    assert_eq!(seen(50, 20), YELLOW, "desynchronized: shown at once");
    assert_eq!(seen(20, 60), RED, "synchronized: waits for the window");
}

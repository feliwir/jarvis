//! Jarvis's desktop: the Wayland compositor and the shell around the
//! windows.
//!
//! Applications are Wayland clients. The desktop takes their buffers
//! (`wl_shm`), keeps one picture per window, and draws the screen: the
//! background, the windows back to front with soft shadows, the top bar
//! and the pointer. Input comes from the input drivers' event files and
//! goes to the window under the pointer (pointer) or the focused one
//! (keyboard); a click focuses and raises a window, and a window's
//! `move` request (its title bar) drags it.
//!
//! Everything here is placed and drawn in units; the screen says how
//! many pixels a unit is (`Screen::scale`), and only drawing and the
//! pointer's picture turn units into pixels. The scale can change while
//! the desktop runs (`Desktop::set_scale`; the logo key with `=`, `-` or
//! `0`, until there is a setting for it): windows are told, and draw
//! again as fine as the screen. On a screen less than 840 units wide, or
//! less than 480 high, a window fills the screen below the bar instead
//! of floating.
//!
//! The top bar's Jarvis button, or the logo (Super) key tapped alone,
//! opens the programs menu (`menu`): the installed programs, found by
//! typing, opened with Enter or a click.
//!
//! On Jarvis, init starts it with the screen's driver (slot `SLOT_GPU`,
//! where the machine has a virtio GPU; `JARVIS_RESOLUTION` asks for a
//! size), the framebuffer (slot `SLOT_FRAMEBUFFER`, geometry in
//! `JARVIS_FRAMEBUFFER`), used without a driver, and the input devices
//! as descriptors 3 and up. Elsewhere `DESKTOP_HEADLESS=WxH`
//! runs it without a screen, writing the frame to `DESKTOP_SCREENSHOT`
//! (a raw RGBA file, or PNG-less) after `DESKTOP_SCREENSHOT_AFTER`
//! seconds: for testing on a development machine.
//!
//! Started programs: `DESKTOP_START` (a command line, run once the
//! socket is up), those asked for on the `jarvis-desktop` socket (see
//! `launch`), and those chosen in the menu. `DESKTOP_MENU=text` opens
//! the menu at start with `text` typed (a line end is Enter): for
//! screenshots and tests.

mod clients;
mod input;
mod launch;
mod menu;
mod screen;
mod subsurfaces;

use std::collections::HashMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gfx::palette::*;
use gfx::{Canvas, Color, Fonts, Image, Point, Rect, Size, TextStyle};
use wayland_protocols::wp::fractional_scale::v1::server::wp_fractional_scale_v1;
use wayland_protocols::xdg::shell::server::{xdg_surface, xdg_toplevel};
use wayland_server::backend::ObjectId;
use wayland_server::protocol::{wl_callback, wl_keyboard, wl_output, wl_pointer, wl_surface};
use wayland_server::{Display, ListeningSocket, Resource};

use screen::Screen;

/// Height of the top bar.
const BAR: f64 = 32.0;
/// The logo (Super) keys, Linux's `KEY_LEFTMETA` and `KEY_RIGHTMETA`.
const KEY_LEFTMETA: u32 = 125;
const KEY_RIGHTMETA: u32 = 126;
/// With the logo key held: a finer scale, a coarser one, and 1.
const KEY_0: u32 = 11;
const KEY_MINUS: u32 = 12;
const KEY_EQUAL: u32 = 13;
/// How much the logo key with `=` or `-` changes the scale.
const SCALE_STEP: f64 = 0.25;
/// Room kept between a floating window and the screen's edge.
const EDGE: f64 = 16.0;
/// How long to wait for something to happen when nothing is animating.
const IDLE: Duration = Duration::from_millis(500);
/// The shortest time between frames.
const FRAME: Duration = Duration::from_millis(16);

/// A toplevel window.
pub struct Window {
    pub surface: wl_surface::WlSurface,
    pub xdg: xdg_surface::XdgSurface,
    pub toplevel: xdg_toplevel::XdgToplevel,
    pub title: String,
    /// Top left corner on the screen.
    pub position: Point,
    pub image: Option<Image>,
    /// How its picture is shown, as its client said: its size in units.
    pub shown: clients::Shown,
    /// It fills the screen below the bar (a small screen) and is not
    /// moved.
    pub filled: bool,
    /// Shown: it has committed a buffer.
    pub mapped: bool,
}

impl Window {
    /// Its size in units, if it has a picture.
    pub fn size(&self) -> Option<Size> {
        self.image
            .as_ref()
            .map(|image| self.shown.size(image.size()))
    }

    pub fn rect(&self) -> Rect {
        Rect::from_origin_size(self.position, self.size().unwrap_or(Size::ZERO))
    }
}

/// Everything the desktop knows.
/// What happened since the last report, for `DESKTOP_DEBUG`.
#[derive(Default)]
pub struct Stats {
    pub moves: u32,
    pub events: u32,
    pub renders: u32,
    pub render_time: Duration,
    pub render_max: Duration,
    /// The longest a turn of the main loop took, apart from waiting.
    pub busy_max: Duration,
    pub busy: Duration,
    /// Waits that ended because an input device was ready.
    pub input_wakes: u32,
}

pub struct Desktop {
    pub stats: Stats,
    pub screen: Screen,
    canvas: Canvas,
    fonts: Fonts,
    /// Back to front.
    pub windows: Vec<Window>,
    /// The windows' subsurfaces, and their order.
    pub subsurfaces: subsurfaces::Subsurfaces,
    /// Frame callbacks to answer after the next frame, by surface.
    pub callbacks: HashMap<ObjectId, Vec<wl_callback::WlCallback>>,
    pub pointers: Vec<wl_pointer::WlPointer>,
    pub keyboards: Vec<wl_keyboard::WlKeyboard>,
    /// Where clients are told the scale: whole, and as it is.
    pub outputs: Vec<wl_output::WlOutput>,
    pub scales: Vec<wp_fractional_scale_v1::WpFractionalScaleV1>,
    /// In units, as everything on the screen.
    pub pointer: Point,
    /// The surface under the pointer, as clients were told.
    pointer_focus: Option<wl_surface::WlSurface>,
    keyboard_focus: Option<wl_surface::WlSurface>,
    /// A window being dragged: its surface, and the pointer's offset in it.
    drag: Option<(ObjectId, Point)>,
    pub serial: u32,
    /// What must be drawn again: the box around everything that changed.
    damage: Option<Rect>,
    started: Instant,
    /// Where new windows go, so they do not all land in the same place.
    cascade: f64,
    /// The keymap clients get (a memory file), and its size.
    pub keymap: Option<(OwnedFd, u32)>,
    pub input: input::Input,
    /// The background (with its glow), drawn once for the screen's size:
    /// blurring it every frame took most of a frame's time.
    background: Option<Image>,
    pub menu: menu::Menu,
    /// The bar's Jarvis button, which opens the menu, as last drawn; and
    /// whether the pointer is on it.
    button: Rect,
    button_hover: bool,
    /// The logo key is down and nothing else was pressed since: letting
    /// it go opens or closes the menu.
    logo_alone: bool,
    /// A press the desktop took for itself: its release is not passed on.
    swallow_release: bool,
    /// Keys pressed in the menu, still down: their releases are the
    /// menu's too, even once it closed.
    menu_keys: Vec<u32>,
    /// Programs chosen in the menu, by id, for the launcher to open.
    pub to_open: Vec<String>,
}

/// Room around a window for its shadow.
pub const SHADOW_ROOM: f64 = 64.0;

impl Desktop {
    /// The screen's size in units.
    pub fn units(&self) -> Size {
        Size::new(
            self.screen.width as f64 / self.screen.scale,
            self.screen.height as f64 / self.screen.scale,
        )
    }

    /// Whether windows fill the screen instead of floating: it is too
    /// narrow or too low for windows side by side (not expanded, or
    /// short, as the design guide has it).
    fn fills(&self) -> bool {
        let units = self.units();
        ui::WidthClass::of(units.width) != ui::WidthClass::Expanded
            || ui::HeightClass::of(units.height) == ui::HeightClass::Short
    }

    /// `at`, moved to the nearest whole pixel: a window there is drawn
    /// pixel for pixel at any scale.
    fn snap(&self, at: Point) -> Point {
        let scale = self.screen.scale;
        Point::new(
            (at.x * scale).round() / scale,
            (at.y * scale).round() / scale,
        )
    }

    /// Where a new floating window goes: about the middle, each a step
    /// from the last.
    fn next_place(&mut self) -> Point {
        let Size { width, height } = self.units();
        let at = Point::new(
            (width / 2.0 - 360.0 + self.cascade).max(EDGE),
            (BAR + (height - BAR) / 2.0 - 240.0 + self.cascade).max(BAR + EDGE),
        );
        self.cascade = (self.cascade + 32.0) % 192.0;
        self.snap(at)
    }

    /// Tells `surface`'s window what size to be: the screen below the
    /// bar where windows fill it, its own choice (as far as there is
    /// room) where they float. A window that floats for the first time,
    /// or again, is given a place; one that floated stays where it is.
    pub fn configure(&mut self, surface: &ObjectId) {
        let fills = self.fills();
        let units = self.units();
        let placed = self
            .windows
            .iter()
            .any(|w| &w.surface.id() == surface && w.mapped && !w.filled);
        let place = (!fills && !placed).then(|| self.next_place());
        let serial = self.next_serial();
        let Some(window) = self.windows.iter_mut().find(|w| &w.surface.id() == surface) else {
            return;
        };
        if fills {
            window.filled = true;
            window.position = Point::new(0.0, BAR);
            // Maximized, as xdg-shell numbers its states.
            let states = 1u32.to_ne_bytes().to_vec();
            window.toplevel.configure(
                units.width.floor() as i32,
                (units.height - BAR).floor() as i32,
                states,
            );
        } else {
            window.filled = false;
            if let Some(place) = place {
                window.position = place;
            }
            // Its own choice, within what the screen has room for.
            if window.toplevel.version() >= 4 {
                window.toplevel.configure_bounds(
                    (units.width - 2.0 * EDGE).floor() as i32,
                    (units.height - BAR - 2.0 * EDGE).floor() as i32,
                );
            }
            window.toplevel.configure(0, 0, Vec::new());
        }
        window.xdg.configure(serial);
    }

    /// Moves `surface`'s floating window, as little as need be, so that
    /// all of it is on the screen below the bar; one too large for that
    /// keeps its top left corner there.
    pub fn keep_on_screen(&mut self, surface: &ObjectId) {
        let units = self.units();
        let Some(window) = self.windows.iter().find(|w| &w.surface.id() == surface) else {
            return;
        };
        if window.filled {
            return;
        }
        let rect = window.rect();
        let at = self.snap(Point::new(
            rect.x0.min(units.width - EDGE - rect.width()).max(EDGE),
            rect.y0
                .min(units.height - EDGE - rect.height())
                .max(BAR + EDGE),
        ));
        if let Some(window) = self.window_mut(surface) {
            window.position = at;
        }
    }

    /// Changes how many pixels a unit is, to the nearest scale the screen
    /// can have. Clients are told and draw again for it; what filled the
    /// screen still does, and a screen that became too small for floating
    /// windows, or large enough, changes its windows over.
    pub fn set_scale(&mut self, wanted: f64) {
        let scale = screen::fit_scale(self.screen.width, self.screen.height, wanted);
        let old = self.screen.scale;
        if scale == old {
            return;
        }
        self.screen.scale = scale;
        eprintln!("desktop: scale {scale}");
        for told in &self.scales {
            told.preferred_scale(clients::scale_in_120ths(scale));
        }
        for output in &self.outputs {
            if output.version() >= 2 {
                output.scale(clients::whole_scale(scale));
                output.done();
            }
        }
        // The pointer stays where it is on the glass.
        self.pointer = Point::new(self.pointer.x * old / scale, self.pointer.y * old / scale);
        let (cursor, width, height, hotspot) = cursor_picture(scale);
        self.screen.set_cursor(cursor, width, height, hotspot);
        self.background = None;
        self.drag = None;
        let units = self.units();
        self.menu.screen_width = units.width;
        let fills = self.fills();
        let surfaces: Vec<ObjectId> = self.windows.iter().map(|w| w.surface.id()).collect();
        for surface in surfaces {
            // To the screen's new size, or to its own, as far as the
            // screen now has room.
            self.configure(&surface);
            if fills {
                continue;
            }
            if let Some(at) = self.window_mut(&surface).map(|w| w.position) {
                // Still within reach, and on a whole pixel.
                let at = self.snap(Point::new(
                    at.x.min(units.width - 4.0 * EDGE).max(0.0),
                    at.y.min(units.height - 4.0 * EDGE).max(BAR),
                ));
                if let Some(window) = self.window_mut(&surface) {
                    window.position = at;
                }
            }
        }
        self.damage_all();
        self.pointer_moved(self.pointer);
    }

    /// Marks `rect` to be drawn again.
    pub fn damage(&mut self, rect: Rect) {
        self.damage = Some(match self.damage {
            Some(old) => old.union(rect),
            None => rect,
        });
    }

    /// Marks the whole screen to be drawn again.
    pub fn damage_all(&mut self) {
        self.damage(Rect::from_origin_size(Point::ORIGIN, self.units()));
    }

    pub fn dirty(&self) -> bool {
        self.damage.is_some()
    }

    /// Marks the top bar to be drawn again.
    pub fn damage_bar(&mut self) {
        self.damage(Rect::new(0.0, 0.0, self.units().width, BAR));
    }

    /// Marks `surface`'s window, with its shadow, to be drawn again.
    pub fn damage_window(&mut self, surface: &ObjectId) {
        let area = self
            .windows
            .iter()
            .find(|w| &w.surface.id() == surface && w.mapped)
            .map(|w| w.rect().inflate(SHADOW_ROOM, SHADOW_ROOM));
        if let Some(area) = area {
            self.damage(area);
            // Subsurfaces may reach beyond it.
            if let Some(tree) = self.tree_bounds(surface) {
                self.damage(tree);
            }
        }
    }

    pub fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1);
        self.serial
    }

    /// Milliseconds since start, for event timestamps.
    pub fn now(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    /// A window was created. It is placed when it is told its size
    /// (`configure`), and shown, and so damaged, once it commits a
    /// buffer.
    pub fn add_window(&mut self, window: Window) {
        self.windows.push(window);
    }

    pub fn window_mut(&mut self, surface: &ObjectId) -> Option<&mut Window> {
        self.windows.iter_mut().find(|w| &w.surface.id() == surface)
    }

    /// A surface is gone: its window goes with it.
    pub fn remove_surface(&mut self, surface: &ObjectId) {
        self.damage_window(surface);
        // Its subsurfaces are no longer shown; as one, it goes.
        self.damage_tree_of(surface);
        self.remove_subsurface(surface);
        self.subsurfaces.stacks.remove(surface);
        self.damage_bar();
        self.windows.retain(|w| &w.surface.id() != surface);
        self.callbacks.remove(surface);
        if self
            .pointer_focus
            .as_ref()
            .is_some_and(|s| &s.id() == surface)
        {
            self.pointer_focus = None;
        }
        if self
            .keyboard_focus
            .as_ref()
            .is_some_and(|s| &s.id() == surface)
        {
            self.keyboard_focus = None;
            // The next window down takes the keyboard.
            if let Some(top) = self.windows.last().map(|w| w.surface.clone()) {
                self.focus(&top);
            }
        }
        if self.drag.as_ref().is_some_and(|(s, _)| s == surface) {
            self.drag = None;
        }
    }

    /// The topmost shown window under `at`, with the surface of it
    /// there: the window's own, or one of its subsurfaces.
    fn window_at(&self, at: Point) -> Option<(usize, wl_surface::WlSurface)> {
        self.windows
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, w)| {
                let size = w.size().filter(|_| w.mapped)?;
                subsurfaces::surface_at(&self.subsurfaces, &w.surface, size, w.position, at)
                    .map(|surface| (index, surface))
            })
    }

    fn damage_tree_of(&mut self, surface: &ObjectId) {
        if let Some(rect) = self.tree_bounds(surface) {
            self.damage(rect);
        }
    }

    /// Gives `surface` the keyboard.
    pub fn focus(&mut self, surface: &wl_surface::WlSurface) {
        if self.keyboard_focus.as_ref() == Some(surface) {
            return;
        }
        // A window taking the keyboard closes the menu.
        if self.menu.open {
            self.close_menu();
        }
        let serial = self.next_serial();
        // Both windows' shadows and borders change, and the bar's title.
        if let Some(old) = self.keyboard_focus.clone() {
            self.damage_window(&old.id());
        }
        self.damage_window(&surface.id());
        self.damage_bar();
        if let Some(old) = self.keyboard_focus.take() {
            for keyboard in self.keyboards.iter().filter(|k| same_client(*k, &old)) {
                keyboard.leave(serial, &old);
            }
        }
        for keyboard in self.keyboards.iter().filter(|k| same_client(*k, surface)) {
            keyboard.enter(serial, surface, Vec::new());
            keyboard.modifiers(serial, self.input.modifier_mask(), 0, 0, 0);
        }
        self.keyboard_focus = Some(surface.clone());
    }

    fn height(&self) -> f64 {
        self.units().height
    }

    /// Opens the programs menu. It takes the keyboard: the focused window
    /// is told it lost it (so it repeats no key), and gets it back when
    /// the menu closes.
    pub fn open_menu(&mut self) {
        if self.menu.open {
            return;
        }
        self.menu.show();
        if let Some(surface) = self.keyboard_focus.clone() {
            let serial = self.next_serial();
            for keyboard in self.keyboards.iter().filter(|k| same_client(*k, &surface)) {
                keyboard.leave(serial, &surface);
            }
        }
        self.damage(self.menu.area(self.height()));
        self.damage_bar();
        // The window under the pointer may be under the menu now.
        self.pointer_moved(self.pointer);
    }

    pub fn close_menu(&mut self) {
        if !self.menu.open {
            return;
        }
        self.damage(self.menu.area(self.height()));
        self.damage_bar();
        self.menu.hide();
        if let Some(surface) = self.keyboard_focus.clone() {
            let serial = self.next_serial();
            for keyboard in self.keyboards.iter().filter(|k| same_client(*k, &surface)) {
                keyboard.enter(serial, &surface, Vec::new());
                keyboard.modifiers(serial, self.input.modifier_mask(), 0, 0, 0);
            }
        }
        self.pointer_moved(self.pointer);
    }

    /// Changes the menu with `change` and does what it asks.
    fn menu_did(&mut self, change: impl FnOnce(&mut menu::Menu, f64) -> menu::Outcome) {
        let height = self.height();
        // Before and after: its height follows what is found.
        self.damage(self.menu.area(height));
        let outcome = change(&mut self.menu, height);
        self.damage(self.menu.area(height));
        match outcome {
            menu::Outcome::Stay => {}
            menu::Outcome::Close => self.close_menu(),
            menu::Outcome::Open(id) => {
                self.to_open.push(id);
                self.close_menu();
            }
        }
    }

    /// Whether `at` is on the open menu.
    fn on_menu(&self, at: Point) -> bool {
        self.menu.open && self.menu.rect(self.height()).contains(at)
    }

    /// The pointer moved to `at`.
    pub fn pointer_moved(&mut self, at: Point) {
        let Size { width, height } = self.units();
        // On the screen's last pixel at most.
        let pixel = 1.0 / self.screen.scale;
        self.pointer = Point::new(
            at.x.clamp(0.0, width - pixel),
            at.y.clamp(0.0, height - pixel),
        );
        // Only the pointer moves: no frame to draw.
        self.screen.move_cursor(self.pointer_pixel());
        if let Some((surface, offset)) = self.drag.clone() {
            let pointer = self.pointer;
            self.damage_window(&surface);
            let at = self.snap(Point::new(
                pointer.x - offset.x,
                (pointer.y - offset.y).max(BAR),
            ));
            if let Some(window) = self.window_mut(&surface) {
                window.position = at;
            }
            self.damage_window(&surface);
            return;
        }
        let on_button = self.button.contains(self.pointer);
        if on_button != self.button_hover {
            self.button_hover = on_button;
            self.damage_bar();
        }
        let pointer = self.pointer;
        if self.on_menu(pointer) {
            let height = self.height();
            if self.menu.hover(height, pointer) {
                self.damage(self.menu.area(height));
            }
        }
        // Nothing under the menu or the bar's button has the pointer.
        let under = self
            .window_at(self.pointer)
            .filter(|_| !self.on_menu(pointer) && !on_button)
            .map(|(_, surface)| surface);
        let time = self.now();
        if under != self.pointer_focus {
            let serial = self.next_serial();
            if let Some(old) = self.pointer_focus.take() {
                for pointer in self.pointers.iter().filter(|p| same_client(*p, &old)) {
                    pointer.leave(serial, &old);
                    frame(pointer);
                }
            }
            if let Some(new) = &under {
                let local = self.local(new);
                for pointer in self.pointers.iter().filter(|p| same_client(*p, new)) {
                    pointer.enter(serial, new, local.x, local.y);
                    frame(pointer);
                }
            }
            self.pointer_focus = under;
        } else if let Some(surface) = &self.pointer_focus {
            let local = self.local(surface);
            for pointer in self.pointers.iter().filter(|p| same_client(*p, surface)) {
                pointer.motion(time, local.x, local.y);
                frame(pointer);
            }
        }
    }

    /// The pixel the pointer is on.
    fn pointer_pixel(&self) -> (i32, i32) {
        let scale = self.screen.scale;
        (
            (self.pointer.x * scale) as i32,
            (self.pointer.y * scale) as i32,
        )
    }

    /// Where the pointer is in `surface` (a window's, or a subsurface).
    fn local(&self, surface: &wl_surface::WlSurface) -> Point {
        self.origin(&surface.id()).map_or(Point::ORIGIN, |origin| {
            Point::new(self.pointer.x - origin.x, self.pointer.y - origin.y)
        })
    }

    /// A mouse button changed (`code`: Linux's `BTN_*`).
    pub fn button(&mut self, code: u32, pressed: bool) {
        if !pressed && std::mem::take(&mut self.swallow_release) {
            return;
        }
        if !pressed && self.drag.take().is_some() {
            return;
        }
        if pressed {
            self.logo_alone = false;
        }
        // The menu takes every click while it is open: on it, or
        // elsewhere to close it (the bar's button too).
        if pressed && self.menu.open {
            self.swallow_release = true;
            let pointer = self.pointer;
            self.menu_did(|menu, height| menu.click(height, pointer));
            return;
        }
        if pressed && self.button.contains(self.pointer) {
            self.swallow_release = true;
            self.open_menu();
            return;
        }
        if pressed && let Some((index, _)) = self.window_at(self.pointer) {
            // Raise and focus.
            let window = self.windows.remove(index);
            let surface = window.surface.clone();
            self.windows.push(window);
            self.focus(&surface);
            // Super held: drag the window, whatever is under the pointer
            // (not one that fills the screen).
            if self.input.modifiers.logo && !self.windows.last().is_some_and(|w| w.filled) {
                let local = self.local(&surface);
                self.drag = Some((surface.id(), local));
                return;
            }
        }
        let Some(surface) = self.pointer_focus.clone() else {
            return;
        };
        let serial = self.next_serial();
        let time = self.now();
        let state = if pressed {
            wl_pointer::ButtonState::Pressed
        } else {
            wl_pointer::ButtonState::Released
        };
        for pointer in self.pointers.iter().filter(|p| same_client(*p, &surface)) {
            pointer.button(serial, time, code, state);
            frame(pointer);
        }
    }

    /// The wheel turned: `steps` notches, positive down.
    pub fn scroll(&mut self, steps: i32) {
        if self.on_menu(self.pointer) {
            self.menu_did(|menu, height| {
                menu.scroll(height, steps);
                menu::Outcome::Stay
            });
            return;
        }
        let Some(surface) = self.pointer_focus.clone() else {
            return;
        };
        let time = self.now();
        for pointer in self.pointers.iter().filter(|p| same_client(*p, &surface)) {
            pointer.axis(time, wl_pointer::Axis::VerticalScroll, steps as f64 * 15.0);
            frame(pointer);
        }
    }

    /// A key changed (`code`: Linux's `KEY_*`).
    pub fn key(&mut self, code: u32, pressed: bool) {
        let menus = !pressed
            && self
                .menu_keys
                .iter()
                .position(|&k| k == code)
                .map(|index| self.menu_keys.swap_remove(index))
                .is_some();
        // The logo key tapped alone opens or closes the menu; held with
        // another key or a click, it is a modifier as ever.
        if matches!(code, KEY_LEFTMETA | KEY_RIGHTMETA) {
            if pressed {
                self.logo_alone = true;
            } else if std::mem::take(&mut self.logo_alone) {
                if self.menu.open {
                    self.close_menu();
                } else {
                    self.open_menu();
                }
                return;
            }
        } else if pressed {
            self.logo_alone = false;
        }
        // With the logo key held: the scale. The keys are the desktop's,
        // going down and coming up.
        if pressed && self.input.modifiers.logo && matches!(code, KEY_EQUAL | KEY_MINUS | KEY_0) {
            self.menu_keys.push(code);
            let scale = self.screen.scale;
            self.set_scale(match code {
                KEY_EQUAL => scale + SCALE_STEP,
                KEY_MINUS => scale - SCALE_STEP,
                _ => 1.0,
            });
            return;
        }
        if self.menu.open {
            if pressed {
                self.menu_keys.push(code);
                let modifiers = self.input.modifiers;
                self.menu_did(|menu, height| menu.key(height, code, modifiers));
            }
            return;
        }
        if menus {
            return;
        }
        let Some(surface) = self.keyboard_focus.clone() else {
            return;
        };
        let serial = self.next_serial();
        let time = self.now();
        let state = if pressed {
            wl_keyboard::KeyState::Pressed
        } else {
            wl_keyboard::KeyState::Released
        };
        let mask = self.input.modifier_mask();
        for keyboard in self.keyboards.iter().filter(|k| same_client(*k, &surface)) {
            keyboard.key(serial, time, code, state);
            keyboard.modifiers(serial, mask, 0, 0, 0);
        }
    }

    /// A window asked to be moved (its title bar was pressed).
    pub fn start_move(&mut self, surface: &wl_surface::WlSurface) {
        if self
            .windows
            .iter()
            .any(|w| &w.surface == surface && w.filled)
        {
            return;
        }
        let local = self.local(surface);
        self.drag = Some((surface.id(), local));
    }

    /// Draws what was damaged and answers frame callbacks.
    fn render(&mut self) {
        self.draw_damage();
        let time = self.now();
        for (_, callbacks) in self.callbacks.drain() {
            for callback in callbacks {
                callback.done(time);
            }
        }
    }

    /// Draws what was damaged.
    fn draw_damage(&mut self) {
        let (width, height) = (self.screen.width as u16, self.screen.height as u16);
        let screen = Rect::new(0.0, 0.0, width as f64, height as f64);
        let scale = self.screen.scale;
        let units = self.units();
        let Some(damage) = self.damage.take() else {
            return;
        };
        // In pixels: whole ones, on the screen.
        let region = Rect::new(
            damage.x0 * scale,
            damage.y0 * scale,
            damage.x1 * scale,
            damage.y1 * scale,
        )
        .expand()
        .intersect(screen);
        if region.is_zero_area() {
            return;
        }
        if std::env::var_os("DESKTOP_DEBUG_DAMAGE").is_some() {
            eprintln!("desktop: drawing {region:?}");
        }
        let background = self
            .background
            .get_or_insert_with(|| draw_background(width, height, scale))
            .clone();
        let pointer = self.pointer_pixel();
        let canvas = &mut self.canvas;
        // Everything is drawn, in units; only what falls in the region is
        // rendered.
        canvas.set_scale(scale);
        canvas.begin_region(region);
        canvas.image_in(&background, Rect::from_origin_size(Point::ORIGIN, units));
        let focused = self.keyboard_focus.clone();
        for window in self.windows.iter().filter(|w| w.mapped) {
            let Some(image) = &window.image else { continue };
            let rect = window.rect();
            let lifted = focused.as_ref() == Some(&window.surface);
            // A window that fills the screen lies on nothing.
            if !window.filled {
                let blur = if lifted { 48.0 } else { 16.0 };
                canvas.shadow(
                    rect + gfx::Vec2::new(0.0, blur / 4.0),
                    RADIUS_WINDOW,
                    blur,
                    Color::BLACK.alpha(0.55),
                );
            }
            subsurfaces::draw(
                canvas,
                &self.subsurfaces,
                &window.surface.id(),
                Some((image, rect.size())),
                window.position,
            );
            if !window.filled {
                canvas.stroke_rounded(rect, 0.0, 1.0, if lifted { ZINC[7] } else { BORDER });
            }
        }
        self.button = draw_bar(
            canvas,
            &mut self.fonts,
            units.width,
            focused.and_then(|s| {
                self.windows
                    .iter()
                    .find(|w| w.surface == s)
                    .map(|w| w.title.clone())
            }),
            self.menu.open || self.button_hover,
        );
        if self.menu.open {
            self.menu.draw(canvas, &mut self.fonts, units.height);
        }
        self.screen.present_region(canvas, region, pointer);
        // The windows' pictures are theirs alone again, to change in place
        // when their clients draw.
        self.canvas.forget();
        if self.screen.take_lost_display() {
            self.damage_all();
        }
    }
}

fn frame(pointer: &wl_pointer::WlPointer) {
    if pointer.version() >= 5 {
        pointer.frame();
    }
}

/// Whether `object` belongs to the same client as `surface`.
fn same_client(object: &impl Resource, surface: &wl_surface::WlSurface) -> bool {
    object.client().map(|c| c.id()) == surface.client().map(|c| c.id())
}

/// The top bar: the Jarvis button (which opens the menu; lit when
/// `lit`) on the left, the focused window's title in the middle, the time
/// on the right. Returns where the button is.
fn draw_bar(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    width: f64,
    title: Option<String>,
    lit: bool,
) -> Rect {
    canvas.fill_rect(Rect::new(0.0, 0.0, width, BAR), Color::BLACK);
    canvas.fill_rect(Rect::new(0.0, BAR - 1.0, width, BAR), BORDER);
    let name = fonts.layout("Jarvis", &TextStyle::sans(BODY).semibold(), None);
    let pill = Rect::new(
        SPACE_2,
        4.0,
        SPACE_2 + name.size().width + 2.0 * SPACE_3,
        BAR - 5.0,
    );
    canvas.fill_rounded(pill, RADIUS_PILL, if lit { ZINC[7] } else { SURFACE });
    canvas.text(
        &name,
        Point::new(
            pill.x0 + SPACE_3,
            pill.center().y - name.size().height / 2.0,
        ),
        TEXT,
    );
    if let Some(title) = title {
        let laid = fonts.layout(&title, &TextStyle::sans(BODY), None);
        let size = laid.size();
        canvas.text(
            &laid,
            Point::new(
                width / 2.0 - size.width / 2.0,
                BAR / 2.0 - size.height / 2.0,
            ),
            TEXT_MUTED,
        );
    }
    let clock = fonts.layout(&clock_text(), &TextStyle::sans(BODY).semibold(), None);
    let size = clock.size();
    canvas.text(
        &clock,
        Point::new(width - size.width - SPACE_4, BAR / 2.0 - size.height / 2.0),
        TEXT,
    );
    pill
}

/// The time of day, UTC, as HH:MM.
fn clock_text() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!("{:02}:{:02}", seconds / 3600 % 24, seconds / 60 % 60)
}

/// The desktop's background: near black, with a quiet glow behind where
/// the windows go. For a screen of `width` by `height` pixels, `scale`
/// of them a unit.
fn draw_background(width: u16, height: u16, scale: f64) -> Image {
    let mut canvas = Canvas::new(width, height);
    canvas.set_scale(scale);
    canvas.begin(width, height);
    let (w, h) = (width as f64 / scale, height as f64 / scale);
    canvas.fill_rect(Rect::new(0.0, 0.0, w, h), BACKGROUND);
    canvas.shadow(
        Rect::new(w * 0.25, h * 0.3, w * 0.75, h * 0.8),
        200.0,
        400.0,
        VIOLET[9].alpha(0.35),
    );
    let mut pixels = vec![0; width as usize * height as usize * 4];
    canvas.finish_bgra(&mut pixels, width as usize * 4);
    Image::from_bgra(width, height, width as usize * 4, &pixels, true)
}

/// The pointer's picture for a screen at `scale`: the arrow, 24 units
/// square with its tip at (4, 2) so its shadow fits. No larger than 64
/// pixels, the most the screen's driver shows. Returns the pixels
/// (premultiplied BGRA), size and tip.
fn cursor_picture(scale: f64) -> (Vec<u8>, usize, usize, (i32, i32)) {
    const UNITS: f64 = 24.0;
    const MOST: f64 = 64.0;
    let scale = scale.min(MOST / UNITS);
    let size = (UNITS * scale).round() as u16;
    let mut canvas = Canvas::new(size, size);
    canvas.set_scale(scale);
    canvas.begin(size, size);
    draw_pointer(&mut canvas, Point::new(4.0, 2.0));
    let mut pixels = vec![0; size as usize * size as usize * 4];
    canvas.finish_bgra(&mut pixels, size as usize * 4);
    let tip = ((4.0 * scale).round() as i32, (2.0 * scale).round() as i32);
    (pixels, size as usize, size as usize, tip)
}

/// An arrow, its tip at `at`.
fn draw_pointer(canvas: &mut Canvas, at: Point) {
    let mut arrow = gfx::BezPath::new();
    let p = |x: f64, y: f64| Point::new(at.x + x, at.y + y);
    arrow.move_to(p(0.0, 0.0));
    arrow.line_to(p(0.0, 17.0));
    arrow.line_to(p(4.5, 13.0));
    arrow.line_to(p(7.5, 19.5));
    arrow.line_to(p(10.0, 18.5));
    arrow.line_to(p(7.0, 12.0));
    arrow.line_to(p(12.5, 12.0));
    arrow.close_path();
    canvas.shadow(
        Rect::new(at.x, at.y + 2.0, at.x + 10.0, at.y + 18.0),
        4.0,
        6.0,
        Color::BLACK.alpha(0.4),
    );
    canvas.fill_path(&arrow, Color::BLACK);
    let mut white = gfx::BezPath::new();
    white.move_to(p(1.5, 3.5));
    white.line_to(p(1.5, 13.5));
    white.line_to(p(5.0, 10.5));
    white.line_to(p(8.0, 17.3));
    white.line_to(p(8.6, 17.0));
    white.line_to(p(5.6, 10.5));
    white.line_to(p(9.5, 10.5));
    white.close_path();
    canvas.fill_path(&white, Color::WHITE);
}

/// The key that types `c` (lower case letters, digits and space; a line
/// end is Enter), for `DESKTOP_MENU`.
fn key_for(c: char) -> Option<u32> {
    if c == '\n' {
        return Some(28);
    }
    let c = c.to_ascii_lowercase();
    (1..128).find(|&code| ui::keys::text(code, ui::keys::Modifiers::default()) == Some(c))
}

/// The keymap clients get, in a memory file: the US layout, NUL ended.
fn make_keymap() -> Option<(OwnedFd, u32)> {
    let text = ui::keys::XKB_KEYMAP;
    let fd = screen::memory_file().ok()?;
    let mut file = std::fs::File::from(fd);
    use std::io::Write;
    file.write_all(text.as_bytes()).ok()?;
    file.write_all(&[0]).ok()?;
    Some((OwnedFd::from(file), text.len() as u32 + 1))
}

/// How many threads render frames beside the desktop's own: one less than
/// there are processors, at most 8, or what `DESKTOP_THREADS` says. One
/// alone is not worth waking.
fn render_workers() -> u16 {
    let workers = std::env::var("DESKTOP_THREADS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| {
            let processors = std::thread::available_parallelism().map_or(1, |n| n.get());
            (processors - 1).min(8) as u16
        });
    if workers < 2 { 0 } else { workers }
}

/// Whether accepting failed for this connection only (its client left,
/// or a signal came), not for the listening socket.
fn passing(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::{ConnectionAborted, ConnectionReset, Interrupted};
    matches!(
        error.kind(),
        ConnectionAborted | ConnectionReset | Interrupted
    )
}

fn main() {
    let screen = match Screen::open() {
        Ok(screen) => screen,
        Err(error) => {
            eprintln!("desktop: no screen: {error}");
            std::process::exit(1);
        }
    };
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/0".into());
    let _ = std::fs::create_dir_all(&runtime);
    // SAFETY: before any thread starts.
    unsafe { std::env::set_var("XDG_RUNTIME_DIR", &runtime) };
    let mut display: Display<Desktop> = match Display::new() {
        Ok(display) => display,
        Err(error) => {
            eprintln!("desktop: {error}");
            std::process::exit(1);
        }
    };
    let socket_name = std::env::var("DESKTOP_SOCKET").unwrap_or_else(|_| "wayland-0".into());
    // `None` once accepting fails for good: the socket server is gone.
    let mut listener = match ListeningSocket::bind(&socket_name) {
        Ok(listener) => Some(listener),
        Err(error) => {
            eprintln!("desktop: cannot listen on {runtime}/{socket_name}: {error}");
            std::process::exit(1);
        }
    };
    clients::create_globals(&display.handle(), &screen);
    let (width, height) = (screen.width, screen.height);
    let scale = screen.scale;
    let mut desktop = Desktop {
        canvas: Canvas::threaded(width as u16, height as u16, render_workers()),
        screen,
        fonts: Fonts::new(),
        windows: Vec::new(),
        subsurfaces: subsurfaces::Subsurfaces::default(),
        callbacks: HashMap::new(),
        pointers: Vec::new(),
        keyboards: Vec::new(),
        outputs: Vec::new(),
        scales: Vec::new(),
        pointer: Point::new(width as f64 / scale / 2.0, height as f64 / scale / 2.0),
        pointer_focus: None,
        keyboard_focus: None,
        drag: None,
        serial: 0,
        damage: None,
        started: Instant::now(),
        cascade: 0.0,
        keymap: make_keymap(),
        input: input::Input::open(),
        background: None,
        stats: Stats::default(),
        menu: menu::Menu::default(),
        button: Rect::ZERO,
        button_hover: false,
        logo_alone: false,
        swallow_release: false,
        menu_keys: Vec::new(),
        to_open: Vec::new(),
    };
    desktop.menu.screen_width = desktop.units().width;
    let (cursor, cursor_width, cursor_height, hotspot) = cursor_picture(scale);
    desktop
        .screen
        .set_cursor(cursor, cursor_width, cursor_height, hotspot);
    // The first frame: everything.
    desktop.damage_all();
    eprintln!(
        "desktop: {width}x{height} at scale {scale}, listening on {runtime}/{socket_name}, {} input devices",
        desktop.input.devices()
    );
    if let Ok(command) = std::env::var("DESKTOP_START") {
        for program in command.split(';').filter(|c| !c.trim().is_empty()) {
            let words: Vec<&str> = program.split_whitespace().collect();
            if let Some((name, args)) = words.split_first()
                && let Err(error) = launch::start(name, args, &socket_name, &runtime)
            {
                eprintln!("desktop: cannot start {name}: {error}");
            }
        }
    }
    let mut launcher = launch::Launcher::new(&runtime, &socket_name);
    if let Ok(typed) = std::env::var("DESKTOP_MENU") {
        desktop.open_menu();
        for code in typed.chars().filter_map(key_for) {
            desktop.key(code, true);
            desktop.key(code, false);
        }
    }
    let screenshot = std::env::var("DESKTOP_SCREENSHOT").ok();
    let screenshot_after = std::env::var("DESKTOP_SCREENSHOT_AFTER")
        .ok()
        .and_then(|s| s.parse::<f64>().ok());
    // DESKTOP_BENCH=n: once a window is up, time n frames of the window
    // drawn again (with DESKTOP_BENCH_FULL: the whole screen) and end.
    let bench = std::env::var("DESKTOP_BENCH")
        .ok()
        .and_then(|n| n.parse::<u32>().ok());
    let full_frames = std::env::var("DESKTOP_BENCH_FULL").is_ok();
    let mut last_frame = Instant::now() - FRAME;
    let mut last_minute = clock_text();
    let debug = std::env::var("DESKTOP_DEBUG").is_ok();
    let mut last_beat = Instant::now();
    let mut turns = 0u64;
    loop {
        turns += 1;
        if debug && last_beat.elapsed() > Duration::from_secs(2) {
            last_beat = Instant::now();
            let s = std::mem::take(&mut desktop.stats);
            eprintln!(
                "desktop: alive, {turns} turns, {} windows, {} mapped; {} input events, {} moves, {} renders ({:.1} ms each, max {:.1}), busy {:.0} ms (max turn {:.1} ms), {} input wakes",
                desktop.windows.len(),
                desktop.windows.iter().filter(|w| w.mapped).count(),
                s.events,
                s.moves,
                s.renders,
                s.render_time.as_secs_f64() * 1000.0 / s.renders.max(1) as f64,
                s.render_max.as_secs_f64() * 1000.0,
                s.busy.as_secs_f64() * 1000.0,
                s.busy_max.as_secs_f64() * 1000.0,
                s.input_wakes,
            );
        }
        // Wait for clients, new connections or input.
        let wait = if desktop.dirty() || !desktop.callbacks.is_empty() {
            FRAME.saturating_sub(last_frame.elapsed())
        } else {
            IDLE
        };
        {
            let backend_fd = display.backend().poll_fd().as_raw_fd();
            // SAFETY: the display outlives this borrow.
            let backend = unsafe { std::os::fd::BorrowedFd::borrow_raw(backend_fd) };
            let mut fds = vec![rustix::event::PollFd::new(
                &backend,
                rustix::event::PollFlags::IN,
            )];
            if let Some(listener) = &listener {
                fds.push(rustix::event::PollFd::new(
                    listener,
                    rustix::event::PollFlags::IN,
                ));
            }
            let first_input = fds.len();
            let input_fds = desktop.input.fds();
            for fd in &input_fds {
                fds.push(rustix::event::PollFd::new(fd, rustix::event::PollFlags::IN));
            }
            let input_count = input_fds.len();
            let launch_fds = launcher.fds();
            for fd in &launch_fds {
                fds.push(rustix::event::PollFd::new(fd, rustix::event::PollFlags::IN));
            }
            let timeout = rustix::event::Timespec::try_from(wait).ok();
            let _ = rustix::event::poll(&mut fds, timeout.as_ref());
            if fds[first_input..first_input + input_count]
                .iter()
                .any(|fd| !fd.revents().is_empty())
            {
                desktop.stats.input_wakes += 1;
            }
        }
        let turn = Instant::now();
        while let Some(socket) = &listener {
            let stream = match socket.accept() {
                Ok(Some(stream)) => stream,
                Ok(None) => break,
                // A connection whose client already left: the next one.
                Err(error) if passing(&error) => continue,
                Err(error) => {
                    // Waiting on it again would wake at once, for ever.
                    eprintln!("desktop: no more clients can connect: {error}");
                    listener = None;
                    break;
                }
            };
            let inserted = display
                .handle()
                .insert_client(stream, Arc::new(clients::ClientState));
            if debug {
                eprintln!(
                    "desktop: a client connected: {:?}",
                    inserted.map(|c| c.id())
                );
            }
        }
        launcher.serve();
        for event in desktop.input.read() {
            if debug && let input::Happened::Key(code, pressed) = event {
                eprintln!(
                    "desktop: key {code} {}",
                    if pressed { "down" } else { "up" }
                );
            }
            desktop.stats.events += 1;
            if matches!(
                event,
                input::Happened::MoveTo(..) | input::Happened::MoveBy(..)
            ) {
                desktop.stats.moves += 1;
            }
            input::apply(&mut desktop, event);
        }
        for id in std::mem::take(&mut desktop.to_open) {
            if let Err(why) = launcher.open_program(&id) {
                eprintln!("desktop: {why}");
            }
        }
        if let Err(error) = display.dispatch_clients(&mut desktop) {
            eprintln!("desktop: dispatching: {error}");
        }
        let minute = clock_text();
        if minute != last_minute {
            last_minute = minute;
            desktop.damage_bar();
        }
        // Frame callbacks are answered even when nothing changed on screen.
        if (desktop.dirty() || !desktop.callbacks.is_empty()) && last_frame.elapsed() >= FRAME {
            last_frame = Instant::now();
            let rendering = Instant::now();
            desktop.render();
            let took = rendering.elapsed();
            desktop.stats.renders += 1;
            desktop.stats.render_time += took;
            desktop.stats.render_max = desktop.stats.render_max.max(took);
        }
        let _ = display.flush_clients();
        let took = turn.elapsed();
        desktop.stats.busy += took;
        desktop.stats.busy_max = desktop.stats.busy_max.max(took);
        if let Some(frames) = bench
            && desktop.windows.iter().any(|w| w.mapped)
        {
            // Frames as a pointer move makes them: everything drawn again.
            let started = Instant::now();
            for index in 0..frames {
                let pointer = Point::new(400.0 + index as f64 * 3.0, 300.0);
                desktop.pointer_moved(pointer);
                if full_frames {
                    desktop.damage_all();
                } else {
                    // As when a window's contents change.
                    let surface = desktop.windows[0].surface.id();
                    desktop.damage_window(&surface);
                }
                desktop.render();
            }
            let each = started.elapsed().as_secs_f64() * 1000.0 / frames as f64;
            let kind = if full_frames {
                "whole screen"
            } else {
                "a window"
            };
            eprintln!("desktop: {frames} frames of {kind}, {each:.2} ms each");
            std::process::exit(0);
        }
        if let (Some(path), Some(after)) = (&screenshot, screenshot_after)
            && desktop.started.elapsed().as_secs_f64() > after
        {
            desktop.damage_all();
            desktop.render();
            let _ = std::fs::write(path, desktop.screen.rgba());
            eprintln!("desktop: wrote {path}");
            std::process::exit(0);
        }
    }
}

//! Jarvis's UI toolkit.
//!
//! An application is a state, an `update` that changes it in answer to a
//! message, and a `view` that describes what it looks like now: a tree of
//! [`Element`]s, built anew after every change (the Elm architecture, as
//! Skift's Karm UI has it with a reducer). What must outlive a rebuild —
//! hover and press, focus, scroll positions, text being edited — lives in
//! a [`State`] store, found again by each widget's place in the tree and
//! its type.
//!
//! Layout goes as in Flutter: a parent gives each child the largest size
//! it may take, the child answers the size it wants, the parent places it.
//! Rows and columns share what is left among children marked to grow.
//!
//! Drawing goes through `gfx`; the window comes from the [`wayland`]
//! backend, so an application runs on Jarvis's desktop and on any Wayland
//! desktop alike. [`render`] draws a view without a window, for tests.

pub mod host;
pub mod keys;
pub mod protocols;
pub mod wayland;
pub mod widget;

use std::any::{Any, TypeId};
use std::collections::HashMap;

pub use gfx::{Canvas, Color, Fonts, Point, Rect, Size, TextStyle};
pub use widget::*;

/// How long the text caret is shown, then hidden.
pub const CARET_BLINK: std::time::Duration = std::time::Duration::from_millis(530);

/// Whether the caret is in its shown half of the blink now.
pub fn caret_visible() -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (now.as_millis() / CARET_BLINK.as_millis()).is_multiple_of(2)
}

/// Whether this program is shown inside another's window (the
/// assistant's chat) rather than in a window of its own: views show a
/// compact form of themselves then, without a title bar. It changes when
/// the program moves to the desktop; the view is built again then.
pub fn embedded() -> bool {
    EMBEDDED.load(std::sync::atomic::Ordering::Relaxed)
}

static EMBEDDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Says the program is shown inside another's window, or not: the
/// Wayland backend does this; tests do, to draw compact views.
pub fn set_embedded(on: bool) {
    EMBEDDED.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// What a user did, as a widget sees it: positions are in the window.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    PointerMove(Point),
    /// The pointer left the window.
    PointerLeave,
    PointerDown(Point),
    PointerUp(Point),
    /// Wheel or touchpad: how far to scroll, in pixels (positive: down).
    Scroll(Point, f64),
    Key(Key),
    /// Text typed (one or more characters), for the focused widget.
    Text(String),
    /// A character key pressed with Control, Alt or the logo key held:
    /// the character it types (with Shift), and the modifiers.
    Chord {
        modifiers: keys::Modifiers,
        character: char,
    },
    /// Any key going down or up, as the keyboard sent it (Linux's
    /// `KEY_*`), before it becomes one of the events above: for a widget
    /// that passes keys on to a program it shows (see [`host`]).
    KeyCode {
        code: u32,
        pressed: bool,
    },
}

/// Keys that are not text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    Tab,
    Escape,
    PageUp,
    PageDown,
    Insert,
    /// F1 to F12.
    Function(u8),
}

/// A widget's place in the tree: the child indices from the root.
pub type Path = Vec<u32>;

/// What outlives a rebuild of the view, by place and type.
#[derive(Default)]
pub struct State {
    entries: HashMap<(Path, TypeId), Box<dyn Any>>,
    /// The focused widget, which gets keys and text.
    pub focus: Option<Path>,
    /// Entries used in the current frame; the others are dropped after it.
    used: Vec<(Path, TypeId)>,
}

impl State {
    /// The state of type `T` kept for the widget at `path`, made with
    /// `Default` the first time.
    pub fn get<T: Any + Default>(&mut self, path: &Path) -> &mut T {
        let key = (path.clone(), TypeId::of::<T>());
        self.used.push(key.clone());
        self.entries
            .entry(key)
            .or_insert_with(|| Box::new(T::default()))
            .downcast_mut()
            .expect("keyed by type")
    }

    /// Forgets the state of widgets no longer in the view.
    fn sweep(&mut self) {
        let used: std::collections::HashSet<_> = self.used.drain(..).collect();
        self.entries.retain(|key, _| used.contains(key));
    }
}

/// What widgets share while the view is laid out, drawn and used.
pub struct Context<'a, M> {
    pub fonts: &'a mut Fonts,
    pub state: &'a mut State,
    /// Messages for `update`, from this frame's events.
    pub messages: &'a mut Vec<M>,
    /// Set when something needs drawing again (hover changed, say).
    pub repaint: bool,
    /// Requests to the window (move, close), from widgets like a title bar.
    pub requests: &'a mut Vec<Request>,
}

/// What a widget can ask of its window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// Start moving the window with the pointer (a title bar was pressed).
    Move,
    Close,
    Minimize,
    ToggleMaximize,
}

/// An application.
pub trait App {
    type Message: 'static;

    /// The window's title; asked again after every change.
    fn title(&self) -> String;

    fn update(&mut self, message: Self::Message);

    fn view(&self) -> Element<Self::Message>;

    /// Called between frames, about every 100 ms: for applications that
    /// watch something outside (a clock, a file, a socket). Returns
    /// whether the view changed.
    fn tick(&mut self) -> bool {
        false
    }

    /// The window's size when it opens, in pixels; the desktop may
    /// change it.
    fn size(&self) -> (u32, u32) {
        wayland::DEFAULT_SIZE
    }
    /// The size of its compact view, shown inside another program's
    /// window (see [`embedded`]).
    fn embedded_size(&self) -> (u32, u32) {
        wayland::EMBEDDED_SIZE
    }

    /// Files to wait on besides the window: when one is readable,
    /// `tick` is called at once rather than at the next tick.
    fn wake_fds(&self) -> Vec<std::os::fd::RawFd> {
        Vec::new()
    }
}

/// A view laid out at a size: built, laid out, ready to draw and to take
/// events.
pub struct Frame<M> {
    pub root: Element<M>,
    pub size: Size,
}

impl<M: 'static> Frame<M> {
    /// Builds `root` into a frame of `size`.
    pub fn new(mut root: Element<M>, size: Size, cx: &mut Context<M>) -> Self {
        let path = Vec::new();
        root.layout(cx, &path, size);
        root.place(Point::ORIGIN);
        cx.state.sweep();
        Self { root, size }
    }

    pub fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>) {
        canvas.fill_rect(
            Rect::from_origin_size(Point::ORIGIN, self.size),
            gfx::palette::BACKGROUND,
        );
        self.root.paint(canvas, cx, &Vec::new());
    }

    /// Hands an event to the widgets; returns whether any took it.
    pub fn event(&mut self, event: &Event, cx: &mut Context<M>) -> bool {
        self.root.event(event, cx, &Vec::new())
    }
}

/// Renders `app`'s view at `size` into premultiplied RGBA, without a
/// window: for tests and screenshots.
pub fn render<A: App>(app: &A, size: Size, fonts: &mut Fonts, state: &mut State) -> Vec<u8> {
    let mut messages = Vec::new();
    let mut requests = Vec::new();
    let mut cx = Context {
        fonts,
        state,
        messages: &mut messages,
        repaint: false,
        requests: &mut requests,
    };
    let mut frame = Frame::new(app.view(), size, &mut cx);
    let mut canvas = Canvas::new(size.width as u16, size.height as u16);
    canvas.begin(size.width as u16, size.height as u16);
    frame.paint(&mut canvas, &mut cx);
    canvas.finish_rgba()
}

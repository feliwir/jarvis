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

pub mod clipboard;
pub mod history;
pub mod host;
pub mod keep;
pub mod keys;
pub mod protocols;
pub mod settings;
pub mod toast;
pub mod wayland;
pub mod widget;

use std::any::{Any, TypeId};
use std::collections::HashMap;

pub use gfx::{Canvas, Color, Fonts, Point, Rect, Size, TextStyle};
pub use widget::*;

/// How long the text caret is shown, then hidden.
pub const CARET_BLINK: std::time::Duration = std::time::Duration::from_millis(530);

thread_local! {
    static MODIFIERS: std::cell::Cell<keys::Modifiers> = std::cell::Cell::default();
}

/// The modifier keys held now: for what a click does (Ctrl and Shift
/// clicks add to a selection, see `docs/behaviour.md`).
pub fn modifiers() -> keys::Modifiers {
    MODIFIERS.get()
}

/// Says which modifier keys are held: the backend does this; tests do,
/// to click with one.
pub fn set_modifiers(modifiers: keys::Modifiers) {
    MODIFIERS.set(modifiers);
}

thread_local! {
    static FOCUS_ASKED: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// Gives the keys to the text field named `name` (see
/// [`TextInput::named`](widget::TextInput::named)) when the view is next
/// laid out: Ctrl+L to the path, Ctrl+F to the search.
pub fn focus(name: &'static str) {
    FOCUS_ASKED.set(Some(name));
}

/// Whether the field named `name` was asked to take the keys; asking
/// again is needed after it does.
pub(crate) fn focus_asked(name: &str) -> bool {
    let asked = FOCUS_ASKED.get() == Some(name);
    if asked {
        FOCUS_ASKED.set(None);
    }
    asked
}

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

/// Whether the window can be made to fill the screen and float again: not
/// where every window fills the screen anyway (a phone's). A title bar
/// leaves its button for that out then.
pub fn can_fill() -> bool {
    CAN_FILL.load(std::sync::atomic::Ordering::Relaxed)
}

static CAN_FILL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Says whether the window can be made to fill the screen: the Wayland
/// backend does this, as the desktop tells it.
pub fn set_can_fill(on: bool) {
    CAN_FILL.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// How wide a window is, which decides how a view arranges itself: one
/// pane or two, a sidebar or none. Widths are in units (see [`scale`]),
/// so a phone's screen and a narrow window on a monitor are alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WidthClass {
    /// Below 600 units: a phone held upright, a narrow window. One pane.
    Compact,
    /// 600 to 839 units: a phone on its side, a tablet upright.
    Medium,
    /// 840 units and wider: a desktop window. Room for panes side by side.
    Expanded,
}

impl WidthClass {
    /// The width from which a window is no longer compact.
    pub const MEDIUM: f64 = 600.0;
    /// The width from which a window is expanded.
    pub const EXPANDED: f64 = 840.0;

    pub fn of(width: f64) -> Self {
        if width < Self::MEDIUM {
            Self::Compact
        } else if width < Self::EXPANDED {
            Self::Medium
        } else {
            Self::Expanded
        }
    }
}

/// How high a window is. Height only takes things away: a short window
/// shows one pane whatever its width.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum HeightClass {
    /// Below 480 units: a phone on its side.
    Short,
    Regular,
}

impl HeightClass {
    /// The height from which a window is no longer short.
    pub const REGULAR: f64 = 480.0;

    pub fn of(height: f64) -> Self {
        if height < Self::REGULAR {
            Self::Short
        } else {
            Self::Regular
        }
    }
}

/// The smallest window a program must work in, in units: a phone's
/// screen less the shell's bars, upright or on its side.
pub const SMALLEST_WINDOW: Size = Size::new(360.0, 288.0);

/// The window's size in units, as the view is being built for it.
pub fn window_size() -> Size {
    use std::sync::atomic::Ordering::Relaxed;
    Size::new(
        WINDOW_WIDTH.load(Relaxed) as f64,
        WINDOW_HEIGHT.load(Relaxed) as f64,
    )
}

/// The window's width class. A view reads it to choose its arrangement,
/// and is built again when the window changes size: never from the kind
/// of device, never from the scale.
pub fn width_class() -> WidthClass {
    WidthClass::of(window_size().width)
}

/// The window's height class (see [`width_class`]).
pub fn height_class() -> HeightClass {
    HeightClass::of(window_size().height)
}

static WINDOW_WIDTH: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(wayland::DEFAULT_SIZE.0);
static WINDOW_HEIGHT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(wayland::DEFAULT_SIZE.1);

/// Says how large the window is, in units: the Wayland backend does this
/// before it builds a view; tests do, to draw a view at a size.
pub fn set_window_size(size: Size) {
    use std::sync::atomic::Ordering::Relaxed;
    WINDOW_WIDTH.store(size.width.max(0.0) as u32, Relaxed);
    WINDOW_HEIGHT.store(size.height.max(0.0) as u32, Relaxed);
}

/// Pixels per unit on the screen the window is on. Everything a view
/// says is in units, so it has no need of this; it is here for what
/// passes the scale on (see [`host`]). It can change while a program
/// runs.
pub fn scale() -> f64 {
    SCALE.load(std::sync::atomic::Ordering::Relaxed) as f64 / SCALE_STEPS
}

/// The scale is kept, as Wayland sends it, in 120ths.
const SCALE_STEPS: f64 = 120.0;
static SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(120);

/// Says what the scale is: the Wayland backend does this.
pub fn set_scale(scale: f64) {
    SCALE.store(
        (scale * SCALE_STEPS).round().max(1.0) as u32,
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// What a user did, as a widget sees it: positions are in the window.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    PointerMove(Point),
    /// The pointer left the window.
    PointerLeave,
    PointerDown(Point),
    PointerUp(Point),
    /// Wheel or touchpad: how far to scroll, in units (positive: down).
    Scroll(Point, f64),
    Key(Key),
    /// Text typed (one or more characters), for the focused widget.
    Text(String),
    /// The clipboard's text, asked for with [`clipboard::paste`], for the
    /// focused widget.
    Paste(String),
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
    /// The text fields laid out in the current frame.
    pub(crate) fields: Vec<Path>,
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

    /// Whether the widget at `path` has state of type `T` yet.
    pub fn has<T: Any>(&self, path: &Path) -> bool {
        self.entries
            .contains_key(&(path.clone(), TypeId::of::<T>()))
    }

    /// Forgets the state of widgets no longer in the view.
    fn sweep(&mut self) {
        let used: std::collections::HashSet<_> = self.used.drain(..).collect();
        // A text field that had the keys and is gone gives them back, to
        // whatever takes them when nothing has them (see `on_keys`).
        if let Some(focus) = &self.focus {
            let field = (focus.clone(), TypeId::of::<widget::Editing>());
            if self.entries.contains_key(&field) && !self.fields.contains(focus) {
                self.focus = None;
            }
        }
        self.fields.clear();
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
    /// Put the window away; the desktop's top bar brings it back.
    Minimize,
    /// Fill the screen, or float again.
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

    /// The window's size when it opens, in units; the desktop may
    /// change it (on a small screen a window fills it).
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

    /// What to keep so the program comes back as it was left: the
    /// folder or document shown, the selection, text typed and not yet
    /// sent (see `docs/behaviour.md`, "Coming back"). Any text the
    /// program can read again; `None` keeps nothing. The toolkit asks
    /// after every change and writes it when it changed, so a program
    /// ended at any moment comes back as it was.
    fn kept(&self) -> Option<String> {
        None
    }

    /// Called once before the first view with what [`kept`](Self::kept)
    /// last said, if anything. Not called for a program shown inside
    /// another's window, which shows what it was asked to.
    fn restore(&mut self, _kept: &str) {}

    /// The program is ending (its window closed): the last moment to keep
    /// what is not kept yet, such as a draft. Its state is kept after.
    fn closing(&mut self) {}

    /// Whether the program takes every key itself, as a terminal passes
    /// them on to what runs in it: then the toolkit's standard keys
    /// (Ctrl+W closes the window, Ctrl+Q ends the program; see
    /// `docs/behaviour.md`, "Keyboard") are left to it.
    fn takes_every_key(&self) -> bool {
        false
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
    render_scaled(app, size, 1.0, fonts, state)
}

/// Renders `app`'s view at `size` units and `scale` pixels a unit: the
/// picture is `size` times `scale` large, rounded.
pub fn render_scaled<A: App>(
    app: &A,
    size: Size,
    scale: f64,
    fonts: &mut Fonts,
    state: &mut State,
) -> Vec<u8> {
    set_window_size(size);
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
    let (width, height) = wayland::pixels((size.width as u32, size.height as u32), scale);
    let mut canvas = Canvas::new(width as u16, height as u16);
    canvas.set_scale(scale);
    canvas.begin(width as u16, height as u16);
    frame.paint(&mut canvas, &mut cx);
    canvas.finish_rgba()
}

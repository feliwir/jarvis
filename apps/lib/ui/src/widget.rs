//! The widgets, and [`Element`], which holds any of them.
//!
//! Every widget lays itself out within the largest size its parent allows
//! (`layout`), learns where it ended up (`place`), draws itself (`paint`)
//! and answers events (`event`). Children are reached through `path`
//! extended by their index, which is also how their kept [`State`] is
//! found.
//!
//! [`State`]: crate::State

use gfx::palette::*;
use gfx::{Canvas, Color, Point, Rect, Size, TextStyle};

use crate::{Context, Event, Key, Path, Request};

/// A widget of an application whose messages are `M`.
pub trait Widget<M> {
    /// Lays the widget out within `max` and returns its size. Children's
    /// positions are kept relative until `place`.
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size;

    /// The widget's top left corner is `origin`; children follow.
    fn place(&mut self, origin: Point);

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path);

    /// Returns whether the widget took the event.
    fn event(&mut self, _event: &Event, _cx: &mut Context<M>, _path: &Path) -> bool {
        false
    }

    /// How much of the space a row or column has left this widget takes,
    /// relative to its siblings; 0 for none.
    fn grow(&self) -> f64 {
        0.0
    }
}

/// Any widget, with the builder methods that wrap it in others.
pub struct Element<M> {
    widget: Box<dyn Widget<M>>,
    rect: Rect,
}

pub(crate) fn child_path(path: &Path, index: usize) -> Path {
    let mut child = path.clone();
    child.push(index as u32);
    child
}

impl<M: 'static> Element<M> {
    pub fn new(widget: impl Widget<M> + 'static) -> Self {
        Self {
            widget: Box::new(widget),
            rect: Rect::ZERO,
        }
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    pub fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let size = self.widget.layout(cx, path, max);
        self.rect = Rect::from_origin_size(self.rect.origin(), size);
        size
    }

    pub fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
        self.widget.place(origin);
    }

    pub fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        self.widget.paint(canvas, cx, path);
    }

    pub fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        self.widget.event(event, cx, path)
    }

    pub fn grow_factor(&self) -> f64 {
        self.widget.grow()
    }

    // ---- builders ----

    /// Space around it, the same on every side.
    pub fn padding(self, all: f64) -> Self {
        Element::new(Padding {
            insets: [all; 4],
            child: self,
        })
    }

    /// Space around it: horizontal and vertical.
    pub fn padding_xy(self, x: f64, y: f64) -> Self {
        Element::new(Padding {
            insets: [y, x, y, x],
            child: self,
        })
    }

    /// Takes a share `factor` of what its row or column has left.
    pub fn grow(self, factor: f64) -> Self {
        Element::new(Grow {
            factor,
            child: self,
        })
    }

    /// A box behind it: filled, perhaps rounded, bordered and shadowed.
    pub fn background(self, color: Color) -> BoxBuilder<M> {
        BoxBuilder {
            style: BoxStyle {
                fill: Some(color),
                ..BoxStyle::default()
            },
            child: self,
        }
    }

    /// Exactly this wide (as far as its parent allows).
    pub fn width(self, width: f64) -> Self {
        Element::new(Sized {
            width: Some(width),
            height: None,
            child: self,
        })
    }

    /// Exactly this tall (as far as its parent allows).
    pub fn height(self, height: f64) -> Self {
        Element::new(Sized {
            width: None,
            height: Some(height),
            child: self,
        })
    }

    /// Centred in all the space its parent gives.
    pub fn center(self) -> Self {
        Element::new(Align::new(0.5, 0.5, self))
    }

    /// Placed at fractions `x`, `y` (0 start, 1 end) of the space it gets.
    pub fn align(self, x: f64, y: f64) -> Self {
        Element::new(Align::new(x, y, self))
    }

    /// Placed at fraction `x` (0 left, 1 right) of the width it gets, as
    /// tall as it is: for centring or right-aligning in a column.
    pub fn align_x(self, x: f64) -> Self {
        Element::new(AlignX {
            x,
            child: self,
            offset: 0.0,
        })
    }
}

impl<M: 'static> From<&str> for Element<M> {
    fn from(text: &str) -> Self {
        label(text)
    }
}

// ---- text ----

/// A piece of text in one style.
pub struct Label {
    text: String,
    style: TextStyle,
    color: Color,
    wrap: bool,
    laid: Option<gfx::Text>,
    origin: Point,
}

/// Body text.
pub fn label<M: 'static>(text: impl Into<String>) -> Element<M> {
    text_styled(text, TextStyle::sans(BODY), TEXT)
}

/// Text in `style` and `color`.
pub fn text_styled<M: 'static>(
    text: impl Into<String>,
    style: TextStyle,
    color: Color,
) -> Element<M> {
    Element::new(Label {
        text: text.into(),
        style,
        color,
        wrap: true,
        laid: None,
        origin: Point::ORIGIN,
    })
}

/// Text that stays on one line.
pub fn text_line<M: 'static>(
    text: impl Into<String>,
    style: TextStyle,
    color: Color,
) -> Element<M> {
    Element::new(Label {
        text: text.into(),
        style,
        color,
        wrap: false,
        laid: None,
        origin: Point::ORIGIN,
    })
}

impl<M> Widget<M> for Label {
    fn layout(&mut self, cx: &mut Context<M>, _path: &Path, max: Size) -> Size {
        let width = (self.wrap && max.width.is_finite()).then_some(max.width as f32);
        let laid = cx.fonts.layout(&self.text, &self.style, width);
        let size = laid.size();
        self.laid = Some(laid);
        Size::new(size.width.ceil().min(max.width), size.height.ceil())
    }

    fn place(&mut self, origin: Point) {
        self.origin = origin;
    }

    fn paint(&mut self, canvas: &mut Canvas, _cx: &mut Context<M>, _path: &Path) {
        if let Some(laid) = &self.laid {
            canvas.text(laid, self.origin, self.color);
        }
    }
}

// ---- layout ----

/// How children line up across a row or column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cross {
    Start,
    Center,
    End,
    /// As wide (or tall) as the row (or column).
    Stretch,
}

/// Children side by side (a row) or one under another (a column).
pub struct Flex<M> {
    vertical: bool,
    gap: f64,
    cross: Cross,
    children: Vec<Element<M>>,
    /// Children's positions relative to the flex.
    offsets: Vec<Point>,
}

pub fn row<M: 'static>(gap: f64, children: Vec<Element<M>>) -> Flex<M> {
    Flex {
        vertical: false,
        gap,
        cross: Cross::Center,
        children,
        offsets: Vec::new(),
    }
}

pub fn column<M: 'static>(gap: f64, children: Vec<Element<M>>) -> Flex<M> {
    Flex {
        vertical: true,
        gap,
        cross: Cross::Stretch,
        children,
        offsets: Vec::new(),
    }
}

impl<M: 'static> Flex<M> {
    pub fn cross(mut self, cross: Cross) -> Self {
        self.cross = cross;
        self
    }

    pub fn el(self) -> Element<M> {
        Element::new(self)
    }
}

impl<M: 'static> From<Flex<M>> for Element<M> {
    fn from(flex: Flex<M>) -> Self {
        Element::new(flex)
    }
}

impl<M: 'static> Widget<M> for Flex<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        // Along (main) and across (cross) the flex.
        let (main_max, cross_max) = if self.vertical {
            (max.height, max.width)
        } else {
            (max.width, max.height)
        };
        let size_of = |vertical: bool, main: f64, cross: f64| {
            if vertical {
                Size::new(cross, main)
            } else {
                Size::new(main, cross)
            }
        };
        let gaps = self.gap * self.children.len().saturating_sub(1) as f64;
        let mut sizes = vec![Size::ZERO; self.children.len()];
        let total_grow: f64 = self.children.iter().map(Element::grow_factor).sum();
        // Fixed children first, then the growing ones share what is left.
        let mut used = gaps;
        for (index, child) in self.children.iter_mut().enumerate() {
            if child.grow_factor() > 0.0 {
                continue;
            }
            let room = (main_max - used).max(0.0);
            let size = child.layout(
                cx,
                &child_path(path, index),
                size_of(self.vertical, room, cross_max),
            );
            used += if self.vertical {
                size.height
            } else {
                size.width
            };
            sizes[index] = size;
        }
        let left = if main_max.is_finite() {
            (main_max - used).max(0.0)
        } else {
            0.0
        };
        for (index, child) in self.children.iter_mut().enumerate() {
            let factor = child.grow_factor();
            if factor <= 0.0 {
                continue;
            }
            let share = left * factor / total_grow;
            let size = child.layout(
                cx,
                &child_path(path, index),
                size_of(self.vertical, share, cross_max),
            );
            // A growing child takes its whole share.
            sizes[index] = if self.vertical {
                Size::new(size.width, share)
            } else {
                Size::new(share, size.height)
            };
        }
        let cross_used = sizes
            .iter()
            .map(|s| if self.vertical { s.width } else { s.height })
            .fold(0.0, f64::max);
        let cross_size = if self.cross == Cross::Stretch && cross_max.is_finite() {
            cross_max
        } else {
            cross_used
        };
        // Stretched children are laid out again at the full cross size.
        if self.cross == Cross::Stretch {
            for (index, child) in self.children.iter_mut().enumerate() {
                let main = if self.vertical {
                    sizes[index].height
                } else {
                    sizes[index].width
                };
                let size = child.layout(
                    cx,
                    &child_path(path, index),
                    size_of(self.vertical, main, cross_size),
                );
                sizes[index] = size_of(
                    self.vertical,
                    main,
                    if self.vertical {
                        size.width
                    } else {
                        size.height
                    }
                    .max(cross_size),
                );
            }
        }
        self.offsets.clear();
        let mut at = 0.0;
        for size in &sizes {
            let (main, cross) = if self.vertical {
                (size.height, size.width)
            } else {
                (size.width, size.height)
            };
            let offset = match self.cross {
                Cross::Start | Cross::Stretch => 0.0,
                Cross::Center => (cross_size - cross) / 2.0,
                Cross::End => cross_size - cross,
            };
            self.offsets.push(if self.vertical {
                Point::new(offset, at)
            } else {
                Point::new(at, offset)
            });
            at += main + self.gap;
        }
        let main_size = (at - self.gap).max(0.0);
        size_of(self.vertical, main_size.min(main_max), cross_size)
    }

    fn place(&mut self, origin: Point) {
        for (child, offset) in self.children.iter_mut().zip(&self.offsets) {
            child.place(origin + offset.to_vec2());
        }
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        for (index, child) in self.children.iter_mut().enumerate() {
            child.paint(canvas, cx, &child_path(path, index));
        }
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        let mut taken = false;
        for (index, child) in self.children.iter_mut().enumerate() {
            // Moves go to everyone (hover ends elsewhere); the rest to the
            // first that takes it.
            let took = child.event(event, cx, &child_path(path, index));
            if took && !matches!(event, Event::PointerMove(_) | Event::PointerLeave) {
                return true;
            }
            taken |= took;
        }
        taken
    }
}

/// Children on top of each other, the last on top.
pub struct Stack<M> {
    children: Vec<Element<M>>,
}

pub fn stack<M: 'static>(children: Vec<Element<M>>) -> Element<M> {
    Element::new(Stack { children })
}

impl<M: 'static> Widget<M> for Stack<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let mut size = Size::ZERO;
        for (index, child) in self.children.iter_mut().enumerate() {
            let child_size = child.layout(cx, &child_path(path, index), max);
            size.width = size.width.max(child_size.width);
            size.height = size.height.max(child_size.height);
        }
        size
    }

    fn place(&mut self, origin: Point) {
        for child in &mut self.children {
            child.place(origin);
        }
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        for (index, child) in self.children.iter_mut().enumerate() {
            child.paint(canvas, cx, &child_path(path, index));
        }
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        // The top first.
        for (index, child) in self.children.iter_mut().enumerate().rev() {
            if child.event(event, cx, &child_path(path, index))
                && !matches!(event, Event::PointerMove(_) | Event::PointerLeave)
            {
                return true;
            }
        }
        false
    }
}

/// Space around a child: top, right, bottom, left.
struct Padding<M> {
    insets: [f64; 4],
    child: Element<M>,
}

impl<M: 'static> Widget<M> for Padding<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let [top, right, bottom, left] = self.insets;
        let inner = Size::new(
            (max.width - left - right).max(0.0),
            (max.height - top - bottom).max(0.0),
        );
        let size = self.child.layout(cx, &child_path(path, 0), inner);
        Size::new(size.width + left + right, size.height + top + bottom)
    }

    fn place(&mut self, origin: Point) {
        self.child.place(Point::new(
            origin.x + self.insets[3],
            origin.y + self.insets[0],
        ));
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        self.child.paint(canvas, cx, &child_path(path, 0));
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        self.child.event(event, cx, &child_path(path, 0))
    }

    fn grow(&self) -> f64 {
        self.child.grow_factor()
    }
}

struct Grow<M> {
    factor: f64,
    child: Element<M>,
}

impl<M: 'static> Widget<M> for Grow<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        self.child.layout(cx, &child_path(path, 0), max)
    }
    fn place(&mut self, origin: Point) {
        self.child.place(origin);
    }
    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        self.child.paint(canvas, cx, &child_path(path, 0));
    }
    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        self.child.event(event, cx, &child_path(path, 0))
    }
    fn grow(&self) -> f64 {
        self.factor
    }
}

/// Empty space that takes what its row or column has left.
pub fn spacer<M: 'static>() -> Element<M> {
    Element::new(Space).grow(1.0)
}

struct Space;

impl<M> Widget<M> for Space {
    fn layout(&mut self, _cx: &mut Context<M>, _path: &Path, _max: Size) -> Size {
        Size::ZERO
    }
    fn place(&mut self, _origin: Point) {}
    fn paint(&mut self, _canvas: &mut Canvas, _cx: &mut Context<M>, _path: &Path) {}
}

struct Sized<M> {
    width: Option<f64>,
    height: Option<f64>,
    child: Element<M>,
}

impl<M: 'static> Widget<M> for Sized<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let width = self.width.map_or(max.width, |w| w.min(max.width));
        let height = self.height.map_or(max.height, |h| h.min(max.height));
        let size = self
            .child
            .layout(cx, &child_path(path, 0), Size::new(width, height));
        Size::new(
            self.width.map_or(size.width, |_| width),
            self.height.map_or(size.height, |_| height),
        )
    }
    fn place(&mut self, origin: Point) {
        self.child.place(origin);
    }
    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        self.child.paint(canvas, cx, &child_path(path, 0));
    }
    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        self.child.event(event, cx, &child_path(path, 0))
    }
    fn grow(&self) -> f64 {
        self.child.grow_factor()
    }
}

struct Align<M> {
    x: f64,
    y: f64,
    child: Element<M>,
    offset: Point,
}

impl<M: 'static> Widget<M> for Align<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let size = self.child.layout(cx, &child_path(path, 0), max);
        let outer = Size::new(
            if max.width.is_finite() {
                max.width
            } else {
                size.width
            },
            if max.height.is_finite() {
                max.height
            } else {
                size.height
            },
        );
        self.offset = Point::new(
            ((outer.width - size.width) * self.x).max(0.0),
            ((outer.height - size.height) * self.y).max(0.0),
        );
        outer
    }
    fn place(&mut self, origin: Point) {
        self.child.place(origin + self.offset.to_vec2());
    }
    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        self.child.paint(canvas, cx, &child_path(path, 0));
    }
    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        self.child.event(event, cx, &child_path(path, 0))
    }
}

impl<M: 'static> Align<M> {
    fn new(x: f64, y: f64, child: Element<M>) -> Self {
        Self {
            x,
            y,
            child,
            offset: Point::ORIGIN,
        }
    }
}

// ---- boxes ----

#[derive(Clone, Copy, Debug, Default)]
pub struct BoxStyle {
    pub fill: Option<Color>,
    pub border: Option<Color>,
    pub radius: f64,
    /// Blur of a shadow under it; 0 for none.
    pub shadow: f64,
}

/// A child with a box behind it; see [`Element::background`].
pub struct BoxBuilder<M> {
    style: BoxStyle,
    child: Element<M>,
}

impl<M: 'static> BoxBuilder<M> {
    pub fn radius(mut self, radius: f64) -> Self {
        self.style.radius = radius;
        self
    }

    pub fn border(mut self, color: Color) -> Self {
        self.style.border = Some(color);
        self
    }

    pub fn shadow(mut self, blur: f64) -> Self {
        self.style.shadow = blur;
        self
    }

    pub fn el(self) -> Element<M> {
        Element::new(Boxed {
            style: self.style,
            child: self.child,
            rect: Rect::ZERO,
        })
    }
}

impl<M: 'static> From<BoxBuilder<M>> for Element<M> {
    fn from(builder: BoxBuilder<M>) -> Self {
        builder.el()
    }
}

struct Boxed<M> {
    style: BoxStyle,
    child: Element<M>,
    rect: Rect,
}

impl<M: 'static> Widget<M> for Boxed<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let size = self.child.layout(cx, &child_path(path, 0), max);
        self.rect = Rect::from_origin_size(Point::ORIGIN, size);
        size
    }
    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
        self.child.place(origin);
    }
    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        paint_box(canvas, self.rect, &self.style);
        self.child.paint(canvas, cx, &child_path(path, 0));
    }
    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        self.child.event(event, cx, &child_path(path, 0))
    }
    fn grow(&self) -> f64 {
        self.child.grow_factor()
    }
}

fn paint_box(canvas: &mut Canvas, rect: Rect, style: &BoxStyle) {
    if style.shadow > 0.0 {
        let lifted = rect + gfx::Vec2::new(0.0, style.shadow / 4.0);
        canvas.shadow(lifted, style.radius, style.shadow, Color::BLACK.alpha(0.45));
    }
    if let Some(fill) = style.fill {
        canvas.fill_rounded(rect, style.radius, fill);
    }
    if let Some(border) = style.border {
        canvas.stroke_rounded(rect, style.radius, 1.0, border);
    }
}

// ---- buttons ----

/// How a button looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    /// The main action: accent-filled.
    Primary,
    /// A surface with a hairline border.
    Regular,
    /// No fill until hovered: in toolbars and title bars.
    Subtle,
    /// Something that destroys: red.
    Danger,
}

#[derive(Default)]
struct Pointer {
    hovered: bool,
    pressed: bool,
}

pub struct Button<M> {
    child: Element<M>,
    kind: ButtonKind,
    radius: f64,
    on_press: Option<M>,
    rect: Rect,
}

/// A button showing `text`, sending `on_press` (none: disabled).
pub fn button<M: Clone + 'static>(text: impl Into<String>, on_press: Option<M>) -> Button<M> {
    let color = if on_press.is_some() { TEXT } else { TEXT_MUTED };
    Button {
        child: text_line(text, TextStyle::sans(BODY).semibold(), color)
            .padding_xy(SPACE_4, SPACE_2),
        kind: ButtonKind::Regular,
        radius: RADIUS_SMALL,
        on_press,
        rect: Rect::ZERO,
    }
}

impl<M: Clone + 'static> Button<M> {
    pub fn kind(mut self, kind: ButtonKind) -> Self {
        self.kind = kind;
        self
    }

    /// A pill.
    pub fn round(mut self) -> Self {
        self.radius = RADIUS_PILL;
        self
    }

    pub fn el(self) -> Element<M> {
        Element::new(self)
    }
}

impl<M: Clone + 'static> From<Button<M>> for Element<M> {
    fn from(button: Button<M>) -> Self {
        Element::new(button)
    }
}

impl<M: Clone + 'static> Widget<M> for Button<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let size = self.child.layout(cx, &child_path(path, 0), max);
        self.rect = Rect::from_origin_size(Point::ORIGIN, size);
        size
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
        self.child.place(origin);
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        let pointer = cx.state.get::<Pointer>(path);
        let (hovered, pressed) = (pointer.hovered, pointer.pressed);
        let enabled = self.on_press.is_some();
        let (fill, border) = match self.kind {
            ButtonKind::Primary => (
                Some(if hovered && enabled {
                    ACCENT_HOVER
                } else {
                    ACCENT
                }),
                None,
            ),
            ButtonKind::Danger => (Some(if hovered { RED[4] } else { DANGER }), None),
            ButtonKind::Regular => (
                Some(if hovered && enabled {
                    SURFACE_HOVER
                } else {
                    SURFACE
                }),
                Some(BORDER),
            ),
            ButtonKind::Subtle => ((hovered && enabled).then_some(SURFACE_HOVER), None),
        };
        let style = BoxStyle {
            fill: fill.map(|c| if pressed { c.alpha(0.8) } else { c }),
            border,
            radius: self.radius,
            shadow: 0.0,
        };
        paint_box(canvas, self.rect, &style);
        self.child.paint(canvas, cx, &child_path(path, 0));
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        let rect = self.rect;
        let pointer = cx.state.get::<Pointer>(path);
        match event {
            Event::PointerMove(at) => {
                let inside = rect.contains(*at);
                if inside != pointer.hovered {
                    pointer.hovered = inside;
                    cx.repaint = true;
                }
                inside
            }
            Event::PointerLeave => {
                if pointer.hovered || pointer.pressed {
                    pointer.hovered = false;
                    pointer.pressed = false;
                    cx.repaint = true;
                }
                false
            }
            Event::PointerDown(at) if rect.contains(*at) => {
                pointer.pressed = true;
                cx.repaint = true;
                true
            }
            Event::PointerUp(at) => {
                let was = pointer.pressed;
                pointer.pressed = false;
                if was {
                    cx.repaint = true;
                    if rect.contains(*at)
                        && let Some(message) = &self.on_press
                    {
                        cx.messages.push(message.clone());
                    }
                }
                was
            }
            _ => false,
        }
    }
}

// ---- text input ----

#[derive(Default)]
pub(crate) struct Editing {
    /// Byte offset of the cursor in the text.
    cursor: usize,
}

/// A line of text the user edits.
pub struct TextInput<M> {
    value: String,
    placeholder: String,
    on_change: Box<dyn Fn(String) -> M>,
    on_submit: Option<M>,
    on_escape: Option<M>,
    rect: Rect,
    style: TextStyle,
    laid: Option<gfx::Text>,
    autofocus: bool,
    name: Option<&'static str>,
}

pub fn text_input<M: Clone + 'static>(
    value: impl Into<String>,
    placeholder: impl Into<String>,
    on_change: impl Fn(String) -> M + 'static,
) -> TextInput<M> {
    TextInput {
        value: value.into(),
        placeholder: placeholder.into(),
        on_change: Box::new(on_change),
        on_submit: None,
        on_escape: None,
        rect: Rect::ZERO,
        style: TextStyle::sans(BODY),
        laid: None,
        autofocus: false,
        name: None,
    }
}

impl<M: Clone + 'static> TextInput<M> {
    /// Sent when Enter is pressed.
    pub fn on_submit(mut self, message: M) -> Self {
        self.on_submit = Some(message);
        self
    }

    /// Sent when Escape is pressed (a rename cancelled, an answer
    /// stopped). The field keeps the keys; a field the view then leaves
    /// out gives them back to the window.
    pub fn on_escape(mut self, message: M) -> Self {
        self.on_escape = Some(message);
        self
    }

    /// Names the field, so the program can give it the keys with
    /// [`crate::focus`].
    pub fn named(mut self, name: &'static str) -> Self {
        self.name = Some(name);
        self
    }

    /// Takes the keyboard as it appears, from the window's own keys (see
    /// [`on_keys`]) if they have it, so typing goes here from the start.
    pub fn autofocus(mut self) -> Self {
        self.autofocus = true;
        self
    }

    pub fn el(self) -> Element<M> {
        Element::new(self)
    }
}

impl<M: Clone + 'static> From<TextInput<M>> for Element<M> {
    fn from(input: TextInput<M>) -> Self {
        Element::new(input)
    }
}

const INPUT_PADDING: f64 = SPACE_3;
/// Room between the caret and the placeholder text after it.
const PLACEHOLDER_GAP: f64 = 3.0;

impl<M: Clone + 'static> Widget<M> for TextInput<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let shown = if self.value.is_empty() {
            &self.placeholder
        } else {
            &self.value
        };
        let laid = cx.fonts.layout(shown, &self.style, None);
        let height = (self.style.size * self.style.line_height) as f64 + 2.0 * SPACE_2;
        self.laid = Some(laid);
        // Nothing has the keys; or, as the field appears, a key handler
        // around it does.
        let new = !cx.state.has::<Editing>(path);
        cx.state.fields.push(path.clone());
        let free = match &cx.state.focus {
            None => true,
            Some(focus) => new && focus.len() < path.len() && path.starts_with(focus),
        };
        let asked = self.name.is_some_and(crate::focus_asked);
        if (self.autofocus && free) || asked {
            cx.state.focus = Some(path.clone());
            let len = self.value.len();
            cx.state.get::<Editing>(path).cursor = len;
        }
        let editing = cx.state.get::<Editing>(path);
        editing.cursor = editing.cursor.min(self.value.len());
        let width = if max.width.is_finite() {
            max.width
        } else {
            240.0
        };
        self.rect = Rect::new(0.0, 0.0, width, height);
        Size::new(width, height)
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        let focused = cx.state.focus.as_ref() == Some(path);
        let style = BoxStyle {
            fill: Some(BACKGROUND),
            border: Some(if focused { ACCENT } else { BORDER }),
            radius: RADIUS_SMALL,
            shadow: 0.0,
        };
        paint_box(canvas, self.rect, &style);
        let origin = Point::new(self.rect.x0 + INPUT_PADDING, self.rect.y0 + SPACE_2);
        if let Some(laid) = &self.laid {
            let color = if self.value.is_empty() {
                TEXT_MUTED
            } else {
                TEXT
            };
            // The placeholder leaves room for the caret in front of it:
            // letters like "A" start right at their edge.
            let at = if self.value.is_empty() {
                origin + gfx::Vec2::new(PLACEHOLDER_GAP, 0.0)
            } else {
                origin
            };
            canvas.push_clip(self.rect.inset(-1.0));
            canvas.text(laid, at, color);
            canvas.pop_clip();
        }
        if focused && crate::caret_visible() {
            // The caret: just before the character after it, so it does
            // not cover the first letter (of the text or the placeholder).
            let cursor = cx.state.get::<Editing>(path).cursor.min(self.value.len());
            let offset = match &self.laid {
                Some(laid) if !self.value.is_empty() => laid.caret_x(cursor),
                // Empty: at the start, before the placeholder.
                _ => 0.0,
            };
            let x = origin.x + offset - 1.0;
            let line = (self.style.size * self.style.line_height) as f64;
            canvas.fill_rect(Rect::new(x, origin.y, x + 1.5, origin.y + line), ACCENT);
        }
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        match event {
            Event::PointerDown(at) => {
                let inside = self.rect.contains(*at);
                if inside {
                    cx.state.focus = Some(path.clone());
                    let len = self.value.len();
                    cx.state.get::<Editing>(path).cursor = len;
                    cx.repaint = true;
                } else if cx.state.focus.as_ref() == Some(path) {
                    cx.state.focus = None;
                    cx.repaint = true;
                }
                inside
            }
            Event::Text(text) if cx.state.focus.as_ref() == Some(path) => {
                let editing = cx.state.get::<Editing>(path);
                let cursor = editing.cursor.min(self.value.len());
                let mut value = self.value.clone();
                value.insert_str(cursor, text);
                editing.cursor = cursor + text.len();
                cx.messages.push((self.on_change)(value));
                true
            }
            // One line: what was copied over several becomes one.
            Event::Paste(text) if cx.state.focus.as_ref() == Some(path) => {
                let text = text
                    .trim_end_matches(['\n', '\r'])
                    .replace(['\n', '\r'], " ");
                let editing = cx.state.get::<Editing>(path);
                let cursor = editing.cursor.min(self.value.len());
                let mut value = self.value.clone();
                value.insert_str(cursor, &text);
                editing.cursor = cursor + text.len();
                cx.messages.push((self.on_change)(value));
                cx.repaint = true;
                true
            }
            // Copying and cutting take the whole field: it has no
            // selection of its own.
            Event::Chord {
                modifiers,
                character,
            } if cx.state.focus.as_ref() == Some(path) && modifiers.control && !modifiers.alt => {
                match character.to_ascii_lowercase() {
                    'c' => crate::clipboard::copy(self.value.clone()),
                    'x' => {
                        crate::clipboard::copy(self.value.clone());
                        cx.state.get::<Editing>(path).cursor = 0;
                        cx.messages.push((self.on_change)(String::new()));
                    }
                    'v' => crate::clipboard::paste(),
                    _ => return false,
                }
                true
            }
            Event::Key(key) if cx.state.focus.as_ref() == Some(path) => {
                let editing = cx.state.get::<Editing>(path);
                let cursor = editing.cursor.min(self.value.len());
                let previous = self.value[..cursor]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(i, _)| i);
                let next = self.value[cursor..]
                    .chars()
                    .next()
                    .map_or(cursor, |c| cursor + c.len_utf8());
                match key {
                    Key::Backspace if cursor > 0 => {
                        let mut value = self.value.clone();
                        value.replace_range(previous..cursor, "");
                        editing.cursor = previous;
                        cx.messages.push((self.on_change)(value));
                    }
                    Key::Delete if cursor < self.value.len() => {
                        let mut value = self.value.clone();
                        value.replace_range(cursor..next, "");
                        cx.messages.push((self.on_change)(value));
                    }
                    Key::Left => editing.cursor = previous,
                    Key::Right => editing.cursor = next,
                    Key::Home => editing.cursor = 0,
                    Key::End => editing.cursor = self.value.len(),
                    Key::Enter => {
                        if let Some(message) = &self.on_submit {
                            cx.messages.push(message.clone());
                        }
                    }
                    Key::Escape if self.on_escape.is_some() => {
                        cx.messages.extend(self.on_escape.clone());
                    }
                    _ => return false,
                }
                cx.repaint = true;
                true
            }
            _ => false,
        }
    }
}

// ---- scrolling ----

#[derive(Default)]
struct Scrolled {
    offset: f64,
    /// Scroll to the end whenever the content grows (a chat, a log).
    follow_end: bool,
    content: f64,
}

/// A child taller than the space it gets, scrolled with the wheel.
pub struct Scroll<M> {
    child: Element<M>,
    rect: Rect,
    content: f64,
    stick_to_end: bool,
}

pub fn scroll<M: 'static>(child: Element<M>) -> Scroll<M> {
    Scroll {
        child,
        rect: Rect::ZERO,
        content: 0.0,
        stick_to_end: false,
    }
}

impl<M: 'static> Scroll<M> {
    /// Keeps the end in view as the content grows, unless the user
    /// scrolled away from it.
    pub fn stick_to_end(mut self) -> Self {
        self.stick_to_end = true;
        self
    }

    pub fn el(self) -> Element<M> {
        Element::new(self)
    }
}

impl<M: 'static> From<Scroll<M>> for Element<M> {
    fn from(scroll: Scroll<M>) -> Self {
        Element::new(scroll)
    }
}

impl<M: 'static> Widget<M> for Scroll<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let size = self.child.layout(
            cx,
            &child_path(path, 0),
            Size::new(max.width, f64::INFINITY),
        );
        self.content = size.height;
        let height = if max.height.is_finite() {
            max.height
        } else {
            size.height
        };
        let visible = height;
        let scrolled = cx.state.get::<Scrolled>(path);
        let limit = (self.content - visible).max(0.0);
        if self.stick_to_end && (scrolled.follow_end || scrolled.content == 0.0) {
            scrolled.offset = limit;
            scrolled.follow_end = true;
        }
        scrolled.offset = scrolled.offset.clamp(0.0, limit);
        scrolled.content = self.content;
        let size = Size::new(size.width.min(max.width), height);
        self.rect = Rect::from_origin_size(Point::ORIGIN, size);
        size
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
        self.child.place(origin);
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        let offset = cx.state.get::<Scrolled>(path).offset;
        self.child
            .place(Point::new(self.rect.x0, self.rect.y0 - offset));
        canvas.push_clip(self.rect);
        self.child.paint(canvas, cx, &child_path(path, 0));
        canvas.pop_clip();
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        if let Event::Scroll(at, delta) = event
            && self.rect.contains(*at)
        {
            let visible = self.rect.height();
            let scrolled = cx.state.get::<Scrolled>(path);
            let limit = (self.content - visible).max(0.0);
            scrolled.offset = (scrolled.offset + delta).clamp(0.0, limit);
            scrolled.follow_end = scrolled.offset >= limit - 1.0;
            cx.repaint = true;
            return true;
        }
        // Pointer events outside the visible part are not the child's.
        match event {
            Event::PointerDown(at) | Event::PointerUp(at) | Event::PointerMove(at)
                if !self.rect.contains(*at) =>
            {
                self.child
                    .event(&Event::PointerLeave, cx, &child_path(path, 0))
            }
            _ => self.child.event(event, cx, &child_path(path, 0)),
        }
    }
}

// ---- window parts ----

/// A title bar for a window that draws its own frame: the title, centred,
/// and buttons at its end to put the window away, to make it fill the
/// screen or float again (where the desktop has that, see
/// [`can_fill`](crate::can_fill)), and to close it. Pressing the bar
/// elsewhere moves the window.
pub struct TitleBar<M> {
    title: Element<M>,
    rect: Rect,
    /// The buttons, from the end inwards.
    buttons: Vec<(Request, Rect)>,
}

pub fn title_bar<M: 'static>(title: impl Into<String>) -> Element<M> {
    // Shown inside another program's window, which has its own.
    if crate::embedded() {
        return Element::new(Space);
    }
    let mut buttons = vec![(Request::Close, Rect::ZERO)];
    if crate::can_fill() {
        buttons.push((Request::ToggleMaximize, Rect::ZERO));
    }
    buttons.push((Request::Minimize, Rect::ZERO));
    Element::new(TitleBar {
        title: text_line(title, TextStyle::sans(BODY).semibold(), TEXT),
        rect: Rect::ZERO,
        buttons,
    })
}

const TITLE_BAR_HEIGHT: f64 = 36.0;

/// Which of a title bar's buttons the pointer is on, and which is held.
#[derive(Default)]
struct TitleButtons {
    hovered: Option<usize>,
    pressed: Option<usize>,
}

impl<M> TitleBar<M> {
    fn button_at(&self, at: Point) -> Option<usize> {
        self.buttons.iter().position(|(_, rect)| rect.contains(at))
    }
}

impl<M: 'static> Widget<M> for TitleBar<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let width = if max.width.is_finite() {
            max.width
        } else {
            400.0
        };
        self.title
            .layout(cx, &child_path(path, 0), Size::new(width, TITLE_BAR_HEIGHT));
        self.rect = Rect::new(0.0, 0.0, width, TITLE_BAR_HEIGHT);
        Size::new(width, TITLE_BAR_HEIGHT)
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
        let mut end = self.rect.x1;
        for (_, rect) in &mut self.buttons {
            *rect = Rect::new(end - TITLE_BAR_HEIGHT, self.rect.y0, end, self.rect.y1).inset(-6.0);
            end -= TITLE_BAR_HEIGHT - 6.0;
        }
        // Centred, or as near to it as the buttons leave room for.
        let title = self.title.rect().size();
        let x = (self.rect.center().x - title.width / 2.0)
            .min(end - SPACE_2 - title.width)
            .max(self.rect.x0 + SPACE_3);
        self.title
            .place(Point::new(x, self.rect.center().y - title.height / 2.0));
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        let hovered = cx.state.get::<TitleButtons>(path).hovered;
        self.title.paint(canvas, cx, &child_path(path, 0));
        for (index, (request, rect)) in self.buttons.iter().enumerate() {
            let lit = hovered == Some(index);
            if lit {
                canvas.fill_rounded(*rect, RADIUS_SMALL, SURFACE_HOVER);
            }
            let centre = rect.center();
            let arm = 4.5;
            let colour = if lit { TEXT } else { TEXT_MUTED };
            match request {
                // A cross.
                Request::Close => {
                    for side in [-arm, arm] {
                        canvas.line(
                            centre + gfx::Vec2::new(-arm, -side),
                            centre + gfx::Vec2::new(arm, side),
                            1.5,
                            colour,
                        );
                    }
                }
                // A window's outline.
                Request::ToggleMaximize => canvas.stroke_rounded(
                    Rect::from_center_size(centre, Size::new(2.0 * arm, 2.0 * arm)),
                    1.0,
                    1.5,
                    colour,
                ),
                // A line where the window goes: down.
                _ => canvas.line(
                    centre + gfx::Vec2::new(-arm, arm),
                    centre + gfx::Vec2::new(arm, arm),
                    1.5,
                    colour,
                ),
            }
        }
        canvas.fill_rect(
            Rect::new(self.rect.x0, self.rect.y1 - 1.0, self.rect.x1, self.rect.y1),
            BORDER,
        );
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        let over = match event {
            Event::PointerMove(at) | Event::PointerDown(at) | Event::PointerUp(at) => {
                self.button_at(*at)
            }
            _ => None,
        };
        let state = cx.state.get::<TitleButtons>(path);
        match event {
            Event::PointerMove(at) => {
                if over != state.hovered {
                    state.hovered = over;
                    cx.repaint = true;
                }
                self.rect.contains(*at)
            }
            Event::PointerLeave => {
                if state.hovered.take().is_some() {
                    cx.repaint = true;
                }
                false
            }
            Event::PointerDown(_) if over.is_some() => {
                state.pressed = over;
                true
            }
            Event::PointerUp(_) if state.pressed.is_some() => {
                // Let go on the button that was pressed: it is meant.
                let pressed = state.pressed.take();
                if let Some((request, _)) =
                    pressed.filter(|_| pressed == over).map(|i| self.buttons[i])
                {
                    cx.requests.push(request);
                }
                true
            }
            Event::PointerDown(at) if self.rect.contains(*at) => {
                cx.requests.push(Request::Move);
                true
            }
            _ => false,
        }
    }
}

// ---- pressable ----

/// Anything that can be pressed: a list row, a key of a keypad. Drawn as a
/// button of its kind around its content, as large as the content is.
pub struct Pressable<M> {
    child: Element<M>,
    kind: ButtonKind,
    radius: f64,
    selected: bool,
    on_press: Option<M>,
    rect: Rect,
}

/// `child`, sending `on_press` when pressed (none: disabled). Subtle, as
/// list rows are; see [`Pressable::kind`].
pub fn pressable<M: Clone + 'static>(child: Element<M>, on_press: Option<M>) -> Pressable<M> {
    Pressable {
        child,
        kind: ButtonKind::Subtle,
        radius: RADIUS_SMALL,
        selected: false,
        on_press,
        rect: Rect::ZERO,
    }
}

impl<M: Clone + 'static> Pressable<M> {
    pub fn kind(mut self, kind: ButtonKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn radius(mut self, radius: f64) -> Self {
        self.radius = radius;
        self
    }

    /// Shown as the chosen one (of a list).
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn el(self) -> Element<M> {
        Element::new(self)
    }
}

impl<M: Clone + 'static> Widget<M> for Pressable<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let size = self.child.layout(cx, &child_path(path, 0), max);
        self.rect = Rect::from_origin_size(Point::ORIGIN, size);
        size
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
        self.child.place(origin);
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        let pointer = cx.state.get::<Pointer>(path);
        let (hovered, pressed) = (pointer.hovered, pointer.pressed);
        let hovered = hovered && self.on_press.is_some();
        let (fill, border) = match self.kind {
            ButtonKind::Primary => (Some(if hovered { ACCENT_HOVER } else { ACCENT }), None),
            ButtonKind::Danger => (Some(if hovered { RED[4] } else { DANGER }), None),
            ButtonKind::Regular => (
                Some(if hovered { SURFACE_HOVER } else { SURFACE }),
                Some(BORDER),
            ),
            ButtonKind::Subtle => (hovered.then_some(SURFACE_HOVER), None),
        };
        let fill = if self.selected {
            Some(ACCENT.alpha(if hovered { 0.45 } else { 0.35 }))
        } else {
            fill
        };
        let style = BoxStyle {
            fill: fill.map(|c| {
                if pressed {
                    c.alpha(0.8 * c.a as f32 / 255.0)
                } else {
                    c
                }
            }),
            border,
            radius: self.radius,
            shadow: 0.0,
        };
        paint_box(canvas, self.rect, &style);
        self.child.paint(canvas, cx, &child_path(path, 0));
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        let rect = self.rect;
        let pointer = cx.state.get::<Pointer>(path);
        match event {
            Event::PointerMove(at) => {
                let inside = rect.contains(*at);
                if inside != pointer.hovered {
                    pointer.hovered = inside;
                    cx.repaint = true;
                }
                inside
            }
            Event::PointerLeave => {
                if pointer.hovered || pointer.pressed {
                    pointer.hovered = false;
                    pointer.pressed = false;
                    cx.repaint = true;
                }
                false
            }
            Event::PointerDown(at) if rect.contains(*at) => {
                pointer.pressed = true;
                cx.repaint = true;
                true
            }
            Event::PointerUp(at) => {
                let was = pointer.pressed;
                pointer.pressed = false;
                if was {
                    cx.repaint = true;
                    if rect.contains(*at)
                        && let Some(message) = &self.on_press
                    {
                        cx.messages.push(message.clone());
                    }
                }
                was
            }
            _ => false,
        }
    }

    fn grow(&self) -> f64 {
        self.child.grow_factor()
    }
}

// ---- keys ----

/// Keys typed anywhere in `child` (when no text field has the focus) go to
/// `handler`, which turns the ones it wants into messages: a keypad's
/// keys, a list's arrows.
pub fn on_keys<M: 'static>(
    child: Element<M>,
    handler: impl Fn(&Event) -> Option<M> + 'static,
) -> Element<M> {
    Element::new(OnKeys {
        child,
        handler: Box::new(handler),
    })
}

/// Turns a key into a message, or lets it pass.
type KeyHandler<M> = Box<dyn Fn(&Event) -> Option<M>>;

struct OnKeys<M> {
    child: Element<M>,
    handler: KeyHandler<M>,
}

impl<M: 'static> Widget<M> for OnKeys<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        // Keys come here unless something else asks for the focus.
        if cx.state.focus.is_none() {
            cx.state.focus = Some(path.clone());
        }
        self.child.layout(cx, &child_path(path, 0), max)
    }

    fn place(&mut self, origin: Point) {
        self.child.place(origin);
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        self.child.paint(canvas, cx, &child_path(path, 0));
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        let ours = cx.state.focus.is_none() || cx.state.focus.as_ref() == Some(path);
        if ours && matches!(event, Event::Key(_) | Event::Text(_) | Event::Chord { .. }) {
            if let Some(message) = (self.handler)(event) {
                cx.messages.push(message);
                return true;
            }
            return false;
        }
        let took = self.child.event(event, cx, &child_path(path, 0));
        // A shortcut the field with the keys has no use for is the
        // window's (Ctrl+N while typing a question); plain keys are not,
        // so that Backspace in an empty field stays there.
        let shortcut = matches!(
            event,
            Event::Chord { .. } | Event::Key(Key::Escape | Key::Function(_))
        );
        if !took
            && shortcut
            && let Some(message) = (self.handler)(event)
        {
            cx.messages.push(message);
            return true;
        }
        // A press outside any text field gives the keys back to us.
        if matches!(event, Event::PointerDown(_)) && cx.state.focus.is_none() {
            cx.state.focus = Some(path.clone());
        }
        took
    }

    fn grow(&self) -> f64 {
        self.child.grow_factor()
    }
}

// ---- horizontal alignment ----

struct AlignX<M> {
    x: f64,
    child: Element<M>,
    offset: f64,
}

impl<M: 'static> Widget<M> for AlignX<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let size = self.child.layout(cx, &child_path(path, 0), max);
        let width = if max.width.is_finite() {
            max.width
        } else {
            size.width
        };
        self.offset = ((width - size.width) * self.x).max(0.0);
        Size::new(width, size.height)
    }
    fn place(&mut self, origin: Point) {
        self.child.place(origin + gfx::Vec2::new(self.offset, 0.0));
    }
    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        self.child.paint(canvas, cx, &child_path(path, 0));
    }
    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        self.child.event(event, cx, &child_path(path, 0))
    }
    fn grow(&self) -> f64 {
        self.child.grow_factor()
    }
}

//! Showing thumbnails: one, or many in a grid.

use gfx::palette::*;
use gfx::{Canvas, Image, Point, Rect, Size};
use ui::{Context, Element, Event, Path, Widget, pressable};

use crate::{Key, Shape, Thumb, Thumbnails};

/// The room around a tile in a [`gallery`], for its hover and chosen
/// marks.
const RING: f64 = 3.0;

fn child_path(path: &Path, index: usize) -> Path {
    let mut child = path.clone();
    child.push(index as u32);
    child
}

/// One thumbnail, or a placeholder while it is made.
struct Tile {
    image: Option<Image>,
    shape: Shape,
    size: f64,
    rect: Rect,
}

/// Thumbnail `key` from `thumbs`, `size` units wide and high (as `key`
/// was made for, or it is stretched); a whole picture's
/// ([`Shape::Whole`]) `size` on its longer side.
pub fn thumbnail<M: 'static>(thumbs: &Thumbnails, key: &Key, size: f64) -> Element<M> {
    let image = match thumbs.get(key) {
        Thumb::Ready(image) => Some(image),
        Thumb::Loading | Thumb::Failed => None,
    };
    Element::new(Tile {
        image,
        shape: key.shape,
        size,
        rect: Rect::ZERO,
    })
}

impl<M> Widget<M> for Tile {
    fn layout(&mut self, _cx: &mut Context<M>, _path: &Path, _max: Size) -> Size {
        // A whole picture takes its own shape, `size` on its longer side.
        let (width, height) = match &self.image {
            Some(image) if self.shape == Shape::Whole => {
                let size = image.size();
                let scale = self.size / size.width.max(size.height);
                (size.width * scale, size.height * scale)
            }
            _ => (self.size, self.size),
        };
        self.rect = Rect::new(0.0, 0.0, width, height);
        self.rect.size()
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
    }

    fn paint(&mut self, canvas: &mut Canvas, _cx: &mut Context<M>, _path: &Path) {
        match &self.image {
            Some(image) => canvas.image_in(image, self.rect),
            None => canvas.fill_rounded(self.rect, self.shape.radius(self.size), SURFACE_HOVER),
        }
    }
}

/// Thumbnail `key` from `thumbs`, `size` units wide and high, once it is
/// made; `otherwise` (an icon, say) until then, or if it cannot be.
pub fn thumbnail_or<M: 'static>(
    thumbs: &Thumbnails,
    key: &Key,
    size: f64,
    otherwise: Element<M>,
) -> Element<M> {
    match thumbs.get(key) {
        Thumb::Ready(image) => Element::new(Tile {
            image: Some(image),
            shape: key.shape,
            size,
            rect: Rect::ZERO,
        }),
        Thumb::Loading | Thumb::Failed => otherwise,
    }
}

/// Tiles `tile` units wide and high in rows, as many to a row as there is
/// room for, `gap` apart.
pub fn grid<M: 'static>(tile: f64, gap: f64, children: Vec<Element<M>>) -> Element<M> {
    Element::new(Grid {
        tile,
        gap,
        children,
        offsets: Vec::new(),
    })
}

struct Grid<M> {
    tile: f64,
    gap: f64,
    children: Vec<Element<M>>,
    offsets: Vec<Point>,
}

impl<M: 'static> Widget<M> for Grid<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let step = self.tile + self.gap;
        let width = if max.width.is_finite() {
            max.width
        } else {
            4.0 * step - self.gap
        };
        let columns = (((width + self.gap) / step).floor() as usize).max(1);
        self.offsets.clear();
        for (index, child) in self.children.iter_mut().enumerate() {
            child.layout(
                cx,
                &child_path(path, index),
                Size::new(self.tile, self.tile),
            );
            let (column, row) = (index % columns, index / columns);
            self.offsets
                .push(Point::new(column as f64 * step, row as f64 * step));
        }
        let rows = self.children.len().div_ceil(columns);
        let used = columns.min(self.children.len()) as f64 * step - self.gap;
        Size::new(
            used.max(0.0).min(width),
            (rows as f64 * step - self.gap).max(0.0),
        )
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
            let took = child.event(event, cx, &child_path(path, index));
            if took && !matches!(event, Event::PointerMove(_) | Event::PointerLeave) {
                return true;
            }
            taken |= took;
        }
        taken
    }
}

/// Pictures in a grid, each pressable: see [`gallery`].
pub struct Gallery<'a, M> {
    thumbs: &'a Thumbnails,
    keys: Vec<Key>,
    tile: f64,
    gap: f64,
    selected: Option<usize>,
    on_press: Option<Box<dyn Fn(usize) -> M + 'a>>,
}

/// The thumbnails `keys` from `thumbs` in a grid, tiles `tile` units
/// wide (the keys made for that less a little room around them: see
/// [`Gallery::inner`]).
pub fn gallery<M: Clone + 'static>(
    thumbs: &Thumbnails,
    keys: Vec<Key>,
    tile: f64,
) -> Gallery<'_, M> {
    Gallery {
        thumbs,
        keys,
        tile,
        gap: SPACE_1,
        selected: None,
        on_press: None,
    }
}

impl<'a, M: Clone + 'static> Gallery<'a, M> {
    /// The size the thumbnails in tiles `tile` wide are drawn at: what
    /// their keys are to be made for.
    pub fn inner(tile: f64) -> f64 {
        (tile - 2.0 * RING).max(1.0)
    }

    /// Pressing the `n`th sends `message(n)`.
    pub fn on_press(mut self, message: impl Fn(usize) -> M + 'a) -> Self {
        self.on_press = Some(Box::new(message));
        self
    }

    /// The `n`th is shown as the one chosen.
    pub fn selected(mut self, n: Option<usize>) -> Self {
        self.selected = n;
        self
    }

    pub fn gap(mut self, gap: f64) -> Self {
        self.gap = gap;
        self
    }

    pub fn el(self) -> Element<M> {
        let inner = Self::inner(self.tile);
        // Asked for from the last: the first, at the top, are made first.
        let mut tiles: Vec<Element<M>> = self
            .keys
            .iter()
            .enumerate()
            .rev()
            .map(|(n, key)| {
                let message = self.on_press.as_ref().map(|f| f(n));
                pressable(thumbnail(self.thumbs, key, inner).padding(RING), message)
                    .radius(key.shape.radius(inner) + RING)
                    .selected(self.selected == Some(n))
                    .el()
            })
            .collect();
        tiles.reverse();
        grid(self.tile, self.gap, tiles)
    }
}

//! Drawing the page, and the pointer on it.

use std::cell::RefCell;
use std::rc::Rc;

use gfx::palette::*;
use ui::*;

use crate::viewer::Viewer;

pub struct PageView<M> {
    viewer: Rc<RefCell<Viewer>>,
    /// Sent after the viewer changed, so the rest of the window follows.
    changed: M,
    rect: Rect,
}

impl<M> PageView<M> {
    pub fn new(viewer: Rc<RefCell<Viewer>>, changed: M) -> Self {
        PageView {
            viewer,
            changed,
            rect: Rect::ZERO,
        }
    }
}

impl<M: Clone + 'static> Widget<M> for PageView<M> {
    fn layout(&mut self, _cx: &mut Context<M>, _path: &Path, max: Size) -> Size {
        let width = if max.width.is_finite() {
            max.width
        } else {
            640.0
        };
        let height = if max.height.is_finite() {
            max.height
        } else {
            480.0
        };
        self.rect = Rect::new(0.0, 0.0, width, height);
        Size::new(width, height)
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
    }

    fn grow(&self) -> f64 {
        1.0
    }

    fn paint(&mut self, canvas: &mut Canvas, _cx: &mut Context<M>, _path: &Path) {
        let mut viewer = self.viewer.borrow_mut();
        viewer.want(self.rect, canvas.scale());
        canvas.fill_rect(self.rect, BACKGROUND);
        if viewer.error.is_some() || viewer.count() == 0 {
            return;
        }
        canvas.push_clip(self.rect);
        let page = viewer.page_rect();
        canvas.shadow(page, 0.0, 12.0, Color::rgba(0, 0, 0, 120));
        match &viewer.drawn {
            Some(drawn) if drawn.page == viewer.page => canvas.image_in(&drawn.image, page),
            _ => canvas.fill_rect(page, Color::WHITE),
        }
        canvas.pop_clip();
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, _path: &Path) -> bool {
        let mut viewer = self.viewer.borrow_mut();
        match event {
            Event::Scroll(at, by) if self.rect.contains(*at) => viewer.scroll(*by),
            Event::PointerDown(at) if self.rect.contains(*at) => viewer.drag = Some(*at),
            Event::PointerMove(at) => {
                let Some(from) = viewer.drag else {
                    return false;
                };
                viewer.scrolled.x -= at.x - from.x;
                viewer.scrolled.y -= at.y - from.y;
                viewer.clamp();
                viewer.drag = Some(*at);
            }
            Event::PointerUp(_) if viewer.drag.is_some() => viewer.drag = None,
            _ => return false,
        }
        cx.messages.push(self.changed.clone());
        cx.repaint = true;
        true
    }
}

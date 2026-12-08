//! Messages (toasts): the result of an action that left the view, with
//! at most one action, usually Undo (`docs/behaviour.md`, "Feedback and
//! messages"). One at a time; a new one replaces the last. It goes after
//! [`SHOWN_FOR`], but not while the pointer is on it.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gfx::palette::*;

use crate::widget::{child_path, *};
use crate::{Context, Event, Path, Point, Size, TextStyle};

/// How long a message stays when nothing holds it.
pub const SHOWN_FOR: Duration = Duration::from_secs(8);

/// The message a program shows now, if any.
pub struct Toasts<M> {
    current: Option<Toast<M>>,
}

struct Toast<M> {
    text: String,
    action: Option<(String, M)>,
    /// Since when it counts down: from when it appeared, or from when
    /// the pointer last left it.
    since: Instant,
    /// The pointer is on it; the widget says so.
    held: Rc<Cell<bool>>,
}

impl<M> Default for Toasts<M> {
    fn default() -> Self {
        Self { current: None }
    }
}

impl<M: Clone + 'static> Toasts<M> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Shows `text`, in place of any message before it.
    pub fn show(&mut self, text: impl Into<String>) {
        self.set(text.into(), None);
    }

    /// Shows `text` with one action: a verb, as "Undo", and what it sends.
    pub fn show_with(&mut self, text: impl Into<String>, action: impl Into<String>, message: M) {
        self.set(text.into(), Some((action.into(), message)));
    }

    fn set(&mut self, text: String, action: Option<(String, M)>) {
        self.current = Some(Toast {
            text,
            action,
            since: Instant::now(),
            held: Rc::new(Cell::new(false)),
        });
    }

    /// Takes the message away: its action was used, or what it was about
    /// is gone.
    pub fn clear(&mut self) {
        self.current = None;
    }

    /// The text shown, if any.
    pub fn text(&self) -> Option<&str> {
        self.current.as_ref().map(|toast| toast.text.as_str())
    }

    /// Lets the message go when its time is up; call it from
    /// [`App::tick`](crate::App::tick). Returns whether it went.
    pub fn tick(&mut self) -> bool {
        self.tick_at(Instant::now())
    }

    fn tick_at(&mut self, now: Instant) -> bool {
        let Some(toast) = &mut self.current else {
            return false;
        };
        if toast.held.get() {
            toast.since = now;
            return false;
        }
        if now.saturating_duration_since(toast.since) >= SHOWN_FOR {
            self.current = None;
            return true;
        }
        false
    }

    /// `content` with the message, if there is one, over its bottom.
    pub fn over(&self, content: Element<M>) -> Element<M> {
        let Some(toast) = &self.current else {
            return content;
        };
        let mut parts = vec![
            text_line(toast.text.clone(), TextStyle::sans(BODY), TEXT)
                .padding_xy(SPACE_1, 0.0)
                .align(0.0, 0.5),
        ];
        if let Some((label, message)) = &toast.action {
            parts.push(
                button(label.clone(), Some(message.clone()))
                    .kind(ButtonKind::Subtle)
                    .el(),
            );
        }
        let card = row(SPACE_3, parts)
            .el()
            .padding_xy(SPACE_3, SPACE_2)
            .background(ZINC[8])
            .radius(RADIUS_WINDOW)
            .border(ZINC[7])
            .shadow(16.0)
            .el();
        let held = Element::new(Hold {
            child: card,
            held: toast.held.clone(),
            rect: crate::Rect::ZERO,
        });
        stack(vec![content, held.padding(SPACE_4).align(0.5, 1.0)])
    }
}

/// Says whether the pointer is on `child`.
struct Hold<M> {
    child: Element<M>,
    held: Rc<Cell<bool>>,
    rect: crate::Rect,
}

impl<M: 'static> Widget<M> for Hold<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let size = self.child.layout(cx, &child_path(path, 0), max);
        self.rect = crate::Rect::from_origin_size(Point::ORIGIN, size);
        size
    }

    fn place(&mut self, origin: Point) {
        self.rect = crate::Rect::from_origin_size(origin, self.rect.size());
        self.child.place(origin);
    }

    fn paint(&mut self, canvas: &mut crate::Canvas, cx: &mut Context<M>, path: &Path) {
        self.child.paint(canvas, cx, &child_path(path, 0));
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        match event {
            Event::PointerMove(at) => self.held.set(self.rect.contains(*at)),
            Event::PointerLeave => self.held.set(false),
            _ => {}
        }
        let took = self.child.event(event, cx, &child_path(path, 0));
        // A press on the message is its own, not the view's under it.
        took || matches!(event, Event::PointerDown(at) | Event::PointerUp(at) if self.rect.contains(*at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_goes_in_time_unless_held() {
        let mut toasts: Toasts<()> = Toasts::new();
        toasts.show_with("Moved 3 files to the bin", "Undo", ());
        let start = toasts.current.as_ref().unwrap().since;
        assert!(!toasts.tick_at(start + Duration::from_secs(7)));
        // Held: it stays, and counts again from when it is let go.
        toasts.current.as_ref().unwrap().held.set(true);
        assert!(!toasts.tick_at(start + Duration::from_secs(20)));
        toasts.current.as_ref().unwrap().held.set(false);
        assert!(!toasts.tick_at(start + Duration::from_secs(27)));
        assert!(toasts.tick_at(start + Duration::from_secs(28)));
        assert_eq!(toasts.text(), None);
    }
}

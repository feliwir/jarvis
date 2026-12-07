//! The programs menu: opened from the top bar's Jarvis button or by
//! tapping the logo (Super) key, it lists the installed programs the
//! desktop opens (`appinfo`) and opens the one chosen.
//!
//! Typing filters the list (`appinfo::search`); the arrow keys, Page Up
//! and Down, Home and End choose; Enter or a click opens; Escape or a
//! click elsewhere closes it. While it is open it has the keyboard.

use appinfo::App;
use gfx::palette::*;
use gfx::{Canvas, Color, Fonts, Point, Rect, TextStyle};
use ui::Key;
use ui::keys::Modifiers;

/// The panel's width.
const WIDTH: f64 = 400.0;
/// Room inside the panel's edge.
const PAD: f64 = SPACE_2;
/// The search field's height.
const FIELD: f64 = 40.0;
/// A program's row.
const ROW: f64 = 52.0;
/// Most rows shown at once (fewer on a small screen).
const ROWS: usize = 8;
/// The square with the program's initial.
const BADGE: f64 = 32.0;
/// Most characters a search may have.
const LONGEST: usize = 64;

/// What a key or click asks of the desktop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The menu changed (or not): draw it again.
    Stay,
    Close,
    /// Open the program with this id, and close the menu.
    Open(String),
}

#[derive(Default)]
pub struct Menu {
    pub open: bool,
    /// The installed programs, read when it opened.
    apps: Vec<App>,
    query: String,
    /// What fits the query, best first: indices into `apps`.
    found: Vec<usize>,
    /// Index into `found`.
    selected: usize,
    /// The first of `found` shown.
    first: usize,
    /// How wide the screen is, in units, if the desktop said: the panel
    /// is no wider.
    pub screen_width: f64,
}

impl Menu {
    /// Opens it with the programs installed now, nothing typed.
    pub fn show(&mut self) {
        self.show_apps(appinfo::installed());
    }

    fn show_apps(&mut self, apps: Vec<App>) {
        self.apps = apps;
        self.query.clear();
        self.open = true;
        self.refresh();
    }

    pub fn hide(&mut self) {
        self.open = false;
        self.apps.clear();
        self.found.clear();
    }

    /// Filters again after the query changed; the best match is chosen.
    fn refresh(&mut self) {
        let found = appinfo::search(&self.apps, &self.query);
        self.found = found
            .iter()
            .filter_map(|app| self.apps.iter().position(|a| a.id == app.id))
            .collect();
        self.selected = 0;
        self.first = 0;
    }

    /// Rows shown: all that were found, at most what fits on a screen
    /// `height` tall, and one for "nothing found".
    fn rows(&self, height: f64) -> usize {
        let room = height - crate::BAR - 2.0 * SPACE_2 - FIELD - 3.0 * PAD;
        let fit = ((room / ROW).floor().max(1.0) as usize).min(ROWS);
        self.found.len().clamp(1, fit)
    }

    /// The panel, below the bar's left end, on a screen `height` tall:
    /// no wider than the screen.
    pub fn rect(&self, height: f64) -> Rect {
        let top = crate::BAR + SPACE_1;
        let rows = self.rows(height) as f64;
        Rect::new(
            SPACE_2,
            top,
            SPACE_2
                + if self.screen_width > 0.0 {
                    WIDTH.min(self.screen_width - 2.0 * SPACE_2)
                } else {
                    WIDTH
                },
            top + PAD + FIELD + PAD + rows * ROW + PAD,
        )
    }

    /// What drawing it touches: the panel with its shadow.
    pub fn area(&self, height: f64) -> Rect {
        self.rect(height).inflate(48.0, 48.0)
    }

    fn field(&self, height: f64) -> Rect {
        let panel = self.rect(height);
        Rect::new(
            panel.x0 + PAD,
            panel.y0 + PAD,
            panel.x1 - PAD,
            panel.y0 + PAD + FIELD,
        )
    }

    /// The `index`-th row shown.
    fn row(&self, height: f64, index: usize) -> Rect {
        let panel = self.rect(height);
        let top = panel.y0 + PAD + FIELD + PAD + index as f64 * ROW;
        Rect::new(panel.x0 + PAD, top, panel.x1 - PAD, top + ROW)
    }

    /// The program under `at`, as an index into `found`.
    fn found_at(&self, height: f64, at: Point) -> Option<usize> {
        (0..self.rows(height))
            .find(|&index| self.row(height, index).contains(at))
            .map(|index| self.first + index)
            .filter(|&index| index < self.found.len())
    }

    /// The pointer moved to `at`: the program under it is chosen. Returns
    /// whether that changed.
    pub fn hover(&mut self, height: f64, at: Point) -> bool {
        match self.found_at(height, at) {
            Some(index) if index != self.selected => {
                self.selected = index;
                true
            }
            _ => false,
        }
    }

    /// A click at `at`, in the panel or not.
    pub fn click(&mut self, height: f64, at: Point) -> Outcome {
        if !self.rect(height).contains(at) {
            return Outcome::Close;
        }
        match self.found_at(height, at) {
            Some(index) => {
                self.selected = index;
                self.chosen()
            }
            None => Outcome::Stay,
        }
    }

    /// The wheel turned `steps` notches (positive down).
    pub fn scroll(&mut self, height: f64, steps: i32) {
        let rows = self.rows(height);
        let last_first = self.found.len().saturating_sub(rows);
        self.first = (self.first as i64 + steps as i64).clamp(0, last_first as i64) as usize;
        self.selected = self.selected.clamp(self.first, self.first + rows - 1);
        self.selected = self.selected.min(self.found.len().saturating_sub(1));
    }

    /// Moves the choice by `by` rows and keeps it in view.
    fn choose(&mut self, height: f64, by: i64) {
        if self.found.is_empty() {
            return;
        }
        let last = self.found.len() as i64 - 1;
        self.selected = (self.selected as i64 + by).clamp(0, last) as usize;
        let rows = self.rows(height);
        if self.selected < self.first {
            self.first = self.selected;
        } else if self.selected >= self.first + rows {
            self.first = self.selected + 1 - rows;
        }
    }

    fn chosen(&self) -> Outcome {
        match self.found.get(self.selected) {
            Some(&index) => Outcome::Open(self.apps[index].id.clone()),
            None => Outcome::Stay,
        }
    }

    /// A key went down (`code`: Linux's `KEY_*`).
    pub fn key(&mut self, height: f64, code: u32, modifiers: Modifiers) -> Outcome {
        let page = self.rows(height) as i64;
        match ui::keys::key(code) {
            Some(Key::Escape) => return Outcome::Close,
            Some(Key::Enter) => return self.chosen(),
            Some(Key::Up) => self.choose(height, -1),
            Some(Key::Down | Key::Tab) => self.choose(height, 1),
            Some(Key::PageUp) => self.choose(height, -page),
            Some(Key::PageDown) => self.choose(height, page),
            Some(Key::Home) => self.choose(height, i64::MIN / 2),
            Some(Key::End) => self.choose(height, i64::MAX / 2),
            Some(Key::Backspace) => {
                if modifiers.control {
                    self.query.clear();
                } else {
                    self.query.pop();
                }
                self.refresh();
            }
            _ => {
                if let Some(c) = ui::keys::text(code, modifiers)
                    && self.query.chars().count() < LONGEST
                    && !(c == ' ' && self.query.is_empty())
                {
                    self.query.push(c);
                    self.refresh();
                }
            }
        }
        Outcome::Stay
    }

    /// Draws it on a screen `height` tall.
    pub fn draw(&self, canvas: &mut Canvas, fonts: &mut Fonts, height: f64) {
        let panel = self.rect(height);
        canvas.shadow(
            panel + gfx::Vec2::new(0.0, 12.0),
            RADIUS_PANEL,
            48.0,
            Color::BLACK.alpha(0.6),
        );
        canvas.fill_rounded(panel, RADIUS_PANEL, SURFACE);
        canvas.stroke_rounded(panel, RADIUS_PANEL, 1.0, BORDER);

        // The search field: what was typed and the caret, or a hint.
        let field = self.field(height);
        canvas.fill_rounded(field, RADIUS_SMALL, BACKGROUND);
        canvas.stroke_rounded(field, RADIUS_SMALL, 1.0, ACCENT);
        let style = TextStyle::sans(BODY);
        let at =
            |size: gfx::Size| Point::new(field.x0 + SPACE_3, field.center().y - size.height / 2.0);
        if self.query.is_empty() {
            let hint = fonts.layout("Type to search programs", &style, None);
            let start = at(hint.size());
            caret(canvas, start.x, field);
            canvas.text(&hint, start + gfx::Vec2::new(4.0, 0.0), TEXT_MUTED);
        } else {
            let typed = fonts.layout(&self.query, &style, None);
            let start = at(typed.size());
            canvas.push_clip(field);
            canvas.text(&typed, start, TEXT);
            canvas.pop_clip();
            caret(
                canvas,
                (start.x + typed.size().width + 1.0).min(field.x1 - SPACE_2),
                field,
            );
        }

        if self.found.is_empty() {
            let row = self.row(height, 0);
            let none = if self.apps.iter().any(App::opens) {
                "No program fits what you typed"
            } else {
                "No programs are installed"
            };
            let text = fonts.layout(none, &style, None);
            canvas.text(
                &text,
                Point::new(row.x0 + SPACE_3, row.center().y - text.size().height / 2.0),
                TEXT_MUTED,
            );
            return;
        }
        let name_style = TextStyle::sans(BODY).semibold();
        let detail_style = TextStyle::sans(LABEL);
        for index in 0..self.rows(height) {
            let Some(&app) = self.found.get(self.first + index) else {
                break;
            };
            let app = &self.apps[app];
            let row = self.row(height, index);
            if self.first + index == self.selected {
                canvas.fill_rounded(row, RADIUS_SMALL, SURFACE_HOVER);
            }
            // A badge with the initial, in a colour of its own.
            let badge = Rect::from_origin_size(
                Point::new(row.x0 + SPACE_2, row.center().y - BADGE / 2.0),
                (BADGE, BADGE),
            );
            canvas.fill_rounded(badge, RADIUS_SMALL, badge_color(&app.id));
            let initial: String = app.name.chars().take(1).collect::<String>().to_uppercase();
            let letter = fonts.layout(&initial, &name_style, None);
            let size = letter.size();
            canvas.text(
                &letter,
                Point::new(
                    badge.center().x - size.width / 2.0,
                    badge.center().y - size.height / 2.0,
                ),
                Color::WHITE,
            );
            // The name, and the description below it, cut at the row's end.
            let left = badge.x1 + SPACE_3;
            let text_area = Rect::new(left, row.y0, row.x1 - SPACE_2, row.y1);
            let name = fonts.layout(&app.name, &name_style, None);
            let detail = if app.description.is_empty() {
                if app.terminal { "In a terminal" } else { "" }.to_string()
            } else {
                app.description.clone()
            };
            let detail = fitted(fonts, &detail, &detail_style, text_area.width());
            let lines = name.size().height + 2.0 + detail.size().height;
            let top = row.center().y - lines / 2.0;
            canvas.push_clip(text_area);
            canvas.text(&name, Point::new(left, top), TEXT);
            canvas.text(
                &detail,
                Point::new(left, top + name.size().height + 2.0),
                TEXT_MUTED,
            );
            canvas.pop_clip();
        }
        // More below or above: a thin bar along the right edge.
        let rows = self.rows(height);
        if self.found.len() > rows {
            let list = Rect::new(
                panel.x1 - 5.0,
                self.row(height, 0).y0,
                panel.x1 - 3.0,
                self.row(height, rows - 1).y1,
            );
            let share = rows as f64 / self.found.len() as f64;
            let start = self.first as f64 / self.found.len() as f64;
            let thumb = Rect::new(
                list.x0,
                list.y0 + start * list.height(),
                list.x1,
                list.y0 + (start + share) * list.height(),
            );
            canvas.fill_rounded(thumb, 1.0, ZINC[6]);
        }
    }
}

/// `text` laid out in one line at most `width` wide: cut at a word, or
/// else a character, with an ellipsis when it is longer.
fn fitted(fonts: &mut Fonts, text: &str, style: &TextStyle, width: f64) -> gfx::Text {
    let whole = fonts.layout(text, style, None);
    if whole.size().width <= width {
        return whole;
    }
    let chars: Vec<char> = text.chars().collect();
    // From a guess by the share that fits, shorter until it fits.
    let mut keep = ((chars.len() as f64 * width / whole.size().width) as usize).min(chars.len());
    loop {
        let mut end = keep;
        // At the end of a word when one ends nearby.
        if let Some(space) = chars[..end].iter().rposition(|c| *c == ' ')
            && end - space < 12
        {
            end = space;
        }
        let cut: String = chars[..end].iter().collect();
        let laid = fonts.layout(
            &format!("{}…", cut.trim_end_matches([' ', ',', ':'])),
            style,
            None,
        );
        if laid.size().width <= width || end == 0 {
            return laid;
        }
        keep = end.saturating_sub(1);
    }
}

/// The text caret at `x` in `field`.
fn caret(canvas: &mut Canvas, x: f64, field: Rect) {
    let middle = field.center().y;
    canvas.line(
        Point::new(x, middle - 9.0),
        Point::new(x, middle + 9.0),
        1.5,
        ACCENT,
    );
}

/// A program's colour, the same each time: from its id.
fn badge_color(id: &str) -> Color {
    let ramps = [BLUE, VIOLET, GREEN, AMBER, RED];
    let hash = id
        .bytes()
        .fold(5381u32, |hash, byte| hash.wrapping_mul(33) ^ byte as u32);
    ramps[hash as usize % ramps.len()][6]
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEIGHT: f64 = 800.0;

    fn app(id: &str, name: &str) -> App {
        App {
            id: id.into(),
            name: name.into(),
            exec: id.into(),
            window: true,
            ..App::default()
        }
    }

    fn menu(names: &[(&str, &str)]) -> Menu {
        let mut menu = Menu::default();
        menu.show_apps(names.iter().map(|(id, name)| app(id, name)).collect());
        menu
    }

    /// Types `text` as keys (lower case letters, digits and spaces).
    fn type_text(menu: &mut Menu, text: &str) {
        for c in text.chars() {
            let code = (1..128)
                .find(|&code| ui::keys::text(code, Modifiers::default()) == Some(c))
                .unwrap_or_else(|| panic!("no key types {c:?}"));
            assert_eq!(menu.key(HEIGHT, code, Modifiers::default()), Outcome::Stay);
        }
    }

    const ENTER: u32 = 28;
    const ESCAPE: u32 = 1;
    const DOWN: u32 = 108;
    const UP: u32 = 103;
    const BACKSPACE: u32 = 14;
    const END: u32 = 107;

    #[test]
    fn typing_filters_and_enter_opens_the_best() {
        let mut menu = menu(&[
            ("terminal", "Terminal"),
            ("files", "Files"),
            ("calculator", "Calculator"),
        ]);
        assert_eq!(menu.found.len(), 3);
        // By name when nothing is typed.
        assert_eq!(
            menu.key(HEIGHT, ENTER, Modifiers::default()),
            Outcome::Open("calculator".into())
        );
        type_text(&mut menu, "fil");
        assert_eq!(menu.found.len(), 1);
        assert_eq!(
            menu.key(HEIGHT, ENTER, Modifiers::default()),
            Outcome::Open("files".into())
        );
        // Backspace widens it again; nothing fits: Enter does nothing.
        for _ in 0..3 {
            menu.key(HEIGHT, BACKSPACE, Modifiers::default());
        }
        assert_eq!(menu.found.len(), 3);
        type_text(&mut menu, "ffu");
        assert!(menu.found.is_empty());
        assert_eq!(menu.key(HEIGHT, ENTER, Modifiers::default()), Outcome::Stay);
        // Control-Backspace clears it; a leading space is not typed.
        let control = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        menu.key(HEIGHT, BACKSPACE, control);
        type_text(&mut menu, " ");
        assert_eq!(menu.query, "");
        assert_eq!(
            menu.key(HEIGHT, ESCAPE, Modifiers::default()),
            Outcome::Close
        );
    }

    #[test]
    fn arrows_choose_and_keep_the_choice_in_view() {
        let names: Vec<(String, String)> = (0..20)
            .map(|i| (format!("p{i:02}"), format!("Program {i:02}")))
            .collect();
        let names: Vec<(&str, &str)> = names
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        let mut menu = menu(&names);
        assert_eq!(menu.rows(HEIGHT), ROWS);
        menu.key(HEIGHT, UP, Modifiers::default());
        assert_eq!(menu.selected, 0);
        for _ in 0..9 {
            menu.key(HEIGHT, DOWN, Modifiers::default());
        }
        assert_eq!(menu.selected, 9);
        assert_eq!(menu.first, 9 + 1 - ROWS);
        menu.key(HEIGHT, END, Modifiers::default());
        assert_eq!(menu.selected, 19);
        assert_eq!(menu.first, 20 - ROWS);
        assert_eq!(
            menu.key(HEIGHT, ENTER, Modifiers::default()),
            Outcome::Open("p19".into())
        );
        // The wheel moves the view, and the choice stays in it.
        menu.scroll(HEIGHT, -100);
        assert_eq!(menu.first, 0);
        assert!(menu.selected < ROWS);
        // A small screen shows fewer rows.
        assert!(menu.rows(300.0) < ROWS);
        assert!(menu.rect(300.0).y1 <= 300.0);
    }

    #[test]
    fn the_pointer_chooses_and_clicks_open() {
        let mut menu = menu(&[("terminal", "Terminal"), ("files", "Files")]);
        let second = menu.row(HEIGHT, 1).center();
        assert!(menu.hover(HEIGHT, second));
        assert!(!menu.hover(HEIGHT, second));
        assert_eq!(menu.click(HEIGHT, second), Outcome::Open("terminal".into()));
        // The search field does nothing; outside closes.
        let field = menu.field(HEIGHT).center();
        assert_eq!(menu.click(HEIGHT, field), Outcome::Stay);
        let outside = Point::new(menu.rect(HEIGHT).x1 + 10.0, 400.0);
        assert_eq!(menu.click(HEIGHT, outside), Outcome::Close);
        // Below the last row, inside the panel: nothing.
        type_text(&mut menu, "ter");
        let past = menu.row(HEIGHT, 0).center() + gfx::Vec2::new(0.0, ROW);
        assert!(menu.found_at(HEIGHT, past).is_none());
    }

    #[test]
    fn badges_keep_their_colour() {
        assert_eq!(badge_color("files"), badge_color("files"));
    }
}

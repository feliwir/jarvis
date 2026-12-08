//! Drawing the editor, and handing it the keys and the pointer.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gfx::palette::*;
use ui::*;

use crate::editor::{Drag, Editor, Mode};
use crate::layout::{Kind, Row};

/// Text is in this font: every character is a cell wide.
pub const STYLE: TextStyle = TextStyle::mono(BODY);
/// Room around the text.
const PADDING: f64 = SPACE_2;
/// The scroll bar's width.
const BAR: f64 = 10.0;
/// The selection's colour.
fn selected() -> Color {
    ACCENT.alpha(0.35)
}

/// Laid-out runs of text, by their text and colour: rows that scroll keep
/// theirs. Entries not drawn in a frame are dropped after it.
#[derive(Default)]
pub struct TextCache {
    entries: HashMap<(String, u32), (gfx::Text, bool)>,
    /// A cell's width and height, once measured.
    pub cell: (f64, f64),
}

impl TextCache {
    fn get(&mut self, fonts: &mut Fonts, text: &str, color: Color) -> &gfx::Text {
        let key = (
            text.to_string(),
            u32::from_be_bytes([color.r, color.g, color.b, color.a]),
        );
        let entry = self
            .entries
            .entry(key)
            .or_insert_with(|| (fonts.layout(text, &STYLE, None), false));
        entry.1 = true;
        &entry.0
    }

    fn sweep(&mut self) {
        self.entries.retain(|_, (_, used)| std::mem::take(used));
    }
}

/// The digits an offset is shown with, as hex, for a text of `len`.
pub fn offset_digits(len: u64) -> usize {
    let digits = (64 - len.max(1).leading_zeros()).div_ceil(4) as usize;
    digits.max(8)
}

/// The columns a hex row of `width` bytes takes: its offset, the bytes'
/// digits (a gap after every eight), and their characters.
fn hex_columns(digits: usize, width: usize) -> usize {
    digits + 2 + width * 3 + width.div_ceil(8) + 1 + width
}

/// Where byte `index` of a hex row starts, in columns.
fn hex_column(digits: usize, index: usize) -> usize {
    digits + 2 + index * 3 + index / 8
}

/// Where byte `index`'s character is, in columns.
fn char_column(digits: usize, width: usize, index: usize) -> usize {
    digits + 2 + width * 3 + width.div_ceil(8) + 1 + index
}

/// The editor as a widget: fills the room it is given.
pub struct EditorView<M> {
    editor: Rc<RefCell<Editor>>,
    cache: Rc<RefCell<TextCache>>,
    /// Sent after the editor changed, so the rest of the window follows.
    changed: M,
    rect: Rect,
}

impl<M> EditorView<M> {
    pub fn new(editor: Rc<RefCell<Editor>>, cache: Rc<RefCell<TextCache>>, changed: M) -> Self {
        Self {
            editor,
            cache,
            changed,
            rect: Rect::ZERO,
        }
    }

    /// Where text goes.
    fn text_rect(&self) -> Rect {
        Rect::new(
            self.rect.x0 + PADDING,
            self.rect.y0 + PADDING,
            self.rect.x1 - PADDING - BAR,
            self.rect.y1 - PADDING,
        )
    }

    fn bar_rect(&self) -> Rect {
        Rect::new(
            self.rect.x1 - BAR - 2.0,
            self.rect.y0 + 2.0,
            self.rect.x1 - 2.0,
            self.rect.y1 - 2.0,
        )
    }

    /// The offset at `point` (and whether on a byte's second digit, as
    /// hex).
    fn hit(&self, editor: &Editor, point: Point) -> (u64, bool) {
        let (cell_width, cell_height) = self.cache.borrow().cell;
        let area = self.text_rect();
        let row = ((point.y - area.y0) / cell_height).floor().max(0.0) as usize;
        let column = ((point.x - area.x0) / cell_width).max(0.0);
        let len = editor.len();
        match editor.mode {
            Mode::Text => {
                let rows = editor.visible_rows();
                match rows.get(row).or(rows.last()) {
                    Some(r) if row < rows.len() => {
                        (r.offset_at(column.round() as usize, len), false)
                    }
                    // Below the text: its end.
                    _ => (len, false),
                }
            }
            Mode::Hex => {
                let width = editor.hex_width;
                let digits = offset_digits(len);
                let column = column.floor() as usize;
                let start = editor.top + (row * width) as u64;
                let chars = char_column(digits, width, 0);
                let (index, low) = if column >= chars {
                    ((column - chars).min(width - 1), false)
                } else {
                    let mut found = (0, false);
                    for index in 0..width {
                        let at = hex_column(digits, index);
                        if column >= at {
                            found = (index, column > at);
                        }
                    }
                    found
                };
                ((start + index as u64).min(len), low)
            }
        }
    }

    fn paint_text(&self, canvas: &mut Canvas, cx: &mut Context<M>, editor: &Editor, focused: bool) {
        let mut cache = self.cache.borrow_mut();
        let (cell_width, cell_height) = cache.cell;
        let area = self.text_rect();
        let len = editor.len();
        let selection = editor.selection();
        let in_selection = |offset: u64| selection.is_some_and(|(s, e)| s <= offset && offset < e);
        let rows: Vec<Row> = editor.visible_rows();
        for (index, row) in rows.iter().enumerate() {
            let y = area.y0 + index as f64 * cell_height;
            let x = |column: usize| area.x0 + column as f64 * cell_width;
            // The selection behind.
            for cell in &row.cells {
                if in_selection(cell.offset) {
                    let rect = Rect::new(
                        x(cell.column as usize),
                        y,
                        x((cell.column + cell.width) as usize),
                        y + cell_height,
                    );
                    canvas.fill_rect(rect, selected());
                }
            }
            if let Some(at) = row.line_break
                && in_selection(at)
            {
                let column = row.width();
                canvas.fill_rect(
                    Rect::new(x(column), y, x(column) + cell_width * 0.6, y + cell_height),
                    selected(),
                );
            }
            // Text in runs of ASCII of one colour; other characters each
            // at their cell, as the font's may be wider.
            let mut run: Option<(usize, String, Color)> = None;
            let mut draw = |run: Option<(usize, String, Color)>, cache: &mut TextCache| {
                if let Some((start, text, color)) = run {
                    let text = text.trim_end();
                    if !text.is_empty() {
                        let laid = cache.get(cx.fonts, text, color);
                        canvas.text(laid, Point::new(x(start), y), color);
                    }
                }
            };
            for cell in &row.cells {
                let color = match cell.kind {
                    Kind::Plain | Kind::Tab => TEXT,
                    Kind::Control => TEXT_MUTED,
                    Kind::Invalid => AMBER[4],
                };
                let ascii = cell.character.is_ascii();
                let continues = match &run {
                    Some((start, text, run_color)) => {
                        ascii
                            && cell.kind != Kind::Tab
                            && *run_color == color
                            && start + text.len() == cell.column as usize
                    }
                    None => false,
                };
                if continues {
                    if let Some((_, text, _)) = &mut run {
                        text.push(cell.character);
                    }
                    continue;
                }
                draw(run.take(), &mut cache);
                if cell.kind == Kind::Tab {
                    continue;
                }
                run = Some((cell.column as usize, cell.character.to_string(), color));
                if !ascii {
                    draw(run.take(), &mut cache);
                }
            }
            draw(run.take(), &mut cache);
            // The cursor: a bar before its character.
            if row.holds(editor.cursor, len) {
                let column = row.column_of(editor.cursor);
                let cx0 = x(column) - 1.0;
                let color = if focused { ACCENT } else { TEXT_MUTED };
                canvas.fill_rect(Rect::new(cx0, y, cx0 + 2.0, y + cell_height), color);
            }
        }
    }

    fn paint_hex(&self, canvas: &mut Canvas, cx: &mut Context<M>, editor: &Editor, focused: bool) {
        let mut cache = self.cache.borrow_mut();
        let (cell_width, cell_height) = cache.cell;
        let area = self.text_rect();
        let len = editor.len();
        let width = editor.hex_width;
        let digits = offset_digits(len);
        let selection = editor.selection();
        let in_selection = |offset: u64| selection.is_some_and(|(s, e)| s <= offset && offset < e);
        let x = |column: usize| area.x0 + column as f64 * cell_width;
        let bytes = editor.document.bytes(editor.top, width * editor.rows);
        for row in 0..editor.rows {
            let start = editor.top + (row * width) as u64;
            if start > len || (start == len && start > 0 && !len.is_multiple_of(width as u64)) {
                break;
            }
            let y = area.y0 + row as f64 * cell_height;
            let line = &bytes[(row * width).min(bytes.len())..((row + 1) * width).min(bytes.len())];
            let offset = format!("{start:0digits$x}");
            canvas.text(
                cache.get(cx.fonts, &offset, TEXT_MUTED),
                Point::new(x(0), y),
                TEXT_MUTED,
            );
            let mut hex = String::new();
            let mut text = String::new();
            for (index, byte) in line.iter().enumerate() {
                let at = start + index as u64;
                if in_selection(at) {
                    let h = hex_column(digits, index);
                    canvas.fill_rect(Rect::new(x(h), y, x(h + 2), y + cell_height), selected());
                    let c = char_column(digits, width, index);
                    canvas.fill_rect(Rect::new(x(c), y, x(c + 1), y + cell_height), selected());
                }
                while hex.len() < hex_column(digits, index) - hex_column(digits, 0) {
                    hex.push(' ');
                }
                hex.push_str(&format!("{byte:02x}"));
                text.push(if byte.is_ascii_graphic() || *byte == b' ' {
                    *byte as char
                } else {
                    '.'
                });
            }
            if !hex.is_empty() {
                canvas.text(
                    cache.get(cx.fonts, &hex, TEXT),
                    Point::new(x(hex_column(digits, 0)), y),
                    TEXT,
                );
                canvas.text(
                    cache.get(cx.fonts, &text, TEXT_MUTED),
                    Point::new(x(char_column(digits, width, 0)), y),
                    TEXT_MUTED,
                );
            }
            // The cursor: on the digit it types over, and under the
            // byte's character.
            let cursor = editor.cursor;
            if cursor >= start && cursor < start + width as u64 {
                let index = (cursor - start) as usize;
                let color = if focused { ACCENT } else { TEXT_MUTED };
                let digit = hex_column(digits, index) + editor.low_nibble as usize;
                if editor.overwrite && cursor < len {
                    canvas.stroke_rounded(
                        Rect::new(x(digit), y, x(digit + 1), y + cell_height).inset(-0.5),
                        0.0,
                        1.5,
                        color,
                    );
                } else {
                    canvas.fill_rect(
                        Rect::new(x(digit) - 1.0, y, x(digit) + 1.0, y + cell_height),
                        color,
                    );
                }
                let c = char_column(digits, width, index);
                canvas.fill_rect(
                    Rect::new(x(c), y + cell_height - 2.0, x(c + 1), y + cell_height),
                    color,
                );
            }
        }
    }

    /// The scroll bar's thumb: where it is and how long, as fractions.
    fn thumb(&self, editor: &Editor) -> (f64, f64) {
        let len = editor.len().max(1) as f64;
        let shown = match editor.mode {
            Mode::Hex => (editor.rows * editor.hex_width) as f64,
            Mode::Text => editor
                .visible_rows()
                .last()
                .map_or(0.0, |r| (r.end - editor.top) as f64),
        };
        let size = (shown / len).clamp(0.0, 1.0);
        (editor.top as f64 / len, size)
    }
}

impl<M: Clone + 'static> Widget<M> for EditorView<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let mut cache = self.cache.borrow_mut();
        if cache.cell.0 == 0.0 {
            let sample = cx.fonts.layout("MMMMMMMMMM", &STYLE, None).size();
            cache.cell = (sample.width / 10.0, sample.height);
        }
        let width = if max.width.is_finite() {
            max.width
        } else {
            720.0
        };
        let height = if max.height.is_finite() {
            max.height
        } else {
            480.0
        };
        self.rect = Rect::new(0.0, 0.0, width, height);
        let (cell_width, cell_height) = cache.cell;
        let area = self.text_rect();
        let columns = (area.width() / cell_width).floor().max(1.0) as usize;
        let rows = (area.height() / cell_height).floor().max(1.0) as usize;
        let mut editor = self.editor.borrow_mut();
        let digits = offset_digits(editor.len());
        let hex_width = [16, 8, 4]
            .into_iter()
            .find(|&w| hex_columns(digits, w) <= columns)
            .unwrap_or(1);
        editor.set_view(columns, rows, hex_width);
        // The text takes the keys.
        if cx.state.focus.is_none() {
            cx.state.focus = Some(path.clone());
        }
        Size::new(width, height)
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
    }

    fn grow(&self) -> f64 {
        1.0
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        let focused = cx.state.focus.as_ref() == Some(path);
        let editor = self.editor.borrow();
        canvas.fill_rect(self.rect, BACKGROUND);
        canvas.push_clip(self.rect);
        match editor.mode {
            Mode::Text => self.paint_text(canvas, cx, &editor, focused),
            Mode::Hex => self.paint_hex(canvas, cx, &editor, focused),
        }
        // The scroll bar.
        let bar = self.bar_rect();
        let (at, size) = self.thumb(&editor);
        if size < 1.0 {
            let length = (bar.height() * size).max(24.0).min(bar.height());
            let y = bar.y0
                + (bar.height() - length) * (at / (1.0 - size).max(f64::EPSILON)).clamp(0.0, 1.0);
            let color = if editor.drag == Drag::Bar {
                TEXT_MUTED
            } else {
                BORDER
            };
            canvas.fill_rounded(Rect::new(bar.x0, y, bar.x1, y + length), BAR / 2.0, color);
        }
        canvas.pop_clip();
        self.cache.borrow_mut().sweep();
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        let focused = cx.state.focus.as_ref() == Some(path);
        let mut editor = self.editor.borrow_mut();
        let bar_fraction = |editor: &Editor, rect: Rect, y: f64| {
            let (_, size) = self.thumb(editor);
            ((y - rect.y0) / rect.height() - size / 2.0) / (1.0 - size).max(f64::EPSILON)
        };
        match event {
            Event::PointerDown(at) if self.rect.contains(*at) => {
                cx.state.focus = Some(path.clone());
                if at.x >= self.bar_rect().x0 - 2.0 {
                    editor.drag = Drag::Bar;
                    let fraction = bar_fraction(&editor, self.bar_rect(), at.y);
                    editor.scroll_to(fraction);
                } else {
                    let (offset, low) = self.hit(&editor, *at);
                    editor.press(offset, low);
                }
            }
            Event::PointerMove(at) => match editor.drag {
                Drag::None => return false,
                Drag::Bar => {
                    let fraction = bar_fraction(&editor, self.bar_rect(), at.y);
                    editor.scroll_to(fraction);
                }
                Drag::Select => {
                    // Above or below: scroll as it goes.
                    let area = self.text_rect();
                    if at.y < area.y0 {
                        editor.scroll(-1);
                    } else if at.y > area.y1 {
                        editor.scroll(1);
                    }
                    let point = Point::new(at.x, at.y.clamp(area.y0, area.y1 - 1.0));
                    let (offset, _) = self.hit(&editor, point);
                    editor.drag_to(offset);
                }
            },
            Event::PointerUp(_) if editor.drag != Drag::None => editor.drag = Drag::None,
            Event::Scroll(at, pixels) if self.rect.contains(*at) => {
                let cell_height = self.cache.borrow().cell.1.max(1.0);
                editor.wheel += pixels / cell_height;
                let rows = editor.wheel.trunc();
                editor.wheel -= rows;
                if rows != 0.0 {
                    editor.scroll(rows as i64);
                }
            }
            Event::Text(text) if focused => editor.type_text(text),
            Event::Paste(text) if focused => editor.paste_text(text),
            Event::Key(key) if focused => editor.key(*key),
            Event::Chord {
                modifiers,
                character,
            } if focused && modifiers.control && !modifiers.alt => {
                match character.to_ascii_lowercase() {
                    'z' if modifiers.shift => editor.redo(),
                    'z' => editor.undo(),
                    'y' => editor.redo(),
                    'a' => editor.select_all(),
                    'c' => editor.copy(),
                    'x' => editor.cut(),
                    // The clipboard's text comes as a paste event.
                    'v' => ui::clipboard::paste(),
                    _ => return false,
                }
            }
            _ => return false,
        }
        cx.messages.push(self.changed.clone());
        cx.repaint = true;
        true
    }
}

/// Keys for the whole window, wherever the focus is: `handler` turns the
/// ones it wants into messages. It also keeps the editor's modifiers.
pub struct Shortcuts<M> {
    child: Element<M>,
    editor: Rc<RefCell<Editor>>,
    handler: Handler<M>,
}

/// Turns an event into a message, and whether to let the focus go.
type Handler<M> = Box<dyn Fn(&Event, &Editor) -> Option<(M, bool)>>;

/// Keys for the whole window around `child` (see [`Shortcuts`]):
/// `handler` answers a message, and whether the focus is let go (so that
/// a field that asks for it gets it).
pub fn shortcuts<M: 'static>(
    child: Element<M>,
    editor: Rc<RefCell<Editor>>,
    handler: impl Fn(&Event, &Editor) -> Option<(M, bool)> + 'static,
) -> Element<M> {
    Element::new(Shortcuts {
        child,
        editor,
        handler: Box::new(handler),
    })
}

impl<M: 'static> Widget<M> for Shortcuts<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let mut child = path.clone();
        child.push(0);
        self.child.layout(cx, &child, max)
    }

    fn place(&mut self, origin: Point) {
        self.child.place(origin);
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, path: &Path) {
        let mut child = path.clone();
        child.push(0);
        self.child.paint(canvas, cx, &child);
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        if let Event::KeyCode { code, pressed } = event {
            self.editor.borrow_mut().modifiers.update(*code, *pressed);
        }
        let answer = (self.handler)(event, &self.editor.borrow());
        if let Some((message, release)) = answer {
            if release {
                cx.state.focus = None;
            }
            cx.messages.push(message);
            cx.repaint = true;
            return true;
        }
        let mut child = path.clone();
        child.push(0);
        self.child.event(event, cx, &child)
    }

    fn grow(&self) -> f64 {
        self.child.grow_factor()
    }
}

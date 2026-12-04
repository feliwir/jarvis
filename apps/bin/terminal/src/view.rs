//! Drawing the grid, and handing keys and the wheel to the session.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color as AnsiColor, CursorShape, NamedColor};
use gfx::palette::*;
use ui::*;

use crate::session::{GridSize, Session};

/// How the terminal's text looks; its cells are this font's advance wide
/// and its line high.
pub const STYLE: TextStyle = TextStyle::mono(BODY);
/// Room around the grid.
const PADDING: f64 = SPACE_2;

/// The sixteen colours programs ask for by number: black, red, green,
/// yellow, blue, magenta, cyan and white, then their bright forms. Picked
/// to sit well on the desktop's dark background.
const ANSI: [u32; 16] = [
    0x27272a, 0xef4444, 0x22c55e, 0xeab308, 0x3b82f6, 0xa855f7, 0x06b6d4, 0xd4d4d8, //
    0x71717a, 0xf87171, 0x4ade80, 0xfacc15, 0x60a5fa, 0xc084fc, 0x22d3ee, 0xfafafa,
];

/// Colour number `index` as the terminal shows it now: as a program set
/// it (OSC 4, 10, 11), else as xterm's 256 colours and the named ones
/// beyond them are here.
pub fn color_at(colors: &Colors, index: usize) -> Color {
    if let Some(rgb) = colors[index] {
        return Color::rgba(rgb.r, rgb.g, rgb.b, 255);
    }
    let dim = |color: Color| {
        let scale = |c: u8| (c as f32 * 0.66) as u8;
        Color::rgba(scale(color.r), scale(color.g), scale(color.b), 255)
    };
    const FOREGROUND: usize = NamedColor::Foreground as usize;
    const BACKGROUND_INDEX: usize = NamedColor::Background as usize;
    const CURSOR: usize = NamedColor::Cursor as usize;
    const DIM_BLACK: usize = NamedColor::DimBlack as usize;
    const DIM_WHITE: usize = NamedColor::DimWhite as usize;
    const BRIGHT_FOREGROUND: usize = NamedColor::BrightForeground as usize;
    const DIM_FOREGROUND: usize = NamedColor::DimForeground as usize;
    match index {
        0..16 => Color::rgb(ANSI[index]),
        16..232 => {
            // The 6×6×6 cube.
            let level = |v: usize| if v == 0 { 0 } else { (55 + 40 * v) as u8 };
            let i = index - 16;
            Color::rgba(level(i / 36), level(i / 6 % 6), level(i % 6), 255)
        }
        232..256 => {
            let gray = (8 + 10 * (index - 232)) as u8;
            Color::rgba(gray, gray, gray, 255)
        }
        FOREGROUND | CURSOR => TEXT,
        BACKGROUND_INDEX => BACKGROUND,
        DIM_BLACK..=DIM_WHITE => dim(Color::rgb(ANSI[index - DIM_BLACK])),
        BRIGHT_FOREGROUND => Color::WHITE,
        DIM_FOREGROUND => dim(TEXT),
        _ => TEXT,
    }
}

/// A cell as it is drawn.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    character: char,
    fg: Color,
    bg: Color,
    /// Two cells wide (the next is its spacer).
    wide: bool,
    underline: bool,
    strikeout: bool,
}

/// A cell's colours, with its attributes applied.
fn look(colors: &Colors, cell: &alacritty_terminal::term::cell::Cell) -> Look {
    let flags = cell.flags;
    let bold = flags.contains(Flags::BOLD);
    let dimmed = flags.contains(Flags::DIM);
    let fg = match cell.fg {
        AnsiColor::Spec(rgb) => Color::rgba(rgb.r, rgb.g, rgb.b, 255),
        AnsiColor::Named(name) => {
            let index = name as usize;
            // No bold face is bundled: bold shows as the bright colour,
            // as many terminals do.
            let index = match index {
                0..8 if bold => index + 8,
                0..8 if dimmed => NamedColor::DimBlack as usize + index,
                _ if name == NamedColor::Foreground && bold => {
                    NamedColor::BrightForeground as usize
                }
                _ if name == NamedColor::Foreground && dimmed => NamedColor::DimForeground as usize,
                _ => index,
            };
            color_at(colors, index)
        }
        AnsiColor::Indexed(index) => {
            let index = index as usize;
            color_at(colors, if bold && index < 8 { index + 8 } else { index })
        }
    };
    let bg = match cell.bg {
        AnsiColor::Spec(rgb) => Color::rgba(rgb.r, rgb.g, rgb.b, 255),
        AnsiColor::Named(name) => color_at(colors, name as usize),
        AnsiColor::Indexed(index) => color_at(colors, index as usize),
    };
    let (fg, bg) = if flags.contains(Flags::INVERSE) {
        (bg, fg)
    } else {
        (fg, bg)
    };
    // A tab leaves `\t` in the cell it starts at (so that copying keeps
    // it); like other control characters, it shows as blank.
    let hidden = flags.contains(Flags::HIDDEN)
        || flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        || cell.c.is_control();
    Look {
        character: if hidden { ' ' } else { cell.c },
        fg,
        bg,
        wide: flags.contains(Flags::WIDE_CHAR),
        underline: flags.intersects(Flags::ALL_UNDERLINES),
        strikeout: flags.contains(Flags::STRIKEOUT),
    }
}

/// Laid-out runs of text, by their text and colour: rows that scroll keep
/// theirs. Entries not drawn in a frame are dropped after it.
#[derive(Default)]
pub struct TextCache {
    entries: HashMap<(String, u32), (gfx::Text, bool)>,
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

/// The terminal's grid as a widget: fills the room it is given, and
/// resizes the grid (and the pty) to it.
pub struct Grid {
    pub session: Rc<RefCell<Session>>,
    pub cache: Rc<RefCell<TextCache>>,
    rect: Rect,
}

impl Grid {
    pub fn new(session: Rc<RefCell<Session>>, cache: Rc<RefCell<TextCache>>) -> Self {
        Self {
            session,
            cache,
            rect: Rect::ZERO,
        }
    }
}

impl<M: 'static> Widget<M> for Grid {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let mut session = self.session.borrow_mut();
        if session.cell.0 == 0.0 {
            // DejaVu Sans Mono: every character in the grid is this wide.
            let sample = cx.fonts.layout("MMMMMMMMMM", &STYLE, None).size();
            session.cell = (sample.width / 10.0, sample.height);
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
        let (cell_width, cell_height) = session.cell;
        let size = GridSize {
            columns: (((width - 2.0 * PADDING) / cell_width).floor() as usize).max(2),
            rows: (((height - 2.0 * PADDING) / cell_height).floor() as usize).max(1),
        };
        session.resize(size);
        // The terminal takes the keys.
        if cx.state.focus.is_none() {
            cx.state.focus = Some(path.clone());
        }
        self.rect = Rect::new(0.0, 0.0, width, height);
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
        let session = self.session.borrow();
        let mut cache = self.cache.borrow_mut();
        let (cell_width, cell_height) = session.cell;
        let GridSize { rows, columns } = session.size;
        let colors = session.term.colors();
        let background = color_at(colors, NamedColor::Background as usize);
        canvas.fill_rect(self.rect, background);
        let blank = Look {
            character: ' ',
            fg: color_at(colors, NamedColor::Foreground as usize),
            bg: background,
            wide: false,
            underline: false,
            strikeout: false,
        };
        let mut grid = vec![vec![blank; columns]; rows];
        let content = session.term.renderable_content();
        let offset = content.display_offset as i32;
        for indexed in content.display_iter {
            let row = indexed.point.line.0 + offset;
            let column = indexed.point.column.0;
            if row < 0 || row as usize >= rows || column >= columns {
                continue;
            }
            grid[row as usize][column] = look(colors, indexed.cell);
        }
        let origin = Point::new(self.rect.x0 + PADDING, self.rect.y0 + PADDING);
        let at = |row: usize, column: usize| {
            Point::new(
                origin.x + column as f64 * cell_width,
                origin.y + row as f64 * cell_height,
            )
        };
        let cell_rect = |row: usize, column: usize, width: usize| {
            let corner = at(row, column);
            Rect::new(
                corner.x,
                corner.y,
                corner.x + width as f64 * cell_width,
                corner.y + cell_height,
            )
        };
        canvas.push_clip(self.rect);
        for (row, cells) in grid.iter().enumerate() {
            // Backgrounds, a stretch of one colour at a time.
            let mut column = 0;
            while column < columns {
                let bg = cells[column].bg;
                let start = column;
                while column < columns && cells[column].bg == bg {
                    column += 1;
                }
                if bg != background {
                    canvas.fill_rect(cell_rect(row, start, column - start), bg);
                }
            }
            // Text, in runs of one colour. DejaVu Sans Mono's ASCII is
            // exactly a cell wide, so a run lines up with the grid; other
            // characters may come from wider glyphs or be two cells wide,
            // so each is placed at its own cell.
            let mut run: Option<(usize, String, Color)> = None;
            let mut draw = |run: Option<(usize, String, Color)>, cache: &mut TextCache| {
                if let Some((start, text, color)) = run {
                    let text = text.trim_end();
                    if !text.is_empty() {
                        let laid = cache.get(cx.fonts, text, color);
                        canvas.text(laid, at(row, start), color);
                    }
                }
            };
            for (column, cell) in cells.iter().enumerate() {
                let ascii = cell.character.is_ascii() && !cell.wide;
                let continues = match &run {
                    Some((_, text, color)) => {
                        ascii && text.is_ascii() && (*color == cell.fg || cell.character == ' ')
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
                if cell.character != ' ' {
                    run = Some((column, cell.character.to_string(), cell.fg));
                }
                if !ascii {
                    draw(run.take(), &mut cache);
                }
            }
            draw(run.take(), &mut cache);
            // Underlines and strikeouts.
            for (column, cell) in cells.iter().enumerate() {
                let rect = cell_rect(row, column, 1);
                if cell.underline {
                    let y = rect.y1 - 2.0;
                    canvas.fill_rect(Rect::new(rect.x0, y, rect.x1, y + 1.0), cell.fg);
                }
                if cell.strikeout {
                    let y = rect.y0 + cell_height / 2.0;
                    canvas.fill_rect(Rect::new(rect.x0, y, rect.x1, y + 1.0), cell.fg);
                }
            }
        }
        // The cursor.
        let cursor = content.cursor;
        let row = cursor.point.line.0 + offset;
        let column = cursor.point.column.0;
        if row >= 0 && (row as usize) < rows && column < columns {
            let row = row as usize;
            let cell = grid[row][column];
            let rect = cell_rect(row, column, if cell.wide { 2 } else { 1 });
            let color = color_at(colors, NamedColor::Cursor as usize);
            let shape = if focused || cursor.shape == CursorShape::Hidden {
                cursor.shape
            } else {
                CursorShape::HollowBlock
            };
            match shape {
                CursorShape::Block => {
                    canvas.fill_rect(rect, color);
                    if cell.character != ' ' {
                        let mut buffer = [0; 4];
                        let text = cell.character.encode_utf8(&mut buffer);
                        let laid = cache.get(cx.fonts, text, cell.bg);
                        canvas.text(laid, rect.origin(), cell.bg);
                    }
                }
                CursorShape::Underline => {
                    canvas.fill_rect(Rect::new(rect.x0, rect.y1 - 2.0, rect.x1, rect.y1), color);
                }
                CursorShape::Beam => {
                    canvas.fill_rect(Rect::new(rect.x0, rect.y0, rect.x0 + 2.0, rect.y1), color);
                }
                CursorShape::HollowBlock => {
                    canvas.stroke_rounded(rect.inset(-0.5), 0.0, 1.0, color);
                }
                CursorShape::Hidden => {}
            }
        }
        canvas.pop_clip();
        cache.sweep();
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        let focused = cx.state.focus.as_ref() == Some(path);
        let mut session = self.session.borrow_mut();
        match event {
            Event::PointerDown(at) if self.rect.contains(*at) => {
                cx.state.focus = Some(path.clone());
                cx.repaint = true;
                true
            }
            Event::Scroll(at, pixels) if self.rect.contains(*at) => {
                session.scroll(*pixels);
                cx.repaint = true;
                true
            }
            Event::Text(text) if focused => {
                session.type_in(text.as_bytes());
                cx.repaint = true;
                true
            }
            Event::Key(key) if focused => {
                let application_cursor = session
                    .term
                    .mode()
                    .contains(alacritty_terminal::term::TermMode::APP_CURSOR);
                session.type_in(&crate::input::key(*key, application_cursor));
                cx.repaint = true;
                true
            }
            Event::Chord {
                modifiers,
                character,
            } if focused => {
                if modifiers.control && !modifiers.alt && !modifiers.logo && *character == 'c' {
                    session.interrupt();
                } else if let Some(bytes) = crate::input::chord(*modifiers, *character) {
                    session.type_in(&bytes);
                } else {
                    return false;
                }
                cx.repaint = true;
                true
            }
            _ => false,
        }
    }
}

//! A terminal in a window.
//!
//! The program (the shell unless told otherwise) runs on a
//! pseudo-terminal from the pipe server; `alacritty_terminal` (the
//! engine of Alacritty and Zed's terminals) parses what it writes into a
//! grid of cells with scrollback, which [`view::Grid`] draws with the
//! bundled DejaVu Sans Mono. The window wakes for the program's output
//! (`App::wake_fds`), so it shows at once, and closes when the program
//! ends.

mod cli;
mod input;
mod session;
mod view;

use std::cell::RefCell;
use std::rc::Rc;

use clap::Parser;
use ui::*;

use session::{GridSize, Pumped, Session};

struct Terminal {
    session: Rc<RefCell<Session>>,
    cache: Rc<RefCell<view::TextCache>>,
    /// The program's name, the title until it sets one.
    name: String,
}

impl App for Terminal {
    type Message = ();

    fn title(&self) -> String {
        self.session
            .borrow()
            .title
            .clone()
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| self.name.clone())
    }

    fn update(&mut self, (): ()) {}

    fn view(&self) -> Element<()> {
        column(
            0.0,
            vec![
                title_bar(self.title()),
                Element::new(view::Grid::new(self.session.clone(), self.cache.clone())),
            ],
        )
        .el()
    }

    fn tick(&mut self) -> bool {
        let mut session = self.session.borrow_mut();
        match session.pump() {
            Pumped::Nothing => false,
            Pumped::Changed => true,
            Pumped::Ended => {
                let code = session.finish();
                std::process::exit(code);
            }
        }
    }

    fn wake_fds(&self) -> Vec<std::os::fd::RawFd> {
        vec![self.session.borrow().fd()]
    }

    /// Ctrl+W and Ctrl+Q are the shell's.
    fn takes_every_key(&self) -> bool {
        true
    }
}

fn main() {
    let cli = cli::Cli::parse();
    let (program, arguments) = match cli.command.split_first() {
        Some((program, arguments)) => (program.clone(), arguments.to_vec()),
        None => (
            std::env::var("SHELL")
                .ok()
                .filter(|shell| !shell.is_empty())
                .unwrap_or_else(|| "/bin/jsh".into()),
            Vec::new(),
        ),
    };
    let name = program.rsplit('/').next().unwrap_or(&program).to_string();
    // Until the window says how large the grid is; the program starts
    // then.
    let size = GridSize {
        rows: 24,
        columns: 80,
    };
    let session = match Session::open(&program, &arguments, size) {
        Ok(session) => session,
        Err(error) => {
            eprintln!("terminal: no pseudo-terminal: {error}");
            std::process::exit(1);
        }
    };
    let app = Terminal {
        session: Rc::new(RefCell::new(session)),
        cache: Rc::default(),
        name,
    };
    if let Err(error) = ui::wayland::run(app) {
        eprintln!("terminal: {error:?}");
        std::process::exit(1);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use alacritty_terminal::grid::Dimensions;

    /// A program's coloured output, through a real pty, parsed and drawn.
    #[test]
    fn shows_what_a_program_writes() {
        let size = GridSize {
            rows: 10,
            columns: 40,
        };
        let script = r"printf 'hello \033[1;31mred\033[0m \033[42mgreen\033[0m\n'; printf 'äöü 漢字 ok\n'; printf 'a\tb\n'; printf '\033]2;Named\007'";
        let mut session = Session::open("/bin/sh", &["-c".into(), script.into()], size).unwrap();
        session.resize(size);
        let app = Terminal {
            session: Rc::new(RefCell::new(session)),
            cache: Rc::default(),
            name: "sh".into(),
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let pumped = app.session.borrow_mut().pump();
            if pumped == Pumped::Ended || std::time::Instant::now() > deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let lines: Vec<String> = {
            let session = app.session.borrow();
            let grid = session.term.grid();
            (0..3)
                .map(|line| {
                    let row = &grid[alacritty_terminal::index::Line(line)];
                    (0..grid.columns())
                        .map(|column| row[alacritty_terminal::index::Column(column)].c)
                        .collect::<String>()
                })
                .collect()
        };
        assert!(lines[0].starts_with("hello red green"), "{lines:?}");
        assert!(lines[1].starts_with("äöü 漢"), "{lines:?}");
        assert_eq!(app.title(), "Named");
        // A tab's cell keeps `\t`, which is drawn blank (no glyph box).
        let tab = app.session.borrow().term.grid()[alacritty_terminal::index::Line(2)]
            [alacritty_terminal::index::Column(1)]
        .c;
        assert_eq!(tab, '\t');

        let (width, height) = (420.0, 260.0);
        let mut fonts = Fonts::new();
        let mut state = State::default();
        let pixels = render(&app, Size::new(width, height), &mut fonts, &mut state);
        // The grid followed the window.
        let columns = app.session.borrow().size.columns;
        assert!((40..50).contains(&columns), "{columns} columns");
        let at = |x: usize, y: usize| {
            let i = (y * width as usize + x) * 4;
            [pixels[i], pixels[i + 1], pixels[i + 2]]
        };
        let green = (0..height as usize)
            .any(|y| (0..width as usize).any(|x| at(x, y) == [0x22, 0xc5, 0x5e]));
        assert!(green, "the green background is drawn");
        if let Ok(path) = std::env::var("TERMINAL_PNG") {
            let file = std::fs::File::create(path).unwrap();
            let mut encoder = png::Encoder::new(file, width as u32, height as u32);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&pixels)
                .unwrap();
        }
    }

    /// A program that cannot start says so in the window, which stays.
    #[test]
    fn a_missing_program_is_reported() {
        let size = GridSize {
            rows: 5,
            columns: 60,
        };
        let mut session = Session::open("/nonexistent/program", &[], size).unwrap();
        session.resize(size);
        assert_eq!(session.pump(), Pumped::Nothing);
        let grid = session.term.grid();
        let row = &grid[alacritty_terminal::index::Line(0)];
        let text: String = (0..grid.columns())
            .map(|column| row[alacritty_terminal::index::Column(column)].c)
            .collect();
        assert!(
            text.starts_with("terminal: cannot start /nonexistent/program"),
            "{text}"
        );
    }
}

//! A PDF viewer, and what the assistant reads PDF files with.
//!
//! The window shows a page at a time, fitted to its width; the pages are
//! drawn by hayro (all in Rust) on a thread of their own, again when
//! zoomed so they stay sharp. Without a window (`headless.rs`) it prints
//! a document's details, its text in reading order (`text.rs`, from the
//! glyphs the pages draw), and its pictures (`pictures.rs`), saved or
//! described; and writes thumbnails for file browsers.

mod cli;
mod doc;
mod headless;
mod pictures;
mod text;
mod view;
mod viewer;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use clap::Parser;
use gfx::palette::*;
use ui::*;

use crate::view::PageView;
use crate::viewer::Viewer;

#[derive(Clone, Debug)]
enum Message {
    /// The viewer changed (the view shows it again).
    Changed,
    Step(bool),
    First,
    Last,
    Scroll(f64),
    ZoomBy(f64),
    FitWidth,
    WholePage,
}

struct App {
    viewer: Rc<RefCell<Viewer>>,
}

fn subtle(text: &str, message: Option<Message>) -> Element<Message> {
    button(text, message).kind(ButtonKind::Subtle).el()
}

/// `path` made absolute, against the working folder.
fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |dir| dir.join(path))
    }
}

impl App {
    fn new(viewer: Viewer) -> Self {
        App {
            viewer: Rc::new(RefCell::new(viewer)),
        }
    }

    fn toolbar(&self) -> Element<Message> {
        let viewer = self.viewer.borrow();
        let has = viewer.count() > 0 && viewer.error.is_none();
        let (page, count) = (viewer.page, viewer.count());
        let children = vec![
            subtle(
                "Previous",
                (has && page > 0).then_some(Message::Step(false)),
            ),
            subtle(
                "Next",
                (has && page + 1 < count).then_some(Message::Step(true)),
            ),
            text_line(
                if has {
                    format!("Page {} of {count}", page + 1)
                } else {
                    String::new()
                },
                TextStyle::sans(LABEL),
                TEXT_MUTED,
            ),
            spacer(),
            subtle("−", has.then_some(Message::ZoomBy(-1.0))),
            text_line(
                format!("{:.0}%", viewer.zoom * 100.0),
                TextStyle::sans(LABEL),
                TEXT_MUTED,
            )
            .width(44.0),
            subtle("+", has.then_some(Message::ZoomBy(1.0))),
            subtle("Fit width", has.then_some(Message::FitWidth)),
            subtle("Whole page", has.then_some(Message::WholePage)),
        ];
        row(SPACE_1, children)
            .cross(Cross::Center)
            .el()
            .padding_xy(SPACE_2, SPACE_1)
            .background(SURFACE)
            .el()
    }

    fn status(&self) -> Element<Message> {
        let viewer = self.viewer.borrow();
        let mut parts = Vec::new();
        if let Some(title) = &viewer.about.title {
            parts.push(title.clone());
        }
        if let Some(&(w, h)) = viewer.about.pages.get(viewer.page) {
            parts.push(headless::paper(w, h));
        }
        if let Some(path) = &viewer.path {
            parts.push(path.display().to_string());
        }
        let mut children = vec![text_line(
            parts.join("   ·   "),
            TextStyle::sans(LABEL),
            TEXT_MUTED,
        )];
        if let Some(error) = &viewer.error {
            children.push(text_line(error.clone(), TextStyle::sans(LABEL), AMBER[3]));
        } else if viewer.busy() && viewer.drawn.is_none() {
            children.push(text_line("Drawing…", TextStyle::sans(LABEL), AMBER[3]));
        }
        children.push(spacer());
        row(SPACE_4, children)
            .cross(Cross::Center)
            .el()
            .padding_xy(SPACE_3, SPACE_1)
            .background(SURFACE)
            .el()
    }

    fn body(&self) -> Element<Message> {
        let viewer = self.viewer.borrow();
        if viewer.path.is_none() {
            return text_styled(
                "Open a PDF document from Files, or name it: pdf FILE.",
                TextStyle::sans(BODY),
                TEXT_MUTED,
            )
            .center()
            .grow(1.0);
        }
        if let Some(error) = &viewer.error {
            return text_styled(
                format!("This document cannot be shown. {error}"),
                TextStyle::sans(BODY),
                TEXT_MUTED,
            )
            .center()
            .grow(1.0);
        }
        drop(viewer);
        Element::new(PageView::new(self.viewer.clone(), Message::Changed))
    }
}

impl ui::App for App {
    type Message = Message;

    fn title(&self) -> String {
        let viewer = self.viewer.borrow();
        let name = viewer
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        match (&viewer.about.title, name) {
            (Some(title), _) => title.clone(),
            (None, Some(name)) => name,
            (None, None) => "PDF Viewer".into(),
        }
    }

    fn size(&self) -> (u32, u32) {
        (820, 900)
    }

    fn embedded_size(&self) -> (u32, u32) {
        (420, 520)
    }

    fn update(&mut self, message: Message) {
        let mut viewer = self.viewer.borrow_mut();
        match message {
            Message::Changed => {}
            Message::Step(forward) => viewer.step(forward),
            Message::First => viewer.go(0, false),
            Message::Last => {
                let last = viewer.count().saturating_sub(1);
                viewer.go(last, false);
            }
            Message::Scroll(by) => viewer.scroll(by),
            Message::ZoomBy(steps) => viewer.zoom_by(steps),
            Message::FitWidth => viewer.zoom_to(1.0),
            Message::WholePage => {
                let whole = viewer.whole_page();
                viewer.zoom_to(whole);
            }
        }
    }

    fn tick(&mut self) -> bool {
        self.viewer.borrow_mut().tick()
    }

    fn view(&self) -> Element<Message> {
        let content = if ui::embedded() {
            column(0.0, vec![self.body().grow(1.0), self.status()]).el()
        } else {
            column(
                0.0,
                vec![
                    title_bar(ui::App::title(self)),
                    self.toolbar(),
                    self.body().grow(1.0),
                    self.status(),
                ],
            )
            .el()
        };
        on_keys(content, |event| match event {
            Event::Key(Key::Right | Key::PageDown) => Some(Message::Step(true)),
            Event::Key(Key::Left | Key::PageUp) => Some(Message::Step(false)),
            Event::Key(Key::Home) => Some(Message::First),
            Event::Key(Key::End) => Some(Message::Last),
            Event::Key(Key::Down) => Some(Message::Scroll(60.0)),
            Event::Key(Key::Up) => Some(Message::Scroll(-60.0)),
            Event::Text(text) => match text.as_str() {
                "+" | "=" => Some(Message::ZoomBy(1.0)),
                "-" => Some(Message::ZoomBy(-1.0)),
                "0" => Some(Message::FitWidth),
                "9" => Some(Message::WholePage),
                " " => Some(Message::Scroll(400.0)),
                _ => None,
            },
            _ => None,
        })
    }
}

/// Prints `result`, or why not and ends.
fn print(result: Result<String, String>, path: &Path) {
    match result {
        Ok(text) => print!("{text}"),
        Err(why) => {
            eprintln!("pdf: {}: {why}", path.display());
            std::process::exit(1);
        }
    }
}

/// Pictures `--describe` describes at most in one go.
const DESCRIBED_MOST: usize = 4;

fn main() {
    let cli = cli::Cli::parse();
    let file = cli.file.as_deref().map(|f| absolute(Path::new(f)));
    if let (Some(path), Some(size), Some(out)) = (&file, cli.thumbnail, &cli.out) {
        let made =
            headless::thumbnail(path, &absolute(Path::new(out)), size).map(|()| String::new());
        print(made, path);
        return;
    }
    if let Some(path) = &file {
        if cli.details {
            print(headless::details(path), path);
            return;
        }
        if cli.text {
            print(headless::text(path, cli.pages.as_deref()), path);
            return;
        }
        if cli.images {
            let save = cli.save_images.as_deref().map(|f| absolute(Path::new(f)));
            // Loaded once, for all the pictures.
            let vision = if cli.describe {
                match llm::Vision::load(&cli.models) {
                    Ok(vision) => Some(vision),
                    Err(why) => {
                        eprintln!("pdf: {why}");
                        std::process::exit(1);
                    }
                }
            } else {
                None
            };
            // A few at a time: each takes seconds, and the assistant's
            // tools a half minute at most.
            let mut described = 0;
            let mut describe = |picture: &image::RgbaImage| {
                let vision = vision.as_ref().ok_or("no vision model")?;
                if described == DESCRIBED_MOST {
                    return Err(format!(
                        "only {DESCRIBED_MOST} are described at a time; ask for fewer pages"
                    ));
                }
                described += 1;
                let rgb = image::DynamicImage::ImageRgba8(picture.clone()).into_rgb8();
                vision.describe(rgb.as_raw(), rgb.width() as usize, rgb.height() as usize)
            };
            let describe: Option<headless::Describe<'_>> = vision
                .is_some()
                .then_some(&mut describe as headless::Describe<'_>);
            print(
                headless::images(path, cli.pages.as_deref(), save.as_deref(), describe),
                path,
            );
            return;
        }
    }
    let mut viewer = Viewer::new();
    if let Some(path) = &file {
        let first = cli
            .pages
            .as_deref()
            .and_then(|p| p.trim().parse::<usize>().ok())
            .unwrap_or(1);
        viewer.open(path, first.saturating_sub(1));
    }
    if let Err(error) = ui::wayland::run(App::new(viewer)) {
        eprintln!("pdf: {error:?}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;

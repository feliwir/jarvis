//! Settings: the system's settings in one place (`docs/behaviour.md`,
//! "Settings"). Each takes effect when changed, without Apply.
//!
//! Today: the scale, how many pixels a unit is, which the desktop keeps
//! (`appinfo::desktop::scale`); and the size of thumbnails, in units, so
//! the scale makes them larger too, kept with the other system settings
//! (`ui::settings`), which Files reads and changes as well.

mod cli;

use appinfo::desktop::Scale;
use clap::Parser;
use gfx::TextStyle;
use gfx::palette::*;
use ui::keys;
use ui::settings::{Store, thumbnails};
use ui::*;

/// The scale's steps: quarters, as the desktop has them.
const STEP: f64 = 0.25;

#[derive(Clone, Debug)]
enum Message {
    /// Make the scale this.
    Scale(f64),
    /// Ask the desktop again (it may have been changed elsewhere).
    Refresh,
    /// Thumbnails this large, in units.
    Thumbnails(f64),
    /// This keyboard layout (its id).
    Keyboard(&'static str),
}

struct Settings {
    /// The scale as the desktop last said, or why it could not.
    scale: Result<Scale, String>,
    settings: Store,
    /// Why a setting could not be changed.
    problem: Option<String>,
}

impl Settings {
    fn new() -> Self {
        Settings {
            scale: appinfo::desktop::scale(None),
            settings: Store::system(),
            problem: None,
        }
    }

    /// The keyboard's section: its layout.
    fn keyboard(&self) -> Element<Message> {
        let now = chosen_layout(&self.settings).id;
        let pill = |layout: &'static keys::Layout| {
            pressable(
                text_line(layout.name, TextStyle::sans(BODY), TEXT).padding_xy(SPACE_3, SPACE_2),
                Some(Message::Keyboard(layout.id)),
            )
            .selected(layout.id == now)
            .radius(RADIUS_PILL)
            .el()
        };
        section(vec![
            text_styled("Layout", TextStyle::sans(BODY).semibold(), TEXT),
            text_styled(
                "What the keys type, as printed on them. It changes at once in every program.",
                TextStyle::sans(LABEL),
                TEXT_MUTED,
            ),
            row(SPACE_2, keys::LAYOUTS.iter().map(pill).collect()).el(),
        ])
    }

    /// The thumbnails' section: their size, by name.
    fn thumbnails(&self) -> Element<Message> {
        let now = thumbnails::index(self.settings.number(thumbnails::NAME, thumbnails::DEFAULT));
        let pill = |(index, &(size, name)): (usize, &(f64, &str))| {
            pressable(
                text_line(name, TextStyle::sans(BODY), TEXT).padding_xy(SPACE_3, SPACE_2),
                Some(Message::Thumbnails(size)),
            )
            .selected(index == now)
            .radius(RADIUS_PILL)
            .el()
        };
        let mut parts = vec![
            text_styled("Thumbnails", TextStyle::sans(BODY).semibold(), TEXT),
            text_styled(
                "How large pictures and documents are shown in lists, as in Files. The scale makes them larger too.",
                TextStyle::sans(LABEL),
                TEXT_MUTED,
            ),
            row(
                SPACE_2,
                thumbnails::SIZES.iter().enumerate().map(pill).collect(),
            )
            .el(),
        ];
        if let Some(problem) = &self.problem {
            parts.push(text_styled(problem.clone(), TextStyle::sans(LABEL), RED[4]));
        }
        section(parts)
    }

    /// The scale's section.
    fn display(&self) -> Element<Message> {
        let mut parts = vec![
            text_styled("Scale", TextStyle::sans(BODY).semibold(), TEXT),
            text_styled(
                "How large everything on the screen is: text, windows and pictures.",
                TextStyle::sans(LABEL),
                TEXT_MUTED,
            ),
        ];
        match &self.scale {
            Ok(scale) => {
                let pill = |wanted: f64| {
                    pressable(
                        text_line(percent(wanted), TextStyle::sans(BODY), TEXT)
                            .padding_xy(SPACE_3, SPACE_2),
                        Some(Message::Scale(wanted)),
                    )
                    .selected(scale.now == wanted)
                    .radius(RADIUS_PILL)
                    .el()
                };
                parts.push(
                    row(
                        SPACE_2,
                        choices(scale.now, scale.most)
                            .into_iter()
                            .map(pill)
                            .collect(),
                    )
                    .el(),
                );
                if scale.most < 2.0 {
                    parts.push(text_styled(
                        format!("This screen has room for {} at most.", percent(scale.most)),
                        TextStyle::sans(LABEL),
                        TEXT_MUTED,
                    ));
                }
            }
            Err(why) => {
                parts.push(text_styled(
                    format!("The scale is the desktop's, and it cannot be asked: {why}"),
                    TextStyle::sans(LABEL),
                    RED[4],
                ));
                parts.push(
                    button("Try again", Some(Message::Refresh))
                        .kind(ButtonKind::Regular)
                        .el()
                        .align_x(0.0),
                );
            }
        }
        section(parts)
    }
}

/// A setting's box.
fn section(parts: Vec<Element<Message>>) -> Element<Message> {
    column(SPACE_2, parts)
        .el()
        .padding(SPACE_4)
        .background(SURFACE)
        .radius(RADIUS_SMALL)
        .border(BORDER)
        .el()
}

/// The scales offered: 100% up to the most this screen can have, by
/// quarters to 200% and by halves above, and the one it is (set with the
/// logo key, say).
fn choices(now: f64, most: f64) -> Vec<f64> {
    let steps = ((most - 1.0) / STEP).round().max(0.0) as usize;
    let mut offered: Vec<f64> = (0..=steps)
        .map(|step| 1.0 + step as f64 * STEP)
        .filter(|&scale| scale <= 2.0 || scale.fract() == 0.0 || scale.fract() == 0.5)
        .chain((now > 2.0).then_some(now))
        .collect();
    offered.sort_by(f64::total_cmp);
    offered.dedup();
    offered
}

/// 1.25 as "125%".
fn percent(scale: f64) -> String {
    format!("{}%", (scale * 100.0).round())
}

/// The scale `asked` says, from the scale `now`: a number, a percentage,
/// larger, smaller or default.
fn wanted(asked: &str, now: f64) -> Result<f64, String> {
    let asked = asked.trim().to_lowercase();
    let wanted = match asked.as_str() {
        "larger" | "bigger" => now + STEP,
        "smaller" => now - STEP,
        "default" | "normal" => 1.0,
        _ => match asked.strip_suffix('%') {
            Some(percent) => percent.trim().parse::<f64>().map(|p| p / 100.0),
            None => asked.parse::<f64>(),
        }
        .map_err(|_| {
            format!("{asked:?} is not a scale: a number (1.5), a percentage (150%), larger, smaller or default")
        })?,
    };
    if wanted.is_finite() && wanted > 0.0 {
        Ok(wanted)
    } else {
        Err(format!("{asked:?} is not a scale"))
    }
}

/// What `--print` says of the scale.
fn report(scale: &Scale) -> String {
    format!(
        "Scale: {} (from 100% to {} on this screen; larger makes text, windows and pictures larger).\n",
        percent(scale.now),
        percent(scale.most)
    )
}

/// What `--print` says of thumbnails.
fn report_thumbnails(settings: &Store) -> String {
    let now = thumbnails::index(settings.number(thumbnails::NAME, thumbnails::DEFAULT));
    let names: Vec<&str> = thumbnails::SIZES.iter().map(|&(_, name)| name).collect();
    format!(
        "Thumbnails: {} (one of {}).\n",
        thumbnails::SIZES[now].1,
        names.join(", ")
    )
}

/// The size of thumbnails `asked` says, from the one now: a size's
/// name, larger, smaller or default.
fn wanted_thumbnails(asked: &str, now: usize) -> Result<f64, String> {
    let asked = asked.trim().to_lowercase();
    let last = thumbnails::SIZES.len() - 1;
    let index = match asked.as_str() {
        "larger" | "bigger" => (now + 1).min(last),
        "smaller" => now.saturating_sub(1),
        "default" | "normal" => thumbnails::index(thumbnails::DEFAULT),
        _ => thumbnails::SIZES
            .iter()
            .position(|(_, name)| name.to_lowercase() == asked)
            .ok_or_else(|| {
                format!("{asked:?} is not a size of thumbnails: smallest, small, medium, large, larger, largest, or larger, smaller or default")
            })?,
    };
    Ok(thumbnails::SIZES[index].0)
}

impl App for Settings {
    type Message = Message;

    fn title(&self) -> String {
        "Settings".into()
    }

    fn size(&self) -> (u32, u32) {
        (680, 640)
    }

    fn update(&mut self, message: Message) {
        match message {
            Message::Scale(wanted) => self.scale = appinfo::desktop::scale(Some(wanted)),
            Message::Refresh => self.scale = appinfo::desktop::scale(None),
            Message::Thumbnails(size) => {
                self.problem = self
                    .settings
                    .set(thumbnails::NAME, &size.to_string())
                    .err()
                    .map(|error| format!("Cannot change the setting: {error}"));
            }
            Message::Keyboard(id) => {
                self.problem = self
                    .settings
                    .set(keys::SETTING, id)
                    .err()
                    .map(|error| format!("Cannot change the setting: {error}"));
            }
        }
    }

    /// Files may have changed the size of thumbnails, or a program the
    /// layout.
    fn tick(&mut self) -> bool {
        self.settings.changed()
    }

    fn view(&self) -> Element<Message> {
        let body = column(
            SPACE_3,
            vec![
                text_styled("Display", TextStyle::sans(TITLE).semibold(), TEXT),
                self.display(),
                self.thumbnails(),
                text_styled("Keyboard", TextStyle::sans(TITLE).semibold(), TEXT),
                self.keyboard(),
            ],
        )
        .el()
        .padding(SPACE_6);
        column(
            0.0,
            vec![title_bar(self.title()), scroll(body).el().grow(1.0)],
        )
        .el()
    }
}

/// The layout the settings say.
fn chosen_layout(settings: &Store) -> &'static keys::Layout {
    settings
        .get(keys::SETTING)
        .and_then(keys::layout_named)
        .unwrap_or(&keys::LAYOUTS[0])
}

/// The layout `asked` names: its id (de) or its name (German).
fn wanted_layout(asked: &str) -> Result<&'static keys::Layout, String> {
    let asked = asked.trim().to_lowercase();
    keys::LAYOUTS
        .iter()
        .find(|layout| layout.id == asked || layout.name.to_lowercase() == asked)
        .ok_or_else(|| {
            let known: Vec<String> = keys::LAYOUTS
                .iter()
                .map(|layout| format!("{} ({})", layout.id, layout.name))
                .collect();
            format!("{asked:?} is not a keyboard layout: {}", known.join(", "))
        })
}

/// What `--print` says of the keyboard.
fn report_keyboard(settings: &Store) -> String {
    let known: Vec<String> = keys::LAYOUTS
        .iter()
        .map(|layout| format!("{} ({})", layout.id, layout.name))
        .collect();
    format!(
        "Keyboard layout: {} (one of {}).\n",
        chosen_layout(settings).name,
        known.join(", ")
    )
}

/// `settings --print`, with `--scale`, `--thumbnails` or `--keyboard`,
/// without a window: the settings after any change, or why not.
fn print(scale: Option<&str>, thumbs: Option<&str>, keyboard: Option<&str>) -> i32 {
    let mut settings = Store::system();
    if let Some(asked) = keyboard {
        let changed = wanted_layout(asked).and_then(|layout| {
            settings
                .set(keys::SETTING, layout.id)
                .map_err(|e| format!("cannot change the setting: {e}"))
        });
        if let Err(why) = changed {
            eprintln!("settings: {why}");
            return 1;
        }
    }
    if let Some(asked) = thumbs {
        let now = thumbnails::index(settings.number(thumbnails::NAME, thumbnails::DEFAULT));
        let changed = wanted_thumbnails(asked, now).and_then(|size| {
            settings
                .set(thumbnails::NAME, &size.to_string())
                .map_err(|e| format!("cannot change the setting: {e}"))
        });
        if let Err(why) = changed {
            eprintln!("settings: {why}");
            return 1;
        }
    }
    let result = appinfo::desktop::scale(None).and_then(|now| match scale {
        Some(asked) => appinfo::desktop::scale(Some(wanted(asked, now.now)?)),
        None => Ok(now),
    });
    let code = match result {
        Ok(scale) => {
            print!("{}", report(&scale));
            0
        }
        // The thumbnails' setting is said even without a desktop.
        Err(why) if scale.is_none() => {
            println!("Scale: unknown ({why}).");
            0
        }
        Err(why) => {
            eprintln!("settings: {why}");
            1
        }
    };
    print!("{}", report_thumbnails(&settings));
    print!("{}", report_keyboard(&settings));
    code
}

fn main() {
    let cli = cli::Cli::parse();
    if cli.print {
        std::process::exit(print(
            cli.scale.as_deref(),
            cli.thumbnails.as_deref(),
            cli.keyboard.as_deref(),
        ));
    }
    let mut app = Settings::new();
    if let Some(asked) = &cli.keyboard {
        match wanted_layout(asked) {
            Ok(layout) => app.update(Message::Keyboard(layout.id)),
            Err(why) => {
                eprintln!("settings: {why}");
                std::process::exit(2);
            }
        }
    }
    if let Some(asked) = &cli.thumbnails {
        let now = thumbnails::index(app.settings.number(thumbnails::NAME, thumbnails::DEFAULT));
        match wanted_thumbnails(asked, now) {
            Ok(size) => app.update(Message::Thumbnails(size)),
            Err(why) => {
                eprintln!("settings: {why}");
                std::process::exit(2);
            }
        }
    }
    if let Some(asked) = &cli.scale {
        let now = app.scale.as_ref().map_or(1.0, |scale| scale.now);
        match wanted(asked, now) {
            Ok(wanted) => app.update(Message::Scale(wanted)),
            Err(why) => {
                eprintln!("settings: {why}");
                std::process::exit(2);
            }
        }
    }
    if let Err(error) = ui::wayland::run(app) {
        eprintln!("settings: {error:?}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_are_read_as_people_say_them() {
        assert_eq!(wanted("1.5", 1.0), Ok(1.5));
        assert_eq!(wanted("150%", 1.0), Ok(1.5));
        assert_eq!(wanted(" 125 % ", 1.0), Ok(1.25));
        assert_eq!(wanted("Larger", 1.25), Ok(1.5));
        assert_eq!(wanted("smaller", 1.25), Ok(1.0));
        assert_eq!(wanted("default", 2.0), Ok(1.0));
        assert!(wanted("huge", 1.0).is_err());
        assert!(wanted("-1", 1.0).is_err());
        assert_eq!(wanted_thumbnails("Large", 1), Ok(64.0));
        assert_eq!(wanted_thumbnails("larger", 1), Ok(48.0));
        assert_eq!(wanted_thumbnails("larger", 5), Ok(128.0));
        assert_eq!(wanted_thumbnails("smaller", 0), Ok(24.0));
        assert_eq!(wanted_thumbnails("default", 4), Ok(32.0));
        assert!(wanted_thumbnails("huge", 1).is_err());
        assert_eq!(wanted_layout("German").map(|l| l.id), Ok("de"));
        assert_eq!(wanted_layout(" GB ").map(|l| l.id), Ok("gb"));
        assert!(wanted_layout("klingon").is_err());
    }

    #[test]
    fn the_screen_offers_what_it_has_room_for() {
        assert_eq!(choices(1.0, 1.0), [1.0]);
        assert_eq!(choices(1.0, 2.0), [1.0, 1.25, 1.5, 1.75, 2.0]);
        assert_eq!(
            choices(2.25, 3.5),
            [1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 3.0, 3.5]
        );
        assert_eq!(percent(1.75), "175%");
        assert!(
            report(&Scale {
                now: 1.5,
                most: 3.0
            })
            .starts_with("Scale: 150%")
        );
    }

    #[test]
    fn the_window_shows_the_scale_or_why_not() {
        for (name, scale) in [
            (
                "settings",
                Ok(Scale {
                    now: 1.25,
                    most: 3.5,
                }),
            ),
            (
                "settings-no-desktop",
                Err("no desktop is running".to_string()),
            ),
        ] {
            let app = Settings {
                scale,
                settings: Store::at(std::env::temp_dir().join("settings-test-none")),
                problem: None,
            };
            let (width, height) = app.size();
            let size = Size::new(width as f64, height as f64);
            let pixels = render(&app, size, &mut Fonts::new(), &mut State::default());
            assert_eq!(pixels.len(), (width * height * 4) as usize);
            if let Ok(dir) = std::env::var("UI_PNG_DIR") {
                let file = std::fs::File::create(format!("{dir}/{name}.png")).unwrap();
                let mut encoder = png::Encoder::new(file, width, height);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                encoder
                    .write_header()
                    .unwrap()
                    .write_image_data(&pixels)
                    .unwrap();
            }
        }
    }
}

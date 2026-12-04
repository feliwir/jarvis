//! A calculator in a window.
//!
//! The expression is shown as it is typed, with what it comes to so far
//! below it; `=` replaces it with the result and keeps it above. The
//! keypad and the keyboard both work: digits, `.`, `+ - * /`, `%`,
//! brackets, Enter or `=`, Backspace, and Escape to clear.
//!
//! `calculator --print -- EXPRESSION` prints the calculation and its
//! result as text instead: for a terminal, and for the assistant, which
//! runs it as a tool.

mod calc;
mod cli;

use calc::{Calculator, Key};
use clap::Parser;
use gfx::TextStyle;
use gfx::palette::*;
use ui::*;

struct App {
    calculator: Calculator,
}

impl ui::App for App {
    type Message = Key;

    fn title(&self) -> String {
        "Calculator".into()
    }

    fn size(&self) -> (u32, u32) {
        (340, 500)
    }

    fn embedded_size(&self) -> (u32, u32) {
        (440, 116)
    }

    fn update(&mut self, key: Key) {
        self.calculator.press(key);
    }

    fn view(&self) -> Element<Key> {
        // Shown in the assistant's chat: the calculation and its result,
        // without the keypad. The keyboard still works.
        if ui::embedded() {
            let (_, height) = self.embedded_size();
            return on_keys(
                self.display()
                    .height(height as f64)
                    .background(SURFACE)
                    .el(),
                keyboard,
            );
        }
        let rows = [
            [
                ("C", Key::Clear),
                ("⌫", Key::Back),
                ("%", Key::Percent),
                ("÷", Key::Operator('÷')),
            ],
            [digit(7), digit(8), digit(9), ("×", Key::Operator('×'))],
            [digit(4), digit(5), digit(6), ("−", Key::Operator('−'))],
            [digit(1), digit(2), digit(3), ("+", Key::Operator('+'))],
            [
                ("±", Key::Negate),
                digit(0),
                (".", Key::Point),
                ("=", Key::Equals),
            ],
        ];
        let keypad = column(
            SPACE_2,
            rows.into_iter()
                .map(|keys| {
                    row(
                        SPACE_2,
                        keys.into_iter()
                            .map(|(text, key)| key_button(text, key))
                            .collect(),
                    )
                    .el()
                    .grow(1.0)
                })
                .collect(),
        )
        .el()
        .padding(SPACE_3)
        .grow(1.0);
        on_keys(
            column(0.0, vec![title_bar(self.title()), self.display(), keypad]).el(),
            keyboard,
        )
    }
}

impl App {
    /// The display: the last calculation above, what is typed (or why
    /// it has no result), and what it comes to so far below.
    fn display(&self) -> Element<Key> {
        let calculator = &self.calculator;
        let above = calculator.previous.clone().unwrap_or_default();
        let (shown, color) = match calculator.problem {
            Some(problem) => (problem.message().to_string(), RED[4]),
            None if calculator.expression.is_empty() => ("0".to_string(), TEXT),
            None => (calculator.expression.clone(), TEXT),
        };
        // Long expressions get smaller before they get cut.
        let size = match shown.chars().count() {
            0..=11 => DISPLAY,
            12..=16 => HEADLINE,
            _ => TITLE,
        };
        let below = calculator
            .preview()
            .map(|value| format!("= {value}"))
            .unwrap_or_default();
        column(
            SPACE_1,
            vec![
                text_styled(above, TextStyle::sans(LABEL), TEXT_MUTED).align_x(1.0),
                text_line(shown, TextStyle::sans(size).semibold(), color).align_x(1.0),
                text_styled(below, TextStyle::sans(BODY), TEXT_MUTED).align_x(1.0),
            ],
        )
        .el()
        .padding_xy(SPACE_4, SPACE_3)
    }
}

fn digit(n: u8) -> (&'static str, Key) {
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    (DIGITS[n as usize], Key::Digit(n))
}

/// One key of the keypad: digits plain, operators in the accent colour,
/// `=` filled.
fn key_button(text: &'static str, key: Key) -> Element<Key> {
    let (kind, color) = match key {
        Key::Equals => (ButtonKind::Primary, TEXT),
        Key::Clear => (ButtonKind::Regular, RED[4]),
        Key::Operator(_) | Key::Percent | Key::Back => (ButtonKind::Regular, BLUE[4]),
        _ => (ButtonKind::Regular, TEXT),
    };
    pressable(
        text_line(text, TextStyle::sans(HEADLINE), color).center(),
        Some(key),
    )
    .kind(kind)
    .el()
    .grow(1.0)
}

/// What the keyboard means.
fn keyboard(event: &Event) -> Option<Key> {
    match event {
        Event::Text(text) => {
            let c = text.chars().next()?;
            Some(match c {
                '0'..='9' => Key::Digit(c as u8 - b'0'),
                '.' | ',' => Key::Point,
                '+' => Key::Operator('+'),
                '-' | '−' => Key::Operator('−'),
                '*' | 'x' | '×' => Key::Operator('×'),
                '/' | '÷' => Key::Operator('÷'),
                '%' => Key::Percent,
                '(' => Key::Open,
                ')' => Key::Close,
                '=' => Key::Equals,
                'c' | 'C' => Key::Clear,
                'n' => Key::Negate,
                _ => return None,
            })
        }
        Event::Key(ui::Key::Enter) => Some(Key::Equals),
        Event::Key(ui::Key::Backspace) => Some(Key::Back),
        Event::Key(ui::Key::Escape | ui::Key::Delete) => Some(Key::Clear),
        _ => None,
    }
}

/// Why `expression` has no result, said for whoever asked for it.
fn explain(expression: &str, problem: calc::Problem) -> String {
    let expression = expression.trim();
    match problem {
        calc::Problem::Incomplete => format!(
            "cannot work out \"{expression}\": it is unfinished, or has more than numbers, + - * / ( ) and %"
        ),
        calc::Problem::DivisionByZero => format!("\"{expression}\" divides by zero"),
        calc::Problem::TooLarge => format!("\"{expression}\" is too large to work out"),
    }
}

fn main() {
    let cli = cli::Cli::parse();
    if cli.print {
        let expression = cli.expression.unwrap_or_default();
        match calc::answer(&expression) {
            Ok(line) => println!("{line}"),
            Err(problem) => {
                eprintln!("calculator: {}", explain(&expression, problem));
                std::process::exit(1);
            }
        }
        return;
    }
    let mut app = App {
        calculator: Calculator::default(),
    };
    if let Some(expression) = cli.expression {
        app.calculator.show(&expression);
    }
    if let Err(error) = ui::wayland::run(app) {
        eprintln!("calculator: {error:?}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keypad_and_display_are_drawn() {
        let mut app = App {
            calculator: Calculator::default(),
        };
        for key in [
            Key::Digit(1),
            Key::Digit(2),
            Key::Operator('+'),
            Key::Digit(3),
            Key::Operator('×'),
            Key::Digit(4),
        ] {
            ui::App::update(&mut app, key);
        }
        let (width, height) = ui::App::size(&app);
        let mut fonts = Fonts::new();
        let mut state = State::default();
        let pixels = render(
            &app,
            Size::new(width as f64, height as f64),
            &mut fonts,
            &mut state,
        );
        if let Ok(path) = std::env::var("UI_PNG") {
            let file = std::fs::File::create(path).unwrap();
            let mut encoder = png::Encoder::new(file, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&pixels)
                .unwrap();
        }
        // The = key is the accent colour.
        let blue = pixels
            .chunks(4)
            .filter(|p| p[..3] == [0x3b, 0x82, 0xf6])
            .count();
        assert!(blue > 1000, "{blue} accent pixels");

        // Small, as the assistant's chat shows it: the display alone. In
        // this test, since being embedded is the whole program's.
        app.calculator.show("12*(3+4)");
        ui::set_embedded(true);
        let (width, height) = ui::App::embedded_size(&app);
        let pixels = render(
            &app,
            Size::new(width as f64, height as f64),
            &mut Fonts::new(),
            &mut State::default(),
        );
        ui::set_embedded(false);
        if let Ok(dir) = std::env::var("UI_PNG_DIR") {
            let file = std::fs::File::create(format!("{dir}/calculator-compact.png")).unwrap();
            let mut encoder = png::Encoder::new(file, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&pixels)
                .unwrap();
        }
        // No keypad, so none of the = key's accent colour.
        let blue = pixels
            .chunks(4)
            .filter(|p| p[..3] == [0x3b, 0x82, 0xf6])
            .count();
        assert_eq!(blue, 0);
        // But the result, in the text colour.
        let text = pixels
            .chunks(4)
            .filter(|p| p[..3] == [TEXT.r, TEXT.g, TEXT.b])
            .count();
        assert!(text > 100, "{text} text pixels");
    }

    #[test]
    fn problems_are_explained() {
        assert_eq!(
            explain(" 7/0 ", calc::Problem::DivisionByZero),
            "\"7/0\" divides by zero"
        );
        assert!(explain("2^3", calc::Problem::Incomplete).contains("+ - * / ( ) and %"));
    }
}

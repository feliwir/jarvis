//! What the calculator does with each key: the expression is built as
//! typed and worked out with the usual precedence (× and ÷ before + and
//! −, brackets first). `x%` is `x ÷ 100`.

/// A key of the calculator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Digit(u8),
    Point,
    /// `+`, `−`, `×` or `÷`.
    Operator(char),
    Percent,
    Open,
    Close,
    /// Turns the number being typed negative or positive.
    Negate,
    Back,
    Clear,
    Equals,
}

/// Why an expression has no value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// Not finished yet (ends in an operator, say).
    Incomplete,
    DivisionByZero,
    TooLarge,
}

impl Problem {
    pub fn message(self) -> &'static str {
        match self {
            Problem::Incomplete => "Not finished",
            Problem::DivisionByZero => "Cannot divide by zero",
            Problem::TooLarge => "Too large",
        }
    }
}

#[derive(Default)]
pub struct Calculator {
    /// What is being typed, as shown (`12+3×4`).
    pub expression: String,
    /// The last expression worked out, shown above (`12+3×4 =`).
    pub previous: Option<String>,
    /// Why the last `=` gave nothing.
    pub problem: Option<Problem>,
    /// The expression is a result: a digit starts a new one.
    fresh: bool,
}

const OPERATORS: [char; 4] = ['+', '−', '×', '÷'];

fn is_operator(c: char) -> bool {
    OPERATORS.contains(&c)
}

/// Ends a value: a digit, `)` or `%`.
fn ends_value(c: Option<char>) -> bool {
    matches!(c, Some(c) if c.is_ascii_digit() || c == ')' || c == '%' || c == '.')
}

impl Calculator {
    pub fn press(&mut self, key: Key) {
        if self.problem.take().is_some() && !matches!(key, Key::Operator(_) | Key::Percent) {
            self.expression.clear();
            self.fresh = false;
        }
        let last = self.expression.chars().last();
        match key {
            Key::Digit(digit) => {
                self.start_fresh();
                let last = self.expression.chars().last();
                if matches!(last, Some(')' | '%')) {
                    self.expression.push('×');
                }
                // A lone leading 0 gives way to the digit.
                if self.current_number() == "0" {
                    self.expression.pop();
                }
                self.expression.push(char::from(b'0' + digit.min(9)));
            }
            Key::Point => {
                self.start_fresh();
                let number = self.current_number();
                if number.contains('.') {
                    return;
                }
                if number.is_empty() {
                    if matches!(self.expression.chars().last(), Some(')' | '%')) {
                        self.expression.push('×');
                    }
                    self.expression.push('0');
                }
                self.expression.push('.');
            }
            Key::Operator(operator) => {
                self.fresh = false;
                match last {
                    None => {
                        if operator != '−' {
                            self.expression.push('0');
                        }
                    }
                    Some('(') if operator != '−' => return,
                    // A negative factor: 3×−2.
                    Some('×' | '÷') if operator == '−' => {}
                    Some(c) if is_operator(c) => {
                        while self.expression.chars().last().is_some_and(is_operator) {
                            self.expression.pop();
                        }
                        if self.expression.is_empty() && operator != '−' {
                            self.expression.push('0');
                        }
                    }
                    _ => {}
                }
                self.expression.push(operator);
            }
            Key::Percent => {
                self.fresh = false;
                if matches!(last, Some(c) if c.is_ascii_digit() || c == ')') {
                    self.expression.push('%');
                }
            }
            Key::Open => {
                self.start_fresh();
                if ends_value(self.expression.chars().last()) {
                    self.expression.push('×');
                }
                self.expression.push('(');
            }
            Key::Close => {
                let open = self.expression.matches('(').count();
                let closed = self.expression.matches(')').count();
                if open > closed && ends_value(last) {
                    self.expression.push(')');
                }
            }
            Key::Negate => self.negate(),
            Key::Back => {
                if self.fresh {
                    self.expression.clear();
                    self.fresh = false;
                } else {
                    self.expression.pop();
                }
            }
            Key::Clear => *self = Self::default(),
            Key::Equals => match evaluate(&self.expression) {
                Ok(value) => {
                    self.previous = Some(format!("{} =", self.expression));
                    self.expression = format_number(value);
                    self.fresh = true;
                }
                Err(Problem::Incomplete) => {}
                Err(problem) => self.problem = Some(problem),
            },
        }
    }

    /// Shows `expression` (as written by people or programs: `*`, `/`
    /// and `-` too) and its result, as if typed and then `=`.
    pub fn show(&mut self, expression: &str) {
        *self = Self::default();
        self.expression = normalize(expression);
        self.press(Key::Equals);
        if self.problem.is_none() && self.previous.is_none() {
            // Not finished: shown as it is, to be completed.
            self.fresh = false;
        }
    }

    /// What the expression comes to so far, while it is more than a
    /// number.
    pub fn preview(&self) -> Option<String> {
        let plain = self
            .expression
            .trim_start_matches('−')
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.');
        if self.fresh || plain {
            return None;
        }
        evaluate(&self.expression).ok().map(format_number)
    }

    /// After `=`, typing a number begins a new expression.
    fn start_fresh(&mut self) {
        if self.fresh {
            self.expression.clear();
            self.fresh = false;
        }
    }

    /// The number at the end of the expression, as typed.
    fn current_number(&self) -> &str {
        let start = self
            .expression
            .rfind(|c: char| !(c.is_ascii_digit() || c == '.'))
            .map_or(0, |i| {
                i + self.expression[i..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8)
            });
        &self.expression[start..]
    }

    fn negate(&mut self) {
        self.fresh = false;
        let number = self.current_number();
        if number.is_empty() {
            return;
        }
        let start = self.expression.len() - number.len();
        let before = &self.expression[..start];
        // A minus right before the number is its sign when nothing or an
        // operator or bracket comes before it.
        if let Some(rest) = before.strip_suffix('−')
            && (rest.is_empty() || rest.ends_with(|c: char| is_operator(c) || c == '('))
        {
            let at = rest.len();
            self.expression.replace_range(at..start, "");
        } else {
            self.expression.insert(start, '−');
        }
    }
}

/// `expression` as written by people or programs (`*`, `/`, `-`, `,`
/// and spaces too), the way the display writes it.
fn normalize(expression: &str) -> String {
    expression
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '-' => '−',
            '*' | 'x' | 'X' => '×',
            '/' | ':' => '÷',
            ',' => '.',
            c => c,
        })
        .collect()
}

/// `expression` and its result as one line of plain text, like
/// `12*(3+4) = 84`, for `calculator --print`: the result is worked out
/// and written as the display does, but with an ASCII minus, which is
/// what programs and the assistant expect to read.
pub fn answer(expression: &str) -> Result<String, Problem> {
    let value = evaluate(&normalize(expression))?;
    Ok(format!(
        "{} = {}",
        expression.trim(),
        format_number(value).replace('−', "-")
    ))
}

/// Works out `expression`. Brackets left open are closed at the end.
pub fn evaluate(expression: &str) -> Result<f64, Problem> {
    let tokens: Vec<char> = expression
        .chars()
        .map(|c| match c {
            '-' => '−',
            '*' | 'x' => '×',
            '/' => '÷',
            c => c,
        })
        .filter(|c| !c.is_whitespace())
        .collect();
    let mut parser = Parser { tokens, at: 0 };
    let value = parser.sum()?;
    if parser.at != parser.tokens.len() {
        return Err(Problem::Incomplete);
    }
    if !value.is_finite() {
        return Err(Problem::TooLarge);
    }
    Ok(value)
}

struct Parser {
    tokens: Vec<char>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.tokens.get(self.at).copied()
    }

    fn sum(&mut self) -> Result<f64, Problem> {
        let mut value = self.product()?;
        while let Some(operator @ ('+' | '−')) = self.peek() {
            self.at += 1;
            let right = self.product()?;
            value = if operator == '+' {
                value + right
            } else {
                value - right
            };
        }
        Ok(value)
    }

    fn product(&mut self) -> Result<f64, Problem> {
        let mut value = self.signed()?;
        while let Some(operator @ ('×' | '÷')) = self.peek() {
            self.at += 1;
            let right = self.signed()?;
            if operator == '×' {
                value *= right;
            } else if right == 0.0 {
                return Err(Problem::DivisionByZero);
            } else {
                value /= right;
            }
        }
        Ok(value)
    }

    fn signed(&mut self) -> Result<f64, Problem> {
        match self.peek() {
            Some('−') => {
                self.at += 1;
                Ok(-self.signed()?)
            }
            Some('+') => {
                self.at += 1;
                self.signed()
            }
            _ => self.percent(),
        }
    }

    fn percent(&mut self) -> Result<f64, Problem> {
        let mut value = self.primary()?;
        while self.peek() == Some('%') {
            self.at += 1;
            value /= 100.0;
        }
        Ok(value)
    }

    fn primary(&mut self) -> Result<f64, Problem> {
        match self.peek() {
            Some('(') => {
                self.at += 1;
                let value = self.sum()?;
                match self.peek() {
                    Some(')') => self.at += 1,
                    // Left open: closed at the end.
                    None => {}
                    _ => return Err(Problem::Incomplete),
                }
                Ok(value)
            }
            Some(c) if c.is_ascii_digit() || c == '.' => {
                let start = self.at;
                while self
                    .peek()
                    .is_some_and(|c| c.is_ascii_digit() || c == '.' || c == 'e')
                {
                    // An exponent may have a sign: 1e−5.
                    if self.peek() == Some('e')
                        && matches!(self.tokens.get(self.at + 1), Some('−' | '+'))
                    {
                        self.at += 1;
                    }
                    self.at += 1;
                }
                let text: String = self.tokens[start..self.at]
                    .iter()
                    .map(|&c| if c == '−' { '-' } else { c })
                    .collect();
                text.parse::<f64>().map_err(|_| Problem::Incomplete)
            }
            _ => Err(Problem::Incomplete),
        }
    }
}

/// A value as the display shows it: up to 12 significant digits, no
/// trailing zeros, an exponent for the very large and very small, and
/// the minus sign `−`.
pub fn format_number(value: f64) -> String {
    let text = if value == 0.0 {
        "0".to_string()
    } else if value.abs() >= 1e15 || value.abs() < 1e-9 {
        let text = format!("{value:.9e}");
        let (mantissa, exponent) = text.split_once('e').expect("formatted with e");
        let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
        format!("{mantissa}e{exponent}")
    } else {
        let whole_digits = value.abs().log10().floor() as i32 + 1;
        let decimals = (12 - whole_digits).clamp(0, 15) as usize;
        let text = format!("{value:.decimals$}");
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            text
        }
    };
    let text = if text == "-0" { "0".to_string() } else { text };
    text.replace('-', "−")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_in(keys: &str) -> Calculator {
        let mut calculator = Calculator::default();
        for c in keys.chars() {
            let key = match c {
                '0'..='9' => Key::Digit(c as u8 - b'0'),
                '.' => Key::Point,
                '+' | '−' | '×' | '÷' => Key::Operator(c),
                '%' => Key::Percent,
                '(' => Key::Open,
                ')' => Key::Close,
                'n' => Key::Negate,
                '<' => Key::Back,
                'C' => Key::Clear,
                '=' => Key::Equals,
                _ => panic!("no key {c}"),
            };
            calculator.press(key);
        }
        calculator
    }

    fn result(keys: &str) -> String {
        let calculator = type_in(keys);
        match calculator.problem {
            Some(problem) => problem.message().to_string(),
            None => calculator.expression,
        }
    }

    #[test]
    fn precedence_and_brackets() {
        assert_eq!(result("2+3×4="), "14");
        assert_eq!(result("(2+3)×4="), "20");
        assert_eq!(result("10÷4="), "2.5");
        assert_eq!(
            result("2×(3+4="),
            "14",
            "an open bracket is closed at the end"
        );
        assert_eq!(result("2(3)="), "6", "a bracket after a number multiplies");
    }

    #[test]
    fn decimals_are_shown_as_people_write_them() {
        assert_eq!(result(".1+.2="), "0.3");
        assert_eq!(result("1÷3="), "0.333333333333");
        assert_eq!(result("2÷3="), "0.666666666667");
        assert_eq!(result("99999999×99999999="), "9.9999998e15");
        assert_eq!(format_number(1e-12), "1e−12");
        assert_eq!(format_number(-0.0), "0");
        assert_eq!(format_number(-2.5), "−2.5");
    }

    #[test]
    fn percent_and_signs() {
        assert_eq!(result("50%="), "0.5");
        assert_eq!(result("200×10%="), "20");
        assert_eq!(result("3×−2="), "−6");
        assert_eq!(result("5n="), "−5");
        assert_eq!(result("5nn="), "5");
        assert_eq!(result("3×5n="), "−15");
        assert_eq!(result("−4+1="), "−3");
    }

    #[test]
    fn typing_rules() {
        assert_eq!(
            type_in("2+×3").expression,
            "2×3",
            "a second operator replaces the first"
        );
        assert_eq!(type_in("1..5").expression, "1.5");
        assert_eq!(type_in("007").expression, "7");
        assert_eq!(type_in("12<").expression, "1");
        assert_eq!(type_in(")").expression, "", "nothing to close");
        assert_eq!(type_in("×2").expression, "0×2");
    }

    #[test]
    fn after_equals() {
        let calculator = type_in("2+3=");
        assert_eq!(calculator.previous.as_deref(), Some("2+3 ="));
        assert_eq!(type_in("2+3=4").expression, "4", "a digit starts anew");
        assert_eq!(type_in("2+3=×2=").expression, "10", "an operator goes on");
        assert_eq!(type_in("2+3=<").expression, "", "back clears a result");
    }

    #[test]
    fn shown_from_outside() {
        let mut calculator = Calculator::default();
        calculator.show("12 * (3 + 4) - 1/4");
        assert_eq!(calculator.previous.as_deref(), Some("12×(3+4)−1÷4 ="));
        assert_eq!(calculator.expression, "83.75");
        calculator.show("7/0");
        assert_eq!(calculator.problem, Some(Problem::DivisionByZero));
    }

    #[test]
    fn answered_as_text() {
        assert_eq!(answer("12*(3+4)").unwrap(), "12*(3+4) = 84");
        assert_eq!(answer(" 250 * 15% ").unwrap(), "250 * 15% = 37.5");
        assert_eq!(answer("1/3").unwrap(), "1/3 = 0.333333333333");
        assert_eq!(answer("2-5").unwrap(), "2-5 = -3", "an ASCII minus");
        assert_eq!(answer("1,5x2").unwrap(), "1,5x2 = 3");
        assert_eq!(answer("1e20*1e5").unwrap(), "1e20*1e5 = 1e25");
        assert_eq!(answer("7/0"), Err(Problem::DivisionByZero));
        assert_eq!(answer("2+"), Err(Problem::Incomplete));
        assert_eq!(answer("2^3"), Err(Problem::Incomplete));
        assert_eq!(answer(""), Err(Problem::Incomplete));
    }

    #[test]
    fn problems() {
        assert_eq!(result("1÷0="), "Cannot divide by zero");
        assert_eq!(result("1÷0=5"), "5", "the next digit starts anew");
        assert_eq!(result("2+="), "2+", "an unfinished expression waits");
        assert_eq!(type_in("2+3×4").preview().as_deref(), Some("14"));
        assert_eq!(
            type_in("23").preview(),
            None,
            "a plain number needs no preview"
        );
    }
}

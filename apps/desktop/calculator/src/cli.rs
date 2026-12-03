use clap::Parser;

/// A calculator in a window.
///
/// Works out + − × ÷ (also written * / -), brackets and percent (x% is
/// x ÷ 100), with × and ÷ before + and −. Started with EXPRESSION, it
/// shows that calculation and its result.
///
/// Keys: digits and . , the operators, ( ), % , Enter or = for the
/// result, Backspace, Escape to clear, n to change the sign.
#[derive(Parser, Debug)]
#[command(name = "calculator", version)]
pub struct Cli {
    /// A calculation to show, like 12*(3+4) (after `--` if it starts
    /// with a minus).
    #[arg(value_name = "EXPRESSION")]
    pub expression: Option<String>,
}

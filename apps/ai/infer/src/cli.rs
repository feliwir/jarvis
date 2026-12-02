// The command line of `infer`. Only clap here: build.rs includes this
// file to write the manual page.

use clap::Parser;

/// Answer one prompt with a local language model.
///
/// Loads a model (GGUF) and its tokenizer, answers PROMPT and prints the
/// text as it is generated. Afterwards a line on standard error reports
/// how long loading took and how fast it generated. For conversations
/// with tools, ask the assistant (jarvis) instead.
#[derive(Parser, Debug)]
#[command(name = "infer", version)]
pub struct Cli {
    /// The model: the name of one the assistant knows (qwen3-4b,
    /// qwen2.5-1.5b), or a GGUF file (then with --tokenizer). Default: the
    /// assistant's first one on the data disk.
    #[arg(long, value_name = "NAME|PATH")]
    pub model: Option<String>,
    /// The model's tokenizer.json (default: the named model's).
    #[arg(long, value_name = "PATH")]
    pub tokenizer: Option<String>,
    /// The instructions before the prompt.
    #[arg(long, value_name = "TEXT")]
    pub system: Option<String>,
    /// The most tokens to generate.
    #[arg(long, value_name = "N")]
    pub tokens: Option<usize>,
    /// 0 for always the likeliest token; higher for more varied text.
    #[arg(long, value_name = "T")]
    pub temperature: Option<f64>,
    /// The seed for sampling with a temperature.
    #[arg(long, value_name = "N")]
    pub seed: Option<u64>,
    /// The prompt; all remaining words.
    #[arg(required = true, value_name = "PROMPT")]
    pub prompt: Vec<String>,
}

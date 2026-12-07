//! Answers one prompt with a local language model and prints the text as
//! it comes. See the `llm` library for the models it loads.
//!
//! Usage: `infer [options] PROMPT` (see `infer --help`, or `cli.rs`).
//! After the answer, a line on standard error reports the speed.

use std::io::Write;

use llm::{Model, Sampling};

mod cli;

const SYSTEM: &str = "You are a helpful assistant inside the Jarvis operating system.";

fn run() -> Result<(), String> {
    let cli = <cli::Cli as clap::Parser>::parse();
    // A known model's name, a GGUF file, or the assistant's first model on
    // the data disk.
    let known = match &cli.model {
        Some(model) if model.ends_with(".gguf") => None,
        name => Some(llm::Known::choose(llm::MODELS, name.as_deref())?),
    };
    let (model_path, tokenizer_path) = match (known, cli.model) {
        (Some(known), _) => {
            let (model, tokenizer) = known.paths(llm::MODELS);
            (model, cli.tokenizer.unwrap_or(tokenizer))
        }
        (None, Some(model)) => {
            let tokenizer = cli
                .tokenizer
                .ok_or("a model file needs --tokenizer with its tokenizer.json")?;
            (model, tokenizer)
        }
        (None, None) => unreachable!("no model means a known one"),
    };
    let system = cli.system.unwrap_or_else(|| SYSTEM.into());
    let mut sampling = Sampling::default();
    if let Some(tokens) = cli.tokens {
        sampling.max_tokens = tokens;
    }
    if let Some(temperature) = cli.temperature {
        sampling.temperature = temperature;
    }
    if let Some(seed) = cli.seed {
        sampling.seed = seed;
    }
    let words = cli.prompt;
    let model = Model::load(&model_path, &tokenizer_path)?;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let report = model.chat(&system, &words.join(" "), &sampling, |text| {
        let _ = out.write_all(text.as_bytes());
        let _ = out.flush();
    })?;
    let _ = writeln!(out);
    eprintln!(
        "infer: on the {}, loaded in {:.1} s; {} prompt tokens in {:.2} s; {} tokens at {:.1} per second",
        model.backend(),
        model.load_time.as_secs_f64(),
        report.prompt_tokens,
        report.prompt_time.as_secs_f64(),
        report.tokens,
        report.tokens_per_second()
    );
    Ok(())
}

fn main() {
    if let Err(message) = run() {
        eprintln!("infer: {message}");
        std::process::exit(1);
    }
}

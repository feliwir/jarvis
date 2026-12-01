//! Answers one prompt with a local language model and prints the text as
//! it comes. See the `llm` library for the models it loads.
//!
//! Usage: `infer [options] PROMPT`
//!
//! - `--model PATH`      the GGUF file (default: the SmolLM2 on /mnt/data)
//! - `--tokenizer PATH`  its `tokenizer.json`
//! - `--system TEXT`     the instructions before the prompt
//! - `--tokens N`        most tokens to generate (default 200)
//! - `--temperature T`   0 for always the likeliest token (default 0)
//! - `--seed N`          for sampling with a temperature
//!
//! After the answer, a line on standard error reports the speed.

use std::io::Write;

use llm::{Model, Sampling};

const SYSTEM: &str = "You are a helpful assistant inside the Jarvis operating system.";

fn number<T: std::str::FromStr>(text: String, name: &str) -> Result<T, String> {
    text.parse().map_err(|_| format!("{name} needs a number"))
}

fn run() -> Result<(), String> {
    let mut model_path = llm::DEFAULT_MODEL.to_string();
    let mut tokenizer_path = llm::DEFAULT_TOKENIZER.to_string();
    let mut system = SYSTEM.to_string();
    let mut sampling = Sampling::default();
    let mut words = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--model" => model_path = value("--model")?,
            "--tokenizer" => tokenizer_path = value("--tokenizer")?,
            "--system" => system = value("--system")?,
            "--tokens" => sampling.max_tokens = number(value("--tokens")?, "--tokens")?,
            "--temperature" => {
                sampling.temperature = number(value("--temperature")?, "--temperature")?
            }
            "--seed" => sampling.seed = number(value("--seed")?, "--seed")?,
            _ => words.push(arg),
        }
    }
    if words.is_empty() {
        return Err(
            "usage: infer [--model PATH] [--tokenizer PATH] [--system TEXT] \
                    [--tokens N] [--temperature T] [--seed N] PROMPT"
                .into(),
        );
    }
    let model = Model::load(&model_path, &tokenizer_path)?;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let report = model.chat(&system, &words.join(" "), &sampling, |text| {
        let _ = out.write_all(text.as_bytes());
        let _ = out.flush();
    })?;
    let _ = writeln!(out);
    eprintln!(
        "infer: loaded in {:.1} s; {} prompt tokens in {:.2} s; {} tokens at {:.1} per second",
        model.load_time.as_secs_f64(),
        report.prompt_tokens,
        report.prompt_time.as_secs_f64(),
        report.tokens,
        report.tokens_per_second()
    );
    Ok(())
}

fn main() {
    llm::configure_threads();
    if let Err(message) = run() {
        eprintln!("infer: {message}");
        std::process::exit(1);
    }
}

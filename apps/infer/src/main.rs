//! Local language model inference: loads a quantised GGUF model of the
//! Llama family (SmolLM2, Llama, Mistral, ...) with candle, and answers a
//! prompt in the model's chat format, printing the text as it comes.
//!
//! Usage: `infer [options] PROMPT`
//!
//! - `--model PATH`      the GGUF file (default: the SmolLM2 on /mnt/data)
//! - `--tokenizer PATH`  its `tokenizer.json`
//! - `--tokens N`        most tokens to generate (default 200)
//! - `--temperature T`   0 for always the likeliest token (default 0)
//! - `--seed N`          for sampling with a temperature
//!
//! After the answer, a line on standard error reports the speed.

use std::io::Write;
use std::time::Instant;

use candle_core::quantized::gguf_file;
use candle_core::{Device, Tensor};
use candle_transformers::generation::LogitsProcessor;
use candle_transformers::models::quantized_llama::ModelWeights;
use tokenizers::Tokenizer;

const DEFAULT_MODEL: &str = "/mnt/data/models/smollm2-135m-instruct-q8_0.gguf";
const DEFAULT_TOKENIZER: &str = "/mnt/data/models/smollm2-135m-instruct-tokenizer.json";
/// The end of a turn in the ChatML format SmolLM2 and Qwen use.
const END_OF_TURN: &str = "<|im_end|>";

struct Options {
    model: String,
    tokenizer: String,
    tokens: usize,
    temperature: f64,
    seed: u64,
    prompt: String,
}

fn options() -> Result<Options, String> {
    let mut options = Options {
        model: DEFAULT_MODEL.into(),
        tokenizer: DEFAULT_TOKENIZER.into(),
        tokens: 200,
        temperature: 0.0,
        seed: 299_792_458,
        prompt: String::new(),
    };
    let mut args = std::env::args().skip(1);
    let mut words = Vec::new();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--model" => options.model = value("--model")?,
            "--tokenizer" => options.tokenizer = value("--tokenizer")?,
            "--tokens" => {
                options.tokens = value("--tokens")?
                    .parse()
                    .map_err(|_| "--tokens needs a number")?
            }
            "--temperature" => {
                options.temperature = value("--temperature")?
                    .parse()
                    .map_err(|_| "--temperature needs a number")?
            }
            "--seed" => {
                options.seed = value("--seed")?
                    .parse()
                    .map_err(|_| "--seed needs a number")?
            }
            _ => words.push(arg),
        }
    }
    if words.is_empty() {
        return Err(
            "usage: infer [--model PATH] [--tokenizer PATH] [--tokens N] \
                    [--temperature T] [--seed N] PROMPT"
                .into(),
        );
    }
    options.prompt = words.join(" ");
    Ok(options)
}

fn run(options: Options) -> Result<(), String> {
    let device = Device::Cpu;
    let started = Instant::now();
    let mut file =
        std::fs::File::open(&options.model).map_err(|e| format!("{}: {e}", options.model))?;
    let content =
        gguf_file::Content::read(&mut file).map_err(|e| format!("{}: {e}", options.model))?;
    let mut model =
        ModelWeights::from_gguf(content, &mut file, &device).map_err(|e| e.to_string())?;
    let tokenizer = Tokenizer::from_file(&options.tokenizer)
        .map_err(|e| format!("{}: {e}", options.tokenizer))?;
    let loaded = started.elapsed();

    let prompt = format!(
        "<|im_start|>system\nYou are a helpful assistant inside the Jarvis operating system.{END_OF_TURN}\n\
         <|im_start|>user\n{}{END_OF_TURN}\n<|im_start|>assistant\n",
        options.prompt
    );
    let tokens = tokenizer
        .encode(prompt, false)
        .map_err(|e| e.to_string())?
        .get_ids()
        .to_vec();
    let end = tokenizer.token_to_id(END_OF_TURN);
    let temperature = (options.temperature > 0.0).then_some(options.temperature);
    let mut sampler = LogitsProcessor::new(options.seed, temperature, None);

    let generating = Instant::now();
    let input = Tensor::new(tokens.as_slice(), &device)
        .and_then(|t| t.unsqueeze(0))
        .map_err(|e| e.to_string())?;
    let logits = model.forward(&input, 0).map_err(|e| e.to_string())?;
    let mut next = sampler
        .sample(&logits.squeeze(0).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let prompt_time = generating.elapsed();

    let mut generated = Vec::new();
    let mut printed = 0;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for index in 0..options.tokens {
        if Some(next) == end {
            break;
        }
        generated.push(next);
        // Print what decodes to whole characters so far.
        if let Ok(text) = tokenizer.decode(&generated, true)
            && text.len() > printed
            && text.is_char_boundary(printed)
        {
            let _ = out.write_all(&text.as_bytes()[printed..]);
            let _ = out.flush();
            printed = text.len();
        }
        let input = Tensor::new(&[next], &device)
            .and_then(|t| t.unsqueeze(0))
            .map_err(|e| e.to_string())?;
        let logits = model
            .forward(&input, tokens.len() + index)
            .map_err(|e| e.to_string())?;
        next = sampler
            .sample(&logits.squeeze(0).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    }
    let _ = writeln!(out);
    let total = generating.elapsed();
    let per_second = generated.len() as f64 / (total - prompt_time).as_secs_f64().max(1e-9);
    eprintln!(
        "infer: loaded in {:.1} s; {} prompt tokens in {:.2} s; {} tokens at {:.1} per second",
        loaded.as_secs_f64(),
        tokens.len(),
        prompt_time.as_secs_f64(),
        generated.len(),
        per_second
    );
    Ok(())
}

fn main() {
    let result = options().and_then(run);
    if let Err(message) = result {
        eprintln!("infer: {message}");
        std::process::exit(1);
    }
}

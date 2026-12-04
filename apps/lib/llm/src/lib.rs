//! Local language models: a quantised GGUF model of the Llama family
//! (SmolLM2, Llama, Mistral, ...), of Qwen2 (Qwen2, Qwen2.5) or of Qwen3,
//! loaded with candle, talked to in the ChatML format.
//!
//! A [`Conversation`] keeps its own copy of the model's cache of processed
//! tokens (the weights themselves are shared), so continuing it only costs
//! the new tokens, and several conversations can be kept side by side.

use std::time::{Duration, Instant};

use candle_core::quantized::gguf_file;
use candle_core::{Device, Tensor};
use candle_transformers::generation::LogitsProcessor;
use candle_transformers::models::quantized_llama;

mod embedding;
mod qwen2;
mod qwen3;
use qwen2 as quantized_qwen2;
use qwen3 as quantized_qwen3;
use tokenizers::Tokenizer;

/// Where the models are: on the data disk (tools/fetch-model.sh).
pub const MODELS: &str = "/mnt/data/models";

/// A model the assistant knows by name, and its files in [`MODELS`].
pub struct Known {
    pub name: &'static str,
    pub model: &'static str,
    pub tokenizer: &'static str,
}

/// The assistant's models, the one it prefers first.
pub const KNOWN: &[Known] = &[
    // Qwen3-4B-Instruct-2507: answers without thinking first; follows
    // instructions and calls tools more reliably. About 2.5 GB.
    Known {
        name: "qwen3-4b",
        model: "qwen3-4b-instruct-2507-q4_k_m.gguf",
        tokenizer: "qwen3-4b-instruct-2507-tokenizer.json",
    },
    // Qwen2.5-1.5B-Instruct: about twice as fast, 1.1 GB.
    Known {
        name: "qwen2.5-1.5b",
        model: "qwen2.5-1.5b-instruct-q4_k_m.gguf",
        tokenizer: "qwen2.5-1.5b-instruct-tokenizer.json",
    },
];

impl Known {
    /// The paths of its model and tokenizer in `dir`.
    pub fn paths(&self, dir: &str) -> (String, String) {
        (
            format!("{dir}/{}", self.model),
            format!("{dir}/{}", self.tokenizer),
        )
    }

    /// The model called `name`, or else the first whose files are in
    /// `dir`.
    pub fn choose(dir: &str, name: Option<&str>) -> Result<&'static Known, String> {
        match name {
            Some(name) => KNOWN.iter().find(|k| k.name == name).ok_or_else(|| {
                let names: Vec<_> = KNOWN.iter().map(|k| k.name).collect();
                format!("no model called {name} (known: {})", names.join(", "))
            }),
            None => KNOWN
                .iter()
                .find(|k| {
                    let (model, tokenizer) = k.paths(dir);
                    std::path::Path::new(&model).exists()
                        && std::path::Path::new(&tokenizer).exists()
                })
                .ok_or_else(|| format!("no model in {dir}; tools/fetch-model.sh fetches them")),
        }
    }
}
/// The end of a turn in ChatML.
const END_OF_TURN: &str = "<|im_end|>";
/// Threads the numeric kernels use at most, unless `RAYON_NUM_THREADS`
/// says otherwise. Measured with Qwen2.5-1.5B on Jarvis with 16
/// processors: reading a 313-token prompt takes 4.9 s with 2 threads,
/// 3.4 s with 4, 2.8 s with 8 and 3.0 s with 16; writing runs at 38 tokens/s
/// with 2 to 8 threads and 32 with 16. Writing reads every weight once per
/// token, so memory bandwidth caps it early; more threads beyond that only
/// add the cost of waking them hundreds of times per token.
const DEFAULT_THREADS: usize = 8;

/// Sets how many threads the numeric kernels use (see [`DEFAULT_THREADS`]).
/// Most tokens fed through the model at once (see `Model::process`).
const CHUNK: usize = 256;

/// Call first thing in `main`, while the program has one thread.
pub fn configure_threads() {
    if std::env::var_os("RAYON_NUM_THREADS").is_none() {
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(DEFAULT_THREADS);
        // SAFETY: called while no other thread could read the environment.
        unsafe { std::env::set_var("RAYON_NUM_THREADS", threads.to_string()) };
    }
}

/// The model's weights and its cache, by architecture. Cloning shares the
/// weights and copies the cache.
#[derive(Clone)]
enum Weights {
    Llama(quantized_llama::ModelWeights),
    Qwen2(quantized_qwen2::ModelWeights),
    Qwen3(quantized_qwen3::ModelWeights),
}

impl Weights {
    fn forward(&mut self, input: &Tensor, position: usize) -> candle_core::Result<Tensor> {
        match self {
            Self::Llama(weights) => weights.forward(input, position),
            Self::Qwen2(weights) => weights.forward(input, position),
            Self::Qwen3(weights) => weights.forward(input, position),
        }
    }
}

pub struct Model {
    weights: Weights,
    tokenizer: Tokenizer,
    device: Device,
    end: Option<u32>,
    /// Whether new tokens go through the model at once where it can (see
    /// `process`); off only to compare with one by one.
    batch: bool,
    /// How long loading took.
    pub load_time: Duration,
}

/// How to choose the next token.
pub struct Sampling {
    pub max_tokens: usize,
    /// 0 for always the likeliest token.
    pub temperature: f64,
    pub seed: u64,
}

impl Default for Sampling {
    fn default() -> Self {
        Self {
            max_tokens: 200,
            temperature: 0.0,
            seed: 299_792_458,
        }
    }
}

/// How a reply went.
pub struct Report {
    /// Tokens processed before generating (new ones only).
    pub prompt_tokens: usize,
    pub prompt_time: Duration,
    pub tokens: usize,
    pub time: Duration,
}

impl Report {
    pub fn tokens_per_second(&self) -> f64 {
        self.tokens as f64 / (self.time - self.prompt_time).as_secs_f64().max(1e-9)
    }
}

/// A conversation: its text as tokens, and the model state for them.
#[derive(Clone)]
pub struct Conversation {
    weights: Weights,
    tokens: Vec<u32>,
    /// How many of `tokens` the cache holds.
    processed: usize,
}

impl Conversation {
    /// Tokens in the conversation so far.
    pub fn len(&self) -> usize {
        self.tokens.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }
}

fn error(e: candle_core::Error) -> String {
    e.to_string()
}

impl Model {
    pub fn load(model: &str, tokenizer: &str) -> Result<Self, String> {
        let started = Instant::now();
        let device = Device::Cpu;
        let mut file = std::fs::File::open(model).map_err(|e| format!("{model}: {e}"))?;
        let content = gguf_file::Content::read(&mut file).map_err(|e| format!("{model}: {e}"))?;
        let architecture = content
            .metadata
            .get("general.architecture")
            .and_then(|value| value.to_string().ok())
            .cloned()
            .unwrap_or_default();
        let weights = match architecture.as_str() {
            "qwen2" => quantized_qwen2::ModelWeights::from_gguf(content, &mut file, &device)
                .map(Weights::Qwen2),
            "qwen3" => quantized_qwen3::ModelWeights::from_gguf(content, &mut file, &device)
                .map(Weights::Qwen3),
            "llama" => quantized_llama::ModelWeights::from_gguf(content, &mut file, &device)
                .map(Weights::Llama),
            other => {
                return Err(format!(
                    "{model}: models of type \"{other}\" are not supported"
                ));
            }
        }
        .map_err(error)?;
        let tokenizer = Tokenizer::from_file(tokenizer).map_err(|e| format!("{tokenizer}: {e}"))?;
        let end = tokenizer.token_to_id(END_OF_TURN);
        Ok(Self {
            weights,
            tokenizer,
            device,
            end,
            batch: true,
            load_time: started.elapsed(),
        })
    }

    fn encode(&self, text: &str) -> Result<Vec<u32>, String> {
        Ok(self
            .tokenizer
            .encode(text, false)
            .map_err(|e| e.to_string())?
            .get_ids()
            .to_vec())
    }

    /// `text` cut after its first `most` tokens, with a note that it was;
    /// as it is if shorter.
    pub fn truncate_to_tokens(&self, text: &str, most: usize) -> String {
        let Ok(encoding) = self.tokenizer.encode(text, false) else {
            return text.to_string();
        };
        let offsets = encoding.get_offsets();
        if offsets.len() <= most {
            return text.to_string();
        }
        let mut end = offsets[most].0.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        format!(
            "{}\n[cut off: {} of {} tokens shown]",
            &text[..end],
            most,
            offsets.len()
        )
    }

    /// A new conversation with `system` as its instructions. Cloning the
    /// result is a cheap way to start many conversations from the same
    /// instructions.
    pub fn start(&self, system: &str) -> Result<Conversation, String> {
        let mut conversation = Conversation {
            weights: self.weights.clone(),
            tokens: Vec::new(),
            processed: 0,
        };
        self.add(&mut conversation, "system", system)?;
        self.process(&mut conversation)?;
        Ok(conversation)
    }

    /// Adds a turn by `role` ("user", "assistant", "tool") to the
    /// conversation; it is processed with the next reply.
    pub fn add(
        &self,
        conversation: &mut Conversation,
        role: &str,
        text: &str,
    ) -> Result<(), String> {
        let tokens = self.encode(&format!("<|im_start|>{role}\n{text}{END_OF_TURN}\n"))?;
        conversation.tokens.extend(tokens);
        Ok(())
    }

    /// Feeds the conversation's unprocessed tokens through the model, and
    /// returns the logits after the last one. All at once, which is many
    /// times faster than one by one; for Llama models only into an empty
    /// cache, as candle's handles several new tokens only when nothing
    /// came before (our copies of the Qwen models do).
    fn process(&self, conversation: &mut Conversation) -> Result<Tensor, String> {
        let start = conversation.processed;
        let new = &conversation.tokens[start..];
        if new.is_empty() {
            return Err("nothing to process".into());
        }
        let qwen =
            self.batch && matches!(conversation.weights, Weights::Qwen2(_) | Weights::Qwen3(_));
        let logits = if qwen {
            // In chunks: attention takes memory for every new token times
            // every token so far, so a long tool answer at once would need
            // too much (a gigabyte for a few thousand tokens).
            let mut last = None;
            for (index, chunk) in new.chunks(CHUNK).enumerate() {
                let input = Tensor::new(chunk, &self.device)
                    .and_then(|t| t.unsqueeze(0))
                    .map_err(error)?;
                last = Some(
                    conversation
                        .weights
                        .forward(&input, start + index * CHUNK)
                        .map_err(error)?,
                );
            }
            last.expect("at least one new token")
        } else if start == 0 {
            let input = Tensor::new(new, &self.device)
                .and_then(|t| t.unsqueeze(0))
                .map_err(error)?;
            conversation.weights.forward(&input, start).map_err(error)?
        } else {
            let mut last = None;
            for (offset, &token) in new.iter().enumerate() {
                let input = Tensor::new(&[token], &self.device)
                    .and_then(|t| t.unsqueeze(0))
                    .map_err(error)?;
                last = Some(
                    conversation
                        .weights
                        .forward(&input, start + offset)
                        .map_err(error)?,
                );
            }
            last.expect("at least one new token")
        };
        conversation.processed = conversation.tokens.len();
        logits.squeeze(0).map_err(error)
    }

    /// Generates the assistant's next turn, calling `text` with each piece
    /// as it is decoded, and adds it to the conversation.
    pub fn reply(
        &self,
        conversation: &mut Conversation,
        sampling: &Sampling,
        mut text: impl FnMut(&str),
    ) -> Result<(String, Report), String> {
        let opening = self.encode("<|im_start|>assistant\n")?;
        conversation.tokens.extend(opening);
        let temperature = (sampling.temperature > 0.0).then_some(sampling.temperature);
        let mut sampler = LogitsProcessor::new(sampling.seed, temperature, None);

        let started = Instant::now();
        let prompt_tokens = conversation.tokens.len() - conversation.processed;
        let logits = self.process(conversation)?;
        let mut next = sampler.sample(&logits).map_err(error)?;
        let prompt_time = started.elapsed();

        let first = conversation.tokens.len();
        let mut printed = 0;
        let mut decoded = String::new();
        for _ in 0..sampling.max_tokens {
            if Some(next) == self.end {
                break;
            }
            conversation.tokens.push(next);
            if let Ok(so_far) = self.tokenizer.decode(&conversation.tokens[first..], true)
                && so_far.len() > printed
                && so_far.is_char_boundary(printed)
            {
                text(&so_far[printed..]);
                printed = so_far.len();
                decoded = so_far;
            }
            let logits = self.process(conversation)?;
            next = sampler.sample(&logits).map_err(error)?;
        }
        let generated = conversation.tokens.len() - first;
        // The turn ends as ChatML ends turns; processed with the next one.
        let closing = self.encode(&format!("{END_OF_TURN}\n"))?;
        conversation.tokens.extend(closing);
        Ok((
            decoded,
            Report {
                prompt_tokens,
                prompt_time,
                tokens: generated,
                time: started.elapsed(),
            },
        ))
    }

    /// Answers `user` after the `system` instructions in a conversation of
    /// its own.
    pub fn chat(
        &self,
        system: &str,
        user: &str,
        sampling: &Sampling,
        text: impl FnMut(&str),
    ) -> Result<Report, String> {
        let mut conversation = self.start(system)?;
        self.add(&mut conversation, "user", user)?;
        self.reply(&mut conversation, sampling, text)
            .map(|(_, report)| report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reading a follow-up all at once gives the same answer as one token
    /// at a time. Needs the model: `cargo test -p llm -- --ignored`, with
    /// the files from tools/fetch-model.sh in disk/models.
    #[test]
    #[ignore]
    fn batched_follow_up_matches_one_by_one() {
        let models = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../disk/models");
        for known in KNOWN {
            let (model, tokenizer) = known.paths(models);
            if !std::path::Path::new(&model).exists() {
                eprintln!("{}: not in {models}, skipped", known.name);
                continue;
            }
            batched_follow_up(Model::load(&model, &tokenizer).expect("model"));
        }
    }

    fn batched_follow_up(mut model: Model) {
        let sampling = Sampling {
            max_tokens: 40,
            ..Sampling::default()
        };
        let mut answers = Vec::new();
        for batch in [true, false] {
            model.batch = batch;
            let mut conversation = model.start("You are a helpful assistant.").unwrap();
            model
                .add(&mut conversation, "user", "My name is Ada. Hello!")
                .unwrap();
            model.reply(&mut conversation, &sampling, |_| {}).unwrap();
            model
                .add(
                    &mut conversation,
                    "user",
                    "What is my name, and what is 7 times 6?",
                )
                .unwrap();
            let (answer, _) = model.reply(&mut conversation, &sampling, |_| {}).unwrap();
            answers.push(answer);
        }
        assert_eq!(answers[0], answers[1]);
        assert!(answers[0].contains("Ada"), "{}", answers[0]);
    }
}

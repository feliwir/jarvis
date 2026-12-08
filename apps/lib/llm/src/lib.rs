//! Local language models: a quantised GGUF model of the Llama family
//! (SmolLM2, Llama, Mistral, ...), of Qwen2 (Qwen2, Qwen2.5) or of Qwen3,
//! run by Jarvis's own inference library (the `models` and `tensor`
//! crates), talked to in the ChatML format.
//!
//! A [`Conversation`] keeps its own cache of the processed tokens' keys
//! and values (the weights themselves are shared), so continuing it only
//! costs the new tokens, and several conversations can be kept side by
//! side.
//!
//! [`Vision`] describes pictures: SmolVLM2, which reads a picture's
//! embeddings with the words.

pub mod vision;

pub use vision::Vision;

use std::sync::Arc;
use std::time::{Duration, Instant};

use tensor::auto::Auto;
use tensor::cpu::Cpu;
use tensor::source::gguf::Gguf;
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

/// Threads the model runs on at most, unless `LLM_THREADS` says
/// otherwise. Writing a token reads every weight once, so memory
/// bandwidth caps it early (see `tensor-bench e2e`).
const DEFAULT_THREADS: usize = 8;

/// Most tokens fed through the model at once (see `Model::process`): the
/// activations of a pass take memory for each of them.
const CHUNK: usize = 512;

/// Tokens a new conversation has room for; it grows by doubling.
const FIRST_CAPACITY: usize = 1024;

fn threads() -> usize {
    std::env::var("LLM_THREADS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(DEFAULT_THREADS)
        })
        .max(1)
}

pub struct Model {
    model: Arc<models::Model<Auto>>,
    backend: Arc<Auto>,
    tokenizer: Tokenizer,
    end: Option<u32>,
    /// Whether new tokens go through the model at once (see `process`);
    /// off only to compare with one by one.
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

/// Chooses tokens from logits: the likeliest at temperature 0, else at
/// random by their probabilities at that temperature.
struct Sampler {
    temperature: f32,
    state: u64,
}

impl Sampler {
    fn new(sampling: &Sampling) -> Self {
        Self {
            temperature: sampling.temperature as f32,
            // xorshift needs a state other than 0.
            state: sampling.seed | 1,
        }
    }

    /// A number in `0..1`.
    fn uniform(&mut self) -> f32 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        (self.state >> 40) as f32 / (1u64 << 24) as f32
    }

    fn sample(&mut self, logits: &[f32]) -> u32 {
        if self.temperature <= 0.0 {
            return models::argmax(logits);
        }
        let max = logits.iter().fold(f32::NEG_INFINITY, |m, &v| m.max(v));
        let weights: Vec<f32> = logits
            .iter()
            .map(|&v| ((v - max) / self.temperature).exp())
            .collect();
        let mut left = self.uniform() * weights.iter().sum::<f32>();
        for (token, &weight) in weights.iter().enumerate() {
            if left < weight {
                return token as u32;
            }
            left -= weight;
        }
        models::argmax(logits)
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
pub struct Conversation {
    state: models::State<Auto>,
    backend: Arc<Auto>,
    tokens: Vec<u32>,
}

impl Clone for Conversation {
    /// A copy of the conversation and of its cache, which goes on on its
    /// own.
    fn clone(&self) -> Self {
        Self {
            state: self.state.copy(&self.backend),
            backend: self.backend.clone(),
            tokens: self.tokens.clone(),
        }
    }
}

impl Conversation {
    /// Tokens in the conversation so far.
    pub fn len(&self) -> usize {
        self.tokens.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    /// How many of `tokens` the cache holds.
    fn processed(&self) -> usize {
        self.state.position()
    }
}

impl Model {
    pub fn load(model: &str, tokenizer: &str) -> Result<Self, String> {
        let started = Instant::now();
        let backend = Arc::new(Auto::best_or(|| {
            Cpu::with(tensor::cpu::Level::detect(), threads())
        }));
        let mut source = Gguf::open(model).map_err(|e| format!("{model}: {e}"))?;
        let weights =
            models::Model::load(&*backend, &mut source).map_err(|e| format!("{model}: {e}"))?;
        let tokenizer = Tokenizer::from_file(tokenizer).map_err(|e| format!("{tokenizer}: {e}"))?;
        let end = tokenizer.token_to_id(END_OF_TURN);
        Ok(Self {
            model: Arc::new(weights),
            backend,
            tokenizer,
            end,
            batch: true,
            load_time: started.elapsed(),
        })
    }

    /// What it runs on: the GPU's name, or the processor's.
    pub fn backend(&self) -> String {
        self.backend.name()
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
            state: self.model.state(&self.backend, FIRST_CAPACITY),
            backend: self.backend.clone(),
            tokens: Vec::new(),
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
    /// returns the logits after the last one: in passes of up to
    /// [`CHUNK`] tokens, which is many times faster than one by one.
    fn process(&self, conversation: &mut Conversation) -> Result<Vec<f32>, String> {
        let start = conversation.processed();
        let new = &conversation.tokens[start..];
        if new.is_empty() {
            return Err("nothing to process".into());
        }
        let context = self.model.config.context;
        if conversation.tokens.len() > context {
            return Err(format!(
                "the conversation is longer than the model's context of {context} tokens"
            ));
        }
        conversation
            .state
            .reserve(&self.backend, conversation.tokens.len());
        let chunk = if self.batch { CHUNK } else { 1 };
        let mut last = Vec::new();
        for part in new.chunks(chunk) {
            last = self
                .model
                .forward(&self.backend, &mut conversation.state, part);
        }
        Ok(last)
    }

    /// Generates the assistant's next turn, calling `text` with each piece
    /// as it is decoded, and adds it to the conversation.
    pub fn reply(
        &self,
        conversation: &mut Conversation,
        sampling: &Sampling,
        mut text: impl FnMut(&str),
    ) -> Result<(String, Report), String> {
        self.reply_while(conversation, sampling, |piece| {
            text(piece);
            true
        })
    }

    /// As [`reply`](Self::reply), but `text` says whether to go on: the
    /// reply ends where it says no (the reader stopped it), with what was
    /// written so far.
    pub fn reply_while(
        &self,
        conversation: &mut Conversation,
        sampling: &Sampling,
        mut text: impl FnMut(&str) -> bool,
    ) -> Result<(String, Report), String> {
        let opening = self.encode("<|im_start|>assistant\n")?;
        conversation.tokens.extend(opening);
        let mut sampler = Sampler::new(sampling);

        let started = Instant::now();
        let prompt_tokens = conversation.tokens.len() - conversation.processed();
        let logits = self.process(conversation)?;
        let mut next = sampler.sample(&logits);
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
                let go_on = text(&so_far[printed..]);
                printed = so_far.len();
                decoded = so_far;
                if !go_on {
                    break;
                }
            }
            let logits = self.process(conversation)?;
            next = sampler.sample(&logits);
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

    /// The models of [`KNOWN`] in the repository's `disk/models`.
    fn known_models() -> Vec<Model> {
        let models = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../disk/models");
        KNOWN
            .iter()
            .filter_map(|known| {
                let (model, tokenizer) = known.paths(models);
                if !std::path::Path::new(&model).exists() {
                    eprintln!("{}: not in {models}, skipped", known.name);
                    return None;
                }
                Some(Model::load(&model, &tokenizer).expect("model"))
            })
            .collect()
    }

    /// Reading a follow-up all at once gives the same answer as one token
    /// at a time, and a cloned conversation goes on as the original
    /// would. Needs the models: `cargo test -p llm -- --ignored`, with
    /// the files from tools/fetch-model.sh in disk/models.
    #[test]
    #[ignore]
    fn batched_and_cloned_follow_ups_match() {
        for mut model in known_models() {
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
                let mut copy = conversation.clone();
                for conversation in [&mut conversation, &mut copy] {
                    model
                        .add(
                            conversation,
                            "user",
                            "What is my name, and what is 7 times 6?",
                        )
                        .unwrap();
                    let (answer, _) = model.reply(conversation, &sampling, |_| {}).unwrap();
                    answers.push(answer);
                }
            }
            assert!(answers.iter().all(|a| a == &answers[0]), "{answers:?}");
            assert!(answers[0].contains("Ada"), "{}", answers[0]);
        }
    }
}

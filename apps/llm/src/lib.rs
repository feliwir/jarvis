//! Local language models: a quantised GGUF model of the Llama family
//! (SmolLM2, Llama, Mistral, ...) or of Qwen2 (Qwen2, Qwen2.5), loaded
//! with candle, talked to in the ChatML format.
//!
//! A [`Conversation`] keeps its own copy of the model's cache of processed
//! tokens (the weights themselves are shared), so continuing it only costs
//! the new tokens, and several conversations can be kept side by side.

use std::time::{Duration, Instant};

use candle_core::quantized::gguf_file;
use candle_core::{Device, Tensor};
use candle_transformers::generation::LogitsProcessor;
use candle_transformers::models::quantized_llama;

mod qwen2;
use qwen2 as quantized_qwen2;
use tokenizers::Tokenizer;

pub const DEFAULT_MODEL: &str = "/mnt/data/models/qwen2.5-1.5b-instruct-q4_k_m.gguf";
pub const DEFAULT_TOKENIZER: &str = "/mnt/data/models/qwen2.5-1.5b-instruct-tokenizer.json";
/// The end of a turn in ChatML.
const END_OF_TURN: &str = "<|im_end|>";

/// The model's weights and its cache, by architecture. Cloning shares the
/// weights and copies the cache.
#[derive(Clone)]
enum Weights {
    Llama(quantized_llama::ModelWeights),
    Qwen2(quantized_qwen2::ModelWeights),
}

impl Weights {
    fn forward(&mut self, input: &Tensor, position: usize) -> candle_core::Result<Tensor> {
        match self {
            Self::Llama(weights) => weights.forward(input, position),
            Self::Qwen2(weights) => weights.forward(input, position),
        }
    }
}

pub struct Model {
    weights: Weights,
    tokenizer: Tokenizer,
    device: Device,
    end: Option<u32>,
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
    /// returns the logits after the last one. All at once into an empty
    /// cache; one by one after that, as candle's quantised models only
    /// handle several new tokens when nothing came before.
    fn process(&self, conversation: &mut Conversation) -> Result<Tensor, String> {
        let start = conversation.processed;
        let new = &conversation.tokens[start..];
        if new.is_empty() {
            return Err("nothing to process".into());
        }
        let logits = if start == 0 {
            let input = Tensor::new(new, &self.device)
                .and_then(|t| t.unsqueeze(0))
                .map_err(error)?;
            conversation.weights.forward(&input, 0).map_err(error)?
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

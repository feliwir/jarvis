//! Local language models: a quantised GGUF model of the Llama family
//! (SmolLM2, Llama, Mistral, ...) or of Qwen2 (Qwen2, Qwen2.5), loaded
//! with candle, chatted with in the ChatML format.

use std::time::{Duration, Instant};

use candle_core::quantized::gguf_file;
use candle_core::{Device, Tensor};
use candle_transformers::generation::LogitsProcessor;
use candle_transformers::models::{quantized_llama, quantized_qwen2};
use tokenizers::Tokenizer;

pub const DEFAULT_MODEL: &str = "/mnt/data/models/qwen2.5-1.5b-instruct-q4_k_m.gguf";
pub const DEFAULT_TOKENIZER: &str = "/mnt/data/models/qwen2.5-1.5b-instruct-tokenizer.json";

/// The model's weights, by architecture.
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
/// The end of a turn in the ChatML format SmolLM2 and Qwen use.
const END_OF_TURN: &str = "<|im_end|>";

pub struct Model {
    weights: Weights,
    tokenizer: Tokenizer,
    device: Device,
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

/// How a generation went.
pub struct Report {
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
        .map_err(|e| e.to_string())?;
        let tokenizer = Tokenizer::from_file(tokenizer).map_err(|e| format!("{tokenizer}: {e}"))?;
        Ok(Self {
            weights,
            tokenizer,
            device,
            load_time: started.elapsed(),
        })
    }

    /// Answers `user` after the `system` instructions, calling `text` with
    /// each piece of the answer as it is decoded.
    pub fn chat(
        &mut self,
        system: &str,
        user: &str,
        sampling: &Sampling,
        mut text: impl FnMut(&str),
    ) -> Result<Report, String> {
        let prompt = format!(
            "<|im_start|>system\n{system}{END_OF_TURN}\n<|im_start|>user\n{user}{END_OF_TURN}\n\
             <|im_start|>assistant\n"
        );
        let tokens = self
            .tokenizer
            .encode(prompt, false)
            .map_err(|e| e.to_string())?
            .get_ids()
            .to_vec();
        let end = self.tokenizer.token_to_id(END_OF_TURN);
        let temperature = (sampling.temperature > 0.0).then_some(sampling.temperature);
        let mut sampler = LogitsProcessor::new(sampling.seed, temperature, None);
        let error = |e: candle_core::Error| e.to_string();

        let started = Instant::now();
        // Position 0 starts the model's cache of earlier tokens afresh.
        let input = Tensor::new(tokens.as_slice(), &self.device)
            .and_then(|t| t.unsqueeze(0))
            .map_err(error)?;
        let logits = self.weights.forward(&input, 0).map_err(error)?;
        let mut next = sampler
            .sample(&logits.squeeze(0).map_err(error)?)
            .map_err(error)?;
        let prompt_time = started.elapsed();

        let mut generated = Vec::new();
        let mut printed = 0;
        for index in 0..sampling.max_tokens {
            if Some(next) == end {
                break;
            }
            generated.push(next);
            // Hand on what decodes to whole characters so far.
            if let Ok(decoded) = self.tokenizer.decode(&generated, true)
                && decoded.len() > printed
                && decoded.is_char_boundary(printed)
            {
                text(&decoded[printed..]);
                printed = decoded.len();
            }
            let input = Tensor::new(&[next], &self.device)
                .and_then(|t| t.unsqueeze(0))
                .map_err(error)?;
            let logits = self
                .weights
                .forward(&input, tokens.len() + index)
                .map_err(error)?;
            next = sampler
                .sample(&logits.squeeze(0).map_err(error)?)
                .map_err(error)?;
        }
        Ok(Report {
            prompt_tokens: tokens.len(),
            prompt_time,
            tokens: generated.len(),
            time: started.elapsed(),
        })
    }
}

//! The models against candle's, on the GGUF files in `disk/models` (see
//! `tools/fetch-model.sh`); a model that is not there is skipped.
//!
//! Both are fed the same tokens: a prompt at once, then one token at a
//! time, each time the one candle finds likeliest. Their logits must be
//! close and agree on the likeliest token.

use std::path::PathBuf;

use candle_core::quantized::gguf_file;
use candle_core::{Device, Tensor};
use candle_transformers::models::{quantized_llama, quantized_qwen2, quantized_qwen3};
use models::{Model, argmax};
use tensor::cpu::Cpu;
use tensor::source::gguf::Gguf;

/// Token ids of ordinary text in all three vocabularies' range.
const PROMPT: [u32; 12] = [
    785, 3974, 13876, 38835, 34208, 916, 279, 15678, 5562, 13, 576, 4367,
];
/// Tokens written after the prompt.
const STEPS: usize = 8;

fn path(file: &str) -> Option<PathBuf> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../disk/models")
        .join(file);
    path.exists().then_some(path)
}

/// Candle's model, by architecture.
enum Theirs {
    Llama(quantized_llama::ModelWeights),
    Qwen2(quantized_qwen2::ModelWeights),
    Qwen3(quantized_qwen3::ModelWeights),
}

impl Theirs {
    fn forward(&mut self, tokens: &[u32], position: usize) -> Vec<f32> {
        let input = Tensor::new(tokens, &Device::Cpu)
            .unwrap()
            .unsqueeze(0)
            .unwrap();
        let logits = match self {
            Self::Llama(m) => m.forward(&input, position),
            Self::Qwen2(m) => m.forward(&input, position),
            Self::Qwen3(m) => m.forward(&input, position),
        }
        .unwrap();
        logits.flatten_all().unwrap().to_vec1().unwrap()
    }
}

fn compare(file: &str) {
    let Some(path) = path(file) else {
        eprintln!("{file}: not there, skipped");
        return;
    };
    let mut reader = std::fs::File::open(&path).unwrap();
    let content = gguf_file::Content::read(&mut reader).unwrap();
    let arch = content.metadata["general.architecture"]
        .to_string()
        .unwrap()
        .clone();
    let device = Device::Cpu;
    let mut theirs = match arch.as_str() {
        "llama" => Theirs::Llama(
            quantized_llama::ModelWeights::from_gguf(content, &mut reader, &device).unwrap(),
        ),
        "qwen2" => Theirs::Qwen2(
            quantized_qwen2::ModelWeights::from_gguf(content, &mut reader, &device).unwrap(),
        ),
        "qwen3" => Theirs::Qwen3(
            quantized_qwen3::ModelWeights::from_gguf(content, &mut reader, &device).unwrap(),
        ),
        other => panic!("{other}"),
    };

    let cpu = Cpu::new();
    let ours = Model::load(&cpu, &mut Gguf::open(&path).unwrap()).unwrap();
    let mut state = ours.state(&cpu, 64);

    let mut tokens = PROMPT.to_vec();
    let mut position = 0;
    for step in 0..=STEPS {
        let new = &tokens[position..];
        let expected = theirs.forward(new, position);
        let got = ours.forward(&cpu, &mut state, new);
        position = tokens.len();
        assert_eq!(got.len(), expected.len(), "{file}: vocabulary");
        // Both quantize activations and sum in different orders, so
        // logits differ by rounding: a few tenths, besides a shift of all
        // of them alike (which changes no probability; it grows where
        // special tokens make some activations very large).
        let n = got.len() as f32;
        let shift = got.iter().zip(&expected).map(|(a, b)| a - b).sum::<f32>() / n;
        let apart: Vec<f32> = got
            .iter()
            .zip(&expected)
            .map(|(a, b)| a - b - shift)
            .collect();
        let spread = (apart.iter().map(|d| d * d).sum::<f32>() / n).sqrt();
        let worst = apart.iter().fold(0f32, |m, d| m.max(d.abs()));
        let scale = expected.iter().fold(0f32, |m, v| m.max(v.abs()));
        eprintln!(
            "{file} step {step}: shifted by {shift}, then {spread} apart (root mean square), {worst} at worst; logits up to {scale}"
        );
        assert!(spread <= 0.02 * scale, "{file} step {step}: {spread} apart");
        assert!(
            worst <= 0.1 * scale,
            "{file} step {step}: {worst} apart at worst"
        );
        // The same next token, unless candle's first two are too close
        // to call: then one of them.
        let mut order: Vec<usize> = (0..expected.len()).collect();
        order.sort_by(|&a, &b| expected[b].total_cmp(&expected[a]));
        let (first, second) = (order[0], order[1]);
        let ours = argmax(&got) as usize;
        if expected[first] - expected[second] < 0.5 {
            assert!(
                ours == first || ours == second,
                "{file} step {step}: {ours}, not {first} or {second}"
            );
        } else {
            assert_eq!(ours, first, "{file} step {step}: a different next token");
        }
        let next = first as u32;
        tokens.push(next);
    }
}

#[test]
fn smollm2_llama() {
    compare("smollm2-135m-instruct-q8_0.gguf");
}

#[test]
fn qwen2_5() {
    compare("qwen2.5-1.5b-instruct-q4_k_m.gguf");
}

#[test]
fn qwen3() {
    compare("qwen3-4b-instruct-2507-q4_k_m.gguf");
}

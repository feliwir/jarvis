//! Describing pictures: SmolVLM2-500M, a small language model that reads
//! a picture's embeddings (`models::vision`) in place of some of its
//! tokens.
//!
//! The prompt is SmolVLM's: `<|im_start|>User:`, then the picture as
//! `<fake_token_around_image><global-img>`, one `<image>` token for each
//! of its embeddings, `<fake_token_around_image>`, then the question,
//! `<end_of_utterance>\nAssistant:`. Tokens are chosen greedily, so a
//! picture is described the same way each time.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tensor::auto::Auto;
use tensor::cpu::Cpu;
use tensor::source::gguf::Gguf;
use tokenizers::Tokenizer;

/// The files in [`MODELS`](crate::MODELS) (tools/fetch-model.sh).
pub const MODEL: &str = "smolvlm2-500m-q8_0.gguf";
pub const PROJECTOR: &str = "smolvlm2-500m-mmproj-q8_0.gguf";
pub const TOKENIZER: &str = "smolvlm2-500m-tokenizer.json";

/// What it is asked for a description.
const DESCRIBE: &str = "Describe this picture in a few sentences.";

/// Most tokens of a description: a paragraph.
pub const DESCRIPTION_MOST: usize = 120;

/// Ends its turn.
const END: &str = "<end_of_utterance>";

pub struct Vision {
    model: models::Model<Auto>,
    vision: models::vision::Vision<Auto>,
    backend: Arc<Auto>,
    tokenizer: Tokenizer,
    image: u32,
    end: u32,
    /// How long loading took.
    pub load_time: Duration,
}

/// What describing took.
#[derive(Clone, Debug)]
pub struct Timing {
    /// Seeing the picture: resizing and the vision encoder.
    pub see: Duration,
    /// Reading the prompt with the picture.
    pub read: Duration,
    /// Writing the answer.
    pub write: Duration,
    pub tokens: usize,
}

impl Vision {
    /// Loads the model, its vision encoder and its tokenizer from `dir`.
    pub fn load(dir: &str) -> Result<Self, String> {
        let path = |file: &str| format!("{dir}/{file}");
        for file in [MODEL, PROJECTOR, TOKENIZER] {
            if !std::path::Path::new(&path(file)).exists() {
                return Err(format!(
                    "the vision model is not in {dir} ({file} is missing); tools/fetch-model.sh fetches it"
                ));
            }
        }
        Self::load_files(&path(MODEL), &path(PROJECTOR), &path(TOKENIZER))
    }

    pub fn load_files(model: &str, projector: &str, tokenizer: &str) -> Result<Self, String> {
        let started = Instant::now();
        let backend = Arc::new(Auto::best_or(|| {
            Cpu::with(tensor::cpu::Level::detect(), crate::threads())
        }));
        let mut source = Gguf::open(model).map_err(|e| format!("{model}: {e}"))?;
        let weights =
            models::Model::load(&*backend, &mut source).map_err(|e| format!("{model}: {e}"))?;
        let mut source = Gguf::open(projector).map_err(|e| format!("{projector}: {e}"))?;
        let vision = models::vision::Vision::load(&*backend, &mut source)
            .map_err(|e| format!("{projector}: {e}"))?;
        if vision.config.out_dim != weights.config.dim {
            return Err(format!(
                "{projector} makes embeddings {} wide, {model} reads {}",
                vision.config.out_dim, weights.config.dim
            ));
        }
        let tokenizer = Tokenizer::from_file(tokenizer).map_err(|e| format!("{tokenizer}: {e}"))?;
        let id = |token: &str| {
            tokenizer
                .token_to_id(token)
                .ok_or_else(|| format!("the tokenizer has no {token}"))
        };
        let image = id("<image>")?;
        let end = id(END)?;
        Ok(Self {
            model: weights,
            vision,
            backend,
            tokenizer,
            image,
            end,
            load_time: started.elapsed(),
        })
    }

    /// What it runs on.
    pub fn backend(&self) -> String {
        self.backend.name()
    }

    /// A few sentences on what the picture shows. `rgb` is `width ×
    /// height` pixels of red, green and blue.
    pub fn describe(&self, rgb: &[u8], width: usize, height: usize) -> Result<String, String> {
        self.ask(rgb, width, height, DESCRIBE, DESCRIPTION_MOST)
            .map(|(text, _)| text)
    }

    /// The answer to `question` about the picture, in at most `most`
    /// tokens (cut at the last whole sentence if it runs over), and what
    /// it took.
    pub fn ask(
        &self,
        rgb: &[u8],
        width: usize,
        height: usize,
        question: &str,
        most: usize,
    ) -> Result<(String, Timing), String> {
        if width == 0 || height == 0 || rgb.len() != width * height * 3 {
            return Err("not a picture".into());
        }
        let started = Instant::now();
        let seen = self.vision.embed(&self.backend, rgb, width, height);
        let see = started.elapsed();

        let picture = format!(
            "<fake_token_around_image><global-img>{}<fake_token_around_image>",
            "<image>".repeat(self.vision.config.tokens())
        );
        let prompt = format!("<|im_start|>User:{picture}{question}{END}\nAssistant:");
        let tokens = self
            .tokenizer
            .encode(prompt, false)
            .map_err(|e| e.to_string())?
            .get_ids()
            .to_vec();
        let images = tokens.iter().filter(|&&t| t == self.image).count();
        if images != self.vision.config.tokens() {
            return Err(format!(
                "the prompt has {images} picture tokens, not {}",
                self.vision.config.tokens()
            ));
        }
        // The tokens' embeddings, with the picture's in place of its
        // tokens.
        let dim = self.model.config.dim;
        let mut embeddings = self.model.embed(&self.backend, &tokens);
        let mut rows = seen.chunks(dim);
        for (i, &token) in tokens.iter().enumerate() {
            if token == self.image
                && let Some(row) = rows.next()
            {
                embeddings[i * dim..(i + 1) * dim].copy_from_slice(row);
            }
        }
        let mut state = self.model.state(&self.backend, tokens.len() + most + 1);
        let reading = Instant::now();
        let mut logits = self
            .model
            .forward_embeddings(&self.backend, &mut state, &embeddings);
        let read = reading.elapsed();

        let writing = Instant::now();
        let mut answer: Vec<u32> = Vec::new();
        let mut finished = false;
        for _ in 0..most {
            let next = models::argmax(&logits);
            if next == self.end {
                finished = true;
                break;
            }
            answer.push(next);
            logits = self.model.forward(&self.backend, &mut state, &[next]);
        }
        let text = self
            .tokenizer
            .decode(&answer, true)
            .map_err(|e| e.to_string())?;
        let text = text.trim();
        let text = if finished {
            text.to_string()
        } else {
            whole_sentences(text)
        };
        Ok((
            text,
            Timing {
                see,
                read,
                write: writing.elapsed(),
                tokens: answer.len(),
            },
        ))
    }
}

/// `text` up to its last full stop (or question or exclamation mark), if
/// it has one.
fn whole_sentences(text: &str) -> String {
    match text.rfind(['.', '!', '?']) {
        Some(end) => text[..=end].to_string(),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_answer_ends_at_a_whole_sentence() {
        assert_eq!(whole_sentences("A cat. It sits on a"), "A cat.");
        assert_eq!(whole_sentences("No stop at all"), "No stop at all");
    }

    /// A picture of a red disc on a blue ground, and a portrait if
    /// tools/fetch-model.sh fetched them, described plausibly and the
    /// same way twice. Needs the model: `cargo test -p llm --
    /// --ignored`.
    #[test]
    #[ignore]
    fn pictures_are_described() {
        let models = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../disk/models");
        let vision = match Vision::load(models) {
            Ok(vision) => vision,
            Err(why) => {
                eprintln!("skipped: {why}");
                return;
            }
        };
        eprintln!("loaded in {:?} on {}", vision.load_time, vision.backend());
        let (w, h) = (320, 240);
        let rgb: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = ((i % w) as f32 - 160.0, (i / w) as f32 - 120.0);
                if x * x + y * y < 80.0 * 80.0 {
                    [220u8, 30, 30]
                } else {
                    [30, 60, 200]
                }
            })
            .collect();
        let (first, timing) = vision.ask(&rgb, w, h, DESCRIBE, DESCRIPTION_MOST).unwrap();
        eprintln!("{first:?}\n{timing:?}");
        let lower = first.to_lowercase();
        assert!(lower.contains("red"), "{first}");
        assert!(
            lower.contains("circle")
                || lower.contains("disc")
                || lower.contains("ball")
                || lower.contains("dot"),
            "{first}"
        );
        assert!(lower.contains("blue"), "{first}");
        let (again, _) = vision.ask(&rgb, w, h, DESCRIBE, DESCRIPTION_MOST).unwrap();
        assert_eq!(first, again, "greedy: the same each time");
    }
}

//! Language models built from the `tensor` library's operations.
//!
//! One family for now: decoder-only transformers in the Llama mould, as
//! GGUF files describe them: Llama (and SmolLM2, Mistral), Qwen2 (and
//! Qwen2.5), Qwen3. They differ in small ways (see [`Arch`]): biases on
//! the attention's inputs, norms of the queries and keys, how rotary
//! embeddings pair up elements.
//!
//! A [`Model`] holds the weights on a backend; a [`State`] holds one
//! sequence's cache of keys and values, so several sequences can share a
//! model. [`Model::forward`] builds one graph for the new tokens and runs
//! it whole.
//!
//! Tokenizing text is not done here.
//!
//! [`onnx`] runs small vision networks from ONNX files (convolutional
//! ones); [`faces`] uses two of them to find faces and tell them apart.
//! [`vision`] turns a picture into embeddings a language model reads in
//! place of tokens ([`Model::forward_embeddings`]): SmolVLM's SigLIP
//! encoder and connector.

use std::fmt;

pub mod faces;
pub mod onnx;
pub mod vision;

use tensor::source::WeightSource;
use tensor::{Backend, CacheInfo, Graph, Shape, Var, WeightInfo};

/// The architectures known, by GGUF's `general.architecture`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    /// Rotary embeddings on neighbouring elements (GGUF's Llama weights
    /// are permuted for it).
    Llama,
    /// Biases on the queries, keys and values; rotary embeddings on
    /// elements half a head apart.
    Qwen2,
    /// Qwen2 without the biases, with norms of each head's queries and
    /// keys before the rotary embeddings.
    Qwen3,
}

impl Arch {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "llama" => Some(Self::Llama),
            "qwen2" => Some(Self::Qwen2),
            "qwen3" => Some(Self::Qwen3),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Llama => "llama",
            Self::Qwen2 => "qwen2",
            Self::Qwen3 => "qwen3",
        }
    }

    /// Whether rotary embeddings pair elements `i` and `i + dim / 2`.
    fn neox(self) -> bool {
        self != Self::Llama
    }
}

/// Why a model could not be loaded.
#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn error(what: impl fmt::Display) -> Error {
    Error(what.to_string())
}

/// A model's dimensions, from its metadata.
#[derive(Clone, Debug)]
pub struct Config {
    pub arch: Arch,
    pub layers: usize,
    /// Width of the residual stream.
    pub dim: usize,
    pub heads: usize,
    /// Heads of keys and values, each shared by `heads / kv_heads` heads
    /// of queries.
    pub kv_heads: usize,
    pub head_dim: usize,
    pub vocab: usize,
    pub eps: f32,
    pub rope_theta: f32,
    /// The longest sequence it was trained for.
    pub context: usize,
}

impl Config {
    pub fn from_source(source: &impl WeightSource) -> Result<Self, Error> {
        let name = source
            .metadata("general.architecture")
            .and_then(|v| v.as_str())
            .ok_or_else(|| error("no general.architecture"))?;
        let arch = Arch::from_name(name)
            .ok_or_else(|| error(format!("architecture {name} not supported")))?;
        let key = |what: &str| format!("{}.{what}", arch.name());
        let int = |what: &str| {
            source
                .metadata(&key(what))
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .ok_or_else(|| error(format!("no {}", key(what))))
        };
        let float = |what: &str| source.metadata(&key(what)).and_then(|v| v.as_f64());
        let dim = int("embedding_length")?;
        let heads = int("attention.head_count")?;
        let embed = source
            .tensor("token_embd.weight")
            .ok_or_else(|| error("no token_embd.weight"))?;
        Ok(Self {
            arch,
            layers: int("block_count")?,
            dim,
            heads,
            kv_heads: int("attention.head_count_kv")?,
            head_dim: int("attention.key_length").unwrap_or(dim / heads),
            vocab: embed.rows,
            eps: float("attention.layer_norm_rms_epsilon")
                .ok_or_else(|| error(format!("no {}", key("attention.layer_norm_rms_epsilon"))))?
                as f32,
            rope_theta: float("rope.freq_base").unwrap_or(10_000.0) as f32,
            context: int("context_length")?,
        })
    }
}

struct Layer<B: Backend> {
    attn_norm: B::Weight,
    q: B::Weight,
    k: B::Weight,
    v: B::Weight,
    /// Qwen2's.
    biases: Option<[B::Weight; 3]>,
    /// Qwen3's.
    qk_norms: Option<[B::Weight; 2]>,
    out: B::Weight,
    ffn_norm: B::Weight,
    gate: B::Weight,
    up: B::Weight,
    down: B::Weight,
}

/// A model's weights, on a backend.
pub struct Model<B: Backend> {
    pub config: Config,
    embed: B::Weight,
    layers: Vec<Layer<B>>,
    norm: B::Weight,
    /// The output layer, unless it is the embeddings (tied weights).
    output: Option<B::Weight>,
}

/// One sequence: the keys and values of the tokens so far, per layer.
pub struct State<B: Backend> {
    caches: Vec<(B::Cache, B::Cache)>,
    position: usize,
    capacity: usize,
}

impl<B: Backend> State<B>
where
    B::Cache: CacheInfo,
{
    /// Tokens processed so far.
    pub fn position(&self) -> usize {
        self.position
    }

    /// Tokens it has room for.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// A copy, with the same room, that goes on on its own.
    pub fn copy(&self, backend: &B) -> Self {
        self.with_capacity(backend, self.capacity)
    }

    /// Makes room for `tokens` in all, at least doubling the room when it
    /// grows, so that growing token by token copies little in all.
    pub fn reserve(&mut self, backend: &B, tokens: usize) {
        if tokens > self.capacity {
            *self = self.with_capacity(backend, tokens.max(2 * self.capacity));
        }
    }

    /// A copy with room for `capacity` tokens.
    fn with_capacity(&self, backend: &B, capacity: usize) -> Self {
        let caches = self
            .caches
            .iter()
            .map(|(keys, values)| {
                let [heads, _, dim] = keys.shape().0;
                let shape = Shape([heads, capacity, dim]);
                let copy = |from: &B::Cache| {
                    let to = backend.cache(shape);
                    backend.copy_cache(from, &to, self.position);
                    to
                };
                (copy(keys), copy(values))
            })
            .collect();
        Self {
            caches,
            position: self.position,
            capacity,
        }
    }
}

impl<B: Backend> Model<B>
where
    B::Weight: WeightInfo,
    B::Cache: CacheInfo,
{
    /// Reads the model in `source` onto `backend`.
    pub fn load(backend: &B, source: &mut impl WeightSource) -> Result<Self, Error> {
        let config = Config::from_source(source)?;
        // Without an output layer, the embeddings are it.
        let tied = source.tensor("output.weight").is_none();
        let mut upload = |name: &str| -> Result<B::Weight, Error> {
            let info = source
                .tensor(name)
                .ok_or_else(|| error(format!("no {name}")))?
                .clone();
            let bytes = source
                .read(name)
                .map_err(|e| error(format!("{name}: {e}")))?;
            Ok(backend.upload(info.dtype, info.rows, info.cols, &bytes))
        };
        let embed = upload("token_embd.weight")?;
        let norm = upload("output_norm.weight")?;
        let output = if tied {
            None
        } else {
            Some(upload("output.weight")?)
        };
        let mut layers = Vec::with_capacity(config.layers);
        for i in 0..config.layers {
            let mut weight = |what: &str| upload(&format!("blk.{i}.{what}"));
            layers.push(Layer {
                attn_norm: weight("attn_norm.weight")?,
                q: weight("attn_q.weight")?,
                k: weight("attn_k.weight")?,
                v: weight("attn_v.weight")?,
                biases: match config.arch {
                    Arch::Qwen2 => Some([
                        weight("attn_q.bias")?,
                        weight("attn_k.bias")?,
                        weight("attn_v.bias")?,
                    ]),
                    _ => None,
                },
                qk_norms: match config.arch {
                    Arch::Qwen3 => {
                        Some([weight("attn_q_norm.weight")?, weight("attn_k_norm.weight")?])
                    }
                    _ => None,
                },
                out: weight("attn_output.weight")?,
                ffn_norm: weight("ffn_norm.weight")?,
                gate: weight("ffn_gate.weight")?,
                up: weight("ffn_up.weight")?,
                down: weight("ffn_down.weight")?,
            });
        }
        Ok(Self {
            config,
            embed,
            layers,
            norm,
            output,
        })
    }

    /// A new sequence, with room for `capacity` tokens.
    pub fn state(&self, backend: &B, capacity: usize) -> State<B> {
        let c = &self.config;
        let shape = Shape([c.kv_heads, capacity, c.head_dim]);
        State {
            caches: (0..c.layers)
                .map(|_| (backend.cache(shape), backend.cache(shape)))
                .collect(),
            position: 0,
            capacity,
        }
    }

    /// Feeds `tokens` after the ones `state` holds, and returns the
    /// logits of what comes after the last of them (`config.vocab`).
    ///
    /// # Panics
    /// If `tokens` is empty or there is no room for it in `state`.
    pub fn forward(&self, backend: &B, state: &mut State<B>, tokens: &[u32]) -> Vec<f32> {
        self.forward_input(backend, state, Input::Tokens(tokens))
    }

    /// As [`forward`](Self::forward), for inputs given as embeddings
    /// (`t × config.dim`, row after row): the tokens' own (from
    /// [`embed`](Self::embed)), with a picture's in place of some.
    ///
    /// # Panics
    /// If there are none, they are not whole rows, or there is no room.
    pub fn forward_embeddings(
        &self,
        backend: &B,
        state: &mut State<B>,
        embeddings: &[f32],
    ) -> Vec<f32> {
        assert!(
            embeddings.len().is_multiple_of(self.config.dim),
            "embeddings of {} values, not rows of {}",
            embeddings.len(),
            self.config.dim
        );
        self.forward_input(backend, state, Input::Embeddings(embeddings))
    }

    /// The embeddings of `tokens`, `tokens.len() × config.dim`.
    pub fn embed(&self, backend: &B, tokens: &[u32]) -> Vec<f32> {
        let mut graph = Graph::new();
        let ids = graph.input(Shape([1, 1, tokens.len()]));
        let x = graph.get_rows(&self.embed, ids);
        graph.output(x);
        let ids: Vec<f32> = tokens.iter().map(|&id| id as f32).collect();
        backend.run(&graph, &[&ids]).remove(0)
    }

    fn forward_input(&self, backend: &B, state: &mut State<B>, input: Input<'_>) -> Vec<f32> {
        let t = match input {
            Input::Tokens(tokens) => tokens.len(),
            Input::Embeddings(rows) => rows.len() / self.config.dim,
        };
        assert!(t > 0, "no tokens");
        assert!(
            state.position + t <= state.capacity,
            "{} tokens after {} of {}",
            t,
            state.position,
            state.capacity
        );
        let mut graph = Graph::new();
        let (x, values) = match input {
            Input::Tokens(tokens) => {
                let ids = graph.input(Shape([1, 1, t]));
                let x = graph.get_rows(&self.embed, ids);
                (x, tokens.iter().map(|&id| id as f32).collect())
            }
            Input::Embeddings(rows) => (graph.input(Shape([1, t, self.config.dim])), rows.to_vec()),
        };
        let logits = self.build(&mut graph, x, state);
        graph.output(logits);
        let mut outputs = backend.run(&graph, &[&values]);
        state.position += t;
        outputs.remove(0)
    }

    /// The graph of one forward pass of the inputs `x` (`[1, t, dim]`).
    fn build<'a>(&'a self, g: &mut Graph<'a, B>, x: Var, state: &'a State<B>) -> Var {
        let c = &self.config;
        let t = g.shape(x).rows();
        let position = state.position;
        let seen = position + t;
        let neox = c.arch.neox();
        let norm = |g: &mut Graph<'a, B>, x: Var, weight: &'a B::Weight| {
            let x = g.rms_norm(x, c.eps);
            let weight = g.weight(weight);
            g.mul(x, weight)
        };
        // `[1, t, heads × head_dim]` to `[heads, t, head_dim]`.
        let heads_first = |g: &mut Graph<'a, B>, x: Var, heads: usize| {
            let x = g.reshape(x, Shape([t, heads, c.head_dim]));
            g.swap_batch_rows(x)
        };
        let mut x = x;
        for (layer, (keys, values)) in self.layers.iter().zip(&state.caches) {
            let h = norm(g, x, &layer.attn_norm);
            let mut q = g.matmul(h, &layer.q);
            let mut k = g.matmul(h, &layer.k);
            let mut v = g.matmul(h, &layer.v);
            if let Some([bq, bk, bv]) = &layer.biases {
                let (bq, bk, bv) = (g.weight(bq), g.weight(bk), g.weight(bv));
                q = g.add(q, bq);
                k = g.add(k, bk);
                v = g.add(v, bv);
            }
            let mut q = heads_first(g, q, c.heads);
            let mut k = heads_first(g, k, c.kv_heads);
            let v = heads_first(g, v, c.kv_heads);
            if let Some([q_norm, k_norm]) = &layer.qk_norms {
                // Each head's row of each token, normed on its own.
                let flat = |g: &mut Graph<'a, B>, x: Var, heads: usize, weight| {
                    let x = g.reshape(x, Shape([1, heads * t, c.head_dim]));
                    let x = norm(g, x, weight);
                    g.reshape(x, Shape([heads, t, c.head_dim]))
                };
                q = flat(g, q, c.heads, q_norm);
                k = flat(g, k, c.kv_heads, k_norm);
            }
            let q = g.rope(q, position, c.rope_theta, neox);
            let k = g.rope(k, position, c.rope_theta, neox);
            g.write_cache(keys, k, position);
            g.write_cache(values, v, position);
            let scale = 1.0 / (c.head_dim as f32).sqrt();
            let attended = g.attention(q, keys, values, seen, Some(position), scale);
            let attended = g.matmul(attended, &layer.out);
            x = g.add(x, attended);

            let h = norm(g, x, &layer.ffn_norm);
            let gate = g.matmul(h, &layer.gate);
            let gate = g.silu(gate);
            let up = g.matmul(h, &layer.up);
            let h = g.mul(gate, up);
            let h = g.matmul(h, &layer.down);
            x = g.add(x, h);
        }
        let last = g.rows(x, t - 1, 1);
        let last = norm(g, last, &self.norm);
        g.matmul(last, self.output.as_ref().unwrap_or(&self.embed))
    }
}

/// What a forward pass reads: tokens, or their embeddings.
#[derive(Clone, Copy)]
enum Input<'a> {
    Tokens(&'a [u32]),
    Embeddings(&'a [f32]),
}

/// The likeliest token by `logits`.
pub fn argmax(logits: &[f32]) -> u32 {
    let mut best = 0;
    for (i, &v) in logits.iter().enumerate() {
        if v > logits[best] {
            best = i;
        }
    }
    best as u32
}

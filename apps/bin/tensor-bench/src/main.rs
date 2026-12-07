//! Benchmarks the tensor library against candle.
//!
//! `tensor-bench ops [MODEL.gguf]` times the matrix products a model's
//! layers make, with real weights from a GGUF file: one token at a time
//! (a matrix times a vector, as when writing) and a batch of 128 (as when
//! reading a prompt). For each, the tensor library at every SIMD level the
//! processor has, and candle, at the same number of threads; and the
//! tensor library on the GPU, if there is one.
//!
//! `tensor-bench e2e [MODEL.gguf] [THREADS]` runs a whole model, the
//! `models` crate's (on the processor, and on the GPU if there is one)
//! and candle's: reading a prompt of 512 tokens at once, then writing 128,
//! each choosing its likeliest token. It reports tokens per second, and
//! how many written tokens each agrees on with the tensor library on the
//! processor.
//!
//! Runs on the Linux host (`cargo run --target x86_64-unknown-linux-gnu
//! --release -p tensor-bench`) and on Jarvis.

use std::time::{Duration, Instant};

use candle_core::quantized::{QMatMul, gguf_file};
use candle_core::{Device, Module, Tensor};
use candle_transformers::models::{quantized_llama, quantized_qwen2, quantized_qwen3};
use tensor::cpu::{Cpu, Level};
use tensor::gpu::Gpu;
use tensor::source::WeightSource;
use tensor::source::gguf::Gguf;
use tensor::{Backend, Graph, Shape};

/// The model used unless one is named: on Jarvis's data disk, else in the
/// repository's `disk/models` (run from the repository's root).
fn default_model() -> &'static str {
    const JARVIS: &str = "/mnt/data/models/qwen2.5-1.5b-instruct-q4_k_m.gguf";
    if std::path::Path::new(JARVIS).exists() {
        JARVIS
    } else {
        "disk/models/qwen2.5-1.5b-instruct-q4_k_m.gguf"
    }
}
/// The weights timed: one of each format and shape a layer has.
const WEIGHTS: [&str; 3] = [
    "blk.0.ffn_gate.weight",
    "blk.0.ffn_down.weight",
    "blk.0.attn_q.weight",
];

/// Runs `f` until about half a second has passed; the median time of one
/// run.
fn time(mut f: impl FnMut()) -> Duration {
    f();
    let mut times = Vec::new();
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(500) || times.len() < 5 {
        let at = Instant::now();
        f();
        times.push(at.elapsed());
    }
    times.sort();
    times[times.len() / 2]
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("ops") | None => ops(args.get(1).map_or(default_model(), String::as_str)),
        Some("e2e") => e2e(
            args.get(1).map_or(default_model(), String::as_str),
            args.get(2)
                .map_or(8, |n| n.parse().expect("a number of threads")),
        ),
        Some(other) => {
            eprintln!(
                "tensor-bench: unknown benchmark {other}; try `ops [MODEL.gguf]` or `e2e [MODEL.gguf] [THREADS]`"
            );
            std::process::exit(2);
        }
    }
}

fn ops(model: &str) {
    let mut source = Gguf::open(model).unwrap_or_else(|e| panic!("{model}: {e}"));
    let mut file = std::fs::File::open(model).expect("the model");
    let content = gguf_file::Content::read(&mut file).expect("candle reads the model");
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(16);
    println!("model: {model}; detected level: {:?}", Level::detect());
    let gpu = open_gpu();
    println!(
        "{:<24} {:>6} {:>12} {:>6} {:>8} {:>12} {:>12}",
        "weight", "format", "shape", "batch", "threads", "who", "time"
    );
    for name in WEIGHTS {
        let info = source
            .tensor(name)
            .unwrap_or_else(|| panic!("{name}"))
            .clone();
        let bytes = source.read(name).expect("weight bytes");
        let theirs = QMatMul::from_qtensor(
            content
                .tensor(&mut file, name, &Device::Cpu)
                .expect("candle's weight"),
        )
        .expect("candle's matmul");
        for batch in [1, 128] {
            let x: Vec<f32> = (0..batch * info.cols)
                .map(|i| ((i * 7) % 23) as f32 / 23.0 - 0.5)
                .collect();
            // candle runs on a pool of its own, sized once for the
            // process (CANDLE_NUM_THREADS, else the physical cores).
            let xs = Tensor::from_slice(&x, (batch, info.cols), &Device::Cpu).expect("input");
            let elapsed = time(|| {
                std::hint::black_box(theirs.forward(&xs).expect("candle's product"));
            });
            println!(
                "{:<24} {:>6} {:>12} {:>6} {:>8} {:>12} {:>9.1} µs",
                name,
                format!("{:?}", info.dtype),
                format!("{}x{}", info.rows, info.cols),
                batch,
                candle_core::utils::get_num_threads(),
                "candle",
                elapsed.as_secs_f64() * 1e6
            );
            if let Some(gpu) = &gpu {
                let weight = gpu.upload(info.dtype, info.rows, info.cols, &bytes);
                let mut graph = Graph::new();
                let input = graph.input(Shape([1, batch, info.cols]));
                let y = graph.matmul(input, &weight);
                graph.output(y);
                let elapsed = time(|| {
                    std::hint::black_box(gpu.run(&graph, &[&x]));
                });
                println!(
                    "{:<24} {:>6} {:>12} {:>6} {:>8} {:>12} {:>9.1} µs",
                    name,
                    format!("{:?}", info.dtype),
                    format!("{}x{}", info.rows, info.cols),
                    batch,
                    "-",
                    "gpu",
                    elapsed.as_secs_f64() * 1e6
                );
            }
            for count in [1, 8, threads] {
                let row = |who: String, elapsed: Duration| {
                    println!(
                        "{:<24} {:>6} {:>12} {:>6} {:>8} {:>12} {:>9.1} µs",
                        name,
                        format!("{:?}", info.dtype),
                        format!("{}x{}", info.rows, info.cols),
                        batch,
                        count,
                        who,
                        elapsed.as_secs_f64() * 1e6
                    );
                };
                for level in Level::ALL.into_iter().filter(|&l| l <= Level::detect()) {
                    let cpu = Cpu::with(level, count);
                    let weight = cpu.upload(info.dtype, info.rows, info.cols, &bytes);
                    let mut graph = Graph::new();
                    let input = graph.input(Shape([1, batch, info.cols]));
                    let y = graph.matmul(input, &weight);
                    graph.output(y);
                    row(
                        format!("{level:?}"),
                        time(|| {
                            std::hint::black_box(cpu.run(&graph, &[&x]));
                        }),
                    );
                }
            }
        }
    }
}

/// Tokens of the prompt, and written after it.
const PROMPT: usize = 512;
const WRITE: usize = 128;

/// Candle's model, by architecture.
enum Theirs {
    Llama(quantized_llama::ModelWeights),
    Qwen2(quantized_qwen2::ModelWeights),
    Qwen3(quantized_qwen3::ModelWeights),
}

impl Theirs {
    fn load(model: &str) -> Self {
        let mut file = std::fs::File::open(model).expect("the model");
        let content = gguf_file::Content::read(&mut file).expect("candle reads the model");
        let arch = content.metadata["general.architecture"]
            .to_string()
            .expect("an architecture")
            .clone();
        let device = Device::Cpu;
        match arch.as_str() {
            "llama" => Self::Llama(
                quantized_llama::ModelWeights::from_gguf(content, &mut file, &device)
                    .expect("candle's model"),
            ),
            "qwen2" => Self::Qwen2(
                quantized_qwen2::ModelWeights::from_gguf(content, &mut file, &device)
                    .expect("candle's model"),
            ),
            "qwen3" => Self::Qwen3(
                quantized_qwen3::ModelWeights::from_gguf(content, &mut file, &device)
                    .expect("candle's model"),
            ),
            other => panic!("candle: architecture {other}"),
        }
    }

    fn forward(&mut self, tokens: &[u32], position: usize) -> Vec<f32> {
        let input = Tensor::new(tokens, &Device::Cpu)
            .and_then(|t| t.unsqueeze(0))
            .expect("input");
        let logits = match self {
            Self::Llama(m) => m.forward(&input, position),
            Self::Qwen2(m) => m.forward(&input, position),
            Self::Qwen3(m) => m.forward(&input, position),
        }
        .expect("candle's forward pass");
        logits
            .flatten_all()
            .and_then(|l| l.to_vec1())
            .expect("logits")
    }
}

/// How one model did: the time to read the prompt, to write, and what it
/// wrote.
struct Run {
    prompt: Duration,
    write: Duration,
    written: Vec<u32>,
}

impl Run {
    /// Reads `prompt` with `forward(tokens, position)`, then writes.
    fn of(prompt: &[u32], mut forward: impl FnMut(&[u32], usize) -> Vec<f32>) -> Self {
        let started = Instant::now();
        let mut next = models::argmax(&forward(prompt, 0));
        let prompt_time = started.elapsed();
        let mut written = vec![next];
        let started = Instant::now();
        for i in 1..WRITE {
            next = models::argmax(&forward(&[next], prompt.len() + i - 1));
            written.push(next);
        }
        Self {
            prompt: prompt_time,
            write: started.elapsed(),
            written,
        }
    }

    fn report(&self, who: &str) {
        println!(
            "{who:<8} prompt {:>8.1} tokens/s ({:>6.0} ms)   writing {:>6.1} tokens/s ({:>6.0} ms)",
            PROMPT as f64 / self.prompt.as_secs_f64(),
            self.prompt.as_secs_f64() * 1e3,
            (WRITE - 1) as f64 / self.write.as_secs_f64(),
            self.write.as_secs_f64() * 1e3,
        );
    }
}

fn e2e(model: &str, threads: usize) {
    // SAFETY: no other thread runs yet; candle sizes its pool from this
    // once, when first used.
    unsafe { std::env::set_var("CANDLE_NUM_THREADS", threads.to_string()) };
    // Ordinary token ids, the same for both.
    let prompt: Vec<u32> = (0..PROMPT as u32)
        .map(|i| 100 + (i * 7919) % 20_000)
        .collect();
    println!(
        "model: {model}; {threads} threads; level {:?}; {PROMPT} tokens read, {WRITE} written",
        Level::detect()
    );

    let ours = {
        let cpu = Cpu::with(Level::detect(), threads);
        let model = models::Model::load(&cpu, &mut Gguf::open(model).expect("the model"))
            .expect("our model");
        let mut state = model.state(&cpu, PROMPT + WRITE);
        let mut profiled = |tokens: &[u32], _| {
            let logits = model.forward(&cpu, &mut state, tokens);
            // The prompt's profile, then the writing's (at the end).
            if tokens.len() > 1
                && let Some(profile) = cpu.profile()
            {
                println!("reading the prompt:\n{profile}");
            }
            logits
        };
        let run = Run::of(&prompt, &mut profiled);
        if let Some(profile) = cpu.profile() {
            println!("writing:\n{profile}");
        }
        run
    };
    ours.report("tensor");

    let on_gpu = open_gpu().map(|gpu| {
        let model = models::Model::load(&gpu, &mut Gguf::open(model).expect("the model"))
            .expect("our model on the GPU");
        let mut state = model.state(&gpu, PROMPT + WRITE);
        // Once before, so that the shaders are made and the buffers there.
        let mut warm = model.state(&gpu, 8);
        model.forward(&gpu, &mut warm, &prompt[..4]);
        model.forward(&gpu, &mut warm, &prompt[4..5]);
        let _ = gpu.profile();
        let run = Run::of(&prompt, |tokens, _| {
            let logits = model.forward(&gpu, &mut state, tokens);
            if tokens.len() > 1
                && let Some(profile) = gpu.profile()
            {
                println!("reading the prompt, on the GPU:\n{profile}");
            }
            logits
        });
        if let Some(profile) = gpu.profile() {
            println!("writing, on the GPU:\n{profile}");
        }
        run.report("gpu");
        run
    });

    let theirs = {
        let mut model = Theirs::load(model);
        Run::of(&prompt, |tokens, position| model.forward(tokens, position))
    };
    theirs.report("candle");

    let same = |other: &Run| {
        ours.written
            .iter()
            .zip(&other.written)
            .take_while(|(a, b)| a == b)
            .count()
    };
    if let Some(on_gpu) = &on_gpu {
        println!(
            "gpu: the same first {} of {WRITE} tokens written as tensor",
            same(on_gpu)
        );
    }
    println!(
        "candle: the same first {} of {WRITE} tokens written as tensor",
        same(&theirs)
    );
}

/// The GPU, if there is one; says which, or why not.
fn open_gpu() -> Option<Gpu> {
    match Gpu::new() {
        Ok(gpu) => {
            println!("gpu: {}", gpu.name());
            Some(gpu)
        }
        Err(why) => {
            println!("gpu: none ({why})");
            None
        }
    }
}

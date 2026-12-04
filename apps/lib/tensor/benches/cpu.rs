//! The CPU backend against candle, operation by operation: the matrix
//! product of each weight format, for a token (batch 1) and a prompt
//! (batch 32), at every SIMD level.
//!
//! `cargo bench -p tensor --target x86_64-unknown-linux-gnu`; filter
//! with a name, as in `cargo bench … -- Q4K/1`. Both run on
//! `TENSOR_BENCH_THREADS` threads (default: the processors, at most 16).
//! Each benchmark measures for about a second.

use std::time::Duration;

use candle_core::quantized::{GgmlDType, QMatMul, ggml_file};
use candle_core::{Device, Module, Tensor};
use criterion::{BenchmarkId, Criterion};
use tensor::cpu::{Cpu, Level};
use tensor::graph::{Graph, Shape};
use tensor::{Backend, DType};

/// Weight rows and columns: a mid-sized model's projection.
const ROWS: usize = 2048;
const COLS: usize = 2048;

const FORMATS: [DType; 5] = [DType::Q4_0, DType::Q8_0, DType::Q4K, DType::Q5K, DType::Q6K];

fn threads() -> usize {
    std::env::var("TENSOR_BENCH_THREADS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(16)
        })
}

/// Weights of `dtype`: noise, with every block's scales set to 0.01 so
/// that the products stay finite.
fn weights(dtype: DType, rows: usize, cols: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut bytes: Vec<u8> = (0..dtype.bytes(rows * cols).expect("whole blocks"))
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect();
    let scale = half::f16::from_f32(0.01).to_le_bytes();
    let at: &[usize] = match dtype {
        DType::Q4_0 | DType::Q8_0 => &[0],
        DType::Q4K | DType::Q5K => &[0, 2],
        DType::Q6K => &[208],
        _ => &[],
    };
    for block in bytes.chunks_exact_mut(dtype.block_bytes()) {
        for &at in at {
            block[at..at + 2].copy_from_slice(&scale);
        }
    }
    bytes
}

fn matmul(c: &mut Criterion, threads: usize) {
    for dtype in FORMATS {
        let bytes = weights(dtype, ROWS, COLS);
        let ggml = match dtype {
            DType::Q4_0 => GgmlDType::Q4_0,
            DType::Q8_0 => GgmlDType::Q8_0,
            DType::Q4K => GgmlDType::Q4K,
            DType::Q5K => GgmlDType::Q5K,
            DType::Q6K => GgmlDType::Q6K,
            other => unreachable!("{other:?} is not benchmarked"),
        };
        let theirs = QMatMul::from_qtensor(
            ggml_file::qtensor_from_ggml(ggml, &bytes, vec![ROWS, COLS], &Device::Cpu)
                .expect("candle's weight"),
        )
        .expect("candle's matmul");
        for batch in [1, 32] {
            let mut group = c.benchmark_group(format!("matmul/{dtype:?}/{batch}"));
            let x: Vec<f32> = (0..batch * COLS)
                .map(|i| ((i * 7) % 23) as f32 / 23.0 - 0.5)
                .collect();
            // SSE4.1 has no kernels of its own yet: it is the scalar
            // table again.
            for level in Level::ALL
                .into_iter()
                .filter(|&l| l <= Level::detect() && l != Level::Sse41)
            {
                let cpu = Cpu::with(level, threads);
                let weight = cpu.upload(dtype, ROWS, COLS, &bytes);
                let mut graph = Graph::new();
                let input = graph.input(Shape([1, batch, COLS]));
                let y = graph.matmul(input, &weight);
                graph.output(y);
                group.bench_function(BenchmarkId::new("tensor", format!("{level:?}")), |b| {
                    b.iter(|| cpu.run(&graph, &[&x]))
                });
            }
            let xs = Tensor::from_slice(&x, (batch, COLS), &Device::Cpu).expect("input");
            group.bench_function("candle", |b| {
                b.iter(|| theirs.forward(&xs).expect("candle's product"))
            });
            group.finish();
        }
    }
}

fn main() {
    let threads = threads();
    // candle sizes its pool once, from this, at its first product.
    // SAFETY: no other thread runs yet.
    unsafe { std::env::set_var("CANDLE_NUM_THREADS", threads.to_string()) };
    eprintln!("{threads} threads; detected level {:?}", Level::detect());
    let mut c = Criterion::default()
        .warm_up_time(Duration::from_millis(300))
        .measurement_time(Duration::from_secs(1))
        .sample_size(20)
        .configure_from_args();
    matmul(&mut c, threads);
    c.final_summary();
}

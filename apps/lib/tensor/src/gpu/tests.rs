//! The GPU's results against the reference and the CPU backend's. Each
//! test passes without a GPU (CI), saying so.

use super::*;
use crate::cpu::{Cpu, Level};
use crate::graph::Var;
use crate::quant;

fn gpu() -> Option<Gpu> {
    match Gpu::new() {
        Ok(gpu) => Some(gpu),
        Err(why) => {
            eprintln!("no GPU to test: {why}");
            None
        }
    }
}

fn noise(len: usize, mut seed: u64) -> Vec<u8> {
    (0..len)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        })
        .collect()
}

/// Rows of random blocks with small, finite scales.
fn weights(dtype: DType, rows: usize, cols: usize) -> Vec<u8> {
    match dtype {
        DType::F32 => {
            return (0..rows * cols)
                .flat_map(|i| (((i * 13) % 31) as f32 / 31.0 - 0.5).to_le_bytes())
                .collect();
        }
        DType::F16 => {
            return (0..rows * cols)
                .flat_map(|i| {
                    half::f16::from_f32(((i * 13) % 31) as f32 / 31.0 - 0.5).to_le_bytes()
                })
                .collect();
        }
        DType::BF16 => {
            return (0..rows * cols)
                .flat_map(|i| {
                    half::bf16::from_f32(((i * 13) % 31) as f32 / 31.0 - 0.5).to_le_bytes()
                })
                .collect();
        }
        _ => {}
    }
    let mut bytes = noise(dtype.bytes(rows * cols).unwrap(), 0x2545_f491_4f6c_dd1d);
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

const FORMATS: [DType; 8] = [
    DType::F32,
    DType::F16,
    DType::BF16,
    DType::Q4_0,
    DType::Q8_0,
    DType::Q4K,
    DType::Q5K,
    DType::Q6K,
];

fn close(got: &[f32], expected: &[f32], tolerance: f32, what: &str) {
    assert_eq!(got.len(), expected.len(), "{what}: lengths");
    for (i, (g, e)) in got.iter().zip(expected).enumerate() {
        assert!(
            (g - e).abs() <= tolerance * (1.0 + e.abs()),
            "{what}, element {i}: {g} vs {e}"
        );
    }
}

/// Every format decodes, row by row and whole, as the reference does;
/// also when the weight is split across buffers.
#[test]
fn weights_decode_as_the_reference() {
    let Some(gpu) = gpu() else { return };
    // Small buffers: 3 rows of the widest format per buffer.
    let gpu = gpu.with_buffer_most(3 * 2 * 53 * 4);
    let (rows, cols) = (7, 512);
    let ids = [6.0, 0.0, 3.0, 3.0, 5.0];
    for dtype in FORMATS {
        let bytes = weights(dtype, rows, cols);
        let mut expected = vec![0f32; rows * cols];
        quant::dequantize(dtype, &bytes, &mut expected);
        let weight = gpu.upload(dtype, rows, cols, &bytes);
        assert!(weight.parts.len() > 1, "{dtype:?}: split");
        let mut graph = Graph::new();
        let input = graph.input(Shape([1, 1, ids.len()]));
        let whole = graph.weight(&weight);
        let looked_up = graph.get_rows(&weight, input);
        graph.output(whole);
        graph.output(looked_up);
        let out = gpu.run(&graph, &[&ids]);
        close(&out[0], &expected, 1e-6, &format!("{dtype:?} whole"));
        let rows_expected: Vec<f32> = ids
            .iter()
            .flat_map(|&id| expected[id as usize * cols..][..cols].to_vec())
            .collect();
        close(&out[1], &rows_expected, 1e-6, &format!("{dtype:?} rows"));
    }
}

/// Products with every format, for a token, a few, and many (the tiled
/// kernel), against decoding the weights and multiplying in f32. Rows
/// that do not fill a workgroup or a tile, and weights split across
/// buffers.
#[test]
fn matmul_agrees_with_the_reference() {
    let Some(gpu) = gpu() else { return };
    let k = 512;
    // The weights whole, split across buffers, and without the matrix
    // units (the tiled fallback).
    let cases = [
        (37, false, gpu),
        (
            130,
            true,
            Gpu::new().unwrap().with_buffer_most(40 * 2 * 53 * 4),
        ),
        (37, false, Gpu::new().unwrap().without_coop()),
    ];
    for (n, split, gpu) in &cases {
        for dtype in FORMATS {
            let bytes = weights(dtype, *n, k);
            let mut w = vec![0f32; n * k];
            quant::dequantize(dtype, &bytes, &mut w);
            let weight = gpu.upload(dtype, *n, k, &bytes);
            assert_eq!(weight.parts.len() > 1, *split, "{dtype:?}: split");
            for m in [1, 3, 8, 9, 70] {
                let x: Vec<f32> = (0..m * k)
                    .map(|i| ((i * 7) % 23) as f32 / 23.0 - 0.5)
                    .collect();
                let dot = |f: fn(f32) -> f32| -> Vec<f32> {
                    (0..m)
                        .flat_map(|i| {
                            let (x, w) = (&x, &w);
                            (0..*n).map(move |j| {
                                (0..k).map(|l| f(x[i * k + l] * w[j * k + l])).sum::<f32>()
                            })
                        })
                        .collect()
                };
                let expected = dot(|v| v);
                let mut graph = Graph::new();
                let input = graph.input(Shape([1, m, k]));
                let y = graph.matmul(input, &weight);
                graph.output(y);
                let got = gpu.run(&graph, &[&x]).remove(0);
                let what = format!("{dtype:?}, {n} rows, {m} tokens, {}", gpu.name());
                if m > 8 && gpu.coop {
                    // The matrix units take x and w in f16: each product is
                    // off by up to about 2^-10 of itself, so the error is
                    // bounded by the sum of the products' magnitudes, not
                    // by the result (which may cancel to near zero).
                    let magnitude = dot(f32::abs);
                    for (i, ((g, e), a)) in got.iter().zip(&expected).zip(&magnitude).enumerate() {
                        assert!(
                            (g - e).abs() <= 2e-3 * (1.0 + a),
                            "{what}, element {i}: {g} vs {e} (of {a})"
                        );
                    }
                } else {
                    close(&got, &expected, 1e-4, &what);
                }
            }
        }
    }
}

/// The other operations give what the CPU backend gives.
#[test]
fn operations_agree_with_the_cpu() {
    let Some(gpu) = gpu() else { return };
    let cpu = Cpu::with(Level::Scalar, 1);
    let (heads, kv_heads, t, dim, capacity) = (4, 2, 5, 64, 16);
    let cached = 7;
    let values = |len: usize, seed: usize| -> Vec<f32> {
        (0..len)
            .map(|i| ((i * seed) % 101) as f32 / 101.0 - 0.5)
            .collect()
    };
    let x = values(heads * t * dim, 13);
    let row = values(dim, 29);
    let bias = values(4 * dim, 31);
    let keys_init = values(kv_heads * capacity * dim, 37);
    let values_init = values(kv_heads * capacity * dim, 41);

    // The same graph on both: every operation, on one input.
    fn build<'a, B: Backend>(
        g: &mut Graph<'a, B>,
        (heads, t, dim, cached): (usize, usize, usize, usize),
        keys: &'a B::Cache,
        values: &'a B::Cache,
    ) -> Vec<Var>
    where
        B::Weight: WeightInfo,
        B::Cache: CacheInfo,
    {
        let x = g.input(Shape([heads, t, dim]));
        let row = g.input(Shape([1, 1, dim]));
        let bias = g.input(Shape([heads, 1, dim]));
        let mut out = vec![
            g.add(x, row),
            g.mul(x, bias),
            g.scale(x, -1.5),
            g.silu(x),
            g.gelu(x),
            g.rms_norm(x, 1e-6),
            g.layer_norm(x, 1e-5),
            g.softmax(x, None),
            g.softmax(x, Some(2)),
            g.rope(x, 11, 10_000.0, true),
            g.rope(x, 11, 10_000.0, false),
            g.rows(x, 1, 3),
            g.swap_batch_rows(x),
        ];
        let kv = g.rows(x, 0, 2);
        let kv = g.reshape(kv, Shape([2, 4, dim]));
        let kv = g.rows(kv, 0, t.min(4));
        let k_written = g.write_cache(keys, kv, cached);
        let v_written = g.write_cache(values, kv, cached);
        out.push(k_written);
        out.push(v_written);
        let seen = cached + t.min(4);
        out.push(g.read_cache(keys, seen));
        out.push(g.attention(x, keys, values, seen, Some(cached), 0.125));
        out.push(g.attention(x, keys, values, seen, None, 0.125));
        let k = g.read_cache(keys, seen);
        let v = g.read_cache(values, seen);
        out.push(g.batch_matmul(x, k, true));
        let scores = g.batch_matmul(x, k, true);
        out.push(g.batch_matmul(scores, v, false));
        for &v in &out {
            g.output(v);
        }
        out
    }

    let shape = Shape([kv_heads, capacity, dim]);
    let run_cpu = {
        let (keys, cache_values) = (cpu.cache(shape), cpu.cache(shape));
        // Fill the caches through a graph, as a model does.
        let fill = |cache: &crate::cpu::CpuCache, init: &[f32]| {
            let mut g = Graph::new();
            let x = g.input(shape);
            g.write_cache(cache, x, 0);
            cpu.run(&g, &[init]);
        };
        fill(&keys, &keys_init);
        fill(&cache_values, &values_init);
        let mut g = Graph::new();
        build(&mut g, (heads, t, dim, cached), &keys, &cache_values);
        cpu.run(&g, &[&x, &row, &bias])
    };
    let run_gpu = {
        let (keys, cache_values) = (gpu.cache(shape), gpu.cache(shape));
        let fill = |cache: &GpuCache, init: &[f32]| {
            let mut g = Graph::new();
            let x = g.input(shape);
            g.write_cache(cache, x, 0);
            gpu.run(&g, &[init]);
        };
        fill(&keys, &keys_init);
        fill(&cache_values, &values_init);
        let mut g = Graph::new();
        build(&mut g, (heads, t, dim, cached), &keys, &cache_values);
        // Twice: the second run reuses the pooled buffers and bind groups.
        gpu.run(&g, &[&x, &row, &bias]);
        gpu.run(&g, &[&x, &row, &bias])
    };
    for (i, (g, c)) in run_gpu.iter().zip(&run_cpu).enumerate() {
        close(g, c, 1e-4, &format!("output {i}"));
    }

    // A cache copied into a larger one keeps its rows.
    let small = gpu.cache(shape);
    let mut g = Graph::new();
    let x = g.input(shape);
    g.write_cache(&small, x, 0);
    gpu.run(&g, &[&keys_init]);
    let large = gpu.cache(Shape([kv_heads, 2 * capacity, dim]));
    gpu.copy_cache(&small, &large, capacity);
    let mut g = Graph::new();
    let read = g.read_cache(&large, capacity);
    g.output(read);
    close(&gpu.run(&g, &[])[0], &keys_init, 0.0, "copied cache");
}

/// Attention to many cached rows, split into parts and merged, gives what
/// the CPU gives: when writing (a row of queries), a few rows, causal or
/// not.
#[test]
fn attention_in_parts_agrees_with_the_cpu() {
    let Some(gpu) = gpu() else { return };
    let cpu = Cpu::with(Level::Scalar, 1);
    let (heads, kv_heads, dim, capacity) = (8, 2, 128, 700);
    let shape = Shape([kv_heads, capacity, dim]);
    let init = |seed: usize| -> Vec<f32> {
        (0..shape.elems())
            .map(|i| ((i * seed) % 97) as f32 / 97.0 - 0.5)
            .collect()
    };
    let (keys_init, values_init) = (init(13), init(29));
    for (t, rows, causal) in [
        (1, 650, Some(649)),
        (1, 64, None),
        (3, 300, Some(297)),
        (2, 129, None),
    ] {
        let q: Vec<f32> = (0..heads * t * dim)
            .map(|i| ((i * 7) % 89) as f32 / 89.0 - 0.5)
            .collect();
        macro_rules! attend {
            ($backend:expr) => {{
                let backend = $backend;
                let (keys, values) = (backend.cache(shape), backend.cache(shape));
                for (cache, init) in [(&keys, &keys_init), (&values, &values_init)] {
                    let mut g = Graph::new();
                    let x = g.input(shape);
                    g.write_cache(cache, x, 0);
                    backend.run(&g, &[init]);
                }
                let mut g = Graph::new();
                let x = g.input(Shape([heads, t, dim]));
                let a = g.attention(x, &keys, &values, rows, causal, 0.09);
                g.output(a);
                backend.run(&g, &[&q]).remove(0)
            }};
        }
        let expected = attend!(&cpu);
        let got = attend!(&gpu);
        close(
            &got,
            &expected,
            1e-4,
            &format!("{t} queries to {rows} rows, causal {causal:?}"),
        );
    }
}

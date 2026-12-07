//! The CPU backend.
//!
//! Kernels are chosen once, when the backend is made, by the processor's
//! SIMD level ([`Level`]); one build runs on every x86-64 processor and
//! uses what each has.

mod exec;
mod kernels;
mod level;
mod pack;
mod pool;

use std::sync::Mutex;

pub use level::Level;

use crate::graph::{Graph, Shape};
use crate::{Backend, CacheInfo, DType, WeightInfo};

/// A weight, in its file format.
pub struct CpuWeight {
    dtype: DType,
    rows: usize,
    cols: usize,
    /// `rows` rows of `row_bytes` each, or tiles (`tiled`), in 8-byte
    /// words so that F32 weights can be read as f32 where they lie.
    words: Vec<u64>,
    /// The bytes of `words` in use.
    len: usize,
    row_bytes: usize,
    /// Whether the weights are tiled for this level's kernels (see
    /// [`pack`]) rather than in rows.
    tiled: bool,
}

impl CpuWeight {
    fn bytes(&self) -> &[u8] {
        // SAFETY: the words are plain memory, at least `len` bytes of it.
        unsafe { std::slice::from_raw_parts(self.words.as_ptr().cast::<u8>(), self.len) }
    }

    /// Row `row`'s bytes, of weights in rows.
    fn row(&self, row: usize) -> &[u8] {
        assert!(!self.tiled, "tiled weights have no rows");
        &self.bytes()[row * self.row_bytes..(row + 1) * self.row_bytes]
    }

    /// Decodes row `row` into `out`.
    fn dequantize_row(&self, row: usize, out: &mut [f32]) {
        if self.tiled {
            pack::unpack_row(self.dtype, self.cols, self.bytes(), row, out);
        } else {
            crate::quant::dequantize(self.dtype, self.row(row), out);
        }
    }

    /// All the values: where they lie for F32 weights, else decoded.
    fn values(&self) -> std::borrow::Cow<'_, [f32]> {
        if self.dtype == DType::F32 && !self.tiled {
            // SAFETY: any bytes are valid f32s, and the words are 8-byte
            // aligned, `len` bytes of them in use.
            let values = unsafe {
                std::slice::from_raw_parts(self.words.as_ptr().cast::<f32>(), self.len / 4)
            };
            return values.into();
        }
        let mut out = vec![0f32; self.rows * self.cols];
        for (row, out) in out.chunks_exact_mut(self.cols).enumerate() {
            self.dequantize_row(row, out);
        }
        out.into()
    }
}

impl WeightInfo for CpuWeight {
    fn dtype(&self) -> DType {
        self.dtype
    }

    fn dims(&self) -> (usize, usize) {
        (self.rows, self.cols)
    }
}

/// A cache, in f32.
pub struct CpuCache {
    shape: Shape,
    data: Mutex<Vec<f32>>,
}

impl CacheInfo for CpuCache {
    fn shape(&self) -> Shape {
        self.shape
    }
}

/// Runs graphs on the processor.
pub struct Cpu {
    kernels: &'static kernels::Kernels,
    pool: pool::Pool,
    /// Time per kind of operation, when `TENSOR_PROFILE` is set.
    profile: Option<Mutex<Profile>>,
    /// Buffers of values no longer needed, for the next ones: a pass
    /// through a model makes many values of the same few sizes, and new
    /// memory costs mapping and zeroing.
    buffers: Mutex<Vec<Vec<f32>>>,
}

/// Most buffers [`Cpu`] keeps for reuse.
const KEPT_BUFFERS: usize = 32;

/// Per kind of operation: how many ran, and for how long in all.
#[derive(Default)]
pub(super) struct Profile(std::collections::BTreeMap<&'static str, (u64, std::time::Duration)>);

impl Cpu {
    /// A backend using the best kernels this processor can run.
    pub fn new() -> Self {
        Self::with_level(Level::detect())
    }

    /// A backend using the kernels of `level`, or of the best level below
    /// it this processor has (for comparing levels).
    pub fn with_level(level: Level) -> Self {
        Self::with(level, pool::default_threads())
    }

    /// A backend using the kernels of `level` (as [`Cpu::with_level`])
    /// and `threads` threads in all.
    pub fn with(level: Level, threads: usize) -> Self {
        Self {
            kernels: kernels::Kernels::for_level(level.min(Level::detect())),
            pool: pool::Pool::new(threads.max(1)),
            profile: std::env::var_os("TENSOR_PROFILE").map(|_| Mutex::default()),
            buffers: Mutex::default(),
        }
    }

    /// An empty buffer with room for `len` values: the smallest kept one
    /// that fits, else a new one.
    fn buffer(&self, len: usize) -> Vec<f32> {
        let mut buffers = self.buffers.lock().expect("buffers");
        let best = buffers
            .iter()
            .enumerate()
            .filter(|(_, b)| b.capacity() >= len)
            .min_by_key(|(_, b)| b.capacity())
            .map(|(i, _)| i);
        match best {
            Some(i) => buffers.swap_remove(i),
            None => Vec::with_capacity(len),
        }
    }

    /// Keeps `buffer` for [`Cpu::buffer`], in place of the smallest kept
    /// one if there are many already.
    fn recycle(&self, mut buffer: Vec<f32>) {
        buffer.clear();
        let mut buffers = self.buffers.lock().expect("buffers");
        if buffers.len() >= KEPT_BUFFERS {
            let smallest = (0..buffers.len())
                .min_by_key(|&i| buffers[i].capacity())
                .expect("kept buffers");
            if buffers[smallest].capacity() >= buffer.capacity() {
                return;
            }
            buffers.swap_remove(smallest);
        }
        buffers.push(buffer);
    }

    /// With `TENSOR_PROFILE` set: the time each kind of operation took
    /// since the last call, longest first, one line each; and starts over.
    pub fn profile(&self) -> Option<String> {
        let mut profile = self.profile.as_ref()?.lock().expect("profile");
        let mut kinds: Vec<_> = std::mem::take(&mut profile.0).into_iter().collect();
        kinds.sort_by_key(|&(_, (_, time))| std::cmp::Reverse(time));
        let total: std::time::Duration = kinds.iter().map(|(_, (_, time))| *time).sum();
        let mut out = String::new();
        for (kind, (count, time)) in kinds {
            out += &format!(
                "{kind:<14} {count:>8} times {:>10.1} ms {:>5.1} %\n",
                time.as_secs_f64() * 1e3,
                100.0 * time.as_secs_f64() / total.as_secs_f64().max(1e-12)
            );
        }
        Some(out)
    }

    pub fn threads(&self) -> usize {
        self.pool.threads()
    }

    pub fn level(&self) -> Level {
        self.kernels.level
    }
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for Cpu {
    type Weight = CpuWeight;
    type Cache = CpuCache;

    fn upload(&self, dtype: DType, rows: usize, cols: usize, bytes: &[u8]) -> CpuWeight {
        let row_bytes = dtype
            .bytes(cols)
            .unwrap_or_else(|| panic!("{dtype:?}: {cols} columns are not whole blocks"));
        assert_eq!(bytes.len(), rows * row_bytes, "{dtype:?}: [{rows}, {cols}]");
        let tiled = self.kernels.tiles(dtype).is_some() && rows.is_multiple_of(pack::TILE_ROWS);
        let len = if tiled {
            pack::tiled_bytes(dtype, rows, cols)
        } else {
            bytes.len()
        };
        let mut words = vec![0u64; len.div_ceil(8)];
        // SAFETY: the words are plain memory, at least `len` bytes of it.
        let target =
            unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), len) };
        if tiled {
            pack::pack(dtype, rows, cols, bytes, target);
        } else {
            target.copy_from_slice(bytes);
        }
        CpuWeight {
            dtype,
            rows,
            cols,
            words,
            len,
            row_bytes,
            tiled,
        }
    }

    fn cache(&self, shape: Shape) -> CpuCache {
        CpuCache {
            shape,
            data: Mutex::new(vec![0.0; shape.elems()]),
        }
    }

    fn copy_cache(&self, from: &CpuCache, to: &CpuCache, rows: usize) {
        let ([b, from_rows, c], [to_b, to_rows, to_c]) = (from.shape.0, to.shape.0);
        assert!(
            b == to_b && c == to_c && rows <= from_rows && rows <= to_rows,
            "copying {rows} rows of {:?} into {:?}",
            from.shape,
            to.shape
        );
        let source = from.data.lock().expect("cache");
        let mut target = to.data.lock().expect("cache");
        for i in 0..b {
            target[i * to_rows * c..][..rows * c]
                .copy_from_slice(&source[i * from_rows * c..][..rows * c]);
        }
    }

    fn run(&self, graph: &Graph<'_, Self>, inputs: &[&[f32]]) -> Vec<Vec<f32>> {
        exec::run(self, graph, inputs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quant;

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
        if dtype == DType::F32 {
            let values: Vec<f32> = (0..rows * cols)
                .map(|i| ((i * 13) % 31) as f32 / 31.0 - 0.5)
                .collect();
            return values.iter().flat_map(|v| v.to_le_bytes()).collect();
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

    /// Every level's matrix product agrees with decoding the weights and
    /// multiplying in f32, for every format.
    #[test]
    fn matmul_agrees_at_every_level() {
        for n in [37, 48] {
            matmul_agrees(n);
        }
    }

    /// As [`matmul_agrees_at_every_level`], for `n` rows of weights: 48
    /// are tiled where a level has a kernel for tiles, 37 are not.
    fn matmul_agrees(n: usize) {
        let (k, m) = (512, 6);
        let x: Vec<f32> = (0..m * k)
            .map(|i| ((i * 7) % 23) as f32 / 23.0 - 0.5)
            .collect();
        for dtype in [
            DType::F32,
            DType::Q4_0,
            DType::Q8_0,
            DType::Q4K,
            DType::Q5K,
            DType::Q6K,
        ] {
            let bytes = weights(dtype, n, k);
            let mut w = vec![0f32; n * k];
            quant::dequantize(dtype, &bytes, &mut w);
            let expected: Vec<f32> = (0..m)
                .flat_map(|i| {
                    let (x, w) = (&x, &w);
                    (0..n).map(move |j| (0..k).map(|l| x[i * k + l] * w[j * k + l]).sum::<f32>())
                })
                .collect();
            // The size of the terms summed, which the rounding of the
            // activations to 8 bits is relative to.
            let magnitude: Vec<f32> = (0..m)
                .flat_map(|i| {
                    let (x, w) = (&x, &w);
                    (0..n).map(move |j| {
                        (0..k)
                            .map(|l| (x[i * k + l] * w[j * k + l]).abs())
                            .sum::<f32>()
                    })
                })
                .collect();
            for level in Level::ALL.into_iter().filter(|&l| l <= Level::detect()) {
                let cpu = Cpu::with(level, 4);
                let weight = cpu.upload(dtype, n, k, &bytes);
                let mut graph = Graph::new();
                let input = graph.input(Shape([1, m, k]));
                let y = graph.matmul(input, &weight);
                graph.output(y);
                let got = &cpu.run(&graph, &[&x])[0];
                for (index, (g, e)) in got.iter().zip(&expected).enumerate() {
                    // The activations are rounded to 8 bits for the
                    // quantized formats.
                    let tolerance = 0.01 * magnitude[index].max(1.0);
                    assert!(
                        (g - e).abs() <= tolerance,
                        "{dtype:?} at {level:?}, element {index}: {g} vs {e}"
                    );
                }
            }
        }
    }

    /// Tiled weights multiply to what the scalar kernels give for the same
    /// weights in rows, and their rows decode to the stored values.
    #[test]
    fn tiles_agree_with_rows() {
        let (n, k, m) = (48, 512, 6);
        let x: Vec<f32> = (0..m * k)
            .map(|i| ((i * 5) % 29) as f32 / 29.0 - 0.5)
            .collect();
        let ids = [0.0, 17.0, 47.0];
        for dtype in [DType::Q4K, DType::Q5K, DType::Q8_0, DType::Q6K] {
            let bytes = weights(dtype, n, k);
            let run = |level| {
                let cpu = Cpu::with(level, 2);
                let weight = cpu.upload(dtype, n, k, &bytes);
                let mut graph = Graph::new();
                let input = graph.input(Shape([1, m, k]));
                let rows = graph.input(Shape([1, 1, ids.len()]));
                let y = graph.matmul(input, &weight);
                let looked_up = graph.get_rows(&weight, rows);
                graph.output(y);
                graph.output(looked_up);
                (cpu.run(&graph, &[&x, &ids]), weight.tiled)
            };
            let (expected, _) = run(Level::Scalar);
            for level in Level::ALL.into_iter().filter(|&l| l <= Level::detect()) {
                let (got, tiled) = run(level);
                for (g, e) in got[0].iter().zip(&expected[0]) {
                    assert!(
                        (g - e).abs() <= 1e-4 * (e.abs() + 1.0),
                        "{dtype:?} at {level:?} (tiled: {tiled}): {g} vs {e}"
                    );
                }
                for (g, e) in got[1].iter().zip(&expected[1]) {
                    assert!(
                        (g - e).abs() <= 1e-6 * (e.abs() + 1.0),
                        "{dtype:?} rows at {level:?}: {g} vs {e}"
                    );
                }
            }
        }
    }

    /// The SIMD dot products give exactly what the scalar ones give, in
    /// the same integers: only the f32 sums of blocks may round apart.
    #[test]
    fn simd_dots_match_the_reference() {
        let (k, m) = (1024, 4);
        let x: Vec<f32> = (0..m * k)
            .map(|i| ((i * 11) % 37) as f32 / 37.0 - 0.5)
            .collect();
        for dtype in [DType::Q4_0, DType::Q8_0, DType::Q4K, DType::Q5K, DType::Q6K] {
            let w = weights(dtype, 1, k);
            let act = quant::activation_format(dtype).unwrap();
            let stride = act.bytes(k).unwrap();
            let mut xq = vec![0u8; m * stride];
            for (x, xq) in x.chunks_exact(k).zip(xq.chunks_exact_mut(stride)) {
                quant::quantize(act, x, xq);
            }
            let reference: Vec<f32> = xq
                .chunks_exact(stride)
                .map(|a| quant::dot_quantized(dtype, &w, a))
                .collect();
            for level in Level::ALL.into_iter().filter(|&l| l <= Level::detect()) {
                for count in 1..=m {
                    let mut got = vec![0f32; count];
                    kernels::Kernels::for_level(level)
                        .dot_quantized_for_test(dtype, &w, &xq, stride, &mut got);
                    for (got, reference) in got.iter().zip(&reference) {
                        assert!(
                            (got - reference).abs() <= 1e-4 * reference.abs().max(1.0),
                            "{dtype:?} at {level:?}, {count} rows: {got} vs {reference}"
                        );
                    }
                }
            }
        }
    }

    /// Every level encodes activations byte for byte as the reference
    /// does: ties, both signs of the largest magnitude, zero blocks.
    #[test]
    fn quantize_matches_the_reference() {
        let k = 1024;
        let mut x: Vec<f32> = (0..k)
            .map(|i| ((i as f32) * 0.618_034).sin() * 3.0)
            .collect();
        // Exact halves after scaling (Q8_0: amax 127 makes the scale 1).
        x[5] = 127.0;
        x[6] = 2.5;
        x[7] = -3.5;
        // A block whose largest magnitude comes negative first, then
        // positive; and a block of zeros.
        x[256] = -4.0;
        x[300] = 4.0;
        x[512..768].fill(0.0);
        for act in [DType::Q8_0, DType::Q8K] {
            let mut reference = vec![0u8; act.bytes(k).unwrap()];
            quant::quantize(act, &x, &mut reference);
            for level in Level::ALL.into_iter().filter(|&l| l <= Level::detect()) {
                let mut got = vec![0xaau8; reference.len()];
                kernels::Kernels::for_level(level).quantize(act, &x, &mut got);
                assert!(got == reference, "{act:?} at {level:?}");
            }
        }
    }

    /// The fused attention gives what its parts give: the products with
    /// the cached keys and values, the scale and the causal softmax. With
    /// grouped heads, rows after cached ones, and enough work to be split
    /// across threads.
    #[test]
    fn attention_is_its_parts() {
        let (heads, kv_heads, dim, capacity) = (8, 2, 64, 96);
        for (cached, t) in [(0, 1), (0, 37), (40, 1), (40, 23)] {
            let cpu = Cpu::with(Level::detect(), 4);
            let shape = Shape([kv_heads, capacity, dim]);
            let (keys, values) = (cpu.cache(shape), cpu.cache(shape));
            let seen = cached + t;
            let fill = |cache: &CpuCache, seed: usize| {
                let mut data = cache.data.lock().unwrap();
                for (i, v) in data.iter_mut().enumerate() {
                    *v = ((i * seed) % 97) as f32 / 97.0 - 0.5;
                }
            };
            fill(&keys, 13);
            fill(&values, 29);
            let q: Vec<f32> = (0..heads * t * dim)
                .map(|i| ((i * 7) % 89) as f32 / 89.0 - 0.5)
                .collect();
            let scale = 0.125;

            let mut graph = Graph::new();
            let x = graph.input(Shape([heads, t, dim]));
            let fused = graph.attention(x, &keys, &values, seen, Some(cached), scale);
            graph.output(fused);
            let k = graph.read_cache(&keys, seen);
            let v = graph.read_cache(&values, seen);
            let scores = graph.batch_matmul(x, k, true);
            let scores = graph.scale(scores, scale);
            let weights = graph.softmax(scores, Some(cached));
            let parts = graph.batch_matmul(weights, v, false);
            let parts = graph.swap_batch_rows(parts);
            let parts = graph.reshape(parts, Shape([1, t, heads * dim]));
            graph.output(parts);
            let out = cpu.run(&graph, &[&q]);
            for (a, b) in out[0].iter().zip(&out[1]) {
                assert!(
                    (a - b).abs() <= 1e-5,
                    "{cached} cached, {t} new: {a} vs {b}"
                );
            }
        }
    }

    /// A few operations on small values against hand-computed results.
    #[test]
    fn operations_compute_what_they_say() {
        let cpu = Cpu::with(Level::Scalar, 1);
        let mut graph = Graph::new();
        let x = graph.input(Shape([1, 2, 4]));
        let norm = graph.rms_norm(x, 0.0);
        let soft = graph.softmax(x, Some(1));
        let silu = graph.silu(x);
        let t = graph.swap_batch_rows(x);
        for v in [norm, soft, silu, t] {
            graph.output(v);
        }
        let input = [1.0, 2.0, 3.0, 4.0, -1.0, 0.0, 1.0, 2.0];
        let out = cpu.run(&graph, &[&input]);
        let rms = (30.0f32 / 4.0).sqrt();
        assert!((out[0][3] - 4.0 / rms).abs() < 1e-6);
        // Row 0 sees columns 0 and 1 (offset 1); row 1 sees 0..3.
        let e = [1f32.exp(), 2f32.exp()];
        assert!((out[1][0] - e[0] / (e[0] + e[1])).abs() < 1e-6);
        assert_eq!(out[1][2], 0.0);
        assert!(out[1][7] == 0.0 && out[1][6] > 0.0);
        assert!((out[2][0] - 1.0 / (1.0 + (-1.0f32).exp())).abs() < 1e-6);
        assert_eq!(out[3], input);
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;
    use crate::graph::Conv;

    fn upload(cpu: &Cpu, rows: usize, cols: usize, values: &[f32]) -> CpuWeight {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        cpu.upload(DType::F32, rows, cols, &bytes)
    }

    fn values(len: usize, seed: usize) -> Vec<f32> {
        (0..len)
            .map(|i| ((i * 7 + seed * 13) % 23) as f32 / 23.0 - 0.5)
            .collect()
    }

    /// A convolution as its definition says, one output at a time.
    #[allow(clippy::too_many_arguments)]
    fn reference(
        x: &[f32],
        [c, h, w]: [usize; 3],
        kernels: &[f32],
        bias: &[f32],
        outputs: usize,
        conv: Conv,
    ) -> Vec<f32> {
        let (kh, kw) = conv.kernel;
        let (oh, ow) = conv.output(h, w);
        let mut out = vec![0f32; outputs * oh * ow];
        for o in 0..outputs {
            for oy in 0..oh {
                for ox in 0..ow {
                    let mut sum = bias[o];
                    let inputs: Vec<usize> = if conv.depthwise {
                        vec![o]
                    } else {
                        (0..c).collect()
                    };
                    for (n, &i) in inputs.iter().enumerate() {
                        for ky in 0..kh {
                            for kx in 0..kw {
                                let y = (oy * conv.stride + ky) as isize - conv.padding as isize;
                                let xx = (ox * conv.stride + kx) as isize - conv.padding as isize;
                                if y < 0 || xx < 0 || y >= h as isize || xx >= w as isize {
                                    continue;
                                }
                                let k = kernels[((o * inputs.len() + n) * kh + ky) * kw + kx];
                                sum += k * x[(i * h + y as usize) * w + xx as usize];
                            }
                        }
                    }
                    out[(o * oh + oy) * ow + ox] = sum;
                }
            }
        }
        out
    }

    #[test]
    fn convolutions_compute_what_they_say() {
        let (c, h, w) = (3, 9, 7);
        let x = values(c * h * w, 1);
        for level in [Level::Scalar, Level::detect()] {
            let cpu = Cpu::with(level, 3);
            for (outputs, kernel, stride, padding, depthwise) in [
                (5, (3, 3), 1, 1, false),
                (4, (3, 3), 2, 1, false),
                (6, (1, 1), 1, 0, false),
                (2, (2, 3), 2, 0, false),
                (3, (3, 3), 1, 1, true),
                (3, (3, 3), 2, 1, true),
            ] {
                let conv = Conv {
                    kernel,
                    stride,
                    padding,
                    depthwise,
                };
                let k = if depthwise { 1 } else { c } * kernel.0 * kernel.1;
                let kernels = values(outputs * k, 2);
                let bias = values(outputs, 3);
                let (wk, wb) = (
                    upload(&cpu, outputs, k, &kernels),
                    upload(&cpu, 1, outputs, &bias),
                );
                let mut graph = Graph::new();
                let input = graph.input(Shape([c, h, w]));
                let out = graph.conv2d(input, &wk, Some(&wb), conv);
                graph.output(out);
                let got = cpu.run(&graph, &[&x]).remove(0);
                let want = reference(&x, [c, h, w], &kernels, &bias, outputs, conv);
                assert_eq!(got.len(), want.len(), "{conv:?}");
                for (g, w) in got.iter().zip(&want) {
                    assert!((g - w).abs() < 1e-4, "{conv:?}: {g} against {w}");
                }
            }
        }
    }

    #[test]
    fn activations_pools_and_upsampling() {
        let cpu = Cpu::new();
        let x = vec![
            -1.0, 2.0, -3.0, 4.0, //
            5.0, -6.0, 7.0, -8.0, //
            0.5, 0.25, -0.5, 9.0, //
            1.0, 1.0, 1.0, 1.0, //
            //
            -2.0, -2.0, -2.0, -2.0, //
            -1.0, -1.0, -1.0, -1.0, //
            3.0, 3.0, 3.0, 3.0, //
            -4.0, 0.0, 0.0, 0.0,
        ];
        let slope = upload(&cpu, 1, 2, &[0.5, 0.25]);
        let (scale, shift) = (
            upload(&cpu, 1, 2, &[2.0, -1.0]),
            upload(&cpu, 1, 2, &[1.0, 0.5]),
        );
        let mut graph = Graph::new();
        let input = graph.input(Shape([2, 4, 4]));
        let relu = graph.relu(input);
        let prelu = graph.prelu(input, &slope);
        let pooled = graph.max_pool2d(input, 2, 2);
        let up = graph.upsample(pooled, 2);
        let affine = graph.channel_affine(input, &scale, &shift);
        let sigmoid = graph.sigmoid(input);
        for v in [relu, prelu, pooled, up, affine, sigmoid] {
            graph.output(v);
        }
        let out = cpu.run(&graph, &[&x]);
        assert_eq!(out[0][..4], [0.0, 2.0, 0.0, 4.0]);
        assert_eq!(out[1][..4], [-0.5, 2.0, -1.5, 4.0]);
        assert_eq!(out[1][16..20], [-0.5, -0.5, -0.5, -0.5]);
        assert_eq!(out[2], [5.0, 7.0, 1.0, 9.0, -1.0, -1.0, 3.0, 3.0]);
        assert_eq!(graph.shape(up), Shape([2, 4, 4]));
        assert_eq!(out[3][..8], [5.0, 5.0, 7.0, 7.0, 5.0, 5.0, 7.0, 7.0]);
        assert_eq!(out[3][28..32], [3.0, 3.0, 3.0, 3.0]);
        assert_eq!(out[4][..2], [-1.0, 5.0]);
        assert_eq!(out[4][16..18], [2.5, 2.5]);
        assert!((out[5][1] - 1.0 / (1.0 + (-2.0f32).exp())).abs() < 1e-6);
    }
}

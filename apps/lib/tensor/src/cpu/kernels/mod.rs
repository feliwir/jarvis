//! The numeric kernels, by SIMD level.
//!
//! Each level has a table of kernels ([`Kernels`]), chosen once when the
//! backend is made, so no kernel decides anything per call. The kernels
//! live by architecture, a file per instruction set: [`scalar`] for any
//! processor, `x86/avx2.rs` and `x86/avx512.rs`. A level without its own
//! kernel for something uses the one of the level below it.
//!
//! Every SIMD kernel computes what its reference in [`crate::quant`]
//! computes, in the same integers, so results agree to f32 rounding.

mod scalar;
#[cfg(target_arch = "x86_64")]
mod x86;

use super::pack::TILE_ROWS;
use super::{CpuWeight, Level};
use crate::{DType, quant};

/// The dot product of two f32 rows.
type DotF32 = unsafe fn(&[f32], &[f32]) -> f32;
/// `y += a × x`, element by element.
type Axpy = unsafe fn(a: f32, x: &[f32], y: &mut [f32]);
/// The dot products of a row of weights `w` with `out.len()` rows of
/// activations (1 to [`ROWS`]) in the weights'
/// [`quant::activation_format`], starting at `a`, `stride` bytes apart.
type DotQuantized = unsafe fn(w: &[u8], a: &[u8], stride: usize, out: &mut [f32]);

/// Rows of f32 values (whole blocks) encoded as activations of one format.
type Quantize = unsafe fn(values: &[f32], out: &mut [u8]);

/// The products of a strip of tiled weights (see [`super::pack`]) with
/// `out.len()` rows of activations (1 to [`ROWS`]), as for
/// [`DotQuantized`]: 16 outputs per row of activations.
type TileProduct = unsafe fn(strip: &[u8], a: &[u8], stride: usize, out: &mut [[f32; 16]]);

/// The most rows of activations a quantized kernel takes at once.
const ROWS: usize = 4;

/// Rows of weights computed together against the same rows of
/// activations, so both stay in the first-level cache.
const WEIGHT_TILE: usize = 16;

/// The kernels of one level.
pub(super) struct Kernels {
    pub(super) level: Level,
    dot_f32: DotF32,
    axpy: Axpy,
    q4_0: DotQuantized,
    q8_0: DotQuantized,
    q4k: DotQuantized,
    q5k: DotQuantized,
    q6k: DotQuantized,
    /// Kernels for tiled weights; the formats without one stay in rows.
    q4k_tiles: Option<TileProduct>,
    q8_0_tiles: Option<TileProduct>,
    q5k_tiles: Option<TileProduct>,
    q6k_tiles: Option<TileProduct>,
    quantize_q8_0: Quantize,
    quantize_q8k: Quantize,
}

static SCALAR: Kernels = Kernels {
    level: Level::Scalar,
    dot_f32: scalar::dot_f32,
    axpy: scalar::axpy,
    q4_0: scalar::q4_0,
    q8_0: scalar::q8_0,
    q4k: scalar::q4k,
    q5k: scalar::q5k,
    q6k: scalar::q6k,
    q4k_tiles: None,
    q8_0_tiles: None,
    q5k_tiles: None,
    q6k_tiles: None,
    quantize_q8_0: scalar::quantize_q8_0,
    quantize_q8k: scalar::quantize_q8k,
};

/// No SSE4.1 kernels yet: the scalar ones.
static SSE41: Kernels = Kernels {
    level: Level::Sse41,
    ..SCALAR
};

#[cfg(target_arch = "x86_64")]
static AVX2: Kernels = Kernels {
    level: Level::Avx2,
    dot_f32: x86::avx2::dot_f32_avx2,
    axpy: x86::avx2::axpy_avx2,
    q4_0: x86::avx2::q4_0_avx2,
    q8_0: x86::avx2::q8_0_avx2,
    q4k: x86::avx2::q4k_avx2,
    q5k: scalar::q5k,
    q6k: x86::avx2::q6k_avx2,
    q4k_tiles: Some(x86::avx2::q4k_tiles_avx2),
    q8_0_tiles: Some(x86::avx2::q8_0_tiles_avx2),
    q5k_tiles: Some(x86::avx2::q5k_tiles_avx2),
    q6k_tiles: Some(x86::avx2::q6k_tiles_avx2),
    quantize_q8_0: x86::avx2::quantize_q8_0_avx2,
    quantize_q8k: x86::avx2::quantize_q8k_avx2,
};

#[cfg(target_arch = "x86_64")]
static AVX512: Kernels = Kernels {
    level: Level::Avx512,
    dot_f32: x86::avx512::dot_f32_avx512,
    ..AVX2
};

#[cfg(target_arch = "x86_64")]
static AVX512_VNNI: Kernels = Kernels {
    level: Level::Avx512Vnni,
    q4k: x86::avx512::q4k_vnni,
    q6k: x86::avx512::q6k_vnni,
    q4k_tiles: Some(x86::avx512::q4k_tiles_vnni),
    q8_0_tiles: Some(x86::avx512::q8_0_tiles_vnni),
    q5k_tiles: Some(x86::avx512::q5k_tiles_vnni),
    q6k_tiles: Some(x86::avx512::q6k_tiles_vnni),
    ..AVX512
};

impl Kernels {
    /// The kernels of `level`.
    ///
    /// # Panics
    /// If this processor does not have `level`: the tables of the SIMD
    /// levels may only be used where their instructions exist.
    pub(super) fn for_level(level: Level) -> &'static Kernels {
        assert!(
            level <= Level::detect(),
            "{level:?} is beyond this processor"
        );
        match level {
            Level::Scalar => &SCALAR,
            Level::Sse41 => &SSE41,
            #[cfg(target_arch = "x86_64")]
            Level::Avx2 => &AVX2,
            #[cfg(target_arch = "x86_64")]
            Level::Avx512 => &AVX512,
            #[cfg(target_arch = "x86_64")]
            Level::Avx512Vnni => &AVX512_VNNI,
            #[cfg(not(target_arch = "x86_64"))]
            _ => &SCALAR,
        }
    }

    pub(super) fn axpy(&self, a: f32, x: &[f32], y: &mut [f32]) {
        assert_eq!(x.len(), y.len());
        // SAFETY: as in `Kernels::dot`.
        unsafe { (self.axpy)(a, x, y) }
    }

    pub(super) fn dot(&self, a: &[f32], b: &[f32]) -> f32 {
        debug_assert_eq!(a.len(), b.len());
        // SAFETY: the table is only had for a level this processor has
        // (`for_level`).
        unsafe { (self.dot_f32)(a, b) }
    }

    /// The dot products of a quantized row with `out.len()` rows of
    /// activations, for the tests.
    #[cfg(test)]
    pub(super) fn dot_quantized_for_test(
        &self,
        dtype: DType,
        w: &[u8],
        a: &[u8],
        stride: usize,
        out: &mut [f32],
    ) {
        let dot = self.dot_quantized(dtype).expect("a quantized format");
        // SAFETY: as in `Kernels::dot`.
        unsafe { dot(w, a, stride, out) }
    }

    /// Encodes `values` (whole blocks) as activations of `dtype`
    /// ([`DType::Q8_0`] or [`DType::Q8K`]), as [`quant::quantize`] does.
    pub(super) fn quantize(&self, dtype: DType, values: &[f32], out: &mut [u8]) {
        let quantize = match dtype {
            DType::Q8_0 => self.quantize_q8_0,
            DType::Q8K => self.quantize_q8k,
            other => panic!("activations as {other:?}"),
        };
        assert_eq!(dtype.bytes(values.len()), Some(out.len()), "lengths");
        // SAFETY: as in `Kernels::dot`.
        unsafe { quantize(values, out) }
    }

    /// The kernel for tiled weights of `dtype`, if this level has one: the
    /// weights of `dtype` are then tiled when uploaded.
    pub(super) fn tiles(&self, dtype: DType) -> Option<TileProduct> {
        match dtype {
            DType::Q4K => self.q4k_tiles,
            DType::Q8_0 => self.q8_0_tiles,
            DType::Q5K => self.q5k_tiles,
            DType::Q6K => self.q6k_tiles,
            _ => None,
        }
    }

    /// The dot product kernel for weights of `dtype`, if it is quantized.
    fn dot_quantized(&self, dtype: DType) -> Option<DotQuantized> {
        match dtype {
            DType::Q4_0 => Some(self.q4_0),
            DType::Q8_0 => Some(self.q8_0),
            DType::Q4K => Some(self.q4k),
            DType::Q5K => Some(self.q5k),
            DType::Q6K => Some(self.q6k),
            DType::F32 | DType::F16 | DType::BF16 | DType::Q8K => None,
        }
    }
}

/// The units [`matmul_part`] splits a product with `weight` into: its
/// strips of 16 rows if it is tiled, else its rows.
pub(super) fn matmul_units(weight: &CpuWeight) -> usize {
    if weight.tiled {
        weight.rows / TILE_ROWS
    } else {
        weight.rows
    }
}

/// `out [m, n] = x [m, k] × weightᵀ`, `weight` being `[n, k]` in its own
/// format, for the [`matmul_units`] `units` of weights only (the rest of
/// `out` is left alone).
pub(super) fn matmul_part(
    kernels: &Kernels,
    weight: &CpuWeight,
    x: &Prepared,
    units: std::ops::Range<usize>,
    out: &Out<f32>,
) {
    let n = weight.rows;
    if weight.tiled {
        let Prepared::Quantized {
            rows: xs,
            row_bytes,
        } = x
        else {
            panic!("quantized activations for tiled weights");
        };
        let product = kernels
            .tiles(weight.dtype)
            .expect("a kernel for tiled weights");
        let strip_bytes = weight.bytes().len() / (weight.rows / TILE_ROWS);
        let m = xs.len() / row_bytes;
        for s in units {
            let strip = &weight.bytes()[s * strip_bytes..(s + 1) * strip_bytes];
            for i in (0..m).step_by(ROWS) {
                let count = (m - i).min(ROWS);
                let a = &xs[i * row_bytes..(i + count) * row_bytes];
                let mut sums = [[0f32; TILE_ROWS]; ROWS];
                // SAFETY: as in `Kernels::dot`.
                unsafe { product(strip, a, *row_bytes, &mut sums[..count]) };
                for (r, sums) in sums[..count].iter().enumerate() {
                    let at = (i + r) * n + s * TILE_ROWS;
                    out.write(at, sums);
                }
            }
        }
        return;
    }
    let rows = units;
    match x {
        Prepared::Quantized {
            rows: xs,
            row_bytes,
        } => {
            let m = xs.len() / row_bytes;
            let dot = kernels
                .dot_quantized(weight.dtype)
                .expect("quantized activations for quantized weights");
            let mut start = rows.start;
            while start < rows.end {
                let tile = start..(start + WEIGHT_TILE).min(rows.end);
                for i in (0..m).step_by(ROWS) {
                    let count = (m - i).min(ROWS);
                    let a = &xs[i * row_bytes..(i + count) * row_bytes];
                    for j in tile.clone() {
                        let mut sums = [0f32; ROWS];
                        // SAFETY: as in `Kernels::dot`.
                        unsafe { dot(weight.row(j), a, *row_bytes, &mut sums[..count]) };
                        for (r, &sum) in sums[..count].iter().enumerate() {
                            out.set((i + r) * n + j, sum);
                        }
                    }
                }
                start = tile.end;
            }
        }
        Prepared::Plain(xs) => {
            let k = weight.cols;
            let m = xs.len() / k;
            let mut row = vec![0f32; k];
            for j in rows {
                let w = match weight.dtype {
                    DType::F32 => bytemuck_f32(weight.row(j)),
                    _ => {
                        quant::dequantize(weight.dtype, weight.row(j), &mut row);
                        &row
                    }
                };
                for i in 0..m {
                    out.set(i * n + j, kernels.dot(&xs[i * k..(i + 1) * k], w));
                }
            }
        }
    }
}

/// An output several threads write at once, each to its own elements.
pub(super) struct Out<T> {
    start: *mut T,
    len: usize,
}

// SAFETY: threads write disjoint elements (see `Out::set` and
// `Out::part`), and the buffer outlives the split that writes it.
unsafe impl<T: Send> Sync for Out<T> {}

impl<T> Out<T> {
    pub(super) fn new(buffer: &mut [T]) -> Self {
        Self {
            start: buffer.as_mut_ptr(),
            len: buffer.len(),
        }
    }

    /// An output not yet written: only [`Out::set`] and [`Out::write`]
    /// may be used on it.
    pub(super) fn uninit(buffer: &mut [std::mem::MaybeUninit<T>]) -> Self {
        Self {
            start: buffer.as_mut_ptr().cast(),
            len: buffer.len(),
        }
    }

    /// Writes `values` at `at`, as [`Out::set`] each, and returns them
    /// where they now are, to be changed further.
    #[allow(clippy::mut_from_ref)]
    pub(super) fn write(&self, at: usize, values: &[T]) -> &mut [T]
    where
        T: Copy,
    {
        assert!(at <= self.len && values.len() <= self.len - at);
        // SAFETY: in bounds, and this thread's alone; `values` is not in
        // the output. Once copied, the elements are initialized.
        unsafe {
            let start = self.start.add(at);
            std::ptr::copy_nonoverlapping(values.as_ptr(), start, values.len());
            std::slice::from_raw_parts_mut(start, values.len())
        }
    }

    /// Writes element `index`. No other thread writes it during the same
    /// split: each computes its own rows of weights, and so its own
    /// columns of the output.
    fn set(&self, index: usize, value: T) {
        assert!(index < self.len);
        // SAFETY: in bounds, and written by this thread alone.
        unsafe { self.start.add(index).write(value) };
    }

    /// The elements `range`, which no other thread touches during the
    /// same split. Not for an [`Out::uninit`].
    #[allow(clippy::mut_from_ref)]
    pub(super) fn part(&self, range: std::ops::Range<usize>) -> &mut [T] {
        assert!(range.start <= range.end && range.end <= self.len);
        // SAFETY: in bounds; this thread's alone (see above).
        unsafe { std::slice::from_raw_parts_mut(self.start.add(range.start), range.len()) }
    }
}

/// F32 weights as f32, where they are aligned for it; else decoded.
fn bytemuck_f32(bytes: &[u8]) -> &[f32] {
    // SAFETY: any bytes are valid f32s; the alignment is checked, and the
    // weights' buffers are allocated as f32 (see `Cpu::upload`).
    let (head, values, tail) = unsafe { bytes.align_to::<f32>() };
    assert!(
        head.is_empty() && tail.is_empty(),
        "f32 weights not aligned"
    );
    values
}

/// Activations made ready for a weight format: quantized for the
/// quantized formats, as they are for the others.
pub(super) enum Prepared {
    Quantized { rows: Vec<u8>, row_bytes: usize },
    Plain(Vec<f32>),
}

/// Prepares `x` (rows of `k`) for products with weights of `dtype`,
/// quantizing its rows on all of `pool`'s threads.
pub(super) fn prepare(
    kernels: &Kernels,
    dtype: DType,
    x: &[f32],
    k: usize,
    pool: &super::pool::Pool,
) -> Prepared {
    match quant::activation_format(dtype) {
        Some(act) => {
            let row_bytes = act.bytes(k).expect("whole blocks");
            let m = x.len() / k;
            let mut rows = vec![0u8; m * row_bytes];
            let shared = Out::new(&mut rows);
            let quantize = |range: std::ops::Range<usize>| {
                let out = shared.part(range.start * row_bytes..range.end * row_bytes);
                let values = &x[range.start * k..range.end * k];
                for (values, out) in values.chunks_exact(k).zip(out.chunks_exact_mut(row_bytes)) {
                    kernels.quantize(act, values, out);
                }
            };
            if m == 1 {
                quantize(0..1);
            } else {
                pool.split(m, quantize);
            }
            Prepared::Quantized { rows, row_bytes }
        }
        None => Prepared::Plain(x.to_vec()),
    }
}

//! Plain Rust kernels, for any processor: the reference implementations
//! in [`crate::quant`], in the dispatch table's shape.
//!
//! # Safety
//! None of these needs anything of the processor; they are `unsafe fn`
//! only to share the table's type with the SIMD kernels.

use crate::{DType, quant};

pub(super) unsafe fn dot_f32(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

pub(super) unsafe fn axpy(a: f32, x: &[f32], y: &mut [f32]) {
    for (y, x) in y.iter_mut().zip(x) {
        *y += a * x;
    }
}

/// The products of `w` with the `out.len()` rows of activations at `a`,
/// `stride` bytes apart.
fn by_rows(dtype: DType, w: &[u8], a: &[u8], stride: usize, out: &mut [f32]) {
    for (i, out) in out.iter_mut().enumerate() {
        *out = quant::dot_quantized(dtype, w, &a[i * stride..(i + 1) * stride]);
    }
}

pub(super) unsafe fn q4_0(w: &[u8], a: &[u8], stride: usize, out: &mut [f32]) {
    by_rows(DType::Q4_0, w, a, stride, out);
}

pub(super) unsafe fn q8_0(w: &[u8], a: &[u8], stride: usize, out: &mut [f32]) {
    by_rows(DType::Q8_0, w, a, stride, out);
}

pub(super) unsafe fn q4k(w: &[u8], a: &[u8], stride: usize, out: &mut [f32]) {
    by_rows(DType::Q4K, w, a, stride, out);
}

pub(super) unsafe fn q5k(w: &[u8], a: &[u8], stride: usize, out: &mut [f32]) {
    by_rows(DType::Q5K, w, a, stride, out);
}

pub(super) unsafe fn q6k(w: &[u8], a: &[u8], stride: usize, out: &mut [f32]) {
    by_rows(DType::Q6K, w, a, stride, out);
}

pub(super) unsafe fn quantize_q8_0(values: &[f32], out: &mut [u8]) {
    quant::quantize(DType::Q8_0, values, out);
}

pub(super) unsafe fn quantize_q8k(values: &[f32], out: &mut [u8]) {
    quant::quantize(DType::Q8K, values, out);
}

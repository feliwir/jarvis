//! The quantized formats, element by element: the reference every faster
//! kernel is checked against. Layouts and arithmetic are llama.cpp's
//! (`ggml-quants.c`), so that GGUF files mean what they meant there.

use half::{bf16, f16};

use crate::DType;

fn f16_at(bytes: &[u8], at: usize) -> f32 {
    f16::from_le_bytes([bytes[at], bytes[at + 1]]).to_f32()
}

/// Decodes `out.len()` elements of `dtype` from `bytes`, which holds
/// exactly their blocks.
///
/// # Panics
/// If the lengths do not match whole blocks.
pub fn dequantize(dtype: DType, bytes: &[u8], out: &mut [f32]) {
    assert_eq!(
        dtype.bytes(out.len()),
        Some(bytes.len()),
        "{dtype:?}: lengths"
    );
    let (elems, size) = (dtype.block_elems(), dtype.block_bytes());
    for (block, out) in bytes.chunks_exact(size).zip(out.chunks_exact_mut(elems)) {
        match dtype {
            DType::F32 => out[0] = f32::from_le_bytes(block.try_into().expect("4 bytes")),
            DType::F16 => out[0] = f16_at(block, 0),
            DType::BF16 => out[0] = bf16::from_le_bytes([block[0], block[1]]).to_f32(),
            DType::Q4_0 => dequantize_q4_0(block, out),
            DType::Q8_0 => dequantize_q8_0(block, out),
            DType::Q4K => dequantize_q4k(block, out),
            DType::Q5K => dequantize_q5k(block, out),
            DType::Q6K => dequantize_q6k(block, out),
            DType::Q8K => dequantize_q8k(block, out),
        }
    }
}

fn dequantize_q4_0(block: &[u8], out: &mut [f32]) {
    let d = f16_at(block, 0);
    let qs = &block[2..18];
    for (j, &q) in qs.iter().enumerate() {
        out[j] = ((q & 0x0f) as i32 - 8) as f32 * d;
        out[j + 16] = ((q >> 4) as i32 - 8) as f32 * d;
    }
}

fn dequantize_q8_0(block: &[u8], out: &mut [f32]) {
    let d = f16_at(block, 0);
    for (o, &q) in out.iter_mut().zip(&block[2..34]) {
        *o = q as i8 as f32 * d;
    }
}

/// The scale and minimum of group `j` (of 8) of a Q4_K or Q5_K block, from
/// its 12 packed bytes of 6-bit values.
pub fn scale_min_k4(j: usize, scales: &[u8]) -> (u8, u8) {
    if j < 4 {
        (scales[j] & 63, scales[j + 4] & 63)
    } else {
        (
            (scales[j + 4] & 0x0f) | ((scales[j - 4] >> 6) << 4),
            (scales[j + 4] >> 4) | ((scales[j] >> 6) << 4),
        )
    }
}

fn dequantize_q4k(block: &[u8], out: &mut [f32]) {
    let d = f16_at(block, 0);
    let dmin = f16_at(block, 2);
    let scales = &block[4..16];
    let qs = &block[16..144];
    for chunk in 0..4 {
        let (sc1, m1) = scale_min_k4(2 * chunk, scales);
        let (sc2, m2) = scale_min_k4(2 * chunk + 1, scales);
        let (d1, m1) = (d * sc1 as f32, dmin * m1 as f32);
        let (d2, m2) = (d * sc2 as f32, dmin * m2 as f32);
        let q = &qs[32 * chunk..32 * chunk + 32];
        let out = &mut out[64 * chunk..64 * chunk + 64];
        for l in 0..32 {
            out[l] = d1 * (q[l] & 0x0f) as f32 - m1;
            out[l + 32] = d2 * (q[l] >> 4) as f32 - m2;
        }
    }
}

fn dequantize_q5k(block: &[u8], out: &mut [f32]) {
    let d = f16_at(block, 0);
    let dmin = f16_at(block, 2);
    let scales = &block[4..16];
    let qh = &block[16..48];
    let qs = &block[48..176];
    for chunk in 0..4 {
        let (sc1, m1) = scale_min_k4(2 * chunk, scales);
        let (sc2, m2) = scale_min_k4(2 * chunk + 1, scales);
        let (d1, m1) = (d * sc1 as f32, dmin * m1 as f32);
        let (d2, m2) = (d * sc2 as f32, dmin * m2 as f32);
        let (u1, u2) = (1u8 << (2 * chunk), 2u8 << (2 * chunk));
        let q = &qs[32 * chunk..32 * chunk + 32];
        let out = &mut out[64 * chunk..64 * chunk + 64];
        for l in 0..32 {
            let high1 = if qh[l] & u1 != 0 { 16 } else { 0 };
            let high2 = if qh[l] & u2 != 0 { 16 } else { 0 };
            out[l] = d1 * ((q[l] & 0x0f) + high1) as f32 - m1;
            out[l + 32] = d2 * ((q[l] >> 4) + high2) as f32 - m2;
        }
    }
}

fn dequantize_q6k(block: &[u8], out: &mut [f32]) {
    let ql = &block[0..128];
    let qh = &block[128..192];
    let scales = &block[192..208];
    let d = f16_at(block, 208);
    for half in 0..2 {
        let ql = &ql[64 * half..];
        let qh = &qh[32 * half..];
        let sc = &scales[8 * half..];
        let out = &mut out[128 * half..128 * half + 128];
        for l in 0..32 {
            let is = l / 16;
            let q1 = ((ql[l] & 0x0f) | ((qh[l] & 3) << 4)) as i32 - 32;
            let q2 = ((ql[l + 32] & 0x0f) | (((qh[l] >> 2) & 3) << 4)) as i32 - 32;
            let q3 = ((ql[l] >> 4) | (((qh[l] >> 4) & 3) << 4)) as i32 - 32;
            let q4 = ((ql[l + 32] >> 4) | (((qh[l] >> 6) & 3) << 4)) as i32 - 32;
            out[l] = d * (sc[is] as i8 as f32) * q1 as f32;
            out[l + 32] = d * (sc[is + 2] as i8 as f32) * q2 as f32;
            out[l + 64] = d * (sc[is + 4] as i8 as f32) * q3 as f32;
            out[l + 96] = d * (sc[is + 6] as i8 as f32) * q4 as f32;
        }
    }
}

fn dequantize_q8k(block: &[u8], out: &mut [f32]) {
    let d = f32::from_le_bytes(block[0..4].try_into().expect("4 bytes"));
    for (o, &q) in out.iter_mut().zip(&block[4..260]) {
        *o = q as i8 as f32 * d;
    }
}

/// Encodes `values` (whole blocks) as `dtype`, for the formats activations
/// are turned into before a quantized matrix product: [`DType::Q8_0`] and
/// [`DType::Q8K`]. Also F32, F16 and BF16.
///
/// # Panics
/// For other formats, or lengths that are not whole blocks.
pub fn quantize(dtype: DType, values: &[f32], out: &mut [u8]) {
    assert_eq!(
        dtype.bytes(values.len()),
        Some(out.len()),
        "{dtype:?}: lengths"
    );
    let (elems, size) = (dtype.block_elems(), dtype.block_bytes());
    for (values, block) in values.chunks_exact(elems).zip(out.chunks_exact_mut(size)) {
        match dtype {
            DType::F32 => block.copy_from_slice(&values[0].to_le_bytes()),
            DType::F16 => block.copy_from_slice(&f16::from_f32(values[0]).to_le_bytes()),
            DType::BF16 => block.copy_from_slice(&bf16::from_f32(values[0]).to_le_bytes()),
            DType::Q8_0 => {
                let amax = values.iter().fold(0f32, |m, v| m.max(v.abs()));
                let d = amax / 127.0;
                let id = if d != 0.0 { 1.0 / d } else { 0.0 };
                block[0..2].copy_from_slice(&f16::from_f32(d).to_le_bytes());
                for (q, &v) in block[2..34].iter_mut().zip(values) {
                    *q = round_small(v * id).clamp(-128, 127) as i8 as u8;
                }
            }
            DType::Q8K => {
                // The sign of the largest value is kept: llama.cpp scales
                // so that it maps to -128 or 127 exactly.
                let max = values
                    .iter()
                    .fold(0f32, |m, &v| if v.abs() > m.abs() { v } else { m });
                if max == 0.0 {
                    block.fill(0);
                    continue;
                }
                let iscale = -128.0 / max;
                block[0..4].copy_from_slice(&(1.0 / iscale).to_le_bytes());
                let mut qs = [0i8; 256];
                for (q, &v) in qs.iter_mut().zip(values) {
                    *q = round_small(iscale * v).min(127) as i8;
                }
                for (b, &q) in block[4..260].iter_mut().zip(&qs) {
                    *b = q as u8;
                }
                for (j, sum) in qs.as_chunks::<16>().0.iter().enumerate() {
                    let sum: i16 = sum.iter().map(|&q| q as i16).sum();
                    block[260 + 2 * j..262 + 2 * j].copy_from_slice(&sum.to_le_bytes());
                }
            }
            other => panic!("quantizing to {other:?} is not supported"),
        }
    }
}

/// `v` rounded half away from zero, as [`f32::round`], for `|v|` well
/// within `i32`. `f32::round` is a call into libm on the baseline x86-64
/// target, one per value; this is a conversion and a comparison, and
/// exact: `v` less its integer part is.
pub(crate) fn round_small(v: f32) -> i32 {
    let whole = v as i32;
    let rest = v - whole as f32;
    whole + (rest >= 0.5) as i32 - (rest <= -0.5) as i32
}

/// The format a weight format's rows are multiplied against: activations
/// are quantized to it first, so the products are of small integers.
/// `None` for the plain formats, which multiply in f32.
pub fn activation_format(weights: DType) -> Option<DType> {
    match weights {
        DType::Q4_0 | DType::Q8_0 => Some(DType::Q8_0),
        DType::Q4K | DType::Q5K | DType::Q6K => Some(DType::Q8K),
        DType::F32 | DType::F16 | DType::BF16 | DType::Q8K => None,
    }
}

fn i16_at(bytes: &[u8], at: usize) -> i32 {
    i16::from_le_bytes([bytes[at], bytes[at + 1]]) as i32
}

/// The dot product of a row of weights (`dtype`) and a row of
/// activations in [`activation_format`]`(dtype)`, block by block in
/// integers, as llama.cpp's reference kernels compute it. The SIMD kernels
/// compute the same sums.
pub fn dot_quantized(dtype: DType, weights: &[u8], activations: &[u8]) -> f32 {
    let size = dtype.block_bytes();
    let act = activation_format(dtype).expect("a quantized format");
    let act_size = act.block_bytes();
    let blocks = weights.len() / size;
    let mut sum = 0f32;
    for i in 0..blocks {
        let w = &weights[i * size..(i + 1) * size];
        let a = &activations[i * act_size..(i + 1) * act_size];
        sum += match dtype {
            DType::Q8_0 => {
                let dot: i32 = w[2..34]
                    .iter()
                    .zip(&a[2..34])
                    .map(|(&x, &y)| x as i8 as i32 * y as i8 as i32)
                    .sum();
                f16_at(w, 0) * f16_at(a, 0) * dot as f32
            }
            DType::Q4_0 => {
                let q8 = &a[2..34];
                let mut dot = 0i32;
                for (j, &q) in w[2..18].iter().enumerate() {
                    dot += ((q & 0x0f) as i32 - 8) * q8[j] as i8 as i32;
                    dot += ((q >> 4) as i32 - 8) * q8[j + 16] as i8 as i32;
                }
                f16_at(w, 0) * f16_at(a, 0) * dot as f32
            }
            DType::Q4K | DType::Q5K => dot_q45k(dtype, w, a),
            DType::Q6K => dot_q6k(w, a),
            _ => unreachable!(),
        };
    }
    sum
}

/// Q4_K or Q5_K against Q8_K.
fn dot_q45k(dtype: DType, w: &[u8], a: &[u8]) -> f32 {
    let d = f16_at(w, 0);
    let dmin = f16_at(w, 2);
    let scales = &w[4..16];
    let (qh, qs) = match dtype {
        DType::Q5K => (Some(&w[16..48]), &w[48..176]),
        _ => (None, &w[16..144]),
    };
    let dy = f32::from_le_bytes(a[0..4].try_into().expect("4 bytes"));
    let q8 = &a[4..260];
    let mut values = [0i32; 256];
    for chunk in 0..4 {
        for l in 0..32 {
            let byte = qs[32 * chunk + l];
            let (mut low, mut high) = ((byte & 0x0f) as i32, (byte >> 4) as i32);
            if let Some(qh) = qh {
                low += if qh[l] & (1 << (2 * chunk)) != 0 {
                    16
                } else {
                    0
                };
                high += if qh[l] & (2 << (2 * chunk)) != 0 {
                    16
                } else {
                    0
                };
            }
            values[64 * chunk + l] = low;
            values[64 * chunk + 32 + l] = high;
        }
    }
    let mut scaled = 0i32;
    let mut mins = 0i32;
    for group in 0..8 {
        let (sc, m) = scale_min_k4(group, scales);
        let dot: i32 = (0..32)
            .map(|l| values[32 * group + l] * q8[32 * group + l] as i8 as i32)
            .sum();
        let sum_q8 = i16_at(a, 260 + 4 * group) + i16_at(a, 262 + 4 * group);
        scaled += sc as i32 * dot;
        mins += m as i32 * sum_q8;
    }
    dy * (d * scaled as f32 - dmin * mins as f32)
}

/// Q6_K against Q8_K.
fn dot_q6k(w: &[u8], a: &[u8]) -> f32 {
    let ql = &w[0..128];
    let qh = &w[128..192];
    let scales = &w[192..208];
    let d = f16_at(w, 208);
    let dy = f32::from_le_bytes(a[0..4].try_into().expect("4 bytes"));
    let q8 = &a[4..260];
    let mut values = [0i32; 256];
    for half in 0..2 {
        let (ql, qh) = (&ql[64 * half..], &qh[32 * half..]);
        let values = &mut values[128 * half..];
        for l in 0..32 {
            values[l] = ((ql[l] & 0x0f) | ((qh[l] & 3) << 4)) as i32 - 32;
            values[l + 32] = ((ql[l + 32] & 0x0f) | (((qh[l] >> 2) & 3) << 4)) as i32 - 32;
            values[l + 64] = ((ql[l] >> 4) | (((qh[l] >> 4) & 3) << 4)) as i32 - 32;
            values[l + 96] = ((ql[l + 32] >> 4) | (((qh[l] >> 6) & 3) << 4)) as i32 - 32;
        }
    }
    let mut sum = 0i32;
    for group in 0..16 {
        let dot: i32 = (0..16)
            .map(|l| values[16 * group + l] * q8[16 * group + l] as i8 as i32)
            .sum();
        sum += scales[group] as i8 as i32 * dot;
    }
    dy * d * sum as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Some bytes, the same every run.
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

    /// Random blocks whose f16 scales are small, finite numbers.
    fn blocks(dtype: DType, count: usize) -> Vec<u8> {
        let mut bytes = noise(dtype.block_bytes() * count, 0x9e37_79b9_7f4a_7c15);
        let scale = f16::from_f32(0.01).to_le_bytes();
        let scale_at: &[usize] = match dtype {
            DType::Q4_0 | DType::Q8_0 => &[0],
            DType::Q4K | DType::Q5K => &[0, 2],
            DType::Q6K => &[208],
            _ => &[],
        };
        for block in bytes.chunks_exact_mut(dtype.block_bytes()) {
            for &at in scale_at {
                block[at..at + 2].copy_from_slice(&scale);
            }
        }
        bytes
    }

    /// Our decoding of each quantized format agrees with candle's, which
    /// follows llama.cpp's.
    #[test]
    fn dequantize_matches_candle() {
        use candle_core::quantized::k_quants::{
            BlockQ4_0, BlockQ4K, BlockQ5K, BlockQ6K, BlockQ8_0, GgmlType,
        };
        fn theirs<T: GgmlType>(bytes: &[u8], elems: usize) -> Vec<f32> {
            // SAFETY: the bytes are whole blocks of T, which is plain
            // old data in GGUF's layout.
            let blocks = unsafe {
                std::slice::from_raw_parts(
                    bytes.as_ptr().cast::<T>(),
                    bytes.len() / std::mem::size_of::<T>(),
                )
            };
            let mut out = vec![0f32; elems];
            T::to_float(blocks, &mut out);
            out
        }
        for dtype in [DType::Q4_0, DType::Q8_0, DType::Q4K, DType::Q5K, DType::Q6K] {
            let count = 8;
            let bytes = blocks(dtype, count);
            let elems = count * dtype.block_elems();
            let mut ours = vec![0f32; elems];
            dequantize(dtype, &bytes, &mut ours);
            let reference = match dtype {
                DType::Q4_0 => theirs::<BlockQ4_0>(&bytes, elems),
                DType::Q8_0 => theirs::<BlockQ8_0>(&bytes, elems),
                DType::Q4K => theirs::<BlockQ4K>(&bytes, elems),
                DType::Q5K => theirs::<BlockQ5K>(&bytes, elems),
                DType::Q6K => theirs::<BlockQ6K>(&bytes, elems),
                _ => unreachable!(),
            };
            assert_eq!(ours, reference, "{dtype:?}");
        }
    }

    /// The integer dot products agree with decoding both sides and
    /// multiplying in f32, up to the rounding of the activations.
    #[test]
    fn dot_quantized_matches_f32() {
        for dtype in [DType::Q4_0, DType::Q8_0, DType::Q4K, DType::Q5K, DType::Q6K] {
            let count = 4;
            let elems = count * dtype.block_elems();
            let weights = blocks(dtype, count);
            let x: Vec<f32> = (0..elems)
                .map(|i| ((i * 29) % 53) as f32 / 26.0 - 1.0)
                .collect();
            let act = activation_format(dtype).unwrap();
            let mut xq = vec![0u8; act.bytes(elems).unwrap()];
            quantize(act, &x, &mut xq);
            let mut w = vec![0f32; elems];
            dequantize(dtype, &weights, &mut w);
            let mut xd = vec![0f32; elems];
            dequantize(act, &xq, &mut xd);
            let expected: f32 = w.iter().zip(&xd).map(|(a, b)| a * b).sum();
            let got = dot_quantized(dtype, &weights, &xq);
            let tolerance = 1e-3 * expected.abs().max(1.0);
            assert!(
                (got - expected).abs() <= tolerance,
                "{dtype:?}: {got} vs {expected}"
            );
        }
    }

    /// Activations survive a round trip through the 8-bit formats to
    /// within half a step of their scale.
    #[test]
    fn round_small_is_round() {
        let ties = (-300..300).map(|i| i as f32 / 2.0);
        let near = (-300..300).flat_map(|i| {
            let v = i as f32 / 2.0;
            [v.next_up(), v.next_down()]
        });
        let spread = (0..10_000).map(|i| (i as f32 * 0.7371).sin() * 140.0);
        for v in ties.chain(near).chain(spread) {
            assert_eq!(round_small(v), v.round() as i32, "{v}");
        }
    }

    #[test]
    fn quantize_round_trips() {
        let values: Vec<f32> = (0..512)
            .map(|i| ((i * 37) % 101) as f32 / 10.0 - 5.0)
            .collect();
        for dtype in [DType::Q8_0, DType::Q8K, DType::F16, DType::BF16, DType::F32] {
            let mut bytes = vec![0u8; dtype.bytes(values.len()).unwrap()];
            quantize(dtype, &values, &mut bytes);
            let mut back = vec![0f32; values.len()];
            dequantize(dtype, &bytes, &mut back);
            let worst = values
                .iter()
                .zip(&back)
                .map(|(a, b)| (a - b).abs())
                .fold(0f32, f32::max);
            assert!(worst < 0.05, "{dtype:?}: off by {worst}");
        }
    }
}

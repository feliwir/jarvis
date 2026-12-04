//! AVX2 and FMA kernels: 256-bit vectors, 8-bit products through
//! `maddubs`.
//!
//! The quantized kernels compute one row of weights against up to four
//! rows of activations: each weight block is decoded once for all of
//! them, and each row's sum stays in a vector until the end.

use core::arch::x86_64::*;

use crate::cpu::pack::{
    Q4K_MINS, Q4K_SCALES, Q4K_TILE, Q4K_VALUES, Q6K_SCALES, Q6K_TILE, Q6K_VALUES, Q8_0_TILE,
    Q8_0_VALUES,
};

use super::{
    broadcast_i16, broadcast4, f16_at, f32_at, hsum_ps, i16_at, in_pairs, madd_add, q4k_scales,
    q6k_factors, q6k_values,
};

/// # Safety
/// See [`super`].
#[target_feature(enable = "avx2,fma,f16c")]
pub(crate) unsafe fn dot_f32_avx2(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let mut acc = [_mm256_setzero_ps(); 4];
    let mut i = 0;
    // SAFETY: every load is within `n` elements of both slices.
    unsafe {
        while i + 32 <= n {
            for (lane, acc) in acc.iter_mut().enumerate() {
                let at = i + 8 * lane;
                *acc = _mm256_fmadd_ps(
                    _mm256_loadu_ps(a.as_ptr().add(at)),
                    _mm256_loadu_ps(b.as_ptr().add(at)),
                    *acc,
                );
            }
            i += 32;
        }
        while i + 8 <= n {
            acc[0] = _mm256_fmadd_ps(
                _mm256_loadu_ps(a.as_ptr().add(i)),
                _mm256_loadu_ps(b.as_ptr().add(i)),
                acc[0],
            );
            i += 8;
        }
    }
    let sum = _mm256_add_ps(_mm256_add_ps(acc[0], acc[1]), _mm256_add_ps(acc[2], acc[3]));
    let mut total = hsum_ps(sum);
    for j in i..n {
        total += a[j] * b[j];
    }
    total
}

/// Q8_0 weights against rows of Q8_0 activations.
#[target_feature(enable = "avx2,fma,f16c")]
fn q8_0<const N: usize>(w: &[u8], a: [&[u8]; N]) -> [f32; N] {
    let blocks = w.len() / 34;
    assert!(a.iter().all(|a| a.len() == 34 * blocks));
    let ones = _mm256_set1_epi16(1);
    let block = |b: usize, acc: &mut [__m256; N]| {
        let dw = f16_at(w, 34 * b);
        // SAFETY: 32 values after the 2-byte scale of block `b`.
        let qw = unsafe { _mm256_loadu_si256(w.as_ptr().add(34 * b + 2).cast()) };
        // Signed × signed through `maddubs` (unsigned × signed): |w|
        // times a with w's sign.
        let magnitude = _mm256_sign_epi8(qw, qw);
        for (acc, a) in acc.iter_mut().zip(a) {
            // SAFETY: as for the weights; the lengths are checked above.
            let qa = unsafe { _mm256_loadu_si256(a.as_ptr().add(34 * b + 2).cast()) };
            let products = _mm256_maddubs_epi16(magnitude, _mm256_sign_epi8(qa, qw));
            let sums = _mm256_madd_epi16(products, ones);
            let d = _mm256_set1_ps(dw * f16_at(a, 34 * b));
            *acc = _mm256_fmadd_ps(d, _mm256_cvtepi32_ps(sums), *acc);
        }
    };
    in_pairs(blocks, block)
}

/// Q4_0 weights against rows of Q8_0 activations.
#[target_feature(enable = "avx2,fma,f16c")]
fn q4_0<const N: usize>(w: &[u8], a: [&[u8]; N]) -> [f32; N] {
    let blocks = w.len() / 18;
    assert!(a.iter().all(|a| a.len() == 34 * blocks));
    let ones = _mm256_set1_epi16(1);
    let low = _mm256_set1_epi8(0x0f);
    let eight = _mm256_set1_epi8(8);
    let block = |b: usize, acc: &mut [__m256; N]| {
        let dw = f16_at(w, 18 * b);
        // SAFETY: 16 bytes of nibbles after the scale of block `b`.
        let packed = unsafe { _mm_loadu_si128(w.as_ptr().add(18 * b + 2).cast()) };
        // Low nibbles are values 0..16, high nibbles 16..32, stored plus 8.
        let both = _mm256_set_m128i(_mm_srli_epi16(packed, 4), packed);
        let qw = _mm256_sub_epi8(_mm256_and_si256(both, low), eight);
        let magnitude = _mm256_sign_epi8(qw, qw);
        for (acc, a) in acc.iter_mut().zip(a) {
            // SAFETY: 32 values after the scale; lengths checked above.
            let qa = unsafe { _mm256_loadu_si256(a.as_ptr().add(34 * b + 2).cast()) };
            let products = _mm256_maddubs_epi16(magnitude, _mm256_sign_epi8(qa, qw));
            let sums = _mm256_madd_epi16(products, ones);
            let d = _mm256_set1_ps(dw * f16_at(a, 34 * b));
            *acc = _mm256_fmadd_ps(d, _mm256_cvtepi32_ps(sums), *acc);
        }
    };
    in_pairs(blocks, block)
}

/// Q4_K weights against rows of Q8_K activations, with `$madd` (the
/// sum of pairs of 16-bit products, added to 32-bit sums) of the level.
macro_rules! q4k_kernel {
    ($name:ident, $features:literal, $madd:path) => {
        #[target_feature(enable = $features)]
        fn $name<const N: usize>(w: &[u8], a: [&[u8]; N]) -> [f32; N] {
            let blocks = w.len() / 144;
            assert!(a.iter().all(|a| a.len() == 292 * blocks));
            let low = _mm256_set1_epi8(0x0f);
            let block = |b: usize, acc: &mut [__m256; N], low_acc: &mut [__m256; N]| {
                let wb = &w[144 * b..144 * (b + 1)];
                let (d, dmin) = (f16_at(wb, 0), f16_at(wb, 2));
                let (scales, mins) = q4k_scales(&wb[4..16]);
                let mut sums = [_mm256_setzero_si256(); N];
                for chunk in 0..4 {
                    // SAFETY: 32 bytes of nibbles per chunk.
                    let packed =
                        unsafe { _mm256_loadu_si256(wb.as_ptr().add(16 + 32 * chunk).cast()) };
                    let ql = _mm256_and_si256(packed, low);
                    let qh = _mm256_and_si256(_mm256_srli_epi16(packed, 4), low);
                    let (sl, sh) = (
                        broadcast_i16(scales, 2 * chunk),
                        broadcast_i16(scales, 2 * chunk + 1),
                    );
                    for (sum, a) in sums.iter_mut().zip(a) {
                        // SAFETY: 64 activations per chunk; the lengths
                        // are checked above.
                        let (q8l, q8h) = unsafe {
                            let at = a.as_ptr().add(292 * b + 4 + 64 * chunk);
                            (
                                _mm256_loadu_si256(at.cast()),
                                _mm256_loadu_si256(at.add(32).cast()),
                            )
                        };
                        *sum = $madd(*sum, _mm256_maddubs_epi16(ql, q8l), sl);
                        *sum = $madd(*sum, _mm256_maddubs_epi16(qh, q8h), sh);
                    }
                }
                for (((acc, low_acc), sum), a) in acc.iter_mut().zip(low_acc).zip(sums).zip(a) {
                    let dy = f32_at(a, 292 * b);
                    // SAFETY: 16 sums of 16 activations end the block.
                    let bsums = unsafe { _mm256_loadu_si256(a.as_ptr().add(292 * b + 260).cast()) };
                    let min_share = _mm256_madd_epi16(bsums, mins);
                    *acc = _mm256_fmadd_ps(_mm256_set1_ps(dy * d), _mm256_cvtepi32_ps(sum), *acc);
                    *low_acc = _mm256_fmadd_ps(
                        _mm256_set1_ps(dy * dmin),
                        _mm256_cvtepi32_ps(min_share),
                        *low_acc,
                    );
                }
            };
            let mut acc = [_mm256_setzero_ps(); N];
            let mut low = [_mm256_setzero_ps(); N];
            let mut acc_odd = [_mm256_setzero_ps(); N];
            let mut low_odd = [_mm256_setzero_ps(); N];
            let mut b = 0;
            while b + 1 < blocks {
                block(b, &mut acc, &mut low);
                block(b + 1, &mut acc_odd, &mut low_odd);
                b += 2;
            }
            if b < blocks {
                block(b, &mut acc, &mut low);
            }
            core::array::from_fn(|r| {
                hsum_ps(_mm256_sub_ps(
                    _mm256_add_ps(acc[r], acc_odd[r]),
                    _mm256_add_ps(low[r], low_odd[r]),
                ))
            })
        }
    };
}
pub(super) use q4k_kernel;

/// Q6_K weights against rows of Q8_K activations, with `$madd` as for
/// [`q4k_kernel`].
macro_rules! q6k_kernel {
    ($name:ident, $features:literal, $madd:path) => {
        #[target_feature(enable = $features)]
        fn $name<const N: usize>(w: &[u8], a: [&[u8]; N]) -> [f32; N] {
            let blocks = w.len() / 210;
            assert!(a.iter().all(|a| a.len() == 292 * blocks));
            let block = |b: usize, acc: &mut [__m256; N]| {
                let wb = &w[210 * b..210 * (b + 1)];
                let d = f16_at(wb, 208);
                let (factors, scales) = q6k_factors(wb);
                let mut sums = [_mm256_setzero_si256(); N];
                for half in 0..2 {
                    let values = q6k_values(wb, half);
                    for (sum, a) in sums.iter_mut().zip(a) {
                        for (part, &q) in values.iter().enumerate() {
                            // SAFETY: 32 activations per part; lengths
                            // checked above.
                            let q8 = unsafe {
                                _mm256_loadu_si256(
                                    a.as_ptr().add(292 * b + 4 + 128 * half + 32 * part).cast(),
                                )
                            };
                            *sum =
                                $madd(*sum, _mm256_maddubs_epi16(q, q8), factors[4 * half + part]);
                        }
                    }
                }
                for ((acc, sum), a) in acc.iter_mut().zip(sums).zip(a) {
                    // The values are stored plus 32: less 32 times each
                    // group's scale times its sum of activations.
                    // SAFETY: 16 sums of 16 activations end the block.
                    let bsums = unsafe { _mm256_loadu_si256(a.as_ptr().add(292 * b + 260).cast()) };
                    let offset = _mm256_slli_epi32(_mm256_madd_epi16(bsums, scales), 5);
                    let dy = f32_at(a, 292 * b);
                    *acc = _mm256_fmadd_ps(
                        _mm256_set1_ps(dy * d),
                        _mm256_cvtepi32_ps(_mm256_sub_epi32(sum, offset)),
                        *acc,
                    );
                }
            };
            in_pairs(blocks, block)
        }
    };
}
pub(super) use q6k_kernel;

q4k_kernel!(q4k, "avx2,fma,f16c", madd_add);
q6k_kernel!(q6k, "avx2,fma,f16c", madd_add);

super::by_rows!(q8_0_avx2 = q8_0, "avx2,fma,f16c");
super::by_rows!(q4_0_avx2 = q4_0, "avx2,fma,f16c");
super::by_rows!(q4k_avx2 = q4k, "avx2,fma,f16c");
super::by_rows!(q6k_avx2 = q6k, "avx2,fma,f16c");

/// A strip of Q4_K tiles against rows of Q8_K activations: per sub-block
/// of 32 values, 16-bit sums of `maddubs` (at most 8 × 2 × 15 × 128, so
/// they cannot overflow), then the 16 rows' scales and minimums.
#[target_feature(enable = "avx2,fma,f16c")]
fn q4k_tiles<const N: usize>(strip: &[u8], a: [&[u8]; N]) -> [[f32; 16]; N] {
    let blocks = strip.len() / Q4K_TILE;
    assert!(a.iter().all(|a| a.len() == 292 * blocks));
    let low = _mm256_set1_epi8(0x0f);
    let ones = _mm256_set1_epi16(1);
    let mut acc = [[_mm256_setzero_ps(); 2]; N];
    for (b, tile) in strip.as_chunks::<Q4K_TILE>().0.iter().enumerate() {
        for sub in 0..8 {
            let mut sums = [[_mm256_setzero_si256(); 2]; N];
            for g in 4 * sub..4 * sub + 4 {
                // SAFETY: 64 bytes per group of 8 values in the tile.
                let packed: [__m256i; 2] = core::array::from_fn(|h| unsafe {
                    _mm256_loadu_si256(tile.as_ptr().add(Q4K_VALUES + 64 * g + 32 * h).cast())
                });
                for (sums, a) in sums.iter_mut().zip(a) {
                    let first = broadcast4(a, 292 * b + 4 + 8 * g);
                    let second = broadcast4(a, 292 * b + 8 + 8 * g);
                    for (sum, packed) in sums.iter_mut().zip(packed) {
                        let lo = _mm256_and_si256(packed, low);
                        let hi = _mm256_and_si256(_mm256_srli_epi16(packed, 4), low);
                        *sum = _mm256_add_epi16(
                            *sum,
                            _mm256_add_epi16(
                                _mm256_maddubs_epi16(lo, first),
                                _mm256_maddubs_epi16(hi, second),
                            ),
                        );
                    }
                }
            }
            for h in 0..2 {
                let at = 4 * (16 * sub + 8 * h);
                // SAFETY: 16 f32 scales and minimums per sub-block.
                let (scale, min) = unsafe {
                    (
                        _mm256_loadu_ps(tile.as_ptr().add(Q4K_SCALES + at).cast()),
                        _mm256_loadu_ps(tile.as_ptr().add(Q4K_MINS + at).cast()),
                    )
                };
                for (acc, (sums, a)) in acc.iter_mut().zip(sums.iter().zip(a)) {
                    let dy = f32_at(a, 292 * b);
                    let bsum =
                        i16_at(a, 292 * b + 260 + 4 * sub) + i16_at(a, 292 * b + 262 + 4 * sub);
                    let total = _mm256_cvtepi32_ps(_mm256_madd_epi16(sums[h], ones));
                    acc[h] =
                        _mm256_fmadd_ps(total, _mm256_mul_ps(scale, _mm256_set1_ps(dy)), acc[h]);
                    acc[h] = _mm256_fnmadd_ps(min, _mm256_set1_ps(dy * bsum as f32), acc[h]);
                }
            }
        }
    }
    acc.map(|acc| {
        let mut out = [0f32; 16];
        // SAFETY: 16 f32s.
        unsafe {
            _mm256_storeu_ps(out.as_mut_ptr(), acc[0]);
            _mm256_storeu_ps(out.as_mut_ptr().add(8), acc[1]);
        }
        out
    })
}

/// A strip of Q8_0 tiles against rows of Q8_0 activations, signed ×
/// signed through `maddubs` as in [`q8_0`].
#[target_feature(enable = "avx2,fma,f16c")]
fn q8_0_tiles<const N: usize>(strip: &[u8], a: [&[u8]; N]) -> [[f32; 16]; N] {
    let blocks = strip.len() / Q8_0_TILE;
    assert!(a.iter().all(|a| a.len() == 34 * blocks));
    let ones = _mm256_set1_epi16(1);
    let mut acc = [[_mm256_setzero_ps(); 2]; N];
    for (b, tile) in strip.as_chunks::<Q8_0_TILE>().0.iter().enumerate() {
        let mut sums = [[_mm256_setzero_si256(); 2]; N];
        for g in 0..8 {
            // SAFETY: 64 bytes per group of 4 values in the tile.
            let w: [__m256i; 2] = core::array::from_fn(|h| unsafe {
                _mm256_loadu_si256(tile.as_ptr().add(Q8_0_VALUES + 64 * g + 32 * h).cast())
            });
            for (sums, a) in sums.iter_mut().zip(a) {
                let x = broadcast4(a, 34 * b + 2 + 4 * g);
                for (sum, w) in sums.iter_mut().zip(w) {
                    let products =
                        _mm256_maddubs_epi16(_mm256_sign_epi8(w, w), _mm256_sign_epi8(x, w));
                    *sum = _mm256_add_epi32(*sum, _mm256_madd_epi16(products, ones));
                }
            }
        }
        for h in 0..2 {
            // SAFETY: 16 f32 scales.
            let dw = unsafe { _mm256_loadu_ps(tile.as_ptr().add(32 * h).cast()) };
            for (acc, (sums, a)) in acc.iter_mut().zip(sums.iter().zip(a)) {
                let d = _mm256_mul_ps(dw, _mm256_set1_ps(f16_at(a, 34 * b)));
                acc[h] = _mm256_fmadd_ps(_mm256_cvtepi32_ps(sums[h]), d, acc[h]);
            }
        }
    }
    acc.map(|acc| {
        let mut out = [0f32; 16];
        // SAFETY: 16 f32s.
        unsafe {
            _mm256_storeu_ps(out.as_mut_ptr(), acc[0]);
            _mm256_storeu_ps(out.as_mut_ptr().add(8), acc[1]);
        }
        out
    })
}

/// A strip of Q6_K tiles against rows of Q8_K activations: per group of
/// 16 values and half of the 16 rows, pairs of `maddubs` (at most 2 × 2
/// × 63 × 128, so 16 bits hold them) summed in 32 bits times the rows'
/// scales by `madd`, less 32 times the scales times the activations' sum.
#[target_feature(enable = "avx2,fma,f16c")]
fn q6k_tiles<const N: usize>(strip: &[u8], a: [&[u8]; N]) -> [[f32; 16]; N] {
    let blocks = strip.len() / Q6K_TILE;
    assert!(a.iter().all(|a| a.len() == 292 * blocks));
    let low = _mm256_set1_epi8(0x0f);
    let two = _mm256_set1_epi8(0x30);
    let mut acc = [[_mm256_setzero_ps(); 2]; N];
    for (b, tile) in strip.as_chunks::<Q6K_TILE>().0.iter().enumerate() {
        for h in 0..2 {
            let mut sums = [_mm256_setzero_si256(); N];
            for s in 0..16 {
                let at = Q6K_VALUES + 192 * s + 32 * h;
                // SAFETY: 192 bytes of values and 16 scales per group.
                let (l0, l1, high, scale) = unsafe {
                    let bytes =
                        _mm_loadl_epi64(tile.as_ptr().add(Q6K_SCALES + 16 * s + 8 * h).cast());
                    (
                        _mm256_loadu_si256(tile.as_ptr().add(at).cast()),
                        _mm256_loadu_si256(tile.as_ptr().add(at + 64).cast()),
                        _mm256_loadu_si256(tile.as_ptr().add(at + 128).cast()),
                        // Each row's scale in both 16-bit halves of its lane.
                        _mm256_cvtepi8_epi16(_mm_unpacklo_epi8(bytes, bytes)),
                    )
                };
                let values = [
                    _mm256_or_si256(
                        _mm256_and_si256(l0, low),
                        _mm256_and_si256(_mm256_slli_epi16(high, 4), two),
                    ),
                    _mm256_or_si256(
                        _mm256_and_si256(_mm256_srli_epi16(l0, 4), low),
                        _mm256_and_si256(_mm256_slli_epi16(high, 2), two),
                    ),
                    _mm256_or_si256(_mm256_and_si256(l1, low), _mm256_and_si256(high, two)),
                    _mm256_or_si256(
                        _mm256_and_si256(_mm256_srli_epi16(l1, 4), low),
                        _mm256_and_si256(_mm256_srli_epi16(high, 2), two),
                    ),
                ];
                for (sum, a) in sums.iter_mut().zip(a) {
                    let at = 292 * b + 4 + 16 * s;
                    let first = _mm256_add_epi16(
                        _mm256_maddubs_epi16(values[0], broadcast4(a, at)),
                        _mm256_maddubs_epi16(values[1], broadcast4(a, at + 4)),
                    );
                    let second = _mm256_add_epi16(
                        _mm256_maddubs_epi16(values[2], broadcast4(a, at + 8)),
                        _mm256_maddubs_epi16(values[3], broadcast4(a, at + 12)),
                    );
                    // The activations' sum in the low half of each lane:
                    // `madd` then gives scale × sum.
                    let bsum = _mm256_set1_epi32(i16_at(a, 292 * b + 260 + 2 * s) & 0xffff);
                    let offset = _mm256_slli_epi32(_mm256_madd_epi16(scale, bsum), 5);
                    let dot = _mm256_add_epi32(
                        _mm256_madd_epi16(first, scale),
                        _mm256_madd_epi16(second, scale),
                    );
                    *sum = _mm256_add_epi32(*sum, _mm256_sub_epi32(dot, offset));
                }
            }
            // SAFETY: 16 f32 `d`s.
            let d = unsafe { _mm256_loadu_ps(tile.as_ptr().add(32 * h).cast()) };
            for ((acc, sum), a) in acc.iter_mut().zip(sums).zip(a) {
                let dy = _mm256_set1_ps(f32_at(a, 292 * b));
                acc[h] = _mm256_fmadd_ps(_mm256_cvtepi32_ps(sum), _mm256_mul_ps(d, dy), acc[h]);
            }
        }
    }
    acc.map(|acc| {
        let mut out = [0f32; 16];
        // SAFETY: 16 f32s.
        unsafe {
            _mm256_storeu_ps(out.as_mut_ptr(), acc[0]);
            _mm256_storeu_ps(out.as_mut_ptr().add(8), acc[1]);
        }
        out
    })
}

super::by_tiles!(q6k_tiles_avx2 = q6k_tiles, "avx2,fma,f16c");
super::by_tiles!(q4k_tiles_avx2 = q4k_tiles, "avx2,fma,f16c");
super::by_tiles!(q8_0_tiles_avx2 = q8_0_tiles, "avx2,fma,f16c");

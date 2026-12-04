//! AVX-512 kernels: 512-bit f32 products, and VNNI's dot products
//! (`vpdpwssd`) for the quantized formats.

use core::arch::x86_64::*;

use crate::cpu::pack::{
    Q4K_MINS, Q4K_SCALES, Q4K_TILE, Q4K_VALUES, Q5K_HIGH, Q5K_TILE, Q6K_SCALES, Q6K_TILE,
    Q6K_VALUES, Q8_0_SUMS, Q8_0_TILE, Q8_0_VALUES,
};

use super::avx2::{q4k_kernel, q6k_kernel};
use super::{
    broadcast_i16, f16_at, f32_at, hsum_ps, i16_at, in_pairs, q4k_scales, q6k_factors, q6k_values,
};

/// # Safety
/// See [`super`].
#[target_feature(enable = "avx512f,avx2,fma,f16c")]
pub(crate) unsafe fn dot_f32_avx512(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let mut acc = [_mm512_setzero_ps(); 2];
    let mut i = 0;
    // SAFETY: every load is within `n` elements of both slices.
    unsafe {
        while i + 32 <= n {
            for (lane, acc) in acc.iter_mut().enumerate() {
                let at = i + 16 * lane;
                *acc = _mm512_fmadd_ps(
                    _mm512_loadu_ps(a.as_ptr().add(at)),
                    _mm512_loadu_ps(b.as_ptr().add(at)),
                    *acc,
                );
            }
            i += 32;
        }
    }
    let mut total = _mm512_reduce_add_ps(_mm512_add_ps(acc[0], acc[1]));
    if i < n {
        // SAFETY: AVX2 and FMA are part of this function's features.
        total += unsafe { super::avx2::dot_f32_avx2(&a[i..n], &b[i..n]) };
    }
    total
}

q4k_kernel!(
    q4k,
    "avx512vnni,avx512vl,avx512bw,avx512f,avx2,fma,f16c",
    _mm256_dpwssd_epi32
);
q6k_kernel!(
    q6k,
    "avx512vnni,avx512vl,avx512bw,avx512f,avx2,fma,f16c",
    _mm256_dpwssd_epi32
);

super::by_rows!(
    q4k_vnni = q4k,
    "avx512vnni,avx512vl,avx512bw,avx512f,avx2,fma,f16c"
);
super::by_rows!(
    q6k_vnni = q6k,
    "avx512vnni,avx512vl,avx512bw,avx512f,avx2,fma,f16c"
);

/// The 4 bytes at `at` of `bytes`, in every 32-bit lane.
#[target_feature(enable = "avx512f")]
fn broadcast4(bytes: &[u8], at: usize) -> __m512i {
    _mm512_set1_epi32(i32::from_le_bytes(
        bytes[at..at + 4].try_into().expect("4 bytes"),
    ))
}

/// The fifth bits of the values of group `4 × sub + k` of a Q5_K tile
/// (see `cpu::pack`), from the sub-block's `high` bits, at bit 4 of the
/// bytes that hold the low and the high nibbles' values. With `k` known
/// at compile time (the callers' loops unroll), one shift and mask each.
#[target_feature(enable = "avx512bw,avx512f")]
fn fifth_bits(high: __m512i, k: usize) -> (__m512i, __m512i) {
    let bit = _mm512_set1_epi8(0x10);
    // 16-bit shifts: what crosses into the other byte misses bit 4.
    let (low, up) = match k {
        0 => (_mm512_slli_epi16(high, 4), _mm512_slli_epi16(high, 3)),
        1 => (_mm512_slli_epi16(high, 2), _mm512_slli_epi16(high, 1)),
        2 => (high, _mm512_srli_epi16(high, 1)),
        _ => (_mm512_srli_epi16(high, 2), _mm512_srli_epi16(high, 3)),
    };
    (_mm512_and_si512(low, bit), _mm512_and_si512(up, bit))
}

/// A strip of Q4_K (or, with `FIVE`, Q5_K) tiles against rows of Q8_K
/// activations: 16 rows' sums of 4 products per `vpdpbusd`, two
/// sub-blocks at a time, their low and high nibbles in sums of their own
/// so that four chains run at once.
#[target_feature(enable = "avx512vnni,avx512vl,avx512bw,avx512f,avx2,fma,f16c")]
fn q45k_tiles<const N: usize, const FIVE: bool>(strip: &[u8], a: [&[u8]; N]) -> [[f32; 16]; N] {
    let tile_bytes = if FIVE { Q5K_TILE } else { Q4K_TILE };
    let blocks = strip.len() / tile_bytes;
    assert!(strip.len() == tile_bytes * blocks);
    assert!(a.iter().all(|a| a.len() == 292 * blocks));
    let low = _mm512_set1_epi8(0x0f);
    let mut acc = [_mm512_setzero_ps(); N];
    let mut mins = [_mm512_setzero_ps(); N];
    for (b, tile) in strip.chunks_exact(tile_bytes).enumerate() {
        for pair in 0..4 {
            // SAFETY: each sub-block's 64 bytes of fifth bits.
            let high: [__m512i; 2] = core::array::from_fn(|half| {
                if FIVE {
                    unsafe {
                        _mm512_loadu_si512(
                            tile.as_ptr().add(Q5K_HIGH + 64 * (2 * pair + half)).cast(),
                        )
                    }
                } else {
                    _mm512_setzero_si512()
                }
            });
            let mut sums = [[_mm512_setzero_si512(); N]; 4];
            for step in 0..4 {
                for half in 0..2 {
                    let g = 4 * (2 * pair + half) + step;
                    // SAFETY: 64 bytes per group of 8 values in the tile.
                    let packed = unsafe {
                        _mm512_loadu_si512(tile.as_ptr().add(Q4K_VALUES + 64 * g).cast())
                    };
                    let mut lo = _mm512_and_si512(packed, low);
                    let mut hi = _mm512_and_si512(_mm512_srli_epi16(packed, 4), low);
                    if FIVE {
                        let (fifth_lo, fifth_hi) = fifth_bits(high[half], step);
                        lo = _mm512_or_si512(lo, fifth_lo);
                        hi = _mm512_or_si512(hi, fifth_hi);
                    }
                    for (r, a) in a.iter().enumerate() {
                        let at = 292 * b + 4 + 8 * g;
                        sums[2 * half][r] =
                            _mm512_dpbusd_epi32(sums[2 * half][r], lo, broadcast4(a, at));
                        sums[2 * half + 1][r] =
                            _mm512_dpbusd_epi32(sums[2 * half + 1][r], hi, broadcast4(a, at + 4));
                    }
                }
            }
            for half in 0..2 {
                let sub = 2 * pair + half;
                // SAFETY: 16 f32 scales and minimums per sub-block.
                let (scale, min) = unsafe {
                    (
                        _mm512_loadu_ps(tile.as_ptr().add(Q4K_SCALES + 64 * sub).cast()),
                        _mm512_loadu_ps(tile.as_ptr().add(Q4K_MINS + 64 * sub).cast()),
                    )
                };
                for (r, a) in a.iter().enumerate() {
                    let dy = f32_at(a, 292 * b);
                    let bsum =
                        i16_at(a, 292 * b + 260 + 4 * sub) + i16_at(a, 292 * b + 262 + 4 * sub);
                    let total = _mm512_cvtepi32_ps(_mm512_add_epi32(
                        sums[2 * half][r],
                        sums[2 * half + 1][r],
                    ));
                    acc[r] =
                        _mm512_fmadd_ps(total, _mm512_mul_ps(scale, _mm512_set1_ps(dy)), acc[r]);
                    mins[r] = _mm512_fmadd_ps(min, _mm512_set1_ps(dy * bsum as f32), mins[r]);
                }
            }
        }
    }
    core::array::from_fn(|r| {
        let mut out = [0f32; 16];
        // SAFETY: 16 f32s.
        unsafe { _mm512_storeu_ps(out.as_mut_ptr(), _mm512_sub_ps(acc[r], mins[r])) };
        out
    })
}

#[target_feature(enable = "avx512vnni,avx512vl,avx512bw,avx512f,avx2,fma,f16c")]
fn q4k_tiles<const N: usize>(strip: &[u8], a: [&[u8]; N]) -> [[f32; 16]; N] {
    q45k_tiles::<N, false>(strip, a)
}

#[target_feature(enable = "avx512vnni,avx512vl,avx512bw,avx512f,avx2,fma,f16c")]
fn q5k_tiles<const N: usize>(strip: &[u8], a: [&[u8]; N]) -> [[f32; 16]; N] {
    q45k_tiles::<N, true>(strip, a)
}

/// A strip of Q8_0 tiles against rows of Q8_0 activations. `vpdpbusd`
/// takes unsigned × signed, so the activations go in plus 128 (their sign
/// bit flipped), and 128 times each row's sum of values comes off.
#[target_feature(enable = "avx512vnni,avx512vl,avx512bw,avx512f,avx2,fma,f16c")]
fn q8_0_tiles<const N: usize>(strip: &[u8], a: [&[u8]; N]) -> [[f32; 16]; N] {
    let blocks = strip.len() / Q8_0_TILE;
    assert!(a.iter().all(|a| a.len() == 34 * blocks));
    let flip = _mm512_set1_epi8(i8::MIN);
    let mut acc = [_mm512_setzero_ps(); N];
    for (b, tile) in strip.as_chunks::<Q8_0_TILE>().0.iter().enumerate() {
        let mut sums = [[_mm512_setzero_si512(); N]; 2];
        for g in 0..8 {
            // SAFETY: 64 bytes per group of 4 values in the tile.
            let w = unsafe { _mm512_loadu_si512(tile.as_ptr().add(Q8_0_VALUES + 64 * g).cast()) };
            for (r, a) in a.iter().enumerate() {
                let x = _mm512_xor_si512(broadcast4(a, 34 * b + 2 + 4 * g), flip);
                sums[g % 2][r] = _mm512_dpbusd_epi32(sums[g % 2][r], x, w);
            }
        }
        // SAFETY: 16 f32 scales, then 16 i32 sums.
        let (dw, offset) = unsafe {
            (
                _mm512_loadu_ps(tile.as_ptr().cast()),
                _mm512_slli_epi32(_mm512_loadu_si512(tile.as_ptr().add(Q8_0_SUMS).cast()), 7),
            )
        };
        for (r, a) in a.iter().enumerate() {
            let total = _mm512_sub_epi32(_mm512_add_epi32(sums[0][r], sums[1][r]), offset);
            let d = _mm512_mul_ps(dw, _mm512_set1_ps(f16_at(a, 34 * b)));
            acc[r] = _mm512_fmadd_ps(_mm512_cvtepi32_ps(total), d, acc[r]);
        }
    }
    core::array::from_fn(|r| {
        let mut out = [0f32; 16];
        // SAFETY: 16 f32s.
        unsafe { _mm512_storeu_ps(out.as_mut_ptr(), acc[r]) };
        out
    })
}

/// A strip of Q6_K tiles against rows of Q8_K activations: per group of
/// 16 values, 16 rows' sums of `vpdpbusd` (values stored plus 32), less
/// 32 times the activations' sum, times the rows' scales, in integers
/// until the block's end.
#[target_feature(enable = "avx512vnni,avx512vl,avx512bw,avx512f,avx2,fma,f16c")]
fn q6k_tiles<const N: usize>(strip: &[u8], a: [&[u8]; N]) -> [[f32; 16]; N] {
    let blocks = strip.len() / Q6K_TILE;
    assert!(a.iter().all(|a| a.len() == 292 * blocks));
    let low = _mm512_set1_epi8(0x0f);
    let two = _mm512_set1_epi8(0x30);
    let mut acc = [_mm512_setzero_ps(); N];
    for (b, tile) in strip.as_chunks::<Q6K_TILE>().0.iter().enumerate() {
        let mut sums = [_mm512_setzero_si512(); N];
        for s in 0..16 {
            let at = Q6K_VALUES + 192 * s;
            // SAFETY: 192 bytes of values and 16 scales per group.
            let (l0, l1, h, scale) = unsafe {
                (
                    _mm512_loadu_si512(tile.as_ptr().add(at).cast()),
                    _mm512_loadu_si512(tile.as_ptr().add(at + 64).cast()),
                    _mm512_loadu_si512(tile.as_ptr().add(at + 128).cast()),
                    _mm512_cvtepi8_epi32(_mm_loadu_si128(
                        tile.as_ptr().add(Q6K_SCALES + 16 * s).cast(),
                    )),
                )
            };
            let values = [
                _mm512_or_si512(
                    _mm512_and_si512(l0, low),
                    _mm512_and_si512(_mm512_slli_epi16(h, 4), two),
                ),
                _mm512_or_si512(
                    _mm512_and_si512(_mm512_srli_epi16(l0, 4), low),
                    _mm512_and_si512(_mm512_slli_epi16(h, 2), two),
                ),
                _mm512_or_si512(_mm512_and_si512(l1, low), _mm512_and_si512(h, two)),
                _mm512_or_si512(
                    _mm512_and_si512(_mm512_srli_epi16(l1, 4), low),
                    _mm512_and_si512(_mm512_srli_epi16(h, 2), two),
                ),
            ];
            for (sum, a) in sums.iter_mut().zip(a) {
                let at = 292 * b + 4 + 16 * s;
                let first = _mm512_dpbusd_epi32(
                    _mm512_dpbusd_epi32(_mm512_setzero_si512(), values[0], broadcast4(a, at)),
                    values[1],
                    broadcast4(a, at + 4),
                );
                let second = _mm512_dpbusd_epi32(
                    _mm512_dpbusd_epi32(_mm512_setzero_si512(), values[2], broadcast4(a, at + 8)),
                    values[3],
                    broadcast4(a, at + 12),
                );
                let offset = _mm512_set1_epi32(32 * i16_at(a, 292 * b + 260 + 2 * s));
                let dot = _mm512_sub_epi32(_mm512_add_epi32(first, second), offset);
                *sum = _mm512_add_epi32(*sum, _mm512_mullo_epi32(dot, scale));
            }
        }
        // SAFETY: 16 f32 `d`s.
        let d = unsafe { _mm512_loadu_ps(tile.as_ptr().cast()) };
        for ((acc, sum), a) in acc.iter_mut().zip(sums).zip(a) {
            let dy = _mm512_set1_ps(f32_at(a, 292 * b));
            *acc = _mm512_fmadd_ps(_mm512_cvtepi32_ps(sum), _mm512_mul_ps(d, dy), *acc);
        }
    }
    acc.map(|acc| {
        let mut out = [0f32; 16];
        // SAFETY: 16 f32s.
        unsafe { _mm512_storeu_ps(out.as_mut_ptr(), acc) };
        out
    })
}

super::by_tiles!(
    q5k_tiles_vnni = q5k_tiles,
    "avx512vnni,avx512vl,avx512bw,avx512f,avx2,fma,f16c"
);
super::by_tiles!(
    q6k_tiles_vnni = q6k_tiles,
    "avx512vnni,avx512vl,avx512bw,avx512f,avx2,fma,f16c"
);
super::by_tiles!(
    q4k_tiles_vnni = q4k_tiles,
    "avx512vnni,avx512vl,avx512bw,avx512f,avx2,fma,f16c"
);
super::by_tiles!(
    q8_0_tiles_vnni = q8_0_tiles,
    "avx512vnni,avx512vl,avx512bw,avx512f,avx2,fma,f16c"
);

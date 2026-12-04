//! x86-64 kernels, a file per instruction set: [`avx2`] (with FMA) and
//! [`avx512`] (F, BW, VL and VNNI). What they share is here.
//!
//! # Safety
//! Each kernel needs the instructions its `target_feature` names. The
//! dispatch table that holds it is only chosen on a processor that has
//! them (see `super::Kernels::for_level`).

/// `$name(w, a, stride, out)`: the products of the row of weights `w`
/// with the `out.len()` (1 to 4) rows of activations at `a`, `stride`
/// bytes apart, computed by `$inner::<N>`.
macro_rules! by_rows {
    ($name:ident = $inner:ident, $features:literal) => {
        /// # Safety
        /// See [`super`].
        #[target_feature(enable = $features)]
        pub(crate) unsafe fn $name(w: &[u8], a: &[u8], stride: usize, out: &mut [f32]) {
            use super::rows;
            match out.len() {
                1 => out.copy_from_slice(&$inner::<1>(w, rows(a, stride))),
                2 => out.copy_from_slice(&$inner::<2>(w, rows(a, stride))),
                3 => out.copy_from_slice(&$inner::<3>(w, rows(a, stride))),
                4 => out.copy_from_slice(&$inner::<4>(w, rows(a, stride))),
                n => panic!("{n} rows of activations at once"),
            }
        }
    };
}
use by_rows;

/// `$name(strip, a, stride, out)`: the products of a strip of tiled
/// weights (see `cpu::pack`) with the `out.len()` (1 to 4) rows of
/// activations at `a`, `stride` bytes apart, 16 outputs each, computed by
/// `$inner::<N>`.
macro_rules! by_tiles {
    ($name:ident = $inner:ident, $features:literal) => {
        /// # Safety
        /// See [`super`].
        #[target_feature(enable = $features)]
        pub(crate) unsafe fn $name(strip: &[u8], a: &[u8], stride: usize, out: &mut [[f32; 16]]) {
            use super::rows;
            match out.len() {
                1 => out.copy_from_slice(&$inner::<1>(strip, rows(a, stride))),
                2 => out.copy_from_slice(&$inner::<2>(strip, rows(a, stride))),
                3 => out.copy_from_slice(&$inner::<3>(strip, rows(a, stride))),
                4 => out.copy_from_slice(&$inner::<4>(strip, rows(a, stride))),
                n => panic!("{n} rows of activations at once"),
            }
        }
    };
}
use by_tiles;

/// The 4 bytes at `at` of `bytes`, in every 32-bit lane.
#[target_feature(enable = "avx2")]
pub(super) fn broadcast4(bytes: &[u8], at: usize) -> __m256i {
    _mm256_set1_epi32(i32::from_le_bytes(
        bytes[at..at + 4].try_into().expect("4 bytes"),
    ))
}

/// The 16-bit value at `at` of `bytes`.
pub(super) fn i16_at(bytes: &[u8], at: usize) -> i32 {
    i16::from_le_bytes(bytes[at..at + 2].try_into().expect("2 bytes")) as i32
}

pub(super) mod avx2;
pub(super) mod avx512;

use core::arch::x86_64::*;

/// `N` rows of `stride` bytes from the start of `a`.
pub(super) fn rows<const N: usize>(a: &[u8], stride: usize) -> [&[u8]; N] {
    core::array::from_fn(|i| &a[i * stride..(i + 1) * stride])
}

/// Calls `block(b, accumulators)` for every block `b` of `blocks`, the
/// even ones and the odd ones with accumulators of their own so that
/// consecutive blocks do not wait on each other's sums; then the
/// horizontal sum of each pair of accumulators.
#[target_feature(enable = "avx2,fma")]
pub(super) fn in_pairs<const N: usize>(
    blocks: usize,
    mut block: impl FnMut(usize, &mut [__m256; N]),
) -> [f32; N] {
    let mut even = [_mm256_setzero_ps(); N];
    let mut odd = [_mm256_setzero_ps(); N];
    let mut b = 0;
    while b + 1 < blocks {
        block(b, &mut even);
        block(b + 1, &mut odd);
        b += 2;
    }
    if b < blocks {
        block(b, &mut even);
    }
    core::array::from_fn(|r| hsum_ps(_mm256_add_ps(even[r], odd[r])))
}

/// Sums of pairs of `a × b` (16 bits each), added to `sum`.
#[target_feature(enable = "avx2")]
pub(super) fn madd_add(sum: __m256i, a: __m256i, b: __m256i) -> __m256i {
    _mm256_add_epi32(sum, _mm256_madd_epi16(a, b))
}

/// The f16 at byte `at`, as f32.
#[target_feature(enable = "f16c")]
pub(super) fn f16_at(bytes: &[u8], at: usize) -> f32 {
    let bits = u16::from_le_bytes(bytes[at..at + 2].try_into().expect("2 bytes"));
    _mm_cvtss_f32(_mm_cvtph_ps(_mm_cvtsi32_si128(bits as i32)))
}

/// The 16-bit lane `index` (of 8) of each half of `v`, in every lane.
#[target_feature(enable = "avx2")]
pub(super) fn broadcast_i16(v: __m256i, index: usize) -> __m256i {
    let byte = 2 * index as i16;
    _mm256_shuffle_epi8(v, _mm256_set1_epi16(((byte + 1) << 8) | byte))
}

pub(super) fn f32_at(bytes: &[u8], at: usize) -> f32 {
    f32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
}

#[target_feature(enable = "avx2,fma")]
pub(super) fn hsum_ps(v: __m256) -> f32 {
    let quad = _mm_add_ps(_mm256_castps256_ps128(v), _mm256_extractf128_ps(v, 1));
    let pair = _mm_add_ps(quad, _mm_movehl_ps(quad, quad));
    let one = _mm_add_ss(pair, _mm_shuffle_ps(pair, pair, 0x55));
    _mm_cvtss_f32(one)
}

/// The group scales of a Q4_K block's `scales` (12 bytes; 6 bits each,
/// see [`crate::quant::scale_min_k4`]) as 16-bit values, in both halves
/// of a vector, and its minimums in the order of a Q8_K block's 16 sums
/// of 16 activations (each group's minimum twice), to multiply them with.
#[target_feature(enable = "avx2")]
pub(super) fn q4k_scales(scales: &[u8]) -> (__m256i, __m256i) {
    const LOW6: u32 = 0x3f3f_3f3f;
    const LOW4: u32 = 0x0f0f_0f0f;
    const TWO: u32 = 0x0303_0303;
    let word = |i: usize| {
        u32::from_le_bytes([
            scales[4 * i],
            scales[4 * i + 1],
            scales[4 * i + 2],
            scales[4 * i + 3],
        ])
    };
    let (u0, u1, u2) = (word(0), word(1), word(2));
    let scales_low = u0 & LOW6;
    let scales_high = (u2 & LOW4) | (((u0 >> 6) & TWO) << 4);
    let mins_low = u1 & LOW6;
    let mins_high = ((u2 >> 4) & LOW4) | (((u1 >> 6) & TWO) << 4);
    let both = _mm256_cvtepu8_epi16(_mm_set_epi32(
        mins_high as i32,
        mins_low as i32,
        scales_high as i32,
        scales_low as i32,
    ));
    let scales = _mm256_permute2x128_si256(both, both, 0x00);
    let mins = _mm256_extracti128_si256(both, 1);
    let paired = _mm256_set_m128i(
        _mm_unpackhi_epi16(mins, mins),
        _mm_unpacklo_epi16(mins, mins),
    );
    (scales, paired)
}

/// The scale factors of a Q6_K block `w`, for the products of
/// [`q6k_values`] (half `h`, part `p` at `4h + p`: its first 16 values
/// have one group's scale, the next 16 the next one's), and the 16 scales
/// as 16-bit values.
#[target_feature(enable = "avx2")]
pub(super) fn q6k_factors(w: &[u8]) -> ([__m256i; 8], __m256i) {
    assert!(w.len() >= 208);
    // SAFETY: the 16 scales are bytes 192..208.
    let scales = unsafe { _mm_loadu_si128(w.as_ptr().add(192).cast()) };
    let factors = core::array::from_fn(|i| {
        // Eight copies of scale 2i, then eight of scale 2i + 1.
        let each = 0x0101_0101_0101_0101u64;
        let pick = _mm_set_epi64x(
            (each * (2 * i as u64 + 1)) as i64,
            (each * (2 * i as u64)) as i64,
        );
        _mm256_cvtepi8_epi16(_mm_shuffle_epi8(scales, pick))
    });
    (factors, _mm256_cvtepi8_epi16(scales))
}

/// The four vectors of 32 unsigned 6-bit values (stored plus 32) of half
/// `half` of a Q6_K block, each against 32 consecutive activations.
#[target_feature(enable = "avx2")]
pub(super) fn q6k_values(w: &[u8], half: usize) -> [__m256i; 4] {
    let low = _mm256_set1_epi8(0x0f);
    let three = _mm256_set1_epi8(3);
    assert!(w.len() >= 210);
    // SAFETY: a block holds 128 bytes of low bits, then 64 of high bits.
    let (l0, l1, h) = unsafe {
        (
            _mm256_loadu_si256(w.as_ptr().add(64 * half).cast()),
            _mm256_loadu_si256(w.as_ptr().add(64 * half + 32).cast()),
            _mm256_loadu_si256(w.as_ptr().add(128 + 32 * half).cast()),
        )
    };
    let high = |bits: __m256i| _mm256_slli_epi16(_mm256_and_si256(bits, three), 4);
    [
        _mm256_or_si256(_mm256_and_si256(l0, low), high(h)),
        _mm256_or_si256(_mm256_and_si256(l1, low), high(_mm256_srli_epi16(h, 2))),
        _mm256_or_si256(
            _mm256_and_si256(_mm256_srli_epi16(l0, 4), low),
            high(_mm256_srli_epi16(h, 4)),
        ),
        _mm256_or_si256(
            _mm256_and_si256(_mm256_srli_epi16(l1, 4), low),
            high(_mm256_srli_epi16(h, 6)),
        ),
    ]
}

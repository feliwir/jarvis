//! Weights repacked for the SIMD kernels.
//!
//! GGUF stores a weight row by row, so a kernel that multiplies one row
//! by the activations ends each row with a horizontal sum and decodes
//! each block's scales on its own. Here [`TILE_ROWS`] rows are interleaved
//! instead: per block of the format, first the 16 rows' scales (decoded
//! to f32), then the values in groups of 4 per row, so that one 64-byte
//! load holds 4 values of each of the 16 rows. A kernel broadcasts 4
//! activations against it and gets 16 sums at once, one per output.
//!
//! A tile is the block at one position of 16 rows; a strip is the tiles of
//! the same 16 rows, in order. Tiled weights are strip after strip.

use crate::DType;
use crate::quant::scale_min_k4;
use half::f16;

/// Rows of weights per tile.
pub(super) const TILE_ROWS: usize = 16;

/// Q4_K tile: per sub-block of 32 values (8), the 16 rows' scales
/// (`d × scale`) at [`Q4K_SCALES`], their minimums (`dmin × min`) at
/// [`Q4K_MINS`], all f32; then per group of 8 values (32), each row's 4
/// bytes at [`Q4K_VALUES`]: byte `i` holds value `i` in its low nibble
/// and value `i + 4` in its high one.
pub(crate) const Q4K_TILE: usize = 3072;
pub(crate) const Q4K_SCALES: usize = 0;
pub(crate) const Q4K_MINS: usize = 512;
pub(crate) const Q4K_VALUES: usize = 1024;

/// Q5_K tile: a Q4_K tile of the values' low 4 bits, then at
/// [`Q5K_HIGH`] their fifth bits: per sub-block (8), each row's 4 bytes,
/// byte `i` holding in bits `2k` and `2k + 1` those of the values the low
/// and high nibble of byte `i` of group `4 × sub + k` hold.
pub(crate) const Q5K_TILE: usize = 3584;
pub(crate) const Q5K_HIGH: usize = 3072;

/// Q8_0 tile: the 16 rows' scales (f32), at 0; the sums of each row's 32
/// values (i32), at [`Q8_0_SUMS`]; then per group of 4 values (8), each
/// row's 4 values at [`Q8_0_VALUES`].
pub(crate) const Q8_0_TILE: usize = 640;
pub(crate) const Q8_0_SUMS: usize = 64;
pub(crate) const Q8_0_VALUES: usize = 128;

/// Q6_K tile: the 16 rows' `d` (f32), at 0; per group of 16 values (16),
/// the 16 rows' scales (i8) at [`Q6K_SCALES`]; then per group of 16
/// values, at [`Q6K_VALUES`], 192 bytes: two of the Q4_K layout's 64
/// bytes of low nibbles (values 0..8, then 8..16, each byte `i` holding
/// value `i` and `i + 4`), then 64 bytes of high bits, two per value:
/// byte `i` of a row holds those of values `i`, `i + 4`, `i + 8` and
/// `i + 12`, from its lowest bits up. Values are stored plus 32, as in
/// the block.
pub(crate) const Q6K_TILE: usize = 3392;
pub(crate) const Q6K_SCALES: usize = 64;
pub(crate) const Q6K_VALUES: usize = 320;

/// The bytes of a tile of `dtype`, if it has a tiled layout.
pub(super) fn tile_bytes(dtype: DType) -> Option<usize> {
    match dtype {
        DType::Q4K => Some(Q4K_TILE),
        DType::Q5K => Some(Q5K_TILE),
        DType::Q8_0 => Some(Q8_0_TILE),
        DType::Q6K => Some(Q6K_TILE),
        _ => None,
    }
}

/// The bytes of `rows` (a multiple of [`TILE_ROWS`]) of `cols`, tiled.
pub(super) fn tiled_bytes(dtype: DType, rows: usize, cols: usize) -> usize {
    let tile = tile_bytes(dtype).expect("a tiled format");
    rows / TILE_ROWS * cols / dtype.block_elems() * tile
}

/// Repacks `bytes` (`rows` rows of `cols` of `dtype`) into tiles, in `out`.
pub(super) fn pack(dtype: DType, rows: usize, cols: usize, bytes: &[u8], out: &mut [u8]) {
    assert!(rows.is_multiple_of(TILE_ROWS));
    assert_eq!(out.len(), tiled_bytes(dtype, rows, cols));
    let row_bytes = dtype.bytes(cols).expect("whole blocks");
    let blocks = cols / dtype.block_elems();
    let tile_size = tile_bytes(dtype).expect("a tiled format");
    let block_bytes = dtype.block_bytes();
    // Q5_K's fifth bits are or-ed in.
    out.fill(0);
    for (index, tile) in out.chunks_exact_mut(tile_size).enumerate() {
        let (strip, block) = (index / blocks, index % blocks);
        for r in 0..TILE_ROWS {
            let at = (strip * TILE_ROWS + r) * row_bytes + block * block_bytes;
            let source = &bytes[at..at + block_bytes];
            match dtype {
                DType::Q4K | DType::Q5K => pack_q45k(dtype, source, r, tile),
                DType::Q8_0 => pack_q8_0(source, r, tile),
                DType::Q6K => pack_q6k(source, r, tile),
                _ => unreachable!(),
            }
        }
    }
}

fn put_f32(tile: &mut [u8], at: usize, value: f32) {
    tile[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn get_f32(tile: &[u8], at: usize) -> f32 {
    f32::from_le_bytes(tile[at..at + 4].try_into().expect("4 bytes"))
}

fn f16_at(bytes: &[u8], at: usize) -> f32 {
    f16::from_le_bytes([bytes[at], bytes[at + 1]]).to_f32()
}

/// The 256 values of a Q4_K or Q5_K block, without scales.
fn q45k_values(dtype: DType, source: &[u8]) -> [u8; 256] {
    let (qs, qh) = match dtype {
        DType::Q4K => (&source[16..144], None),
        _ => (&source[48..176], Some(&source[16..48])),
    };
    // Chunk c of 32 bytes: values 64c.. in its low nibbles, 64c + 32.. in
    // its high ones; Q5_K's fifth bits are bits 2c and 2c + 1 of `qh`.
    let mut values = [0u8; 256];
    for (c, chunk) in qs.as_chunks::<32>().0.iter().enumerate() {
        for (j, &byte) in chunk.iter().enumerate() {
            let (low, high) = match qh {
                Some(qh) => ((qh[j] >> (2 * c)) & 1, (qh[j] >> (2 * c + 1)) & 1),
                None => (0, 0),
            };
            values[64 * c + j] = (byte & 0x0f) | (low << 4);
            values[64 * c + 32 + j] = (byte >> 4) | (high << 4);
        }
    }
    values
}

/// Row `r` of a Q4_K or Q5_K tile, from its block `source`.
fn pack_q45k(dtype: DType, source: &[u8], r: usize, tile: &mut [u8]) {
    let (d, dmin) = (f16_at(source, 0), f16_at(source, 2));
    for sub in 0..8 {
        let (scale, min) = scale_min_k4(sub, &source[4..16]);
        put_f32(
            tile,
            Q4K_SCALES + 4 * (TILE_ROWS * sub + r),
            d * scale as f32,
        );
        put_f32(
            tile,
            Q4K_MINS + 4 * (TILE_ROWS * sub + r),
            dmin * min as f32,
        );
    }
    let values = q45k_values(dtype, source);
    for g in 0..32 {
        for i in 0..4 {
            let (low, high) = (values[8 * g + i], values[8 * g + i + 4]);
            tile[Q4K_VALUES + 4 * (TILE_ROWS * g + r) + i] = (low & 0x0f) | ((high & 0x0f) << 4);
            if dtype == DType::Q5K {
                let (sub, k) = (g / 4, g % 4);
                tile[Q5K_HIGH + 4 * (TILE_ROWS * sub + r) + i] |=
                    ((low >> 4) << (2 * k)) | ((high >> 4) << (2 * k + 1));
            }
        }
    }
}

/// Row `r` of a Q8_0 tile, from its block `source`.
fn pack_q8_0(source: &[u8], r: usize, tile: &mut [u8]) {
    put_f32(tile, 4 * r, f16_at(source, 0));
    let values = &source[2..34];
    let sum: i32 = values.iter().map(|&v| v as i8 as i32).sum();
    tile[Q8_0_SUMS + 4 * r..Q8_0_SUMS + 4 * r + 4].copy_from_slice(&sum.to_le_bytes());
    for g in 0..8 {
        let at = Q8_0_VALUES + 4 * (TILE_ROWS * g + r);
        tile[at..at + 4].copy_from_slice(&values[4 * g..4 * g + 4]);
    }
}

/// The 256 values of a Q6_K block, as stored (plus 32).
fn q6k_values(block: &[u8]) -> [u8; 256] {
    let (ql, qh) = (&block[0..128], &block[128..192]);
    let mut values = [0u8; 256];
    for half in 0..2 {
        let (ql, qh) = (&ql[64 * half..], &qh[32 * half..]);
        let values = &mut values[128 * half..];
        for l in 0..32 {
            values[l] = (ql[l] & 0x0f) | ((qh[l] & 3) << 4);
            values[l + 32] = (ql[l + 32] & 0x0f) | (((qh[l] >> 2) & 3) << 4);
            values[l + 64] = (ql[l] >> 4) | (((qh[l] >> 4) & 3) << 4);
            values[l + 96] = (ql[l + 32] >> 4) | (((qh[l] >> 6) & 3) << 4);
        }
    }
    values
}

/// Row `r` of a Q6_K tile, from its block `source`.
fn pack_q6k(source: &[u8], r: usize, tile: &mut [u8]) {
    put_f32(tile, 4 * r, f16_at(source, 208));
    let values = q6k_values(source);
    for s in 0..16 {
        tile[Q6K_SCALES + TILE_ROWS * s + r] = source[192 + s];
        let values = &values[16 * s..16 * s + 16];
        let at = Q6K_VALUES + 192 * s;
        for i in 0..4 {
            tile[at + 4 * r + i] = (values[i] & 0x0f) | ((values[i + 4] & 0x0f) << 4);
            tile[at + 64 + 4 * r + i] = (values[i + 8] & 0x0f) | ((values[i + 12] & 0x0f) << 4);
            tile[at + 128 + 4 * r + i] = (values[i] >> 4)
                | ((values[i + 4] >> 4) << 2)
                | ((values[i + 8] >> 4) << 4)
                | ((values[i + 12] >> 4) << 6);
        }
    }
}

/// Decodes row `j` of tiled weights `tiled` (of `cols` columns) into `out`.
pub(super) fn unpack_row(dtype: DType, cols: usize, tiled: &[u8], j: usize, out: &mut [f32]) {
    let blocks = cols / dtype.block_elems();
    let tile_size = tile_bytes(dtype).expect("a tiled format");
    let (strip, r) = (j / TILE_ROWS, j % TILE_ROWS);
    for (block, out) in out.chunks_exact_mut(dtype.block_elems()).enumerate() {
        let at = (strip * blocks + block) * tile_size;
        let tile = &tiled[at..at + tile_size];
        match dtype {
            DType::Q4K | DType::Q5K => {
                for g in 0..32 {
                    let sub = g / 4;
                    let scale = get_f32(tile, Q4K_SCALES + 4 * (TILE_ROWS * sub + r));
                    let min = get_f32(tile, Q4K_MINS + 4 * (TILE_ROWS * sub + r));
                    for i in 0..4 {
                        let byte = tile[Q4K_VALUES + 4 * (TILE_ROWS * g + r) + i];
                        let (mut low, mut high) = (byte & 0x0f, byte >> 4);
                        if dtype == DType::Q5K {
                            let bits =
                                tile[Q5K_HIGH + 4 * (TILE_ROWS * sub + r) + i] >> (2 * (g % 4));
                            low |= (bits & 1) << 4;
                            high |= ((bits >> 1) & 1) << 4;
                        }
                        out[8 * g + i] = scale * low as f32 - min;
                        out[8 * g + i + 4] = scale * high as f32 - min;
                    }
                }
            }
            DType::Q8_0 => {
                let d = get_f32(tile, 4 * r);
                for g in 0..8 {
                    for i in 0..4 {
                        let value = tile[Q8_0_VALUES + 4 * (TILE_ROWS * g + r) + i] as i8;
                        out[4 * g + i] = d * value as f32;
                    }
                }
            }
            DType::Q6K => {
                let d = get_f32(tile, 4 * r);
                for s in 0..16 {
                    let scale = d * tile[Q6K_SCALES + TILE_ROWS * s + r] as i8 as f32;
                    let at = Q6K_VALUES + 192 * s;
                    for i in 0..4 {
                        let low = [tile[at + 4 * r + i], tile[at + 64 + 4 * r + i]];
                        let high = tile[at + 128 + 4 * r + i];
                        for (k, v) in [low[0] & 0x0f, low[0] >> 4, low[1] & 0x0f, low[1] >> 4]
                            .into_iter()
                            .enumerate()
                        {
                            let value = v | (((high >> (2 * k)) & 3) << 4);
                            out[16 * s + 4 * k + i] = scale * (value as i32 - 32) as f32;
                        }
                    }
                }
            }
            _ => unreachable!(),
        }
    }
}

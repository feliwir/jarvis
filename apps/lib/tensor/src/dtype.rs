//! Number formats.

/// How a tensor's elements are stored.
///
/// The quantized formats are GGUF's (llama.cpp's): elements in blocks of
/// 32 or 256, each block with its own scale, laid out byte for byte as in
/// a GGUF file, so weights are used where they were read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DType {
    F32,
    F16,
    BF16,
    /// 32 elements: a scale, 4-bit values.
    Q4_0,
    /// 32 elements: a scale, 8-bit values.
    Q8_0,
    /// 256 elements in 8 groups of 32: a scale and a minimum, 6-bit group
    /// scales and minimums, 4-bit values.
    Q4K,
    /// As [`DType::Q4K`], with 5-bit values.
    Q5K,
    /// 256 elements in 16 groups of 16: a scale, 8-bit group scales, 6-bit
    /// values.
    Q6K,
    /// 256 elements: an f32 scale, 8-bit values and the sums of each 16.
    /// For activations, which the k-quant kernels multiply against.
    Q8K,
}

impl DType {
    /// Elements per block (1 for the plain formats).
    pub const fn block_elems(self) -> usize {
        match self {
            DType::F32 | DType::F16 | DType::BF16 => 1,
            DType::Q4_0 | DType::Q8_0 => 32,
            DType::Q4K | DType::Q5K | DType::Q6K | DType::Q8K => 256,
        }
    }

    /// Bytes per block.
    pub const fn block_bytes(self) -> usize {
        match self {
            DType::F32 => 4,
            DType::F16 | DType::BF16 => 2,
            DType::Q4_0 => 2 + 16,
            DType::Q8_0 => 2 + 32,
            DType::Q4K => 2 + 2 + 12 + 128,
            DType::Q5K => 2 + 2 + 12 + 32 + 128,
            DType::Q6K => 128 + 64 + 16 + 2,
            DType::Q8K => 4 + 256 + 2 * 16,
        }
    }

    /// Bytes `elems` elements take, if they fill whole blocks.
    pub fn bytes(self, elems: usize) -> Option<usize> {
        elems
            .is_multiple_of(self.block_elems())
            .then(|| elems / self.block_elems() * self.block_bytes())
    }

    /// GGUF's number for the format (`ggml_type`).
    pub const fn gguf_id(self) -> u32 {
        match self {
            DType::F32 => 0,
            DType::F16 => 1,
            DType::Q4_0 => 2,
            DType::Q8_0 => 8,
            DType::Q4K => 12,
            DType::Q5K => 13,
            DType::Q6K => 14,
            DType::Q8K => 15,
            DType::BF16 => 30,
        }
    }

    /// The format GGUF numbers `id`, if it is one of these.
    pub fn from_gguf_id(id: u32) -> Option<DType> {
        [
            DType::F32,
            DType::F16,
            DType::BF16,
            DType::Q4_0,
            DType::Q8_0,
            DType::Q4K,
            DType::Q5K,
            DType::Q6K,
            DType::Q8K,
        ]
        .into_iter()
        .find(|dtype| dtype.gguf_id() == id)
    }
}

//! The compute shaders: GLSL in `shaders/`, compiled to SPIR-V by the
//! build script, one variant per kernel and weight format.
//!
//! Every shader takes its parameters as up to 16 words of push constants,
//! and its data as storage buffers in set 0, in the order of its kernel's
//! [`Kernel::signature`]: read-only ones (`r`) first, then the one it
//! writes (`w`). Weights are read as words in the layout
//! [`super::gpu_block_words`] describes (see `shaders/decode.glsl`).

use crate::DType;

include!(concat!(env!("OUT_DIR"), "/spirv.rs"));

/// Threads in a workgroup of the kernels that work element by element.
pub const LINEAR_THREADS: u32 = 256;
/// Weight rows per workgroup of [`Kernel::MatVec`].
pub const MATVEC_ROWS: u32 = 4;
/// Most tokens [`Kernel::MatVec`] takes; more go to a tiled kernel.
pub const MATVEC_MOST: usize = 8;
/// Weight rows and tokens of a workgroup's tile in [`Kernel::MatTiled`].
pub const TILE_ROWS: u32 = 64;
pub const TILE_TOKENS: u32 = 32;
/// The same for [`Kernel::MatCoop`].
pub const COOP_ROWS: u32 = 64;
pub const COOP_TOKENS: u32 = 64;
/// Widest head [`Kernel::Attention`] takes.
pub const ATTENTION_DIM_MOST: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kernel {
    /// Weights times a few tokens (at most [`MATVEC_MOST`]).
    MatVec,
    /// As [`Kernel::MatVec`], for one token: with fewer sums to keep, more
    /// workgroups fit on the GPU at once.
    MatVec1,
    /// Weights times many tokens, in f32 tiles through shared memory.
    MatTiled,
    /// Weights times many tokens on the matrix units (cooperative
    /// matrices), in f16 with f32 sums.
    MatCoop,
    /// Rows of a weight, by the ids in a value.
    GetRows,
    /// A weight, decoded.
    Dequant,
    Add,
    Mul,
    Scale,
    Silu,
    Gelu,
    RmsNorm,
    LayerNorm,
    Softmax,
    Rope,
    /// Elements of `[b, r, c]` from one place to another, each with its
    /// own strides.
    Copy,
    BatchMatMul,
    /// Attention to a part of the rows of the caches, or to all of them.
    Attention,
    /// The parts of an attention made one.
    AttentionMerge,
}

impl Kernel {
    /// The storage buffers it binds, in order: `r` read, `w` written.
    pub fn signature(self) -> &'static str {
        match self {
            Kernel::MatVec
            | Kernel::MatVec1
            | Kernel::MatTiled
            | Kernel::MatCoop
            | Kernel::GetRows
            | Kernel::Add
            | Kernel::Mul
            | Kernel::BatchMatMul => "rrw",
            Kernel::Attention => "rrrw",
            Kernel::Dequant
            | Kernel::Scale
            | Kernel::Silu
            | Kernel::Gelu
            | Kernel::RmsNorm
            | Kernel::LayerNorm
            | Kernel::Softmax
            | Kernel::Rope
            | Kernel::Copy
            | Kernel::AttentionMerge => "rw",
        }
    }

    /// Whether it reads a weight, and so is made per format.
    pub fn per_format(self) -> bool {
        matches!(
            self,
            Kernel::MatVec
                | Kernel::MatVec1
                | Kernel::MatTiled
                | Kernel::MatCoop
                | Kernel::GetRows
                | Kernel::Dequant
        )
    }
}

/// The name the shaders' build gives a format.
fn format_name(dtype: DType) -> &'static str {
    match dtype {
        DType::F32 => "F32",
        DType::F16 => "F16",
        DType::BF16 => "BF16",
        DType::Q4_0 => "Q4_0",
        DType::Q8_0 => "Q8_0",
        DType::Q4K => "Q4K",
        DType::Q5K => "Q5K",
        DType::Q6K => "Q6K",
        DType::Q8K => panic!("Q8_K is a format for activations, not weights"),
    }
}

/// The SPIR-V of `kernel`, for weights of `dtype` if it reads one.
pub fn spirv(kernel: Kernel, dtype: Option<DType>) -> &'static [u8] {
    let name = format!("{kernel:?}");
    let format = dtype.filter(|_| kernel.per_format()).map(format_name);
    SPIRV
        .iter()
        .find(|(k, f, _)| *k == name && *f == format)
        .map(|(_, _, code)| *code)
        .unwrap_or_else(|| panic!("no shader {name} for {format:?}"))
}

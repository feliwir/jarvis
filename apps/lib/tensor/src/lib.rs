//! Jarvis's inference library.
//!
//! It knows tensors, number formats and operations, not models: a model
//! is a graph its user builds from the operations here (see the `models`
//! crate). One graph is built per evaluation, with fixed shapes, and a
//! backend runs it whole, so that a GPU backend can record it into one
//! submission.
//!
//! - [`DType`] and [`quant`]: number formats, including GGUF's quantized
//!   blocks, with a scalar reference for each.
//! - [`source`]: where weights come from (GGUF and ONNX files).
//! - [`Graph`]: building a computation.
//! - [`Backend`]: running it. [`cpu::Cpu`] picks its kernels by the
//!   processor's SIMD level at run time; [`gpu::Gpu`] (the `gpu` feature)
//!   runs graphs on a GPU through Vulkan. [`auto::Auto`] is whichever of
//!   them is best on this machine.

pub mod auto;
pub mod cpu;
pub mod dtype;
#[cfg(feature = "gpu")]
pub mod gpu;
pub mod graph;
pub mod quant;
pub mod source;

pub use dtype::DType;
pub use graph::{Conv, Graph, Op, Shape, Var};

/// What runs graphs: owns weights and caches, and computes.
pub trait Backend {
    /// A weight matrix as the backend keeps it.
    type Weight;
    /// Memory a graph reads and writes, which keeps its contents from one
    /// run to the next (a model's key and value cache, say).
    type Cache;

    /// Takes a matrix in its file format: `rows` rows of `cols` elements
    /// of `dtype`, laid out row after row as GGUF lays them out.
    fn upload(&self, dtype: DType, rows: usize, cols: usize, bytes: &[u8]) -> Self::Weight;

    /// A cache of `shape`, zero-filled.
    fn cache(&self, shape: Shape) -> Self::Cache;

    /// Copies the first `rows` rows of each batch of `from` into `to`,
    /// which has as many batches and columns, and room for them.
    fn copy_cache(&self, from: &Self::Cache, to: &Self::Cache, rows: usize);

    /// Runs `graph` with `inputs` (one per [`Graph::input`], in order)
    /// and returns the values of its outputs ([`Graph::output`]), in
    /// order.
    fn run(&self, graph: &Graph<'_, Self>, inputs: &[&[f32]]) -> Vec<Vec<f32>>;
}

/// What every weight a backend keeps can say about itself.
pub trait WeightInfo {
    fn dtype(&self) -> DType;
    /// Rows and columns.
    fn dims(&self) -> (usize, usize);
}

/// What every cache a backend keeps can say about itself.
pub trait CacheInfo {
    fn shape(&self) -> Shape;
}

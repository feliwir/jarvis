//! Building a computation.
//!
//! Values are f32 tensors of up to three dimensions, `[batch, rows,
//! cols]`, stored row after row. Weights stay in their own format (see
//! [`DType`](crate::DType)) and are only ever multiplied with, or looked
//! up by row. Shapes are checked as the graph is built, so a backend runs
//! only graphs that make sense.

use crate::{Backend, CacheInfo, WeightInfo};

/// `[batch, rows, cols]`. A matrix has batch 1, a vector also rows 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape(pub [usize; 3]);

impl Shape {
    pub fn batch(self) -> usize {
        self.0[0]
    }

    pub fn rows(self) -> usize {
        self.0[1]
    }

    pub fn cols(self) -> usize {
        self.0[2]
    }

    pub fn elems(self) -> usize {
        self.0.iter().product()
    }
}

/// How a convolution moves over its input (see [`Op::Conv2d`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Conv {
    /// The kernel's height and width.
    pub kernel: (usize, usize),
    pub stride: usize,
    /// Zeros around the input, on each side.
    pub padding: usize,
    /// Each channel by its own kernel (as many groups as channels), not
    /// every channel by every kernel.
    pub depthwise: bool,
}

impl Conv {
    /// The output's height and width for an input of `h` × `w`.
    pub fn output(self, h: usize, w: usize) -> (usize, usize) {
        let (kh, kw) = self.kernel;
        assert!(
            h + 2 * self.padding >= kh && w + 2 * self.padding >= kw && self.stride > 0,
            "conv: {h} × {w} with {self:?}"
        );
        (
            (h + 2 * self.padding - kh) / self.stride + 1,
            (w + 2 * self.padding - kw) / self.stride + 1,
        )
    }
}

/// A value in a graph: the result of one of its operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Var(pub usize);

/// What a value is computed from.
pub enum Op<'a, B: Backend + ?Sized> {
    /// Given to [`Backend::run`].
    Input,
    /// `x` times the transpose of `weight`: `[1, m, k] × [n, k]ᵀ →
    /// [1, m, n]`, the product every linear layer makes.
    MatMul {
        x: Var,
        weight: &'a B::Weight,
    },
    /// The values of `weight`, `[1, rows, cols]` (norms' weights, biases).
    Weight(&'a B::Weight),
    /// Rows `start..start + count` of each batch of `x`.
    Rows {
        x: Var,
        start: usize,
        count: usize,
    },
    /// The rows of `table` that `ids` name (whole numbers, as f32):
    /// `[1, 1, n] → [1, n, cols]`.
    GetRows {
        table: &'a B::Weight,
        ids: Var,
    },
    /// Element by element. `b` repeats over `a`'s rows if it has one row,
    /// and over its batch if it has batch 1.
    Add(Var, Var),
    Mul(Var, Var),
    /// Times a constant.
    Scale(Var, f32),
    /// Each row divided by its root mean square (plus `eps` under the
    /// root).
    RmsNorm {
        x: Var,
        eps: f32,
    },
    /// Each row less its mean, divided by its standard deviation.
    LayerNorm {
        x: Var,
        eps: f32,
    },
    Silu(Var),
    Gelu(Var),
    /// Rotary position embedding of `x`, `[heads, rows, dim]`, row `r`
    /// being at position `position + r`. Pairs of elements `(i, i + dim /
    /// 2)` rotate with `neox`, as Qwen2 and GPT-NeoX do; else neighbours
    /// `(2i, 2i + 1)`, as LLaMA's original weights do.
    Rope {
        x: Var,
        position: usize,
        theta: f32,
        neox: bool,
    },
    /// Softmax of each row. With `causal`, column `c` of row `r` is left
    /// out (weighted 0) unless `c <= r + causal_offset`.
    Softmax {
        x: Var,
        causal: bool,
        causal_offset: usize,
    },
    /// Batched products: `a [b, m, k] × bt [g, n, k]ᵀ → [b, m, n]`, with
    /// `b` a multiple of `g`: batch `i` of `a` takes batch `i / (b / g)`
    /// of `bt` (grouped attention: several query heads share a key head).
    /// With `transposed_b` false, `bt` is `[g, k, n]` instead.
    BatchMatMul {
        a: Var,
        bt: Var,
        transposed_b: bool,
    },
    /// Attention of the queries `q`, `[heads, t, head_dim]`, to the first
    /// `rows` rows of the caches `keys` and `values`, `[kv_heads,
    /// capacity, head_dim]`, `heads` a multiple of `kv_heads` (as for
    /// [`Op::BatchMatMul`]): scores scaled by `scale`, a softmax over
    /// them, the values weighted by it. With `causal`, query row `r` sees
    /// rows up to `r + causal_offset` only. The result is `[1, t, heads ×
    /// head_dim]`: each row's heads side by side.
    Attention {
        q: Var,
        keys: &'a B::Cache,
        values: &'a B::Cache,
        rows: usize,
        causal: bool,
        causal_offset: usize,
        scale: f32,
    },
    /// The same elements as another shape with as many elements.
    Reshape(Var, Shape),
    /// Batch and rows swapped: `[b, r, c] → [r, b, c]`.
    SwapBatchRows(Var),
    /// A convolution of `x`, an image as `[channels, height, width]`,
    /// with the kernels of `weight`, one per output channel, each
    /// `[channels × kh × kw]` (or `[kh × kw]`, depthwise) as ONNX lays
    /// them out; plus `bias`, `[1, outputs]`, if given.
    Conv2d {
        x: Var,
        weight: &'a B::Weight,
        bias: Option<&'a B::Weight>,
        conv: Conv,
    },
    /// Each element, or 0 if below.
    Relu(Var),
    /// `1 / (1 + e^-x)` of each element.
    Sigmoid(Var),
    /// Each channel (as for [`Op::Conv2d`]) times its `scale`, plus its
    /// `shift`, both `[1, channels]`: a batch norm.
    ChannelAffine {
        x: Var,
        scale: &'a B::Weight,
        shift: &'a B::Weight,
    },
    /// Each element, or times its channel's `slope` (`[1, channels]`) if
    /// below 0; channels as for [`Op::Conv2d`].
    Prelu {
        x: Var,
        slope: &'a B::Weight,
    },
    /// The largest of each `size` × `size` square, `stride` apart, of
    /// each channel of an image.
    MaxPool2d {
        x: Var,
        size: usize,
        stride: usize,
    },
    /// An image `factor` times as high and wide, each pixel repeated.
    Upsample {
        x: Var,
        factor: usize,
    },
    /// The first `rows` rows of each batch of `cache`.
    ReadCache {
        cache: &'a B::Cache,
        rows: usize,
    },
    /// Writes `x`, `[b, r, c]`, into rows `row..row + r` of each batch of
    /// `cache`, before anything later in the graph reads it. Its value is
    /// `x`.
    WriteCache {
        cache: &'a B::Cache,
        x: Var,
        row: usize,
    },
}

impl<B: Backend + ?Sized> Op<'_, B> {
    /// The values the operation reads.
    pub fn inputs(&self) -> Vec<Var> {
        match self {
            Op::Input | Op::Weight(_) | Op::ReadCache { .. } => Vec::new(),
            Op::Rows { x, .. }
            | Op::MatMul { x, .. }
            | Op::Scale(x, _)
            | Op::RmsNorm { x, .. }
            | Op::LayerNorm { x, .. }
            | Op::Silu(x)
            | Op::Gelu(x)
            | Op::Rope { x, .. }
            | Op::Softmax { x, .. }
            | Op::Reshape(x, _)
            | Op::SwapBatchRows(x)
            | Op::WriteCache { x, .. }
            | Op::Conv2d { x, .. }
            | Op::Relu(x)
            | Op::Sigmoid(x)
            | Op::ChannelAffine { x, .. }
            | Op::Prelu { x, .. }
            | Op::MaxPool2d { x, .. }
            | Op::Upsample { x, .. } => vec![*x],
            Op::GetRows { ids, .. } => vec![*ids],
            Op::Attention { q, .. } => vec![*q],
            Op::Add(a, b) | Op::Mul(a, b) => vec![*a, *b],
            Op::BatchMatMul { a, bt, .. } => vec![*a, *bt],
        }
    }

    /// The operation's name, for profiles.
    pub fn kind(&self) -> &'static str {
        match self {
            Op::Input => "input",
            Op::Weight(_) => "weight",
            Op::Rows { .. } => "rows",
            Op::MatMul { .. } => "matmul",
            Op::GetRows { .. } => "get_rows",
            Op::Add(..) => "add",
            Op::Mul(..) => "mul",
            Op::Scale(..) => "scale",
            Op::RmsNorm { .. } => "rms_norm",
            Op::LayerNorm { .. } => "layer_norm",
            Op::Silu(_) => "silu",
            Op::Gelu(_) => "gelu",
            Op::Rope { .. } => "rope",
            Op::Softmax { .. } => "softmax",
            Op::BatchMatMul { .. } => "batch_matmul",
            Op::Attention { .. } => "attention",
            Op::Reshape(..) => "reshape",
            Op::SwapBatchRows(_) => "swap",
            Op::ReadCache { .. } => "read_cache",
            Op::WriteCache { .. } => "write_cache",
            Op::Conv2d { .. } => "conv2d",
            Op::Relu(_) => "relu",
            Op::Sigmoid(_) => "sigmoid",
            Op::ChannelAffine { .. } => "channel_affine",
            Op::Prelu { .. } => "prelu",
            Op::MaxPool2d { .. } => "max_pool2d",
            Op::Upsample { .. } => "upsample",
        }
    }
}

/// A node: an operation and the shape of its value.
pub struct Node<'a, B: Backend + ?Sized> {
    pub op: Op<'a, B>,
    pub shape: Shape,
}

/// A computation, built operation by operation.
pub struct Graph<'a, B: Backend + ?Sized> {
    pub nodes: Vec<Node<'a, B>>,
    /// The input nodes, in the order [`Backend::run`] takes their values.
    pub inputs: Vec<Var>,
    /// The values [`Backend::run`] returns, in order.
    pub outputs: Vec<Var>,
}

impl<'a, B: Backend + ?Sized> Default for Graph<'a, B> {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
        }
    }
}

impl<'a, B: Backend + ?Sized> Graph<'a, B> {
    /// The same graph for backend `C`, each weight and cache taken by
    /// `weight` and `cache` (for a backend that hands graphs on to another,
    /// as [`crate::auto::Auto`] does).
    pub fn map<C: Backend + ?Sized>(
        &self,
        weight: impl Fn(&'a B::Weight) -> &'a C::Weight,
        cache: impl Fn(&'a B::Cache) -> &'a C::Cache,
    ) -> Graph<'a, C> {
        let nodes = self
            .nodes
            .iter()
            .map(|node| {
                let op = match node.op {
                    Op::Input => Op::Input,
                    Op::MatMul { x, weight: w } => Op::MatMul {
                        x,
                        weight: weight(w),
                    },
                    Op::Weight(w) => Op::Weight(weight(w)),
                    Op::Rows { x, start, count } => Op::Rows { x, start, count },
                    Op::GetRows { table, ids } => Op::GetRows {
                        table: weight(table),
                        ids,
                    },
                    Op::Add(a, b) => Op::Add(a, b),
                    Op::Mul(a, b) => Op::Mul(a, b),
                    Op::Scale(x, factor) => Op::Scale(x, factor),
                    Op::RmsNorm { x, eps } => Op::RmsNorm { x, eps },
                    Op::LayerNorm { x, eps } => Op::LayerNorm { x, eps },
                    Op::Silu(x) => Op::Silu(x),
                    Op::Gelu(x) => Op::Gelu(x),
                    Op::Rope {
                        x,
                        position,
                        theta,
                        neox,
                    } => Op::Rope {
                        x,
                        position,
                        theta,
                        neox,
                    },
                    Op::Softmax {
                        x,
                        causal,
                        causal_offset,
                    } => Op::Softmax {
                        x,
                        causal,
                        causal_offset,
                    },
                    Op::BatchMatMul {
                        a,
                        bt,
                        transposed_b,
                    } => Op::BatchMatMul {
                        a,
                        bt,
                        transposed_b,
                    },
                    Op::Attention {
                        q,
                        keys,
                        values,
                        rows,
                        causal,
                        causal_offset,
                        scale,
                    } => Op::Attention {
                        q,
                        keys: cache(keys),
                        values: cache(values),
                        rows,
                        causal,
                        causal_offset,
                        scale,
                    },
                    Op::Reshape(x, shape) => Op::Reshape(x, shape),
                    Op::SwapBatchRows(x) => Op::SwapBatchRows(x),
                    Op::ReadCache { cache: c, rows } => Op::ReadCache {
                        cache: cache(c),
                        rows,
                    },
                    Op::WriteCache { cache: c, x, row } => Op::WriteCache {
                        cache: cache(c),
                        x,
                        row,
                    },
                    Op::Conv2d {
                        x,
                        weight: w,
                        bias,
                        conv,
                    } => Op::Conv2d {
                        x,
                        weight: weight(w),
                        bias: bias.map(&weight),
                        conv,
                    },
                    Op::Relu(x) => Op::Relu(x),
                    Op::Sigmoid(x) => Op::Sigmoid(x),
                    Op::ChannelAffine { x, scale, shift } => Op::ChannelAffine {
                        x,
                        scale: weight(scale),
                        shift: weight(shift),
                    },
                    Op::Prelu { x, slope } => Op::Prelu {
                        x,
                        slope: weight(slope),
                    },
                    Op::MaxPool2d { x, size, stride } => Op::MaxPool2d { x, size, stride },
                    Op::Upsample { x, factor } => Op::Upsample { x, factor },
                };
                Node {
                    op,
                    shape: node.shape,
                }
            })
            .collect();
        Graph {
            nodes,
            inputs: self.inputs.clone(),
            outputs: self.outputs.clone(),
        }
    }
}

impl<'a, B: Backend + ?Sized> Graph<'a, B>
where
    B::Weight: WeightInfo,
    B::Cache: CacheInfo,
{
    pub fn new() -> Self {
        Self::default()
    }

    pub fn shape(&self, var: Var) -> Shape {
        self.nodes[var.0].shape
    }

    fn push(&mut self, op: Op<'a, B>, shape: Shape) -> Var {
        self.nodes.push(Node { op, shape });
        Var(self.nodes.len() - 1)
    }

    /// A value given when the graph runs.
    pub fn input(&mut self, shape: Shape) -> Var {
        let var = self.push(Op::Input, shape);
        self.inputs.push(var);
        var
    }

    /// Makes `var` one of the values [`Backend::run`] returns.
    pub fn output(&mut self, var: Var) {
        self.outputs.push(var);
    }

    pub fn matmul(&mut self, x: Var, weight: &'a B::Weight) -> Var {
        let shape = self.shape(x);
        let (n, k) = weight.dims();
        assert!(
            shape.batch() == 1 && shape.cols() == k,
            "matmul: {shape:?} × [{n}, {k}]ᵀ"
        );
        self.push(Op::MatMul { x, weight }, Shape([1, shape.rows(), n]))
    }

    pub fn weight(&mut self, weight: &'a B::Weight) -> Var {
        let (rows, cols) = weight.dims();
        self.push(Op::Weight(weight), Shape([1, rows, cols]))
    }

    pub fn rows(&mut self, x: Var, start: usize, count: usize) -> Var {
        let [b, rows, c] = self.shape(x).0;
        assert!(start + count <= rows, "rows: {start}..+{count} of {rows}");
        self.push(Op::Rows { x, start, count }, Shape([b, count, c]))
    }

    pub fn get_rows(&mut self, table: &'a B::Weight, ids: Var) -> Var {
        let count = self.shape(ids).elems();
        let (_, cols) = table.dims();
        self.push(Op::GetRows { table, ids }, Shape([1, count, cols]))
    }

    fn broadcast(&self, a: Var, b: Var, what: &str) -> Shape {
        let (sa, sb) = (self.shape(a), self.shape(b));
        let fits = sa.cols() == sb.cols()
            && (sb.rows() == sa.rows() || sb.rows() == 1)
            && (sb.batch() == sa.batch() || sb.batch() == 1);
        assert!(fits, "{what}: {sa:?} with {sb:?}");
        sa
    }

    pub fn add(&mut self, a: Var, b: Var) -> Var {
        let shape = self.broadcast(a, b, "add");
        self.push(Op::Add(a, b), shape)
    }

    pub fn mul(&mut self, a: Var, b: Var) -> Var {
        let shape = self.broadcast(a, b, "mul");
        self.push(Op::Mul(a, b), shape)
    }

    pub fn scale(&mut self, x: Var, factor: f32) -> Var {
        let shape = self.shape(x);
        self.push(Op::Scale(x, factor), shape)
    }

    pub fn rms_norm(&mut self, x: Var, eps: f32) -> Var {
        let shape = self.shape(x);
        self.push(Op::RmsNorm { x, eps }, shape)
    }

    pub fn layer_norm(&mut self, x: Var, eps: f32) -> Var {
        let shape = self.shape(x);
        self.push(Op::LayerNorm { x, eps }, shape)
    }

    pub fn silu(&mut self, x: Var) -> Var {
        let shape = self.shape(x);
        self.push(Op::Silu(x), shape)
    }

    pub fn gelu(&mut self, x: Var) -> Var {
        let shape = self.shape(x);
        self.push(Op::Gelu(x), shape)
    }

    pub fn rope(&mut self, x: Var, position: usize, theta: f32, neox: bool) -> Var {
        let shape = self.shape(x);
        assert!(shape.cols().is_multiple_of(2), "rope: odd width {shape:?}");
        self.push(
            Op::Rope {
                x,
                position,
                theta,
                neox,
            },
            shape,
        )
    }

    pub fn softmax(&mut self, x: Var, causal: Option<usize>) -> Var {
        let shape = self.shape(x);
        self.push(
            Op::Softmax {
                x,
                causal: causal.is_some(),
                causal_offset: causal.unwrap_or(0),
            },
            shape,
        )
    }

    pub fn batch_matmul(&mut self, a: Var, bt: Var, transposed_b: bool) -> Var {
        let (sa, sb) = (self.shape(a), self.shape(bt));
        let (n, k) = if transposed_b {
            (sb.rows(), sb.cols())
        } else {
            (sb.cols(), sb.rows())
        };
        assert!(
            sa.cols() == k && sb.batch() > 0 && sa.batch().is_multiple_of(sb.batch()),
            "batch_matmul: {sa:?} × {sb:?} (transposed: {transposed_b})"
        );
        self.push(
            Op::BatchMatMul {
                a,
                bt,
                transposed_b,
            },
            Shape([sa.batch(), sa.rows(), n]),
        )
    }

    pub fn attention(
        &mut self,
        q: Var,
        keys: &'a B::Cache,
        values: &'a B::Cache,
        rows: usize,
        causal: Option<usize>,
        scale: f32,
    ) -> Var {
        let [heads, t, dim] = self.shape(q).0;
        let [kv_heads, capacity, key_dim] = keys.shape().0;
        assert!(
            values.shape() == keys.shape()
                && key_dim == dim
                && rows <= capacity
                && kv_heads > 0
                && heads.is_multiple_of(kv_heads),
            "attention: {:?} to {rows} rows of {:?} and {:?}",
            self.shape(q),
            keys.shape(),
            values.shape()
        );
        self.push(
            Op::Attention {
                q,
                keys,
                values,
                rows,
                causal: causal.is_some(),
                causal_offset: causal.unwrap_or(0),
                scale,
            },
            Shape([1, t, heads * dim]),
        )
    }

    pub fn reshape(&mut self, x: Var, shape: Shape) -> Var {
        assert_eq!(self.shape(x).elems(), shape.elems(), "reshape");
        self.push(Op::Reshape(x, shape), shape)
    }

    pub fn swap_batch_rows(&mut self, x: Var) -> Var {
        let [b, r, c] = self.shape(x).0;
        self.push(Op::SwapBatchRows(x), Shape([r, b, c]))
    }

    /// See [`Op::Conv2d`].
    pub fn conv2d(
        &mut self,
        x: Var,
        weight: &'a B::Weight,
        bias: Option<&'a B::Weight>,
        conv: Conv,
    ) -> Var {
        let [channels, h, w] = self.shape(x).0;
        let (outputs, k) = weight.dims();
        let (kh, kw) = conv.kernel;
        let per_output = if conv.depthwise { 1 } else { channels };
        assert!(
            k == per_output * kh * kw && (!conv.depthwise || outputs == channels),
            "conv2d: {:?} with [{outputs}, {k}] and {conv:?}",
            self.shape(x)
        );
        if let Some(bias) = bias {
            assert_eq!(bias.dims(), (1, outputs), "conv2d: bias");
        }
        let (oh, ow) = conv.output(h, w);
        self.push(
            Op::Conv2d {
                x,
                weight,
                bias,
                conv,
            },
            Shape([outputs, oh, ow]),
        )
    }

    pub fn relu(&mut self, x: Var) -> Var {
        let shape = self.shape(x);
        self.push(Op::Relu(x), shape)
    }

    pub fn sigmoid(&mut self, x: Var) -> Var {
        let shape = self.shape(x);
        self.push(Op::Sigmoid(x), shape)
    }

    /// See [`Op::ChannelAffine`].
    pub fn channel_affine(&mut self, x: Var, scale: &'a B::Weight, shift: &'a B::Weight) -> Var {
        let shape = self.shape(x);
        let channels = (1, shape.batch());
        assert!(
            scale.dims() == channels && shift.dims() == channels,
            "channel_affine: {shape:?}"
        );
        self.push(Op::ChannelAffine { x, scale, shift }, shape)
    }

    /// See [`Op::Prelu`].
    pub fn prelu(&mut self, x: Var, slope: &'a B::Weight) -> Var {
        let shape = self.shape(x);
        assert_eq!(slope.dims(), (1, shape.batch()), "prelu: {shape:?}");
        self.push(Op::Prelu { x, slope }, shape)
    }

    /// See [`Op::MaxPool2d`].
    pub fn max_pool2d(&mut self, x: Var, size: usize, stride: usize) -> Var {
        let [c, h, w] = self.shape(x).0;
        let (oh, ow) = Conv {
            kernel: (size, size),
            stride,
            padding: 0,
            depthwise: true,
        }
        .output(h, w);
        self.push(Op::MaxPool2d { x, size, stride }, Shape([c, oh, ow]))
    }

    /// See [`Op::Upsample`].
    pub fn upsample(&mut self, x: Var, factor: usize) -> Var {
        let [c, h, w] = self.shape(x).0;
        assert!(factor > 0, "upsample by 0");
        self.push(
            Op::Upsample { x, factor },
            Shape([c, h * factor, w * factor]),
        )
    }

    pub fn read_cache(&mut self, cache: &'a B::Cache, rows: usize) -> Var {
        let [b, capacity, c] = cache.shape().0;
        assert!(rows <= capacity, "read_cache: {rows} of {capacity} rows");
        self.push(Op::ReadCache { cache, rows }, Shape([b, rows, c]))
    }

    pub fn write_cache(&mut self, cache: &'a B::Cache, x: Var, row: usize) -> Var {
        let shape = self.shape(x);
        let [b, capacity, c] = cache.shape().0;
        assert!(
            shape.batch() == b && shape.cols() == c && row + shape.rows() <= capacity,
            "write_cache: {shape:?} at row {row} of {:?}",
            cache.shape()
        );
        self.push(Op::WriteCache { cache, x, row }, shape)
    }
}

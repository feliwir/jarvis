//! Small vision networks from ONNX files, run on the `tensor` library.
//!
//! The ONNX file's nodes are turned into the library's operations when it
//! is loaded: convolutions (dense and depthwise), batch norms (folded into
//! the convolution or linear layer before them where they can be, else a
//! per-channel scale and shift), ReLU, PReLU, sigmoid, max pooling,
//! nearest upsampling by whole factors, sums, linear layers (`Gemm`), and
//! the reshapes around them. That covers networks such as YuNet and SFace;
//! a file with other operations is refused when loaded, not when run.
//!
//! Scalar arithmetic on the input (`(x - 127.5) × 0.0078125`) is done to
//! the input before the graph runs. Values keep ONNX's layout: an image
//! `[1, channels, height, width]` is the library's `[channels, height,
//! width]`. The graph is built for each input's size, so a network made
//! for 640 × 640 runs on any size it allows.

use std::collections::HashMap;
use std::io;
use std::path::Path;

use tensor::source::onnx::{Node, Onnx};
use tensor::{Backend, CacheInfo, Conv, DType, Graph, Shape, Var, WeightInfo};

fn unsupported(what: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, format!("ONNX: {what}"))
}

/// One operation, by the names of the values it reads and writes, and
/// the keys of its weights.
#[derive(Debug)]
enum Step {
    Conv {
        weight: String,
        bias: Option<String>,
        conv: Conv,
    },
    Relu,
    Sigmoid,
    Prelu(String),
    /// A batch norm not folded: scale and shift per channel.
    Norm {
        scale: String,
        shift: String,
    },
    MaxPool {
        size: usize,
        stride: usize,
    },
    Upsample(usize),
    Add(String),
    Same,
    Flatten(usize),
    Gemm {
        weight: String,
        bias: Option<String>,
    },
    /// `[1, c, h, w] → [1, h, w, c]`, the only one supported.
    Transpose,
    Reshape(Vec<i64>),
}

/// A network ready to run on a backend.
pub struct Network<B: Backend> {
    /// Each step with the value it reads and the one it writes.
    steps: Vec<(String, Step, String)>,
    weights: HashMap<String, B::Weight>,
    input: String,
    /// Done to the input first: `x × scale + shift`.
    scale: f32,
    shift: f32,
    outputs: Vec<String>,
}

/// A value a network gives: its elements and its ONNX dimensions.
#[derive(Clone, Debug)]
pub struct Output {
    pub values: Vec<f32>,
    pub dims: Vec<usize>,
}

/// The library's shape for ONNX dimensions: leading ones dropped down to
/// three dimensions, ones added up to them.
fn shape_of(dims: &[usize]) -> Shape {
    let mut dims = dims.to_vec();
    while dims.len() > 3 && dims[0] == 1 {
        dims.remove(0);
    }
    assert!(dims.len() <= 3, "a value of {} dimensions", dims.len());
    while dims.len() < 3 {
        dims.insert(0, 1);
    }
    Shape([dims[0], dims[1], dims[2]])
}

/// Everything about a file needed while loading it.
struct Loader<'a, B: Backend> {
    onnx: &'a Onnx,
    backend: &'a B,
    weights: HashMap<String, B::Weight>,
    /// How many nodes read each value.
    readers: HashMap<&'a str, usize>,
}

impl<B: Backend> Loader<'_, B> {
    fn floats(&self, name: &str) -> io::Result<Vec<f32>> {
        self.onnx.floats(name)
    }

    /// Uploads `values` as `[rows, cols]` F32 under `key`.
    fn upload(&mut self, key: &str, rows: usize, cols: usize, values: &[f32]) -> String {
        assert_eq!(values.len(), rows * cols, "{key}");
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let weight = self.backend.upload(DType::F32, rows, cols, &bytes);
        self.weights.insert(key.to_string(), weight);
        key.to_string()
    }

    /// A batch norm's scale and shift per channel.
    fn norm(&self, node: &Node) -> io::Result<(Vec<f32>, Vec<f32>)> {
        let eps = node.float("epsilon").unwrap_or(1e-5);
        let [gamma, beta, mean, var] = [1, 2, 3, 4].map(|i| self.floats(&node.inputs[i]));
        let (gamma, beta, mean, var) = (gamma?, beta?, mean?, var?);
        let scale: Vec<f32> = gamma
            .iter()
            .zip(&var)
            .map(|(g, v)| g / (v + eps).sqrt())
            .collect();
        let shift = beta
            .iter()
            .zip(&mean)
            .zip(&scale)
            .map(|((b, m), s)| b - m * s)
            .collect();
        Ok((scale, shift))
    }

    /// The batch norm right after node `at`, if it alone reads its value
    /// (so it can be folded into it).
    fn norm_after(&self, nodes: &[Node], at: usize) -> Option<usize> {
        let out = nodes[at].outputs[0].as_str();
        let next = nodes.get(at + 1)?;
        (next.op == "BatchNormalization"
            && next.inputs[0] == out
            && self.readers.get(out) == Some(&1)
            && !self.onnx.outputs.iter().any(|o| o == out))
        .then_some(at + 1)
    }
}

impl<B: Backend> Network<B>
where
    B::Weight: WeightInfo,
    B::Cache: CacheInfo,
{
    pub fn open(backend: &B, path: impl AsRef<Path>) -> io::Result<Self> {
        Self::load(backend, &Onnx::open(path)?)
    }

    pub fn load(backend: &B, onnx: &Onnx) -> io::Result<Self> {
        let [input] = onnx.inputs.as_slice() else {
            return Err(unsupported(format!("inputs {:?}", onnx.inputs)));
        };
        let mut loader = Loader {
            onnx,
            backend,
            weights: HashMap::new(),
            readers: HashMap::new(),
        };
        for node in &onnx.nodes {
            for name in &node.inputs {
                *loader.readers.entry(name.as_str()).or_default() += 1;
            }
        }
        let nodes = &onnx.nodes;
        let (mut scale, mut shift) = (1f32, 0f32);
        let mut current_input = input.clone();
        let mut steps = Vec::new();
        let mut at = 0;
        while at < nodes.len() {
            let node = &nodes[at];
            let x = node.inputs.first().cloned().unwrap_or_default();
            let mut out = node.outputs.first().cloned().unwrap_or_default();
            let constant = |i: usize| -> Option<f32> {
                let values = onnx.floats(node.inputs.get(i)?).ok()?;
                (values.len() == 1).then(|| values[0])
            };
            let step = match node.op.as_str() {
                // Scalar arithmetic on the input: done before the graph.
                "Sub" | "Add" | "Mul" | "Div" if x == current_input && constant(1).is_some() => {
                    let c = constant(1).unwrap();
                    match node.op.as_str() {
                        "Sub" => shift -= c,
                        "Add" => shift += c,
                        "Mul" => (scale, shift) = (scale * c, shift * c),
                        _ => (scale, shift) = (scale / c, shift / c),
                    }
                    current_input = out;
                    at += 1;
                    continue;
                }
                "Conv" => {
                    let dims = onnx
                        .dims(&node.inputs[1])
                        .ok_or_else(|| unsupported("Conv: its weight is not in the file"))?;
                    let [outputs, per_group, kh, kw] = *dims else {
                        return Err(unsupported(format!("Conv: weight {dims:?}")));
                    };
                    let group = node.int("group").unwrap_or(1) as usize;
                    let depthwise = group > 1;
                    if depthwise && (per_group != 1 || group != outputs) {
                        return Err(unsupported(format!(
                            "Conv: {group} groups of {per_group} channels"
                        )));
                    }
                    if node
                        .ints("dilations")
                        .is_some_and(|d| d.iter().any(|&d| d != 1))
                    {
                        return Err(unsupported("Conv: dilations"));
                    }
                    let strides = node.ints("strides").unwrap_or(&[1, 1]);
                    let pads = node.ints("pads").unwrap_or(&[0, 0, 0, 0]);
                    if strides.iter().any(|&s| s != strides[0])
                        || pads.iter().any(|&p| p != pads[0])
                        || node.text("auto_pad").is_some_and(|p| p != "NOTSET")
                    {
                        return Err(unsupported(format!(
                            "Conv: strides {strides:?}, pads {pads:?}"
                        )));
                    }
                    let k = per_group * kh * kw;
                    let mut weight = loader.floats(&node.inputs[1])?;
                    let mut bias = match node.inputs.get(2).filter(|b| !b.is_empty()) {
                        Some(b) => Some(loader.floats(b)?),
                        None => None,
                    };
                    if let Some(norm) = loader.norm_after(nodes, at) {
                        let (s, t) = loader.norm(&nodes[norm])?;
                        for (o, row) in weight.chunks_exact_mut(k).enumerate() {
                            row.iter_mut().for_each(|w| *w *= s[o]);
                        }
                        let b = bias.get_or_insert_with(|| vec![0.0; outputs]);
                        for o in 0..outputs {
                            b[o] = b[o] * s[o] + t[o];
                        }
                        out = nodes[norm].outputs[0].clone();
                        at = norm;
                    }
                    let weight = loader.upload(&format!("{out}#w"), outputs, k, &weight);
                    let bias = bias.map(|b| loader.upload(&format!("{out}#b"), 1, outputs, &b));
                    Step::Conv {
                        weight,
                        bias,
                        conv: Conv {
                            kernel: (kh, kw),
                            stride: strides[0] as usize,
                            padding: pads[0] as usize,
                            depthwise,
                        },
                    }
                }
                "BatchNormalization" => {
                    let (s, t) = loader.norm(node)?;
                    let n = s.len();
                    Step::Norm {
                        scale: loader.upload(&format!("{out}#s"), 1, n, &s),
                        shift: loader.upload(&format!("{out}#t"), 1, n, &t),
                    }
                }
                "Gemm" => {
                    if node.float("alpha").unwrap_or(1.0) != 1.0
                        || node.float("beta").unwrap_or(1.0) != 1.0
                        || node.int("transA").unwrap_or(0) != 0
                    {
                        return Err(unsupported("Gemm: alpha, beta or transA"));
                    }
                    let dims = onnx
                        .dims(&node.inputs[1])
                        .ok_or_else(|| unsupported("Gemm: its weight is not in the file"))?;
                    let [rows, cols] = *dims else {
                        return Err(unsupported(format!("Gemm: weight {dims:?}")));
                    };
                    let mut weight = loader.floats(&node.inputs[1])?;
                    // As [outputs, inputs].
                    let (n, k) = if node.int("transB").unwrap_or(0) == 1 {
                        (rows, cols)
                    } else {
                        let mut t = vec![0f32; rows * cols];
                        for r in 0..rows {
                            for c in 0..cols {
                                t[c * rows + r] = weight[r * cols + c];
                            }
                        }
                        weight = t;
                        (cols, rows)
                    };
                    let mut bias = match node.inputs.get(2).filter(|b| !b.is_empty()) {
                        Some(b) => Some(loader.floats(b)?),
                        None => None,
                    };
                    if bias.as_ref().is_some_and(|b| b.len() != n) {
                        return Err(unsupported("Gemm: a bias not one per output"));
                    }
                    if let Some(norm) = loader.norm_after(nodes, at) {
                        let (s, t) = loader.norm(&nodes[norm])?;
                        for (o, row) in weight.chunks_exact_mut(k).enumerate() {
                            row.iter_mut().for_each(|w| *w *= s[o]);
                        }
                        let b = bias.get_or_insert_with(|| vec![0.0; n]);
                        for o in 0..n {
                            b[o] = b[o] * s[o] + t[o];
                        }
                        out = nodes[norm].outputs[0].clone();
                        at = norm;
                    }
                    Step::Gemm {
                        weight: loader.upload(&format!("{out}#w"), n, k, &weight),
                        bias: bias.map(|b| loader.upload(&format!("{out}#b"), 1, n, &b)),
                    }
                }
                "PRelu" => {
                    let slope = loader.floats(&node.inputs[1])?;
                    Step::Prelu(loader.upload(&format!("{out}#a"), 1, slope.len(), &slope))
                }
                "Relu" => Step::Relu,
                "Sigmoid" => Step::Sigmoid,
                "Dropout" | "Identity" => Step::Same,
                "Add" => Step::Add(node.inputs[1].clone()),
                "MaxPool" => {
                    let kernel = node.ints("kernel_shape").unwrap_or(&[]);
                    let strides = node.ints("strides").unwrap_or(kernel);
                    let pads = node.ints("pads").unwrap_or(&[0, 0, 0, 0]);
                    let fine = kernel.len() == 2
                        && kernel[0] == kernel[1]
                        && strides.len() == 2
                        && strides[0] == strides[1]
                        && pads.iter().all(|&p| p == 0)
                        && node.int("ceil_mode").unwrap_or(0) == 0;
                    if !fine {
                        return Err(unsupported(format!(
                            "MaxPool: kernel {kernel:?}, strides {strides:?}, pads {pads:?}"
                        )));
                    }
                    Step::MaxPool {
                        size: kernel[0] as usize,
                        stride: strides[0] as usize,
                    }
                }
                "Resize" | "Upsample" => {
                    let scales = node
                        .inputs
                        .iter()
                        .skip(1)
                        .filter(|name| !name.is_empty())
                        .find_map(|name| onnx.floats(name).ok().filter(|s| s.len() == 4))
                        .ok_or_else(|| unsupported("Resize: by sizes, not scales"))?;
                    let factor = scales[2];
                    if node.text("mode").is_some_and(|m| m != "nearest")
                        || scales[0] != 1.0
                        || scales[1] != 1.0
                        || scales[3] != factor
                        || factor.fract() != 0.0
                        || factor < 1.0
                    {
                        return Err(unsupported(format!(
                            "Resize: by {scales:?}, {:?}",
                            node.text("mode")
                        )));
                    }
                    Step::Upsample(factor as usize)
                }
                "Flatten" => Step::Flatten(node.int("axis").unwrap_or(1) as usize),
                "Transpose" => {
                    let perm = node.ints("perm").unwrap_or(&[]).to_vec();
                    if perm != [0, 2, 3, 1] {
                        return Err(unsupported(format!("Transpose by {perm:?}")));
                    }
                    Step::Transpose
                }
                "Reshape" => Step::Reshape(
                    onnx.ints(&node.inputs[1])
                        .ok_or_else(|| unsupported("Reshape: a shape not in the file"))?
                        .to_vec(),
                ),
                op => return Err(unsupported(format!("the operation {op}"))),
            };
            let x = if x == current_input { input.clone() } else { x };
            steps.push((x, step, out));
            at += 1;
        }
        Ok(Network {
            steps,
            weights: loader.weights,
            input: input.clone(),
            scale,
            shift,
            outputs: onnx.outputs.clone(),
        })
    }

    /// Runs the network on `input`, of ONNX dimensions `dims` (`[1,
    /// channels, height, width]`), and gives its outputs, in order.
    pub fn run(&self, backend: &B, input: &[f32], dims: &[usize]) -> Vec<Output> {
        let input: Vec<f32> = if self.scale == 1.0 && self.shift == 0.0 {
            input.to_vec()
        } else {
            input.iter().map(|v| v * self.scale + self.shift).collect()
        };
        let mut graph = Graph::new();
        let mut values: HashMap<&str, (Var, Vec<usize>)> = HashMap::new();
        let var = graph.input(shape_of(dims));
        values.insert(&self.input, (var, dims.to_vec()));
        for (x, step, out) in &self.steps {
            let (x, d) = values
                .get(x.as_str())
                .cloned()
                .unwrap_or_else(|| panic!("{x} read before it is made"));
            let w = |key: &str| &self.weights[key];
            let (var, dims) = match step {
                Step::Conv { weight, bias, conv } => {
                    let var = graph.conv2d(x, w(weight), bias.as_deref().map(w), *conv);
                    let [c, h, wd] = graph.shape(var).0;
                    (var, vec![1, c, h, wd])
                }
                Step::Relu => (graph.relu(x), d),
                Step::Sigmoid => (graph.sigmoid(x), d),
                Step::Prelu(slope) => (graph.prelu(x, w(slope)), d),
                Step::Norm { scale, shift } if d.len() == 4 => {
                    (graph.channel_affine(x, w(scale), w(shift)), d)
                }
                Step::Norm { scale, shift } => {
                    let (s, t) = (graph.weight(w(scale)), graph.weight(w(shift)));
                    let scaled = graph.mul(x, s);
                    (graph.add(scaled, t), d)
                }
                Step::MaxPool { size, stride } => {
                    let var = graph.max_pool2d(x, *size, *stride);
                    let [c, h, wd] = graph.shape(var).0;
                    (var, vec![1, c, h, wd])
                }
                Step::Upsample(factor) => {
                    let var = graph.upsample(x, *factor);
                    let [c, h, wd] = graph.shape(var).0;
                    (var, vec![1, c, h, wd])
                }
                Step::Add(other) => {
                    let (other, _) = values[other.as_str()];
                    (graph.add(x, other), d)
                }
                Step::Same => (x, d),
                Step::Flatten(axis) => {
                    let dims = vec![d[..*axis].iter().product(), d[*axis..].iter().product()];
                    (graph.reshape(x, shape_of(&dims)), dims)
                }
                Step::Gemm { weight, bias } => {
                    let mut var = graph.matmul(x, w(weight));
                    if let Some(bias) = bias {
                        let b = graph.weight(w(bias));
                        var = graph.add(var, b);
                    }
                    (var, vec![d[0], graph.shape(var).cols()])
                }
                Step::Transpose => {
                    // [1, c, h, w] → [1, h, w, c]: channels and pixels
                    // swapped.
                    let (c, pixels) = (d[1], d[2] * d[3]);
                    let flat = graph.reshape(x, Shape([c, pixels, 1]));
                    let swapped = graph.swap_batch_rows(flat);
                    let dims = vec![1, d[2], d[3], c];
                    (graph.reshape(swapped, shape_of(&dims)), dims)
                }
                Step::Reshape(target) => {
                    let elems: usize = d.iter().product();
                    let mut dims: Vec<usize> = target
                        .iter()
                        .enumerate()
                        .map(|(i, &t)| match t {
                            0 => d[i],
                            -1 => 0,
                            t => t as usize,
                        })
                        .collect();
                    if let Some(free) = target.iter().position(|&t| t == -1) {
                        let known: usize = dims.iter().filter(|&&v| v != 0).product();
                        dims[free] = elems / known.max(1);
                    }
                    (graph.reshape(x, shape_of(&dims)), dims)
                }
            };
            values.insert(out, (var, dims));
        }
        let outputs: Vec<(Var, Vec<usize>)> = self
            .outputs
            .iter()
            .map(|name| values[name.as_str()].clone())
            .collect();
        for (var, _) in &outputs {
            graph.output(*var);
        }
        backend
            .run(&graph, &[&input])
            .into_iter()
            .zip(outputs)
            .map(|(values, (_, dims))| Output { values, dims })
            .collect()
    }

    /// The names of its outputs, in the order [`Network::run`] gives them.
    pub fn outputs(&self) -> &[String] {
        &self.outputs
    }
}

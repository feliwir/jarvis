//! Running a graph on the processor, node by node.

use std::borrow::Cow;

use super::{Cpu, kernels};
use crate::graph::{Graph, Op, Shape};

pub(super) fn run(cpu: &Cpu, graph: &Graph<'_, Cpu>, inputs: &[&[f32]]) -> Vec<Vec<f32>> {
    assert_eq!(inputs.len(), graph.inputs.len(), "inputs");
    // Inputs are read where they are, and reshapes share their input's
    // values until something changes them.
    let mut values: Vec<Cow<'_, [f32]>> = Vec::with_capacity(graph.nodes.len());
    let mut next_input = 0;
    for node in &graph.nodes {
        let shape = node.shape;
        let value = match &node.op {
            Op::Input => {
                let input = inputs[next_input];
                next_input += 1;
                assert_eq!(input.len(), shape.elems(), "input {next_input}: {shape:?}");
                Cow::Borrowed(input)
            }
            Op::Reshape(x, _) => values[x.0].clone(),
            Op::Weight(weight) => weight.values(),
            op => Cow::Owned(compute(cpu, graph, op, shape, &values)),
        };
        debug_assert_eq!(value.len(), shape.elems());
        values.push(value);
    }
    // Each output moved out, unless an earlier output was the same value.
    let mut outputs: Vec<Vec<f32>> = Vec::with_capacity(graph.outputs.len());
    for (i, var) in graph.outputs.iter().enumerate() {
        let value = match graph.outputs[..i].iter().position(|v| v.0 == var.0) {
            Some(earlier) => outputs[earlier].clone(),
            None => std::mem::take(&mut values[var.0]).into_owned(),
        };
        outputs.push(value);
    }
    outputs
}

/// The values of the operation `op`, of `shape`, from `values`, the ones
/// before it.
fn compute(
    cpu: &Cpu,
    graph: &Graph<'_, Cpu>,
    op: &Op<'_, Cpu>,
    shape: Shape,
    values: &[Cow<'_, [f32]>],
) -> Vec<f32> {
    match op {
        Op::MatMul { x, weight } => {
            let prepared = kernels::prepare(
                cpu.kernels,
                weight.dtype,
                &values[x.0],
                weight.cols,
                &cpu.pool,
            );
            let mut out = Vec::with_capacity(shape.elems());
            let shared = kernels::Out::uninit(&mut out.spare_capacity_mut()[..shape.elems()]);
            cpu.pool.split(kernels::matmul_units(weight), |units| {
                kernels::matmul_part(cpu.kernels, weight, &prepared, units, &shared);
            });
            // SAFETY: the product wrote every element (`matmul_part`
            // writes all of its units' columns, and the split covers
            // every unit).
            unsafe { out.set_len(shape.elems()) };
            out
        }
        Op::Rows { x, start, count } => {
            let [b, rows, c] = graph.shape(*x).0;
            let input = &values[x.0];
            let mut out = Vec::with_capacity(b * count * c);
            for i in 0..b {
                out.extend_from_slice(
                    &input[(i * rows + start) * c..(i * rows + start + count) * c],
                );
            }
            out
        }
        Op::GetRows { table, ids } => {
            let mut out = vec![0.0; shape.elems()];
            for (row, &id) in out.chunks_exact_mut(shape.cols()).zip(values[ids.0].iter()) {
                let id = id as usize;
                assert!(id < table.rows, "row {id} of {}", table.rows);
                table.dequantize_row(id, row);
            }
            out
        }
        Op::Add(a, b) => broadcast(
            graph.shape(*a),
            &values[a.0],
            graph.shape(*b),
            &values[b.0],
            |x, y| x + y,
        ),
        Op::Mul(a, b) => broadcast(
            graph.shape(*a),
            &values[a.0],
            graph.shape(*b),
            &values[b.0],
            |x, y| x * y,
        ),
        Op::Scale(x, factor) => values[x.0].iter().map(|v| v * factor).collect(),
        Op::RmsNorm { x, eps } => {
            let mut out = values[x.0].to_vec();
            for row in out.chunks_exact_mut(shape.cols()) {
                let mean = row.iter().map(|v| v * v).sum::<f32>() / row.len() as f32;
                let scale = 1.0 / (mean + eps).sqrt();
                row.iter_mut().for_each(|v| *v *= scale);
            }
            out
        }
        Op::LayerNorm { x, eps } => {
            let mut out = values[x.0].to_vec();
            for row in out.chunks_exact_mut(shape.cols()) {
                let n = row.len() as f32;
                let mean = row.iter().sum::<f32>() / n;
                let var = row.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / n;
                let scale = 1.0 / (var + eps).sqrt();
                row.iter_mut().for_each(|v| *v = (*v - mean) * scale);
            }
            out
        }
        Op::Silu(x) => values[x.0]
            .iter()
            .map(|&v| v / (1.0 + (-v).exp()))
            .collect(),
        Op::Gelu(x) => values[x.0]
            .iter()
            .map(|&v| {
                // The tanh approximation, as llama.cpp computes it.
                const SQRT_2_OVER_PI: f32 = 0.797_884_6;
                0.5 * v * (1.0 + (SQRT_2_OVER_PI * v * (1.0 + 0.044_715 * v * v)).tanh())
            })
            .collect(),
        Op::Rope {
            x,
            position,
            theta,
            neox,
        } => {
            let mut out = values[x.0].to_vec();
            rope(&mut out, shape, *position, *theta, *neox);
            out
        }
        Op::Softmax {
            x,
            causal,
            causal_offset,
        } => {
            let mut out = values[x.0].to_vec();
            softmax(&mut out, shape, causal.then_some(*causal_offset));
            out
        }
        Op::BatchMatMul {
            a,
            bt,
            transposed_b,
        } => {
            let mut out = vec![0.0; shape.elems()];
            batch_matmul(
                cpu,
                (graph.shape(*a), &values[a.0]),
                (graph.shape(*bt), &values[bt.0]),
                *transposed_b,
                &mut out,
            );
            out
        }
        Op::SwapBatchRows(x) => {
            let [b, r, c] = graph.shape(*x).0;
            let input = &values[x.0];
            let mut out = vec![0.0; shape.elems()];
            for i in 0..b {
                for j in 0..r {
                    let from = (i * r + j) * c;
                    let to = (j * b + i) * c;
                    out[to..to + c].copy_from_slice(&input[from..from + c]);
                }
            }
            out
        }
        Op::ReadCache { cache, rows } => {
            let data = cache.data.lock().expect("cache");
            let [b, capacity, c] = cache.shape.0;
            let mut out = Vec::with_capacity(b * rows * c);
            for i in 0..b {
                out.extend_from_slice(&data[i * capacity * c..(i * capacity + rows) * c]);
            }
            out
        }
        Op::WriteCache { cache, x, row } => {
            let mut data = cache.data.lock().expect("cache");
            let [b, capacity, c] = cache.shape.0;
            let rows = shape.rows();
            let input = &values[x.0];
            for i in 0..b {
                let to = (i * capacity + row) * c;
                data[to..to + rows * c].copy_from_slice(&input[i * rows * c..(i + 1) * rows * c]);
            }
            input.to_vec()
        }
        Op::Input | Op::Reshape(..) | Op::Weight(..) => unreachable!("handled in `run`"),
    }
}

/// `a op b`, `b` repeating over `a`'s rows or batch where it has one.
fn broadcast(sa: Shape, a: &[f32], sb: Shape, b: &[f32], op: impl Fn(f32, f32) -> f32) -> Vec<f32> {
    let [_, rows, cols] = sa.0;
    let mut out = Vec::with_capacity(a.len());
    for (index, row) in a.chunks_exact(cols).enumerate() {
        let (batch, r) = (index / rows, index % rows);
        let bb = if sb.batch() == 1 { 0 } else { batch };
        let br = if sb.rows() == 1 { 0 } else { r };
        let other = &b[(bb * sb.rows() + br) * cols..][..cols];
        out.extend(row.iter().zip(other).map(|(&x, &y)| op(x, y)));
    }
    out
}

fn rope(data: &mut [f32], shape: Shape, position: usize, theta: f32, neox: bool) {
    let [_, rows, dim] = shape.0;
    let half = dim / 2;
    for (index, row) in data.chunks_exact_mut(dim).enumerate() {
        let pos = (position + index % rows) as f32;
        for i in 0..half {
            let freq = theta.powf(-2.0 * i as f32 / dim as f32);
            let (sin, cos) = (pos * freq).sin_cos();
            let (a, b) = if neox {
                (i, i + half)
            } else {
                (2 * i, 2 * i + 1)
            };
            let (x, y) = (row[a], row[b]);
            row[a] = x * cos - y * sin;
            row[b] = x * sin + y * cos;
        }
    }
}

fn softmax(data: &mut [f32], shape: Shape, causal: Option<usize>) {
    let [_, rows, cols] = shape.0;
    for (index, row) in data.chunks_exact_mut(cols).enumerate() {
        let visible = match causal {
            Some(offset) => (index % rows + offset + 1).min(cols),
            None => cols,
        };
        let max = row[..visible]
            .iter()
            .fold(f32::NEG_INFINITY, |m, &v| m.max(v));
        let mut sum = 0.0;
        for v in &mut row[..visible] {
            *v = (*v - max).exp();
            sum += *v;
        }
        row[..visible].iter_mut().for_each(|v| *v /= sum);
        row[visible..].fill(0.0);
    }
}

fn batch_matmul(
    cpu: &Cpu,
    (sa, a): (Shape, &[f32]),
    (sb, b): (Shape, &[f32]),
    transposed_b: bool,
    out: &mut [f32],
) {
    let [batches, m, k] = sa.0;
    let groups = sb.batch();
    let per_group = batches / groups;
    let n = if transposed_b { sb.rows() } else { sb.cols() };
    for batch in 0..batches {
        let a = &a[batch * m * k..(batch + 1) * m * k];
        let b = &b[(batch / per_group) * k * n..(batch / per_group + 1) * k * n];
        let out = &mut out[batch * m * n..(batch + 1) * m * n];
        if transposed_b {
            for i in 0..m {
                for j in 0..n {
                    out[i * n + j] = cpu
                        .kernels
                        .dot(&a[i * k..(i + 1) * k], &b[j * k..(j + 1) * k]);
                }
            }
        } else {
            for i in 0..m {
                let row = &mut out[i * n..(i + 1) * n];
                row.fill(0.0);
                for l in 0..k {
                    let factor = a[i * k + l];
                    for (o, &v) in row.iter_mut().zip(&b[l * n..(l + 1) * n]) {
                        *o += factor * v;
                    }
                }
            }
        }
    }
}

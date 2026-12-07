//! Running a graph on the processor, node by node.
//!
//! Operations on large values are split across the threads by rows;
//! small ones (a token at a time) run on the calling thread, where
//! waking the others would cost more than it saves.

use std::ops::Deref;
use std::sync::Arc;

use super::{Cpu, CpuCache, kernels};
use crate::graph::{Conv, Graph, Op, Shape, Var};

/// Elements from which an operation is split across the threads.
const SPLIT_FROM: usize = 1 << 14;

/// A value of the graph: borrowed (inputs, F32 weights), or computed and
/// shared by the operations that only see it differently (reshapes,
/// cache writes).
enum Value<'a> {
    Borrowed(&'a [f32]),
    Shared(Arc<Vec<f32>>),
}

impl Deref for Value<'_> {
    type Target = [f32];

    fn deref(&self) -> &[f32] {
        match self {
            Value::Borrowed(values) => values,
            Value::Shared(values) => values,
        }
    }
}

impl Clone for Value<'_> {
    fn clone(&self) -> Self {
        match self {
            Value::Borrowed(values) => Value::Borrowed(values),
            Value::Shared(values) => Value::Shared(values.clone()),
        }
    }
}

impl Value<'_> {
    fn into_vec(self) -> Vec<f32> {
        match self {
            Value::Borrowed(values) => values.to_vec(),
            Value::Shared(values) => {
                Arc::try_unwrap(values).unwrap_or_else(|values| (*values).clone())
            }
        }
    }
}

pub(super) fn run<'a>(cpu: &Cpu, graph: &'a Graph<'a, Cpu>, inputs: &[&'a [f32]]) -> Vec<Vec<f32>> {
    assert_eq!(inputs.len(), graph.inputs.len(), "inputs");
    // Each value is freed after the last operation that reads it, so that
    // a pass holds a few of its values at a time, not all of them.
    let mut last_use: Vec<usize> = (0..graph.nodes.len()).collect();
    for (index, node) in graph.nodes.iter().enumerate() {
        for input in node.op.inputs() {
            last_use[input.0] = index;
        }
    }
    for output in &graph.outputs {
        last_use[output.0] = usize::MAX;
    }
    let free = |value: Value<'_>| {
        if let Value::Shared(shared) = value
            && let Ok(buffer) = Arc::try_unwrap(shared)
        {
            cpu.recycle(buffer);
        }
    };
    let mut values: Vec<Value<'a>> = Vec::with_capacity(graph.nodes.len());
    let mut next_input = 0;
    for (index, node) in graph.nodes.iter().enumerate() {
        let shape = node.shape;
        let started = cpu.profile.as_ref().map(|_| std::time::Instant::now());
        let value = match &node.op {
            Op::Input => {
                let input = inputs[next_input];
                next_input += 1;
                assert_eq!(input.len(), shape.elems(), "input {next_input}: {shape:?}");
                Value::Borrowed(input)
            }
            Op::Reshape(x, _) => values[x.0].clone(),
            Op::Weight(weight) => match weight.values() {
                std::borrow::Cow::Borrowed(values) => Value::Borrowed(values),
                std::borrow::Cow::Owned(values) => Value::Shared(Arc::new(values)),
            },
            Op::WriteCache { cache, x, row } => {
                write_cache(cache, &values[x.0], shape, *row);
                values[x.0].clone()
            }
            op => Value::Shared(Arc::new(compute(cpu, graph, op, shape, &values))),
        };
        debug_assert_eq!(value.len(), shape.elems());
        if let (Some(profile), Some(started)) = (&cpu.profile, started) {
            let mut profile = profile.lock().expect("profile");
            let entry = profile.0.entry(node.op.kind()).or_default();
            entry.0 += 1;
            entry.1 += started.elapsed();
        }
        values.push(value);
        for input in node.op.inputs().into_iter().chain([Var(index)]) {
            if last_use[input.0] == index {
                free(std::mem::replace(
                    &mut values[input.0],
                    Value::Borrowed(&[]),
                ));
            }
        }
    }
    let outputs: Vec<Value<'a>> = graph
        .outputs
        .iter()
        .map(|var| values[var.0].clone())
        .collect();
    // Only the outputs' own references remain, so they move out whole.
    values.into_iter().for_each(free);
    outputs.into_iter().map(Value::into_vec).collect()
}

/// `rows` rows of `cols` elements: row `r` copied from `source(r)`, then
/// changed in place by `then(r, row)`; split across the threads if large.
fn rows_from<'s>(
    cpu: &Cpu,
    rows: usize,
    cols: usize,
    source: impl Fn(usize) -> &'s [f32] + Sync,
    then: impl Fn(usize, &mut [f32]) + Sync,
) -> Vec<f32> {
    let mut out = cpu.buffer(rows * cols);
    let shared = kernels::Out::uninit(&mut out.spare_capacity_mut()[..rows * cols]);
    let part = |range: std::ops::Range<usize>| {
        for r in range {
            let row = shared.write(r * cols, &source(r)[..cols]);
            then(r, row);
        }
    };
    if rows * cols >= SPLIT_FROM && rows > 1 {
        cpu.pool.split(rows, part);
    } else {
        part(0..rows);
    }
    // SAFETY: every row was written.
    unsafe { out.set_len(rows * cols) };
    out
}

/// The same rows of `x` (of `cols`), changed by `then(r, row)`.
fn map_rows(
    cpu: &Cpu,
    x: &[f32],
    cols: usize,
    then: impl Fn(usize, &mut [f32]) + Sync,
) -> Vec<f32> {
    rows_from(
        cpu,
        x.len() / cols,
        cols,
        |r| &x[r * cols..(r + 1) * cols],
        then,
    )
}

/// The values of the operation `op`, of `shape`, from `values`, the ones
/// before it.
fn compute(
    cpu: &Cpu,
    graph: &Graph<'_, Cpu>,
    op: &Op<'_, Cpu>,
    shape: Shape,
    values: &[Value<'_>],
) -> Vec<f32> {
    let cols = shape.cols();
    match op {
        Op::MatMul { x, weight } => {
            let prepared = kernels::prepare(
                cpu.kernels,
                weight.dtype,
                &values[x.0],
                weight.cols,
                &cpu.pool,
            );
            let mut out = cpu.buffer(shape.elems());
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
            let rows = graph.shape(*x).rows();
            let input = &values[x.0];
            rows_from(
                cpu,
                shape.batch() * count,
                cols,
                |r| {
                    let (batch, row) = (r / count, r % count);
                    &input[(batch * rows + start + row) * cols..]
                },
                |_, _| {},
            )
        }
        Op::GetRows { table, ids } => {
            let mut out = cpu.buffer(shape.elems());
            out.resize(shape.elems(), 0.0);
            for (row, &id) in out.chunks_exact_mut(cols).zip(values[ids.0].iter()) {
                let id = id as usize;
                assert!(id < table.rows, "row {id} of {}", table.rows);
                table.dequantize_row(id, row);
            }
            out
        }
        Op::Add(a, b) => broadcast(
            cpu,
            graph.shape(*a),
            &values[a.0],
            graph.shape(*b),
            &values[b.0],
            |x, y| *x += y,
        ),
        Op::Mul(a, b) => broadcast(
            cpu,
            graph.shape(*a),
            &values[a.0],
            graph.shape(*b),
            &values[b.0],
            |x, y| *x *= y,
        ),
        Op::Scale(x, factor) => map_rows(cpu, &values[x.0], cols, |_, row| {
            row.iter_mut().for_each(|v| *v *= factor)
        }),
        Op::RmsNorm { x, eps } => map_rows(cpu, &values[x.0], cols, |_, row| {
            let mean = row.iter().map(|v| v * v).sum::<f32>() / row.len() as f32;
            let scale = 1.0 / (mean + eps).sqrt();
            row.iter_mut().for_each(|v| *v *= scale);
        }),
        Op::LayerNorm { x, eps } => map_rows(cpu, &values[x.0], cols, |_, row| {
            let n = row.len() as f32;
            let mean = row.iter().sum::<f32>() / n;
            let var = row.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / n;
            let scale = 1.0 / (var + eps).sqrt();
            row.iter_mut().for_each(|v| *v = (*v - mean) * scale);
        }),
        Op::Silu(x) => map_rows(cpu, &values[x.0], cols, |_, row| {
            row.iter_mut().for_each(|v| *v /= 1.0 + (-*v).exp());
        }),
        Op::Gelu(x) => map_rows(cpu, &values[x.0], cols, |_, row| {
            // The tanh approximation, as llama.cpp computes it.
            const SQRT_2_OVER_PI: f32 = 0.797_884_6;
            row.iter_mut().for_each(|v| {
                *v = 0.5 * *v * (1.0 + (SQRT_2_OVER_PI * *v * (1.0 + 0.044_715 * *v * *v)).tanh());
            });
        }),
        Op::Rope {
            x,
            position,
            theta,
            neox,
        } => {
            let rows = shape.rows();
            let half = cols / 2;
            let freqs: Vec<f32> = (0..half)
                .map(|i| theta.powf(-2.0 * i as f32 / cols as f32))
                .collect();
            map_rows(cpu, &values[x.0], cols, |r, row| {
                let pos = (position + r % rows) as f32;
                for (i, &freq) in freqs.iter().enumerate() {
                    let (sin, cos) = (pos * freq).sin_cos();
                    let (a, b) = if *neox {
                        (i, i + half)
                    } else {
                        (2 * i, 2 * i + 1)
                    };
                    let (x, y) = (row[a], row[b]);
                    row[a] = x * cos - y * sin;
                    row[b] = x * sin + y * cos;
                }
            })
        }
        Op::Softmax {
            x,
            causal,
            causal_offset,
        } => {
            let rows = shape.rows();
            map_rows(cpu, &values[x.0], cols, |r, row| {
                let visible = if *causal {
                    (r % rows + causal_offset + 1).min(cols)
                } else {
                    cols
                };
                softmax(&mut row[..visible]);
                row[visible..].fill(0.0);
            })
        }
        Op::BatchMatMul {
            a,
            bt,
            transposed_b,
        } => {
            let mut out = cpu.buffer(shape.elems());
            out.resize(shape.elems(), 0.0);
            batch_matmul(
                cpu,
                (graph.shape(*a), &values[a.0]),
                (graph.shape(*bt), &values[bt.0]),
                *transposed_b,
                &mut out,
            );
            out
        }
        Op::Attention {
            q,
            keys,
            values: cached,
            rows,
            causal,
            causal_offset,
            scale,
        } => attention(
            cpu,
            (graph.shape(*q), &values[q.0]),
            keys,
            cached,
            *rows,
            causal.then_some(*causal_offset),
            *scale,
        ),
        Op::SwapBatchRows(x) => {
            let [b, r, _] = graph.shape(*x).0;
            let input = &values[x.0];
            // Row `j × b + i` of the result is row `i × r + j` of `x`.
            rows_from(
                cpu,
                b * r,
                cols,
                |row| {
                    let (j, i) = (row / b, row % b);
                    &input[(i * r + j) * cols..]
                },
                |_, _| {},
            )
        }
        Op::ReadCache { cache, rows } => {
            let data = cache.data.lock().expect("cache");
            let [b, capacity, c] = cache.shape.0;
            let mut out = cpu.buffer(b * rows * c);
            for i in 0..b {
                out.extend_from_slice(&data[i * capacity * c..(i * capacity + rows) * c]);
            }
            out
        }
        Op::Conv2d {
            x,
            weight,
            bias,
            conv,
        } => conv2d(
            cpu,
            (graph.shape(*x), &values[x.0]),
            weight,
            *bias,
            *conv,
            shape,
        ),
        Op::Relu(x) => map_rows(cpu, &values[x.0], cols, |_, row| {
            row.iter_mut().for_each(|v| *v = v.max(0.0));
        }),
        Op::Sigmoid(x) => map_rows(cpu, &values[x.0], cols, |_, row| {
            row.iter_mut().for_each(|v| *v = 1.0 / (1.0 + (-*v).exp()));
        }),
        Op::ChannelAffine { x, scale, shift } => {
            let (scale, shift) = (scale.values(), shift.values());
            let rows = shape.rows();
            map_rows(cpu, &values[x.0], cols, |r, row| {
                let (a, b) = (scale[r / rows], shift[r / rows]);
                row.iter_mut().for_each(|v| *v = *v * a + b);
            })
        }
        Op::Prelu { x, slope } => {
            let slope = slope.values();
            let rows = shape.rows();
            map_rows(cpu, &values[x.0], cols, |r, row| {
                let a = slope[r / rows];
                row.iter_mut()
                    .for_each(|v| *v = if *v < 0.0 { *v * a } else { *v });
            })
        }
        Op::MaxPool2d { x, size, stride } => {
            let [_, h, w] = graph.shape(*x).0;
            let input = &values[x.0];
            let oh = shape.rows();
            make_rows(cpu, shape.batch() * oh, cols, |r, row| {
                let (c, oy) = (r / oh, r % oh);
                let plane = &input[c * h * w..(c + 1) * h * w];
                for (ox, out) in row.iter_mut().enumerate() {
                    let mut most = f32::NEG_INFINITY;
                    for y in oy * stride..oy * stride + size {
                        for &v in &plane[y * w + ox * stride..][..*size] {
                            most = most.max(v);
                        }
                    }
                    *out = most;
                }
            })
        }
        Op::Upsample { x, factor } => {
            let [_, h, w] = graph.shape(*x).0;
            let input = &values[x.0];
            let oh = shape.rows();
            make_rows(cpu, shape.batch() * oh, cols, |r, row| {
                let (c, oy) = (r / oh, r % oh);
                let from = &input[(c * h + oy / factor) * w..][..w];
                for (ox, out) in row.iter_mut().enumerate() {
                    *out = from[ox / factor];
                }
            })
        }
        Op::Input | Op::Reshape(..) | Op::Weight(..) | Op::WriteCache { .. } => {
            unreachable!("handled in `run`")
        }
    }
}

/// `rows` rows of `cols` elements, row `r` made by `make(r, row)` (from
/// zeros); split across the threads if large.
fn make_rows(
    cpu: &Cpu,
    rows: usize,
    cols: usize,
    make: impl Fn(usize, &mut [f32]) + Sync,
) -> Vec<f32> {
    let mut out = cpu.buffer(rows * cols);
    out.resize(rows * cols, 0.0);
    let shared = kernels::Out::new(&mut out);
    let part = |range: std::ops::Range<usize>| {
        for r in range {
            make(r, shared.part(r * cols..(r + 1) * cols));
        }
    };
    if rows * cols >= SPLIT_FROM && rows > 1 {
        cpu.pool.split(rows, part);
    } else {
        part(0..rows);
    }
    out
}

/// See [`Op::Conv2d`]. Depthwise, each channel by its kernel directly;
/// else the patches under the kernel as rows ("im2col"), multiplied
/// with the kernels as any linear layer, the result turned back into
/// channels of pixels.
fn conv2d(
    cpu: &Cpu,
    (input, x): (Shape, &[f32]),
    weight: &super::CpuWeight,
    bias: Option<&super::CpuWeight>,
    conv: Conv,
    shape: Shape,
) -> Vec<f32> {
    let [channels, h, w] = input.0;
    let [outputs, oh, ow] = shape.0;
    let (kh, kw) = conv.kernel;
    let (stride, pad) = (conv.stride, conv.padding);
    let bias = bias.map(|b| b.values().into_owned());
    let bias_of = |c: usize| bias.as_ref().map_or(0.0, |b| b[c]);
    // The input pixel under kernel position (ky, kx) for output (oy, ox),
    // if not in the padding.
    let at = |oy: usize, ox: usize, ky: usize, kx: usize| {
        let y = (oy * stride + ky).checked_sub(pad).filter(|&y| y < h)?;
        let x = (ox * stride + kx).checked_sub(pad).filter(|&x| x < w)?;
        Some(y * w + x)
    };
    if conv.depthwise {
        let kernels = weight.values();
        return make_rows(cpu, outputs * oh, ow, |r, row| {
            let (c, oy) = (r / oh, r % oh);
            let plane = &x[c * h * w..(c + 1) * h * w];
            let kernel = &kernels[c * kh * kw..(c + 1) * kh * kw];
            for (ox, out) in row.iter_mut().enumerate() {
                let mut sum = bias_of(c);
                for ky in 0..kh {
                    for kx in 0..kw {
                        if let Some(i) = at(oy, ox, ky, kx) {
                            sum += plane[i] * kernel[ky * kw + kx];
                        }
                    }
                }
                *out = sum;
            }
        });
    }
    let k = channels * kh * kw;
    let pixels = oh * ow;
    let patches = make_rows(cpu, pixels, k, |p, row| {
        let (oy, ox) = (p / ow, p % ow);
        for c in 0..channels {
            for ky in 0..kh {
                for kx in 0..kw {
                    if let Some(i) = at(oy, ox, ky, kx) {
                        row[(c * kh + ky) * kw + kx] = x[c * h * w + i];
                    }
                }
            }
        }
    });
    let prepared = kernels::prepare(cpu.kernels, weight.dtype, &patches, k, &cpu.pool);
    cpu.recycle(patches);
    let mut product = cpu.buffer(pixels * outputs);
    let shared = kernels::Out::uninit(&mut product.spare_capacity_mut()[..pixels * outputs]);
    cpu.pool.split(kernels::matmul_units(weight), |units| {
        kernels::matmul_part(cpu.kernels, weight, &prepared, units, &shared);
    });
    // SAFETY: as for `Op::MatMul`.
    unsafe { product.set_len(pixels * outputs) };
    // `[pixels, outputs]` to `[outputs, pixels]`.
    let out = make_rows(cpu, outputs, pixels, |c, row| {
        let b = bias_of(c);
        for (p, out) in row.iter_mut().enumerate() {
            *out = product[p * outputs + c] + b;
        }
    });
    cpu.recycle(product);
    out
}

fn write_cache(cache: &CpuCache, x: &[f32], shape: Shape, row: usize) {
    let mut data = cache.data.lock().expect("cache");
    let [b, capacity, c] = cache.shape.0;
    let rows = shape.rows();
    for i in 0..b {
        let to = (i * capacity + row) * c;
        data[to..to + rows * c].copy_from_slice(&x[i * rows * c..(i + 1) * rows * c]);
    }
}

/// `a op= b`, `b` repeating over `a`'s rows or batch where it has one.
fn broadcast(
    cpu: &Cpu,
    sa: Shape,
    a: &[f32],
    sb: Shape,
    b: &[f32],
    op: impl Fn(&mut f32, f32) + Sync,
) -> Vec<f32> {
    let [_, rows, cols] = sa.0;
    map_rows(cpu, a, cols, |index, row| {
        let (batch, r) = (index / rows, index % rows);
        let bb = if sb.batch() == 1 { 0 } else { batch };
        let br = if sb.rows() == 1 { 0 } else { r };
        let other = &b[(bb * sb.rows() + br) * cols..][..cols];
        row.iter_mut().zip(other).for_each(|(x, &y)| op(x, y));
    })
}

/// Softmax of `row`, in place.
fn softmax(row: &mut [f32]) {
    let max = row.iter().fold(f32::NEG_INFINITY, |m, &v| m.max(v));
    let mut sum = 0.0;
    for v in row.iter_mut() {
        *v = (*v - max).exp();
        sum += *v;
    }
    let inverse = 1.0 / sum;
    row.iter_mut().for_each(|v| *v *= inverse);
}

/// See [`Op::Attention`]: per head and row of queries, the scores against
/// the visible keys, their softmax, and the values weighted by it, read
/// straight from the caches. Split across the threads by heads and rows.
fn attention(
    cpu: &Cpu,
    (shape, q): (Shape, &[f32]),
    keys: &CpuCache,
    values: &CpuCache,
    rows: usize,
    causal: Option<usize>,
    scale: f32,
) -> Vec<f32> {
    let [heads, t, dim] = shape.0;
    let [kv_heads, capacity, _] = keys.shape.0;
    let per_kv = heads / kv_heads;
    let (keys, values) = (
        keys.data.lock().expect("cache"),
        values.data.lock().expect("cache"),
    );
    let (keys, values): (&[f32], &[f32]) = (&keys, &values);
    let mut out = cpu.buffer(t * heads * dim);
    let shared = kernels::Out::uninit(&mut out.spare_capacity_mut()[..t * heads * dim]);
    let part = |units: std::ops::Range<usize>| {
        let mut scores = vec![0f32; rows];
        let mut sum = vec![0f32; dim];
        for unit in units {
            let (h, i) = (unit / t, unit % t);
            let kv = h / per_kv;
            let visible = causal.map_or(rows, |offset| (i + offset + 1).min(rows));
            let query = &q[(h * t + i) * dim..][..dim];
            let base = kv * capacity * dim;
            for (j, score) in scores[..visible].iter_mut().enumerate() {
                let key = &keys[base + j * dim..][..dim];
                *score = cpu.kernels.dot(query, key) * scale;
            }
            softmax(&mut scores[..visible]);
            sum.fill(0.0);
            for (j, &weight) in scores[..visible].iter().enumerate() {
                cpu.kernels
                    .axpy(weight, &values[base + j * dim..][..dim], &mut sum);
            }
            shared.write((i * heads + h) * dim, &sum);
        }
    };
    let units = heads * t;
    if units > 1 {
        cpu.pool.split(units, part);
    } else {
        part(0..units);
    }
    // SAFETY: every head of every row was written.
    unsafe { out.set_len(t * heads * dim) };
    out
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

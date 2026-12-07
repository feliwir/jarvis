//! Running a graph on the GPU: its operations recorded as dispatches into
//! one command buffer, submitted once, its outputs read back.
//!
//! Values live in buffers from a pool kept across runs. A value's buffer
//! goes back to the pool after the last operation that reads it, and a
//! later operation of the same run may take it: a dispatch waits (a
//! barrier) for the ones before it whose buffers it reads or writes.
//! Dispatches that share nothing, as the products of the queries, keys and
//! values, run side by side.

use std::collections::HashSet;
use std::sync::Arc;

use ash::vk as raw;

use super::shaders::{self, Kernel};
use super::vk::{Buffer, Kind};
use super::{Gpu, Kept, Pipeline};
use crate::DType;
use crate::graph::{Graph, Op, Var};

/// Where a value is.
#[derive(Clone)]
enum Slot {
    /// In the run's pooled buffer of this index.
    Pooled(usize),
    /// In a buffer the run does not own (a weight's).
    Fixed(u64, Arc<Buffer>),
}

/// A buffer the run took from the pool.
struct Taken {
    id: u64,
    buffer: Arc<Buffer>,
    /// Its size class (see [`class`]).
    class: u64,
    /// Values that still need it.
    refs: usize,
    /// Inputs stay theirs for the whole run: they are written before any
    /// dispatch runs, so no earlier dispatch may use their buffer.
    pinned: bool,
    returned: bool,
}

/// One dispatch: the kernel, its storage buffers in its signature's
/// order, its parameters and its workgroups.
struct Dispatch {
    kernel: Kernel,
    dtype: Option<DType>,
    buffers: Vec<(u64, Arc<Buffer>)>,
    params: [u32; 16],
    groups: (u32, u32, u32),
}

/// The size class of a buffer for `bytes`: a power of two, so that values
/// of similar sizes share buffers.
fn class(bytes: u64) -> u64 {
    bytes.max(256).next_power_of_two()
}

/// Workgroups for `count` of them in a line, folded into two dimensions
/// (one holds at most 65535); the shaders unfold them (`linear_group`).
fn line(count: usize) -> (u32, u32, u32) {
    let count = count.max(1) as u32;
    let x = count.min(65535);
    (x, count.div_ceil(x), 1)
}

/// Workgroups of the element-wise kernels for `elems` elements.
fn linear_groups(elems: usize) -> (u32, u32, u32) {
    line(elems.div_ceil(shaders::LINEAR_THREADS as usize))
}

struct Run<'k> {
    gpu: &'k Gpu,
    kept: &'k mut Kept,
    taken: Vec<Taken>,
    dispatches: Vec<Dispatch>,
}

impl Run<'_> {
    /// A buffer for `elems` values, with one reference.
    fn take(&mut self, elems: usize) -> Slot {
        let class = class(elems as u64 * 4);
        let (id, buffer) = match self.kept.pool.get_mut(&class).and_then(Vec::pop) {
            Some(free) => free,
            None => (super::next_id(), self.gpu.device_buffer(class)),
        };
        self.taken.push(Taken {
            id,
            buffer,
            class,
            refs: 1,
            pinned: false,
            returned: false,
        });
        Slot::Pooled(self.taken.len() - 1)
    }

    fn buffer(&self, slot: &Slot) -> (u64, Arc<Buffer>) {
        match slot {
            Slot::Pooled(i) => (self.taken[*i].id, self.taken[*i].buffer.clone()),
            Slot::Fixed(id, buffer) => (*id, buffer.clone()),
        }
    }

    fn hold(&mut self, slot: &Slot) {
        if let Slot::Pooled(i) = slot {
            self.taken[*i].refs += 1;
        }
    }

    /// Drops a reference; the buffer goes back to the pool with the last.
    fn release(&mut self, slot: &Slot) {
        if let Slot::Pooled(i) = *slot {
            let taken = &mut self.taken[i];
            taken.refs -= 1;
            if taken.refs == 0 && !taken.pinned {
                taken.returned = true;
                let free = (taken.id, taken.buffer.clone());
                self.kept.pool.entry(taken.class).or_default().push(free);
            }
        }
    }

    fn dispatch(
        &mut self,
        kernel: Kernel,
        dtype: Option<DType>,
        buffers: Vec<(u64, Arc<Buffer>)>,
        words: &[u32],
        groups: (u32, u32, u32),
    ) {
        debug_assert_eq!(buffers.len(), kernel.signature().len());
        let mut params = [0u32; 16];
        params[..words.len()].copy_from_slice(words);
        self.dispatches.push(Dispatch {
            kernel,
            dtype,
            buffers,
            params,
            groups,
        });
    }

    /// `[b, r, c]` elements from `src` to `dst`, each at a start and with
    /// a batch and a row stride.
    fn copy(
        &mut self,
        src: (u64, Arc<Buffer>),
        dst: (u64, Arc<Buffer>),
        shape: [usize; 3],
        from: [usize; 3],
        to: [usize; 3],
    ) {
        let [b, r, c] = shape;
        let elems = b * r * c;
        if elems == 0 {
            return;
        }
        let words: Vec<u32> = [elems, r, c]
            .into_iter()
            .chain(from)
            .chain(to)
            .map(|v| v as u32)
            .collect();
        self.dispatch(
            Kernel::Copy,
            None,
            vec![src, dst],
            &words,
            linear_groups(elems),
        );
    }
}

pub(super) fn run<'a>(gpu: &Gpu, graph: &'a Graph<'a, Gpu>, inputs: &[&[f32]]) -> Vec<Vec<f32>> {
    assert_eq!(inputs.len(), graph.inputs.len(), "inputs");
    let started = std::time::Instant::now();
    let mut kept = gpu.kept.lock().expect("the GPU's state");
    let mut last_use: Vec<usize> = (0..graph.nodes.len()).collect();
    for (index, node) in graph.nodes.iter().enumerate() {
        for input in node.op.inputs() {
            last_use[input.0] = index;
        }
    }
    for output in &graph.outputs {
        last_use[output.0] = usize::MAX;
    }
    let mut run = Run {
        gpu,
        kept: &mut kept,
        taken: Vec::new(),
        dispatches: Vec::new(),
    };
    let mut writes: Vec<(Arc<Buffer>, &[f32])> = Vec::new();
    let mut values: Vec<Slot> = Vec::with_capacity(graph.nodes.len());
    let mut next_input = 0;
    for (index, node) in graph.nodes.iter().enumerate() {
        let shape = node.shape;
        let elems = shape.elems();
        let cols = shape.cols();
        let slot = match &node.op {
            Op::Input => {
                let input = inputs[next_input];
                next_input += 1;
                assert_eq!(input.len(), elems, "input {next_input}: {shape:?}");
                let slot = run.take(elems);
                if let Slot::Pooled(i) = slot {
                    run.taken[i].pinned = true;
                    writes.push((run.taken[i].buffer.clone(), input));
                }
                slot
            }
            Op::Reshape(x, _) => {
                let slot = values[x.0].clone();
                run.hold(&slot);
                slot
            }
            Op::Weight(weight) if weight.dtype == DType::F32 && weight.parts.len() == 1 => {
                Slot::Fixed(weight.parts[0].id, weight.parts[0].buffer.clone())
            }
            Op::Weight(weight) => {
                let out = run.take(elems);
                let target = run.buffer(&out);
                for part in &weight.parts {
                    let count = part.rows * weight.cols;
                    run.dispatch(
                        Kernel::Dequant,
                        Some(weight.dtype),
                        vec![(part.id, part.buffer.clone()), target.clone()],
                        &[
                            count as u32,
                            weight.cols as u32,
                            weight.row_words as u32,
                            (part.first * weight.cols) as u32,
                        ],
                        linear_groups(count),
                    );
                }
                out
            }
            Op::MatMul { x, weight } => {
                let m = graph.shape(*x).rows();
                let k = weight.cols;
                assert!(
                    k.is_multiple_of(32),
                    "matmul on the GPU: {k} columns are not a multiple of 32"
                );
                let out = run.take(elems);
                let (input, target) = (run.buffer(&values[x.0]), run.buffer(&out));
                for part in &weight.parts {
                    let words = [
                        part.rows as u32,
                        (k / 32) as u32,
                        m as u32,
                        weight.rows as u32,
                        part.first as u32,
                        weight.row_words as u32,
                    ];
                    let buffers = vec![
                        (part.id, part.buffer.clone()),
                        input.clone(),
                        target.clone(),
                    ];
                    let (kernel, groups) = if m <= shaders::MATVEC_MOST {
                        (
                            if m == 1 {
                                Kernel::MatVec1
                            } else {
                                Kernel::MatVec
                            },
                            line(part.rows.div_ceil(shaders::MATVEC_ROWS as usize)),
                        )
                    } else if gpu.coop {
                        (
                            Kernel::MatCoop,
                            (
                                part.rows.div_ceil(shaders::COOP_ROWS as usize) as u32,
                                m.div_ceil(shaders::COOP_TOKENS as usize) as u32,
                                1,
                            ),
                        )
                    } else {
                        (
                            Kernel::MatTiled,
                            (
                                part.rows.div_ceil(shaders::TILE_ROWS as usize) as u32,
                                m.div_ceil(shaders::TILE_TOKENS as usize) as u32,
                                1,
                            ),
                        )
                    };
                    run.dispatch(kernel, Some(weight.dtype), buffers, &words, groups);
                }
                out
            }
            Op::Rows { x, start, count } => {
                let rows = graph.shape(*x).rows();
                let out = run.take(elems);
                let (src, dst) = (run.buffer(&values[x.0]), run.buffer(&out));
                run.copy(
                    src,
                    dst,
                    [shape.batch(), *count, cols],
                    [start * cols, rows * cols, cols],
                    [0, count * cols, cols],
                );
                out
            }
            Op::GetRows { table, ids } => {
                let out = run.take(elems);
                let (ids, target) = (run.buffer(&values[ids.0]), run.buffer(&out));
                for part in &table.parts {
                    run.dispatch(
                        Kernel::GetRows,
                        Some(table.dtype),
                        vec![(part.id, part.buffer.clone()), ids.clone(), target.clone()],
                        &[
                            elems as u32,
                            cols as u32,
                            table.row_words as u32,
                            part.first as u32,
                            part.rows as u32,
                        ],
                        linear_groups(elems),
                    );
                }
                out
            }
            Op::Add(a, b) | Op::Mul(a, b) => {
                let kernel = if matches!(node.op, Op::Add(..)) {
                    Kernel::Add
                } else {
                    Kernel::Mul
                };
                let sb = graph.shape(*b);
                let out = run.take(elems);
                let buffers = vec![
                    run.buffer(&values[a.0]),
                    run.buffer(&values[b.0]),
                    run.buffer(&out),
                ];
                let batch_stride = if sb.batch() == 1 { 0 } else { sb.rows() * cols };
                let row_stride = if sb.rows() == 1 { 0 } else { cols };
                run.dispatch(
                    kernel,
                    None,
                    buffers,
                    &[
                        elems as u32,
                        cols as u32,
                        shape.rows() as u32,
                        batch_stride as u32,
                        row_stride as u32,
                    ],
                    linear_groups(elems),
                );
                out
            }
            Op::Scale(x, _) | Op::Silu(x) | Op::Gelu(x) => {
                let (kernel, factor) = match node.op {
                    Op::Scale(_, factor) => (Kernel::Scale, factor),
                    Op::Silu(_) => (Kernel::Silu, 0.0),
                    _ => (Kernel::Gelu, 0.0),
                };
                let out = run.take(elems);
                let buffers = vec![run.buffer(&values[x.0]), run.buffer(&out)];
                run.dispatch(
                    kernel,
                    None,
                    buffers,
                    &[elems as u32, factor.to_bits()],
                    linear_groups(elems),
                );
                out
            }
            Op::RmsNorm { x, eps } | Op::LayerNorm { x, eps } => {
                let kernel = if matches!(node.op, Op::RmsNorm { .. }) {
                    Kernel::RmsNorm
                } else {
                    Kernel::LayerNorm
                };
                let rows = elems / cols;
                let out = run.take(elems);
                let buffers = vec![run.buffer(&values[x.0]), run.buffer(&out)];
                run.dispatch(
                    kernel,
                    None,
                    buffers,
                    &[rows as u32, cols as u32, eps.to_bits()],
                    line(rows),
                );
                out
            }
            Op::Softmax {
                x,
                causal,
                causal_offset,
            } => {
                let rows = elems / cols;
                let out = run.take(elems);
                let buffers = vec![run.buffer(&values[x.0]), run.buffer(&out)];
                run.dispatch(
                    Kernel::Softmax,
                    None,
                    buffers,
                    &[
                        rows as u32,
                        cols as u32,
                        shape.rows() as u32,
                        *causal as u32,
                        *causal_offset as u32,
                    ],
                    line(rows),
                );
                out
            }
            Op::Rope {
                x,
                position,
                theta,
                neox,
            } => {
                let out = run.take(elems);
                let buffers = vec![run.buffer(&values[x.0]), run.buffer(&out)];
                run.dispatch(
                    Kernel::Rope,
                    None,
                    buffers,
                    &[
                        (elems / 2) as u32,
                        shape.rows() as u32,
                        cols as u32,
                        *position as u32,
                        theta.to_bits(),
                        *neox as u32,
                    ],
                    linear_groups(elems / 2),
                );
                out
            }
            Op::SwapBatchRows(x) => {
                let [b, r, c] = graph.shape(*x).0;
                let out = run.take(elems);
                let (src, dst) = (run.buffer(&values[x.0]), run.buffer(&out));
                // Element (p, q) of the result is (q, p) of x.
                run.copy(src, dst, [r, b, c], [0, c, r * c], [0, b * c, c]);
                out
            }
            Op::ReadCache { cache, rows } => {
                let [b, capacity, c] = cache.shape.0;
                let out = run.take(elems);
                let dst = run.buffer(&out);
                run.copy(
                    (cache.id, cache.buffer.clone()),
                    dst,
                    [b, *rows, c],
                    [0, capacity * c, c],
                    [0, rows * c, c],
                );
                out
            }
            Op::WriteCache { cache, x, row } => {
                let [b, capacity, c] = cache.shape.0;
                let r = shape.rows();
                let src = run.buffer(&values[x.0]);
                run.copy(
                    src,
                    (cache.id, cache.buffer.clone()),
                    [b, r, c],
                    [0, r * c, c],
                    [row * c, capacity * c, c],
                );
                let slot = values[x.0].clone();
                run.hold(&slot);
                slot
            }
            Op::BatchMatMul {
                a,
                bt,
                transposed_b,
            } => {
                let (sa, sb) = (graph.shape(*a), graph.shape(*bt));
                let out = run.take(elems);
                let buffers = vec![
                    run.buffer(&values[a.0]),
                    run.buffer(&values[bt.0]),
                    run.buffer(&out),
                ];
                run.dispatch(
                    Kernel::BatchMatMul,
                    None,
                    buffers,
                    &[
                        elems as u32,
                        sa.rows() as u32,
                        cols as u32,
                        sa.cols() as u32,
                        (sa.batch() / sb.batch()) as u32,
                        *transposed_b as u32,
                    ],
                    linear_groups(elems),
                );
                out
            }
            Op::Conv2d { .. }
            | Op::Relu(_)
            | Op::Sigmoid(_)
            | Op::ChannelAffine { .. }
            | Op::Prelu { .. }
            | Op::MaxPool2d { .. }
            | Op::Upsample { .. } => {
                panic!(
                    "{} has no GPU kernel yet: run it on the CPU",
                    node.op.kind()
                )
            }
            Op::Attention {
                q,
                keys,
                values: cached,
                rows,
                causal,
                causal_offset,
                scale,
            } => {
                let [heads, t, dim] = graph.shape(*q).0;
                let [kv_heads, capacity, _] = keys.shape.0;
                assert!(
                    dim <= shaders::ATTENTION_DIM_MOST && dim.is_multiple_of(4),
                    "attention on the GPU: heads of {dim}"
                );
                // Few rows of queries (writing) leave most of the GPU idle
                // with a workgroup each: the rows of the caches are split
                // into parts, each a workgroup, merged after.
                let units = heads * t;
                let parts = if units >= 1024 {
                    1
                } else {
                    rows.div_ceil(64).min(1024 / units).max(1)
                };
                let per_part = rows.div_ceil(parts).next_multiple_of(64).max(64);
                let parts = rows.div_ceil(per_part).max(1);
                let out = run.take(elems);
                let target = if parts == 1 {
                    out.clone()
                } else {
                    run.take(units * parts * (dim + 2))
                };
                let buffers = vec![
                    run.buffer(&values[q.0]),
                    (keys.id, keys.buffer.clone()),
                    (cached.id, cached.buffer.clone()),
                    run.buffer(&target),
                ];
                run.dispatch(
                    Kernel::Attention,
                    None,
                    buffers,
                    &[
                        heads as u32,
                        t as u32,
                        dim as u32,
                        (heads / kv_heads) as u32,
                        capacity as u32,
                        *rows as u32,
                        *causal as u32,
                        *causal_offset as u32,
                        scale.to_bits(),
                        parts as u32,
                        per_part as u32,
                    ],
                    line(units * parts),
                );
                if parts > 1 {
                    let buffers = vec![run.buffer(&target), run.buffer(&out)];
                    run.dispatch(
                        Kernel::AttentionMerge,
                        None,
                        buffers,
                        &[heads as u32, t as u32, dim as u32, parts as u32],
                        linear_groups(elems),
                    );
                    run.release(&target);
                }
                out
            }
        };
        values.push(slot);
        for input in node.op.inputs().into_iter().chain([Var(index)]) {
            if last_use[input.0] == index {
                let slot = values[input.0].clone();
                run.release(&slot);
            }
        }
    }

    // The outputs, side by side in the readback buffer.
    let mut at = 0u64;
    let outputs: Vec<(Arc<Buffer>, usize, u64)> = graph
        .outputs
        .iter()
        .map(|var| {
            let elems = graph.shape(*var).elems();
            let (_, buffer) = run.buffer(&values[var.0]);
            let place = (buffer, elems, at);
            at += elems as u64 * 4;
            place
        })
        .collect();
    let readback_bytes = at;
    let dispatches = std::mem::take(&mut run.dispatches);
    let taken = std::mem::take(&mut run.taken);
    drop(run);

    // The inputs, side by side in the upload buffer.
    let input_bytes: u64 = writes.iter().map(|(_, input)| input.len() as u64 * 4).sum();
    let upload = gpu.upload_buffer(&mut kept, input_bytes.max(4));
    let mut input_copies = Vec::new();
    {
        let mut at = 0usize;
        // SAFETY: the GPU is not using the upload buffer between
        // submissions, and the lock makes this its only user.
        let bytes = unsafe { upload.bytes() };
        for (buffer, input) in &writes {
            let len = input.len() * 4;
            bytes[at..at + len].copy_from_slice(as_bytes(input));
            input_copies.push((buffer.clone(), at as u64, len as u64));
            at += len;
        }
    }
    if kept
        .readback
        .as_ref()
        .is_none_or(|b| b.size < readback_bytes.max(4))
    {
        kept.readback = Some(Buffer::new(
            &gpu.context,
            readback_bytes.next_power_of_two().max(1 << 16),
            Kind::Readback,
        ));
    }
    let readback = kept.readback.clone().expect("made above");

    // A timestamp before each dispatch and after the last, when profiling.
    let device = &gpu.context.device;
    let timed = (gpu.profile.is_some() && gpu.context.timestamps).then(|| {
        // SAFETY: a valid create info.
        unsafe {
            device.create_query_pool(
                &raw::QueryPoolCreateInfo::default()
                    .query_type(raw::QueryType::TIMESTAMP)
                    .query_count(dispatches.len() as u32 + 1),
                None,
            )
        }
        .expect("vkCreateQueryPool")
    });
    let steps: Vec<Pipeline> = dispatches
        .iter()
        .map(|d| pipeline(gpu, &mut kept, d.kernel, d.dtype))
        .collect();
    let mut recorded = std::time::Duration::ZERO;
    gpu.submit(&kept, |commands| {
        record(
            gpu,
            commands,
            &dispatches,
            &steps,
            &upload,
            &input_copies,
            &outputs,
            &readback,
            timed,
        );
        recorded = started.elapsed();
    });

    let results = {
        // SAFETY: the submission finished; the lock makes this the only
        // user of the readback buffer.
        let data = unsafe { readback.bytes() };
        outputs
            .iter()
            .map(|(_, elems, at)| {
                data[*at as usize..*at as usize + elems * 4]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b))
                    .collect()
            })
            .collect()
    };

    if let Some(profile) = &gpu.profile {
        let mut profile = profile.lock().expect("profile");
        profile.add("(recording, cpu)".into(), recorded);
        profile.add(
            "(submit to results, cpu)".into(),
            started.elapsed() - recorded,
        );
        if let Some(pool) = timed {
            let mut ticks = vec![0u64; dispatches.len() + 1];
            // SAFETY: the queries were written by the finished submission.
            unsafe {
                device
                    .get_query_pool_results(pool, 0, &mut ticks, raw::QueryResultFlags::TYPE_64)
                    .expect("vkGetQueryPoolResults");
                device.destroy_query_pool(pool, None);
            }
            let period = f64::from(gpu.context.timestamp_period);
            for (dispatch, pair) in dispatches.iter().zip(ticks.windows(2)) {
                let nanos = pair[1].saturating_sub(pair[0]) as f64 * period;
                profile.add(
                    format!(
                        "{:?} {}",
                        dispatch.kernel,
                        dispatch.dtype.map_or(String::new(), |d| format!("{d:?}"))
                    ),
                    std::time::Duration::from_nanos(nanos as u64),
                );
            }
        }
    }

    // Everything still taken goes back for the next run.
    for taken in taken.into_iter().filter(|t| !t.returned) {
        kept.pool
            .entry(taken.class)
            .or_default()
            .push((taken.id, taken.buffer));
    }
    results
}

fn as_bytes(values: &[f32]) -> &[u8] {
    // SAFETY: f32 has no padding, and u8 no alignment needs.
    unsafe { std::slice::from_raw_parts(values.as_ptr().cast(), std::mem::size_of_val(values)) }
}

const COMPUTE: raw::PipelineStageFlags = raw::PipelineStageFlags::COMPUTE_SHADER;
const TRANSFER: raw::PipelineStageFlags = raw::PipelineStageFlags::TRANSFER;

/// A barrier from what was done at `from` to what is done at `to`.
fn barrier(
    gpu: &Gpu,
    commands: raw::CommandBuffer,
    (from_stage, from): (raw::PipelineStageFlags, raw::AccessFlags),
    (to_stage, to): (raw::PipelineStageFlags, raw::AccessFlags),
) {
    let memory = [raw::MemoryBarrier::default()
        .src_access_mask(from)
        .dst_access_mask(to)];
    // SAFETY: a command buffer being recorded.
    unsafe {
        gpu.context.device.cmd_pipeline_barrier(
            commands,
            from_stage,
            to_stage,
            raw::DependencyFlags::empty(),
            &memory,
            &[],
            &[],
        )
    };
}

/// Records a run: the inputs copied in, the dispatches, the outputs
/// copied out.
#[allow(clippy::too_many_arguments)]
fn record(
    gpu: &Gpu,
    commands: raw::CommandBuffer,
    dispatches: &[Dispatch],
    pipelines: &[Pipeline],
    upload: &Buffer,
    inputs: &[(Arc<Buffer>, u64, u64)],
    outputs: &[(Arc<Buffer>, usize, u64)],
    readback: &Buffer,
    timed: Option<raw::QueryPool>,
) {
    let device = &gpu.context.device;
    let shader = raw::AccessFlags::SHADER_READ | raw::AccessFlags::SHADER_WRITE;
    // SAFETY: (all calls here) a command buffer being recorded, and
    // buffers, pipelines and queries that outlive its submission.
    unsafe {
        if let Some(pool) = timed {
            device.cmd_reset_query_pool(commands, pool, 0, dispatches.len() as u32 + 1);
        }
        for (buffer, at, len) in inputs {
            let region = raw::BufferCopy::default()
                .src_offset(*at)
                .dst_offset(0)
                .size(*len);
            device.cmd_copy_buffer(commands, upload.raw, buffer.raw, &[region]);
        }
        // Also orders this run after whatever the queue ran before.
        barrier(
            gpu,
            commands,
            (
                COMPUTE | TRANSFER,
                raw::AccessFlags::TRANSFER_WRITE | raw::AccessFlags::SHADER_WRITE,
            ),
            (COMPUTE, shader),
        );
        // Buffers written and read since the last barrier: a dispatch that
        // reads one written, or writes one read or written, waits.
        let mut written: HashSet<u64> = HashSet::new();
        let mut read: HashSet<u64> = HashSet::new();
        for (i, (dispatch, pipeline)) in dispatches.iter().zip(pipelines).enumerate() {
            let signature = dispatch.kernel.signature().as_bytes();
            // Profiling times each dispatch alone.
            let hazard = timed.is_some()
                || dispatch
                    .buffers
                    .iter()
                    .zip(signature)
                    .any(|((id, _), kind)| {
                        written.contains(id) || (*kind == b'w' && read.contains(id))
                    });
            if hazard {
                barrier(
                    gpu,
                    commands,
                    (COMPUTE, raw::AccessFlags::SHADER_WRITE),
                    (COMPUTE, shader),
                );
                written.clear();
                read.clear();
            }
            for ((id, _), kind) in dispatch.buffers.iter().zip(signature) {
                if *kind == b'w' {
                    written.insert(*id);
                } else {
                    read.insert(*id);
                }
            }
            if let Some(pool) = timed {
                device.cmd_write_timestamp(
                    commands,
                    raw::PipelineStageFlags::ALL_COMMANDS,
                    pool,
                    i as u32,
                );
            }
            device.cmd_bind_pipeline(commands, raw::PipelineBindPoint::COMPUTE, pipeline.pipeline);
            let infos: Vec<[raw::DescriptorBufferInfo; 1]> = dispatch
                .buffers
                .iter()
                .map(|(_, buffer)| {
                    [raw::DescriptorBufferInfo::default()
                        .buffer(buffer.raw)
                        .offset(0)
                        .range(raw::WHOLE_SIZE)]
                })
                .collect();
            let writes: Vec<raw::WriteDescriptorSet> = infos
                .iter()
                .enumerate()
                .map(|(binding, info)| {
                    raw::WriteDescriptorSet::default()
                        .dst_binding(binding as u32)
                        .descriptor_type(raw::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(info)
                })
                .collect();
            gpu.context.push.cmd_push_descriptor_set(
                commands,
                raw::PipelineBindPoint::COMPUTE,
                pipeline.layout,
                0,
                &writes,
            );
            let params: Vec<u8> = dispatch
                .params
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect();
            device.cmd_push_constants(
                commands,
                pipeline.layout,
                raw::ShaderStageFlags::COMPUTE,
                0,
                &params,
            );
            let (x, y, z) = dispatch.groups;
            device.cmd_dispatch(commands, x, y, z);
        }
        barrier(
            gpu,
            commands,
            (COMPUTE, raw::AccessFlags::SHADER_WRITE),
            (
                COMPUTE | TRANSFER,
                raw::AccessFlags::SHADER_READ | raw::AccessFlags::TRANSFER_READ,
            ),
        );
        if let Some(pool) = timed {
            device.cmd_write_timestamp(
                commands,
                raw::PipelineStageFlags::ALL_COMMANDS,
                pool,
                dispatches.len() as u32,
            );
        }
        for (buffer, elems, at) in outputs {
            if *elems > 0 {
                let region = raw::BufferCopy::default()
                    .src_offset(0)
                    .dst_offset(*at)
                    .size(*elems as u64 * 4);
                device.cmd_copy_buffer(commands, buffer.raw, readback.raw, &[region]);
            }
        }
        barrier(
            gpu,
            commands,
            (TRANSFER, raw::AccessFlags::TRANSFER_WRITE),
            (raw::PipelineStageFlags::HOST, raw::AccessFlags::HOST_READ),
        );
    }
}

/// The descriptor set and pipeline layouts of a signature: push
/// descriptors of its storage buffers, and 16 words of push constants.
fn layout(
    gpu: &Gpu,
    kept: &mut Kept,
    signature: &'static str,
) -> (raw::DescriptorSetLayout, raw::PipelineLayout) {
    *kept.layouts.entry(signature).or_insert_with(|| {
        let device = &gpu.context.device;
        let bindings: Vec<raw::DescriptorSetLayoutBinding> = (0..signature.len())
            .map(|i| {
                raw::DescriptorSetLayoutBinding::default()
                    .binding(i as u32)
                    .descriptor_type(raw::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(raw::ShaderStageFlags::COMPUTE)
            })
            .collect();
        // SAFETY: (both) valid create infos.
        let set = unsafe {
            device.create_descriptor_set_layout(
                &raw::DescriptorSetLayoutCreateInfo::default()
                    .flags(raw::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
                    .bindings(&bindings),
                None,
            )
        }
        .expect("vkCreateDescriptorSetLayout");
        let ranges = [raw::PushConstantRange::default()
            .stage_flags(raw::ShaderStageFlags::COMPUTE)
            .offset(0)
            .size(64)];
        let sets = [set];
        let pipeline = unsafe {
            device.create_pipeline_layout(
                &raw::PipelineLayoutCreateInfo::default()
                    .set_layouts(&sets)
                    .push_constant_ranges(&ranges),
                None,
            )
        }
        .expect("vkCreatePipelineLayout");
        (set, pipeline)
    })
}

/// The pipeline of a kernel, for a weight format if it reads one.
fn pipeline(gpu: &Gpu, kept: &mut Kept, kernel: Kernel, dtype: Option<DType>) -> Pipeline {
    let dtype = dtype.filter(|_| kernel.per_format());
    if let Some(pipeline) = kept.pipelines.get(&(kernel, dtype)) {
        return *pipeline;
    }
    let device = &gpu.context.device;
    let code = ash::util::read_spv(&mut std::io::Cursor::new(shaders::spirv(kernel, dtype)))
        .expect("SPIR-V");
    let (_, layout) = layout(gpu, kept, kernel.signature());
    // SAFETY: (all calls here) valid SPIR-V from the build and valid
    // create infos; the module is not needed once the pipeline is made.
    let pipeline = unsafe {
        let module = device
            .create_shader_module(&raw::ShaderModuleCreateInfo::default().code(&code), None)
            .expect("vkCreateShaderModule");
        let stage = raw::PipelineShaderStageCreateInfo::default()
            .stage(raw::ShaderStageFlags::COMPUTE)
            .module(module)
            .name(c"main");
        let made = device.create_compute_pipelines(
            raw::PipelineCache::null(),
            &[raw::ComputePipelineCreateInfo::default()
                .stage(stage)
                .layout(layout)],
            None,
        );
        device.destroy_shader_module(module, None);
        made.unwrap_or_else(|(_, e)| panic!("vkCreateComputePipelines ({kernel:?} {dtype:?}): {e}"))
            [0]
    };
    let pipeline = Pipeline { pipeline, layout };
    kept.pipelines.insert((kernel, dtype), pipeline);
    pipeline
}

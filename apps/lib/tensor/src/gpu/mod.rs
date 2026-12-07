//! The GPU backend, on Vulkan (through ash).
//!
//! Weights are uploaded once, in their own formats, and decoded by the
//! shaders as they multiply (see [`shaders`]). A graph runs as one command
//! buffer, a dispatch per operation, submitted once and waited for, after
//! which only its outputs are read back: under Venus (Jarvis's GPU, the
//! host's through QEMU) each submission and wait is a round trip to the
//! host, so there is one of each per graph.
//!
//! Parameters go in push constants and buffers in push descriptors, so a
//! run makes no Vulkan objects of its own. Products of many tokens (a
//! prompt) run on the GPU's matrix units where it has them
//! (`VK_KHR_cooperative_matrix`), else in f32 tiles.

mod exec;
mod shaders;
mod vk;

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ash::vk as raw;

use crate::graph::{Graph, Shape};
use crate::{Backend, CacheInfo, DType, WeightInfo};

use shaders::Kernel;
use vk::{Buffer, Context, Kind};

/// Ids for buffers, to tell them apart when tracking what a dispatch
/// waits for.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Words of one block of `dtype` as the GPU keeps it (see [`repack`]),
/// and elements in it.
pub(crate) fn gpu_block_words(dtype: DType) -> (usize, usize) {
    match dtype {
        DType::F32 => (1, 1),
        DType::F16 | DType::BF16 => (1, 2),
        DType::Q4_0 => (5, 32),
        DType::Q8_0 => (9, 32),
        DType::Q4K => (36, 256),
        DType::Q5K => (44, 256),
        DType::Q6K => (53, 256),
        DType::Q8K => panic!("Q8_K is a format for activations, not weights"),
    }
}

/// Rows `rows` of a weight in GGUF's layout (`bytes`, `row_bytes` each),
/// in the GPU's: blocks padded to whole words; Q4_0's and Q8_0's scale
/// after their values.
fn repack(dtype: DType, bytes: &[u8], rows: std::ops::Range<usize>, row_bytes: usize) -> Vec<u8> {
    let bytes = &bytes[rows.start * row_bytes..rows.end * row_bytes];
    let mut out = match dtype {
        DType::F32 | DType::F16 | DType::BF16 => bytes.to_vec(),
        _ => {
            let (words, _) = gpu_block_words(dtype);
            let size = dtype.block_bytes();
            let mut out = Vec::with_capacity(bytes.len() / size * words * 4);
            for block in bytes.chunks_exact(size) {
                match dtype {
                    DType::Q4_0 | DType::Q8_0 => {
                        out.extend_from_slice(&block[2..]);
                        out.extend_from_slice(&block[..2]);
                    }
                    _ => out.extend_from_slice(block),
                }
                out.resize(out.len().next_multiple_of(4), 0);
            }
            debug_assert_eq!(out.len() % (words * 4), 0);
            out
        }
    };
    out.resize(out.len().next_multiple_of(4).max(4), 0);
    out
}

/// A part of a weight's rows, in one buffer: a buffer can hold only so
/// much (the embeddings of a large vocabulary may not fit one).
struct Part {
    buffer: Arc<Buffer>,
    id: u64,
    first: usize,
    rows: usize,
}

/// A weight, on the GPU.
pub struct GpuWeight {
    dtype: DType,
    rows: usize,
    cols: usize,
    /// Words of one row.
    row_words: usize,
    parts: Vec<Part>,
}

impl WeightInfo for GpuWeight {
    fn dtype(&self) -> DType {
        self.dtype
    }

    fn dims(&self) -> (usize, usize) {
        (self.rows, self.cols)
    }
}

/// A cache, in f32, on the GPU.
pub struct GpuCache {
    shape: Shape,
    buffer: Arc<Buffer>,
    id: u64,
}

impl CacheInfo for GpuCache {
    fn shape(&self) -> Shape {
        self.shape
    }
}

/// A pipeline and its layout.
#[derive(Clone, Copy)]
struct Pipeline {
    pipeline: raw::Pipeline,
    layout: raw::PipelineLayout,
}

/// What runs keep from one to the next; behind the backend's lock.
struct Kept {
    /// The pipelines, by kernel and weight format.
    pipelines: HashMap<(Kernel, Option<DType>), Pipeline>,
    /// Descriptor set and pipeline layouts, by signature.
    layouts: HashMap<&'static str, (raw::DescriptorSetLayout, raw::PipelineLayout)>,
    /// Buffers for values, free between runs and within one after their
    /// last use, by size (a power of two).
    pool: BTreeMap<u64, Vec<(u64, Arc<Buffer>)>>,
    /// Where inputs and uploads are written, and outputs read.
    upload: Option<Arc<Buffer>>,
    readback: Option<Arc<Buffer>>,
    /// The command buffer every submission records into, and the fence
    /// that says it finished.
    pool_commands: raw::CommandPool,
    commands: raw::CommandBuffer,
    fence: raw::Fence,
}

/// Per kernel or step: how many ran, and for how long in all.
#[derive(Default)]
struct Profile(BTreeMap<String, (u64, std::time::Duration)>);

impl Profile {
    fn add(&mut self, what: String, time: std::time::Duration) {
        let entry = self.0.entry(what).or_default();
        entry.0 += 1;
        entry.1 += time;
    }
}

/// Runs graphs on a GPU.
pub struct Gpu {
    context: Arc<Context>,
    /// Whether products of many tokens use the matrix units.
    coop: bool,
    /// Most bytes of a weight in one buffer.
    buffer_most: u64,
    kept: Mutex<Kept>,
    /// Time per kernel (on the GPU) and per step of a run (on the
    /// processor), when `TENSOR_PROFILE` is set.
    profile: Option<Mutex<Profile>>,
}

/// Bytes of the buffer uploads go through, a part at a time.
const UPLOAD_PART: u64 = 64 << 20;

impl Gpu {
    /// A backend on the best GPU there is (a discrete one first), or why
    /// there is none.
    pub fn new() -> Result<Self, String> {
        let context = Arc::new(vk::open()?);
        let device = &context.device;
        // SAFETY: (all calls here) valid handles and create infos.
        let pool_commands = unsafe {
            device.create_command_pool(
                &raw::CommandPoolCreateInfo::default()
                    .queue_family_index(context.family)
                    .flags(raw::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )
        }
        .map_err(|e| format!("vkCreateCommandPool: {e}"))?;
        let commands = unsafe {
            device.allocate_command_buffers(
                &raw::CommandBufferAllocateInfo::default()
                    .command_pool(pool_commands)
                    .level(raw::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
        }
        .map_err(|e| format!("vkAllocateCommandBuffers: {e}"))?[0];
        let fence = unsafe { device.create_fence(&raw::FenceCreateInfo::default(), None) }
            .map_err(|e| format!("vkCreateFence: {e}"))?;
        let buffer_most = u64::from(context.limits.max_storage_buffer_range);
        Ok(Self {
            coop: context.coop,
            buffer_most,
            profile: std::env::var_os("TENSOR_PROFILE").map(|_| Mutex::default()),
            kept: Mutex::new(Kept {
                pipelines: HashMap::new(),
                layouts: HashMap::new(),
                pool: BTreeMap::new(),
                upload: None,
                readback: None,
                pool_commands,
                commands,
                fence,
            }),
            context,
        })
    }

    /// Splits weights into buffers of at most `bytes` (to test weights
    /// too large for one).
    #[cfg(test)]
    fn with_buffer_most(mut self, bytes: u64) -> Self {
        self.buffer_most = bytes;
        self
    }

    /// Does without the matrix units (to test the other kernels).
    #[cfg(test)]
    fn without_coop(mut self) -> Self {
        self.coop = false;
        self
    }

    /// The GPU's name, and whether it uses its matrix units.
    pub fn name(&self) -> String {
        format!(
            "{} ({})",
            self.context.name,
            if self.coop {
                "cooperative matrices"
            } else {
                "no cooperative matrices"
            }
        )
    }

    /// With `TENSOR_PROFILE` set: the time each kernel took on the GPU
    /// (if it can tell) and each step of a run on the processor, since the
    /// last call, longest first, one line each; and starts over.
    pub fn profile(&self) -> Option<String> {
        let mut profile = self.profile.as_ref()?.lock().expect("profile");
        let mut kinds: Vec<_> = std::mem::take(&mut profile.0).into_iter().collect();
        kinds.sort_by_key(|(_, (_, time))| std::cmp::Reverse(*time));
        let mut out = String::new();
        if !self.context.timestamps {
            out += "(the GPU cannot time its kernels)\n";
        }
        for (kind, (count, time)) in kinds {
            out += &format!(
                "{kind:<24} {count:>8} times {:>10.1} ms\n",
                time.as_secs_f64() * 1e3,
            );
        }
        Some(out)
    }

    fn device_buffer(&self, size: u64) -> Arc<Buffer> {
        Buffer::new(&self.context, size, Kind::Device)
    }

    /// Records commands with `record`, submits them and waits until they
    /// ran.
    fn submit(&self, kept: &Kept, record: impl FnOnce(raw::CommandBuffer)) {
        let device = &self.context.device;
        let commands = kept.commands;
        // SAFETY: (all calls here) the command buffer is not in use: every
        // submission is waited for, under the lock `kept` is behind.
        unsafe {
            device
                .begin_command_buffer(
                    commands,
                    &raw::CommandBufferBeginInfo::default()
                        .flags(raw::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .expect("vkBeginCommandBuffer");
        }
        record(commands);
        unsafe {
            device
                .end_command_buffer(commands)
                .expect("vkEndCommandBuffer");
            let buffers = [commands];
            let submit = raw::SubmitInfo::default().command_buffers(&buffers);
            device
                .queue_submit(self.context.queue, &[submit], kept.fence)
                .expect("vkQueueSubmit");
            device
                .wait_for_fences(&[kept.fence], true, u64::MAX)
                .expect("vkWaitForFences");
            device.reset_fences(&[kept.fence]).expect("vkResetFences");
        }
    }

    /// The upload buffer, with room for `bytes`.
    fn upload_buffer(&self, kept: &mut Kept, bytes: u64) -> Arc<Buffer> {
        if kept.upload.as_ref().is_none_or(|b| b.size < bytes) {
            kept.upload = Some(Buffer::new(
                &self.context,
                bytes.next_power_of_two().max(1 << 20),
                Kind::Upload,
            ));
        }
        kept.upload.clone().expect("made above")
    }

    /// Writes `bytes` into `target` at `offset`, through the upload
    /// buffer a part at a time.
    fn write(&self, kept: &mut Kept, target: &Buffer, offset: u64, bytes: &[u8]) {
        let upload = self.upload_buffer(kept, UPLOAD_PART.min(bytes.len() as u64));
        let mut done = 0;
        while done < bytes.len() {
            let count = (bytes.len() - done).min(upload.size as usize);
            // SAFETY: the GPU is not using the upload buffer between
            // submissions, and the lock makes this its only user.
            unsafe { upload.bytes()[..count].copy_from_slice(&bytes[done..done + count]) };
            self.submit(kept, |commands| {
                let region = raw::BufferCopy::default()
                    .src_offset(0)
                    .dst_offset(offset + done as u64)
                    .size(count as u64);
                // SAFETY: both buffers live and are large enough.
                unsafe {
                    self.context
                        .device
                        .cmd_copy_buffer(commands, upload.raw, target.raw, &[region])
                };
            });
            done += count;
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        let kept = self.kept.get_mut().expect("the GPU's state");
        let device = &self.context.device;
        // SAFETY: nothing runs any more (every submission was waited for);
        // these were made on this device and are not used again.
        unsafe {
            let _ = device.device_wait_idle();
            for pipeline in kept.pipelines.values() {
                device.destroy_pipeline(pipeline.pipeline, None);
            }
            for (set, pipeline) in kept.layouts.values() {
                device.destroy_pipeline_layout(*pipeline, None);
                device.destroy_descriptor_set_layout(*set, None);
            }
            device.destroy_fence(kept.fence, None);
            device.destroy_command_pool(kept.pool_commands, None);
        }
        // The buffers go with their last references; the device with the
        // context's.
    }
}

impl Backend for Gpu {
    type Weight = GpuWeight;
    type Cache = GpuCache;

    fn upload(&self, dtype: DType, rows: usize, cols: usize, bytes: &[u8]) -> GpuWeight {
        let row_bytes = dtype
            .bytes(cols)
            .unwrap_or_else(|| panic!("{dtype:?}: {cols} columns are not whole blocks"));
        assert_eq!(bytes.len(), rows * row_bytes, "{dtype:?}: [{rows}, {cols}]");
        let (block_words, block_elems) = gpu_block_words(dtype);
        assert!(
            cols.is_multiple_of(block_elems),
            "{dtype:?}: {cols} columns are not whole blocks on the GPU"
        );
        let row_words = cols / block_elems * block_words;
        let most_rows = ((self.buffer_most / (row_words as u64 * 4)) as usize).max(1);
        let mut kept = self.kept.lock().expect("the GPU's state");
        let mut parts = Vec::new();
        let mut first = 0;
        while first < rows {
            let count = most_rows.min(rows - first);
            let data = repack(dtype, bytes, first..first + count, row_bytes);
            let buffer = self.device_buffer(data.len() as u64);
            self.write(&mut kept, &buffer, 0, &data);
            parts.push(Part {
                buffer,
                id: next_id(),
                first,
                rows: count,
            });
            first += count;
        }
        GpuWeight {
            dtype,
            rows,
            cols,
            row_words,
            parts,
        }
    }

    fn cache(&self, shape: Shape) -> GpuCache {
        let buffer = self.device_buffer(shape.elems() as u64 * 4);
        let kept = self.kept.lock().expect("the GPU's state");
        self.submit(&kept, |commands| {
            // SAFETY: the buffer lives, and is a transfer destination.
            unsafe {
                self.context
                    .device
                    .cmd_fill_buffer(commands, buffer.raw, 0, raw::WHOLE_SIZE, 0)
            };
        });
        GpuCache {
            shape,
            buffer,
            id: next_id(),
        }
    }

    fn copy_cache(&self, from: &GpuCache, to: &GpuCache, rows: usize) {
        let ([b, from_rows, c], [to_b, to_rows, to_c]) = (from.shape.0, to.shape.0);
        assert!(
            b == to_b && c == to_c && rows <= from_rows && rows <= to_rows,
            "copying {rows} rows of {:?} into {:?}",
            from.shape,
            to.shape
        );
        if rows == 0 {
            return;
        }
        let regions: Vec<raw::BufferCopy> = (0..b)
            .map(|i| {
                raw::BufferCopy::default()
                    .src_offset((i * from_rows * c * 4) as u64)
                    .dst_offset((i * to_rows * c * 4) as u64)
                    .size((rows * c * 4) as u64)
            })
            .collect();
        let kept = self.kept.lock().expect("the GPU's state");
        self.submit(&kept, |commands| {
            // SAFETY: both caches live and hold the regions.
            unsafe {
                self.context.device.cmd_copy_buffer(
                    commands,
                    from.buffer.raw,
                    to.buffer.raw,
                    &regions,
                )
            };
        });
    }

    fn run(&self, graph: &Graph<'_, Self>, inputs: &[&[f32]]) -> Vec<Vec<f32>> {
        exec::run(self, graph, inputs)
    }
}

#[cfg(test)]
mod tests;

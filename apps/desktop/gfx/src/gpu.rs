//! The GPU renderer: vello's compute pipeline on wgpu, over Vulkan.
//!
//! One device and one renderer serve every canvas and picture of the
//! process; they are found the first time something is drawn. Pictures
//! live in textures, so changing part of one uploads only that part.

use std::sync::{Mutex, MutexGuard, OnceLock};

use vello::peniko::{ImageAlphaType, ImageData};
use vello::{AaConfig, AaSupport, RenderParams, Renderer, RendererOptions, Scene};

pub(crate) struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Mutex<Renderer>,
    /// The adapter's name, for programs that say what they draw with.
    name: String,
}

/// The process's GPU, or `None` to draw on the CPU: there is none, it
/// is a CPU in disguise (slower than drawing on the CPU directly), or
/// `GFX=cpu` is set.
pub(crate) fn shared() -> Option<&'static Gpu> {
    static GPU: OnceLock<Option<Gpu>> = OnceLock::new();
    GPU.get_or_init(|| {
        if std::env::var_os("GFX").is_some_and(|value| value == "cpu") {
            return None;
        }
        match pollster::block_on(Gpu::open()) {
            Ok(gpu) => Some(gpu),
            Err(why) => {
                eprintln!("gfx: drawing on the CPU: {why}");
                None
            }
        }
    })
    .as_ref()
}

impl Gpu {
    async fn open() -> Result<Self, String> {
        // No window system: what is drawn goes where the canvas's owner
        // puts it.
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            ..wgpu::InstanceDescriptor::new_without_display_handle_from_env()
        });
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                ..Default::default()
            })
            .await
            .map_err(|error| format!("no GPU: {error}"))?;
        let info = adapter.get_info();
        if info.device_type == wgpu::DeviceType::Cpu {
            return Err(format!("{} is a CPU", info.name));
        }
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("gfx"),
                required_limits: adapter.limits(),
                ..Default::default()
            })
            .await
            .map_err(|error| format!("{}: {error}", info.name))?;
        let renderer = Renderer::new(
            &device,
            RendererOptions {
                // Area coverage, as on the CPU: the only shaders built.
                antialiasing_support: AaSupport::area_only(),
                ..Default::default()
            },
        )
        .map_err(|error| format!("{}: vello: {error}", info.name))?;
        Ok(Self {
            device,
            queue,
            renderer: Mutex::new(renderer),
            name: info.name,
        })
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    fn renderer(&self) -> MutexGuard<'_, Renderer> {
        self.renderer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// A picture on the GPU: premultiplied pixels with red and blue swapped,
/// as everything the renderer takes (see `Color::paint`).
pub(crate) struct Picture {
    gpu: &'static Gpu,
    texture: wgpu::Texture,
    /// How scenes name the picture.
    pub(crate) data: ImageData,
}

impl Picture {
    pub(crate) fn new(gpu: &'static Gpu, width: u16, height: u16) -> Self {
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("picture"),
            size: extent(width.max(1).into(), height.max(1).into()),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            // Written from memory, copied into vello's atlas.
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let mut data = gpu.renderer().register_texture(texture.clone());
        data.alpha_type = ImageAlphaType::AlphaPremultiplied;
        Self { gpu, texture, data }
    }

    /// Replaces the pixels of the `width` by `height` rectangle at `x`,
    /// `y` with `pixels`, `width * 4` bytes per line.
    pub(crate) fn write(&self, x: u32, y: u32, width: u32, height: u32, pixels: &[u8]) {
        self.gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: None,
            },
            extent(width, height),
        );
        // Copied into the atlas again by the next frame that draws it.
        self.gpu.renderer().mark_override_image_dirty(&self.data);
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        self.gpu.renderer().unregister_texture(self.data.clone());
    }
}

/// Where a frame is rendered, and read back from.
struct Target {
    width: u32,
    height: u32,
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    readback: wgpu::Buffer,
    /// Bytes per line in `readback`: copies want 256-byte lines.
    row: u32,
}

impl Target {
    fn new(gpu: &Gpu, width: u32, height: u32) -> Self {
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("frame"),
            size: extent(width, height),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // vello writes RGBA; with red and blue swapped on the way in,
            // the bytes are BGRA.
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frame readback"),
            size: u64::from(row) * u64::from(height),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            width,
            height,
            view: texture.create_view(&Default::default()),
            texture,
            readback,
            row,
        }
    }
}

/// A frame's drawing for the GPU.
pub(crate) struct Canvas {
    pub(crate) gpu: &'static Gpu,
    pub(crate) scene: Scene,
    pub(crate) width: u16,
    pub(crate) height: u16,
    target: Option<Target>,
}

impl Canvas {
    pub(crate) fn new(gpu: &'static Gpu, width: u16, height: u16) -> Self {
        Self {
            gpu,
            scene: Scene::new(),
            width,
            height,
            target: None,
        }
    }

    /// Renders the frame and copies it into `out`, `stride` bytes per
    /// line: only the part inside both sizes.
    pub(crate) fn render(&mut self, out: &mut [u8], stride: usize) -> Result<(), String> {
        let gpu = self.gpu;
        let (width, height) = (u32::from(self.width.max(1)), u32::from(self.height.max(1)));
        let target = match self.target.take() {
            Some(target) if (target.width, target.height) == (width, height) => target,
            _ => Target::new(gpu, width, height),
        };
        let target = self.target.insert(target);
        gpu.renderer()
            .render_to_texture(
                &gpu.device,
                &gpu.queue,
                &self.scene,
                &target.view,
                &RenderParams {
                    base_color: vello::peniko::Color::TRANSPARENT,
                    width,
                    height,
                    antialiasing_method: AaConfig::Area,
                },
            )
            .map_err(|error| format!("vello: {error}"))?;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            target.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &target.readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(target.row),
                    rows_per_image: None,
                },
            },
            extent(width, height),
        );
        gpu.queue.submit([encoder.finish()]);

        let slice = target.readback.slice(..);
        let (sender, receiver) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|error| format!("poll: {error}"))?;
        receiver
            .recv()
            .map_err(|_| "the frame was never read back".to_string())?
            .map_err(|error| format!("map: {error}"))?;
        {
            let pixels = slice
                .get_mapped_range()
                .map_err(|error| format!("map: {error}"))?;
            let length = (width as usize * 4).min(stride);
            for (y, line) in pixels.chunks_exact(target.row as usize).enumerate() {
                let Some(to) = out.get_mut(y * stride..y * stride + length) else {
                    break;
                };
                to.copy_from_slice(&line[..length]);
                premultiply(to);
            }
        }
        target.readback.unmap();
        Ok(())
    }
}

/// vello's frames have straight alpha (they are made for screens);
/// what is drawn here goes out premultiplied.
fn premultiply(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        if alpha != 255 {
            for channel in &mut pixel[..3] {
                *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
            }
        }
    }
}

fn extent(width: u32, height: u32) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}

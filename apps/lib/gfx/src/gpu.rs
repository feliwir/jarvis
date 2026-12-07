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
    /// A picture of one clear pixel (see [`Canvas::draw`]).
    blank: OnceLock<Picture>,
    /// The adapter's name, for programs that say what they draw with.
    name: String,
}

/// The process's GPU, or `None` to draw on the CPU: there is none, it
/// is a CPU in disguise (slower than drawing on the CPU directly), or
/// `GFX=cpu` is set. `GFX=gpu` takes any device, a CPU in disguise too
/// (to test the GPU's path without one).
pub(crate) fn shared() -> Option<&'static Gpu> {
    static GPU: OnceLock<Option<Gpu>> = OnceLock::new();
    GPU.get_or_init(|| {
        let wanted = std::env::var("GFX").unwrap_or_default();
        if wanted == "cpu" {
            return None;
        }
        match pollster::block_on(Gpu::open(wanted == "gpu")) {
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
    async fn open(any_device: bool) -> Result<Self, String> {
        // No window system: what is drawn goes where the canvas's owner
        // puts it, or on the screen (see `Display`).
        let instance = display_instance().unwrap_or_else(|why| {
            eprintln!("gfx: no screen on the GPU: {why}");
            wgpu::Instance::new(wgpu::InstanceDescriptor {
                backends: wgpu::Backends::VULKAN,
                ..wgpu::InstanceDescriptor::new_without_display_handle_from_env()
            })
        });
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                ..Default::default()
            })
            .await
            .map_err(|error| format!("no GPU: {error}"))?;
        let info = adapter.get_info();
        if info.device_type == wgpu::DeviceType::Cpu && !any_device {
            return Err(format!("{} is a CPU", info.name));
        }
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("gfx"),
                required_limits: adapter.limits(),
                // Blocks of at most 64 MiB: on Venus each is memory shared
                // with the host (mapped through a window of limited size),
                // which lavapipe makes with udmabuf, 64 MiB at most.
                memory_hints: wgpu::MemoryHints::MemoryUsage,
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
            blank: OnceLock::new(),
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

/// A Vulkan instance that also has `VK_KHR_display`, when the loader has
/// it: wgpu asks for it only with DRM, which Jarvis does not have.
fn display_instance() -> Result<wgpu::Instance, String> {
    use wgpu::hal;
    let descriptor = hal::InstanceDescriptor {
        name: "gfx",
        flags: wgpu::InstanceFlags::from_build_config().with_env(),
        memory_budget_thresholds: Default::default(),
        backend_options: wgpu::BackendOptions::from_env_or_default(),
        telemetry: None,
        display: None,
    };
    let callback: Box<hal::vulkan::CreateInstanceCallback> = Box::new(|args| {
        // SAFETY: a query of the loader, which is loaded.
        let available =
            unsafe { args.entry.enumerate_instance_extension_properties(None) }.unwrap_or_default();
        let display = ash::khr::display::NAME;
        if available
            .iter()
            .any(|extension| extension.extension_name_as_c_str() == Ok(display))
            && !args.extensions.contains(&display)
        {
            args.extensions.push(display);
        }
    });
    // SAFETY: the callback only adds an extension the loader has.
    let instance =
        unsafe { hal::vulkan::Instance::init_with_callback(&descriptor, Some(callback)) }
            .map_err(|error| format!("Vulkan: {error}"))?;
    // SAFETY: a Vulkan instance made by wgpu-hal, handed over whole.
    Ok(unsafe { wgpu::Instance::from_hal::<hal::api::Vulkan>(instance) })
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

    /// Renders the frame into its target, and returns that.
    fn draw(&mut self) -> Result<&Target, String> {
        let gpu = self.gpu;
        let (width, height) = (u32::from(self.width.max(1)), u32::from(self.height.max(1)));
        let target = match self.target.take() {
            Some(target) if (target.width, target.height) == (width, height) => target,
            _ => Target::new(gpu, width, height),
        };
        let target = self.target.insert(target);
        // A frame of plain shapes alone (no picture, text or gradient)
        // makes vello 0.12 drop the atlas its pictures are copied into,
        // and the next frame with pictures then shows those it had as
        // nothing: they are not copied again. A clear pixel, drawn where
        // it changes nothing, keeps such a frame from being one.
        if self.scene.encoding().resources.patches.is_empty() {
            let blank = gpu.blank.get_or_init(|| {
                let picture = Picture::new(gpu, 1, 1);
                picture.write(0, 0, 1, 1, &[0; 4]);
                picture
            });
            self.scene.fill(
                vello::peniko::Fill::NonZero,
                vello::kurbo::Affine::IDENTITY,
                &vello::peniko::ImageBrush::new(blank.data.clone()),
                None,
                &vello::kurbo::Rect::new(0.0, 0.0, 1.0, 1.0),
            );
        }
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
        Ok(target)
    }

    /// Renders the frame and copies it into `out`, `stride` bytes per
    /// line: only the part inside both sizes.
    pub(crate) fn render(&mut self, out: &mut [u8], stride: usize) -> Result<(), String> {
        let gpu = self.gpu;
        let target = self.draw()?;
        let (width, height) = (target.width, target.height);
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

/// The screen, driven by the GPU: frames are copied into a swapchain of
/// `VK_KHR_display` and shown from there, without passing through memory
/// the CPU reads.
pub(crate) struct Display {
    gpu: &'static Gpu,
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// What is on the screen (or about to be): frames of a region are
    /// copied in, and whole frames go from here to the swapchain.
    frame: wgpu::Texture,
    /// The swapchain's images, as wgpu sees them.
    images: Vec<wgpu::Texture>,
    device: ash::Device,
    queue: ash::vk::Queue,
    surfaces: ash::khr::surface::Instance,
    swapchains: ash::khr::swapchain::Device,
    surface: ash::vk::SurfaceKHR,
    swapchain: ash::vk::SwapchainKHR,
    /// Signalled when an acquired image may be written.
    acquired: ash::vk::Fence,
}

// SAFETY: the Vulkan handles are only used through `&mut self`, or in
// `Drop`.
unsafe impl Send for Display {}

impl Display {
    pub(crate) fn open(gpu: &'static Gpu) -> Result<Self, String> {
        use ash::vk;
        use wgpu::hal;
        let vulkan = |what: &'static str| move |error: vk::Result| format!("{what}: {error}");
        // SAFETY: the device is wgpu's Vulkan device; what is taken from
        // it lives as long as `gpu`, which is never dropped.
        let hal_device = unsafe { gpu.device.as_hal::<hal::api::Vulkan>() }
            .ok_or("the device is not on Vulkan")?;
        let shared = hal_device.shared_instance();
        if !shared.extensions().contains(&ash::khr::display::NAME) {
            return Err("Vulkan has no VK_KHR_display".into());
        }
        let (entry, instance) = (shared.entry(), shared.raw_instance());
        let physical = hal_device.raw_physical_device();
        let device = hal_device.raw_device().clone();
        let displays = ash::khr::display::Instance::new(entry, instance);
        let surfaces = ash::khr::surface::Instance::new(entry, instance);
        let swapchains = ash::khr::swapchain::Device::new(instance, &device);

        // SAFETY (all calls below): valid handles of this instance and
        // device, with structures built here.
        let display = unsafe { displays.get_physical_device_display_properties(physical) }
            .map_err(vulkan("displays"))?
            .first()
            .ok_or("no screen: this program does not own it")?
            .display;
        let mode = *unsafe { displays.get_display_mode_properties(physical, display) }
            .map_err(vulkan("modes"))?
            .first()
            .ok_or("the screen has no mode")?;
        let planes = unsafe { displays.get_physical_device_display_plane_properties(physical) }
            .map_err(vulkan("planes"))?;
        let plane = (0..planes.len() as u32)
            .find(|&plane| {
                unsafe { displays.get_display_plane_supported_displays(physical, plane) }
                    .is_ok_and(|on| on.contains(&display))
            })
            .ok_or("no plane shows the screen")?;
        let visible = mode.parameters.visible_region;
        let surface = unsafe {
            displays.create_display_plane_surface(
                &vk::DisplaySurfaceCreateInfoKHR::default()
                    .display_mode(mode.display_mode)
                    .plane_index(plane)
                    .transform(vk::SurfaceTransformFlagsKHR::IDENTITY)
                    .alpha_mode(vk::DisplayPlaneAlphaFlagsKHR::OPAQUE)
                    .image_extent(visible),
                None,
            )
        }
        .map_err(vulkan("surface"))?;
        let destroy_surface = |why: String| {
            unsafe { surfaces.destroy_surface(surface, None) };
            why
        };
        let family = hal_device.queue_family_index();
        if !unsafe { surfaces.get_physical_device_surface_support(physical, family, surface) }
            .unwrap_or(false)
        {
            return Err(destroy_surface("the queue cannot show the screen".into()));
        }
        let capabilities =
            unsafe { surfaces.get_physical_device_surface_capabilities(physical, surface) }
                .map_err(|error| destroy_surface(format!("surface: {error}")))?;
        // Frames are BGRA (see `Color::paint`): copied as they are.
        let format = vk::Format::B8G8R8A8_UNORM;
        let formats = unsafe { surfaces.get_physical_device_surface_formats(physical, surface) }
            .map_err(|error| destroy_surface(format!("formats: {error}")))?;
        let Some(format) = formats.iter().find(|found| found.format == format) else {
            return Err(destroy_surface("the screen does not take BGRA".into()));
        };
        let composite = [
            vk::CompositeAlphaFlagsKHR::OPAQUE,
            vk::CompositeAlphaFlagsKHR::INHERIT,
        ]
        .into_iter()
        .find(|&alpha| capabilities.supported_composite_alpha.contains(alpha))
        .unwrap_or(vk::CompositeAlphaFlagsKHR::OPAQUE);
        let swapchain = unsafe {
            swapchains.create_swapchain(
                &vk::SwapchainCreateInfoKHR::default()
                    .surface(surface)
                    .min_image_count(capabilities.min_image_count.max(2))
                    .image_format(format.format)
                    .image_color_space(format.color_space)
                    .image_extent(visible)
                    .image_array_layers(1)
                    .image_usage(vk::ImageUsageFlags::TRANSFER_DST)
                    .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .pre_transform(vk::SurfaceTransformFlagsKHR::IDENTITY)
                    .composite_alpha(composite)
                    .present_mode(vk::PresentModeKHR::FIFO)
                    .clipped(true),
                None,
            )
        }
        .map_err(|error| destroy_surface(format!("swapchain: {error}")))?;
        let size = extent(visible.width, visible.height);
        let images = match unsafe { swapchains.get_swapchain_images(swapchain) } {
            Ok(images) => images,
            Err(error) => {
                unsafe { swapchains.destroy_swapchain(swapchain, None) };
                return Err(destroy_surface(format!("swapchain: {error}")));
            }
        };
        let images = images
            .into_iter()
            .map(|image| {
                // Declared RGBA, as the frames: copies between the two
                // move the bytes as they are.
                let raw = unsafe {
                    hal_device.texture_from_raw(
                        image,
                        &hal::TextureDescriptor {
                            label: Some("screen"),
                            size,
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: wgpu::TextureFormat::Rgba8Unorm,
                            usage: wgpu::TextureUses::COPY_DST,
                            memory_flags: hal::MemoryFlags::empty(),
                            view_formats: Vec::new(),
                        },
                        // The swapchain owns the image.
                        Some(Box::new(|| {})),
                        hal::vulkan::TextureMemory::External,
                    )
                };
                unsafe {
                    gpu.device.create_texture_from_hal::<hal::api::Vulkan>(
                        raw,
                        &wgpu::TextureDescriptor {
                            label: Some("screen"),
                            size,
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: wgpu::TextureFormat::Rgba8Unorm,
                            usage: wgpu::TextureUsages::COPY_DST,
                            view_formats: &[],
                        },
                        wgpu::TextureUses::UNINITIALIZED,
                    )
                }
            })
            .collect();
        let queue = hal_device.raw_queue();
        drop(hal_device);
        let acquired = match unsafe { device.create_fence(&Default::default(), None) } {
            Ok(fence) => fence,
            Err(error) => {
                unsafe { swapchains.destroy_swapchain(swapchain, None) };
                return Err(destroy_surface(format!("fence: {error}")));
            }
        };
        let frame = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("screen frame"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        Ok(Self {
            gpu,
            width: visible.width,
            height: visible.height,
            frame,
            images,
            device,
            queue,
            surfaces,
            swapchains,
            surface,
            swapchain,
            acquired,
        })
    }

    /// Renders `canvas` and shows it with its top left corner at `x`, `y`;
    /// the rest of the screen stays as it was.
    pub(crate) fn show(&mut self, canvas: &mut Canvas, x: u32, y: u32) -> Result<(), String> {
        use ash::vk;
        let gpu = self.gpu;
        let target = canvas.draw()?;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        if x < self.width && y < self.height {
            encoder.copy_texture_to_texture(
                target.texture.as_image_copy(),
                wgpu::TexelCopyTextureInfo {
                    texture: &self.frame,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x, y, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                extent(
                    target.width.min(self.width - x),
                    target.height.min(self.height - y),
                ),
            );
        }

        // SAFETY: the swapchain and fence are this display's; the fence
        // is unsignalled between frames.
        let (index, _) = unsafe {
            self.swapchains.acquire_next_image(
                self.swapchain,
                u64::MAX,
                vk::Semaphore::null(),
                self.acquired,
            )
        }
        .map_err(|error| format!("acquire: {error}"))?;
        unsafe {
            self.device
                .wait_for_fences(&[self.acquired], true, u64::MAX)
                .and_then(|()| self.device.reset_fences(&[self.acquired]))
        }
        .map_err(|error| format!("acquire: {error}"))?;
        let image = &self.images[index as usize];
        encoder.copy_texture_to_texture(
            self.frame.as_image_copy(),
            image.as_image_copy(),
            extent(self.width, self.height),
        );
        encoder.transition_resources(
            std::iter::empty(),
            [wgpu::TextureTransition {
                texture: image,
                selector: None,
                state: wgpu::TextureUses::PRESENT,
            }]
            .into_iter(),
        );
        gpu.queue.submit([encoder.finish()]);
        // Presenting waits for nothing: the copy must be done.
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|error| format!("poll: {error}"))?;
        // SAFETY: wgpu is done with the queue (the program draws on one
        // thread at a time), and the image was acquired above.
        unsafe {
            self.swapchains.queue_present(
                self.queue,
                &vk::PresentInfoKHR::default()
                    .swapchains(&[self.swapchain])
                    .image_indices(&[index]),
            )
        }
        .map_err(|error| format!("present: {error}"))?;
        Ok(())
    }

    /// What is on the screen, as premultiplied BGRA.
    pub(crate) fn bgra(&self) -> Result<Vec<u8>, String> {
        let gpu = self.gpu;
        let (width, height) = (self.width, self.height);
        let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("screen readback"),
            size: u64::from(row) * u64::from(height),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            self.frame.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: None,
                },
            },
            extent(width, height),
        );
        gpu.queue.submit([encoder.finish()]);
        let slice = buffer.slice(..);
        let (sender, receiver) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|error| format!("poll: {error}"))?;
        receiver
            .recv()
            .map_err(|_| "the screen was never read back".to_string())?
            .map_err(|error| format!("map: {error}"))?;
        let mapped = slice
            .get_mapped_range()
            .map_err(|error| format!("map: {error}"))?;
        let mut pixels = Vec::with_capacity(width as usize * 4 * height as usize);
        for line in mapped.chunks_exact(row as usize) {
            pixels.extend_from_slice(&line[..width as usize * 4]);
        }
        premultiply(&mut pixels);
        Ok(pixels)
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        self.images.clear();
        let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
        // SAFETY: nothing uses the swapchain any more.
        unsafe {
            let _ = self.device.queue_wait_idle(self.queue);
            self.swapchains.destroy_swapchain(self.swapchain, None);
            self.surfaces.destroy_surface(self.surface, None);
            self.device.destroy_fence(self.acquired, None);
        }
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

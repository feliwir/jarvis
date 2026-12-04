//! wgpu on Jarvis, for the boot checks: finds the GPU through Vulkan
//! (the loader and Mesa's Venus driver), runs a compute shader on a
//! buffer and reads the result back, as vello's renderer does.
//!
//! Exits with 0 when the GPU computed the right values, 2 when there is
//! no GPU to ask, 1 when something failed on the way.

use wgpu::util::DeviceExt;

const SHADER: &str = "
@group(0) @binding(0) var<storage, read_write> values: array<u32>;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x < arrayLength(&values)) {
        values[id.x] = values[id.x] * 3u + 1u;
    }
}
";

const COUNT: u32 = 65536;

fn main() {
    std::process::exit(match pollster::block_on(run()) {
        Ok(()) => {
            println!("wgpu-check: ok");
            0
        }
        Err((code, what)) => {
            println!("wgpu-check: {what}");
            code
        }
    })
}

async fn run() -> Result<(), (i32, String)> {
    let fail = |what: &str| (1, what.to_string());
    // No window system: the GPU is used for computing and drawing into
    // memory.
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
        .map_err(|error| (2, format!("no GPU: {error}")))?;
    let info = adapter.get_info();
    println!(
        "wgpu-check: {} ({:?}, {})",
        info.name, info.backend, info.driver_info
    );
    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor::default())
        .await
        .map_err(|error| (1, format!("request_device: {error}")))?;

    let input: Vec<u32> = (0..COUNT).collect();
    let values = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("values"),
        contents: bytemuck_cast(&input),
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
    });
    let size = u64::from(COUNT) * 4;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("triple"),
        source: wgpu::ShaderSource::Wgsl(SHADER.into()),
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("triple"),
        layout: None,
        module: &module,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: values.as_entire_binding(),
        }],
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.dispatch_workgroups(COUNT.div_ceil(64), 1, 1);
    }
    encoder.copy_buffer_to_buffer(&values, 0, &readback, 0, size);
    queue.submit([encoder.finish()]);

    let slice = readback.slice(..);
    let (sender, receiver) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = sender.send(result);
    });
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|error| (1, format!("poll: {error}")))?;
    receiver
        .recv()
        .map_err(|_| fail("map_async never answered"))?
        .map_err(|error| (1, format!("map_async: {error}")))?;
    let data = slice
        .get_mapped_range()
        .map_err(|error| (1, format!("get_mapped_range: {error}")))?;
    let wrong = data
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(i, word)| u32::from_le_bytes(**word) != *i as u32 * 3 + 1)
        .count();
    if wrong != 0 {
        return Err((1, format!("{wrong} of {COUNT} values are wrong")));
    }
    println!("wgpu-check: the GPU computed {COUNT} values");
    Ok(())
}

/// The values' bytes, little-endian as the GPU reads them.
fn bytemuck_cast(values: &[u32]) -> &[u8] {
    // SAFETY: u32 has no padding, and u8 has no alignment needs.
    unsafe { std::slice::from_raw_parts(values.as_ptr().cast(), values.len() * 4) }
}

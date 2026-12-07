//! Vulkan, through ash: the device, its queue, and buffers.

use std::ffi::CStr;
use std::sync::Arc;

use ash::vk;

/// The device and what is known about it.
pub(super) struct Context {
    _entry: ash::Entry,
    instance: ash::Instance,
    pub device: ash::Device,
    pub push: ash::khr::push_descriptor::Device,
    pub queue: vk::Queue,
    pub family: u32,
    memory: vk::PhysicalDeviceMemoryProperties,
    pub name: String,
    pub limits: vk::PhysicalDeviceLimits,
    /// Whether the matrix units can be used (see [`open`]).
    pub coop: bool,
    /// Whether the queue can time its commands, and nanoseconds per tick.
    pub timestamps: bool,
    pub timestamp_period: f32,
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: everything made on the device was destroyed before the
        // last reference to the context went.
        unsafe {
            let _ = self.device.device_wait_idle();
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

/// A cooperative matrix shape the shaders use: 16 × 16 × 16, f16 values
/// into f32 sums, across a subgroup.
fn coop_shape_fits(p: &vk::CooperativeMatrixPropertiesKHR) -> bool {
    p.m_size == 16
        && p.n_size == 16
        && p.k_size == 16
        && p.a_type == vk::ComponentTypeKHR::FLOAT16
        && p.b_type == vk::ComponentTypeKHR::FLOAT16
        && p.c_type == vk::ComponentTypeKHR::FLOAT32
        && p.result_type == vk::ComponentTypeKHR::FLOAT32
        && p.scope == vk::ScopeKHR::SUBGROUP
}

/// Shared memory the cooperative matrix kernel uses (mat_coop.comp).
const COOP_SHARED: u32 = 2 * 64 * 40 * 2 + 64 * 68 * 4;

/// The best GPU there is: a Vulkan 1.3 device that is not a software
/// renderer, with a compute queue and push descriptors; discrete ones
/// first. Cooperative matrices are used if the device has the shape the
/// shaders use, 32-wide subgroups, f16 arithmetic and the Vulkan memory
/// model, and `TENSOR_GPU_COOP` is not `0`.
pub(super) fn open() -> Result<Context, String> {
    // SAFETY: loading the Vulkan loader runs its initialisation, which is
    // what it is for.
    let entry = unsafe { ash::Entry::load() }.map_err(|e| format!("no Vulkan loader: {e}"))?;
    let app = vk::ApplicationInfo::default()
        .application_name(c"tensor")
        .api_version(vk::API_VERSION_1_3);
    // SAFETY: the create info is valid and outlives the call.
    let instance = unsafe {
        entry.create_instance(
            &vk::InstanceCreateInfo::default().application_info(&app),
            None,
        )
    }
    .map_err(|e| format!("vkCreateInstance: {e}"))?;
    match choose(&entry, &instance) {
        Ok(context) => Ok(context),
        Err(why) => {
            // SAFETY: nothing else was made from the instance.
            unsafe { instance.destroy_instance(None) };
            Err(why)
        }
    }
}

fn choose(entry: &ash::Entry, instance: &ash::Instance) -> Result<Context, String> {
    // SAFETY: (all calls here) valid handles from this instance, and
    // structures that outlive the calls.
    let devices = unsafe { instance.enumerate_physical_devices() }
        .map_err(|e| format!("vkEnumeratePhysicalDevices: {e}"))?;
    let rank = |t: vk::PhysicalDeviceType| match t {
        vk::PhysicalDeviceType::DISCRETE_GPU => 0,
        vk::PhysicalDeviceType::INTEGRATED_GPU => 1,
        vk::PhysicalDeviceType::VIRTUAL_GPU => 2,
        _ => 3,
    };
    let mut candidates = Vec::new();
    let mut refused = Vec::new();
    for physical in devices {
        let props = unsafe { instance.get_physical_device_properties(physical) };
        let name = props
            .device_name_as_c_str()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let extensions =
            unsafe { instance.enumerate_device_extension_properties(physical) }.unwrap_or_default();
        let has = |wanted: &CStr| {
            extensions
                .iter()
                .any(|e| e.extension_name_as_c_str() == Ok(wanted))
        };
        let family = unsafe { instance.get_physical_device_queue_family_properties(physical) }
            .iter()
            .position(|f| f.queue_flags.contains(vk::QueueFlags::COMPUTE));
        let why_not = if props.device_type == vk::PhysicalDeviceType::CPU {
            Some("a software renderer")
        } else if props.api_version < vk::API_VERSION_1_3 {
            Some("older than Vulkan 1.3")
        } else if family.is_none() {
            Some("no compute queue")
        } else if !has(ash::khr::push_descriptor::NAME) {
            Some("no push descriptors")
        } else {
            None
        };
        match why_not {
            Some(why) => refused.push(format!("{name}: {why}")),
            None => candidates.push((
                rank(props.device_type),
                physical,
                props,
                family.unwrap() as u32,
                has(ash::khr::cooperative_matrix::NAME),
            )),
        }
    }
    candidates.sort_by_key(|c| c.0);
    let Some((_, physical, props, family, has_coop)) = candidates.into_iter().next() else {
        return Err(if refused.is_empty() {
            "no Vulkan device".into()
        } else {
            refused.join("; ")
        });
    };
    let name = props
        .device_name_as_c_str()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    // What it has.
    let mut has12 = vk::PhysicalDeviceVulkan12Features::default();
    let mut has_coop_features = vk::PhysicalDeviceCooperativeMatrixFeaturesKHR::default();
    {
        let mut features = vk::PhysicalDeviceFeatures2::default().push_next(&mut has12);
        if has_coop {
            features = features.push_next(&mut has_coop_features);
        }
        unsafe { instance.get_physical_device_features2(physical, &mut features) };
    }
    let mut props11 = vk::PhysicalDeviceVulkan11Properties::default();
    {
        let mut all = vk::PhysicalDeviceProperties2::default().push_next(&mut props11);
        unsafe { instance.get_physical_device_properties2(physical, &mut all) };
    }
    let coop_shape = has_coop && {
        let loader = ash::khr::cooperative_matrix::Instance::new(entry, instance);
        unsafe { loader.get_physical_device_cooperative_matrix_properties(physical) }
            .unwrap_or_default()
            .iter()
            .any(coop_shape_fits)
    };
    let coop = coop_shape
        && has_coop_features.cooperative_matrix == vk::TRUE
        && has12.shader_float16 == vk::TRUE
        && has12.vulkan_memory_model == vk::TRUE
        && props11.subgroup_size == 32
        && props.limits.max_compute_shared_memory_size >= COOP_SHARED
        && std::env::var("TENSOR_GPU_COOP").as_deref() != Ok("0");

    // What it is asked for.
    let mut want12 = vk::PhysicalDeviceVulkan12Features::default()
        .shader_float16(coop)
        .vulkan_memory_model(coop);
    let mut want_coop =
        vk::PhysicalDeviceCooperativeMatrixFeaturesKHR::default().cooperative_matrix(true);
    let mut extensions = vec![ash::khr::push_descriptor::NAME.as_ptr()];
    if coop {
        extensions.push(ash::khr::cooperative_matrix::NAME.as_ptr());
    }
    let priorities = [1.0f32];
    let queues = [vk::DeviceQueueCreateInfo::default()
        .queue_family_index(family)
        .queue_priorities(&priorities)];
    let mut create = vk::DeviceCreateInfo::default()
        .queue_create_infos(&queues)
        .enabled_extension_names(&extensions)
        .push_next(&mut want12);
    if coop {
        create = create.push_next(&mut want_coop);
    }
    let device = unsafe { instance.create_device(physical, &create, None) }
        .map_err(|e| format!("vkCreateDevice ({name}): {e}"))?;
    let queue = unsafe { device.get_device_queue(family, 0) };
    let family_props =
        unsafe { instance.get_physical_device_queue_family_properties(physical) }[family as usize];
    let memory = unsafe { instance.get_physical_device_memory_properties(physical) };
    let push = ash::khr::push_descriptor::Device::new(instance, &device);
    Ok(Context {
        _entry: entry.clone(),
        instance: instance.clone(),
        device,
        push,
        queue,
        family,
        memory,
        name,
        limits: props.limits,
        coop,
        timestamps: family_props.timestamp_valid_bits > 0
            && props.limits.timestamp_compute_and_graphics == vk::TRUE,
        timestamp_period: props.limits.timestamp_period,
    })
}

/// What a buffer is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// On the GPU: weights, values, caches.
    Device,
    /// Written by the processor, copied from to the GPU.
    Upload,
    /// Copied to from the GPU, read by the processor.
    Readback,
}

/// A buffer and its memory, freed when the last reference goes.
pub(super) struct Buffer {
    context: Arc<Context>,
    pub raw: vk::Buffer,
    memory: vk::DeviceMemory,
    pub size: u64,
    /// Where it is mapped, for the kinds the processor reads or writes.
    mapped: *mut u8,
}

// SAFETY: the handles may be used from any thread; the mapping is only
// touched by whoever holds the GPU's state lock (uploads, runs).
unsafe impl Send for Buffer {}
unsafe impl Sync for Buffer {}

impl Buffer {
    pub fn new(context: &Arc<Context>, size: u64, kind: Kind) -> Arc<Buffer> {
        let size = size.max(4);
        let usage = match kind {
            Kind::Device => {
                vk::BufferUsageFlags::STORAGE_BUFFER
                    | vk::BufferUsageFlags::TRANSFER_SRC
                    | vk::BufferUsageFlags::TRANSFER_DST
            }
            Kind::Upload => vk::BufferUsageFlags::TRANSFER_SRC,
            Kind::Readback => vk::BufferUsageFlags::TRANSFER_DST,
        };
        let device = &context.device;
        // SAFETY: (all calls here) valid handles and create infos.
        let raw = unsafe {
            device.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size)
                    .usage(usage)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )
        }
        .unwrap_or_else(|e| panic!("vkCreateBuffer of {size} bytes: {e}"));
        let needs = unsafe { device.get_buffer_memory_requirements(raw) };
        let wanted: &[vk::MemoryPropertyFlags] = match kind {
            Kind::Device => &[
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
                vk::MemoryPropertyFlags::empty(),
            ],
            Kind::Upload => {
                &[vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT]
            }
            Kind::Readback => &[
                vk::MemoryPropertyFlags::HOST_VISIBLE
                    | vk::MemoryPropertyFlags::HOST_COHERENT
                    | vk::MemoryPropertyFlags::HOST_CACHED,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            ],
        };
        let types = &context.memory.memory_types[..context.memory.memory_type_count as usize];
        let index = wanted
            .iter()
            .find_map(|flags| {
                types.iter().enumerate().position(|(i, t)| {
                    needs.memory_type_bits & (1 << i) != 0 && t.property_flags.contains(*flags)
                })
            })
            .expect("a memory type for the buffer");
        let memory = unsafe {
            device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(needs.size)
                    .memory_type_index(index as u32),
                None,
            )
        }
        .unwrap_or_else(|e| panic!("vkAllocateMemory of {} bytes: {e}", needs.size));
        unsafe { device.bind_buffer_memory(raw, memory, 0) }.expect("vkBindBufferMemory");
        let mapped = if kind == Kind::Device {
            std::ptr::null_mut()
        } else {
            unsafe { device.map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()) }
                .expect("vkMapMemory")
                .cast()
        };
        Arc::new(Buffer {
            context: context.clone(),
            raw,
            memory,
            size,
            mapped,
        })
    }

    /// The mapped bytes of an upload or readback buffer.
    ///
    /// # Safety
    /// The GPU must not be using the buffer, and nothing else may hold the
    /// slice.
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn bytes(&self) -> &mut [u8] {
        assert!(!self.mapped.is_null(), "a device buffer is not mapped");
        // SAFETY: mapped for its whole size; exclusive by the contract.
        unsafe { std::slice::from_raw_parts_mut(self.mapped, self.size as usize) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: nothing uses the buffer any more: every submission is
        // waited for before its buffers can be dropped.
        unsafe {
            self.context.device.destroy_buffer(self.raw, None);
            self.context.device.free_memory(self.memory, None);
        }
    }
}

//! A Rust program on Vulkan, for the boot checks: loads the Vulkan
//! loader at run time (`ash::Entry::load`, as wgpu does), which finds
//! Mesa's Venus driver from its manifest, and names the GPUs it offers.
//!
//! Exits with 0 when a GPU was found, 2 when there is none to ask (no
//! driver, or a host without Vulkan for guests), 1 when something failed
//! on the way.

use ash::vk;

fn main() {
    std::process::exit(match run() {
        Ok(()) => {
            println!("vulkan-rust: ok");
            0
        }
        Err((code, what)) => {
            println!("vulkan-rust: {what}");
            code
        }
    })
}

/// A failed call, for `map_err`.
fn failed(what: &'static str) -> impl Fn(vk::Result) -> (i32, String) {
    move |error| (1, format!("{what}: {error}"))
}

fn run() -> Result<(), (i32, String)> {
    let entry = unsafe { ash::Entry::load() }
        .map_err(|error| (1, format!("loading the Vulkan loader: {error}")))?;
    let version = unsafe { entry.try_enumerate_instance_version() }
        .map_err(failed("vkEnumerateInstanceVersion"))?
        .unwrap_or(vk::API_VERSION_1_0);
    println!(
        "vulkan-rust: the loader offers Vulkan {}.{}",
        vk::api_version_major(version),
        vk::api_version_minor(version)
    );
    let application = vk::ApplicationInfo::default()
        .application_name(c"vulkan-rust")
        .api_version(vk::API_VERSION_1_1);
    let info = vk::InstanceCreateInfo::default().application_info(&application);
    let instance = match unsafe { entry.create_instance(&info, None) } {
        Ok(instance) => instance,
        Err(vk::Result::ERROR_INCOMPATIBLE_DRIVER) => {
            return Err((2, "no Vulkan driver for this machine".into()));
        }
        Err(error) => return Err(failed("vkCreateInstance")(error)),
    };
    let devices = unsafe { instance.enumerate_physical_devices() };
    let result = match devices {
        Ok(devices) if devices.is_empty() => Err((2, "no GPU".into())),
        Ok(devices) => {
            for device in devices {
                let properties = unsafe { instance.get_physical_device_properties(device) };
                let name = properties
                    .device_name_as_c_str()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                println!(
                    "vulkan-rust: {name} (Vulkan {}.{})",
                    vk::api_version_major(properties.api_version),
                    vk::api_version_minor(properties.api_version)
                );
            }
            Ok(())
        }
        Err(error) => Err(failed("vkEnumeratePhysicalDevices")(error)),
    };
    unsafe { instance.destroy_instance(None) };
    result
}

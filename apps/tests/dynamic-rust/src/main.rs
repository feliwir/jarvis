//! A Rust program linked dynamically, for the boot checks: `std` on
//! libc.so (output, arguments, environment, threads with thread-locals)
//! and a plugin loaded with `dlopen`, as a program loading a Vulkan
//! driver does. Prints what failed and exits with the number of
//! failures.

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_int};

thread_local! {
    static COUNT: Cell<u32> = const { Cell::new(0) };
}

fn count(step: u32) -> u32 {
    for _ in 0..1000 {
        COUNT.with(|count| count.set(count.get() + step));
    }
    COUNT.with(Cell::get)
}

/// Loads the C check's plugin and calls into it.
fn plugin() -> Result<String, String> {
    unsafe {
        let handle = libc::dlopen(c"libcheck-plugin.so".as_ptr(), libc::RTLD_NOW);
        if handle.is_null() {
            return Err("dlopen".into());
        }
        let name = libc::dlsym(handle, c"plugin_name".as_ptr());
        let calls = libc::dlsym(handle, c"plugin_calls".as_ptr());
        if name.is_null() || calls.is_null() {
            return Err("dlsym".into());
        }
        let name: extern "C" fn() -> *const c_char = std::mem::transmute(name);
        let calls: extern "C" fn() -> c_int = std::mem::transmute(calls);
        if calls() != 1 || calls() != 2 {
            return Err("the plugin's thread-local".into());
        }
        let name = CStr::from_ptr(name()).to_string_lossy().into_owned();
        if libc::dlclose(handle) != 0 {
            return Err("dlclose".into());
        }
        Ok(name)
    }
}

fn main() {
    let mut failures = 0;
    let mut check = |ok: bool, what: &str| {
        if !ok {
            println!("dynamic-rust: {what} failed");
            failures += 1;
        }
    };
    check(
        std::env::args().count() == 1 && std::env::var("PATH").is_ok(),
        "the arguments and the environment",
    );
    let threads: Vec<_> = (1..=2)
        .map(|step| std::thread::spawn(move || count(step) == 1000 * step))
        .collect();
    for thread in threads {
        check(
            thread.join().unwrap_or(false),
            "a thread's own thread-locals",
        );
    }
    check(count(0) == 0, "the main thread's thread-locals");
    match plugin() {
        Ok(name) => println!("dynamic-rust: {name} loaded"),
        Err(what) => check(false, &what),
    }
    if failures == 0 {
        println!("dynamic-rust: ok");
    }
    std::process::exit(failures);
}

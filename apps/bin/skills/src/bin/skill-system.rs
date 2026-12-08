//! The system skill: what runs, and the machine's state. It holds only its
//! capability to the process manager, as every Unix program does.

use serde_json::Value;
use skills::{Tool, no_parameters, serve};

fn list_programs(_: &Value) -> Result<String, String> {
    let processes = jarvis_native::processes().map_err(|e| format!("{e:?}"))?;
    let mut text = String::new();
    for process in processes.iter().filter(|p| !p.ended) {
        text.push_str(&format!(
            "{} (process {}, user {}, started by process {})\n",
            process.name, process.pid, process.uid, process.parent
        ));
    }
    Ok(text)
}

fn system_status(_: &Value) -> Result<String, String> {
    let info = jarvis_native::system_info();
    let uptime = info.ticks / info.tick_hz.max(1) as u64;
    Ok(format!(
        "Up for {} minutes {} seconds. Free memory: {} MiB. Timer: {} Hz. \
         The scheduler took the CPU from a running program {} times.",
        uptime / 60,
        uptime % 60,
        info.free_frames * 4096 / (1024 * 1024),
        info.tick_hz,
        info.preemptions
    ))
}

fn main() {
    serve(vec![
        Tool {
            name: "list_programs",
            description: "Lists the programs running on the system, with their process ids.",
            parameters: no_parameters(),
            changes: false,
            run: list_programs,
        },
        Tool {
            name: "system_status",
            description: "Reports how long the system has been up and how much memory is free.",
            parameters: no_parameters(),
            changes: false,
            run: system_status,
        },
    ])
}

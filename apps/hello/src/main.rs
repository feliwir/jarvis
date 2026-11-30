//! Exercises what Rust's `std` needs from Jarvis: output, arguments,
//! environment, files and directories, threads, time and processes.
//! Prints one line per check and exits with the number of failures.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

fn main() {
    if std::env::args().nth(1).as_deref() == Some("child") {
        println!("child here");
        std::process::exit(3);
    }
    let mut failures = 0;
    let mut check = |ok: bool, what: &str| {
        println!("{} {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            failures += 1;
        }
    };
    let args: Vec<String> = std::env::args().collect();
    check(args.len() >= 2 && args[1] == "first", "arguments arrive");
    check(
        std::env::var("GREETING").as_deref() == Ok("hello"),
        "environment arrives",
    );
    check(
        std::env::current_dir().is_ok_and(|d| d.as_os_str() == "/"),
        "working directory",
    );

    std::fs::create_dir_all("/tmp/hello").ok();
    let written = std::fs::write("/tmp/hello/note.txt", "from std\n");
    check(written.is_ok(), "write a file");
    let read = std::fs::read_to_string("/tmp/hello/note.txt");
    check(read.as_deref().ok() == Some("from std\n"), "read it back");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open("/tmp/hello/note.txt")
        .unwrap();
    file.write_all(b"appended\n").unwrap();
    drop(file);
    let metadata = std::fs::metadata("/tmp/hello/note.txt");
    check(
        metadata.is_ok_and(|m| m.len() == 18 && m.is_file()),
        "metadata",
    );
    let names: Vec<String> = std::fs::read_dir("/tmp/hello")
        .map(|dir| {
            dir.filter_map(|e| e.ok())
                .map(|e| e.file_name().into_string().unwrap())
                .collect()
        })
        .unwrap_or_default();
    check(names == ["note.txt"], "list a directory");
    std::env::set_current_dir("/tmp").ok();
    check(
        std::fs::read_to_string("hello/../hello/note.txt").is_ok(),
        "relative paths with ..",
    );
    std::fs::rename("/tmp/hello/note.txt", "/tmp/hello/moved.txt").ok();
    check(
        std::fs::remove_file("/tmp/hello/moved.txt").is_ok(),
        "rename and remove",
    );
    check(
        std::fs::remove_dir("/tmp/hello").is_ok(),
        "remove a directory",
    );
    check(
        std::fs::read("/nothing/here").is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "missing files are reported",
    );

    let handles: Vec<_> = (0..4u64)
        .map(|i| std::thread::spawn(move || (0..1000u64).map(|n| n * i).sum::<u64>()))
        .collect();
    let total: u64 = handles.into_iter().map(|h| h.join().unwrap()).sum();
    check(total == 499_500 * 6, "threads");
    let shared = std::sync::Arc::new(std::sync::Mutex::new(0));
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let shared = shared.clone();
            std::thread::spawn(move || {
                for _ in 0..1000 {
                    *shared.lock().unwrap() += 1;
                }
            })
        })
        .collect();
    workers.into_iter().for_each(|w| w.join().unwrap());
    check(*shared.lock().unwrap() == 4000, "a mutex across threads");

    let start = Instant::now();
    std::thread::sleep(Duration::from_millis(50));
    let slept = start.elapsed();
    check(
        slept >= Duration::from_millis(50) && slept < Duration::from_millis(500),
        "sleep",
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    check(now > 1_700_000_000, "the wall clock");

    // fork, then exit in the child without exec.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        unsafe { libc::_exit(7) };
    }
    let mut status = 0;
    let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
    check(
        pid > 0 && waited == pid && libc::WEXITSTATUS(status) == 7,
        "fork and _exit",
    );

    let mut child = std::process::Command::new("/bin/hello")
        .arg("child")
        .stdout(std::process::Stdio::piped())
        .spawn();
    match &mut child {
        Ok(child) => {
            let mut out = String::new();
            child.stdout.take().unwrap().read_to_string(&mut out).ok();
            let status = child.wait();
            check(out == "child here\n", "a child's output through a pipe");
            check(
                status.is_ok_and(|s| s.code() == Some(3)),
                "a child's exit code",
            );
        }
        Err(error) => check(false, &format!("start a child: {error}")),
    }
    std::process::exit(failures);
}

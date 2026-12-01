//! Exercises what Rust's `std` needs from Jarvis: output, arguments,
//! environment, files and directories, threads, time and processes.
//! Prints one line per check and exits with the number of failures.

use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::time::{Duration, Instant};

// The libc crate leaves it out for Redox, whose C library this is.
unsafe extern "C" {
    fn setgroups(size: libc::size_t, list: *const libc::gid_t) -> libc::c_int;
    // Jarvis's C library has it; the libc crate does not for Redox.
    fn memfd_create(name: *const libc::c_char, flags: libc::c_uint) -> libc::c_int;
}

/// Only root may read it.
const PRIVATE: &str = "/tmp/private/secret";

/// Run as user 1000 by `main`, through fork, setuid and exec: what a user
/// may and may not do. Exits with the number of failures.
fn as_user() -> i32 {
    let mut failures = 0;
    let mut check = |ok: bool, what: &str| {
        println!("{} as a user: {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            failures += 1;
        }
    };
    let ids = unsafe {
        [
            libc::getuid(),
            libc::geteuid(),
            libc::getgid(),
            libc::getegid(),
        ]
    };
    check(ids == [1000, 1000, 100, 100], "the ids set before exec");
    let mut groups = [0; 4];
    let count = unsafe { libc::getgroups(4, groups.as_mut_ptr()) };
    check(count == 1 && groups[0] == 7, "the further groups");
    check(
        std::fs::read(PRIVATE).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied),
        "a directory only root may enter stays closed",
    );
    let mine = std::fs::write("/tmp/mine", "a user's\n");
    check(
        mine.is_ok()
            && std::fs::metadata("/tmp/mine").is_ok_and(|m| m.uid() == 1000 && m.gid() == 100),
        "what a user makes is the user's",
    );
    check(
        std::os::unix::fs::chown("/tmp/mine", Some(0), None).is_err(),
        "only root gives files away",
    );
    check(
        unsafe { libc::setuid(0) } == -1,
        "a user cannot become root",
    );
    check(
        unsafe { libc::kill(1, 0) } == -1,
        "a user cannot signal root's processes",
    );
    check(unsafe { libc::kill(libc::getpid(), 0) } == 0, "but its own");
    let _ = std::fs::remove_file("/tmp/mine");
    failures
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("child") => {
            println!("child here");
            std::process::exit(3);
        }
        Some("user") => std::process::exit(as_user()),
        _ => {}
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

    // Users: root starts a program as user 1000, the Unix way.
    check(
        unsafe { libc::getuid() == 0 && libc::geteuid() == 0 },
        "started as root",
    );
    std::fs::create_dir_all("/tmp/private").ok();
    std::fs::set_permissions("/tmp/private", std::fs::Permissions::from_mode(0o700)).ok();
    std::fs::write(PRIVATE, "root's\n").ok();
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        unsafe {
            let groups = [7];
            if setgroups(1, groups.as_ptr()) != 0
                || libc::setgid(100) != 0
                || libc::setuid(1000) != 0
            {
                libc::_exit(100);
            }
            let program = c"/bin/hello";
            let argv = [program.as_ptr(), c"user".as_ptr(), std::ptr::null()];
            libc::execv(program.as_ptr(), argv.as_ptr());
            libc::_exit(101);
        }
    }
    let mut status = 0;
    unsafe { libc::waitpid(pid, &mut status, 0) };
    check(
        pid > 0 && libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
        "a child made a user passed its checks",
    );
    check(
        unsafe { libc::getuid() == 0 && libc::geteuid() == 0 } && std::fs::read(PRIVATE).is_ok(),
        "the parent stays root",
    );
    // Root lends itself a user's rights and takes them back.
    check(unsafe { libc::seteuid(1000) } == 0, "seteuid to a user");
    check(
        unsafe { libc::getuid() == 0 && libc::geteuid() == 1000 }
            && std::fs::read(PRIVATE).is_err(),
        "with that user's rights",
    );
    check(unsafe { libc::seteuid(0) } == 0, "and back to root");
    check(std::fs::read(PRIVATE).is_ok(), "with root's rights again");
    let _ = std::fs::remove_dir_all("/tmp/private");

    // Waiting for files: poll and epoll on a pipe.
    unsafe {
        let mut ends = [0; 2];
        libc::pipe(ends.as_mut_ptr());
        let [reader, writer] = ends;
        let mut entry = libc::pollfd {
            fd: reader,
            events: libc::POLLIN,
            revents: 0,
        };
        check(libc::poll(&mut entry, 1, 0) == 0, "poll: an empty pipe is not ready");
        let started = Instant::now();
        let timed_out = libc::poll(&mut entry, 1, 100) == 0;
        let waited = started.elapsed();
        check(
            timed_out && waited >= Duration::from_millis(90) && waited < Duration::from_millis(500),
            "poll: a timeout ends the wait",
        );
        let late = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            libc::write(writer, b"x".as_ptr().cast(), 1);
        });
        let started = Instant::now();
        let woke = libc::poll(&mut entry, 1, -1) == 1 && entry.revents & libc::POLLIN != 0;
        check(
            woke && started.elapsed() >= Duration::from_millis(40),
            "poll: wakes when another thread writes",
        );
        late.join().unwrap();
        let epoll = libc::epoll_create1(0);
        let mut event: libc::epoll_event = std::mem::zeroed();
        event.events = libc::EPOLLIN as u32;
        event.u64 = 7;
        libc::epoll_ctl(epoll, libc::EPOLL_CTL_ADD, reader, &mut event);
        let mut events: [libc::epoll_event; 4] = std::mem::zeroed();
        let n = libc::epoll_wait(epoll, events.as_mut_ptr(), 4, 0);
        check(
            n == 1 && events[0].u64 == 7 && events[0].events & libc::EPOLLIN as u32 != 0,
            "epoll: a pipe with data is ready",
        );
        let mut byte = 0u8;
        libc::read(reader, (&raw mut byte).cast(), 1);
        check(
            libc::epoll_wait(epoll, events.as_mut_ptr(), 4, 0) == 0,
            "epoll: and not once it is read",
        );
        libc::close(writer);
        let n = libc::epoll_wait(epoll, events.as_mut_ptr(), 4, 0);
        check(
            n == 1 && events[0].events & libc::EPOLLHUP as u32 != 0,
            "epoll: the writer's end is reported",
        );
        libc::close(epoll);
        libc::close(reader);
    }

    // Memory files: what Wayland passes window contents in.
    unsafe {
        let fd = memfd_create(c"check".as_ptr(), 0);
        check(fd >= 0, "memfd: create");
        let written = libc::write(fd, b"shared".as_ptr().cast(), 6) == 6;
        libc::lseek(fd, 0, libc::SEEK_SET);
        let mut back = [0u8; 6];
        let read = libc::read(fd, back.as_mut_ptr().cast(), 6) == 6 && &back == b"shared";
        check(written && read, "memfd: write and read back");
        let mut stat: libc::stat = std::mem::zeroed();
        let sized = libc::ftruncate(fd, 1 << 20) == 0
            && libc::fstat(fd, &mut stat) == 0
            && stat.st_size == 1 << 20;
        check(sized, "memfd: ftruncate and fstat");
        let map = |fd| {
            libc::mmap(
                std::ptr::null_mut(),
                1 << 20,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        let (a, b) = (map(fd), map(fd));
        let shared = a != libc::MAP_FAILED && b != libc::MAP_FAILED && a != b && {
            let (a, b) = (a.cast::<u8>(), b.cast::<u8>());
            *a.add(4096 * 100) = 42;
            *b.add(4096 * 100) == 42 && *b == b's'
        };
        check(shared, "memfd: two shared mappings see the same bytes");
        check(
            libc::munmap(a, 1 << 20) == 0 && libc::munmap(b, 1 << 20) == 0,
            "memfd: unmap",
        );
        libc::close(fd);
    }

    // The network: TCP to the echo service the host provides for the
    // checks (see tools/run-x86.sh).
    let echoed = (|| {
        let mut stream = std::net::TcpStream::connect("10.0.2.100:7")?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.write_all(b"ping over TCP")?;
        let mut answer = [0u8; 13];
        stream.read_exact(&mut answer)?;
        let local = stream.local_addr()?;
        let peer = stream.peer_addr()?;
        Ok::<_, std::io::Error>((answer, local, peer))
    })();
    match &echoed {
        Ok((answer, local, peer)) => {
            check(answer == b"ping over TCP", "TCP: an echo comes back");
            check(
                local.ip().to_string() == "10.0.2.15" && peer.to_string() == "10.0.2.100:7",
                "TCP: both ends' addresses",
            );
        }
        Err(error) => check(false, &format!("TCP: connect and echo: {error}")),
    }
    check(
        std::net::TcpStream::connect("10.0.2.2:9").is_err(),
        "TCP: a refused connection fails",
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

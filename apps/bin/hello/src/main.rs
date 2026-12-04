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

const SOCKET_NAME: &str = "/tmp/hello.sock";
const FROM_THE_CHILD: &[u8] = b"written by the child";

/// A control message carrying one descriptor (`SCM_RIGHTS`): header, then
/// the descriptor, padded.
#[repr(C)]
struct OneFd {
    length: usize,
    level: libc::c_int,
    kind: libc::c_int,
    fd: libc::c_int,
    pad: libc::c_int,
}

/// Pseudo-terminals, as a terminal emulator uses them: typing reaches
/// the program with echo, its output comes back with `\r\n`, the window
/// size and the foreground group are kept, and the output ends when no
/// program holds the terminal any more.
fn pseudo_terminal(check: &mut dyn FnMut(bool, &str)) {
    use std::os::fd::{FromRawFd, OwnedFd};
    let (mut controller, mut terminal) = (-1, -1);
    let opened = unsafe {
        libc::openpty(
            &mut controller,
            &mut terminal,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    } == 0;
    check(opened, "pty: open a pair");
    if !opened {
        return;
    }
    let read = |fd: i32| {
        let mut buffer = [0u8; 256];
        let n = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        buffer[..n.max(0) as usize].to_vec()
    };
    let write =
        |fd: i32, bytes: &[u8]| unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
    unsafe {
        check(
            libc::isatty(terminal) == 1,
            "pty: the terminal end is a terminal",
        );
        let size = libc::winsize {
            ws_row: 30,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let mut seen: libc::winsize = std::mem::zeroed();
        let sized = libc::ioctl(controller, libc::TIOCSWINSZ, &size) == 0
            && libc::ioctl(terminal, libc::TIOCGWINSZ, &mut seen) == 0;
        check(
            sized && seen.ws_row == 30 && seen.ws_col == 100,
            "pty: the program sees the window's size",
        );
        let group = libc::getpgrp();
        check(
            libc::tcsetpgrp(terminal, group) == 0 && libc::tcgetpgrp(terminal) == group,
            "pty: the foreground process group",
        );
    }
    write(controller, b"hi\r");
    check(read(controller) == b"hi\r\n", "pty: typing is echoed");
    check(read(terminal) == b"hi\n", "pty: the program reads the line");
    write(terminal, b"out\n");
    check(
        read(controller) == b"out\r\n",
        "pty: output gets carriage returns",
    );

    // A child with the terminal as its standard output; then nobody holds
    // the terminal end, and the output ends.
    let terminal = unsafe { OwnedFd::from_raw_fd(terminal) };
    let child = terminal.try_clone().and_then(|out| {
        std::process::Command::new("/bin/hello")
            .arg("child")
            .stdout(std::process::Stdio::from(out))
            .spawn()
    });
    drop(terminal);
    match child {
        Ok(mut child) => {
            let mut output = Vec::new();
            loop {
                let chunk = read(controller);
                if chunk.is_empty() {
                    break;
                }
                output.extend(chunk);
            }
            let _ = child.wait();
            check(
                output == b"child here\r\n",
                "pty: a child's output, then the end when it is gone",
            );
        }
        Err(error) => check(false, &format!("pty: start a child: {error}")),
    }
    unsafe { libc::close(controller) };
}

/// Run by `main` as a second process: connects to its socket and passes it
/// a memory file with something in it, as a Wayland client passes buffers.
fn unix_peer() -> i32 {
    use std::os::unix::net::UnixStream;
    let Ok(mut stream) = UnixStream::connect(SOCKET_NAME) else {
        return 10;
    };
    unsafe {
        let fd = memfd_create(c"peer".as_ptr(), 0);
        if fd < 0 || libc::ftruncate(fd, 4096) != 0 {
            return 11;
        }
        let map = libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        );
        if map == libc::MAP_FAILED {
            return 12;
        }
        std::ptr::copy_nonoverlapping(FROM_THE_CHILD.as_ptr(), map.cast(), FROM_THE_CHILD.len());
        let mut byte = *b"x";
        let mut iov = libc::iovec {
            iov_base: byte.as_mut_ptr().cast(),
            iov_len: 1,
        };
        let mut control = OneFd {
            length: std::mem::size_of::<usize>() + 2 * std::mem::size_of::<libc::c_int>() + 4,
            level: libc::SOL_SOCKET,
            kind: libc::SCM_RIGHTS,
            fd,
            pad: 0,
        };
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = (&raw mut control).cast();
        msg.msg_controllen = std::mem::size_of::<OneFd>() as _;
        use std::os::fd::AsRawFd;
        if libc::sendmsg(stream.as_raw_fd(), &msg, 0) != 1 {
            return 13;
        }
    }
    // Waits for the parent's answer: the end of the stream would mean it
    // failed.
    let mut answer = [0u8; 2];
    if stream.read_exact(&mut answer).is_err() || &answer != b"ok" {
        return 14;
    }
    0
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
        Some("unix-peer") => std::process::exit(unix_peer()),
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
        check(
            libc::poll(&mut entry, 1, 0) == 0,
            "poll: an empty pipe is not ready",
        );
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

    pseudo_terminal(&mut check);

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

    // Unix domain sockets, between two processes, with a memory file
    // passed along: what Wayland does.
    {
        use std::os::fd::AsRawFd;
        use std::os::unix::net::{UnixListener, UnixStream};
        let listener = UnixListener::bind(SOCKET_NAME);
        check(listener.is_ok(), "unix: bind and listen");
        let peer = std::process::Command::new("/bin/hello")
            .arg("unix-peer")
            .spawn();
        if let (Ok(listener), Ok(mut peer)) = (listener, peer) {
            let accepted = listener.accept();
            check(
                accepted.is_ok(),
                "unix: accept a connection from another process",
            );
            if let Ok((mut stream, _)) = accepted {
                let (got, passed) = unsafe {
                    let mut byte = [0u8; 1];
                    let mut iov = libc::iovec {
                        iov_base: byte.as_mut_ptr().cast(),
                        iov_len: 1,
                    };
                    let mut control: OneFd = std::mem::zeroed();
                    let mut msg: libc::msghdr = std::mem::zeroed();
                    msg.msg_iov = &mut iov;
                    msg.msg_iovlen = 1;
                    msg.msg_control = (&raw mut control).cast();
                    msg.msg_controllen = std::mem::size_of::<OneFd>() as _;
                    let n = libc::recvmsg(stream.as_raw_fd(), &mut msg, 0);
                    let passed = (msg.msg_controllen > 0 && control.kind == libc::SCM_RIGHTS)
                        .then_some(control.fd);
                    (n == 1 && byte == *b"x", passed)
                };
                check(
                    got && passed.is_some(),
                    "unix: a descriptor arrives with the data",
                );
                let shared = passed.is_some_and(|fd| unsafe {
                    let map = libc::mmap(
                        std::ptr::null_mut(),
                        4096,
                        libc::PROT_READ,
                        libc::MAP_SHARED,
                        fd,
                        0,
                    );
                    map != libc::MAP_FAILED
                        && std::slice::from_raw_parts(map.cast::<u8>(), FROM_THE_CHILD.len())
                            == FROM_THE_CHILD
                });
                check(
                    shared,
                    "unix: the passed memory file holds what the other process wrote",
                );
                if let Some(fd) = passed {
                    unsafe { libc::close(fd) };
                }
                let _ = stream.write_all(b"ok");
            }
            check(
                peer.wait().is_ok_and(|status| status.code() == Some(0)),
                "unix: the other process finished well",
            );
        }
        let _ = std::fs::remove_file(SOCKET_NAME);
        // A client gone before its connection is accepted (a program that
        // crashed right after connecting): the accept still gets it, and
        // reads the end.
        if let Ok(listener) = UnixListener::bind(SOCKET_NAME) {
            drop(UnixStream::connect(SOCKET_NAME));
            let ended = listener.accept().is_ok_and(|(mut stream, _)| {
                let mut rest = Vec::new();
                stream.read_to_end(&mut rest).is_ok_and(|n| n == 0)
            });
            check(
                ended,
                "unix: a connection whose client left is accepted, and ends",
            );
            let again = UnixStream::connect(SOCKET_NAME).is_ok() && listener.accept().is_ok();
            check(again, "unix: connections work after a client left early");
        }
        let _ = std::fs::remove_file(SOCKET_NAME);
        let pair = UnixStream::pair();
        let paired = pair.is_ok_and(|(mut a, mut b)| {
            let mut got = [0u8; 4];
            a.write_all(b"pair").is_ok() && b.read_exact(&mut got).is_ok() && &got == b"pair"
        });
        check(paired, "unix: socketpair");
        if let Ok((mut a, b)) = UnixStream::pair() {
            unsafe {
                let epoll = libc::epoll_create1(0);
                let mut event: libc::epoll_event = std::mem::zeroed();
                event.events = libc::EPOLLIN as u32;
                libc::epoll_ctl(epoll, libc::EPOLL_CTL_ADD, b.as_raw_fd(), &mut event);
                let mut events: [libc::epoll_event; 1] = std::mem::zeroed();
                let quiet = libc::epoll_wait(epoll, events.as_mut_ptr(), 1, 0) == 0;
                let _ = a.write_all(b"!");
                let ready = libc::epoll_wait(epoll, events.as_mut_ptr(), 1, 1000) == 1;
                check(quiet && ready, "unix: epoll sees data arrive");
                libc::close(epoll);
            }
        }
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

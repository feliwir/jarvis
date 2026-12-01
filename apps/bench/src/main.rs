//! bench: how fast the system does common things, on one processor and on
//! many. Only `std`, so the same program runs on Jarvis and on Linux and
//! the numbers compare.
//!
//! - compute: independent arithmetic per thread; should scale linearly
//! - memory: each thread sums its own buffer; levels off at the memory
//!   bandwidth
//! - ping-pong: two threads wake each other through a mutex and a
//!   condition variable; a round trip is two sleeps and two wake-ups
//! - barrier: all threads meet at a barrier over and over, as the threads
//!   of a parallel program do between steps
//! - mutex: all threads increment one counter under a mutex
//! - spawn: start and join a thread that does nothing
//! - stat, read: file metadata and reading a 1 MiB file from /tmp
//!
//! `bench [seconds per test]`, default 1.

use std::hint::black_box;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Memory the memory test reads, split among its threads: far more than
/// any cache.
const MEMORY_BYTES: usize = 1 << 30;

fn thread_counts() -> Vec<usize> {
    let max = std::thread::available_parallelism().map_or(1, |n| n.get());
    [1, 2, 4, 8, 16].into_iter().filter(|&n| n <= max).collect()
}

/// Runs `work` on `threads` threads until `run` has passed; each returns
/// how much it did. Returns the total per second.
fn parallel(
    threads: usize,
    run: Duration,
    setup: impl Fn(usize) -> Box<dyn FnOnce(&AtomicBool) -> u64 + Send> + Sync,
) -> f64 {
    let stop = Arc::new(AtomicBool::new(false));
    let start = Arc::new(Barrier::new(threads + 1));
    let handles: Vec<_> = (0..threads)
        .map(|index| {
            let work = setup(index);
            let (stop, start) = (stop.clone(), start.clone());
            std::thread::spawn(move || {
                start.wait();
                work(&stop)
            })
        })
        .collect();
    start.wait();
    let began = Instant::now();
    std::thread::sleep(run);
    stop.store(true, Ordering::Relaxed);
    let done: u64 = handles.into_iter().map(|h| h.join().unwrap()).sum();
    done as f64 / began.elapsed().as_secs_f64()
}

fn compute(threads: usize, run: Duration) -> f64 {
    parallel(threads, run, |seed| {
        Box::new(move |stop: &AtomicBool| {
            let mut x = seed as u64 + 0x9e37_79b9_7f4a_7c15;
            let mut done = 0;
            while !stop.load(Ordering::Relaxed) {
                for _ in 0..100_000 {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                }
                done += 100_000;
            }
            black_box(x);
            done
        })
    })
}

fn memory(threads: usize, run: Duration) -> f64 {
    let share = MEMORY_BYTES / threads;
    parallel(threads, run, |seed| {
        let buffer = vec![seed as u64 + 1; share / 8];
        Box::new(move |stop: &AtomicBool| {
            let mut bytes = 0;
            while !stop.load(Ordering::Relaxed) {
                black_box(buffer.iter().fold(0u64, |a, &b| a.wrapping_add(b)));
                bytes += share as u64;
            }
            bytes
        })
    })
}

fn barrier(threads: usize, run: Duration) -> f64 {
    let barrier = Arc::new(Barrier::new(threads));
    let rounds = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let leave = Arc::new(AtomicBool::new(false));
    let began = Instant::now();
    let handles: Vec<_> = (0..threads)
        .map(|index| {
            let (barrier, rounds, stop, leave) =
                (barrier.clone(), rounds.clone(), stop.clone(), leave.clone());
            std::thread::spawn(move || {
                loop {
                    // Thread 0 decides for all; the others read the
                    // decision between the two barriers, before it can
                    // change again.
                    if index == 0 {
                        leave.store(stop.load(Ordering::Relaxed), Ordering::Relaxed);
                    }
                    barrier.wait();
                    if leave.load(Ordering::Relaxed) {
                        break;
                    }
                    if index == 0 {
                        rounds.fetch_add(1, Ordering::Relaxed);
                    }
                    barrier.wait();
                }
            })
        })
        .collect();
    std::thread::sleep(run);
    stop.store(true, Ordering::Relaxed);
    handles.into_iter().for_each(|h| h.join().unwrap());
    // Two barriers per round.
    rounds.load(Ordering::Relaxed) as f64 * 2.0 / began.elapsed().as_secs_f64()
}

fn mutex(threads: usize, run: Duration) -> f64 {
    let counter = Arc::new(Mutex::new(0u64));
    parallel(threads, run, |_| {
        let counter = counter.clone();
        Box::new(move |stop: &AtomicBool| {
            let mut done = 0;
            while !stop.load(Ordering::Relaxed) {
                for _ in 0..100 {
                    *counter.lock().unwrap() += 1;
                }
                done += 100;
            }
            done
        })
    })
}

fn ping_pong(run: Duration) -> f64 {
    let state = Arc::new((Mutex::new(false), Condvar::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let other = {
        let (state, stop) = (state.clone(), stop.clone());
        std::thread::spawn(move || {
            let (turn, changed) = &*state;
            let mut ours = turn.lock().unwrap();
            loop {
                while !*ours {
                    ours = changed.wait(ours).unwrap();
                }
                *ours = false;
                changed.notify_one();
                if stop.load(Ordering::Relaxed) {
                    return;
                }
            }
        })
    };
    let (turn, changed) = &*state;
    let began = Instant::now();
    let mut trips = 0u64;
    let mut ours = turn.lock().unwrap();
    while began.elapsed() < run {
        *ours = true;
        changed.notify_one();
        while *ours {
            ours = changed.wait(ours).unwrap();
        }
        trips += 1;
    }
    stop.store(true, Ordering::Relaxed);
    *ours = true;
    changed.notify_one();
    drop(ours);
    other.join().unwrap();
    trips as f64 / began.elapsed().as_secs_f64()
}

/// Calls `op` repeatedly for `run`; returns calls per second.
fn repeat(run: Duration, mut op: impl FnMut()) -> f64 {
    let began = Instant::now();
    let mut calls = 0u64;
    while began.elapsed() < run {
        for _ in 0..10 {
            op();
        }
        calls += 10;
    }
    calls as f64 / began.elapsed().as_secs_f64()
}

fn line(test: &str, threads: usize, value: String, scaling: Option<f64>) {
    let scaling = scaling.map_or(String::new(), |s| format!("{s:6.2}x"));
    println!("{test:<10} {threads:>3}  {value:>24}  {scaling}");
}

fn main() {
    let seconds: f64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(1.0);
    let run = Duration::from_secs_f64(seconds);
    let counts = thread_counts();
    println!("test   threads                    result  vs 1 thread");

    let mut one = 0.0;
    for &n in &counts {
        let rate = compute(n, run);
        if n == 1 {
            one = rate;
        }
        line(
            "compute",
            n,
            format!("{:.0} M steps/s", rate / 1e6),
            Some(rate / one),
        );
    }
    for &n in &counts {
        let rate = memory(n, run);
        if n == 1 {
            one = rate;
        }
        line(
            "memory",
            n,
            format!("{:.1} GB/s", rate / 1e9),
            Some(rate / one),
        );
    }
    for &n in counts.iter().filter(|&&n| n > 1) {
        let rate = barrier(n, run);
        line("barrier", n, format!("{:.2} µs each", 1e6 / rate), None);
    }
    for &n in &counts {
        let rate = mutex(n, run);
        if n == 1 {
            one = rate;
        }
        line(
            "mutex",
            n,
            format!("{:.1} M locks/s", rate / 1e6),
            Some(rate / one),
        );
    }
    let trips = ping_pong(run);
    line(
        "ping-pong",
        2,
        format!("{:.2} µs per round trip", 1e6 / trips),
        None,
    );
    let spawns = repeat(run, || std::thread::spawn(|| {}).join().unwrap());
    line("spawn", 1, format!("{:.1} µs each", 1e6 / spawns), None);

    let stats = repeat(run, || {
        black_box(std::fs::metadata("/").unwrap());
    });
    line("stat", 1, format!("{:.2} µs each", 1e6 / stats), None);
    let path = "/tmp/bench-read";
    if std::fs::write(path, vec![7u8; 1 << 20]).is_ok() {
        let reads = repeat(run, || {
            black_box(std::fs::read(path).unwrap());
        });
        line("read", 1, format!("{:.0} MB/s (1 MiB file)", reads), None);
        let _ = std::fs::remove_file(path);
    }
}

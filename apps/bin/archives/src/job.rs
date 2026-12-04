//! Work that takes long (reading, extracting, packing) runs on a thread
//! of its own; the window reads how far it got and may stop it.

use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// How far work got, shared between the work and the window.
#[derive(Default)]
pub struct Progress {
    /// Done so far, and how much there is (0: not known yet), in bytes.
    pub done: AtomicU64,
    pub total: AtomicU64,
    /// Asked to stop.
    pub cancel: AtomicBool,
    /// What it is working on (a name inside the archive).
    pub current: Mutex<String>,
}

/// The error stopped work ends with.
pub const CANCELLED: &str = "stopped";

impl Progress {
    pub fn add(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// An error if asked to stop.
    pub fn check(&self) -> Result<(), String> {
        if self.cancelled() {
            Err(CANCELLED.into())
        } else {
            Ok(())
        }
    }

    pub fn working_on(&self, name: &str) {
        if let Ok(mut current) = self.current.lock() {
            current.clear();
            current.push_str(name);
        }
    }

    /// Done, from 0 to 1, if the total is known.
    pub fn fraction(&self) -> Option<f64> {
        let total = self.total.load(Ordering::Relaxed);
        (total > 0).then(|| (self.done.load(Ordering::Relaxed) as f64 / total as f64).min(1.0))
    }
}

/// Work under way on its thread.
pub struct Job<T> {
    pub progress: Arc<Progress>,
    handle: Option<JoinHandle<Result<T, String>>>,
}

impl<T: Send + 'static> Job<T> {
    pub fn start(work: impl FnOnce(&Progress) -> Result<T, String> + Send + 'static) -> Self {
        let progress = Arc::new(Progress::default());
        let shared = progress.clone();
        let handle = std::thread::spawn(move || work(&shared));
        Job {
            progress,
            handle: Some(handle),
        }
    }

    /// Its result once it ended.
    pub fn finished(&mut self) -> Option<Result<T, String>> {
        if !self.handle.as_ref()?.is_finished() {
            return None;
        }
        let handle = self.handle.take()?;
        Some(
            handle
                .join()
                .unwrap_or_else(|_| Err("the work ended with an error in this program".into())),
        )
    }

    /// Waits for it to end (for tests and the command line).
    pub fn wait(mut self) -> Result<T, String> {
        let handle = self.handle.take().expect("not yet waited for");
        handle
            .join()
            .unwrap_or_else(|_| Err("the work ended with an error in this program".into()))
    }
}

/// Counts what is read through it into the progress, and fails once the
/// work is asked to stop.
pub struct Counted<'a, R> {
    pub inner: R,
    pub progress: &'a Progress,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.progress.cancelled() {
            return Err(io::Error::other(CANCELLED));
        }
        let n = self.inner.read(buffer)?;
        self.progress.add(n as u64);
        Ok(n)
    }
}

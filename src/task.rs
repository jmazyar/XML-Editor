//! Work in the background that has a result.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

struct Shared<T> {
    done: AtomicU64,
    cancel: AtomicBool,
    result: Mutex<Option<io::Result<T>>>,
}

/// Dropping it stops the work.
pub struct Task<T> {
    shared: Arc<Shared<T>>,
    all: u64,
}

impl<T: Send + 'static> Task<T> {
    /// `work` is given the function for its progress, up to `all`. It returns
    /// false when the work should stop.
    pub fn start(
        all: u64,
        work: impl FnOnce(&mut dyn FnMut(u64) -> bool) -> io::Result<T> + Send + 'static,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            done: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
            result: Mutex::new(None),
        });
        let to = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("task".into())
            .spawn(move || {
                let result = work(&mut |done| {
                    to.done.store(done, Ordering::Relaxed);
                    !to.cancel.load(Ordering::Relaxed)
                });
                *to.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
            })?;
        Ok(Self { shared, all })
    }

    pub fn progress(&self) -> f32 {
        let done = self.shared.done.load(Ordering::Relaxed);
        (done as f64 / self.all.max(1) as f64) as f32
    }

    /// The result, once.
    pub fn take(&self) -> Option<io::Result<T>> {
        let mut result = self.shared.result.lock().unwrap_or_else(|e| e.into_inner());
        result.take()
    }
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }
}

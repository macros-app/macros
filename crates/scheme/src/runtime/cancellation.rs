use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Lock-free readable, thread-safe cancellation token shared between the host UI thread (`C-g`)
/// and a running Scheme VM + ARM64 JIT loop.
///
/// The underlying `AtomicU64` address is also exposed via `flag_ptr()` so AArch64 JIT loop
/// back-edges can poll cancellation in a single hardware-atomic load with virtually zero overhead.
#[derive(Clone, Debug)]
pub struct CancellationToken {
    flag: Arc<AtomicU64>,
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancellationToken {
    pub fn new() -> Self {
        Self {
            flag: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Signals cancellation immediately. Safe to call from any thread (e.g., editor UI `C-g`).
    pub fn cancel(&self) {
        self.flag.store(1, Ordering::Release);
    }

    /// Clears a previous cancellation before starting a fresh evaluation.
    pub fn reset(&self) {
        self.flag.store(0, Ordering::Release);
    }

    /// Lock-free check of the cancellation flag.
    #[inline(always)]
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed) != 0
    }

    /// Raw pointer to the aligned 64-bit atomic flag for ARM64 JIT back-edge polling.
    #[inline(always)]
    pub fn flag_ptr(&self) -> *const u64 {
        self.flag.as_ptr() as *const u64
    }
}

//! Native OS sleep prevention for unattended scheduled delivery windows.
//!
//! On Windows, `SetThreadExecutionState` is thread-local, so we own a single
//! lightweight OS thread that applies and releases `ES_SYSTEM_REQUIRED` reliably
//! even when async Tokio tasks migrate across worker threads. On non-Windows
//! platforms this provides a clean atomic state stub.
//!
//! [`RefCountedPowerBlocker`] multiplexes multiple concurrent accounts onto ONE
//! OS `"kura-power-guard"` thread, activating sleep prevention on `0 -> 1` and
//! releasing it only when the last active account drops back `1 -> 0`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

#[cfg(windows)]
mod imp {
    use std::sync::mpsc::{self, Sender};
    use std::thread;

    const ES_CONTINUOUS: u32 = 0x8000_0000;
    const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetThreadExecutionState(es_flags: u32) -> u32;
    }

    pub struct PlatformBlocker {
        tx: Option<Sender<bool>>,
    }

    impl PlatformBlocker {
        pub fn new() -> Self {
            let (tx, rx) = mpsc::channel::<bool>();
            let spawned = thread::Builder::new()
                .name("kura-power-guard".into())
                .spawn(move || {
                    let mut currently_awake = false;
                    while let Ok(prevent_sleep) = rx.recv() {
                        if prevent_sleep && !currently_awake {
                            // SAFETY: SetThreadExecutionState takes a bitmask u32 and has no pointer arguments.
                            let prev = unsafe {
                                SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)
                            };
                            if prev != 0 {
                                currently_awake = true;
                            }
                        } else if !prevent_sleep && currently_awake {
                            // SAFETY: Resets only this thread's execution state back to normal.
                            unsafe {
                                SetThreadExecutionState(ES_CONTINUOUS);
                            }
                            currently_awake = false;
                        }
                    }
                    if currently_awake {
                        // SAFETY: Ensure execution state is always cleared before the thread exits.
                        unsafe {
                            SetThreadExecutionState(ES_CONTINUOUS);
                        }
                    }
                });
            Self {
                tx: spawned.ok().map(|_| tx),
            }
        }

        pub fn set_active(&self, active: bool) {
            if let Some(tx) = &self.tx {
                let _ = tx.send(active);
            }
        }
    }

    impl Drop for PlatformBlocker {
        fn drop(&mut self) {
            if let Some(tx) = self.tx.take() {
                let _ = tx.send(false);
                // Dropping tx terminates the worker loop and clears thread state.
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub struct PlatformBlocker;

    impl PlatformBlocker {
        pub fn new() -> Self {
            Self
        }

        pub fn set_active(&self, _active: bool) {}
    }
}

/// Thread-safe handle that prevents OS sleep while enabled and unpaused.
#[derive(Clone)]
pub struct PowerBlocker {
    active: Arc<AtomicBool>,
    inner: Arc<imp::PlatformBlocker>,
}

impl Default for PowerBlocker {
    fn default() -> Self {
        Self::new()
    }
}

impl PowerBlocker {
    pub fn new() -> Self {
        Self {
            active: Arc::new(AtomicBool::new(false)),
            inner: Arc::new(imp::PlatformBlocker::new()),
        }
    }

    pub fn set_active(&self, prevent_sleep: bool) {
        let prev = self.active.swap(prevent_sleep, Ordering::SeqCst);
        if prev != prevent_sleep {
            self.inner.set_active(prevent_sleep);
        }
    }

    pub fn enable(&self) {
        self.set_active(true);
    }

    pub fn disable(&self) {
        self.set_active(false);
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }
}

/// Shared refcounted sleep blocker allowing multiple accounts to share a single
/// OS `"kura-power-guard"` thread without stepping on each other's state.
#[derive(Clone)]
pub struct RefCountedPowerBlocker {
    count: Arc<AtomicUsize>,
    blocker: PowerBlocker,
}

impl Default for RefCountedPowerBlocker {
    fn default() -> Self {
        Self::new()
    }
}

impl RefCountedPowerBlocker {
    pub fn new() -> Self {
        Self {
            count: Arc::new(AtomicUsize::new(0)),
            blocker: PowerBlocker::new(),
        }
    }

    /// Increment refcount and enable OS sleep prevention on `0 -> 1`.
    pub fn acquire(&self) {
        let prev = self.count.fetch_add(1, Ordering::SeqCst);
        if prev == 0 {
            self.blocker.enable();
        }
    }

    /// Decrement refcount and release OS sleep prevention on `1 -> 0`.
    pub fn release(&self) {
        let mut current = self.count.load(Ordering::SeqCst);
        loop {
            if current == 0 {
                return;
            }
            match self.count.compare_exchange(
                current,
                current - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(1) => {
                    self.blocker.disable();
                    return;
                }
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }

    /// Create an idempotent per-account lease bound to this shared blocker.
    pub fn lease(&self) -> PowerLease {
        PowerLease {
            inner: Arc::new(PowerLeaseInner {
                shared: self.clone(),
                held: AtomicBool::new(false),
            }),
        }
    }

    pub fn ref_count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    pub fn is_active(&self) -> bool {
        self.blocker.is_active()
    }
}

struct PowerLeaseInner {
    shared: RefCountedPowerBlocker,
    held: AtomicBool,
}

impl Drop for PowerLeaseInner {
    fn drop(&mut self) {
        if self.held.swap(false, Ordering::SeqCst) {
            self.shared.release();
        }
    }
}

/// Idempotent per-account lease onto a [`RefCountedPowerBlocker`].
/// Releases automatically when the last clone drops.
#[derive(Clone)]
pub struct PowerLease {
    inner: Arc<PowerLeaseInner>,
}

impl PowerLease {
    pub fn set_active(&self, active: bool) {
        if active {
            if !self.inner.held.swap(true, Ordering::SeqCst) {
                self.inner.shared.acquire();
            }
        } else if self.inner.held.swap(false, Ordering::SeqCst) {
            self.inner.shared.release();
        }
    }

    pub fn disable(&self) {
        self.set_active(false);
    }

    pub fn is_active(&self) -> bool {
        self.inner.held.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_blocker_toggles_cleanly() {
        let blocker = PowerBlocker::new();
        assert!(!blocker.is_active());
        blocker.enable();
        assert!(blocker.is_active());
        blocker.enable();
        assert!(blocker.is_active());
        blocker.disable();
        assert!(!blocker.is_active());
    }

    #[test]
    fn refcounted_blocker_tracks_multiple_accounts_idempotently() {
        let shared = RefCountedPowerBlocker::new();
        let lease_a = shared.lease();
        let lease_b = shared.lease();

        assert_eq!(shared.ref_count(), 0);
        assert!(!shared.is_active());

        // Double enable on same lease only increments once.
        lease_a.set_active(true);
        lease_a.set_active(true);
        assert_eq!(shared.ref_count(), 1);
        assert!(shared.is_active());

        lease_b.set_active(true);
        assert_eq!(shared.ref_count(), 2);
        assert!(shared.is_active());

        // Disabling A must keep sleep prevention active for B.
        lease_a.set_active(false);
        lease_a.set_active(false);
        assert_eq!(shared.ref_count(), 1);
        assert!(shared.is_active());

        lease_b.disable();
        assert_eq!(shared.ref_count(), 0);
        assert!(!shared.is_active());
    }
}

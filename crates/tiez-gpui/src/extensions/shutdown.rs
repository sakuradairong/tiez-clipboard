//! Exit drain for the extension host.
//!
//! Stage 3A calls this from its shutdown thread. The GPUI UI thread must not
//! call [`wait_for_drain`]. This module never cancels cloud sync, OCR, or a
//! transfer write that has already started.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// 3A's exit recovery waits this long. A timeout is not a successful drain.
///
/// Desktop exit and update restart use this single shared budget.
#[allow(dead_code)]
pub const EXIT_DRAIN_TIMEOUT: Duration = Duration::from_secs(8);

static REQUESTED: AtomicBool = AtomicBool::new(false);
static ATTEMPT: AtomicU64 = AtomicU64::new(0);
static CLOUD: AtomicUsize = AtomicUsize::new(0);
static OCR: AtomicUsize = AtomicUsize::new(0);
static TRANSFER: AtomicUsize = AtomicUsize::new(0);
static OTHER: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteKind {
    Cloud,
    Ocr,
    Transfer,
    Other,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrainSnapshot {
    pub shutdown_requested: bool,
    pub cloud: usize,
    pub ocr: usize,
    pub transfer: usize,
    pub other: usize,
}

impl DrainSnapshot {
    /// True only after shutdown was requested and every tracked write finished.
    #[allow(dead_code)]
    pub fn ready_for_core_barrier(self) -> bool {
        self.shutdown_requested && self.cloud == 0 && self.ocr == 0 && self.transfer == 0 && self.other == 0
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainOutcome {
    /// 3A may start the Core write barrier.
    Ready,
    /// Not ready. The in-flight cloud, OCR, and transfer calls were left running.
    StillRunning(DrainSnapshot),
}

pub struct OpsGuard {
    kind: WriteKind,
}

pub struct TransferWriteGuard;

impl Drop for OpsGuard {
    fn drop(&mut self) {
        bump(self.kind, false);
    }
}

impl Drop for TransferWriteGuard {
    fn drop(&mut self) {
        bump(WriteKind::Transfer, false);
    }
}

pub fn requested() -> bool {
    REQUESTED.load(Ordering::SeqCst)
}

/// Stop new extension work. In-flight writes keep running. This does not block.
#[allow(dead_code)]
pub fn begin_shutdown() -> u64 {
    let attempt = ATTEMPT.fetch_add(1, Ordering::SeqCst) + 1;
    REQUESTED.store(true, Ordering::SeqCst);
    crate::mqtt::reload();
    attempt
}

pub fn is_current(attempt: u64) -> bool {
    requested() && ATTEMPT.load(Ordering::SeqCst) == attempt
}

/// Reopen admission without cancelling in-flight work. A stale recovery
/// must never reopen a newer shutdown attempt.
pub fn resume_after_shutdown(attempt: u64) {
    if ATTEMPT.load(Ordering::SeqCst) == attempt {
        REQUESTED.store(false, Ordering::SeqCst);
        crate::mqtt::reload();
    }
}

/// Atomic loads only. Safe to call from any thread, including the UI thread.
#[allow(dead_code)]
pub fn poll_drain() -> DrainSnapshot {
    DrainSnapshot {
        shutdown_requested: requested(),
        cloud: CLOUD.load(Ordering::SeqCst),
        ocr: OCR.load(Ordering::SeqCst),
        transfer: TRANSFER.load(Ordering::SeqCst),
        other: OTHER.load(Ordering::SeqCst),
    }
}

/// Block the calling thread until the drain is ready or `timeout` elapses.
///
/// Call this from 3A's shutdown thread. Do not call it on the GPUI UI thread.
/// On timeout the result is [`DrainOutcome::StillRunning`] and nothing is cancelled.
#[allow(dead_code)]
pub fn wait_for_drain(timeout: Duration) -> DrainOutcome {
    if !requested() {
        return DrainOutcome::StillRunning(poll_drain());
    }
    let started = Instant::now();
    loop {
        let snapshot = poll_drain();
        if snapshot.ready_for_core_barrier() {
            return DrainOutcome::Ready;
        }
        if started.elapsed() >= timeout {
            let snapshot = poll_drain();
            if snapshot.ready_for_core_barrier() {
                return DrainOutcome::Ready;
            }
            return DrainOutcome::StillRunning(snapshot);
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Reserve a write slot. Returns `None` once shutdown has been requested,
/// without starting the write.
pub fn try_enter(kind: WriteKind) -> Option<OpsGuard> {
    if requested() {
        return None;
    }
    bump(kind, true);
    if requested() {
        bump(kind, false);
        return None;
    }
    Some(OpsGuard { kind })
}

/// Count a transfer write that has already been accepted. Shutdown does not cancel it.
pub fn enter_transfer_write() -> TransferWriteGuard {
    bump(WriteKind::Transfer, true);
    TransferWriteGuard
}

fn counter(kind: WriteKind) -> &'static AtomicUsize {
    match kind {
        WriteKind::Cloud => &CLOUD,
        WriteKind::Ocr => &OCR,
        WriteKind::Transfer => &TRANSFER,
        WriteKind::Other => &OTHER,
    }
}

fn bump(kind: WriteKind, up: bool) {
    let cell = counter(kind);
    if up {
        cell.fetch_add(1, Ordering::SeqCst);
    } else {
        cell.fetch_sub(1, Ordering::SeqCst);
    }
}

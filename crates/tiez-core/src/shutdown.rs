//! Bounded write barrier for native hosts. This does not stop host-owned
//! cloud/OCR tasks; the host must drain those before calling this method.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct WriteLifecycle {
    closing: AtomicBool,
    active: AtomicUsize,
}

pub(crate) struct WriteGuard(Arc<WriteLifecycle>);

impl Drop for WriteGuard {
    fn drop(&mut self) { self.0.active.fetch_sub(1, Ordering::SeqCst); }
}

impl WriteLifecycle {
    #[cfg(not(feature = "portable"))]
    pub(crate) fn has_active_work(&self) -> bool {
        self.active.load(Ordering::Acquire) != 0
    }

    pub(crate) fn begin(self: &Arc<Self>) -> Option<WriteGuard> {
        self.active.fetch_add(1, Ordering::SeqCst);
        let guard = WriteGuard(self.clone());
        if self.closing.load(Ordering::SeqCst) { return None; }
        Some(guard)
    }
}

impl crate::Core {
    pub(crate) fn begin_capture(&self) -> Option<WriteGuard> {
        self.shutdown.begin()
    }

    /// Call after draining host operations and pausing native capture. Blocks
    /// new pipelines, waits in-flight pipelines/alignment/encryption, then
    /// checks SQLite's transaction state and attempts a nonblocking WAL checkpoint.
    /// Success is not a guarantee about separately spawned host services.
    pub fn flush_pending_writes(&self, timeout: Duration) -> Result<(), String> {
        self.shutdown.closing.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + timeout;
        while self.shutdown.active.load(Ordering::SeqCst) != 0
            || !self.alignment_completed.load(Ordering::Acquire)
        {
            if Instant::now() >= deadline { return Err("剪贴板管线或数据库后台任务仍在写入".into()); }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.encryption.flush(deadline.saturating_duration_since(Instant::now()))?;
        loop {
            match self.db.conn.try_lock() {
                Ok(conn) => {
                    if !conn.is_autocommit() { return Err("数据库仍有未提交事务".into()); }
                    // WAL is already durable without a successful full checkpoint.
                    let _: (i32, i32, i32) = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    }).map_err(|e| e.to_string())?;
                    return Ok(());
                }
                Err(std::sync::TryLockError::Poisoned(_)) => return Err("数据库锁已损坏".into()),
                Err(std::sync::TryLockError::WouldBlock) => {}
            }
            if Instant::now() >= deadline { return Err("等待数据库写入收尾超时".into()); }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Reopen capture after a cancelled/failed host shutdown attempt.
    pub fn resume_after_shutdown(&self) {
        self.shutdown.closing.store(false, Ordering::SeqCst);
    }
}

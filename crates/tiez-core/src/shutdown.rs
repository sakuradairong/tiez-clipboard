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
    pub(crate) fn closing(&self) -> bool {
        self.closing.load(Ordering::Acquire)
    }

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
        self.drain_writes(timeout, false)
    }

    /// An installer must not proceed if an outside reader or a checkpoint
    /// error prevented a confirmed WAL flush. Ordinary exit retains WAL safety.
    pub fn flush_for_update(&self, timeout: Duration) -> Result<(), String> {
        self.drain_writes(timeout, true)
    }

    fn drain_writes(&self, timeout: Duration, require_checkpoint: bool) -> Result<(), String> {
        self.shutdown.closing.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + timeout;
        while self.shutdown.active.load(Ordering::SeqCst) != 0
            || !self.alignment_completed.load(Ordering::Acquire)
        {
            if Instant::now() >= deadline { return Err("剪贴板管线或数据库后台任务仍在写入".into()); }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.encryption.flush(deadline.saturating_duration_since(Instant::now()))?;
        self.db.repo.index.drain(&self.db, deadline);
        loop {
            match self.db.conn.try_lock() {
                Ok(conn) => {
                    if !conn.is_autocommit() { return Err("数据库仍有未提交事务".into()); }
                    // No other host writer is admitted here. A busy reader
                    // invalidates acceleration, never the history transaction.
                    let (busy, frames, written): (i32, i32, i32) = conn.query_row(
                        "PRAGMA main.wal_checkpoint(PASSIVE)", [], |row| {
                            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                        },
                    ).map_err(|_| "数据库检查点写入失败".to_string())?;
                    let checkpointed = if busy == 0 && frames == written && frames >= 0 && Instant::now() < deadline {
                        // TRUNCATE otherwise inherits the connection's usual
                        // busy timeout, which can exceed the remaining budget.
                        let previous: u32 = conn.pragma_query_value(None, "busy_timeout", |r| r.get(0))
                            .map_err(|_| "无法确认数据库等待时间。".to_string())?;
                        conn.busy_timeout(Duration::ZERO).map_err(|_| "无法设置检查点等待时间。".to_string())?;
                        let done = conn.query_row("PRAGMA main.wal_checkpoint(TRUNCATE)", [],
                            |row| Ok((row.get::<_, i32>(0)?, row.get::<_, i32>(1)?, row.get::<_, i32>(2)?)))
                            .is_ok_and(|values| values == (0, 0, 0));
                        conn.busy_timeout(Duration::from_millis(u64::from(previous)))
                            .map_err(|_| "无法恢复数据库等待时间。".to_string())?;
                        done
                    } else { false };
                    drop(conn);
                    if self.db.repo.index.close(&self.db, checkpointed, deadline).is_err() {
                        return Err("搜索缓存未能安全关闭，请稍后重试".into());
                    }
                    if require_checkpoint && !checkpointed {
                        return Err("无法确认主数据库已完成检查点，已取消安装。".into());
                    }
                    if Instant::now() >= deadline { return Err("等待数据库写入收尾超时".into()); }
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

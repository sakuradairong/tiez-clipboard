//! Give capture bursts a chance to checkpoint off the writer's connection.
use rusqlite::{Connection, OpenFlags};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};

use crate::shutdown::WriteLifecycle;

const CAPTURES_PER_CHECKPOINT: usize = 48;

pub(crate) struct WalCheckpoint {
    captures: AtomicUsize,
    requests: mpsc::SyncSender<()>,
}

impl WalCheckpoint {
    pub(crate) fn start(path: PathBuf, lifecycle: &Arc<WriteLifecycle>) -> Option<Arc<Self>> {
        let (requests, pending) = mpsc::sync_channel(1);
        let lifecycle = Arc::downgrade(lifecycle);
        std::thread::Builder::new().name("tiez-wal-checkpoint".into()).spawn(move || {
            let mut connection = None;
            while pending.recv().is_ok() {
                let Some(lifecycle) = lifecycle.upgrade() else { return };
                let Some(_work) = lifecycle.begin() else { continue };
                if connection.is_none() {
                    let Ok(conn) = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE) else { return };
                    if conn.execute_batch("PRAGMA busy_timeout=0; PRAGMA synchronous=NORMAL;").is_err() { return; }
                    connection = Some(conn);
                }
                if let Some(conn) = &connection {
                    // The primary connection still runs SQLite's default
                    // automatic checkpoint if the worker falls behind.
                    let _ = conn.query_row("PRAGMA main.wal_checkpoint(PASSIVE)", [], |_| Ok(()));
                }
            }
        }).ok()?;
        Some(Arc::new(Self { captures: AtomicUsize::new(0), requests }))
    }

    pub(crate) fn captured(&self) {
        let previous = self.captures.fetch_add(1, Ordering::Relaxed);
        if previous % CAPTURES_PER_CHECKPOINT == CAPTURES_PER_CHECKPOINT - 1 {
            let _ = self.requests.try_send(());
        }
    }
}

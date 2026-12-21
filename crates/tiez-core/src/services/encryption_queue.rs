use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::database::{known_history_tags_sql, sensitive_history_tags_sql, DbState};
use crate::infrastructure::repository::clipboard_repo::SqliteClipboardRepository;
use rusqlite::{Connection, OptionalExtension};

#[derive(Clone, Copy, Debug)]
pub enum EncryptionAction {
    Encrypt,
    Decrypt,
}

#[derive(Clone, Copy, Debug)]
pub struct EncryptionJob {
    pub id: i64,
    pub action: EncryptionAction,
}

#[derive(Clone)]
pub struct EncryptionQueue {
    sender: Sender<QueueMessage>,
}

enum QueueMessage {
    Job(EncryptionJob),
    Barrier(Sender<Result<(), String>>),
}

impl EncryptionQueue {
    pub fn enqueue(&self, job: EncryptionJob) -> Result<(), String> {
        self.sender.send(QueueMessage::Job(job)).map_err(|_| "Encryption queue stopped".to_owned())
    }

    /// Wait only for jobs enqueued before this FIFO barrier. Never block forever.
    pub fn flush(&self, timeout: Duration) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.sender.send(QueueMessage::Barrier(tx)).map_err(|_| "加密队列已停止".to_string())?;
        rx.recv_timeout(timeout).map_err(|_| "等待加密队列收尾超时".to_string())?
    }
}

pub fn init_encryption_queue(db_state: Arc<DbState>) -> EncryptionQueue {
    let (tx, rx) = mpsc::channel::<QueueMessage>();
    thread::spawn(move || worker(db_state, rx));
    EncryptionQueue { sender: tx }
}

fn worker(db_state: Arc<DbState>, rx: Receiver<QueueMessage>) {
    let mut pending = HashMap::<i64, EncryptionJob>::new();
    let run = |job| {
        let conn = db_state.conn.lock().map_err(|err| err.to_string())?;
        apply_current_encryption_job(&db_state.repo, &conn, job)
    };
    while let Ok(message) = rx.recv() {
        match message {
            QueueMessage::Job(job) => {
                if matches!(job.action, EncryptionAction::Decrypt) { continue; }
                if run(job).is_err() {
                    pending.insert(job.id, job);
                } else {
                    pending.remove(&job.id);
                }
            }
            QueueMessage::Barrier(reply) => {
                pending.retain(|_, job| run(*job).is_err());
                let result = if pending.is_empty() { Ok(()) }
                    else { Err("Unresolved sensitive clipboard writes remain".into()) };
                let _ = reply.send(result);
            }
        }
    }
}

fn apply_current_encryption_job(
    repo: &SqliteClipboardRepository,
    conn: &Connection,
    job: EncryptionJob,
) -> Result<(), String> {
    // Unprotecting is only permitted by an explicit, versioned tag edit.
    if matches!(job.action, EncryptionAction::Decrypt) { return Ok(()); }
    let tx = conn.unchecked_transaction().map_err(|err| err.to_string())?;
    let state: Option<bool> = tx.query_row(
        &format!("SELECT NOT COALESCE({}, 0) OR {} FROM clipboard_history ch WHERE ch.id = ?1",
                 known_history_tags_sql(), sensitive_history_tags_sql()),
        [job.id], |row| row.get(0),
    ).optional().map_err(|err| err.to_string())?;
    if state == Some(true) {
        tx.execute("DELETE FROM clipboard_image_analysis WHERE entry_id = ?1", [job.id])
            .map_err(|err| err.to_string())?;
        repo.encrypt_entry_with_conn(&tx, job.id)?;
    }
    tx.commit().map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::{apply_current_encryption_job, EncryptionAction, EncryptionJob};
    use crate::infrastructure::repository::clipboard_repo::SqliteClipboardRepository;
    use rusqlite::Connection;
    use std::sync::{Arc, Mutex};

    #[test]
    fn queued_actions_cannot_undo_a_later_sensitive_tag_rename() {
        let conn = Connection::open_in_memory().expect("open queued action fixture");
        crate::infrastructure::repository::migrations::run_migrations(&conn)
            .expect("migrate queued action fixture");
        conn.execute_batch(
            "INSERT INTO clipboard_history
                (id, content_type, content, source_app, timestamp, preview, tags)
             VALUES (1, 'text', 'dpapi:protected', 'test', 1, 'dpapi:protected', '[\"Password\"]'),
                    (2, 'text', 'ordinary', 'test', 1, 'ordinary', '[]');
             CREATE TRIGGER reject_stale_action BEFORE UPDATE OF content ON clipboard_history
             BEGIN SELECT RAISE(ABORT, 'stale encryption action ran'); END;",
        )
        .expect("seed queued action fixture");
        let shared = Arc::new(Mutex::new(conn));
        let repo = SqliteClipboardRepository::new(shared.clone());
        let conn = shared.lock().expect("lock queue fixture");
        apply_current_encryption_job(
            &repo,
            &conn,
            EncryptionJob {
                id: 1,
                action: EncryptionAction::Decrypt,
            },
        )
        .expect("discard obsolete decrypt");
        apply_current_encryption_job(
            &repo,
            &conn,
            EncryptionJob {
                id: 2,
                action: EncryptionAction::Encrypt,
            },
        )
        .expect("discard obsolete encrypt");
    }
}

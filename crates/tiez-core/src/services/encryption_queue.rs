use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::database::{has_sensitive_tag, DbState};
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
    pub fn enqueue(&self, job: EncryptionJob) {
        let _ = self.sender.send(QueueMessage::Job(job));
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
    let mut failure = None;
    while let Ok(message) = rx.recv() {
        match message {
            QueueMessage::Barrier(reply) => {
                // An earlier failed privacy write is never reported as flushed.
                let _ = reply.send(failure.clone().map_or(Ok(()), Err));
            }
            QueueMessage::Job(job) => {
                let conn = match db_state.conn.lock() {
                    Ok(c) => c,
                    Err(_) => {
                        failure = Some("加密队列数据库锁已损坏".into());
                        continue;
                    }
                };

                let result = apply_current_encryption_job(&db_state.repo, &conn, job);

                if let Err(err) = result {
                    eprintln!("encryption queue job failed (id={}): {}", job.id, err);
                    failure = Some(err);
                }

                drop(conn);
                thread::sleep(Duration::from_millis(30));
            }
        }
    }
}

fn apply_current_encryption_job(
    repo: &SqliteClipboardRepository,
    conn: &Connection,
    job: EncryptionJob,
) -> Result<(), String> {
    let tags: Option<String> = conn
        .query_row(
            "SELECT tags FROM clipboard_history WHERE id = ?",
            [job.id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| err.to_string())?;
    let Some(tags) = tags else {
        return Ok(());
    };
    let tags: Vec<String> = serde_json::from_str(&tags).map_err(|err| err.to_string())?;
    let sensitive = has_sensitive_tag(&tags);
    match job.action {
        EncryptionAction::Encrypt if sensitive => repo.encrypt_entry_with_conn(conn, job.id),
        EncryptionAction::Decrypt if !sensitive => repo.decrypt_entry_with_conn(conn, job.id),
        // A later tag edit or global rename has superseded this queued action.
        _ => Ok(()),
    }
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

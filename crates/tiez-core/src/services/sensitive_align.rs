use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::database::{known_history_tags_sql, sensitive_history_tags_sql, DbState};
use crate::infrastructure::repository::settings_repo::SettingsRepository;

// Earlier builds allowed peers to write the v2 flag. Ignore those flags
// and rerun once before accepting the new local completion marker.
const ALIGNMENT_SETTING: &str = "db.sensitive_alignment_v3_done";

pub fn spawn_sensitive_alignment(db_state: Arc<DbState>) -> Arc<AtomicBool> {
    let worker_finished = Arc::new(AtomicBool::new(false));
    let signal = worker_finished.clone();
    thread::spawn(move || {
        if run_alignment(db_state).is_err() {
            eprintln!("Sensitive clipboard alignment incomplete; will retry on startup.");
        }
        // The shutdown barrier needs to know whether this worker is still writing.
        signal.store(true, Ordering::Release);
    });
    worker_finished
}

fn run_alignment(db_state: Arc<DbState>) -> Result<(), String> {
    if db_state.settings_repo.get(ALIGNMENT_SETTING).map_err(|err| err.to_string())?.as_deref() == Some("true") {
        return Ok(());
    }
    let sql = format!(
        "SELECT ch.id, NOT COALESCE({}, 0) OR {} FROM clipboard_history ch
         WHERE ch.id > ?1 ORDER BY ch.id LIMIT 256",
        known_history_tags_sql(), sensitive_history_tags_sql(),
    );
    let mut cursor = i64::MIN;
    let mut failed = false;
    loop {
        let batch = {
            let conn = db_state.conn.lock().map_err(|err| err.to_string())?;
            let mut query = conn.prepare_cached(&sql).map_err(|err| err.to_string())?;
            let rows = query.query_map([cursor], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)))
                .map_err(|err| err.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|err| err.to_string())?
        };
        let Some(&(last, _)) = batch.last() else { break; };
        cursor = last;
        for (id, needs_protection) in batch {
            if !needs_protection { continue; }
            let conn = db_state.conn.lock().map_err(|err| err.to_string())?;
            let result = (|| -> Result<(), String> {
                let tx = conn.unchecked_transaction().map_err(|err| err.to_string())?;
                let still_protected: bool = tx.query_row(
                    &format!("SELECT EXISTS (SELECT 1 FROM clipboard_history ch WHERE ch.id = ?1
                        AND (NOT COALESCE({}, 0) OR {}))",
                        known_history_tags_sql(), sensitive_history_tags_sql()),
                    [id], |row| row.get(0),
                ).map_err(|err| err.to_string())?;
                if still_protected {
                    tx.execute("DELETE FROM clipboard_image_analysis WHERE entry_id = ?1", [id])
                        .map_err(|err| err.to_string())?;
                    db_state.repo.encrypt_entry_with_conn(&tx, id)?;
                }
                tx.commit().map_err(|err| err.to_string())
            })();
            failed |= result.is_err();
        }
        thread::sleep(Duration::from_millis(2));
    }
    if failed { return Err("One or more protected entries could not be aligned".into()); }
    db_state.settings_repo.set(ALIGNMENT_SETTING, "true").map_err(|err| err.to_string())
}

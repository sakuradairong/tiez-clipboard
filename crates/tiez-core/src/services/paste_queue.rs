use crate::app_state::PasteQueue;
use crate::error::AppResult;
use crate::infrastructure::repository::clipboard_repo::ClipboardRepository;
use crate::infrastructure::repository::settings_repo::SettingsRepository;
use std::collections::VecDeque;

#[allow(dead_code)]
const WM_PASTE: u32 = 0x0302;

static SEQUENTIAL_PASTE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn complete_queue_paste(
    items: &mut VecDeque<i64>,
    id: i64,
    paste_result: AppResult<()>,
) -> AppResult<()> {
    paste_result?;
    if items.front().copied() == Some(id) {
        items.pop_front();
    }
    Ok(())
}

pub(crate) fn revision(entry: &crate::domain::models::ClipboardEntry) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut fingerprint = std::collections::hash_map::DefaultHasher::new();
    entry.content_type.hash(&mut fingerprint);
    entry.content.hash(&mut fingerprint);
    entry.html_content.hash(&mut fingerprint);
    entry.is_external.hash(&mut fingerprint);
    entry.source_app.hash(&mut fingerprint);
    fingerprint.finish()
}

pub fn get_paste_queue(state: &PasteQueue) -> Vec<i64> {
    state.0.lock().unwrap().items.iter().copied().collect()
}

pub fn set_paste_queue(
    core: &crate::Core,
    state: &PasteQueue,
    item_ids: Vec<i64>,
) -> AppResult<()> {
    if item_ids.is_empty() {
        let mut queue = state.0.lock().unwrap();
        queue.items.clear();
        queue.revisions.clear();
        queue.last_action_was_paste = false;
        queue.last_pasted_content = None;
        queue.last_pasted_fingerprint = None;
        queue.last_paste_timestamp_ms = 0;
        return Ok(());
    }

    let mut queue = state.0.lock().unwrap();
    queue.items.clear();
    queue.revisions.clear();
    for id in item_ids {
        queue.items.push_back(id);
    }
    queue.last_action_was_paste = false;
    queue.last_pasted_content = None;
    queue.last_pasted_fingerprint = None;
    queue.last_paste_timestamp_ms = 0;
    drop(queue);

    // Automatically prepare the first item
    prepare_next_paste_item(core);

    Ok(())
}

fn prepare_next_paste_item(core: &crate::Core) {
    let state = &core.paste_queue;
    let db_state = &core.db;
    let session = &core.session;

    let next_id = {
        let queue = state.0.lock().unwrap();
        queue.items.front().copied()
    };

    if let Some(id) = next_id {
        // Find content
        let content_opt = if id < 0 {
            let s = session.0.lock().unwrap();
            s.iter().find(|i| i.id == id).map(|i| i.content.clone())
        } else {
            db_state.repo.get_entry_content(id).unwrap_or(None)
        };

        if let Some(_) = content_opt {
            // Logic to prepare next item
        }
    } else {
        core.host.publish(crate::Event::QueueFinished);
    }
}

pub async fn paste_next_step(core: &crate::Core) {
    let _paste_guard = SEQUENTIAL_PASTE_LOCK.lock().await;
    let state = &core.paste_queue;
    let db_state = &core.db;
    let session = &core.session;

    // Keep the item queued until clipboard preparation and injection succeed.
    let id_opt = {
        let queue = state.0.lock().unwrap();
        queue.items.front().copied()
    };

    if let Some(id) = id_opt {
        let delete_after_use = core.settings.delete_after_paste.load(std::sync::atomic::Ordering::Relaxed);
        let content = crate::services::clipboard_ops::resolve_entry_paste(db_state, session, id);
        let content_opt = match content {
            Ok(content) => content,
            Err(error) => {
                core.host.publish(crate::Event::PasteNotice(format!("无法准备队首条目，队列已保留。{error}")));
                return;
            }
        };

        if let Some((content, c_type, html_content)) = content_opt {
            crate::services::clipboard_ops::remember_recent_paste(
                core,
                &content,
                &c_type,
                html_content.as_deref(),
            );

            if let Err(err) = crate::services::clipboard_ops::prepare_saved_clipboard_payload(
                core,
                &content,
                &c_type,
                html_content.as_deref(),
                c_type == "rich_text" && html_content.as_deref().is_some(),
                None,
            )
            .await
            {
                eprintln!(
                    "[ERROR] Failed to prepare clipboard payload for sequential paste: {err}"
                );
                crate::services::clipboard_ops::clear_recent_paste_marker(core);
                return;
            }

            // Get paste method from settings
            let paste_method = {
                let db_state = &core.db;
                db_state
                    .settings_repo
                    .get("app.paste_method")
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "shift_insert".to_string())
            };

            // Send paste keystroke using centralized logic
            let paste_result = crate::services::clipboard_ops::send_paste_keystroke(
                &paste_method,
                Some(&content),
                Some(&c_type),
            );

            // Settle time
            std::thread::sleep(std::time::Duration::from_millis(20));

            let queue_result = {
                let mut queue = state.0.lock().unwrap();
                if paste_result.is_ok() && queue.items.front() == Some(&id) { queue.revisions.pop_front(); }
                complete_queue_paste(&mut queue.items, id, paste_result)
            };
            if let Err(err) = queue_result {
                eprintln!("[ERROR] Sequential paste injection failed: {err}");
                crate::services::clipboard_ops::clear_recent_paste_marker(core);
                return;
            }

            let _ = crate::services::clipboard_ops::handle_post_paste_actions(
                core, db_state, id, delete_after_use, Some(false),
            );

            // Emit event to update UI queue state
            core.host.publish(crate::Event::QueueItemPasted(id));
        } else {
            // A deleted history item cannot be retried; discard only that item.
            let mut queue = state.0.lock().unwrap();
            if queue.items.front() == Some(&id) { queue.revisions.pop_front(); }
            let _ = complete_queue_paste(&mut queue.items, id, Ok(()));
        }
    } else {
        core.host.publish(crate::Event::QueueFinished);
    }
}

#[cfg(test)]
mod tests {
    use super::complete_queue_paste;
    use crate::error::AppError;
    use std::collections::VecDeque;

    #[test]
    fn failed_paste_keeps_queue_item_for_retry() {
        let mut items = VecDeque::from([1, 2]);
        assert!(complete_queue_paste(
            &mut items,
            1,
            Err(AppError::Internal("blocked input".to_string()))
        )
        .is_err());
        assert_eq!(items, VecDeque::from([1, 2]));
        complete_queue_paste(&mut items, 1, Ok(())).unwrap();
        assert_eq!(items, VecDeque::from([2]));
    }

    #[test]
    fn finished_paste_does_not_consume_a_replaced_queue() {
        let mut items = VecDeque::from([3, 4]);
        complete_queue_paste(&mut items, 1, Ok(())).unwrap();
        assert_eq!(items, VecDeque::from([3, 4]));
    }
}

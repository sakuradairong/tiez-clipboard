use crate::database::{calc_image_hash, calc_text_hash, is_text_type};
use crate::domain::models::ClipboardEntry;
use crate::infrastructure::windows_api::window_tracker::{
    get_clipboard_source_app_info, ActiveAppInfo,
};
use crate::services::clipboard::utils::*;
use base64::Engine;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn normalize_text_preserving_edge_whitespace(content: &str) -> String {
    content.replace("\r\n", "\n").replace('\r', "\n")
}

#[derive(Debug, Clone)]
pub enum ClipboardData {
    Text(String),
    RichText { text: String, html: String },
    Image { data_url: String },
    Files(Vec<String>),
}

pub(super) struct CapturePolicy {
    pub(super) generation: u64,
    pub(super) capture_files: bool,
    pub(super) capture_rich_text: bool,
    persistent: bool,
    cleanup: String,
    app_policies: String,
    privacy: Option<(Vec<String>, Vec<String>)>,
}

impl CapturePolicy {
    #[cfg(windows)]
    pub(super) fn bytes(&self) -> usize {
        let rules = self.privacy.as_ref().map_or(0, |(kinds, rules)| {
            kinds.iter().chain(rules).map(|s| s.capacity() + std::mem::size_of::<String>()).sum()
        });
        self.cleanup.capacity().saturating_add(self.app_policies.capacity()).saturating_add(rules)
    }
    #[cfg(windows)]
    pub(super) fn privacy_enabled(&self) -> bool { self.privacy.is_some() }
    pub(super) fn accepts_sync_payload(&self, kind: &str, content: &str, html: Option<&str>) -> bool {
        if !self.persistent { return false; }
        let Some((kinds, rules)) = &self.privacy else { return true; };
        if rules.iter().any(|pattern| regex::Regex::new(pattern).is_err()) { return false; }
        kind == "image" || std::iter::once(content).chain(html).all(|text| {
            privacy_scan_complete(text) && !contains_sensitive_info(text, kinds, rules)
        })
    }
    pub(super) fn read(core: &crate::Core, generation: u64) -> Self {
        let settings = &core.settings;
        Self {
            generation,
            capture_files: settings.capture_files.load(Ordering::Relaxed),
            capture_rich_text: settings.capture_rich_text.load(Ordering::Relaxed),
            cleanup: settings.cleanup_rules.lock().unwrap().clone(),
            app_policies: settings.app_cleanup_policies.lock().unwrap().clone(),
            persistent: settings.persistent.load(Ordering::Relaxed),
            privacy: settings.privacy_protection.load(Ordering::Relaxed).then(|| {
                let kinds = settings.privacy_protection_kinds.lock().unwrap().clone();
                let rules = settings.privacy_protection_custom_rules.lock().unwrap().clone();
                (kinds, rules)
            }),
        }
    }
}

pub struct PipelineContext {
    pub data: ClipboardData,
    pub core: crate::Core,
    pub source_app: String,
    pub source_app_path: Option<String>,
    pub timestamp: i64,
    pub entry: Option<ClipboardEntry>,
    pub should_stop: bool,
    pub pending_removals: Vec<i64>,
    pub reuse_session_id: Option<i64>,
    persistent: bool,
    captured_privacy: Option<(Vec<String>, Vec<String>)>,
    captured_app_policies: Option<String>,
    captured_cleanup: Option<String>,
    current_policy: CapturePolicy,
    image_hash: Option<i64>,
    pub(super) stored: bool,
    privacy_pending: bool,
}

impl PipelineContext {
    pub fn new(
        core: crate::Core,
        data: ClipboardData,
        source_snapshot: Option<ActiveAppInfo>,
    ) -> Self {
        let active_app = source_snapshot.unwrap_or_else(get_clipboard_source_app_info);
        let current_policy = {
            let generation = core.settings.capture_generation.read().unwrap();
            CapturePolicy::read(&core, *generation)
        };
        let persistent = current_policy.persistent;
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;

        Self {
            data,
            core,
            source_app: active_app.app_name,
            source_app_path: active_app.process_path,
            timestamp,
            entry: None,
            should_stop: false,
            pending_removals: Vec::new(),
            reuse_session_id: None,
            persistent,
            captured_privacy: None,
            captured_app_policies: None,
            captured_cleanup: None,
            current_policy,
            image_hash: None,
            stored: false,
            privacy_pending: false,
        }
    }

    pub(super) fn apply_captured_policy(&mut self, policy: CapturePolicy) {
        // A queued session-only snapshot cannot be promoted by a later toggle.
        self.privacy_pending |= self.current_policy.generation != policy.generation;
        self.persistent &= policy.persistent && !self.privacy_pending;
        self.captured_privacy = policy.privacy;
        self.captured_app_policies = Some(policy.app_policies);
        self.captured_cleanup = Some(policy.cleanup);
    }
}

pub trait PipelineStage {
    fn process(&self, context: &mut PipelineContext);
}

pub struct ClipboardPipeline {
    stages: [&'static (dyn PipelineStage + Send + Sync); 5],
}

impl ClipboardPipeline {
    pub fn new() -> Self {
        Self {
            stages: [
                &DiscoveryStage,
                &TransformationStage,
                &ValidationStage,
                &PersistenceStage,
                &DistributionStage,
            ],
        }
    }

    pub fn execute(&self, context: &mut PipelineContext) {
        for stage in &self.stages {
            stage.process(context);
            if context.should_stop {
                break;
            }
        }
    }
}

// Stage 1: Discovery
pub struct DiscoveryStage;
impl PipelineStage for DiscoveryStage {
    fn process(&self, ctx: &mut PipelineContext) {
        let data = std::mem::replace(&mut ctx.data, ClipboardData::Text(String::new()));
        let mut data = data;
        let mut sensitive = false;
        let policies = ctx.current_policy.privacy.iter().chain(ctx.captured_privacy.iter());
        if policies.clone().next().is_some() {
            if let ClipboardData::RichText { html, .. } = &mut data {
                // RTF, spreadsheet blobs and other binary formats have no scanner
                // for their independent encoding. Exclude them before storing HTML.
                let (cleaned, _) = split_rich_html_and_named_formats(html);
                *html = cleaned;
            }
            let (plain, html) = match &data {
                ClipboardData::Text(text) => (Some(text.as_str()), None),
                ClipboardData::RichText { text, html } => (Some(text.as_str()), Some(html.as_str())),
                _ => (None, None),
            };
            for text in plain.into_iter().chain(html) {
                if !privacy_scan_complete(text) { ctx.privacy_pending = true; }
                for (kinds, rules) in policies.clone() {
                    if rules.iter().any(|pattern| regex::Regex::new(pattern).is_err()) {
                        ctx.privacy_pending = true;
                    }
                    sensitive |= contains_sensitive_info(text, kinds, rules);
                }
            }
            if ctx.privacy_pending { ctx.persistent = false; }
        }
        let (content_type, content, html_content) = match data {
            ClipboardData::Text(t) => (detect_content_type(&t), t, None),
            ClipboardData::RichText { text, html } => (
                "rich_text".to_string(),
                derive_rich_text_content(&text, Some(&html)),
                Some(html),
            ),
            ClipboardData::Image { data_url } => ("image".to_string(), data_url, None),
            ClipboardData::Files(f) => {
                let content = f.join("\n");
                if f.len() == 1 {
                    let path = &f[0];
                    let lower = path.to_lowercase();
                    if let Some((mime, bytes)) = super::bounded_capture_image(path, false) {
                        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
                        ("image".to_string(), format!("data:{mime};base64,{encoded}"), None)
                    } else if lower.ends_with(".mp4")
                        || lower.ends_with(".mkv")
                        || lower.ends_with(".avi")
                        || lower.ends_with(".mov")
                        || lower.ends_with(".wmv")
                        || lower.ends_with(".flv")
                        || lower.ends_with(".webm")
                    {
                        ("video".to_string(), path.clone(), None)
                    } else {
                        ("file".to_string(), content, None)
                    }
                } else {
                    ("file".to_string(), content, None)
                }
            }
        };

        let preview = build_entry_preview(&content_type, &content, html_content.as_deref());

        let is_external =
            (content_type == "file" || content_type == "video" || content_type == "image")
                && !content.starts_with("data:");

        ctx.entry = Some(ClipboardEntry {
            id: 0,
            content_type,
            content,
            html_content,
            source_app: ctx.source_app.clone(),
            source_app_path: ctx.source_app_path.clone(),
            timestamp: ctx.timestamp,
            preview,
            is_pinned: false,
            tags: if sensitive { vec!["sensitive".into()] } else { Vec::new() },
            use_count: 0,
            is_external,
            pinned_order: 0,
            file_preview_exists: true,
        });
    }
}

// Stage 2: Transformation
fn clean_entry(entry: &mut ClipboardEntry, raw: &str) -> bool {
    if !is_text_type(&entry.content_type) || raw.trim().is_empty() { return true; }
    let rules = parse_cleanup_rules(raw);
    if rules.is_empty() { return true; }
    let cleaned = apply_cleanup_rules(&entry.content, &rules);
    if cleaned.trim().is_empty() || cleaned == "__IGNORE_CAPTURE__" { return false; }
    let cleaned = normalize_text_preserving_edge_whitespace(&cleaned);
    if cleaned != entry.content {
        // HTML, embedded images and named formats can still contain the
        // original text. Never paste or synchronize them after a replacement.
        // Preserve the source kind until all per-kind rules have matched.
        entry.html_content = None;
        entry.content = cleaned;
        entry.preview = build_entry_preview("text", &entry.content, None);
    }
    true
}

pub struct TransformationStage;
impl PipelineStage for TransformationStage {
    fn process(&self, ctx: &mut PipelineContext) {
        let entry = ctx.entry.as_mut().unwrap();
        // Normalize line endings, but preserve meaningful leading/trailing whitespace.
        if entry.content.as_bytes().contains(&b'\r') {
            entry.content = normalize_text_preserving_edge_whitespace(&entry.content);
        }

        let current = &ctx.current_policy.app_policies;
        let previous = ctx.captured_app_policies.as_deref().filter(|raw| *raw != current.as_str());
        for app_policies in previous.into_iter().chain(std::iter::once(current.as_str())) {
            let app_cleanup_policies = parse_app_cleanup_policies(app_policies);
            for policy in app_cleanup_policies {
                if !app_cleanup_policy_matches(
                    &policy,
                    &ctx.source_app,
                    ctx.source_app_path.as_deref(),
                    &entry.content_type,
                ) {
                    continue;
                }

                if policy.action.eq_ignore_ascii_case("ignore") || !clean_entry(entry, &policy.cleanup_rules) {
                    ctx.should_stop = true;
                    return;
                }
            }
        }

        // A queued notification retains any earlier ignore/cleanup policy.
        // Identical rule sets must only be applied once.
        let current = ctx.current_policy.cleanup.as_str();
        let previous = ctx.captured_cleanup.as_deref().filter(|raw| *raw != current);
        for raw in previous.into_iter().chain(std::iter::once(current)) {
            if !clean_entry(entry, raw) {
                ctx.should_stop = true;
                return;
            }
        }
        if entry.content_type == "rich_text" && entry.html_content.is_none() {
            entry.content_type = "text".into();
        }

        // Retain sensitivity found before cleanup. Inspect any text newly
        // introduced by cleanup rules as well.
        if is_text_type(&entry.content_type) {
            let policies = ctx.current_policy.privacy.iter().chain(ctx.captured_privacy.iter());
            if policies.clone().next().is_some() {
                if !privacy_scan_complete(&entry.content) {
                    ctx.privacy_pending = true;
                    ctx.persistent = false;
                }
                if !crate::database::has_sensitive_tag(&entry.tags) && policies.clone().any(|(kinds, rules)| {
                    contains_sensitive_info(&entry.content, kinds, rules)
                }) {
                    entry.tags.push("sensitive".into());
                }
            }
        }

    }
}

// Stage 3: Validation (Deduplication & Sequential Echo)
pub struct ValidationStage;
impl PipelineStage for ValidationStage {
    fn process(&self, ctx: &mut PipelineContext) {
        let settings = &ctx.core.settings;

        // Recent paste echo check
        {
            let entry = ctx.entry.as_ref().unwrap();
            let queue_state = &ctx.core.paste_queue;
            let queue = queue_state.0.lock().unwrap();
            if queue.last_action_was_paste && ctx.timestamp as u64 >= queue.last_paste_timestamp_ms {
                let now_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                if now_ms.saturating_sub(queue.last_paste_timestamp_ms) >= 10_000 {
                    drop(queue);
                    crate::services::clipboard_ops::clear_recent_paste_marker(&ctx.core);
                } else {
                    let entry_fingerprint = build_clipboard_text_fingerprint(
                        &entry.content_type,
                        &entry.content,
                        entry.html_content.as_deref(),
                    );
                    let exact_match = queue.last_pasted_content.as_deref() == Some(&entry.content);
                    let fingerprint_match = !entry_fingerprint.is_empty()
                        && queue.last_pasted_fingerprint.as_deref()
                            == Some(entry_fingerprint.as_str());
                    if exact_match || fingerprint_match {
                        println!("Ignoring echo paste from recent paste marker");
                        drop(queue);
                        crate::services::clipboard_ops::clear_recent_paste_marker(&ctx.core);
                        ctx.should_stop = true;
                        return;
                    }
                }
            }
        }

        // Decode before taking any storage lock. Deduplication and the
        // final write must agree on the hash of the same captured image.
        if let Some(entry) = ctx.entry.as_ref().filter(|entry| entry.content_type == "image") {
            ctx.image_hash = calc_image_hash(&entry.content);
        }
        // Deduplication
        if settings.deduplicate.load(Ordering::Relaxed) {
            let persistent_enabled = ctx.persistent;
            let db_state = &ctx.core.db;

            let mut existing_id = None;
            let entry = ctx.entry.as_ref().unwrap();
            let content = entry.content.as_str();
            let content_type = entry.content_type.as_str();
            let html_content = entry.html_content.as_deref();

            // Try precise match and line-ending-normalized/hash match.
            let normalized_html = |html: &str| html.trim().replace("\r\n", "\n");
            let normalized_content_hash = std::cell::LazyCell::new(|| calc_text_hash(content) as i64);
            let recent_self_copy_window = {
                let last_app_time = crate::LAST_APP_SET_TIMESTAMP.load(Ordering::Relaxed);
                let now_secs = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                last_app_time != 0 && now_secs.saturating_sub(last_app_time) < 10
            };
            let htmls_equivalent = |a: Option<&str>, b: Option<&str>| -> bool {
                match (a, b) {
                    (None, None) => true,
                    (Some(left), Some(right)) => left == right || normalized_html(left) == normalized_html(right),
                    _ => false,
                }
            };
            if content_type == "rich_text" {
                std::cell::LazyCell::force(&normalized_content_hash);
            }
            let conn = db_state.conn.lock().unwrap();
            let rich_text_html_matches = |id: i64| -> bool {
                if let Ok(Some((stored_content, c_type, h_content))) = db_state
                    .repo
                    .get_entry_content_with_html_with_conn(&conn, id)
                {
                    if c_type != "rich_text" {
                        return false;
                    }
                    if htmls_equivalent(html_content, h_content.as_deref()) {
                        return true;
                    }
                    return recent_self_copy_window
                        && calc_text_hash(&stored_content) as i64 == *normalized_content_hash;
                }
                false
            };

            // For rich text, we want to deduplicate against all text types
            let types_to_check: &[&str] = if content_type == "rich_text" {
                &["rich_text", "text", "code", "url"]
            } else {
                &[content_type]
            };

            for &t in types_to_check {
                if let Ok(Some(id)) =
                    db_state
                        .repo
                        .find_with_image_hash(&conn, content, Some(t), ctx.image_hash)
                {
                    if content_type == "rich_text"
                        && t == "rich_text"
                        && !rich_text_html_matches(id)
                    {
                        continue;
                    }
                    existing_id = Some(id);
                    break;
                }
            }
            drop(conn);

            // Session history cleanup
            let session_history = &ctx.core.session;
            let mut removed_ids = Vec::new();
            let mut reuse_session_id: Option<i64> = None;
            {
                let session = session_history.0.lock().unwrap();
                let entry = ctx.entry.as_ref().expect("entry exists");
                let entry_image_hash = ctx.image_hash;
                for item in session.iter() {
                    // A notification code is never a candidate for capture
                    // deduplication, promotion or replacement.
                    if session.code.as_ref().is_some_and(|c| c.id == item.id) { continue; }
                    let hash_matches = || calc_text_hash(&item.content) as i64 == *normalized_content_hash;
                    let image_match = entry.content_type == "image"
                        && item.content_type == "image"
                        && entry_image_hash.is_some()
                        && calc_image_hash(&item.content) == entry_image_hash;
                    let text_match = || {
                        if item.content != entry.content && !hash_matches() {
                            return false;
                        }
                        entry.content_type != "rich_text"
                            || item.content_type != "rich_text"
                            || (recent_self_copy_window && hash_matches())
                            || htmls_equivalent(item.html_content.as_deref(), entry.html_content.as_deref())
                    };
                    let match_found = image_match || text_match();
                    if match_found {
                        removed_ids.push(item.id);
                        if !persistent_enabled {
                            reuse_session_id = Some(item.id);
                        }
                    }
                }
            }
            if persistent_enabled {
                // Let persistence update the same row instead of deleting it.
                if let Some(id) = existing_id {
                    ctx.entry.as_mut().expect("entry exists").id = id;
                }
            } else if let Some(reuse_id) = reuse_session_id {
                ctx.reuse_session_id = Some(reuse_id);
                ctx.entry.as_mut().expect("entry exists").id = reuse_id;
                removed_ids.retain(|id| *id != reuse_id);
            }
            ctx.pending_removals.extend(removed_ids);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_text_preserving_edge_whitespace;

    #[test]
    fn normalization_preserves_trailing_spaces() {
        assert_eq!(
            normalize_text_preserving_edge_whitespace("hello "),
            "hello "
        );
        assert_eq!(
            normalize_text_preserving_edge_whitespace(" hello"),
            " hello"
        );
        assert_eq!(
            normalize_text_preserving_edge_whitespace("hello\r\n"),
            "hello\n"
        );
    }
}

pub(super) fn session_id(timestamp: i64) -> i64 {
    static SESSION_ID: std::sync::OnceLock<AtomicI64> = std::sync::OnceLock::new();
    SESSION_ID.get_or_init(|| AtomicI64::new((-timestamp).min(-1))).fetch_sub(1, Ordering::Relaxed)
}

// Stage 4: Persistence
pub struct PersistenceStage;
impl PipelineStage for PersistenceStage {
    fn process(&self, ctx: &mut PipelineContext) {
        let entry = ctx.entry.as_mut().unwrap();
        let db_state = &ctx.core.db;

        let home = ctx.core.data_dir.0.lock().unwrap().clone();
        let mut image = if ctx.persistent && !ctx.privacy_pending
            && ctx.core.settings.capture_notice_generation.load(Ordering::Acquire) == ctx.current_policy.generation
        { db_state.repo.prepare_image(entry, &home) } else { None };
        let hash = if entry.content_type == "image" { ctx.image_hash.unwrap_or(0) }
            else { calc_text_hash(&entry.content) as i64 };
        let db = ctx.persistent.then(|| db_state.conn.lock().unwrap());
        if ctx.persistent && ctx.core.settings.capture_notice_generation.load(Ordering::Acquire) != ctx.current_policy.generation {
            ctx.persistent = false;
            ctx.privacy_pending = true;
        }
        if ctx.persistent {
            let data_dir = home;
            let conn = db.expect("persistent capture holds its database connection");
            // Preserve HTML references. The capture path must not fetch remote
            // assets or leave rich attachments behind before the SQL commit.
            let needs_stored_metadata = entry.id > 0 || entry.content_type == "image";
            if let Ok(id) = db_state.repo.save_with_verified_hash(&conn, entry, image.as_mut(), hash) {
                entry.id = id;
                ctx.stored = true;
                if needs_stored_metadata && db_state.repo.read_capture_metadata(&conn, entry).is_err() {
                    ctx.core.host.publish(crate::Event::ClipboardChanged);
                }
                let mut pending = crate::infrastructure::repository::clipboard_repo::PendingAttachments::default();
                if let Ok(deleted_ids) = db_state
                    .repo
                    .enforce_limit_with_conn(&conn, Some(&mut pending))
                {
                    drop(conn);
                    drop(image);
                    pending.finish(&db_state.repo, &data_dir.join("attachments"));
                    for rid in deleted_ids {
                        crate::services::clipboard::invalidate_capture_dedup();
                        ctx.core.host.publish(crate::Event::ClipboardRemoved(rid));
                        if rid == id { ctx.should_stop = true; }
                    }
                } else {
                    // A prune can fail after removing one or more older rows.
                    ctx.core.host.publish(crate::Event::ClipboardChanged);
                }
            } else {
                // Deduplication can assign an existing positive ID before SQL
                // fails. Do not publish the rejected update or drop a session copy.
                ctx.should_stop = true;
                ctx.core.host.publish(crate::Event::CaptureStatus(Some("剪贴板采集写入失败，当前内容未保存。".into())));
                eprintln!("[ERROR] Could not store clipboard capture");
            }
        } else {
            drop(db);
            drop(image);
            // A stale persistence snapshot may have looked up a positive ID.
            entry.id = 0;
            ctx.pending_removals.clear();
            // Session-only items
            if let Some(reuse_id) = ctx.reuse_session_id {
                let session_history = &ctx.core.session;
                let mut updated_entry: Option<ClipboardEntry> = None;
                {
                    let mut session = session_history.0.lock().unwrap();
                    if let Some(existing) = session.iter_mut().find(|i| i.id == reuse_id) {
                        let preserved_tags = existing.tags.clone();
                        let preserved_pinned = existing.is_pinned;
                        let preserved_pinned_order = existing.pinned_order;
                        let preserved_use_count = existing.use_count;

                        existing.content_type = entry.content_type.clone();
                        existing.content = entry.content.clone();
                        existing.html_content = entry.html_content.clone();
                        existing.source_app = entry.source_app.clone();
                        existing.source_app_path = entry.source_app_path.clone();
                        existing.timestamp = entry.timestamp;
                        existing.preview = entry.preview.clone();
                        existing.is_external = entry.is_external;
                        existing.file_preview_exists = entry.file_preview_exists;
                        existing.is_pinned = preserved_pinned;
                        existing.pinned_order = preserved_pinned_order;
                        existing.tags = if entry.tags.is_empty() {
                            preserved_tags
                        } else {
                            entry.tags.clone()
                        };
                        existing.use_count = preserved_use_count + 1;

                        updated_entry = Some(existing.clone());
                    }
                    if ctx.privacy_pending && updated_entry.is_some() {
                        session.mark_privacy_pending(reuse_id);
                    }
                }

                if let Some(updated) = updated_entry {
                    *entry = updated;
                    ctx.stored = true;
                    return;
                }
            }

            // Multiple captures can land in the same millisecond.
            let id = session_id(ctx.timestamp);
            entry.id = id;
            let session_history = &ctx.core.session;
            let mut session = session_history.0.lock().unwrap();
            session.push_back(entry.clone());
            if ctx.privacy_pending { session.mark_privacy_pending(id); }
            ctx.stored = true;
            if session.len() > 500 {
                if let Some(removed) = session.pop_front() {
                    ctx.core.host.publish(crate::Event::ClipboardRemoved(removed.id));
                }
            }
        }
    }
}

// Stage 5: Distribution
pub struct DistributionStage;
impl PipelineStage for DistributionStage {
    fn process(&self, ctx: &mut PipelineContext) {
        let entry = ctx.entry.as_ref().unwrap();
        let settings = &ctx.core.settings;

        if entry.id == 0 && ctx.persistent {
            return; // Failed to save
        }

        if !ctx.pending_removals.is_empty() {
            let mut pending = std::mem::take(&mut ctx.pending_removals);
            pending.retain(|id| *id != entry.id);
            if !pending.is_empty() {
                let unique: std::collections::HashSet<i64> = pending.into_iter().collect();
                {
                    let session_history = &ctx.core.session;
                    let mut session = session_history.0.lock().unwrap();
                    session.retain(|item| !unique.contains(&item.id));
                }
                for rid in unique {
                    ctx.core.host.publish(crate::Event::ClipboardRemoved(rid));
                }
            }
        }

        // Sequential Queue updates
        if settings.sequential_mode.load(Ordering::Relaxed) {
            let revision = crate::services::paste_queue::revision(entry);
            let queue_state = &ctx.core.paste_queue;
            let mut queue = queue_state.0.lock().unwrap();
            if queue.last_action_was_paste && ctx.timestamp as u64 >= queue.last_paste_timestamp_ms {
                queue.items.clear();
                queue.revisions.clear();
                queue.last_action_was_paste = false;
                queue.last_pasted_content = None;
                queue.last_pasted_fingerprint = None;
                queue.last_paste_timestamp_ms = 0;
            }
            if settings.sequential_mode.load(Ordering::Acquire) && !ctx.privacy_pending {
                queue.items.push_back(entry.id);
                let ticket = queue.next_ticket;
                queue.next_ticket = ticket.wrapping_add(1);
                queue.revisions.push_back((entry.id, revision, ticket));
                if queue.items.len() > 4096 {
                    queue.items.pop_front();
                    queue.revisions.pop_front();
                }
            }
        }

        // Sound
        if settings.sound_enabled.load(Ordering::Relaxed) {
            ctx.core.host.publish(crate::Event::PlaySound("copy"));
        }

        // Notify
        ctx.core.host.publish(crate::Event::ClipboardUpdated(truncate_entry_for_ui(entry.clone())));

        if ctx.persistent && entry.id > 0 {
            ctx.core.host.publish(crate::Event::SyncRequested);
        }
    }
}

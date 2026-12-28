//! WebDAV and HTTP sync shaped like the Tauri client.
//!
//! A remote JSON document is written only when it is missing or its keys stay
//! inside the known schema. Parse failures and unknown keys are not rewritten.
//! This module does not open a socket by itself; `cloud::sync` is the caller.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tiez_core::database;
use tiez_core::domain::models::{is_legacy_sync_image_path, is_sync_source, CLOUD_MANAGED_IMAGE_SOURCE};
use tiez_core::services::local_image_resource::read_attachment;
use tiez_core::Core;

use super::cloud::{self, Config, Prefs, Provider};

const HOST_LIMIT: &str = "同一数据库只运行一个主机。";
const OP_BATCH: usize = 400;
const MAX_DEVICES: usize = 24;
const MAX_INLINE: usize = 8 * 1024 * 1024;
const MAX_DOCUMENT: usize = 128 * 1024 * 1024;
// Leave room for the batch envelope and JSON separators.
const OP_PAYLOAD_BUDGET: usize = MAX_DOCUMENT - 1024 * 1024;
const MAX_TEXT_BLOB: usize = 24 * 1024 * 1024;
const CONTENT_BLOB: usize = 12 * 1024;
const HTML_BLOB: usize = 24 * 1024;
const HEAD_REBUILD_MS: i64 = 5 * 60 * 1000;
const BLOB_CACHE_MAX: usize = 5000;
const MAX_OP_PULL: usize = 2000;
const RETRIES: usize = 3;

const LOCAL_SEQ: &str = "cloud_sync_webdav_local_seq";
const OP_CURSOR: &str = "cloud_sync_webdav_op_cursor_map";
const BLOB_CACHE: &str = "cloud_sync_webdav_blob_cache";
const LAST_PUSH: &str = "cloud_sync_webdav_last_snapshot_push_at";
const LAST_PULL: &str = "cloud_sync_webdav_last_snapshot_pull_at";
const SETTINGS_PUSH: &str = "cloud_sync_webdav_last_settings_push_at";
const SETTINGS_PULL: &str = "cloud_sync_webdav_last_settings_pull_at";
const EMOJI_PULL: &str = "cloud_sync_webdav_last_emoji_pull_at";
const LAST_REBUILD: &str = "cloud_sync_webdav_last_head_rebuild_at";
const SETTINGS_APPLIED: &str = "cloud_sync_settings_applied_at";
const HTTP_CURSOR: &str = "cloud_sync_cursor";

static KNOWN_DIRS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

#[derive(Debug)]
pub struct Outcome {
    pub uploaded: usize,
    pub received: usize,
    pub apply_generation: u64,
    pub note: String,
    pub failed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    pub content_type: String,
    pub content: String,
    #[serde(default)]
    pub content_hash: i64,
    #[serde(default = "legacy_hash")]
    pub hash_version: i64,
    #[serde(default)]
    pub deleted_at: i64,
    #[serde(default)]
    pub html_content: Option<String>,
    #[serde(default)]
    pub content_blob_hash: Option<String>,
    #[serde(default)]
    pub html_blob_hash: Option<String>,
    #[serde(default)]
    pub source_app: String,
    #[serde(default)]
    pub timestamp: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub updated_by: String,
    #[serde(default)]
    pub preview: String,
    #[serde(default)]
    pub is_pinned: bool,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub use_count: i32,
    #[serde(default)]
    pub pinned_order: i64,
}

fn legacy_hash() -> i64 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
struct DeviceHead {
    #[serde(default)]
    latest_op_seq: i64,
    #[serde(default)]
    snapshot_updated_at: i64,
    #[serde(default)]
    snapshot_op_seq: i64,
    #[serde(default)]
    settings_updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
struct SyncHead {
    #[serde(default)]
    updated_at: i64,
    #[serde(default)]
    devices: BTreeMap<String, DeviceHead>,
}

#[derive(Clone)]
struct Paths {
    devices: String,
    settings: String,
    ops: String,
    head: String,
    blobs: String,
    emoji: String,
}

enum Doc {
    Missing,
    Value(Value),
}

enum Gate {
    Snapshot,
    Settings,
    Ops,
    Head,
    Http,
}

pub async fn sync_once(core: &Core, cfg: &Config, force_snapshot: bool) -> Result<Outcome, String> {
    ensure_tables(core, cfg.provider == Provider::WebDav)?;
    match cfg.provider {
        Provider::Http => {
            let rows = collect_local(core, cfg)?;
            if rows.unreadable != 0 {
                return Err("部分历史无法完整读取，HTTP 同步已暂停，未推进游标。".into());
            }
            let mut result = sync_http(core, cfg, &rows.items, rows.revision).await?;
            if rows.excluded > 0 { result.note = policy_notice(rows.excluded); }
            Ok(result)
        }
        Provider::WebDav => sync_webdav(core, cfg, force_snapshot).await,
    }
}

fn policy_notice(count: usize) -> String {
    format!("按来源和隐私策略排除 {count} 条记录。")
}

fn ensure_tables(core: &Core, need_index: bool) -> Result<(), String> {
    let conn = core.db.conn.lock().map_err(|e| e.to_string())?;
    let tomb: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'cloud_sync_tombstones'",
            [],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if tomb == 0 {
        return Err(format!("本地没有 cloud_sync_tombstones。已停止同步，没有改历史，也没有写入云端。{HOST_LIMIT}"));
    }
    if need_index {
        let index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'cloud_sync_local_index'",
                [],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if index == 0 {
            return Err(format!(
                "本地没有 cloud_sync_local_index。已停止同步，没有另建索引，也没有写入云端。{HOST_LIMIT}"
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct UploadRevision<'a> {
    core: &'a Core,
    generation: (i64, i64),
}

fn collection_error() -> String {
    tiez_core::error::AppError::Database("无法完整核对本机历史，已暂停上传。请稍后重新同步。".into()).to_string()
}

fn upload_generation(conn: &rusqlite::Connection) -> Result<(i64, i64), String> {
    if !conn.is_autocommit() { return Err(collection_error()); }
    let generation = conn.query_row("SELECT generation FROM temp.cloud_upload_revision", [], |row| row.get(0))
        .map_err(|_| collection_error())?;
    let version = conn.pragma_query_value(Some(rusqlite::DatabaseName::Main), "data_version", |r| r.get(0))
        .map_err(|_| collection_error())?;
    Ok((generation, version))
}

impl UploadRevision<'_> {
    fn check(self) -> Result<(), String> {
        let conn = self.core.db.conn.lock().map_err(|_| collection_error())?;
        let current = upload_generation(&conn)?;
        if current != self.generation {
            return Err(tiez_core::error::AppError::Validation(
                "本地历史、标签或删除记录已变更。本次剩余上传已暂停，下次同步将重新读取。".into()
            ).to_string());
        }
        Ok(())
    }
}

fn assign_device(items: &mut [Item], cfg: &Config) {
    for item in items {
        if item.updated_by.trim().is_empty() {
            item.updated_by = cfg.device_id.clone();
        }
    }
}

struct HistoryRows<'a> {
    items: Vec<Item>,
    revision: UploadRevision<'a>,
    excluded: usize,
    unreadable: usize,
}

fn collect_local<'a>(core: &'a Core, cfg: &Config) -> Result<HistoryRows<'a>, String> {
    let data_dir = core.data_dir.0.lock().map_err(|_| "无法核对历史附件目录。")?.clone();
    let prefs = &cfg.prefs;
    let (mut excluded, mut unreadable) = (0, 0);
    let conn = core.db.conn.lock().map_err(|_| collection_error())?;
    // Connection-local triggers observe every mutation path, including async
    // encryption/alignment and changes to either tag representation.
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS cloud_upload_revision (generation INTEGER NOT NULL);
         INSERT INTO temp.cloud_upload_revision SELECT 0 WHERE NOT EXISTS (SELECT 1 FROM temp.cloud_upload_revision);"
    ).map_err(|_| collection_error())?;
    for (table, event) in [("clipboard_history", "INSERT"), ("clipboard_history", "UPDATE"),
        ("clipboard_history", "DELETE"), ("entry_tags", "INSERT"), ("entry_tags", "UPDATE"), ("entry_tags", "DELETE"),
        ("cloud_sync_tombstones", "INSERT"), ("cloud_sync_tombstones", "UPDATE"), ("cloud_sync_tombstones", "DELETE")]
    {
        conn.execute_batch(&format!(
            "CREATE TEMP TRIGGER IF NOT EXISTS cloud_upload_{table}_{event} AFTER {event} ON main.{table}
             BEGIN UPDATE cloud_upload_revision SET generation = generation + 1; END;"
        )).map_err(|_| collection_error())?;
    }
    let revision = UploadRevision { core, generation: upload_generation(&conn)? };
    drop(conn);

    let reader = core.db.repo.sync_reader();
    let mut items = Vec::new();
    let mut cursor = None;
    loop {
        let (next, rows) = {
            let writer;
            let conn = if let Some(conn) = &reader { conn } else {
                writer = core.db.conn.lock().map_err(|_| collection_error())?;
                &*writer
            };
            core.db.repo.public_sync_page(conn, cursor)
                .map_err(|e| tiez_core::error::AppError::from(e).to_string())?
        };
        let Some(next) = next else { break; };
        // A concurrent edit is allowed to make us retry. Never serialize a
        // mixed generation or block capture while opening, decoding or
        // encoding attachments. No SQLite statement survives the page.
        revision.check()?;
        cursor = Some(next);
        for (content_type, mut content, stored_hash, html_content, source, timestamp,
             sync_at, sync_by, preview, pinned, tags_raw, use_count, pinned_order, hash_version, process, external) in rows {
            use tiez_core::domain::models::{export_origin, ExportOrigin};
            if !prefs.allows(&content_type) {
                continue;
            }
            if export_origin(&source, process.as_deref(), &content_type, external,
                &content, &preview, html_content.as_deref()) == ExportOrigin::Unknown {
                excluded += 1;
                continue;
            }
            if content.trim().is_empty()
                || (content_type == "image" && !external && database::sync_inline_image_hash(&content).is_none()) {
                unreadable += 1;
                continue;
            }
            let tags: Vec<String> = serde_json::from_str(&tags_raw).map_err(|_| collection_error())?;
            if content_type == "image" && !content.starts_with("data:image/") {
                // Older clients could hydrate a received path from the local
                // machine. Its provenance cannot now be reconstructed.
                let inline = (!is_legacy_sync_image_path(&content_type, &content, &source))
                    .then(|| inline_image(&content, &source, &data_dir)).flatten();
                match inline {
                    Some(data_url) => content = data_url,
                    None => {
                        unreadable += 1;
                        continue;
                    }
                }
            }
            let computed = resolved_hash(&content_type, &content, stored_hash);
            let html_content = html_content.filter(|_| content_type == "rich_text");
            items.push(Item {
                content_type,
                content,
                content_hash: computed,
                hash_version: if hash_version > 0 { hash_version } else { 2 },
                deleted_at: 0,
                html_content: if is_sync_source(&source) {
                    html_content.as_deref().and_then(tiez_core::services::clipboard::strip_sync_rich_markers)
                } else {
                    html_content
                },
                content_blob_hash: None,
                html_blob_hash: None,
                source_app: source,
                timestamp,
                updated_at: if sync_at > 0 { sync_at } else { timestamp },
                updated_by: sync_by,
                preview,
                is_pinned: pinned == 1,
                tags,
                use_count,
                pinned_order,
            });
        }
    }
    if let Some(reader) = reader {
        items_tombstones(&reader, prefs, &mut items)?;
    } else {
        let writer = core.db.conn.lock().map_err(|_| collection_error())?;
        items_tombstones(&writer, prefs, &mut items)?;
    }
    revision.check()?;
    assign_device(&mut items, cfg);
    Ok(HistoryRows { items, revision, excluded, unreadable })
}

fn items_tombstones(conn: &rusqlite::Connection, prefs: &Prefs, items: &mut Vec<Item>) -> Result<(), String> {
    let mut stmt = conn
        .prepare(
            "SELECT content_type, content_hash, hash_version, deleted_at
             FROM cloud_sync_tombstones
             ORDER BY deleted_at ASC",
        )
        .map_err(|_| collection_error())?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?))
    }).map_err(|_| collection_error())?;
    for row in rows {
        let (content_type, content_hash, hash_version, deleted_at) = row.map_err(|_| collection_error())?;
        if content_hash == 0 || content_type == "emoji_sync" || !prefs.allows(&content_type) {
            continue;
        }
        items.push(Item {
            content_type,
            content: String::new(),
            content_hash,
            hash_version: if hash_version > 0 { hash_version } else { 1 },
            deleted_at,
            html_content: None,
            content_blob_hash: None,
            html_blob_hash: None,
            source_app: "sync".into(),
            timestamp: deleted_at,
            updated_at: deleted_at,
            updated_by: String::new(),
            preview: String::new(),
            is_pinned: false,
            tags: Vec::new(),
            use_count: 0,
            pinned_order: 0,
        });
    }
    Ok(())
}

async fn sync_http(core: &Core, cfg: &Config, local: &[Item], upload: UploadRevision<'_>) -> Result<Outcome, String> {
    let entries: Vec<Item> = local.iter().filter(|item| revision(item) > cfg.cursor).cloned().collect();
    let body = serde_json::json!({
        "device_id": cfg.device_id,
        "cursor": cfg.cursor,
        "entries": entries,
    });
    let endpoint = format!("{}/api/v1/clipboard/sync", cfg.url.trim_end_matches('/'));
    let client = http_client()?;
    let mut request = client.post(endpoint).json(&body);
    if !cfg.api_key.trim().is_empty() {
        request = request.bearer_auth(cfg.api_key.trim());
    }
    let request = request.build().map_err(|e| e.to_string())?;
    upload.check()?;
    let response = client.execute(request).await.map_err(|e| format!("HTTP 同步失败：{e}。没有改本地历史。"))?;
    if !response.status().is_success() {
        return Err(format!("HTTP 同步返回 {}。没有改本地历史，也没有推进游标。", response.status()));
    }
    let bytes = read_response_limited(response, MAX_DOCUMENT).await?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| {
        format!("HTTP 响应不是完整 JSON。已停止合并，没有推进 cloud_sync_cursor。{HOST_LIMIT}")
    })?;
    gate(&value, Gate::Http, "HTTP 响应")?;
    let parsed: HttpBody = serde_json::from_value(value).map_err(|e| format!("HTTP 响应字段类型不符：{e}"))?;
    let mut remote = parsed.entries;
    let (received, generation) = apply_complete(core, &mut remote, &cfg.prefs)?;
    let local_max = entries.iter().map(revision).max().unwrap_or(cfg.cursor);
    let remote_max = remote.iter().map(revision).max().unwrap_or(cfg.cursor);
    let next = cfg.cursor.max(parsed.cursor.unwrap_or_default()).max(local_max).max(remote_max);
    core.save_setting(HTTP_CURSOR.into(), next.to_string()).map_err(|e| e.to_string())?;
    Ok(Outcome { uploaded: entries.len(), received, apply_generation: generation, note: String::new(), failed: false })
}

#[derive(Deserialize)]
struct HttpBody {
    #[serde(default)]
    cursor: Option<i64>,
    #[serde(default)]
    entries: Vec<Item>,
}

async fn push_history_ops(
    core: &Core, client: &reqwest::Client, cfg: &Config, paths: &Paths, head: &mut SyncHead,
    rows: &HistoryRows<'_>,
) -> Result<usize, String> {
    let (deltas, index) = incremental(core, &rows.items)?;
    let revision = rows.revision;
    let mut cache = load_map(core, BLOB_CACHE);
    let mut uploaded = 0;
    if !deltas.is_empty() {
        let published = head.devices.get(&cfg.device_id).map(|d| d.latest_op_seq).unwrap_or(0);
        let mut next_seq = setting_i64(core, LOCAL_SEQ, 0).max(published);
        let count = deltas.len();
        let mut batch = Vec::with_capacity(OP_BATCH);
        let mut batch_bytes = 0;
        for item in deltas {
            let (op, bytes) = PendingOp::prepare(item)?;
            if batch.len() == OP_BATCH || bytes > OP_PAYLOAD_BUDGET - batch_bytes {
                next_seq = publish_ops_batch(client, cfg, paths, &mut cache, &batch, next_seq, revision).await?;
                batch.clear();
                batch_bytes = 0;
            }
            batch_bytes += bytes;
            batch.push(op);
        }
        next_seq = publish_ops_batch(client, cfg, paths, &mut cache, &batch, next_seq, revision).await?;
        bump(head, &cfg.device_id, |device| device.latest_op_seq = device.latest_op_seq.max(next_seq));
        head.updated_at = cloud::now_ms();
        put_head(client, cfg, &paths.head, head).await?;
        update_index(core, index)?;
        uploaded += count;
    }

    save_map(core, BLOB_CACHE, &cache);
    Ok(uploaded)
}

async fn sync_webdav(core: &Core, cfg: &Config, force: bool) -> Result<Outcome, String> {
    // A valid shared head is a prerequisite. After that point each collection
    // owns its own completion marker and never interprets another one's text.
    let client = http_client()?;
    let paths = ensure_dirs(&client, cfg).await?;
    let now = cloud::now_ms();
    let mut errors = Vec::new();
    // Created before the first head rebuild: a device whose snapshot is
    // rejected there is intercepted for the whole round exactly like one a
    // pull rejects, instead of only marking the history pull incomplete.
    let mut blocked = HashSet::new();
    let mut head = resolve_head(core, &client, cfg, &paths, now, &mut errors, &mut blocked).await?;
    let (mut uploaded, mut received, mut excluded) = (0, 0, 0);
    let mut history_complete = false;
    match collect_local(core, cfg) {
        Ok(rows) => {
            excluded = rows.excluded;
            history_complete = rows.unreadable == 0;
            if !history_complete {
                errors.push(format!("{} 条历史读取失败，保留原设备快照和日志。", rows.unreadable));
            }
            match push_history_ops(core, &client, cfg, &paths, &mut head, &rows).await {
                Ok(n) => uploaded += n,
                Err(e) => {
                    history_complete = false;
                    errors.push(format!("历史日志发布失败：{e}"));
                }
            }
        }
        Err(e) => errors.push(format!("历史读取失败，保留原快照和日志：{e}")),
    }

    let stale = match pull_ops(core, &client, cfg, &paths, &head, &mut errors, &mut blocked).await {
        Ok((count, _, stale)) => { received += count; stale }
        Err(e) => { errors.push(format!("拉取日志失败：{e}")); false }
    };
    if stale {
        match rebuild_head(&client, cfg, &paths, &head, &mut errors, &mut blocked).await {
            Ok(rebuilt) if rebuilt != head => {
                head = rebuilt;
                head.updated_at = cloud::now_ms();
                if let Err(err) = put_head(&client, cfg, &paths.head, &head).await {
                    errors.push(err);
                } else if let Err(err) = save_i64(core, LAST_REBUILD, now) { errors.push(err); }
            }
            Ok(_) => {}
            Err(e) => errors.push(format!("设备头重建失败：{e}")),
        }
        match pull_ops_listed(core, &client, cfg, &paths, &mut errors, &mut blocked).await {
            Ok((n, _)) => received += n,
            Err(e) => errors.push(format!("补拉日志失败：{e}")),
        }
    }

    let interval = cfg.snapshot_interval_secs;
    let scheduled = |key: &str| force || due(setting_i64(core, key, 0), now, interval);
    let mark = |key: &str, errors: &mut Vec<String>| {
        if let Err(e) = save_i64(core, key, now) { errors.push(format!("同步进度保存失败：{e}")); }
    };
    let cold = progress_map(core, OP_CURSOR).is_ok_and(|map| map.is_empty());
    if stale || force || due(setting_i64(core, LAST_PULL, 0), now, pull_interval(cold, interval)) {
        match pull_snapshots(core, &client, cfg, &paths, &head, &mut errors, &mut blocked).await {
            Ok(progress) => {
                received += progress.count;
                if progress.complete { mark(LAST_PULL, &mut errors); }
            }
            Err(e) => errors.push(format!("历史快照拉取失败：{e}")),
        }
    }
    if scheduled(SETTINGS_PULL) {
        match pull_settings(core, &client, cfg, &paths, &head).await {
            Ok(n) => { received += n; mark(SETTINGS_PULL, &mut errors); }
            Err(e) => errors.push(format!("设置拉取失败：{e}")),
        }
    }
    if cfg.prefs.emoji {
        let pull_key = format!("{EMOJI_PULL}_{:x}", emoji_target(cfg, &paths));
        if stale || scheduled(&pull_key) {
            match pull_emoji(core, &client, cfg, &paths, &blocked, &mut errors).await {
                Ok(progress) => {
                    received += progress.count;
                    if progress.complete { mark(&pull_key, &mut errors); }
                }
                Err(e) => errors.push(format!("表情快照拉取失败：{e}")),
            }
        }
        match push_emoji(core, &client, cfg, &paths, &mut head).await {
            Ok(n) => uploaded += n,
            Err(e) => errors.push(format!("表情同步失败，保留已有集合：{e}")),
        }
    }
    if history_complete && scheduled(LAST_PUSH) {
        // Inbound merges can change the local generation. Recollect and check
        // the exact rows used for the snapshot before considering cleanup.
        match collect_local(core, cfg) {
            Ok(rows) if rows.unreadable == 0 => {
                excluded = rows.excluded;
                match push_full_snapshot(core, &client, cfg, &paths, &rows.items, &mut head, rows.revision).await {
                    Ok((count, seq)) => {
                        uploaded += count;
                        mark(LAST_PUSH, &mut errors);
                        if let Err(e) = cleanup_own_ops(&client, cfg, &paths.ops, seq, &rows.items).await {
                            errors.push(format!("已发布历史快照，日志清理失败：{e}"));
                        }
                    }
                    Err(e) => errors.push(format!("历史快照发布失败：{e}")),
                }
            }
            Ok(_) => errors.push("历史复核失败，保留已有快照和日志。".into()),
            Err(e) => errors.push(format!("历史复核失败，保留已有快照和日志：{e}")),
        }
    }
    if scheduled(SETTINGS_PUSH) {
        match push_settings(core, &client, cfg, &paths, &mut head).await {
            Ok(n) => { uploaded += n; mark(SETTINGS_PUSH, &mut errors); }
            Err(e) => errors.push(format!("设置发布失败：{e}")),
        }
    }
    let failed = !errors.is_empty();
    let mut notices = errors;
    if excluded > 0 { notices.push(policy_notice(excluded)); }
    Ok(Outcome {
        uploaded, received, failed,
        apply_generation: if cloud::apply_active() { cloud::generation() } else { 0 },
        note: notices.join(" "),
    })
}

fn pull_interval(cold: bool, snapshot_secs: i64) -> i64 {
    if cold { (5 * 60).min(snapshot_secs) } else { snapshot_secs }
}

fn due(last_ms: i64, now_ms: i64, interval_secs: i64) -> bool {
    last_ms <= 0 || now_ms.saturating_sub(last_ms) >= interval_secs.saturating_mul(1000)
}

async fn push_full_snapshot(
    core: &Core,
    client: &reqwest::Client,
    cfg: &Config,
    paths: &Paths,
    local: &[Item],
    head: &mut SyncHead,
    revision: UploadRevision<'_>,
) -> Result<(usize, i64), String> {
    #[derive(Serialize)]
    struct Snapshot<'a> {
        device_id: &'a str,
        updated_at: i64,
        latest_op_seq: i64,
        entries: &'a [Item],
    }

    let seq = setting_i64(core, LOCAL_SEQ, 0);
    let body = encode_document(&Snapshot {
        device_id: &cfg.device_id,
        updated_at: cloud::now_ms(),
        latest_op_seq: seq,
        entries: local,
    }).map_err(|err| format!("设备快照未发布，已有快照和操作日志已保留。{err}"))?;
    let rel = format!("{}/{}.json", paths.devices.trim_end_matches('/'), cfg.device_id);
    if let Err(err) = put_guarded(client, cfg, &rel, body, Gate::Snapshot, Some(revision)).await {
        return Err(format!("{err} 本次没有覆盖设备快照。"));
    }
    let stamp = cloud::now_ms();
    bump(head, &cfg.device_id, |device| {
        device.latest_op_seq = device.latest_op_seq.max(seq);
        device.snapshot_updated_at = device.snapshot_updated_at.max(stamp);
        device.snapshot_op_seq = device.snapshot_op_seq.max(seq);
    });
    head.updated_at = cloud::now_ms();
    put_head(client, cfg, &paths.head, head).await.map_err(|err| {
        format!("设备快照已上传，但设备头未更新，保留操作日志。{err}")
    })?;
    Ok((local.len(), seq))
}

async fn push_settings(
    core: &Core, client: &reqwest::Client, cfg: &Config, paths: &Paths, head: &mut SyncHead,
) -> Result<usize, String> {
    let settings = syncable_settings(core)?;
    let settings_body = serde_json::to_vec(&serde_json::json!({
        "device_id": cfg.device_id,
        "updated_at": cloud::now_ms(),
        "settings": settings,
    })).map_err(|e| e.to_string())?;
    let settings_rel = format!("{}/{}.json", paths.settings.trim_end_matches('/'), cfg.device_id);
    put_guarded(client, cfg, &settings_rel, settings_body, Gate::Settings, None).await?;
    let stamp = cloud::now_ms();
    bump(head, &cfg.device_id, |device| device.settings_updated_at = device.settings_updated_at.max(stamp));
    head.updated_at = stamp;
    put_head(client, cfg, &paths.head, head).await?;
    Ok(settings.len())
}

/// `blocked` is this round's interception set. Both rebuild paths add every
/// device whose history snapshot fails validation, so the rebuild phase and
/// the actual pulls intercept the same devices.
async fn resolve_head(
    core: &Core,
    client: &reqwest::Client,
    cfg: &Config,
    paths: &Paths,
    now: i64,
    notes: &mut Vec<String>,
    blocked: &mut HashSet<String>,
) -> Result<SyncHead, String> {
    let existing = match fetch_doc(client, cfg, &paths.head).await? {
        Doc::Missing => None,
        Doc::Value(value) => {
            gate(&value, Gate::Head, &paths.head)?;
            Some(serde_json::from_value::<SyncHead>(value).map_err(|e| {
                format!("head.json 字段类型不符：{e}。已停止覆盖。{HOST_LIMIT}")
            })?)
        }
    };
    let rebuild = existing.is_none() || due(setting_i64(core, LAST_REBUILD, 0), now, HEAD_REBUILD_MS / 1000);
    if !rebuild {
        return Ok(existing.unwrap_or_default());
    }
    match rebuild_head(client, cfg, paths, existing.as_ref().unwrap_or(&SyncHead::default()), notes, blocked).await {
        Ok(mut rebuilt) => {
            rebuilt.updated_at = cloud::now_ms();
            if existing.as_ref() != Some(&rebuilt) {
                put_head(client, cfg, &paths.head, &rebuilt).await?;
            }
            save_i64(core, LAST_REBUILD, now).ok();
            Ok(rebuilt)
        }
        Err(err) => {
            if let Some(head) = existing {
                notes.push(format!("没有改写 head.json：{err}"));
                Ok(head)
            } else {
                Err(err)
            }
        }
    }
}

async fn rebuild_head(
    client: &reqwest::Client,
    cfg: &Config,
    paths: &Paths,
    previous: &SyncHead,
    notes: &mut Vec<String>,
    blocked: &mut HashSet<String>,
) -> Result<SyncHead, String> {
    let mut head = SyncHead { updated_at: cloud::now_ms(), ..SyncHead::default() };
    for (device_id, seq) in list_ops(client, cfg, &paths.ops).await? {
        bump(&mut head, &device_id, |device| device.latest_op_seq = device.latest_op_seq.max(seq));
    }
    for device_id in list_json_ids(client, cfg, &paths.devices).await? {
        match fetch_doc(client, cfg, &format!("{}/{device_id}.json", paths.devices.trim_end_matches('/'))).await? {
            Doc::Missing => {}
            Doc::Value(value) => match checked_snapshot(value, &device_id, &device_id) {
                Ok(snapshot) => {
                    let updated = snapshot.updated_at;
                    let seq = snapshot.latest_op_seq;
                    bump(&mut head, &device_id, |device| {
                        device.latest_op_seq = device.latest_op_seq.max(seq);
                        device.snapshot_updated_at = device.snapshot_updated_at.max(updated);
                        device.snapshot_op_seq = device.snapshot_op_seq.max(seq);
                    });
                }
                Err(err) => {
                    // The pulls consult this same set, which also matches the
                    // normalized identifier of the registered request name.
                    blocked.insert(device_id.clone());
                    if let Some(old) = previous.devices.get(&device_id) {
                        bump(&mut head, &device_id, |device| {
                            device.latest_op_seq = device.latest_op_seq.max(old.latest_op_seq).max(old.snapshot_op_seq);
                            device.snapshot_updated_at = old.snapshot_updated_at;
                            device.snapshot_op_seq = old.snapshot_op_seq;
                        });
                    }
                    notes.push(format!("{err} 重建 head 时保留了该设备原来的快照时间，没有覆盖快照，本轮不再拉取该设备。"));
                }
            },
        }
    }
    for device_id in list_json_ids(client, cfg, &paths.settings).await? {
        let rel = format!("{}/{device_id}.json", paths.settings.trim_end_matches('/'));
        match fetch_doc(client, cfg, &rel).await? {
            Doc::Missing => {}
            Doc::Value(value) => match gate(&value, Gate::Settings, &rel) {
                Ok(()) => {
                    let updated = value.get("updated_at").and_then(Value::as_i64).unwrap_or(0);
                    bump(&mut head, &device_id, |device| device.settings_updated_at = device.settings_updated_at.max(updated));
                }
                Err(err) => {
                    if let Some(old) = previous.devices.get(&device_id) {
                        bump(&mut head, &device_id, |device| device.settings_updated_at = old.settings_updated_at);
                    }
                    notes.push(format!("{err} 没有覆盖这份设置快照。"));
                }
            },
        }
    }
    Ok(head)
}

#[derive(Deserialize)]
struct OpsBatch {
    device_id: String,
    seq: i64,
    entries: Vec<Item>,
}

// Never use an untrusted body sequence as a high-water mark. The caller
// supplies the exact device and sequence used to construct the GET path.
fn checked_batch(value: Value, id: &str, seq: i64, rel: &str) -> Result<OpsBatch, String> {
    gate(&value, Gate::Ops, rel)?;
    let batch: OpsBatch = serde_json::from_value(value)
        .map_err(|_| format!("{rel} 日志字段类型不符。"))?;
    if id.is_empty() || seq <= 0 || batch.device_id != id || batch.seq != seq {
        return Err(format!("{rel} 日志设备或序号与文件名不一致。"));
    }
    Ok(batch)
}

async fn receive_op(
    core: &Core, client: &reqwest::Client, cfg: &Config, paths: &Paths, id: &str, seq: i64,
) -> Result<Option<(usize, u64)>, String> {
    let rel = format!("{}/{}", paths.ops.trim_end_matches('/'), ops_name(id, seq));
    let Doc::Value(value) = fetch_doc(client, cfg, &rel).await? else { return Ok(None) };
    let mut batch = checked_batch(value, id, seq, &rel)?;
    enrich(client, cfg, &paths.blobs, &mut batch.entries).await?;
    apply_complete(core, &mut batch.entries, &cfg.prefs).map(Some)
}

async fn pull_ops(
    core: &Core, client: &reqwest::Client, cfg: &Config, paths: &Paths,
    head: &SyncHead, notes: &mut Vec<String>, blocked: &mut HashSet<String>,
) -> Result<(usize, u64, bool), String> {
    let mut cursors = progress_map(core, OP_CURSOR)?;
    let (mut received, mut generation, mut stale, mut pulled) = (0, 0, false, 0);
    'devices: for (id, device) in &head.devices {
        let mut last = cursors.get(id).copied().unwrap_or(0);
        if same_device(id, &cfg.device_id) || device_blocked(blocked, id) || device.latest_op_seq <= last { continue; }
        for seq in (last + 1)..=device.latest_op_seq {
            if pulled >= MAX_OP_PULL {
                notes.push("本轮操作日志达到 2000 批，其余留到下一次。".into());
                break 'devices;
            }
            pulled += 1;
            match receive_op(core, client, cfg, paths, id, seq).await {
                Ok(Some((count, gen))) => {
                    received += count;
                    generation = generation.max(gen);
                    last = seq;
                    cursors.insert(id.clone(), seq);
                }
                Ok(None) => {
                    stale = true;
                    break;
                }
                Err(err) => {
                    blocked.insert(id.clone());
                    notes.push(format!("{err} 该设备本轮停止，游标保留在 {last}。"));
                    break;
                }
            }
        }
    }
    save_cursor_map(core, &cursors)?;
    Ok((received, generation, stale))
}

async fn pull_ops_listed(
    core: &Core, client: &reqwest::Client, cfg: &Config, paths: &Paths,
    notes: &mut Vec<String>, blocked: &mut HashSet<String>,
) -> Result<(usize, u64), String> {
    let refs = list_ops(client, cfg, &paths.ops).await?;
    let mut cursors = progress_map(core, OP_CURSOR)?;
    let (mut received, mut generation) = (0, 0);
    for (id, seq) in refs {
        let last = cursors.get(&id).copied().unwrap_or(0);
        if same_device(&id, &cfg.device_id) || device_blocked(blocked, &id) || seq <= last { continue; }
        match receive_op(core, client, cfg, paths, &id, seq).await {
            Ok(Some((count, gen))) => {
                received += count;
                generation = generation.max(gen);
                cursors.insert(id, seq);
            }
            result => {
                let err = result.err().unwrap_or_else(|| "枚举的操作日志已缺失。".into());
                notes.push(format!("{err} 该设备本轮停止，游标保留在 {last}。"));
                blocked.insert(id);
            }
        }
    }
    save_cursor_map(core, &cursors)?;
    Ok((received, generation))
}

struct PullProgress {
    count: usize,
    complete: bool,
}

async fn pull_snapshots(
    core: &Core,
    client: &reqwest::Client,
    cfg: &Config,
    paths: &Paths,
    head: &SyncHead,
    notes: &mut Vec<String>,
    blocked: &mut HashSet<String>,
) -> Result<PullProgress, String> {
    // A device rejected by a head rebuild is in `blocked` too.
    let mut complete = blocked.is_empty();
    let mut devices: Vec<(String, i64)> = head
        .devices
        .iter()
        .filter(|(id, device)| !same_device(id, &cfg.device_id) && device.snapshot_updated_at > 0)
        .map(|(id, device)| (id.clone(), device.snapshot_updated_at))
        .collect();
    devices.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut remote = Vec::new();
    let mut origins = Vec::new();
    let mut attempted = 0;
    for (device_id, _) in devices {
        if device_blocked(blocked, &device_id) { continue; }
        if attempted >= MAX_DEVICES { break; }
        attempted += 1;
        let rel = format!("{}/{device_id}.json", paths.devices.trim_end_matches('/'));
        let result = async {
            let Doc::Value(value) = fetch_doc(client, cfg, &rel).await? else {
                return Err(format!("{rel} 在设备头中有记录，但历史快照不存在。"));
            };
            let mut snapshot = checked_snapshot(value, &device_id, &rel)?;
            enrich(client, cfg, &paths.blobs, &mut snapshot.entries).await?;
            Ok(snapshot.entries)
        }.await;
        match result {
            Ok(entries) => {
                let index = origins.len();
                origins.push(device_id);
                remote.extend(entries.into_iter().map(|entry| (index, entry)));
            }
            Err(err) => {
                complete = false;
                blocked.insert(device_id);
                notes.push(format!("{err} 本轮未合并该设备的历史快照，稍后重试。"));
            }
        }
    }
    if remote.is_empty() { return Ok(PullProgress { count: 0, complete }); }
    // Preserve cross-device ordering and a single retention/echo boundary,
    // but isolate an apply failure to the snapshot that supplied the row.
    remote.sort_by_key(|(_, item)| revision(item));
    let mut stopped: Vec<_> = origins.iter().map(|id| device_blocked(blocked, id)).collect();
    let (count, _) = cloud::apply_session(core, |checked| {
        let mut count = 0;
        for (index, item) in &mut remote {
            if stopped[*index] { continue; }
            match cloud::apply_history_items(core, std::slice::from_mut(item), &cfg.prefs, checked) {
                Ok(n) => count += n,
                Err(err) => {
                    complete = false;
                    blocked.insert(origins[*index].clone());
                    for (flag, id) in stopped.iter_mut().zip(&origins) {
                        *flag = device_blocked(blocked, id);
                    }
                    notes.push(format!("设备 {} 历史快照应用中断，稍后重试。{err}", origins[*index]));
                }
            }
        }
        Ok(count)
    })?;
    Ok(PullProgress { count, complete })
}

#[derive(Deserialize)]
struct DeviceSnapshot {
    device_id: String,
    updated_at: i64,
    #[serde(default)]
    latest_op_seq: i64,
    entries: Vec<Item>,
}

fn checked_snapshot(value: Value, id: &str, rel: &str) -> Result<DeviceSnapshot, String> {
    gate(&value, Gate::Snapshot, rel)?;
    let snapshot: DeviceSnapshot = serde_json::from_value(value)
        .map_err(|_| format!("{rel} 历史快照字段类型不符。"))?;
    if snapshot.updated_at <= 0 || snapshot.latest_op_seq < 0 {
        return Err(format!("{rel} 历史快照时间或序号无效。"));
    }
    if id.trim().is_empty() || snapshot.device_id != id {
        return Err(format!("{rel} 历史快照设备标识与文件名不一致。"));
    }
    if !snapshot.entries.iter().all(|item| history_type(&item.content_type)) {
        return Err(format!("{rel} 历史快照包含表情或其他非历史条目。"));
    }
    Ok(snapshot)
}

async fn pull_settings(
    core: &Core,
    client: &reqwest::Client,
    cfg: &Config,
    paths: &Paths,
    head: &SyncHead,
) -> Result<usize, String> {
    let last = setting_i64(core, SETTINGS_APPLIED, 0);
    let Some((device_id, latest)) = head
        .devices
        .iter()
        .filter(|(id, device)| !same_device(id, &cfg.device_id) && device.settings_updated_at > 0)
        .map(|(id, device)| (id.clone(), device.settings_updated_at))
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
    else {
        return Ok(0);
    };
    if latest <= last {
        return Ok(0);
    }
    let rel = format!("{}/{device_id}.json", paths.settings.trim_end_matches('/'));
    let Doc::Value(value) = fetch_doc(client, cfg, &rel).await? else { return Err("设备设置快照缺失。".into()) };
    gate(&value, Gate::Settings, &rel)?;
    let updated = value.get("updated_at").and_then(Value::as_i64).unwrap_or(0);
    if updated <= last {
        return Ok(0);
    }
    let Some(map) = value.get("settings").and_then(Value::as_object) else { return Ok(0) };
    let current = syncable_settings(core)?;
    let mut changed = 0usize;
    for (key, raw) in map {
        let Some(text) = raw.as_str().filter(|value| settings_value_allowed(key, value)) else { continue };
        if current.get(key).map(String::as_str) == Some(text) {
            continue;
        }
        core.save_setting(key.clone(), text.to_string()).map_err(|e| e.to_string())?;
        changed += 1;
    }
    save_i64(core, SETTINGS_APPLIED, updated)?;
    Ok(changed)
}

fn history_type(kind: &str) -> bool {
    database::uses_text_content_hash(kind) || kind == "image"
}

// Compatibility reads allow omitted fields. Destructive cleanup requires
// explicit evidence, including a zero deletion marker for live entries.
fn explicit_history_version(raw: &Value) -> bool {
    let positive = |field: &str| raw.get(field).and_then(Value::as_i64).is_some_and(|n| n > 0);
    if !positive("hash_version") { return false; }
    match raw.get("deleted_at").and_then(Value::as_i64) {
        Some(0) => {
            (positive("updated_at") || positive("timestamp"))
                && (raw.get("updated_at").is_none() || positive("updated_at"))
                && (raw.get("timestamp").is_none() || positive("timestamp"))
        }
        Some(n) => n > 0,
        None => false,
    }
}

fn cleanup_identity(item: &Item) -> Option<((String, i64, i64), i64)> {
    if !history_type(&item.content_type) || !matches!(item.hash_version, 1 | 2)
        || item.content_hash == 0 || item.deleted_at < 0 || !item_payload_is_public(item)
    {
        return None;
    }
    let version = if item.deleted_at > 0 {
        if !item.content.is_empty() || item.html_content.is_some()
            || item.content_blob_hash.is_some() || item.html_blob_hash.is_some()
        {
            return None;
        }
        if revision(item) != item.deleted_at { return None; }
        item.deleted_at
    } else {
        if item.content_type != "rich_text" && (item.html_content.is_some() || item.html_blob_hash.is_some()) {
            return None;
        }
        if item.content_blob_hash.is_some() {
            if !item.content.is_empty() { return None; }
        } else {
            if item.content.trim().is_empty() { return None; }
            let actual = if item.content_type == "image" {
                database::sync_inline_image_hash(&item.content)?
            } else if item.hash_version == 1 {
                database::calc_legacy_text_hash(&item.content) as i64
            } else {
                database::calc_text_hash(&item.content) as i64
            };
            if actual != item.content_hash { return None; }
        }
        revision(item)
    };
    (version > 0).then(|| ((item.content_type.clone(), item.hash_version, item.content_hash), version))
}

fn covered_history(item: &Item, coverage: &HashMap<(String, i64, i64), (i64, &Item)>) -> bool {
    let Some((key, version)) = cleanup_identity(item) else { return false };
    let Some(&(published, saved)) = coverage.get(&key) else { return false };
    if published < version || (published == version && saved.deleted_at != item.deleted_at) {
        return false;
    }
    // The snapshot is inline. Prove referenced bytes against it without
    // downloading attachments or trusting a declared content hash alone.
    if let Some(hash) = &item.content_blob_hash {
        if saved.deleted_at != 0 || sha256_hex(saved.content.as_bytes()) != *hash { return false; }
    }
    if let Some(hash) = &item.html_blob_hash {
        return item.html_content.is_none()
            && saved.html_content.as_ref().is_some_and(|html| sha256_hex(html.as_bytes()) == *hash);
    }
    item.deleted_at > 0 || item.html_content == saved.html_content
}

async fn cleanup_own_ops(client: &reqwest::Client, cfg: &Config, ops: &str, max_seq: i64, snapshot: &[Item]) -> Result<(), String> {
    if max_seq <= 0 {
        return Ok(());
    }
    let mut coverage = HashMap::new();
    for item in snapshot {
        if let Some((key, version)) = cleanup_identity(item) {
            let entry = coverage.entry(key).or_insert((version, item));
            if version > entry.0 { *entry = (version, item); }
        }
    }
    for (device_id, seq) in list_ops(client, cfg, ops).await? {
        if device_id != cfg.device_id || seq > max_seq {
            continue;
        }
        let rel = format!("{}/{}", ops.trim_end_matches('/'), ops_name(&device_id, seq));
        let Doc::Value(value) = fetch_doc(client, cfg, &rel).await? else { continue };
        if !value.get("entries").and_then(Value::as_array)
            .is_some_and(|entries| !entries.is_empty() && entries.iter().all(explicit_history_version))
        {
            continue;
        }
        let Ok(batch) = checked_batch(value, &device_id, seq, &rel) else { continue };
        if batch.entries.iter().all(|item| covered_history(item, &coverage)) {
            delete_if_exists(client, cfg, &rel).await?;
        }
    }
    Ok(())
}

struct PendingBlob {
    kind: &'static str,
    hash: String,
    bytes: Vec<u8>,
}

impl PendingBlob {
    fn new(kind: &'static str, data: String) -> Result<Self, String> {
        if data.len() > blob_limit(kind) {
            return Err("操作日志中的单个附件超过接收限额。".into());
        }
        let bytes = data.into_bytes();
        let hash = sha256_hex(&bytes);
        Ok(Self { kind, hash, bytes })
    }
}

struct PendingOp {
    item: Item,
    blobs: Vec<PendingBlob>,
}

impl PendingOp {
    fn prepare(mut item: Item) -> Result<(Self, usize), String> {
        let mut blobs = Vec::new();
        if item.deleted_at == 0 {
            let image = item.content_type == "image";
            if image && item.content.is_empty() {
                return Err("图片条目没有正文，已停止上传操作日志。".into());
            }
            if image || item.content.len() > CONTENT_BLOB {
                let blob = PendingBlob::new(if image { "image" } else { "content" }, std::mem::take(&mut item.content))?;
                item.content_blob_hash = Some(blob.hash.clone());
                blobs.push(blob);
            }
            if item.html_content.as_ref().is_some_and(|html| html.len() > HTML_BLOB) {
                let blob = PendingBlob::new("html", item.html_content.take().unwrap_or_default())?;
                item.html_blob_hash = Some(blob.hash.clone());
                blobs.push(blob);
            }
        }
        let encoded_len = encode_document(&item)?.len();
        // Account for each reference, including repeats and server cache hits:
        // the receiver may download the same attachment more than once.
        let bytes = encoded_len + blobs.iter().map(|blob| blob.bytes.len()).sum::<usize>();
        if bytes > OP_PAYLOAD_BUDGET {
            return Err("单条操作及其附件超过一批的接收限额。".into());
        }
        Ok((Self { item, blobs }, bytes))
    }
}

async fn publish_ops_batch(
    client: &reqwest::Client, cfg: &Config, paths: &Paths, cache: &mut HashMap<String, i64>,
    batch: &[PendingOp], last_seq: i64, revision: UploadRevision<'_>,
) -> Result<i64, String> {
    #[derive(Serialize)]
    struct Batch<'a> {
        device_id: &'a str,
        seq: i64,
        updated_at: i64,
        entries: Vec<&'a Item>,
    }

    let seq = last_seq.checked_add(1).ok_or("历史操作序号已达上限。")?;
    let body = encode_document(&Batch {
        device_id: &cfg.device_id,
        seq,
        updated_at: cloud::now_ms(),
        entries: batch.iter().map(|op| &op.item).collect(),
    })?;
    for blob in batch.iter().flat_map(|op| &op.blobs) {
        upload_blob(client, cfg, &paths.blobs, blob, cache, revision).await?;
    }
    let rel = format!("{}/{}", paths.ops.trim_end_matches('/'), ops_name(&cfg.device_id, seq));
    put_guarded(client, cfg, &rel, body, Gate::Ops, Some(revision)).await?;
    save_i64(revision.core, LOCAL_SEQ, seq)?;
    Ok(seq)
}

async fn upload_blob(
    client: &reqwest::Client,
    cfg: &Config,
    blobs: &str,
    blob: &PendingBlob,
    cache: &mut HashMap<String, i64>,
    revision: UploadRevision<'_>,
) -> Result<(), String> {
    let rel = blob_rel(blobs, blob.kind, &blob.hash);
    let key = format!("{:?}", (cfg.url.trim_end_matches('/'), &cfg.username, &rel));
    if cache.contains_key(&key) {
        return Ok(());
    }
    let prefix = &blob.hash[..2];
    mkcol(client, cfg, &format!("{blobs}/{prefix}")).await?;
    put_bytes(client, cfg, &rel, blob.bytes.clone(), "application/octet-stream", Some(revision)).await?;
    cache.insert(key, cloud::now_ms());
    Ok(())
}

async fn enrich(client: &reqwest::Client, cfg: &Config, blobs: &str, items: &mut [Item]) -> Result<(), String> {
    let mut downloaded = 0usize;
    for item in items {
        if !cfg.prefs.allows(&item.content_type) || !item_payload_is_public(item) { continue; }
        if item.deleted_at < 0 || (item.deleted_at > 0 && item.content_hash == 0) {
            return Err("删除记录的时间或内容键无效，请核对后重试。".into());
        }
        if item.deleted_at > 0 { continue; }
        if let Some(hash) = item.content_blob_hash.as_deref() {
            let kind = if item.content_type == "image" { "image" } else { "content" };
            let bytes = download_blob(client, cfg, blobs, kind, hash, MAX_DOCUMENT - downloaded).await?;
            downloaded += bytes.len();
            item.content = if kind == "image" {
                let data = image_data_url(&bytes).ok_or("图片附件格式无效，请重试。")?;
                drop(bytes);
                database::sync_inline_image_hash(&data).ok_or("图片附件解码失败或超出限制，请重试。")?;
                data
            } else {
                String::from_utf8(bytes).map_err(|_| "正文附件编码无效，请重试。")?
            };
        }
        if let Some(hash) = item.html_blob_hash.as_deref() {
            if item.content_type != "rich_text" {
                return Err("非富文本条目引用了 HTML 附件，请核对后重试。".into());
            }
            let bytes = download_blob(client, cfg, blobs, "html", hash, MAX_DOCUMENT - downloaded).await?;
            downloaded += bytes.len();
            item.html_content = Some(String::from_utf8(bytes).map_err(|_| "HTML 附件编码无效，请重试。")?);
        }
        if item.content.trim().is_empty()
            || (item.html_blob_hash.is_some() && item.html_content.as_deref().is_none_or(|s| s.trim().is_empty()))
        {
            return Err("同步正文或所需附件为空，当前批次未确认，请重试。".into());
        }
    }
    Ok(())
}

fn apply_complete(core: &Core, items: &mut [Item], prefs: &Prefs) -> Result<(usize, u64), String> {
    for item in items.iter().filter(|item| item.deleted_at == 0 && prefs.allows(&item.content_type)
        && item_payload_is_public(item))
    {
        if (item.content_blob_hash.is_some() && item.content.trim().is_empty())
            || (item.html_blob_hash.is_some() && item.html_content.as_deref().is_none_or(|s| s.trim().is_empty()))
        {
            return Err("同步附件不完整，当前批次未确认，请重试。".into());
        }
    }
    cloud::apply_items(core, items, prefs)
}

pub(super) fn item_payload_is_public(item: &Item) -> bool {
    !database::has_sensitive_tag(&item.tags)
        && !tiez_core::domain::models::reserved_payload(
            &item.content, &item.preview, item.html_content.as_deref(),
        )
}

async fn download_blob(client: &reqwest::Client, cfg: &Config, blobs: &str, kind: &str, hash: &str, remaining: usize) -> Result<Vec<u8>, String> {
    if !valid_hash(hash) { return Err("同步附件引用无效，请核对后重试。".into()); }
    let rel = blob_rel(blobs, kind, hash);
    let response = send_retry(|| authed(client.get(resource_url(cfg, &rel)), cfg)).await
        .map_err(|_| "下载同步附件失败，请稍后重试。")?;
    if !response.status().is_success() {
        return Err(format!(
            "附件 {rel} 没有下齐（{}）。已停止合并这一批，没有删除本地记录，也没有覆盖云端。{HOST_LIMIT}",
            response.status()
        ));
    }
    let bytes = read_response_limited(response, blob_limit(kind).min(remaining)).await
        .map_err(|_| "同步附件读取失败或超过大小限制，请重试。")?;
    if bytes.is_empty() || sha256_hex(&bytes) != hash {
        return Err("同步附件为空或与声明的摘要不符，请重试。".into());
    }
    Ok(bytes)
}

fn blob_limit(kind: &str) -> usize {
    if kind == "image" {
        database::MAX_ENCODED_IMAGE_BYTES.div_ceil(3) * 4 + 64
    } else {
        MAX_TEXT_BLOB
    }
}

fn encode_document(document: &impl Serialize) -> Result<Vec<u8>, String> {
    use std::io;

    #[derive(Default)]
    struct Document(Vec<u8>);

    impl io::Write for Document {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > MAX_DOCUMENT - self.0.len() {
                return Err(io::Error::other("序列化文档超过接收方的 128 MiB 限额。"));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> { Ok(()) }
    }

    let mut output = Document::default();
    serde_json::to_writer(&mut output, document).map_err(|err| err.to_string())?;
    Ok(output.0)
}

async fn read_response_limited(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, String> {
    if response.content_length().is_some_and(|len| len > limit as u64) {
        return Err("云同步响应超过大小限制。".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if chunk.len() > limit - bytes.len() {
            return Err("云同步响应超过大小限制。".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn blob_rel(blobs: &str, kind: &str, hash: &str) -> String {
    let prefix = if hash.len() >= 2 { &hash[..2] } else { "xx" };
    format!("{blobs}/{prefix}/{kind}_{hash}.blob")
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn sha256_hex(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

async fn put_head(client: &reqwest::Client, cfg: &Config, rel: &str, head: &SyncHead) -> Result<(), String> {
    let body = serde_json::to_vec(head).map_err(|e| e.to_string())?;
    put_guarded(client, cfg, rel, body, Gate::Head, None).await
}

/// Writes `body` over `rel` only when nothing is there yet or the existing
/// document passes the check its kind deserves. A device snapshot is held to
/// the same `checked_snapshot` the pulls apply; it is never simplified away.
async fn put_guarded(client: &reqwest::Client, cfg: &Config, rel: &str, body: Vec<u8>, gate_kind: Gate, revision: Option<UploadRevision<'_>>) -> Result<(), String> {
    if body.len() > MAX_DOCUMENT { return Err("待发布文档超过接收方的 128 MiB 限额。".into()); }
    match fetch_doc(client, cfg, rel).await? {
        Doc::Missing => {}
        Doc::Value(_) if matches!(gate_kind, Gate::Ops) =>
            return Err("日志序号已被占用，已保留原批次，请刷新远端设备头后重试。".into()),
        // The device snapshot about to be replaced must be the one this name
        // denotes: right device identifier, history entries only. A document
        // placed under the wrong device or carrying other items is kept as is.
        Doc::Value(existing) if matches!(gate_kind, Gate::Snapshot) => {
            checked_snapshot(existing, &cfg.device_id, rel)
                .map_err(|err| format!("{err} 已拒绝覆盖，保留原远端文档和本机操作日志。"))?;
        }
        Doc::Value(existing) => gate(&existing, gate_kind, rel)?,
    }
    put_bytes(client, cfg, rel, body, "application/json", revision).await
}

fn gate(value: &Value, kind: Gate, label: &str) -> Result<(), String> {
    let Some(object) = value.as_object() else {
        return Err(format!("{label} 不是 JSON 对象。已停止覆盖。没有改本地历史。{HOST_LIMIT}"));
    };
    let (allowed, required): (&[&str], &[&str]) = match kind {
        Gate::Snapshot => (
            &["device_id", "updated_at", "latest_op_seq", "entries"],
            &["device_id", "updated_at", "entries"],
        ),
        Gate::Settings => (&["device_id", "updated_at", "settings"], &["device_id", "updated_at", "settings"]),
        Gate::Ops => (&["device_id", "seq", "updated_at", "entries"], &["device_id", "seq", "entries"]),
        Gate::Head => (&["updated_at", "devices"], &["devices"]),
        Gate::Http => (&["cursor", "entries"], &["entries"]),
    };
    unknown(object, allowed, label)?;
    for key in required {
        if !object.contains_key(*key) {
            return Err(format!("{label} 缺少 {key}，数据不完整。已停止覆盖。{HOST_LIMIT}"));
        }
    }
    match kind {
        Gate::Snapshot | Gate::Ops => {
            let entries = object.get("entries").and_then(Value::as_array).ok_or_else(|| format!("{label} 的 entries 不是数组。已停止覆盖。"))?;
            for entry in entries {
                gate_item(entry, label)?;
            }
        }
        Gate::Head => {
            let devices = object.get("devices").and_then(Value::as_object).ok_or_else(|| format!("{label} 的 devices 不是对象。已停止覆盖。"))?;
            for (id, device) in devices {
                let Some(fields) = device.as_object() else {
                    return Err(format!("{label} 里设备 {id} 不是对象。已停止覆盖。"));
                };
                unknown(fields, &["latest_op_seq", "snapshot_updated_at", "snapshot_op_seq", "settings_updated_at"], label)?;
                for (key, raw) in fields {
                    if !raw.is_number() {
                        return Err(format!("{label} 里 {key} 不是数字。已停止覆盖。"));
                    }
                }
            }
        }
        Gate::Settings => {
            let settings = object.get("settings").and_then(Value::as_object).ok_or_else(|| format!("{label} 的 settings 不是对象。已停止覆盖。"))?;
            if settings.values().any(|value| !value.is_string()) {
                return Err(format!("{label} 的设置值不都是字符串。已停止覆盖。{HOST_LIMIT}"));
            }
        }
        Gate::Http => {
            if let Some(cursor) = object.get("cursor") {
                if !cursor.is_number() {
                    return Err(format!("{label} 的 cursor 不是数字。已停止合并。"));
                }
            }
            let entries = object.get("entries").and_then(Value::as_array).ok_or_else(|| "HTTP entries 不是数组".to_string())?;
            for entry in entries {
                gate_item(entry, label)?;
            }
        }
    }
    Ok(())
}

fn gate_item(value: &Value, label: &str) -> Result<(), String> {
    let Some(object) = value.as_object() else {
        return Err(format!("{label} 里有一条不是对象。已停止覆盖。"));
    };
    unknown(
        object,
        &[
            "content_type",
            "content",
            "content_hash",
            "hash_version",
            "deleted_at",
            "html_content",
            "content_blob_hash",
            "html_blob_hash",
            "source_app",
            "timestamp",
            "updated_at",
            "updated_by",
            "preview",
            "is_pinned",
            "tags",
            "use_count",
            "pinned_order",
        ],
        label,
    )?;
    if !object.get("content_type").and_then(Value::as_str).is_some() {
        return Err(format!("{label} 里有条目缺少 content_type。已停止覆盖。"));
    }
    for key in ["content", "source_app", "updated_by", "preview"] {
        if let Some(raw) = object.get(key) {
            if !raw.is_string() {
                return Err(format!("{label} 的 {key} 不是字符串。已停止覆盖。"));
            }
        }
    }
    for key in ["content_hash", "hash_version", "deleted_at", "timestamp", "updated_at", "pinned_order", "use_count"] {
        if let Some(raw) = object.get(key) {
            if !raw.is_number() {
                return Err(format!("{label} 的 {key} 不是数字。已停止覆盖。"));
            }
        }
    }
    for key in ["html_content", "content_blob_hash", "html_blob_hash"] {
        if let Some(raw) = object.get(key) {
            if !(raw.is_string() || raw.is_null()) {
                return Err(format!("{label} 的 {key} 类型不符。已停止覆盖。"));
            }
        }
    }
    if let Some(raw) = object.get("is_pinned") {
        if !raw.is_boolean() {
            return Err(format!("{label} 的 is_pinned 不是布尔值。已停止覆盖。"));
        }
    }
    if let Some(tags) = object.get("tags") {
        let ok = tags.as_array().is_some_and(|rows| rows.iter().all(Value::is_string));
        if !ok {
            return Err(format!("{label} 的 tags 不是字符串数组。已停止覆盖。"));
        }
    }
    Ok(())
}

fn unknown(object: &Map<String, Value>, allowed: &[&str], label: &str) -> Result<(), String> {
    if let Some(key) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(format!("{label} 含有不认识的字段 {key}。已停止覆盖，避免简化写入丢掉原字段。{HOST_LIMIT}"));
    }
    Ok(())
}

async fn fetch_doc(client: &reqwest::Client, cfg: &Config, rel: &str) -> Result<Doc, String> {
    fetch_bounded(client, cfg, rel, MAX_DOCUMENT).await
}

async fn fetch_bounded(client: &reqwest::Client, cfg: &Config, rel: &str, limit: usize) -> Result<Doc, String> {
    let response = send_retry(|| authed(client.get(resource_url(cfg, rel)), cfg)).await?;
    let status = response.status().as_u16();
    if status == 404 {
        return Ok(Doc::Missing);
    }
    if !response.status().is_success() {
        return Err(format!("读取 {rel} 失败（{status}）。已停止写入。{HOST_LIMIT}"));
    }
    let bytes = read_response_limited(response, limit).await.map_err(|e| format!("读取 {rel} 失败，{e}"))?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(format!("{rel} 是空文档，已停止覆盖。"));
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(value) => Ok(Doc::Value(value)),
        Err(_) => Err(format!("{rel} 不是完整的 JSON。已停止覆盖。没有改本地历史。{HOST_LIMIT}")),
    }
}

async fn ensure_dirs(client: &reqwest::Client, cfg: &Config) -> Result<Paths, String> {
    let base = cfg.base_path.trim_matches('/').to_string();
    let join = |name: &str| if base.is_empty() { name.to_string() } else { format!("{base}/{name}") };
    let paths = Paths {
        devices: join("devices"),
        settings: join("settings"),
        ops: join("ops"),
        head: if base.is_empty() { "head.json".into() } else { format!("{base}/head.json") },
        blobs: join("blobs"),
        emoji: join("emoji"),
    };
    let mut current = String::new();
    for segment in base.split('/').filter(|s| !s.is_empty()) {
        current = if current.is_empty() { segment.into() } else { format!("{current}/{segment}") };
        mkcol(client, cfg, &current).await?;
    }
    mkcol(client, cfg, &paths.devices).await?;
    mkcol(client, cfg, &paths.settings).await?;
    mkcol(client, cfg, &paths.ops).await?;
    mkcol(client, cfg, &paths.blobs).await?;
    Ok(paths)
}

async fn mkcol(client: &reqwest::Client, cfg: &Config, rel: &str) -> Result<(), String> {
    let key = format!("{:?}", (&cfg.url, &cfg.username, rel));
    if KNOWN_DIRS.lock().ok().and_then(|g| g.as_ref().map(|s| s.contains(&key))).unwrap_or(false) {
        return Ok(());
    }
    let method = Method::from_bytes(b"MKCOL").map_err(|e| e.to_string())?;
    let response = send_retry(|| authed(client.request(method.clone(), collection_url(cfg, rel)), cfg)).await?;
    if matches!(response.status().as_u16(), 200 | 201 | 204 | 301 | 405 | 409) {
        if let Ok(mut guard) = KNOWN_DIRS.lock() {
            guard.get_or_insert_with(HashSet::new).insert(key);
        }
        Ok(())
    } else {
        Err(format!("创建目录 {rel} 失败（{}）。已停止同步，没有覆盖已有文件。", response.status()))
    }
}

async fn put_bytes(client: &reqwest::Client, cfg: &Config, rel: &str, body: Vec<u8>, content_type: &str, revision: Option<UploadRevision<'_>>) -> Result<(), String> {
    let response = send_retry_checked(|| {
        authed(client.put(resource_url(cfg, rel)), cfg).header("Content-Type", content_type).body(body.clone())
    }, revision).await?;
    if response.status().is_success() || response.status().as_u16() == 204 {
        Ok(())
    } else {
        Err(format!("写入 {rel} 失败（{}）。已停止后续覆盖。", response.status()))
    }
}

async fn delete_if_exists(client: &reqwest::Client, cfg: &Config, rel: &str) -> Result<(), String> {
    let response = send_retry(|| authed(client.delete(resource_url(cfg, rel)), cfg)).await?;
    if matches!(response.status().as_u16(), 200 | 202 | 204 | 404) {
        Ok(())
    } else {
        Err(format!("删除 {rel} 失败（{}）", response.status()))
    }
}

async fn list_json_ids(client: &reqwest::Client, cfg: &Config, rel: &str) -> Result<Vec<String>, String> {
    let names = propfind(client, cfg, rel).await?;
    let mut ids = Vec::new();
    for name in names {
        let Some(id) = name.strip_suffix(".json") else { continue };
        if id.is_empty() || id == "head" || ids.iter().any(|e: &String| e == id) {
            continue;
        }
        ids.push(id.to_string());
    }
    Ok(ids)
}

async fn list_ops(client: &reqwest::Client, cfg: &Config, rel: &str) -> Result<Vec<(String, i64)>, String> {
    let mut refs = Vec::new();
    for name in propfind(client, cfg, rel).await? {
        let Some(stem) = name.strip_suffix(".json") else { continue };
        let Some((device_id, seq)) = stem.rsplit_once("__") else { continue };
        let Ok(seq) = seq.parse::<i64>() else { continue };
        if device_id.is_empty() || seq <= 0 || name != ops_name(device_id, seq) {
            continue;
        }
        refs.push((device_id.to_string(), seq));
    }
    refs.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    Ok(refs)
}

async fn propfind(client: &reqwest::Client, cfg: &Config, rel: &str) -> Result<Vec<String>, String> {
    let method = Method::from_bytes(b"PROPFIND").map_err(|e| e.to_string())?;
    let body = r#"<?xml version="1.0" encoding="utf-8" ?><d:propfind xmlns:d="DAV:"><d:prop><d:getlastmodified /></d:prop></d:propfind>"#;
    let response = send_retry(|| {
        authed(client.request(method.clone(), collection_url(cfg, rel)), cfg)
            .header("Depth", "1")
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(body)
    }).await?;
    let status = response.status();
    if status.as_u16() == 404 {
        return Ok(Vec::new());
    }
    if !status.is_success() && status.as_u16() != 207 {
        return Err(format!("列出 {rel} 失败（{status}）。已停止同步。"));
    }
    let text = response.text().await.map_err(|e| e.to_string())?;
    let mut names = Vec::new();
    let mut rest = text.as_str();
    while let Some(pos) = rest.to_ascii_lowercase().find("href>") {
        rest = &rest[pos + 5..];
        let href = rest.split('<').next().unwrap_or("").trim();
        let decoded = urlencoding::decode(href).unwrap_or(std::borrow::Cow::Borrowed(href));
        if let Some(name) = decoded.trim_end_matches('/').rsplit('/').find(|s| s.ends_with(".json")) {
            if !names.iter().any(|e: &String| e == name) {
                names.push(name.to_string());
            }
        }
    }
    Ok(names)
}

async fn send_retry<F>(build: F) -> Result<reqwest::Response, String>
where
    F: FnMut() -> reqwest::RequestBuilder,
{
    send_retry_checked(build, None).await
}

async fn send_retry_checked<F>(mut build: F, revision: Option<UploadRevision<'_>>) -> Result<reqwest::Response, String>
where
    F: FnMut() -> reqwest::RequestBuilder,
{
    let mut last = "请求失败".to_string();
    for attempt in 0..RETRIES {
        let request = build();
        if let Some(revision) = revision { revision.check()?; }
        match request.send().await {
            Ok(response) if !matches!(response.status().as_u16(), 429 | 500 | 502 | 503 | 504) => return Ok(response),
            Ok(response) => last = format!("HTTP {}", response.status()),
            Err(err) => last = err.to_string(),
        }
        tokio::time::sleep(Duration::from_millis(600 * (attempt as u64 + 1))).await;
    }
    Err(last)
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder().timeout(Duration::from_secs(45)).build().map_err(|e| e.to_string())
}

fn authed(builder: reqwest::RequestBuilder, cfg: &Config) -> reqwest::RequestBuilder {
    if cfg.provider == Provider::Http || cfg.username.trim().is_empty() {
        builder
    } else {
        builder.basic_auth(cfg.username.trim(), Some(cfg.password.clone()))
    }
}

fn resource_url(cfg: &Config, rel: &str) -> String {
    join_url(&cfg.url, rel, false)
}

fn collection_url(cfg: &Config, rel: &str) -> String {
    join_url(&cfg.url, rel, true)
}

pub(super) fn join_url(base: &str, rel: &str, collection: bool) -> String {
    let base = base.trim().trim_end_matches('/');
    let path = rel.split('/').filter(|s| !s.is_empty()).map(|s| urlencoding::encode(s).into_owned()).collect::<Vec<_>>().join("/");
    if collection { format!("{base}/{path}/") } else { format!("{base}/{path}") }
}

fn ops_name(device_id: &str, seq: i64) -> String {
    format!("{}__{:020}.json", device_id, seq.max(0))
}

fn bump(head: &mut SyncHead, device_id: &str, update: impl FnOnce(&mut DeviceHead)) {
    update(head.devices.entry(device_id.to_string()).or_default());
}

struct DigestChanges {
    upserts: Vec<(String, String)>,
    removed: HashMap<String, String>,
}

fn incremental(core: &Core, local: &[Item]) -> Result<(Vec<Item>, DigestChanges), String> {
    let collapsed = collapse(local);
    let mut previous = load_index(core)?;
    let mut deltas = Vec::new();
    let mut upserts = Vec::new();
    for (key, item) in collapsed {
        let digest = digest_for(&item);
        if previous.remove(&key).as_deref() != Some(digest.as_str()) {
            upserts.push((key, digest));
            deltas.push(item);
        }
    }
    deltas.sort_by_key(revision);
    Ok((deltas, DigestChanges { upserts, removed: previous }))
}

fn collapse(items: &[Item]) -> BTreeMap<String, Item> {
    let mut map = BTreeMap::new();
    for item in items {
        let Some(key) = sync_key(item) else { continue };
        let mut normalized = item.clone();
        normalized.content_hash = resolved_hash(&item.content_type, &item.content, item.content_hash);
        let replace = map.get(&key).map(|old: &Item| (revision(&normalized), normalized.updated_by.as_str()) >= (revision(old), old.updated_by.as_str())).unwrap_or(true);
        if replace {
            map.insert(key, normalized);
        }
    }
    map
}

fn sync_key(item: &Item) -> Option<String> {
    let hash = resolved_hash(&item.content_type, &item.content, item.content_hash);
    if hash == 0 { None } else { Some(format!("{}:{}:{hash}", item.content_type, item.hash_version)) }
}

fn digest_for(item: &Item) -> String {
    let tags = serde_json::to_string(&item.tags).unwrap_or_else(|_| "[]".into());
    let html = item.html_content.as_deref().map(database::calc_text_hash).unwrap_or(0);
    let meta = format!(
        "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        resolved_hash(&item.content_type, &item.content, item.content_hash),
        item.hash_version,
        item.timestamp,
        item.updated_at,
        item.updated_by,
        item.deleted_at,
        item.is_pinned,
        item.pinned_order,
        item.use_count,
        html,
        database::calc_text_hash(&item.preview),
        database::calc_text_hash(&item.source_app),
        database::calc_text_hash(&tags)
    );
    database::calc_text_hash(&meta).to_string()
}

fn resolved_hash(content_type: &str, content: &str, stored: i64) -> i64 {
    if stored != 0 {
        return stored;
    }
    if content_type == "image" {
        database::sync_inline_image_hash(content).unwrap_or(0)
    } else if database::uses_text_content_hash(content_type) {
        database::calc_text_hash(content) as i64
    } else {
        0
    }
}

fn revision(item: &Item) -> i64 {
    let updated = if item.updated_at > 0 { item.updated_at } else { item.timestamp };
    item.deleted_at.max(updated)
}

fn load_index(core: &Core) -> Result<HashMap<String, String>, String> {
    let reader = core.db.repo.sync_reader();
    let writer;
    let conn = if let Some(conn) = &reader { conn } else {
        writer = core.db.conn.lock().map_err(|_| collection_error())?;
        &*writer
    };
    let mut stmt = conn.prepare("SELECT sync_key, digest FROM cloud_sync_local_index").map_err(|_| collection_error())?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))).map_err(|_| collection_error())?;
    let mut map = HashMap::new();
    for row in rows {
        let (key, digest) = row.map_err(|_| collection_error())?;
        map.insert(key, digest);
    }
    Ok(map)
}

// Called only after publishing the log and its head. Keep the same atomic
// transition, without re-hashing attachments or rewriting unchanged rows.
fn update_index(core: &Core, changes: DigestChanges) -> Result<(), String> {
    let failed = || tiez_core::error::AppError::Database(
        "云端已更新，本机同步记录未能保存。下次同步会重试操作日志。".into()
    ).to_string();
    let mut conn = core.db.conn.lock().map_err(|_| failed())?;
    let tx = conn.transaction().map_err(|_| failed())?;
    {
        let mut remove = tx.prepare_cached("DELETE FROM cloud_sync_local_index WHERE sync_key=?1 AND digest=?2")
            .map_err(|_| failed())?;
        let mut save = tx.prepare_cached(
            "INSERT INTO cloud_sync_local_index (sync_key, digest) VALUES (?1, ?2)
             ON CONFLICT(sync_key) DO UPDATE SET digest = excluded.digest"
        ).map_err(|_| failed())?;
        for (key, old) in &changes.removed {
            remove.execute([key, old]).map_err(|_| failed())?;
        }
        for (key, digest) in &changes.upserts {
            save.execute([key, digest]).map_err(|_| failed())?;
        }
    }
    tx.commit().map_err(|_| failed())
}

pub fn record_digest(core: &Core, item: &Item) {
    let Some(key) = sync_key(item) else { return };
    let digest = digest_for(item);
    let Ok(conn) = core.db.conn.lock() else { return };
    let _ = conn.execute(
        "INSERT INTO cloud_sync_local_index (sync_key, digest) VALUES (?1, ?2)
         ON CONFLICT(sync_key) DO UPDATE SET digest = excluded.digest",
        rusqlite::params![key, digest],
    );
}

// Each device publishes an independent full collection with its own
// recoverable sequence. Only the legacy operation shares the history log.
const EMOJI_DOCUMENT: usize = super::emoji::MAX_SYNC_PAYLOAD_BYTES + 1024 * 1024;

async fn read_emoji(
    client: &reqwest::Client, cfg: &Config, paths: &Paths, id: &str,
) -> Result<Option<(i64, Item)>, String> {
    let rel = format!("{}/{id}.json", paths.emoji);
    let Doc::Value(value) = fetch_bounded(client, cfg, &rel, EMOJI_DOCUMENT).await? else {
        return Ok(None);
    };
    let seq = value.get("seq").and_then(Value::as_i64).ok_or("表情快照缺少版本。")?;
    let mut batch = checked_batch(value, id, seq, &rel)?;
    if batch.entries.len() != 1 { return Err("表情快照必须包含一份完整集合。".into()); }
    let item = batch.entries.remove(0);
    if item.content_type != "emoji_sync" || item.deleted_at != 0 || item.updated_by != id
        || item.updated_at <= 0 || item.hash_version != 2 || !item_payload_is_public(&item)
        || item.content_blob_hash.is_some() || item.html_blob_hash.is_some() || item.html_content.is_some()
        || item.content.len() > super::emoji::MAX_SYNC_PAYLOAD_BYTES
        || !item.content.starts_with("[\"data:image/") || !item.content.ends_with("\"]")
        || item.content_hash != super::emoji::payload_hash(&item.content)
    {
        return Err("表情快照格式、版本、内容或大小无法核对，已保留原文件。".into());
    }
    Ok(Some((seq, item)))
}

async fn push_emoji(
    core: &Core, client: &reqwest::Client, cfg: &Config, paths: &Paths, head: &mut SyncHead,
) -> Result<usize, String> {
    let Some(op) = emoji_op(core, &cfg.device_id)? else { return Ok(0); };
    mkcol(client, cfg, &paths.emoji).await?;
    let id = &cfg.device_id;
    let published = head.devices.get(id).map_or(0, |d| d.latest_op_seq);
    let mut previous = published.max(setting_i64(core, LOCAL_SEQ, 0));
    if let Some((seq, saved)) = read_emoji(client, cfg, paths, id).await? {
        // Never skip on a process-global content hash. Consult the live
        // account, base collection, device and recoverable remote version.
        if seq <= published && saved.content == op.content { return Ok(0); }
        previous = previous.max(seq);
        super::emoji::validate_remote(&saved.content)?;
    }
    let seq = previous.checked_add(1).ok_or("表情快照序号已达上限。")?;
    let body = encode_document(&serde_json::json!({
        "device_id": id, "seq": seq, "updated_at": op.updated_at, "entries": [op],
    }))?;
    if body.len() > EMOJI_DOCUMENT { return Err("表情快照封包超限。".into()); }
    let log = format!("{}/{}", paths.ops, ops_name(id, seq));
    put_guarded(client, cfg, &log, body.clone(), Gate::Ops, None).await?;
    save_i64(core, LOCAL_SEQ, seq)?;
    bump(head, id, |device| device.latest_op_seq = seq);
    head.updated_at = cloud::now_ms();
    put_head(client, cfg, &paths.head, head).await?;
    // Keep the compatible log even if writing the independent copy fails.
    let rel = format!("{}/{id}.json", paths.emoji);
    put_bytes(client, cfg, &rel, body, "application/json", None).await?;
    Ok(1)
}

fn emoji_target(cfg: &Config, paths: &Paths) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (&cfg.url, &cfg.username, &paths.emoji, &cfg.device_id).hash(&mut hasher);
    hasher.finish()
}

async fn pull_emoji(
    core: &Core, client: &reqwest::Client, cfg: &Config, paths: &Paths,
    blocked: &HashSet<String>, notes: &mut Vec<String>,
) -> Result<PullProgress, String> {
    let mut count = 0;
    let mut complete = blocked.is_empty();
    // This is an independent receipt, never an acknowledgement of history.
    // A new destination must not inherit a previous account's success.
    let key = format!("cloud_sync_emoji_receipts_{:x}", emoji_target(cfg, paths));
    let mut receipts = progress_map(core, &key)?;
    for id in list_json_ids(client, cfg, &paths.emoji).await? {
        if same_device(&id, &cfg.device_id) || device_blocked(blocked, &id)
            || normalize_id(&id).as_ref() != Some(&id) { continue; }
        let (seq, mut item) = match read_emoji(client, cfg, paths, &id).await {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => { complete = false; notes.push("已列出的表情快照缺失。".into()); continue; }
            Err(e) => { complete = false; notes.push(format!("表情快照读取失败：{e}")); continue; }
        };
        let receipt = format!("{id}:{}", item.content_hash);
        if receipts.get(&receipt) == Some(&seq) { continue; }
        match apply_complete(core, std::slice::from_mut(&mut item), &cfg.prefs) {
            Ok((1, _)) => {
                count += 1;
                receipts.retain(|k, _| !k.starts_with(&format!("{id}:")));
                receipts.insert(receipt, seq);
            }
            Ok(_) => { complete = false; notes.push("表情快照未完整应用，下次重试。".into()); }
            Err(err) => { complete = false; notes.push(format!("表情同步失败，未确认此快照。{err}")); }
        }
    }
    if count != 0 {
        core.save_setting(key, serde_json::to_string(&receipts).map_err(|e| e.to_string())?)
            .map_err(|_| "表情快照接收记录保存失败，下次重试。")?;
    }
    Ok(PullProgress { count, complete })
}

fn emoji_op(core: &Core, device_id: &str) -> Result<Option<Item>, String> {
    let Some(payload) = crate::extensions::emoji::encode_for_sync(core)? else { return Ok(None); };
    if payload.trim().is_empty() || payload == "[]" {
        return Ok(None);
    }
    let hash = crate::extensions::emoji::payload_hash(&payload);
    let now = cloud::now_ms();
    Ok(Some(Item {
        content_type: "emoji_sync".into(),
        content: payload,
        content_hash: hash,
        hash_version: 2,
        deleted_at: 0,
        html_content: None,
        content_blob_hash: None,
        html_blob_hash: None,
        source_app: "TieZ".into(),
        timestamp: now,
        updated_at: now,
        updated_by: device_id.into(),
        preview: "emoji".into(),
        is_pinned: false,
        tags: Vec::new(),
        use_count: 0,
        pinned_order: 0,
    }))
}

const SYNCABLE_SETTINGS: &[&str] = &[
    "app.color_mode", "app.compact_mode", "app.sound_enabled", "app.sound_paste_enabled",
    "app.move_to_top_after_paste", "app.arrow_key_selection", "app.paste_method",
    "app.item_font_size", "app.tag_font_size", "app.custom_background_opacity",
];

fn syncable_settings(core: &Core) -> Result<BTreeMap<String, String>, String> {
    use tiez_core::infrastructure::repository::settings_repo::SettingsRepository;
    let mut settings = BTreeMap::new();
    for &key in SYNCABLE_SETTINGS {
        let value = core.db.settings_repo.get(key).map_err(|_| "无法完整读取同步设置，已保留旧快照。")?;
        if let Some(value) = value.filter(|v| settings_value_allowed(key, v)) {
            settings.insert(key.to_owned(), value);
        }
    }
    Ok(settings)
}

fn settings_value_allowed(key: &str, value: &str) -> bool {
    if !SYNCABLE_SETTINGS.contains(&key) { return false; }
    match key {
        "app.color_mode" => matches!(value, "light" | "dark" | "system"),
        "app.paste_method" => matches!(value, "shift_insert" | "ctrl_v" | "game_mode"),
        "app.custom_background_opacity" => value.parse::<u32>().is_ok_and(|n| n <= 100),
        "app.item_font_size" | "app.tag_font_size" => value.parse::<u32>().is_ok_and(|n| (8..=48).contains(&n)),
        _ => matches!(value, "true" | "false"),
    }
}

fn setting_i64(core: &Core, key: &str, default: i64) -> i64 {
    use tiez_core::infrastructure::repository::settings_repo::SettingsRepository;
    core.db.settings_repo.get(key).ok().flatten()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn save_i64(core: &Core, key: &str, value: i64) -> Result<(), String> {
    core.save_setting(key.into(), value.to_string()).map_err(|e| e.to_string())
}

fn load_map(core: &Core, key: &str) -> HashMap<String, i64> {
    use tiez_core::infrastructure::repository::settings_repo::SettingsRepository;
    let raw = core.db.settings_repo.get(key).ok().flatten().unwrap_or_default();
    if raw.trim().is_empty() { HashMap::new() } else { serde_json::from_str(&raw).unwrap_or_default() }
}

fn save_map(core: &Core, key: &str, map: &HashMap<String, i64>) {
    let mut entries: Vec<(String, i64)> = map.iter().map(|(k, v)| (k.clone(), *v)).collect();
    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    entries.truncate(BLOB_CACHE_MAX);
    let payload = serde_json::to_string(&entries.into_iter().collect::<HashMap<_, _>>()).unwrap_or_else(|_| "{}".into());
    let _ = core.save_setting(key.into(), payload);
}

fn progress_map(core: &Core, key: &str) -> Result<HashMap<String, i64>, String> {
    use tiez_core::infrastructure::repository::settings_repo::SettingsRepository;
    let Some(raw) = core.db.settings_repo.get(key).map_err(|_| "无法读取同步进度，已保留原记录。")?
        else { return Ok(HashMap::new()); };
    let map: HashMap<String, i64> = serde_json::from_str(&raw)
        .map_err(|_| "同步进度格式异常，已保留原记录。")?;
    if map.values().any(|v| *v < 0) { return Err("同步进度无效，已保留原记录。".into()); }
    Ok(map)
}

fn save_cursor_map(core: &Core, map: &HashMap<String, i64>) -> Result<(), String> {
    let payload = serde_json::to_string(map).map_err(|e| e.to_string())?;
    core.save_setting(OP_CURSOR.into(), payload).map_err(|_| "操作日志游标保存失败，下次将重试。".into())
}

fn device_blocked(blocked: &HashSet<String>, id: &str) -> bool {
    blocked.contains(id) || normalize_id(id).is_some_and(|key| {
        blocked.iter().any(|other| normalize_id(other).is_some_and(|v| key.eq_ignore_ascii_case(&v)))
    })
}

fn same_device(left: &str, right: &str) -> bool {
    normalize_id(left).is_some_and(|id| normalize_id(right) == Some(id))
}

pub fn normalize_id(id: &str) -> Option<String> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let short = trimmed.split('-').next().unwrap_or("");
    if (short.len() == 8 || short.len() == 9) && short.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(short.to_string())
    } else {
        None
    }
}

fn inline_image(content: &str, source: &str, data_dir: &Path) -> Option<String> {
    let limit = if source == CLOUD_MANAGED_IMAGE_SOURCE { database::MAX_ENCODED_IMAGE_BYTES } else { MAX_INLINE };
    let resource = read_attachment(Path::new(content), &data_dir.join("attachments"), limit)?;
    let payload = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, resource.bytes);
    Some(format!("data:{};base64,{payload}", resource.mime))
}

fn image_data_url(bytes: &[u8]) -> Option<String> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        let trimmed = text.trim();
        if trimmed.starts_with("data:image/") {
            return Some(trimmed.to_string());
        }
    }
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mime = match reader.format()? {
        image::ImageFormat::Png => "image/png",
        image::ImageFormat::Jpeg => "image/jpeg",
        image::ImageFormat::Gif => "image/gif",
        image::ImageFormat::WebP => "image/webp",
        image::ImageFormat::Bmp => "image/bmp",
        _ => return None,
    };
    let payload = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes);
    Some(format!("data:{mime};base64,{payload}"))
}

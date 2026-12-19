//! WebDAV cloud sync for the GPUI host.
//!
//! The Tauri client currently forces the WebDAV provider. This module follows
//! that: it reads the same settings, pushes a device snapshot, pulls other
//! devices' snapshots, and applies them through `tiez-core`. It does not
//! implement the Tauri op-log, blob sidecars, settings snapshot, or head.json
//! rebuild. See `docs/stage3c-gpui-extensions-handoff.md`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::Method;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use tiez_core::database::{self, has_sensitive_tag, ENCRYPT_PREFIX};
use tiez_core::infrastructure::encryption;
use tiez_core::services::clipboard::ClipboardData;
use tiez_core::Core;

const DEFAULT_INTERVAL_SECS: u64 = 120;
const DEFAULT_SNAPSHOT_MIN: i64 = 720;
const DEFAULT_BASE: &str = "tiez-sync";
const MAX_ITEMS: i64 = 500;
const MAX_REMOTE_DEVICES: usize = 24;
const MAX_INLINE: usize = 8 * 1024 * 1024;

static APPLYING: AtomicBool = AtomicBool::new(false);
static APPLY_GEN: AtomicU64 = AtomicU64::new(0);
static REQUESTED: AtomicBool = AtomicBool::new(false);
static LAST_SYNC_MS: AtomicI64 = AtomicI64::new(0);
static KNOWN_DIRS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

pub fn apply_active() -> bool {
    APPLYING.load(Ordering::SeqCst)
}

pub fn generation() -> u64 {
    APPLY_GEN.load(Ordering::SeqCst)
}

pub fn clear_apply() {
    APPLYING.store(false, Ordering::SeqCst);
}

/// Ask the next pulse to sync without waiting out the interval.
/// Ignored while auto sync is off, matching the Tauri client's request flag.
pub fn request_soon() {
    REQUESTED.store(true, Ordering::SeqCst);
}

#[derive(Debug, Clone)]
pub struct Status {
    pub state: String,
    pub error: String,
    pub uploaded: usize,
    pub received: usize,
    pub last_sync_at: Option<i64>,
    /// Non-zero when this reply applied remote rows. The UI clears the echo
    /// guard only when this still matches [`generation`].
    pub apply_generation: u64,
}

impl Status {
    fn disabled() -> Self {
        Self::plain("disabled", String::new())
    }

    fn plain(state: &str, error: String) -> Self {
        Self {
            state: state.into(),
            error,
            uploaded: 0,
            received: 0,
            last_sync_at: None,
            apply_generation: 0,
        }
    }

    fn unchanged() -> Self {
        Self::plain("unchanged", String::new())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Prefs {
    #[serde(default = "yes")]
    text: bool,
    #[serde(default = "yes")]
    image: bool,
    #[serde(rename = "file_path", default = "yes")]
    file_path: bool,
    #[serde(default = "yes")]
    emoji: bool,
}

fn yes() -> bool {
    true
}

impl Default for Prefs {
    fn default() -> Self {
        Self { text: true, image: true, file_path: true, emoji: true }
    }
}

impl Prefs {
    fn allows(&self, content_type: &str) -> bool {
        match content_type {
            "image" => self.image,
            "file" | "video" => self.file_path,
            "emoji_sync" => self.emoji,
            "text" | "code" | "url" | "rich_text" => self.text,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Item {
    content_type: String,
    content: String,
    #[serde(default)]
    content_hash: i64,
    #[serde(default = "hash_version")]
    hash_version: i64,
    #[serde(default)]
    deleted_at: i64,
    #[serde(default)]
    html_content: Option<String>,
    #[serde(default)]
    source_app: String,
    #[serde(default)]
    timestamp: i64,
    #[serde(default)]
    updated_at: i64,
    #[serde(default)]
    updated_by: String,
    #[serde(default)]
    preview: String,
    #[serde(default)]
    is_pinned: bool,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    use_count: i32,
    #[serde(default)]
    pinned_order: i64,
}

fn hash_version() -> i64 {
    2
}

#[derive(Debug, Serialize, Deserialize)]
struct Snapshot {
    device_id: String,
    updated_at: i64,
    #[serde(default)]
    latest_op_seq: i64,
    entries: Vec<Item>,
}

struct Config {
    enabled: bool,
    auto_sync: bool,
    url: String,
    username: String,
    password: String,
    base_path: String,
    device_id: String,
    interval_secs: u64,
    prefs: Prefs,
}

pub fn pulse(core: &Core, runtime: &'static tokio::runtime::Runtime) -> Status {
    let requested = REQUESTED.swap(false, Ordering::SeqCst);
    let cfg = match load_config(core) {
        Ok(cfg) => cfg,
        Err(err) => return Status::plain("error", err),
    };
    if !cfg.enabled {
        return Status::disabled();
    }
    if cfg.url.is_empty() {
        return Status::plain("error", "cloud_sync_webdav_url is empty".into());
    }
    if !cfg.auto_sync {
        return Status::unchanged();
    }
    let now = now_ms();
    let last = LAST_SYNC_MS.load(Ordering::SeqCst);
    if !requested && last > 0 && now.saturating_sub(last) < (cfg.interval_secs as i64).saturating_mul(1000) {
        return Status::unchanged();
    }
    sync(core, runtime, cfg, false)
}

pub fn sync_now(core: &Core, runtime: &'static tokio::runtime::Runtime) -> Status {
    REQUESTED.store(false, Ordering::SeqCst);
    let cfg = match load_config(core) {
        Ok(cfg) => cfg,
        Err(err) => return Status::plain("error", err),
    };
    if !cfg.enabled {
        return Status::plain("error", "云同步未启用".into());
    }
    if cfg.url.is_empty() {
        return Status::plain("error", "cloud_sync_webdav_url is empty".into());
    }
    sync(core, runtime, cfg, true)
}

fn sync(core: &Core, runtime: &'static tokio::runtime::Runtime, cfg: Config, manual: bool) -> Status {
    let result = runtime.block_on(sync_async(core, &cfg, manual));
    match result {
        Ok(status) => {
            LAST_SYNC_MS.store(status.last_sync_at.unwrap_or_else(now_ms), Ordering::SeqCst);
            status
        }
        Err(err) => Status::plain("error", format!("[webdav] {err}")),
    }
}

async fn sync_async(core: &Core, cfg: &Config, _manual: bool) -> Result<Status, String> {
    let local = collect_local(core, &cfg.prefs)?;
    let emoji = if cfg.prefs.emoji { crate::extensions::emoji::encode_for_sync(core) } else { None };
    let mut entries = local;
    if let Some(payload) = emoji {
        entries.push(Item {
            content_type: "emoji_sync".into(),
            content: payload.clone(),
            content_hash: crate::extensions::emoji::payload_hash(&payload),
            hash_version: 2,
            deleted_at: 0,
            html_content: None,
            source_app: "TieZ".into(),
            timestamp: now_ms(),
            updated_at: now_ms(),
            updated_by: cfg.device_id.clone(),
            preview: "emoji".into(),
            is_pinned: false,
            tags: Vec::new(),
            use_count: 0,
            pinned_order: 0,
        });
    }
    let uploaded = entries.len();
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(45))
        .build()
        .map_err(|e| e.to_string())?;
    let devices = ensure_dirs(&client, cfg).await?;
    let snapshot = Snapshot {
        device_id: cfg.device_id.clone(),
        updated_at: now_ms(),
        latest_op_seq: 0,
        entries,
    };
    let body = serde_json::to_vec(&snapshot).map_err(|e| e.to_string())?;
    let own = format!("{}/{}.json", devices.trim_end_matches('/'), cfg.device_id);
    put_bytes(&client, cfg, &own, body).await?;

    let names = propfind_json(&client, cfg, &devices).await?;
    let mut remote = Vec::new();
    for name in names.into_iter().take(MAX_REMOTE_DEVICES) {
        if name == format!("{}.json", cfg.device_id) {
            continue;
        }
        let rel = format!("{}/{}", devices.trim_end_matches('/'), name);
        if let Some(snapshot) = get_snapshot(&client, cfg, &rel).await? {
            remote.extend(snapshot.entries);
        }
    }
    let (received, apply_generation) = apply_remote(core, &remote, &cfg.prefs);
    let now = now_ms();
    Ok(Status {
        state: "idle".into(),
        error: String::new(),
        uploaded,
        received,
        last_sync_at: Some(now),
        apply_generation,
    })
}

fn load_config(core: &Core) -> Result<Config, String> {
    let map = tiez_core::services::settings::get_settings(&core.db).map_err(|e| e.to_string())?;
    let enabled = map.get("cloud_sync_enabled").map(|v| v == "true").unwrap_or(false);
    let auto_sync = map.get("cloud_sync_auto").map(|v| v != "false").unwrap_or(true);
    let url = map.get("cloud_sync_webdav_url").cloned().unwrap_or_default().trim().to_string();
    let username = map.get("cloud_sync_webdav_username").cloned().unwrap_or_default();
    let mut password = map.get("cloud_sync_webdav_password").cloned().unwrap_or_default();
    if password.trim().is_empty() {
        password = map.get("cloud_sync_api_key").cloned().unwrap_or_default();
    }
    let base_path = normalize_base(map.get("cloud_sync_webdav_base_path").map(String::as_str).unwrap_or(DEFAULT_BASE));
    let interval_secs = map
        .get("cloud_sync_interval_sec")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_INTERVAL_SECS)
        .clamp(5, 3600);
    // Kept in the database for the Tauri client. This host repeats a bounded
    // snapshot on `cloud_sync_interval_sec` because it has no op-log channel.
    let _snapshot_min = map
        .get("cloud_sync_snapshot_interval_min")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(DEFAULT_SNAPSHOT_MIN)
        .clamp(5, 1440);
    let prefs = map
        .get("cloud_sync_content_prefs")
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    let device_id = device_id(core, map.get("app.anon_id").cloned())?;
    Ok(Config {
        enabled,
        auto_sync,
        url,
        username,
        password,
        base_path,
        device_id,
        interval_secs,
        prefs,
    })
}

fn device_id(core: &Core, existing: Option<String>) -> Result<String, String> {
    if let Some(id) = existing {
        let trimmed = id.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    core.save_setting("app.anon_id".into(), id.clone()).map_err(|e| e.to_string())?;
    Ok(id)
}

fn normalize_base(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() { DEFAULT_BASE.into() } else { trimmed.into() }
}

fn collect_local(core: &Core, prefs: &Prefs) -> Result<Vec<Item>, String> {
    let data_dir = crate::extensions::emoji::data_dir(core);
    let conn = core.db.conn.lock().map_err(|e| e.to_string())?;
    let mut stmt = conn
        .prepare(
            "SELECT content_type, content, html_content, source_app, timestamp, preview, is_pinned, tags, use_count, pinned_order, content_hash
             FROM clipboard_history
             ORDER BY timestamp DESC
             LIMIT ?1",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([MAX_ITEMS], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i32>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, i32>(8)?,
                row.get::<_, i64>(9)?,
                row.get::<_, i64>(10)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut items = Vec::new();
    for row in rows {
        let (content_type, content, html, source, timestamp, preview, pinned, tags_raw, use_count, pinned_order, stored_hash) =
            row.map_err(|e| e.to_string())?;
        if !prefs.allows(&content_type) {
            continue;
        }
        let tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
        if has_sensitive_tag(&tags) {
            continue;
        }
        let content = decrypt_text(content);
        let preview = decrypt_text(preview);
        let html_content = html.map(decrypt_text);
        let content = match content_type.as_str() {
            "image" => match inline_image(&content, &data_dir) {
                Some(data_url) => data_url,
                None => continue,
            },
            _ => content,
        };
        if content.trim().is_empty() {
            continue;
        }
        let computed = if content_type == "image" {
            database::calc_image_hash(&content).unwrap_or(0)
        } else if database::uses_text_content_hash(&content_type) {
            database::calc_text_hash(&content) as i64
        } else {
            0
        };
        items.push(Item {
            content_type,
            content,
            content_hash: if stored_hash != 0 { stored_hash } else { computed },
            hash_version: 2,
            deleted_at: 0,
            html_content,
            source_app: source,
            timestamp,
            updated_at: timestamp,
            updated_by: String::new(),
            preview,
            is_pinned: pinned == 1,
            tags,
            use_count,
            pinned_order,
        });
    }
    drop(stmt);
    let mut tomb = conn
        .prepare(
            "SELECT content_type, content_hash, hash_version, deleted_at
             FROM cloud_sync_tombstones
             ORDER BY deleted_at DESC
             LIMIT 200",
        )
        .map_err(|e| e.to_string())?;
    let tomb_rows = tomb
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    for row in tomb_rows {
        let (content_type, content_hash, hash_version, deleted_at) = row.map_err(|e| e.to_string())?;
        if !prefs.allows(&content_type) {
            continue;
        }
        items.push(Item {
            content_type,
            content: String::new(),
            content_hash,
            hash_version,
            deleted_at,
            html_content: None,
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
    Ok(items)
}

fn decrypt_text(value: String) -> String {
    if value.starts_with(ENCRYPT_PREFIX) {
        encryption::decrypt_value(&value).unwrap_or(value)
    } else {
        value
    }
}

fn inline_image(content: &str, data_dir: &std::path::Path) -> Option<String> {
    if content.starts_with("data:image/") {
        return Some(content.to_string());
    }
    let path = std::path::Path::new(content);
    if !path.is_file() {
        return None;
    }
    let canonical = path.canonicalize().ok()?;
    let root = data_dir.canonicalize().unwrap_or_else(|_| data_dir.to_path_buf());
    if !canonical.starts_with(&root) {
        return None;
    }
    let bytes = std::fs::read(&canonical).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_INLINE {
        return None;
    }
    let ext = canonical.extension().and_then(|s| s.to_str()).unwrap_or("");
    let mime = match ext.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => return None,
    };
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes);
    Some(format!("data:{mime};base64,{b64}"))
}

fn apply_remote(core: &Core, items: &[Item], prefs: &Prefs) -> (usize, u64) {
    if items.is_empty() {
        return (0, 0);
    }
    let generation = APPLY_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    APPLYING.store(true, Ordering::SeqCst);
    let mut applied = 0usize;
    for item in items {
        if item.content_type == "emoji_sync" {
            if prefs.emoji && crate::extensions::emoji::merge_remote(core, &item.content).is_ok() {
                applied += 1;
            }
            continue;
        }
        if !prefs.allows(&item.content_type) {
            continue;
        }
        if item.deleted_at > 0 {
            if let Some(id) = find_id(core, &item.content_type, item.content_hash) {
                if core.delete(id).is_ok() {
                    applied += 1;
                }
            }
            continue;
        }
        if item.content.trim().is_empty() {
            continue;
        }
        if item.content_hash != 0 && find_id(core, &item.content_type, item.content_hash).is_some() {
            continue;
        }
        if tiez_core::infrastructure::repository::clipboard_repo::ClipboardRepository::get_entry_by_content(
            &core.db.repo,
            &item.content,
            Some(&item.content_type),
        )
        .ok()
        .flatten()
        .is_some()
        {
            continue;
        }
        let data = match item.content_type.as_str() {
            "rich_text" => ClipboardData::RichText {
                text: item.content.clone(),
                html: item.html_content.clone().unwrap_or_default(),
            },
            "image" if item.content.starts_with("data:image/") => {
                ClipboardData::Image { data_url: item.content.clone() }
            }
            "file" | "video" => ClipboardData::Files(
                item.content.lines().map(str::to_string).filter(|l| !l.trim().is_empty()).collect(),
            ),
            "image" => ClipboardData::Files(vec![item.content.clone()]),
            _ => ClipboardData::Text(item.content.clone()),
        };
        tiez_core::services::clipboard::process_new_entry(core, data, Some("云同步".into()), None);
        applied += 1;
    }
    (applied, generation)
}

fn find_id(core: &Core, content_type: &str, hash: i64) -> Option<i64> {
    if hash == 0 {
        return None;
    }
    let conn = core.db.conn.lock().ok()?;
    conn.query_row(
        "SELECT id FROM clipboard_history WHERE content_type = ?1 AND content_hash = ?2 ORDER BY id DESC LIMIT 1",
        rusqlite::params![content_type, hash],
        |row| row.get(0),
    )
    .optional()
    .ok()
    .flatten()
}

async fn ensure_dirs(client: &reqwest::Client, cfg: &Config) -> Result<String, String> {
    let mut current = String::new();
    for segment in cfg.base_path.split('/').filter(|s| !s.is_empty()) {
        current = if current.is_empty() { segment.into() } else { format!("{current}/{segment}") };
        mkcol(client, cfg, &current).await?;
    }
    let devices = if cfg.base_path.is_empty() {
        "devices".into()
    } else {
        format!("{}/devices", cfg.base_path.trim_matches('/'))
    };
    mkcol(client, cfg, &devices).await?;
    Ok(devices)
}

async fn mkcol(client: &reqwest::Client, cfg: &Config, rel: &str) -> Result<(), String> {
    let key = format!("{}|{rel}", cfg.url);
    if let Ok(guard) = KNOWN_DIRS.lock() {
        if guard.as_ref().is_some_and(|set| set.contains(&key)) {
            return Ok(());
        }
    }
    let method = Method::from_bytes(b"MKCOL").map_err(|e| e.to_string())?;
    let response = authed(client.request(method, collection_url(cfg, rel)), cfg)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let code = response.status().as_u16();
    if matches!(code, 200 | 201 | 204 | 301 | 405 | 409) {
        if let Ok(mut guard) = KNOWN_DIRS.lock() {
            guard.get_or_insert_with(HashSet::new).insert(key);
        }
        Ok(())
    } else {
        Err(format!("MKCOL {rel} -> {code}"))
    }
}

async fn put_bytes(client: &reqwest::Client, cfg: &Config, rel: &str, body: Vec<u8>) -> Result<(), String> {
    let response = authed(client.put(resource_url(cfg, rel)), cfg)
        .header("Content-Type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if response.status().is_success() || response.status().as_u16() == 204 {
        Ok(())
    } else {
        Err(format!("PUT {rel} -> {}", response.status()))
    }
}

async fn get_snapshot(client: &reqwest::Client, cfg: &Config, rel: &str) -> Result<Option<Snapshot>, String> {
    let response = authed(client.get(resource_url(cfg, rel)), cfg)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if response.status().as_u16() == 404 {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(format!("GET {rel} -> {}", response.status()));
    }
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    Ok(serde_json::from_slice(&bytes).ok())
}

async fn propfind_json(client: &reqwest::Client, cfg: &Config, rel: &str) -> Result<Vec<String>, String> {
    let method = Method::from_bytes(b"PROPFIND").map_err(|e| e.to_string())?;
    let body = r#"<?xml version="1.0" encoding="utf-8" ?><d:propfind xmlns:d="DAV:"><d:prop><d:displayname/></d:prop></d:propfind>"#;
    let response = authed(client.request(method, collection_url(cfg, rel)), cfg)
        .header("Depth", "1")
        .header("Content-Type", "application/xml")
        .body(body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if response.status().as_u16() == 404 {
        return Ok(Vec::new());
    }
    if !response.status().is_success() && response.status().as_u16() != 207 {
        return Err(format!("PROPFIND {rel} -> {}", response.status()));
    }
    let text = response.text().await.map_err(|e| e.to_string())?;
    let mut names = Vec::new();
    for part in text.split("href>").skip(1) {
        let href = part.split('<').next().unwrap_or("");
        let href = urlencoding::decode(href).unwrap_or(std::borrow::Cow::Borrowed(href));
        if let Some(name) = href.rsplit('/').find(|s| s.ends_with(".json")) {
            if !names.iter().any(|existing: &String| existing == name) {
                names.push(name.to_string());
            }
        }
    }
    Ok(names)
}

fn authed(builder: reqwest::RequestBuilder, cfg: &Config) -> reqwest::RequestBuilder {
    if cfg.username.trim().is_empty() {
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

fn join_url(base: &str, rel: &str, collection: bool) -> String {
    let base = base.trim().trim_end_matches('/');
    let path = rel
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| urlencoding::encode(s).into_owned())
        .collect::<Vec<_>>()
        .join("/");
    if collection {
        format!("{base}/{path}/")
    } else {
        format!("{base}/{path}")
    }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}

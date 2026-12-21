//! Cloud sync entry for the GPUI host.
//!
//! `cloud_protocol` speaks the Tauri WebDAV snapshot, op log, blob, and HTTP
//! shapes. This file keeps the echo guard and applies only complete items.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use tiez_core::database::has_sensitive_tag;
use tiez_core::infrastructure::repository::settings_repo::SettingsRepository;
use tiez_core::services::clipboard::ClipboardData;
use tiez_core::Core;

use super::cloud_protocol::{self, Item};

const DEFAULT_INTERVAL_SECS: u64 = 120;
const DEFAULT_SNAPSHOT_MIN: i64 = 720;
const DEFAULT_BASE: &str = "tiez-sync";

static APPLYING: AtomicBool = AtomicBool::new(false);
static APPLY_GEN: AtomicU64 = AtomicU64::new(0);
static REQUESTED: AtomicBool = AtomicBool::new(false);
static LAST_SYNC_MS: AtomicI64 = AtomicI64::new(0);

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
    pub(super) fn disabled() -> Self {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    WebDav,
    Http,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Prefs {
    #[serde(default = "yes")]
    pub text: bool,
    #[serde(default = "yes")]
    pub image: bool,
    #[serde(rename = "file_path", default = "yes")]
    pub file_path: bool,
    #[serde(default = "yes")]
    pub emoji: bool,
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
    pub fn allows(&self, content_type: &str) -> bool {
        match content_type {
            "image" => self.image,
            "file" | "video" => self.file_path,
            "emoji_sync" => self.emoji,
            "text" | "code" | "url" | "rich_text" => self.text,
            _ => false,
        }
    }
}

pub struct Config {
    pub enabled: bool,
    pub auto_sync: bool,
    pub provider: Provider,
    pub url: String,
    pub username: String,
    pub password: String,
    pub api_key: String,
    pub base_path: String,
    pub device_id: String,
    pub interval_secs: u64,
    pub snapshot_interval_secs: i64,
    pub cursor: i64,
    pub prefs: Prefs,
}

impl Config {
    fn ready(&self) -> bool {
        !self.url.trim().is_empty() && !self.device_id.trim().is_empty()
    }
}

pub fn pulse(core: &Core, runtime: &'static tokio::runtime::Runtime) -> Status {
    let requested = REQUESTED.swap(false, Ordering::SeqCst);
    match core.db.settings_repo.get("cloud_sync_enabled") {
        Ok(Some(enabled)) if enabled == "true" => {}
        Ok(_) => return Status::disabled(),
        Err(err) => return Status::plain("error", err.to_string()),
    }
    let cfg = match load_config(core) {
        Ok(cfg) => cfg,
        Err(err) => return Status::plain("error", err),
    };
    if !cfg.enabled {
        return Status::disabled();
    }
    if !cfg.auto_sync {
        return Status::unchanged();
    }
    let now = now_ms();
    let last = LAST_SYNC_MS.load(Ordering::SeqCst);
    if !requested && last > 0 && now.saturating_sub(last) < (cfg.interval_secs as i64).saturating_mul(1000) {
        return Status::unchanged();
    }
    if !cfg.ready() {
        return Status::plain("error", missing_target(&cfg));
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
    if !cfg.ready() {
        return Status::plain("error", missing_target(&cfg));
    }
    sync(core, runtime, cfg, true)
}

fn missing_target(cfg: &Config) -> String {
    if cfg.device_id.trim().is_empty() {
        "缺少可归一的 app.anon_id。已停止同步，没有新建身份，也没有写入云端。同一数据库只运行一个主机。".into()
    } else if cfg.provider == Provider::Http {
        "HTTP 同步地址为空。已停止同步，没有写入云端。同一数据库只运行一个主机。".into()
    } else {
        "没有 WebDAV 地址。已停止同步，没有写入云端。同一数据库只运行一个主机。".into()
    }
}

fn sync(core: &Core, runtime: &'static tokio::runtime::Runtime, cfg: Config, manual: bool) -> Status {
    match runtime.block_on(cloud_protocol::sync_once(core, &cfg, manual)) {
        Ok(outcome) => {
            let now = outcome_time();
            LAST_SYNC_MS.store(now, Ordering::SeqCst);
            Status {
                state: if outcome.note.is_empty() { "idle".into() } else { "error".into() },
                error: outcome.note,
                uploaded: outcome.uploaded,
                received: outcome.received,
                last_sync_at: Some(now),
                apply_generation: outcome.apply_generation,
            }
        }
        Err(err) => {
            // A later network failure can follow an already-applied batch.
            // Its queued UI reply must still release that generation's echo
            // guard, after the corresponding Core events have been consumed.
            let mut status = Status::plain("error", err);
            if apply_active() {
                status.apply_generation = generation();
            }
            status
        }
    }
}

fn outcome_time() -> i64 {
    now_ms()
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}

fn load_config(core: &Core) -> Result<Config, String> {
    let map = tiez_core::services::settings::get_settings(&core.db).map_err(|e| e.to_string())?;
    let enabled = map.get("cloud_sync_enabled").map(|v| v == "true").unwrap_or(false);
    let auto_sync = map.get("cloud_sync_auto").map(|v| v != "false").unwrap_or(true);
    let webdav_url = map.get("cloud_sync_webdav_url").cloned().unwrap_or_default();
    let webdav_url = webdav_url.trim().to_string();
    let server = map.get("cloud_sync_server").cloned().unwrap_or_default();
    let server = server.trim().to_string();
    let provider_name = map.get("cloud_sync_provider").map(|v| v.trim().to_ascii_lowercase()).unwrap_or_default();
    let (provider, url) = if !webdav_url.is_empty() {
        (Provider::WebDav, webdav_url)
    } else if provider_name == "http" && !server.is_empty() {
        (Provider::Http, server)
    } else {
        (Provider::WebDav, server)
    };
    let username = map.get("cloud_sync_webdav_username").cloned().unwrap_or_default();
    let api_key = map.get("cloud_sync_api_key").cloned().unwrap_or_default();
    let mut password = map.get("cloud_sync_webdav_password").cloned().unwrap_or_default();
    if password.trim().is_empty() {
        password = api_key.clone();
    }
    let base_path = normalize_base(map.get("cloud_sync_webdav_base_path").map(String::as_str).unwrap_or(DEFAULT_BASE));
    let interval_secs = map
        .get("cloud_sync_interval_sec")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_INTERVAL_SECS)
        .clamp(5, 3600);
    let snapshot_min = map
        .get("cloud_sync_snapshot_interval_min")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(DEFAULT_SNAPSHOT_MIN)
        .clamp(5, 1440);
    let cursor = map.get("cloud_sync_cursor").and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    let prefs = map.get("cloud_sync_content_prefs").and_then(|raw| serde_json::from_str(raw).ok()).unwrap_or_default();
    let device_id = if enabled {
        device_id(core, map.get("app.anon_id").cloned())?
    } else {
        String::new()
    };
    Ok(Config {
        enabled,
        auto_sync,
        provider,
        url,
        username,
        password,
        api_key,
        base_path,
        device_id,
        interval_secs,
        snapshot_interval_secs: snapshot_min.saturating_mul(60),
        cursor,
        prefs,
    })
}

fn device_id(core: &Core, existing: Option<String>) -> Result<String, String> {
    let Some(raw) = existing.map(|value| value.trim().to_string()).filter(|value| !value.is_empty()) else {
        return Err("缺少 app.anon_id。已停止同步，没有新建身份，也没有写入云端。同一数据库只运行一个主机。".into());
    };
    let Some(normalized) = cloud_protocol::normalize_id(&raw) else {
        return Err("app.anon_id 无法按原版规则归一。已停止同步，没有改写身份，也没有清空本地索引。同一数据库只运行一个主机。".into());
    };
    if normalized != raw {
        core.save_setting("app.anon_id".into(), normalized.clone()).map_err(|e| e.to_string())?;
    }
    Ok(normalized)
}

fn normalize_base(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() { DEFAULT_BASE.into() } else { trimmed.into() }
}

pub fn apply_items(core: &Core, items: &[Item], prefs: &Prefs) -> (usize, u64) {
    if items.is_empty() {
        return (0, 0);
    }
    let generation = APPLY_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    APPLYING.store(true, Ordering::SeqCst);
    let mut applied = 0usize;
    for item in items {
        if !cloud_protocol::item_payload_is_public(item) { continue; }
        if item.deleted_at > 0 && item.content_hash == 0 {
            continue;
        }
        if item.content_type == "emoji_sync" {
            if prefs.emoji && !item.content.trim().is_empty() && crate::extensions::emoji::merge_remote(core, &item.content).is_ok() {
                applied += 1;
            }
            continue;
        }
        if !prefs.allows(&item.content_type) {
            continue;
        }
        if item.deleted_at > 0 {
            if matches!(core.delete_from_sync(&item.content_type, item.content_hash, item.deleted_at), Ok(true)) {
                cloud_protocol::record_digest(core, item);
                applied += 1;
            }
            continue;
        }
        if item.content.trim().is_empty() {
            continue;
        }
        let tags = item.tags.clone();
        if has_sensitive_tag(&tags) {
            continue;
        }
        if item.content_hash != 0 && find_id(core, &item.content_type, item.content_hash).is_some() {
            cloud_protocol::record_digest(core, item);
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
            cloud_protocol::record_digest(core, item);
            continue;
        }
        let data = match item.content_type.as_str() {
            "rich_text" => ClipboardData::RichText {
                text: item.content.clone(),
                html: item.html_content.clone().unwrap_or_default(),
            },
            "image" if item.content.starts_with("data:image/") => ClipboardData::Image { data_url: item.content.clone() },
            "file" | "video" => ClipboardData::Files(item.content.lines().map(str::to_string).filter(|line| !line.trim().is_empty()).collect()),
            "image" => ClipboardData::Files(vec![item.content.clone()]),
            _ => ClipboardData::Text(item.content.clone()),
        };
        tiez_core::services::clipboard::process_new_entry(core, data, Some("云同步".into()), None);
        cloud_protocol::record_digest(core, item);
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

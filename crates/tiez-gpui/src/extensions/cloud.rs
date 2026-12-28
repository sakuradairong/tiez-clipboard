//! Cloud sync entry for the GPUI host.
//!
//! `cloud_protocol` speaks the Tauri WebDAV snapshot, op log, blob, and HTTP
//! shapes. This file keeps the echo guard and applies only complete items.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tiez_core::infrastructure::repository::settings_repo::SettingsRepository;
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
                state: if outcome.failed { "error".into() } else { "idle".into() },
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
    let map = core.db.settings_repo.connection_options(&[
        "cloud_sync_enabled", "cloud_sync_auto", "cloud_sync_webdav_url", "cloud_sync_server",
        "cloud_sync_provider", "cloud_sync_webdav_username", "cloud_sync_api_key",
        "cloud_sync_webdav_password", "cloud_sync_webdav_base_path", "cloud_sync_interval_sec",
        "cloud_sync_snapshot_interval_min", "cloud_sync_cursor", "cloud_sync_content_prefs", "app.anon_id",
    ]).map_err(|_| tiez_core::error::AppError::Encryption(
        "无法读取云同步配置或凭据，请核对 Windows 账户和连接设置。".into(),
    ).to_string())?;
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

pub fn apply_items(core: &Core, items: &mut [Item], prefs: &Prefs) -> Result<(usize, u64), String> {
    if items.is_empty() {
        return Ok((0, 0));
    }
    apply_session(core, |checked| apply_history_items(core, items, prefs, checked))
}

pub(super) fn apply_session(
    core: &Core, apply: impl FnOnce(&mut bool) -> Result<usize, String>,
) -> Result<(usize, u64), String> {
    let generation = APPLY_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    APPLYING.store(true, Ordering::SeqCst);
    // Earlier entries may have committed before a later import fails. Check
    // retention before returning the batch result in either case.
    let mut checked_history = false;
    let result = apply(&mut checked_history);
    let retention = if checked_history {
        core.enforce_sync_retention().map_err(|err| err.to_string())
    } else {
        Ok(())
    };
    Ok((result.and_then(|applied| retention.map(|()| applied))?, generation))
}

pub(super) fn apply_history_items(
    core: &Core, items: &mut [Item], prefs: &Prefs, checked_history: &mut bool,
) -> Result<usize, String> {
    let mut applied = 0usize;
    for item in items {
        if !cloud_protocol::item_payload_is_public(item) { continue; }
        if item.deleted_at > 0 && item.content_hash == 0 {
            continue;
        }
        if item.content_type == "emoji_sync" {
            if prefs.emoji && item.deleted_at == 0 {
                crate::extensions::emoji::merge_remote(core, &item.content)
                    .map_err(|e| format!("表情同步失败，当前批次未确认，稍后重试。{e}"))?;
                applied += 1;
            }
            continue;
        }
        if !prefs.allows(&item.content_type) {
            continue;
        }
        if item.deleted_at > 0 {
            if core.delete_from_sync(&item.content_type, item.content_hash, item.hash_version, item.deleted_at)
                .map_err(|err| format!("同步删除失败，当前批次未确认。{err}"))?
            {
                cloud_protocol::record_digest(core, item);
                applied += 1;
            }
            continue;
        }
        let Some((hash, inserted)) = core.import_sync_entry(
            &item.content_type, &item.content, item.html_content.as_deref(), &item.tags,
        ).map_err(|err| err.to_string())? else { continue; };
        *checked_history = true;
        item.content_hash = hash;
        item.hash_version = 2;
        cloud_protocol::record_digest(core, item);
        applied += usize::from(inserted);
    }
    Ok(applied)
}

//! Local, explicitly requested JSON interchange. Never deserialize DB rows
//! or accept paths, identities, tags, HTML, pinned state or connection options.
use crate::database::{self, ClipboardEntry};
use crate::domain::models::{export_origin, reserved_payload, ExportOrigin};
use crate::error::{AppError, AppResult};
use crate::infrastructure::repository::{
    migrations::PRUNABLE_HISTORY,
    settings_repo::{SettingsRepository, SqliteSettingsRepository},
};
use crate::{managed_file, Core, Event};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use super::clipboard;

const HISTORY_LIMIT: usize = 512;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const PREF_BYTES: usize = 32 * 1024;
const IMPORT_SOURCE: &str = "本地 JSON 导入";

/// A local text snapshot approved for the assistant. The UI can show the
/// exact text but cannot replace it, forge a revision, or promote an image.
#[derive(Clone, PartialEq, Eq)]
pub struct AssistantText {
    snapshot: std::sync::Arc<ClipboardEntry>,
    revision: Option<i64>,
    generation: u64,
}

impl std::fmt::Debug for AssistantText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("AssistantText") }
}

/// Match the drive-qualified process paths recorded by the Windows tracker.
/// This is provenance from the capture, never an instruction to open the path.
fn local_process(entry: &ClipboardEntry) -> bool {
    use std::path::Component;
    let Some(raw) = entry.source_app_path.as_deref() else { return false; };
    let path = Path::new(raw);
    let name = entry.source_app.as_str();
    #[cfg(windows)]
    let local = matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
        && !raw[2..].contains([':', '/', '*', '?', '"', '<', '>', '|']);
    #[cfg(not(windows))]
    let local = path.is_absolute();
    raw.len() <= 4096 && name.len() <= 1024 && name.trim() == name
        && !name.eq_ignore_ascii_case("unknown.exe")
        && !managed_file::ambiguous_component(path)
        && local
        && path.is_absolute()
        && !path.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        && database::is_text_type(&entry.content_type)
        && crate::domain::models::sync_html_matches(&entry.content_type, entry.html_content.as_deref())
        && export_origin(name, Some(raw), &entry.content_type, entry.is_external, &entry.content,
                         &entry.preview, entry.html_content.as_deref()) == ExportOrigin::Local
}

impl AssistantText {
    pub fn load(core: &Core, id: i64) -> AppResult<Self> {
        Self::load_bounded(core, id, 10000)
    }

    fn load_bounded(core: &Core, id: i64, max_chars: usize) -> AppResult<Self> {
        let denied = || AppError::Validation(
            "仅允许发送可核实本机来源的公开文本。敏感、加密、待核对、来源不明或超过检查上限的条目已拦截。".into(),
        );
        if id == 0 { return Err(denied()); }
        let policy = DisclosurePolicy::read(core)?;
        let (row, revision) = if id < 0 {
            (core.public_snapshot(id).map_err(|_| denied())?.entry, None)
        } else {
            // Gate against both tag stores and the *stored* encrypted fields
            // before any content fetch. Never decrypt a protected row for AI.
            let conn = core.db.conn.lock().map_err(|_| denied())?;
            let sql = format!("SELECT content_type,content,preview,html_content,source_app,source_app_path,timestamp,
                tags,sync_updated_at FROM clipboard_history ch
                WHERE id=?1 AND ch.is_external=0 AND ch.content_type IN ('text','code','url','rich_text')
                AND length(CAST(ch.content AS BLOB))<=32768 AND length(CAST(ch.preview AS BLOB))<=32768
                AND COALESCE(length(CAST(ch.html_content AS BLOB)),0)<=32768
                AND length(CAST(ch.source_app AS BLOB))<=2048 AND length(CAST(ch.source_app_path AS BLOB))<=4096
                AND length(CAST(ch.tags AS BLOB))<=32768 AND {}", database::public_history_payload_sql());
            conn.query_row(&sql, [id], |r| {
                let tags: String = r.get(7)?;
                Ok((ClipboardEntry {
                    id, content_type: r.get(0)?, content: r.get(1)?, preview: r.get(2)?, html_content: r.get(3)?,
                    source_app: r.get(4)?, source_app_path: r.get(5)?, timestamp: r.get(6)?,
                    tags: serde_json::from_str(&tags).map_err(|_| rusqlite::Error::InvalidQuery)?,
                    is_pinned: false, pinned_order: 0, use_count: 0, is_external: false, file_preview_exists: false,
                }, Some(r.get(8)?)))
            }).map_err(|_| denied())?
        };
        if !local_process(&row) || row.content.chars().nth(max_chars).is_some()
            || !policy.allows(&row.content)
            || [&row.preview[..], row.html_content.as_deref().unwrap_or_default()].into_iter()
                .any(|v| !v.is_empty() && !policy.allows(v))
            || !policy.current(core) { return Err(denied()); }
        Ok(Self { snapshot: std::sync::Arc::new(row), revision, generation: policy.generation })
    }

    pub fn text(&self) -> &str { &self.snapshot.content }
    pub fn id(&self) -> i64 { self.snapshot.id }

    pub fn validate(&self, core: &Core) -> AppResult<()> {
        if Self::load(core, self.id())? != *self { return Err(changed()); }
        Ok(())
    }

    /// Runs on a blocking worker. A completed check can wait in a Tokio
    /// queue for an arbitrary time, so a bool alone cannot authorize upload.
    pub fn confirm_upload(
        self, core: Core, confirm_settings: impl FnOnce(&Core) -> AppResult<()>,
    ) -> AppResult<UploadPermit> {
        let changes = {
            let conn = core.db.conn.lock().map_err(|_| changed())?;
            write_count(&conn)
        };
        confirm_settings(&core)?;
        self.validate(&core)?;
        Ok(UploadPermit { core, snapshot: self, changes })
    }
}

fn write_count(conn: &rusqlite::Connection) -> i64 {
    // SAFETY: the caller holds the sole writer's mutex. This is only a
    // counter read; no SQL, file access or callbacks. No handle escapes.
    unsafe { rusqlite::ffi::sqlite3_total_changes64(conn.handle()) }
}

pub struct UploadPermit {
    core: Core,
    snapshot: AssistantText,
    changes: i64,
}

impl UploadPermit {
    /// Called at body handoff, not during socket I/O. Grant only a single
    /// atomic transition. Do not block the transport or carry out any I/O
    /// while a write is in progress. Unrelated edits can conservatively
    /// require another confirmation, including edits in temp tables.
    pub fn release(self, state: &std::sync::atomic::AtomicU8, pending: u8, sent: u8) -> bool {
        let Ok(conn) = self.core.db.conn.try_lock() else { return false; };
        if !conn.is_autocommit() || write_count(&conn) != self.changes
            || self.core.settings.capture_notice_generation.load(Ordering::Acquire) != self.snapshot.generation {
            return false;
        }
        let grant = || state.compare_exchange(pending, sent, Ordering::AcqRel, Ordering::Acquire).is_ok();
        if self.snapshot.id() > 0 { return grant(); }
        let Ok(items) = self.core.session.0.try_lock() else { return false; };
        !items.is_privacy_pending(self.snapshot.id())
            && items.iter().any(|entry| entry.id == self.snapshot.id() && entry == self.snapshot.snapshot.as_ref())
            && grant()
    }
}

/// A relay shortcut may send only the current plain text. Use local history
/// to prove capture provenance, never to supply an alternative clipboard item.
pub struct RelayText {
    entry: AssistantText,
    sequence: u32,
}

impl RelayText {
    pub fn current(core: &Core, sequence: u32) -> AppResult<Self> {
        use crate::infrastructure::windows_api::{win_clipboard, window_tracker};
        let denied = || AppError::Validation(
            "只允许接力刚复制、与已采集公开文本一致的内容（上限 32 KiB）。请确认来源或重新复制。".into(),
        );
        if sequence == 0 || sequence != win_clipboard::get_clipboard_sequence_number() { return Err(denied()); }
        let owner = window_tracker::get_clipboard_source_app_info();
        let Some(path) = owner.process_path else { return Err(denied()); };
        let Ok(Some(win_clipboard::DecodedText::Unicode(text))) = win_clipboard::read_bounded_text() else {
            return Err(denied());
        };
        if text.is_empty() || text.len() > 32768 || sequence != win_clipboard::get_clipboard_sequence_number() {
            return Err(denied());
        }
        // Don't search for an older public duplicate if the latest copy is
        // protected, an ignored app, a file path or unfinished capture.
        let live = {
            let session = core.session.0.lock().map_err(|_| denied())?;
            session.iter().max_by_key(|e| (e.timestamp, std::cmp::Reverse(e.id))).map(|e| (e.timestamp, e.id))
        };
        let persisted = {
            use rusqlite::OptionalExtension;
            let conn = core.db.conn.lock().map_err(|_| denied())?;
            conn.query_row("SELECT timestamp,id FROM clipboard_history ORDER BY timestamp DESC,id DESC LIMIT 1",
                [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).optional()?
        };
        let id = match (live, persisted) {
            (Some(a), Some(b)) if a.0 == b.0 => return Err(denied()),
            (a, b) => a.max(b).ok_or_else(denied)?.1,
        };
        let entry = AssistantText::load_bounded(core, id, 32768)?;
        if entry.text() != text || entry.snapshot.source_app_path.as_deref() != Some(path.as_str())
            || entry.snapshot.source_app != owner.app_name || std::path::Path::new(&text).is_absolute()
        {
            return Err(denied());
        }
        Ok(Self { entry, sequence })
    }

    pub fn text(&self) -> &str { self.entry.text() }

    pub fn validate(&self, core: &Core) -> AppResult<()> {
        if Self::current(core, self.sequence)?.entry != self.entry { return Err(changed()); }
        Ok(())
    }
}

fn invalid() -> AppError {
    AppError::Validation("交换文件格式、版本、字段或大小不符合要求。".into())
}
fn changed() -> AppError {
    AppError::Validation("历史或隐私设置已变化，请重新操作。".into())
}
fn io(_: std::io::Error) -> AppError {
    AppError::IO("无法安全读写交换目录。请检查文件名、目录权限和文件占用，导出时需使用新名称。".into())
}

#[derive(Clone, Copy)]
pub enum Action { ExportHistory, ImportHistory, ExportSettings, ImportSettings, ExportTheme, ImportTheme }

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct History {
    version: u8,
    entries: Vec<Item>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    kind: String,
    content: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Preferences {
    version: u8,
    settings: Vec<Preference>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Preference {
    key: String,
    value: String,
}

// The original AppearanceProfile contract, not the browser's executable CSS
// store. Machine-local background paths and native material opt-in never travel.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThemeProfile {
    theme: String,
    color_mode: String,
    compact_mode: bool,
    clipboard_item_font_size: u8,
    clipboard_tag_font_size: u8,
    surface_opacity: u8,
    #[serde(default)]
    custom_background: String,
    custom_background_opacity: u8,
    customization: ThemeOptions,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThemeOptions {
    accent_color: Option<String>,
    corner_radius: Option<f32>,
}

impl ThemeProfile {
    fn settings(&self) -> AppResult<HashMap<String, String>> {
        if !self.custom_background.is_empty() {
            return Err(AppError::Validation("请先移除主题中的背景文件路径，在本机另选图片。".into()));
        }
        let mut settings = HashMap::new();
        for (key, value) in [
            ("app.theme", self.theme.clone()), ("app.color_mode", self.color_mode.clone()),
            ("app.compact_mode", self.compact_mode.to_string()),
            ("app.clipboard_item_font_size", self.clipboard_item_font_size.to_string()),
            ("app.clipboard_tag_font_size", self.clipboard_tag_font_size.to_string()),
            ("app.surface_opacity", self.surface_opacity.to_string()),
            ("app.custom_background_opacity", self.custom_background_opacity.to_string()),
            ("app.theme_customization", serde_json::to_string(&self.customization).map_err(|_| invalid())?),
        ] {
            preference(key, &value)?;
            settings.insert(key.to_owned(), value);
        }
        Ok(settings)
    }
}

fn export_theme(core: &Core, folder: &Folder, name: &str) -> AppResult<String> {
    let settings = core.db.settings_repo.connection_options(&[
        "app.theme", "app.color_mode", "app.compact_mode", "app.clipboard_item_font_size",
        "app.clipboard_tag_font_size", "app.surface_opacity", "app.custom_background_opacity",
        "app.theme_customization",
    ])?;
    let number = |key: &str, default| settings.get(key).and_then(|v| v.parse().ok()).unwrap_or(default);
    let profile = ThemeProfile {
        theme: settings.get("app.theme").cloned().unwrap_or_else(|| "mica".into()),
        color_mode: settings.get("app.color_mode").cloned().unwrap_or_else(|| "system".into()),
        compact_mode: settings.get("app.compact_mode").is_some_and(|v| v == "true"),
        clipboard_item_font_size: number("app.clipboard_item_font_size", 13),
        clipboard_tag_font_size: number("app.clipboard_tag_font_size", 10),
        surface_opacity: number("app.surface_opacity", 50),
        custom_background: String::new(),
        custom_background_opacity: number("app.custom_background_opacity", 45),
        customization: settings.get("app.theme_customization").filter(|s| !s.is_empty())
            .map(|s| serde_json::from_str(s)).transpose().map_err(|_| invalid())?.unwrap_or_default(),
    };
    profile.settings()?;
    let bytes = serde_json::to_vec_pretty(&profile).map_err(|_| invalid())?;
    if bytes.len() > PREF_BYTES { return Err(invalid()); }
    folder.write(name, &bytes, || Ok(()))?;
    Ok(format!("已导出主题到 exchange/{name}，不含背景文件和本机路径。"))
}

fn import_theme(core: &Core, folder: &Folder, name: &str) -> AppResult<String> {
    let bytes = folder.read(name, PREF_BYTES)?;
    let profile: ThemeProfile = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    super::settings::save_appearance_settings(&core.db, profile.settings()?, |_| Err(invalid()))?;
    Ok("已应用主题，保留本机背景文件与原生材质开关。".into())
}

// Keep the actual directory open without FILE_SHARE_DELETE for the full
// operation. A root or leaf junction must never redirect the staged rename.
struct Folder {
    path: PathBuf,
    _root: File,
    _lease: File,
}

impl Folder {
    fn open(core: &Core) -> AppResult<Self> {
        let data = core.data_dir.0.lock().map_err(|_| changed())?.clone();
        managed_file::local_volume(&data).map_err(io)?;
        let root = managed_file::directory(&data).map_err(io)?;
        managed_file::local_volume(&root).map_err(io)?;
        let keep_root = managed_file::lease_directory(&root).map_err(io)?;
        let path = root.join("exchange");
        match fs::create_dir(&path) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(io(e)),
        }
        if managed_file::directory(&path).map_err(io)? != path { return Err(invalid()); }
        let lease = managed_file::lease_directory(&path).map_err(io)?;
        Ok(Self { path, _root: keep_root, _lease: lease })
    }

    fn read(&self, name: &str, max: usize) -> AppResult<Vec<u8>> {
        let path = self.path.join(name);
        let file = managed_file::open_image_source(&self.path, &path).map_err(io)?;
        managed_file::require_single_link(&file).map_err(io)?;
        if managed_file::opened_path(&file).map_err(io)? != path
            || file.metadata().map_err(io)?.len() > max as u64 { return Err(invalid()); }
        let mut bytes = Vec::new();
        file.take(max as u64 + 1).read_to_end(&mut bytes).map_err(io)?;
        if bytes.len() > max { return Err(invalid()); }
        Ok(bytes)
    }

    fn write(&self, name: &str, bytes: &[u8], verify: impl Fn() -> AppResult<()>) -> AppResult<()> {
        let path = self.path.join(format!("{}.partial", uuid::Uuid::new_v4()));
        let mut stage = managed_file::PrivateStage::create(&self.path, &path).map_err(io)?;
        verify()?;
        stage.file().write_all(bytes).map_err(io)?;
        stage.file().sync_all().map_err(io)?;
        verify()?;
        stage.publish(Path::new(name).as_os_str()).map_err(io)
    }
}

/// Includes default credential detectors and custom exclusions, even when
/// capture protection is disabled. Incomplete scans are never affirmative.
pub(crate) struct DisclosurePolicy {
    generation: u64,
    kinds: Vec<String>,
    custom: Vec<regex::Regex>,
}

impl DisclosurePolicy {
    pub(crate) fn read(core: &Core) -> AppResult<Self> {
        let (generation, kinds, rules) = {
            // Startup's convenience defaults cannot authorize disclosure
            // after a failed read. Require the original settings here.
            let conn = core.db.conn.lock().map_err(|_| changed())?;
            let read = |key| SqliteSettingsRepository::get_raw(&conn, key)?.ok_or_else(changed);
            if !matches!(read("app.privacy_protection")?.as_str(), "true" | "false") { return Err(changed()); }
            let kinds = read("app.privacy_protection_kinds")?;
            let rules = read("app.privacy_protection_custom_rules")?;
            (core.settings.capture_notice_generation.load(Ordering::Acquire), kinds, rules)
        };
        if rules.len() > 16384 || kinds.len() > 1024 { return Err(changed()); }
        let mut kinds = kinds.split(',').map(str::trim).filter(|k| !k.is_empty()).map(String::from).collect::<Vec<_>>();
        if kinds.len() > 6 || kinds.iter().any(|k| !matches!(k.as_str(),
            "phone" | "idcard" | "email" | "secret" | "password" | "url"))
        {
            return Err(changed());
        }
        kinds.extend(["phone", "idcard", "email", "secret", "password"].map(String::from));
        let rules = rules.lines().map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>();
        if rules.len() > 32 || rules.iter().any(|p| p.len() > 512) { return Err(changed()); }
        let custom = rules.iter().map(|raw| regex::RegexBuilder::new(raw)
            .size_limit(512 * 1024).build().map_err(|_| changed())).collect::<AppResult<_>>()?;
        Ok(Self { generation, kinds, custom })
    }

    pub(crate) fn current(&self, core: &Core) -> bool {
        core.settings.capture_notice_generation.load(Ordering::Acquire) == self.generation
    }

    pub(crate) fn allows(&self, value: &str) -> bool {
        !value.trim().is_empty() && !value.contains('\0') && !reserved_payload(value, "", None)
            && clipboard::indexable_text(value, &self.kinds)
            && !self.custom.iter().any(|regex| regex.is_match(value))
    }
}

const PREFS: &[&str] = &[
    "app.language",
    "app.theme", "app.color_mode", "app.compact_mode", "app.clipboard_item_font_size",
    "app.clipboard_tag_font_size", "app.surface_opacity", "app.theme_customization",
    "app.custom_background_opacity", "app.move_to_top_after_paste", "app.paste_method",
    "app.emoji_panel_enabled", "app.tag_manager_enabled", "app.show_scroll_top_button", "app.show_search_box",
    "app.show_source_app_icon", "app.show_app_border", "app.gpui_list_arrows", "app.pinned_collapsed",
    "app.sound_enabled", "app.sound_paste_enabled", "app.sound_volume", "app.rich_text_snapshot_preview",
];

fn preference(key: &str, value: &str) -> AppResult<()> {
    if !PREFS.contains(&key) || value.len() > 1024 { return Err(invalid()); }
    match key {
        "app.language" => match value {
            "zh" | "tw" | "en" => Ok(()),
            _ => Err(invalid()),
        },
        "app.paste_method" => match value {
            "shift_insert" | "ctrl_v" | "game_mode" => Ok(()),
            _ => Err(invalid()),
        },
        "app.sound_volume" => {
            if value.len() > 16 || !value.bytes().all(|c| c.is_ascii_digit() || c == b'.')
                || !value.parse::<f32>().is_ok_and(|v| v.is_finite() && (0.0..=1.0).contains(&v)) {
                return Err(invalid());
            }
            Ok(())
        }
        "app.theme_customization" => {
            let data: serde_json::Value = serde_json::from_str(value).map_err(|_| invalid())?;
            if !data.as_object().is_some_and(|map| map.keys().all(|k| matches!(k.as_str(), "accentColor" | "cornerRadius"))) {
                return Err(invalid());
            }
            super::settings::validate_appearance_value(key, value)
        }
        _ if super::settings::is_appearance_setting(key) => super::settings::validate_appearance_value(key, value),
        _ if matches!(value, "true" | "false") => Ok(()),
        _ => Err(invalid()),
    }
}

fn export_settings(core: &Core, folder: &Folder, name: &str) -> AppResult<String> {
    let mut settings = Vec::new();
    for &key in PREFS {
        if let Some(mut value) = core.db.settings_repo.get(key)? {
            if value.is_empty() { continue; }
            preference(key, &value)?;
            if key == "app.theme_customization" {
                value = serde_json::from_str::<serde_json::Value>(&value).map_err(|_| invalid())?.to_string();
            }
            settings.push(Preference { key: key.to_owned(), value });
        }
    }
    let data = Preferences { version: 1, settings };
    let bytes = serde_json::to_vec_pretty(&data).map_err(|_| invalid())?;
    if bytes.len() > PREF_BYTES { return Err(invalid()); }
    folder.write(name, &bytes, || Ok(()))?;
    Ok(format!("已将 {} 项偏好导出至 exchange/{name}。", data.settings.len()))
}

fn import_settings(core: &Core, folder: &Folder, name: &str) -> AppResult<String> {
    let data: Preferences = serde_json::from_slice(&folder.read(name, PREF_BYTES)?).map_err(|_| invalid())?;
    if data.version != 1 || data.settings.is_empty() || data.settings.len() > PREFS.len() { return Err(invalid()); }
    let mut values = HashMap::new();
    for Preference { key, mut value } in data.settings {
        preference(&key, &value)?;
        if key == "app.theme_customization" {
            value = serde_json::from_str::<serde_json::Value>(&value).map_err(|_| invalid())?.to_string();
        }
        if values.insert(key, value).is_some() { return Err(invalid()); }
    }
    core.db.settings_repo.set_many(&values)?;
    // Only change live state after the entire whitelist transaction succeeds.
    for (key, flag) in [("app.sound_enabled", &core.settings.sound_enabled),
                        ("app.sound_paste_enabled", &core.settings.sound_paste_enabled)] {
        if let Some(value) = values.get(key) { flag.store(value == "true", Ordering::Release); }
    }
    Ok(format!("已导入 {} 项偏好，其余配置保留。", values.len()))
}

// Only the fields used to authorize a plain-text export. No paths leave the process.
struct Source {
    id: i64,
    app: String,
    path: Option<String>,
    preview: String,
}

fn accepted(source: &Source, item: &Item, policy: &DisclosurePolicy) -> bool {
    let origin = export_origin(&source.app, source.path.as_deref(), &item.kind, false,
        &item.content, &source.preview, None);
    let known = origin != ExportOrigin::Unknown || (source.app == IMPORT_SOURCE && source.path.is_none());
    known && policy.allows(&item.content) && (source.preview.is_empty() || policy.allows(&source.preview))
}

fn export_history(core: &Core, folder: &Folder, name: &str, before: i64) -> AppResult<String> {
    let policy = DisclosurePolicy::read(core)?;
    // No cursor survives a page or a file operation. A host without WAL
    // uses the ordinary connection for one small page at a time.
    let reader = core.db.repo.index.history_reader();
    let mut data = History { version: 1, entries: Vec::new() };
    let mut proof = Vec::new();
    let mut budget = MAX_BYTES - 128;
    let mut cursor = before;
    let mut skipped = 0;
    let mut exhausted = false;
    let public = format!("ch.content_type IN ('text','code','url') AND ch.is_external=0
        AND COALESCE(ch.html_content,'')='' AND length(CAST(ch.content AS BLOB)) BETWEEN 1 AND 32768
        AND length(CAST(ch.preview AS BLOB))<=32768 AND length(CAST(ch.source_app AS BLOB))<=1024
        AND COALESCE(length(CAST(ch.source_app_path AS BLOB)),0)<=4096 AND {}",
        database::public_history_payload_sql());
    // Limit the input range before filtering. A page of protected history
    // cannot turn into an unbounded full scan under the capture lock.
    let sql = format!("WITH page AS MATERIALIZED (
        SELECT id FROM clipboard_history WHERE id>0 AND id<?1 ORDER BY id DESC LIMIT 16
    ) SELECT page.id,ch.content_type,ch.content,ch.source_app,ch.source_app_path,ch.preview
        FROM page LEFT JOIN clipboard_history ch ON ch.id=page.id AND ({public}) ORDER BY page.id DESC");
    'pages: for _ in 0..128 {
        let rows = {
            let writer;
            let conn = if let Some(reader) = &reader { reader } else {
                writer = core.db.conn.lock().map_err(|_| changed())?;
                &*writer
            };
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map([cursor], |row| {
                let id: i64 = row.get(0)?;
                let Some(kind) = row.get::<_, Option<String>>(1)? else { return Ok((id, None)); };
                let item = Item { kind, content: row.get(2)? };
                let source = Source { id, app: row.get(3)?, path: row.get(4)?, preview: row.get(5)? };
                Ok((id, Some((source, item))))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        if rows.is_empty() { exhausted = true; break; }
        if !policy.current(core) { return Err(changed()); }
        for (id, candidate) in rows {
            if let Some((source, item)) = candidate.filter(|(s, i)| accepted(s, i, &policy)) {
                let size = serde_json::to_vec(&item).map_err(|_| invalid())?.len() + 1;
                if data.entries.len() == HISTORY_LIMIT || size > budget { break 'pages; }
                budget -= size;
                proof.push(source);
                data.entries.push(item);
            } else { skipped += 1; }
            cursor = id;
        }
        std::thread::yield_now();
    }
    let more = if exhausted { String::new() } else { format!("下一页起点填 {cursor}，请另用新文件名。") };
    if data.entries.is_empty() {
        return Ok(format!("本页没有可公开的纯文本，未生成文件。{more}"));
    }
    let bytes = serde_json::to_vec(&data).map_err(|_| invalid())?;
    if bytes.len() > MAX_BYTES { return Err(invalid()); }
    let check = format!("SELECT EXISTS(SELECT 1 FROM clipboard_history ch
            WHERE id=?1 AND content_type=?2 AND content=?3 AND source_app=?4 AND source_app_path IS ?5
            AND preview=?6 AND ({public}))");
    let version = |conn: &rusqlite::Connection| {
        conn.pragma_query_value(None, "data_version", |row| row.get::<_, i64>(0))
    };
    folder.write(name, &bytes, || {
        // Compare data_version only on the same connection, outside read
        // transactions. Any raced main commit makes the proof ambiguous.
        // The fallback must also watch writes through the primary connection.
        let mut start = None;
        for (sources, items) in proof.chunks(16).zip(data.entries.chunks(16)) {
            if !policy.current(core) { return Err(changed()); }
            let writer;
            let conn = if let Some(reader) = &reader { reader } else {
                writer = core.db.conn.lock().map_err(|_| changed())?;
                &*writer
            };
            let revision = (version(conn)?, reader.is_none().then(|| write_count(conn)));
            if *start.get_or_insert(revision) != revision { return Err(changed()); }
            let mut stmt = conn.prepare_cached(&check)?;
            for (src, item) in sources.iter().zip(items) {
                if !stmt.query_row(params![src.id, item.kind, item.content, src.app, src.path, src.preview],
                    |r| r.get::<_, bool>(0))? { return Err(changed()); }
            }
            drop(stmt);
            if version(conn)? != revision.0 || !policy.current(core) { return Err(changed()); }
        }
        Ok(())
    })?;
    Ok(format!("已导出 {} 条至 exchange/{name}，跳过 {skipped} 条。{more}", data.entries.len()))
}

fn import_history(core: &Core, folder: &Folder, name: &str) -> AppResult<String> {
    let data: History = serde_json::from_slice(&folder.read(name, MAX_BYTES)?).map_err(|_| invalid())?;
    let count = data.entries.len();
    if data.version != 1 || count == 0 || count > HISTORY_LIMIT { return Err(invalid()); }
    let policy = DisclosurePolicy::read(core)?;
    let mut rows = Vec::with_capacity(count);
    let now = chrono::Utc::now().timestamp_millis();
    for (offset, item) in data.entries.into_iter().enumerate().rev() {
        if !matches!(item.kind.as_str(), "text" | "url" | "code") || !policy.allows(&item.content) {
            return Err(AppError::Validation("文件含不支持的类型、非公开或无法完整检查的内容，未导入任何条目。".into()));
        }
        let preview = clipboard::build_entry_preview(&item.kind, &item.content, None);
        if !policy.allows(&preview) { return Err(invalid()); }
        let hash = database::calc_text_hash(&item.content) as i64;
        rows.push((hash, ClipboardEntry {
            id: 0, content_type: item.kind, content: item.content, preview, html_content: None,
            timestamp: now - offset as i64, tags: Vec::new(), use_count: 0, source_app: IMPORT_SOURCE.into(),
            source_app_path: None, is_pinned: false, pinned_order: 0, is_external: false, file_preview_exists: false,
        }));
    }
    let mut conn = core.db.conn.lock().map_err(|_| changed())?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if !policy.current(core) || !core.settings.persistent.load(Ordering::Acquire) {
        return Err(AppError::Validation("请先开启保存剪贴板历史，确认隐私设置后重新导入。".into()));
    }
    let mut inserted = 0;
    for (hash, entry) in rows {
        let found: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM clipboard_history WHERE content_type=?1 AND content_hash=?2)",
            params![entry.content_type, hash], |r| r.get(0))?;
        if !found {
            core.db.repo.save_with_verified_hash(&tx, &entry, None, hash)
                .map_err(|_| AppError::Database("写入历史失败，整批导入已撤销。".into()))?;
            inserted += 1;
        }
    }
    if inserted != 0 && SqliteSettingsRepository::get_raw(&tx, "app.persistent_limit_enabled")?.as_deref() != Some("false") {
        let limit = SqliteSettingsRepository::get_raw(&tx, "app.persistent_limit")?
            .and_then(|s| s.parse::<i64>().ok()).filter(|n| *n > 0).ok_or_else(invalid)?;
        let current: i64 = tx.query_row(&format!(
            "SELECT COUNT(*) FROM clipboard_history WHERE {PRUNABLE_HISTORY}"), [], |row| row.get(0))?;
        if current > limit {
            return Err(AppError::Validation("导入后会超过留存上限，已撤销整批导入。请先调整上限。".into()));
        }
    }
    tx.commit()?;
    drop(conn);
    if inserted > 0 {
        clipboard::invalidate_capture_dedup();
        core.host.publish(Event::ClipboardChanged);
        core.host.publish(Event::SyncRequested);
    }
    Ok(format!("已导入 {inserted} 条，跳过 {} 条重复记录。", count - inserted))
}

pub fn open_folder(core: &Core, exchange: bool, open: impl FnOnce(&std::ffi::OsStr) -> AppResult<()>) -> AppResult<()> {
    if exchange {
        let folder = Folder::open(core)?;
        core.open_local_folder(&folder.path, open)
    } else {
        let data = core.data_dir.0.lock().map_err(|_| changed())?.clone();
        core.open_local_folder(&data, open)
    }
}

pub fn execute(core: &Core, action: Action, name: String, before: String) -> AppResult<String> {
    let _work = core.begin_capture().ok_or_else(changed)?;
    let stem = name.strip_suffix(".json").unwrap_or(&name);
    if stem.is_empty() || stem.len() > 64 || !stem.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        || matches!(stem.to_ascii_uppercase().as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && matches!(&stem[..3].to_ascii_uppercase()[..], "COM" | "LPT") && stem.as_bytes()[3].is_ascii_digit())
    {
        return Err(AppError::Validation("请只填写 1 至 64 位字母、数字、下划线或短横线的文件名，可带 .json 后缀。".into()));
    }
    let name = format!("{stem}.json");
    let folder = Folder::open(core)?;
    match action {
        Action::ExportHistory => {
            let cursor = if before.trim().is_empty() { i64::MAX } else {
                before.trim().parse::<i64>().ok().filter(|v| *v > 0)
                    .ok_or_else(|| AppError::Validation("导出起点应留空或填写上一页提示的正整数。".into()))?
            };
            export_history(core, &folder, &name, cursor)
        }
        Action::ImportHistory => import_history(core, &folder, &name),
        Action::ExportSettings => export_settings(core, &folder, &name),
        Action::ImportSettings => import_settings(core, &folder, &name),
        Action::ExportTheme => export_theme(core, &folder, &name),
        Action::ImportTheme => import_theme(core, &folder, &name),
    }
}

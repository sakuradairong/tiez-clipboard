use rusqlite::{Connection, Result};

use base64::Engine;

pub use crate::infrastructure::encryption::{self, ENCRYPT_PREFIX};

pub use crate::domain::models::ClipboardEntry;
use crate::infrastructure::repository::clipboard_repo::SqliteClipboardRepository;
use crate::infrastructure::repository::settings_repo::SqliteSettingsRepository;
use crate::infrastructure::repository::tag_repo::SqliteTagRepository;
use std::sync::{Arc, Mutex};

pub struct DbState {
    pub conn: Arc<Mutex<Connection>>,
    pub repo: SqliteClipboardRepository,
    pub settings_repo: SqliteSettingsRepository,
    pub tag_repo: SqliteTagRepository,
}

const SENSITIVE_KEYS: &[&str] = &[
    "mqtt_password",
    "mqtt_username",
    "ai_profiles",
    "cloud_sync_api_key",
    "cloud_sync_webdav_password",
];

pub const SENSITIVE_TAGS: &[&str] = &["sensitive", "密码", "password"];

pub fn is_sensitive_key(key: &str) -> bool {
    SENSITIVE_KEYS.iter().any(|k| k.eq_ignore_ascii_case(key))
}

pub fn has_sensitive_tag(tags: &[String]) -> bool {
    tags.iter()
        .any(|tag| SENSITIVE_TAGS.iter().any(|s| s.eq_ignore_ascii_case(tag.trim())))
}

pub(crate) fn clean_tags(tags: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    tags.iter().map(|tag| tag.trim())
        .filter(|tag| !tag.is_empty() && seen.insert(tag.to_ascii_lowercase()))
        .map(str::to_owned).collect()
}

pub(crate) fn sensitive_tags_sql() -> &'static str {
    static TAGS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TAGS.get_or_init(|| SENSITIVE_TAGS.iter().map(|tag| format!("'{}'", tag.replace('\'', "''")))
        .collect::<Vec<_>>().join(", "))
}

// SQLite's default trim ignores tabs and Unicode whitespace.
pub(crate) const TAG_WHITESPACE: &str =
    "char(9,10,11,12,13,32,133,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288)";
const VALID_TAGS: &str = "CASE WHEN json_valid(ch.tags) THEN ch.tags ELSE 'null' END";

/// SQL gates use the alias `ch`. Unreadable or disagreeing copies are protected.
pub(crate) fn known_history_tags_sql() -> &'static str {
    static KNOWN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    KNOWN.get_or_init(|| format!("(json_type({VALID_TAGS}) = 'array'
        AND NOT EXISTS (
            SELECT 1 FROM json_each({VALID_TAGS}) AS j
            WHERE j.type != 'text' OR trim(j.value, {TAG_WHITESPACE}) = ''
                OR NOT EXISTS (SELECT 1 FROM main.entry_tags AS t WHERE t.entry_id = ch.id
                    AND trim(t.tag, {TAG_WHITESPACE}) = trim(j.value, {TAG_WHITESPACE}) COLLATE NOCASE)
        )
        AND NOT EXISTS (SELECT 1 FROM main.entry_tags AS t WHERE t.entry_id = ch.id
            AND (typeof(t.tag) != 'text' OR trim(t.tag, {TAG_WHITESPACE}) = '' OR NOT EXISTS (
                SELECT 1 FROM json_each({VALID_TAGS}) AS j WHERE j.type = 'text'
                    AND trim(t.tag, {TAG_WHITESPACE}) = trim(j.value, {TAG_WHITESPACE}) COLLATE NOCASE
            ))
        ))"))
}

pub(crate) fn sensitive_history_tags_sql() -> &'static str {
    static SENSITIVE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SENSITIVE.get_or_init(|| {
        let sensitive = sensitive_tags_sql();
        format!("(EXISTS (SELECT 1 FROM json_each({VALID_TAGS})
                               WHERE trim(value, {TAG_WHITESPACE}) COLLATE NOCASE IN ({sensitive}))
             OR EXISTS (SELECT 1 FROM main.entry_tags WHERE entry_id = ch.id
                               AND trim(tag, {TAG_WHITESPACE}) COLLATE NOCASE IN ({sensitive})))")
    })
}

pub(crate) const ENCRYPTED_PAYLOAD_SQL: &str =
    "COALESCE(ch.content LIKE 'dpapi:%' OR ch.content LIKE 'enc:%'
          OR ch.preview LIKE 'dpapi:%' OR ch.preview LIKE 'enc:%'
          OR ch.html_content LIKE 'dpapi:%' OR ch.html_content LIKE 'enc:%', 0)";

pub(crate) fn public_history_payload_sql() -> &'static str {
    static PUBLIC: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PUBLIC.get_or_init(|| format!("(NOT {ENCRYPTED_PAYLOAD_SQL} AND COALESCE({}, 0) AND NOT {})",
        known_history_tags_sql(), sensitive_history_tags_sql()))
}

/// Retention and clear both preserve any tagged, uncertain or encrypted row.
pub(crate) const CLEARABLE_HISTORY_SQL: &str = "ch.is_pinned = 0
    AND ch.tags = '[]' AND NOT EXISTS (SELECT 1 FROM main.entry_tags WHERE entry_id = ch.id)
    AND NOT COALESCE(ch.content LIKE 'dpapi:%' OR ch.content LIKE 'enc:%'
          OR ch.preview LIKE 'dpapi:%' OR ch.preview LIKE 'enc:%'
          OR ch.html_content LIKE 'dpapi:%' OR ch.html_content LIKE 'enc:%', 0)";

pub fn is_text_type(content_type: &str) -> bool {
    matches!(content_type, "text" | "code" | "url" | "rich_text")
}

/// Content types whose identity is the normalized, readable text stored in `content`.
pub fn uses_text_content_hash(content_type: &str) -> bool {
    is_text_type(content_type) || matches!(content_type, "file" | "video")
}

fn normalize_text(content: &str) -> String {
    content.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn calc_text_hash(content: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    if content.as_bytes().contains(&b'\r') {
        normalize_text(content).hash(&mut hasher);
    } else {
        content.hash(&mut hasher);
    }
    hasher.finish()
}

/// Hash used by pre-whitespace-preserving sync payloads. This intentionally
/// reproduces the historical algorithm byte-for-byte: trim first, normalize
/// CRLF pairs to LF, and leave standalone CR bytes unchanged.
pub fn calc_legacy_text_hash(content: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let normalized = content.trim().replace("\r\n", "\n");
    let mut hasher = DefaultHasher::new();
    normalized.hash(&mut hasher);
    hasher.finish()
}

fn calc_visual_hash(img: &image::DynamicImage) -> i64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    img.as_bytes().hash(&mut hasher);
    hasher.finish() as i64
}

pub const MAX_ENCODED_IMAGE_BYTES: usize = 72 * 1024 * 1024;

pub(crate) fn bounded_image_format(bytes: &[u8]) -> Option<image::ImageFormat> {
    if bytes.len() > MAX_ENCODED_IMAGE_BYTES { return None; }
    let format = image::guess_format(bytes).ok()?;
    if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg
        | image::ImageFormat::Gif | image::ImageFormat::WebP | image::ImageFormat::Bmp) { return None; }
    let reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let (width, height) = reader.into_dimensions().ok()?;
    if !(1..=8192).contains(&width) || !(1..=8192).contains(&height)
        || u64::from(width) * u64::from(height) > 16 * 1024 * 1024 { return None; }
    Some(format)
}

pub(crate) fn decode_bounded_image(bytes: &[u8]) -> Option<image::DynamicImage> {
    let format = bounded_image_format(bytes)?;
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok()
}

pub(crate) fn decode_image_payload(encoded: &str) -> Option<Vec<u8>> {
    let payload = encoded.split_once(',').map_or(encoded, |(_, payload)| payload).trim();
    if payload.len() > MAX_ENCODED_IMAGE_BYTES.div_ceil(3) * 4 { return None; }
    let bytes = base64::engine::general_purpose::STANDARD.decode(payload).ok()?;
    (bytes.len() <= MAX_ENCODED_IMAGE_BYTES).then_some(bytes)
}

/// Validate protocol image bytes without interpreting the payload as a path.
pub fn sync_inline_image_hash(data_url: &str) -> Option<i64> {
    let (header, _) = data_url.split_once(',')?;
    let mime = header.strip_prefix("data:")?.strip_suffix(";base64")?;
    let expected = match mime {
        "image/png" => image::ImageFormat::Png,
        "image/jpeg" => image::ImageFormat::Jpeg,
        "image/gif" => image::ImageFormat::Gif,
        "image/webp" => image::ImageFormat::WebP,
        "image/bmp" => image::ImageFormat::Bmp,
        _ => return None,
    };
    let bytes = decode_image_payload(data_url)?;
    if image::guess_format(&bytes).ok()? != expected { return None; }
    Some(calc_visual_hash(&decode_bounded_image(&bytes)?))
}

pub fn calc_image_hash_from_bytes(bytes: &[u8]) -> Option<i64> {
    if let Some(img) = decode_bounded_image(bytes) {
        return Some(calc_visual_hash(&img));
    }

    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    Some(hasher.finish() as i64)
}

pub fn calc_image_hash_from_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<i64> {
    let buffer = image::RgbaImage::from_raw(width, height, rgba.to_vec())?;
    let img = image::DynamicImage::ImageRgba8(buffer);
    Some(calc_visual_hash(&img))
}

pub fn calc_image_hash(base64_data: &str) -> Option<i64> {
    let trimmed = base64_data.trim();
    let bytes = if std::path::Path::new(trimmed).is_absolute() {
        crate::services::clipboard::bounded_file_image(trimmed, false)?.1
    } else {
        if trimmed.len() > MAX_ENCODED_IMAGE_BYTES.div_ceil(3) * 4 + 256 { return None; }
        let clean = trimmed.replace(['\r','\n'], "");
        decode_image_payload(&clean)?
    };
    calc_image_hash_from_bytes(&bytes)
}

pub fn init_db(path: &str) -> Result<Connection> {
    let conn = Connection::open(path)?;

    // Performance and space pragmas
    conn.execute_batch(
        "
        PRAGMA journal_mode = WAL;
        PRAGMA synchronous = NORMAL;
        PRAGMA auto_vacuum = FULL;
    ",
    )?;
    if path != ":memory:" {
        // History scans and exact-match compatibility probes can reuse
        // database pages without rereading them through the Windows VFS.
        conn.pragma_update(None, "cache_size", -12_288)?;
    }

    // Run migrations
    crate::infrastructure::repository::migrations::run_migrations(&conn)?;

    // Initialize default settings
    seed_defaults(&conn)?;

    Ok(conn)
}

// save_entry removed (migrated to repository)

fn stored_image_extension(data_url: &str, bytes: &[u8]) -> &'static str {
    let detected = image::guess_format(bytes)
        .ok()
        .and_then(|format| match format {
            image::ImageFormat::Png => Some("png"),
            image::ImageFormat::Jpeg => Some("jpg"),
            image::ImageFormat::Gif => Some("gif"),
            image::ImageFormat::WebP => Some("webp"),
            image::ImageFormat::Bmp => Some("bmp"),
            _ => None,
        });

    detected.unwrap_or_else(|| {
        let media_type = data_url
            .strip_prefix("data:")
            .and_then(|value| value.split_once(',').map(|(header, _)| header))
            .and_then(|header| header.split(';').next())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();

        match media_type.as_str() {
            "image/jpeg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            "image/bmp" => "bmp",
            _ => "png",
        }
    })
}

pub(crate) struct StagedImage {
    root: std::path::PathBuf,
    pub(crate) path: std::path::PathBuf,
    created: bool,
    #[cfg(windows)]
    owned: Option<crate::managed_file::OwnedFile>,
    existing: Option<std::fs::File>,
}

impl StagedImage {
    // Record the commit without closing a Windows handle under the DB lock.
    pub(crate) fn keep(&mut self) { self.created = false; }
}

impl Drop for StagedImage {
    fn drop(&mut self) {
        if !self.created { return; }
        #[cfg(windows)]
        let failed = self.owned.take().is_none_or(|file| file.delete().is_err());
        #[cfg(not(windows))]
        let failed = crate::managed_file::remove(&self.root, &self.path).is_err();
        if failed { eprintln!("暂存图片无法按原文件身份清理。"); }
    }
}

pub(crate) fn stage_image_file(data_url: &str, data_dir: &std::path::Path) -> Option<StagedImage> {
    use std::io::{Read, Write};
    let decoded = decode_image_payload(data_url)?;
    let root = crate::managed_file::directory(data_dir).ok()?.join("attachments");
    match std::fs::create_dir(&root) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    let root = crate::managed_file::directory(&root).ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    use std::hash::{Hash, Hasher};
    decoded.hash(&mut hasher);
    let extension = stored_image_extension(data_url, &decoded);
    let name = format!("img_{:x}.{extension}", hasher.finish());
    let path = data_dir.join("attachments").join(name);
    let mut staged = StagedImage { root, path, created: false, existing: None, #[cfg(windows)] owned: None };
    #[cfg(windows)]
    let new_file = crate::managed_file::OwnedFile::create_private(&staged.root, &staged.path);
    #[cfg(not(windows))]
    let new_file = crate::managed_file::create_new(&staged.root, &staged.path);
    match new_file {
        Ok(file) => {
            staged.created = true;
            #[cfg(windows)]
            let file = &mut staged.owned.insert(file).file;
            #[cfg(not(windows))]
            let mut file = file;
            crate::managed_file::require_single_link(&file).ok()?;
            file.write_all(&decoded).ok()?;
            file.sync_data().ok()?;
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let mut file = crate::managed_file::open_image_source(&staged.root, &staged.path).ok()?;
            crate::managed_file::require_single_link(&file).ok()?;
            if file.metadata().ok()?.len() != decoded.len() as u64 { return None; }
            let mut existing = Vec::new();
            (&mut file).take(decoded.len() as u64 + 1).read_to_end(&mut existing).ok()?;
            if existing != decoded { return None; }
            staged.existing = Some(file);
        }
        Err(_) => return None,
    }
    Some(staged)
}

pub fn save_image_to_file(data_url: &str, data_dir: &std::path::Path) -> Option<String> {
    let mut staged = stage_image_file(data_url, data_dir)?;
    let path = staged.path.to_str()?.to_owned();
    staged.keep();
    Some(path)
}

// get_history removed (migrated to repository)

// search_history removed (migrated to repository)

// get_important_items removed (migrated to repository)

// delete_entry_db, delete_entry, enforce_storage_limit, clear_history removed (migrated to repository)

pub fn seed_defaults(conn: &Connection) -> Result<()> {
    // App settings
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.theme', 'mica')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.color_mode', 'system')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.show_app_border', 'true')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.persistent', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.capture_files', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.capture_rich_text', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.rich_text_snapshot_preview', 'true')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.deduplicate', 'true')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.silent_start', 'true')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.delete_after_paste', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.move_to_top_after_paste', 'true')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.privacy_protection', 'true')",
        [],
    );
    let _ = conn.execute("INSERT OR IGNORE INTO settings (key, value) VALUES ('app.privacy_protection_kinds', 'phone,idcard,email,secret')", []);
    let _ = conn.execute("INSERT OR IGNORE INTO settings (key, value) VALUES ('app.privacy_protection_custom_rules', '')", []);
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.cleanup_rules', '')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.app_cleanup_policies', '[]')",
        [],
    );

    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.sequential_mode', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.sequential_hotkey', 'Alt+V')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.rich_paste_hotkey', 'Alt+Shift+V')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.plain_paste_hotkey', '')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.search_hotkey', 'Alt+F')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.relay_send_hotkey', '')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.relay_fetch_hotkey', '')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.quick_paste_modifier', 'disabled')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.quick_paste_when_edge_hidden', 'true')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.sound_enabled', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.sound_paste_enabled', 'true')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.hide_tray_icon', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.hide_dock_icon', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.edge_docking', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.arrow_key_selection', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.window_pinned', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.hotkey', 'Alt+C')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.autostart', 'true')",
        [],
    );

    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.custom_background', '')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.surface_opacity', '50')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.notice_v028_shown', 'true')",
        [],
    );

    // File transfer settings
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('file_transfer_auto_close', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('file_transfer_auto_copy', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('file_server_enabled', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('file_server_port', '12345')",
        [],
    );

    // MQTT settings
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('mqtt_port', '443')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('mqtt_enabled', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('mqtt_server', '')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('mqtt_username', '')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('mqtt_password', '')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('mqtt_topic', '')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('mqtt_protocol', 'wss://')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('mqtt_ssl', 'true')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('mqtt_client_id', '')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('mqtt_ws_path', '/mqtt')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('mqtt_notification_enabled', 'true')",
        [],
    );
    let _ = conn.execute(
        "UPDATE settings
         SET value = ''
         WHERE key = 'mqtt_server'
           AND value = 'tiez.name666.top'
           AND COALESCE((SELECT value FROM settings WHERE key = 'mqtt_enabled'), 'false') = 'false'",
        [],
    );
    let _ = conn.execute(
        "UPDATE settings
         SET value = ''
         WHERE key = 'mqtt_username'
           AND value = 'tiezpublic'
           AND COALESCE((SELECT value FROM settings WHERE key = 'mqtt_enabled'), 'false') = 'false'",
        [],
    );
    let _ = conn.execute(
        "UPDATE settings
         SET value = ''
         WHERE key = 'mqtt_password'
           AND value = 'tiezmessage'
           AND COALESCE((SELECT value FROM settings WHERE key = 'mqtt_enabled'), 'false') = 'false'",
        [],
    );

    // Cloud sync settings
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_enabled', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_auto', 'true')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_provider', 'webdav')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_server', '')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_api_key', '')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_interval_sec', '120')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_snapshot_interval_min', '720')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_cursor', '0')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_settings_applied_at', '0')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_webdav_url', '')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_webdav_username', '')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_webdav_password', '')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_webdav_base_path', 'tiez-sync')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_content_prefs', '{\"text\":true,\"image\":true,\"file_path\":true,\"emoji\":true}')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_webdav_local_seq', '0')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_webdav_op_cursor_map', '{}')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_webdav_blob_cache', '{}')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_webdav_last_snapshot_push_at', '0')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_webdav_last_snapshot_pull_at', '0')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('cloud_sync_webdav_last_head_rebuild_at', '0')",
        [],
    );

    // AI settings
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('ai_enabled', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('ai_target_lang', 'zh')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('ai_enable_thinking', 'false')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('ai_thinking_budget', '1024')",
        [],
    );

    // Storage limit settings
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.persistent_limit_enabled', 'true')",
        [],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('app.persistent_limit', '500')",
        [],
    );

    Ok(())
}

// Migrated to repositories: toggle_pin, update_pinned_order, get_entry_by_content,
// update_entry_content, insert_entry, get_entry_content, get_entry_content_full,
// get_entry_content_with_html, get_entry_by_id, update_entry_tags, get_all_tags,
// create_tag, rename_tag, delete_tag_globally, get_entries_by_tag, set_tag_color, get_tag_colors

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::repository::clipboard_repo::{
        ClipboardRepository, SqliteClipboardRepository,
    };
    use crate::infrastructure::repository::settings_repo::{
        SettingsRepository, SqliteSettingsRepository,
    };

    // 辅助函数：创建一个内存中的临时测试数据库
    fn setup_test_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        // 调用你的 init_db 逻辑（手动执行部分关键建表语句）
        conn.execute(
            "CREATE TABLE clipboard_history (
                id INTEGER PRIMARY KEY,
                content_type TEXT NOT NULL,
                content TEXT NOT NULL,
                html_content TEXT,
                source_app TEXT NOT NULL,
                source_app_path TEXT,
                timestamp INTEGER NOT NULL,
                preview TEXT NOT NULL,
                is_pinned INTEGER NOT NULL DEFAULT 0,
                content_hash INTEGER NOT NULL DEFAULT 0,
                tags TEXT NOT NULL DEFAULT '[]',
                use_count INTEGER NOT NULL DEFAULT 0,
                is_external INTEGER NOT NULL DEFAULT 0,
                pinned_order INTEGER NOT NULL DEFAULT 0,
                sync_updated_at INTEGER NOT NULL DEFAULT 0,
                sync_updated_by TEXT NOT NULL DEFAULT ''
            )",
            [],
        )
        .unwrap();
        conn.execute(
            "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "CREATE TABLE entry_tags (
                entry_id INTEGER NOT NULL,
                tag TEXT NOT NULL,
                PRIMARY KEY (entry_id, tag)
            )",
            [],
        )
        .unwrap();
        conn.execute(
            "CREATE TABLE cloud_sync_tombstones (
                content_type TEXT NOT NULL,
                content_hash INTEGER NOT NULL,
                hash_version INTEGER NOT NULL DEFAULT 2,
                deleted_at INTEGER NOT NULL,
                PRIMARY KEY (content_type, content_hash, hash_version)
            )",
            [],
        )
        .unwrap();
        conn.execute(
            "CREATE TABLE cloud_sync_local_index (
                sync_key TEXT PRIMARY KEY,
                digest TEXT NOT NULL
            )",
            [],
        )
        .unwrap();
        conn
    }

    fn unique_test_data_dir(label: &str) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "tiez_database_{label}_{}_{}",
            std::process::id(),
            unique
        ))
    }

    #[test]
    fn save_image_to_file_uses_gif_extension_for_mislabeled_payload() {
        let data_dir = unique_test_data_dir("gif_extension");
        let gif_bytes = base64::engine::general_purpose::STANDARD
            .decode("R0lGODlhAQABAPAAAP///wAAACH5BAAAAAAALAAAAAABAAEAAAICRAEAOw==")
            .unwrap();
        let data_url = format!(
            "data:image/jpeg;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&gif_bytes)
        );

        let stored = save_image_to_file(&data_url, &data_dir).unwrap();
        let stored_path = std::path::PathBuf::from(stored);

        assert_eq!(
            stored_path.extension().and_then(|value| value.to_str()),
            Some("gif")
        );
        assert_eq!(std::fs::read(&stored_path).unwrap(), gif_bytes);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn save_image_to_file_keeps_png_extension_for_png_payload() {
        let data_dir = unique_test_data_dir("png_extension");
        let png_bytes = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4////fwAJ+wP9KobjigAAAABJRU5ErkJggg==")
            .unwrap();
        let data_url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&png_bytes)
        );

        let stored = save_image_to_file(&data_url, &data_dir).unwrap();
        let stored_path = std::path::PathBuf::from(stored);

        assert_eq!(
            stored_path.extension().and_then(|value| value.to_str()),
            Some("png")
        );
        assert_eq!(std::fs::read(&stored_path).unwrap(), png_bytes);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn test_save_and_get_history() {
        let conn = setup_test_db();

        let entry = ClipboardEntry {
            id: 0,
            content_type: "text".to_string(),
            content: "Hello Integration Test".to_string(),
            html_content: None,
            source_app: "TestApp".to_string(),
            source_app_path: Some("/Applications/TestApp.app".to_string()),
            timestamp: 123456789,
            preview: "Hello...".to_string(),
            is_pinned: false,
            tags: vec![],
            use_count: 0,
            is_external: false,
            pinned_order: 0,
            file_preview_exists: true,
        };

        let conn_arc = Arc::new(Mutex::new(conn));
        let repo = SqliteClipboardRepository::new(conn_arc);

        // 1. 测试保存
        let id = repo.save(&entry, None).expect("保存失败");
        assert!(id > 0);

        // 2. 测试获取
        let history = repo.get_history(10, 0, None).expect("获取历史失败");
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].content, "Hello Integration Test");
        assert_eq!(history[0].source_app, "TestApp");
    }

    #[test]
    fn test_settings_persistence() {
        let conn = setup_test_db();
        let conn_arc = Arc::new(Mutex::new(conn));
        let repo = SqliteSettingsRepository::new(conn_arc);

        // 测试设置保存
        repo.set("test_key", "test_value").unwrap();

        // 测试设置读取
        let val = repo.get("test_key").unwrap();
        assert_eq!(val, Some("test_value".to_string()));
    }

    #[test]
    fn plain_paste_hotkey_is_disabled_by_default() -> Result<()> {
        let conn = setup_test_db();
        seed_defaults(&conn)?;

        let hotkey: String = conn.query_row(
            "SELECT value FROM settings WHERE key = 'app.plain_paste_hotkey'",
            [],
            |row| row.get(0),
        )?;

        assert!(hotkey.is_empty());
        Ok(())
    }

    #[test]
    fn calc_text_hash_preserves_trailing_spaces() {
        assert_ne!(calc_text_hash("hello"), calc_text_hash("hello "));
        assert_eq!(calc_text_hash("hello\r\n"), calc_text_hash("hello\n"));
    }

    #[test]
    fn calc_legacy_text_hash_matches_historical_newline_vectors() {
        assert_eq!(
            calc_legacy_text_hash("  first\r\nsecond  "),
            5_035_531_923_625_562_959
        );
        assert_eq!(
            calc_legacy_text_hash("first\nsecond"),
            5_035_531_923_625_562_959
        );
        assert_eq!(
            calc_legacy_text_hash("first\rsecond"),
            5_524_992_041_363_797_055
        );
    }
}

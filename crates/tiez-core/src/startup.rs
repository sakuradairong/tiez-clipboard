use crate::app_state::SettingsState;
use crate::infrastructure::repository::settings_repo::SettingsRepository;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[cfg(windows)]
pub mod location;

/// Use the caller's platform default (on Windows, %APPDATA%\com.tiez).
pub fn resolve_data_dir(
    default_app_dir: &Path,
    confirm: &dyn Fn(&Path, &Path) -> bool,
) -> std::io::Result<PathBuf> {
    // Portable mode check
    let mut portable_data = None;
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            let candidate = exe_dir.join("data");
            if candidate.exists() && candidate.is_dir() {
                portable_data = Some(candidate);
            }
        }
    }

    // 完整启动编排（读取显式配置 → 贴汁迁移 → 重定向重读 → 目录选择 →
    // 旧标识目录兼容）见 migration::resolve_startup_data_dir；两份数据并存
    // 时弹“是/否”对话框由用户决定，绝不静默覆盖、合并或删除。
    let tiezhi_dirs = crate::migration::discover_old_tiezhi_dirs(default_app_dir);
    let resolution = crate::migration::resolve_startup_data_dir(
        default_app_dir,
        portable_data.as_deref(),
        &tiezhi_dirs,
        confirm,
    );
    // 清理旧“贴汁”安装残留；数据目录及其祖先在受保护列表中，不会被删除。
    crate::migration::cleanup_old_install_residues(&resolution.protected_dirs);

    std::fs::create_dir_all(&resolution.dir)?;
    Ok(resolution.dir)
}

/// GPUI upgrade policy: keep legacy installations, registry, shortcuts and
/// original data-directory locations intact. Only select a path here; the host
/// must acquire its directory lock before Core::open applies any restore/schema.
/// Reuse the shared portable/redirect/identifier decisions, without the legacy
/// install-cleanup or whole-directory rename side effects.
pub fn resolve_data_dir_preserving_installations(
    default_app_dir: &Path,
    confirm: &dyn Fn(&Path, &Path) -> bool,
) -> std::io::Result<PathBuf> {
    use crate::migration::{self, LegacyDataResolution};
    let portable = std::env::current_exe().ok().and_then(|exe| {
        exe.parent().map(|parent| parent.join("data")).filter(|dir| dir.is_dir())
    });
    let redirect = default_app_dir.join("datapath.txt");
    let redirect_exists = redirect.try_exists()?;
    let content = if redirect_exists { Some(std::fs::read_to_string(&redirect)?) } else { None };
    let choice = migration::choose_data_dir(default_app_dir, redirect_exists, content.as_deref(), portable.as_deref());
    if !choice.legacy_allowed { return Ok(choice.dir); }

    if !default_app_dir.join("clipboard.db").try_exists()? {
        let mut candidates: Vec<PathBuf> = Vec::new();
        let mut resolved: Vec<PathBuf> = Vec::new();
        for old in migration::discover_old_tiezhi_dirs(default_app_dir) {
            let old_redirect = old.join("datapath.txt");
            let redirected = if old_redirect.try_exists()? {
                let raw = std::fs::read_to_string(old_redirect)?;
                let target = PathBuf::from(raw.trim());
                if !raw.trim().is_empty() && target.join("clipboard.db").is_file() { Some(target) } else { None }
            } else { None };
            let candidate = redirected.unwrap_or(old);
            if candidate.join("clipboard.db").try_exists()? {
                let real = std::fs::canonicalize(&candidate)?;
                if !resolved.contains(&real) { resolved.push(real); candidates.push(candidate); }
            }
        }
        match candidates.len() {
            0 => {},
            1 => return Ok(candidates.remove(0)),
            _ => return Err(std::io::Error::other("检测到多份旧贴汁数据；保留全部目录，请通过 --data-dir 明确选择")),
        }
    }
    Ok(match migration::evaluate_legacy_identifier_data(default_app_dir) {
        LegacyDataResolution::Adopt { legacy_dir } => legacy_dir,
        LegacyDataResolution::Ambiguous { legacy_dir } if confirm(&legacy_dir, default_app_dir) => legacy_dir,
        _ => choice.dir,
    })
}

pub struct StartupSettings {
    pub theme: String,
    pub persistent: bool,
    pub capture_files: bool,
    pub capture_rich_text: bool,
    pub deduplicate: bool,
    pub auto_copy_file: bool,
    pub silent_start: bool,
    pub delete_after_paste: bool,
    pub privacy_protection: bool,
    pub privacy_kinds: String,
    pub privacy_custom: String,
    pub cleanup_rules: String,
    pub app_cleanup_policies: String,
    pub sequential_mode: bool,
    pub sequential_hotkey: String,
    pub rich_paste_hotkey: String,
    pub plain_paste_hotkey: String,
    pub search_hotkey: String,
    pub relay_send_hotkey: String,
    pub relay_fetch_hotkey: String,
    pub quick_paste_modifier: String,
    pub quick_paste_when_edge_hidden: bool,
    pub sound_enabled: bool,
    pub sound_paste_enabled: bool,
    pub hide_tray_icon: bool,
    pub edge_docking: bool,
    pub follow_mouse: bool,
    pub window_pinned: bool,
    pub window_width: Option<u32>,
    pub window_height: Option<u32>,
    pub main_hotkey: String,
    pub arrow_key_selection: bool,
    pub auto_close_server: bool,
    pub custom_background: String,
}

pub fn load_settings(repo: &impl SettingsRepository) -> StartupSettings {
    StartupSettings {
        theme: repo
            .get("app.theme")
            .unwrap_or(Some("retro".to_string()))
            .unwrap_or("retro".to_string()),
        persistent: repo
            .get("app.persistent")
            .unwrap_or(Some("true".to_string()))
            .map(|v| v == "true")
            .unwrap_or(true),
        capture_files: repo
            .get("app.capture_files")
            .unwrap_or(Some("true".to_string()))
            .map(|v| v == "true")
            .unwrap_or(true),
        capture_rich_text: repo
            .get("app.capture_rich_text")
            .unwrap_or(Some("false".to_string()))
            .map(|v| v == "true")
            .unwrap_or(false),
        deduplicate: repo
            .get("app.deduplicate")
            .unwrap_or(Some("true".to_string()))
            .map(|v| v == "true")
            .unwrap_or(true),
        auto_copy_file: repo
            .get("file_transfer_auto_copy")
            .unwrap_or(Some("false".to_string()))
            .map(|v| v == "true")
            .unwrap_or(false),
        silent_start: repo
            .get("app.silent_start")
            .unwrap_or(Some("true".to_string()))
            .map(|v| v == "true")
            .unwrap_or(true),
        delete_after_paste: repo
            .get("app.delete_after_paste")
            .unwrap_or(Some("false".to_string()))
            .map(|v| v == "true")
            .unwrap_or(false),
        privacy_protection: repo
            .get("app.privacy_protection")
            .unwrap_or(Some("true".to_string()))
            .map(|v| v == "true")
            .unwrap_or(true),
        privacy_kinds: repo
            .get("app.privacy_protection_kinds")
            .unwrap_or(Some("phone,idcard,email,secret".to_string()))
            .unwrap_or("phone,idcard,email,secret".to_string()),
        privacy_custom: repo
            .get("app.privacy_protection_custom_rules")
            .unwrap_or(Some("".to_string()))
            .unwrap_or("".to_string()),
        cleanup_rules: repo
            .get("app.cleanup_rules")
            .unwrap_or(Some("".to_string()))
            .unwrap_or("".to_string()),
        app_cleanup_policies: repo
            .get("app.app_cleanup_policies")
            .unwrap_or(Some("[]".to_string()))
            .unwrap_or("[]".to_string()),
        sequential_mode: repo
            .get("app.sequential_mode")
            .unwrap_or(Some("false".to_string()))
            .map(|v| v == "true")
            .unwrap_or(false),
        sequential_hotkey: repo
            .get("app.sequential_hotkey")
            .unwrap_or(Some("Alt+V".to_string()))
            .unwrap_or("Alt+V".to_string()),
        rich_paste_hotkey: repo
            .get("app.rich_paste_hotkey")
            .unwrap_or(Some("Ctrl+Shift+Z".to_string()))
            .unwrap_or("Ctrl+Shift+Z".to_string()),
        plain_paste_hotkey: repo
            .get("app.plain_paste_hotkey")
            .unwrap_or(Some(String::new()))
            .unwrap_or_default(),
        search_hotkey: repo
            .get("app.search_hotkey")
            .unwrap_or(Some("Alt+F".to_string()))
            .unwrap_or("Alt+F".to_string()),
        relay_send_hotkey: repo
            .get("app.relay_send_hotkey")
            .unwrap_or(Some(String::new()))
            .unwrap_or_default(),
        relay_fetch_hotkey: repo
            .get("app.relay_fetch_hotkey")
            .unwrap_or(Some(String::new()))
            .unwrap_or_default(),
        quick_paste_modifier: repo
            .get("app.quick_paste_modifier")
            .unwrap_or(Some("disabled".to_string()))
            .unwrap_or("disabled".to_string()),
        quick_paste_when_edge_hidden: repo
            .get("app.quick_paste_when_edge_hidden")
            .unwrap_or(Some("true".to_string()))
            .map(|v| v == "true")
            .unwrap_or(true),
        sound_paste_enabled: repo.get("app.sound_paste_enabled").ok().flatten().is_none_or(|v| v == "true"),
        sound_enabled: repo
            .get("app.sound_enabled")
            .unwrap_or(Some("false".to_string()))
            .map(|v| v == "true")
            .unwrap_or(false),
        hide_tray_icon: repo
            .get("app.hide_tray_icon")
            .unwrap_or(Some("false".to_string()))
            .map(|v| v == "true")
            .unwrap_or(false),
        edge_docking: repo
            .get("app.edge_docking")
            .unwrap_or(Some("false".to_string()))
            .map(|v| v == "true")
            .unwrap_or(false),
        follow_mouse: repo
            .get("app.follow_mouse")
            .unwrap_or(Some("true".to_string()))
            .map(|v| v == "true")
            .unwrap_or(true),
        window_pinned: repo
            .get("app.window_pinned")
            .unwrap_or(Some("false".to_string()))
            .map(|v| v == "true")
            .unwrap_or(false),
        window_width: repo
            .get("app.window_width")
            .ok()
            .flatten()
            .and_then(|v| v.parse::<u32>().ok()),
        window_height: repo
            .get("app.window_height")
            .ok()
            .flatten()
            .and_then(|v| v.parse::<u32>().ok()),
        main_hotkey: repo
            .get("app.hotkey")
            .unwrap_or(Some("Win+V".to_string()))
            .unwrap_or("Win+V".to_string()),
        arrow_key_selection: repo
            .get("app.arrow_key_selection")
            .unwrap_or(Some("false".to_string()))
            .map(|v| v == "true")
            .unwrap_or(false),
        auto_close_server: repo
            .get("file_transfer_auto_close")
            .unwrap_or(Some("false".to_string()))
            .map(|v| v == "true")
            .unwrap_or(false),
        custom_background: repo
            .get("app.custom_background")
            .unwrap_or(Some(String::new()))
            .unwrap_or_default(),
    }
}

impl SettingsState {
    pub fn from_startup(s: &StartupSettings) -> Self {
        Self {
            capture_generation: Default::default(),
            capture_notice_generation: Default::default(),
            deduplicate: AtomicBool::new(s.deduplicate),
            persistent: AtomicBool::new(s.persistent),
            file_server_auto_close: AtomicBool::new(s.auto_close_server),
            theme: std::sync::Mutex::new(s.theme.clone()),
            capture_files: AtomicBool::new(s.capture_files),
            capture_rich_text: AtomicBool::new(s.capture_rich_text),
            auto_copy_file: AtomicBool::new(s.auto_copy_file),
            silent_start: AtomicBool::new(s.silent_start),
            delete_after_paste: AtomicBool::new(s.delete_after_paste),
            privacy_protection: AtomicBool::new(s.privacy_protection),
            privacy_protection_kinds: std::sync::Mutex::new(
                s.privacy_kinds
                    .split(',')
                    .map(|x| x.trim().to_string())
                    .collect(),
            ),
            privacy_protection_custom_rules: std::sync::Mutex::new(
                s.privacy_custom
                    .lines()
                    .map(|x| x.trim().to_string())
                    .collect(),
            ),
            cleanup_rules: std::sync::Mutex::new(s.cleanup_rules.clone()),
            app_cleanup_policies: std::sync::Mutex::new(s.app_cleanup_policies.clone()),
            sequential_mode: AtomicBool::new(s.sequential_mode),
            sequential_paste_hotkey: std::sync::Mutex::new(s.sequential_hotkey.clone()),
            rich_paste_hotkey: std::sync::Mutex::new(s.rich_paste_hotkey.clone()),
            plain_paste_hotkey: std::sync::Mutex::new(s.plain_paste_hotkey.clone()),
            search_hotkey: std::sync::Mutex::new(s.search_hotkey.clone()),
            relay_send_hotkey: std::sync::Mutex::new(s.relay_send_hotkey.clone()),
            relay_fetch_hotkey: std::sync::Mutex::new(s.relay_fetch_hotkey.clone()),
            quick_paste_modifier: std::sync::Mutex::new(s.quick_paste_modifier.clone()),
            quick_paste_when_edge_hidden: AtomicBool::new(s.quick_paste_when_edge_hidden),
            sound_enabled: AtomicBool::new(s.sound_enabled),
            sound_paste_enabled: AtomicBool::new(s.sound_paste_enabled),
            hide_tray_icon: AtomicBool::new(s.hide_tray_icon),
            edge_docking: AtomicBool::new(s.edge_docking),
            follow_mouse: AtomicBool::new(s.follow_mouse),
            arrow_key_selection: AtomicBool::new(s.arrow_key_selection),
            main_hotkey: std::sync::Mutex::new(s.main_hotkey.clone()),
        }
    }
}

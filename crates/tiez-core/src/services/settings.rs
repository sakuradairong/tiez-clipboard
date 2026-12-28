use crate::app_state::SettingsState;
use crate::database::DbState;
use crate::error::{AppError, AppResult};
use crate::infrastructure::repository::settings_repo::SettingsRepository;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

pub fn normalize_quick_paste_modifier(value: &str) -> &'static str {
    match value.trim().to_ascii_lowercase().as_str() {
        "disabled" => "disabled",
        "ctrl" => "ctrl",
        "alt" => "alt",
        "shift" => "shift",
        "win" => "win",
        _ => "disabled",
    }
}

pub fn set_deduplication(state: &SettingsState, db: &DbState, enabled: bool) -> AppResult<()> {
    state.deduplicate.store(enabled, Ordering::Relaxed);
    db.settings_repo
        .set("app.deduplicate", &enabled.to_string())
        .map_err(AppError::from)
}

pub fn save_setting(
    db_state: &DbState,
    settings_state: &SettingsState,
    key: String,
    mut value: String,
) -> AppResult<()> {
    if key == "clipboard_relay_shared_key" {
        return Err(AppError::Validation(
            "接力共享密钥只能通过系统安全密钥库配置".to_string(),
        ));
    }
    match key.as_str() {
        "app.language" if !matches!(value.as_str(), "zh" | "tw" | "en") => {
            return Err(AppError::Validation("不支持此界面语言。".into()));
        }
        "app.sensitive_mask_prefix_visible" | "app.sensitive_mask_suffix_visible" => {
            let count = value.parse::<u8>().ok().filter(|n| *n <= 20)
                .ok_or_else(|| AppError::Validation("遮罩可见字符数应为 0 到 20。".into()))?;
            value = count.to_string();
        }
        "app.persistent_limit" => {
            let limit = value.trim().parse::<u32>().ok().filter(|n| (1..=10_000_000).contains(n))
                .ok_or_else(|| AppError::Validation("留存上限应为 1 到 10000000 的整数。".into()))?;
            value = limit.to_string();
        }
        "app.paste_method" if !matches!(value.as_str(), "shift_insert" | "ctrl_v" | "game_mode") => {
            return Err(AppError::Validation("不支持该粘贴方式。".into()));
        }
        "app.arrow_key_selection" => {
            settings_state
                .arrow_key_selection
                .store(value == "true", Ordering::Relaxed);
        }
        "app.sequential_mode" => {
            settings_state
                .sequential_mode
                .store(value == "true", Ordering::Relaxed);
        }
        "app.sound_enabled" => {
            settings_state
                .sound_enabled
                .store(value == "true", Ordering::Relaxed);
        }
        "app.sound_paste_enabled" => {
            db_state.settings_repo.set(&key, &value)?;
            settings_state.sound_paste_enabled.store(value == "true", Ordering::Relaxed);
            return Ok(());
        }
        "app.persistent" => {
            return set_persistence(settings_state, db_state, value != "false");
        }
        "app.capture_files" => {
            return set_capture_files(settings_state, db_state, value != "false");
        }
        "app.capture_rich_text" => {
            return set_capture_rich_text(settings_state, db_state, value == "true");
        }
        "app.silent_start" => {
            settings_state
                .silent_start
                .store(value != "false", Ordering::Relaxed);
        }
        "app.delete_after_paste" => {
            return set_delete_after_paste(settings_state, db_state, value == "true");
        }
        "app.privacy_protection" => {
            return set_privacy_protection(settings_state, db_state, value == "true");
        }
        "app.privacy_protection_kinds" =>
            return set_privacy_protection_kinds(settings_state, db_state,
                value.split(',').map(str::trim).filter(|item| !item.is_empty()).map(str::to_owned).collect()),
        "app.privacy_protection_custom_rules" =>
            return set_privacy_protection_custom_rules(settings_state, db_state, value),
        "app.cleanup_rules" => return set_cleanup_rules(settings_state, db_state, value),
        "app.app_cleanup_policies" => return set_app_cleanup_policies(settings_state, db_state, value),
        "app.edge_docking" => {
            settings_state
                .edge_docking
                .store(value == "true", Ordering::Relaxed);
        }
        "app.follow_mouse" => {
            settings_state
                .follow_mouse
                .store(value != "false", Ordering::Relaxed);
        }
        "app.hide_tray_icon" => {
            settings_state
                .hide_tray_icon
                .store(value == "true", Ordering::Relaxed);
        }
        "app.quick_paste_modifier" => {
            value = normalize_quick_paste_modifier(&value).to_string();
            if let Ok(mut guard) = settings_state.quick_paste_modifier.lock() {
                *guard = value.clone();
            }
        }
        "app.quick_paste_when_edge_hidden" => {
            settings_state
                .quick_paste_when_edge_hidden
                .store(value == "true", Ordering::Relaxed);
        }
        _ => {}
    }

    db_state
        .settings_repo
        .set(&key, &value)
        .map_err(AppError::from)?;

    Ok(())
}

pub(crate) fn is_appearance_setting(key: &str) -> bool {
    matches!(
        key,
        "app.theme"
            | "app.color_mode"
            | "app.compact_mode"
            | "app.clipboard_item_font_size"
            | "app.clipboard_tag_font_size"
            | "app.surface_opacity"
            | "app.gpui_native_material"
            | "app.custom_background"
            | "app.custom_background_opacity"
            | "app.theme_customization"
            | "app.appearance_presets"
    )
}

fn appearance_validation_error(key: &str) -> AppError {
    AppError::Validation(format!("外观设置无效: {key}"))
}

fn validate_appearance_theme(theme: &str) -> bool {
    matches!(
        theme,
        "retro" | "sticky-note" | "mica" | "acrylic" | "paper" | "sakura" | "minimal"
    ) || (theme.starts_with("store-")
        && theme.len() > 6
        && theme.len() <= 128
        && theme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
}

fn validate_appearance_number(key: &str, value: &str, min: u16, max: u16) -> AppResult<()> {
    match value.parse::<u16>() {
        Ok(number) if (min..=max).contains(&number) => Ok(()),
        _ => Err(appearance_validation_error(key)),
    }
}

fn validate_customization(value: &serde_json::Value) -> AppResult<()> {
    let object = value
        .as_object()
        .ok_or_else(|| appearance_validation_error("customization"))?;
    if let Some(accent) = object.get("accentColor").filter(|value| !value.is_null()) {
        let valid = accent
            .as_str()
            .map(|color| {
                color.len() == 7
                    && color.starts_with('#')
                    && color.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
            })
            .unwrap_or(false);
        if !valid {
            return Err(appearance_validation_error("accentColor"));
        }
    }
    if let Some(radius) = object.get("cornerRadius").filter(|value| !value.is_null()) {
        if !radius
            .as_f64()
            .map(|number| (0.0..=24.0).contains(&number))
            .unwrap_or(false)
        {
            return Err(appearance_validation_error("cornerRadius"));
        }
    }
    Ok(())
}

fn validate_preset_profile(value: &serde_json::Value) -> AppResult<()> {
    let profile = value
        .as_object()
        .ok_or_else(|| appearance_validation_error("profile"))?;
    let fields = [
        ("theme", "app.theme"),
        ("colorMode", "app.color_mode"),
        ("compactMode", "app.compact_mode"),
        ("clipboardItemFontSize", "app.clipboard_item_font_size"),
        ("clipboardTagFontSize", "app.clipboard_tag_font_size"),
        ("surfaceOpacity", "app.surface_opacity"),
        ("customBackground", "app.custom_background"),
        ("customBackgroundOpacity", "app.custom_background_opacity"),
    ];
    for (field, key) in fields {
        let value = profile
            .get(field)
            .ok_or_else(|| appearance_validation_error(field))?;
        let serialized = match value {
            serde_json::Value::String(text) => text.clone(),
            serde_json::Value::Bool(boolean) => boolean.to_string(),
            serde_json::Value::Number(number) => number.to_string(),
            _ => return Err(appearance_validation_error(field)),
        };
        validate_appearance_value(key, &serialized)?;
    }
    validate_customization(
        profile
            .get("customization")
            .ok_or_else(|| appearance_validation_error("customization"))?,
    )
}

pub(super) fn validate_appearance_value(key: &str, value: &str) -> AppResult<()> {
    match key {
        "app.theme" if validate_appearance_theme(value) => Ok(()),
        "app.color_mode" if matches!(value, "system" | "light" | "dark") => Ok(()),
        "app.compact_mode" | "app.gpui_native_material" if matches!(value, "true" | "false") => Ok(()),
        "app.clipboard_item_font_size" => validate_appearance_number(key, value, 11, 18),
        "app.clipboard_tag_font_size" => validate_appearance_number(key, value, 8, 14),
        "app.surface_opacity" | "app.custom_background_opacity" => {
            validate_appearance_number(key, value, 0, 100)
        }
        "app.custom_background"
            if value.len() <= 4096 && !value.chars().any(|character| character <= '\u{1f}') =>
        {
            Ok(())
        }
        "app.theme_customization" if value.len() <= 4096 => {
            let parsed: serde_json::Value =
                serde_json::from_str(value).map_err(|_| appearance_validation_error(key))?;
            validate_customization(&parsed)
        }
        "app.appearance_presets" if value.len() <= 128 * 1024 => {
            let parsed: serde_json::Value =
                serde_json::from_str(value).map_err(|_| appearance_validation_error(key))?;
            let presets = parsed
                .as_array()
                .filter(|items| items.len() <= 20)
                .ok_or_else(|| appearance_validation_error(key))?;
            let mut ids = HashSet::new();
            for preset in presets {
                let id = preset
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| appearance_validation_error("id"))?;
                let name = preset
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| appearance_validation_error("name"))?;
                if id.is_empty()
                    || id.len() > 80
                    || !id.as_bytes()[0].is_ascii_alphanumeric()
                    || !id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                    || !ids.insert(id)
                {
                    return Err(appearance_validation_error("id"));
                }
                if name.trim().is_empty() || name.chars().count() > 60 {
                    return Err(appearance_validation_error("name"));
                }
                validate_preset_profile(
                    preset
                        .get("profile")
                        .ok_or_else(|| appearance_validation_error("profile"))?,
                )?;
            }
            Ok(())
        }
        _ => Err(appearance_validation_error(key)),
    }
}

fn validate_appearance_settings(settings: &HashMap<String, String>) -> AppResult<()> {
    if settings.is_empty() || settings.len() > 10 {
        return Err(appearance_validation_error("settings"));
    }
    for (key, value) in settings {
        if !is_appearance_setting(key) {
            return Err(appearance_validation_error(key));
        }
        validate_appearance_value(key, value)?;
    }
    Ok(())
}

pub fn save_appearance_settings(
    db_state: &DbState,
    settings: HashMap<String, String>,
    authorize: impl FnOnce(&str) -> AppResult<()>,
) -> AppResult<()> {
    validate_appearance_settings(&settings)?;
    if let Some(background) = settings.get("app.custom_background") {
        authorize(background)?;
    }
    db_state
        .settings_repo
        .set_many(&settings)
        .map_err(AppError::from)?;
    Ok(())
}

pub fn get_settings(state: &DbState) -> AppResult<HashMap<String, String>> {
    let mut settings = state.settings_repo.application_settings().map_err(AppError::from)?;
    settings.remove("clipboard_relay_shared_key");
    settings.remove("runtime.custom_background_error");

    Ok(settings)
}

pub fn set_file_server_auto_close(
    state: &SettingsState,
    db_state: &DbState,
    enabled: bool,
) -> AppResult<()> {
    state
        .file_server_auto_close
        .store(enabled, Ordering::Relaxed);
    db_state
        .settings_repo
        .set("file_transfer_auto_close", &enabled.to_string())
        .map_err(AppError::from)
}

pub fn set_file_transfer_auto_open(db_state: &DbState, enabled: bool) -> AppResult<()> {
    db_state
        .settings_repo
        .set("file_transfer_auto_open", &enabled.to_string())
        .map_err(AppError::from)
}

pub fn set_arrow_key_selection(state: &SettingsState, enabled: bool) -> AppResult<()> {
    state.arrow_key_selection.store(enabled, Ordering::Relaxed);
    Ok(())
}

fn save_capture_policy(
    state: &SettingsState, db: &DbState, key: &str, value: &str, update: impl FnOnce(),
) -> AppResult<()> {
    db.settings_repo.set_capture_value(key, value, || {
        let mut generation = state.capture_generation.write().map_err(|_| rusqlite::Error::InvalidQuery)?;
        update();
        *generation = generation.wrapping_add(1);
        state.capture_notice_generation.store(*generation, Ordering::Release);
        Ok(())
    })?;
    Ok(())
}

pub fn set_persistence(state: &SettingsState, db_state: &DbState, enabled: bool) -> AppResult<()> {
    save_capture_policy(state, db_state, "app.persistent", &enabled.to_string(), || {
        state.persistent.store(enabled, Ordering::Relaxed);
    })
}

pub fn set_capture_files(
    state: &SettingsState,
    db_state: &DbState,
    enabled: bool,
) -> AppResult<()> {
    save_capture_policy(state, db_state, "app.capture_files", &enabled.to_string(), || {
        state.capture_files.store(enabled, Ordering::Relaxed);
    })
}

pub fn set_capture_rich_text(
    state: &SettingsState,
    db_state: &DbState,
    enabled: bool,
) -> AppResult<()> {
    save_capture_policy(state, db_state, "app.capture_rich_text", &enabled.to_string(), || {
        state.capture_rich_text.store(enabled, Ordering::Relaxed);
    })
}

pub fn set_auto_copy_file(
    state: &SettingsState,
    db_state: &DbState,
    enabled: bool,
) -> AppResult<()> {
    state.auto_copy_file.store(enabled, Ordering::Relaxed);
    db_state
        .settings_repo
        .set(
            "file_transfer_auto_copy",
            if enabled { "true" } else { "false" },
        )
        .map_err(AppError::from)
}

pub fn set_silent_start(state: &SettingsState, db_state: &DbState, enabled: bool) -> AppResult<()> {
    state.silent_start.store(enabled, Ordering::Relaxed);
    db_state
        .settings_repo
        .set("app.silent_start", &enabled.to_string())
        .map_err(AppError::from)
}

pub fn set_delete_after_paste(
    state: &SettingsState,
    db_state: &DbState,
    enabled: bool,
) -> AppResult<()> {
    db_state.settings_repo.set("app.delete_after_paste", &enabled.to_string())?;
    state.delete_after_paste.store(enabled, Ordering::Relaxed);
    Ok(())
}

pub fn set_privacy_protection(
    state: &SettingsState,
    db_state: &DbState,
    enabled: bool,
) -> AppResult<()> {
    save_capture_policy(state, db_state, "app.privacy_protection", &enabled.to_string(), || {
        state.privacy_protection.store(enabled, Ordering::Relaxed);
    })
}

pub fn set_privacy_protection_kinds(
    state: &SettingsState,
    db_state: &DbState,
    kinds: Vec<String>,
) -> AppResult<()> {
    check_privacy_kinds(&kinds)?;
    let serialized = kinds.join(",");
    save_capture_policy(state, db_state, "app.privacy_protection_kinds", &serialized, || {
        *state.privacy_protection_kinds.lock().unwrap() = kinds;
    })
}

pub(super) fn check_privacy_kinds(kinds: &[String]) -> AppResult<()> {
    if kinds.len() > 6 || kinds.iter().any(|kind| !matches!(kind.as_str(),
        "phone" | "idcard" | "email" | "secret" | "password" | "url")) {
        return Err(AppError::Validation("隐私识别类型无效，已保留原配置。".into()));
    }
    Ok(())
}

pub fn set_privacy_protection_custom_rules(
    state: &SettingsState,
    db_state: &DbState,
    rules: String,
) -> AppResult<()> {
    let list = checked_privacy_rules(&rules)?;
    save_capture_policy(state, db_state, "app.privacy_protection_custom_rules", &rules, || {
        *state.privacy_protection_custom_rules.lock().unwrap() = list;
    })
}

pub(super) fn checked_privacy_rules(rules: &str) -> AppResult<Vec<String>> {
    if rules.len() > 16384 || rules.contains('\0') {
        return Err(AppError::Validation("隐私规则限 16 KiB，不能包含空字符。".into()));
    }
    let list = rules
        .lines()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    if list.len() > 32 || list.iter().any(|pattern| {
        pattern.len() > 512 || regex::RegexBuilder::new(pattern).size_limit(512 * 1024).build().is_err()
    }) {
        return Err(AppError::Validation("隐私规则限 32 条，每条须为不超过 512 字节的有效正则。".into()));
    }
    Ok(list)
}

pub fn set_cleanup_rules(
    state: &SettingsState,
    db_state: &DbState,
    rules: String,
) -> AppResult<()> {
    super::clipboard::validate_rules(&rules, None)?;
    let serialized = rules.clone();
    save_capture_policy(state, db_state, "app.cleanup_rules", &serialized, || {
        *state.cleanup_rules.lock().unwrap() = rules;
    })
}

pub fn set_app_cleanup_policies(
    state: &SettingsState,
    db_state: &DbState,
    policies: String,
) -> AppResult<()> {
    checked_app_policies(&policies)?;
    let serialized = policies.clone();
    save_capture_policy(state, db_state, "app.app_cleanup_policies", &serialized, || {
        *state.app_cleanup_policies.lock().unwrap() = policies;
    })
}

pub(crate) fn checked_app_policies(policies: &str) -> AppResult<Vec<super::clipboard::AppCleanupPolicy>> {
    let invalid = || AppError::Validation("应用策略格式无效或超出限制，已保留原配置。".into());
    if policies.len() > 256 * 1024 { return Err(invalid()); }
    let parsed: Vec<super::clipboard::AppCleanupPolicy> =
        serde_json::from_str(policies).map_err(|_| invalid())?;
    if parsed.len() > 128 { return Err(invalid()); }
    for (index, policy) in parsed.iter().enumerate() {
        let invalid = || AppError::Validation(format!("第 {} 条应用策略的名称、路径、动作或类型无效。", index + 1));
        if (policy.app_name.trim().is_empty() && policy.app_path.trim().is_empty())
            || !matches!(policy.action.as_str(), "clean" | "ignore")
            || policy.content_types.len() > 16 || policy.content_types.iter().any(|kind| !matches!(
                kind.as_str(), "text" | "code" | "url" | "rich_text" | "image" | "file" | "video"
            )) { return Err(invalid()); }
        for name in [&policy.app_name, &policy.app_path] {
            if name.len() > 1024 || name.chars().any(char::is_control) { return Err(invalid()); }
            if let Some(pattern) = name.strip_prefix('/').and_then(|s| s.strip_suffix('/')) {
                if pattern.is_empty() || regex::RegexBuilder::new(pattern).size_limit(512 * 1024).build().is_err() {
                    return Err(invalid());
                }
            }
        }
        super::clipboard::validate_rules(&policy.cleanup_rules, None).map_err(|err| match err {
            AppError::Validation(message) => AppError::Validation(format!("第 {} 条应用策略，{message}", index + 1)),
            other => other,
        })?;
    }
    Ok(parsed)
}

pub fn set_sound_enabled(
    state: &SettingsState,
    db_state: &DbState,
    enabled: bool,
) -> AppResult<()> {
    state.sound_enabled.store(enabled, Ordering::Relaxed);
    db_state
        .settings_repo
        .set("app.sound_enabled", &enabled.to_string())
        .map_err(AppError::from)
}

#[cfg(test)]
mod appearance_tests {
    use super::*;

    #[test]
    fn appearance_batch_rejects_non_visual_keys_and_invalid_values() {
        for (key, value) in [
            ("mqtt_password", "secret"),
            ("app.theme", "unknown"),
            ("app.color_mode", "auto"),
            ("app.compact_mode", "1"),
            ("app.clipboard_item_font_size", "19"),
            ("app.clipboard_tag_font_size", "7"),
            ("app.surface_opacity", "101"),
            ("app.custom_background_opacity", "-1"),
            ("app.theme_customization", "not-json"),
            ("app.theme_customization", "[]"),
            (
                "app.theme_customization",
                r##"{"accentColor":"url(example)"}"##,
            ),
            ("app.theme_customization", r##"{"cornerRadius":25}"##),
            ("app.appearance_presets", "{}"),
        ] {
            let settings = HashMap::from([(key.to_string(), value.to_string())]);
            assert!(
                validate_appearance_settings(&settings).is_err(),
                "accepted {key}={value}"
            );
        }
        let oversized = HashMap::from([("app.theme_customization".to_string(), " ".repeat(4097))]);
        assert!(validate_appearance_settings(&oversized).is_err());
    }

    #[test]
    fn appearance_batch_accepts_a_complete_profile_and_named_preset() {
        let profile = serde_json::json!({
            "theme": "minimal",
            "colorMode": "system",
            "compactMode": false,
            "clipboardItemFontSize": 13,
            "clipboardTagFontSize": 10,
            "surfaceOpacity": 50,
            "customBackground": "C:\\old-background.png",
            "customBackgroundOpacity": 45,
            "customization": {"accentColor": "#2F6FED", "cornerRadius": 12}
        });
        let settings = HashMap::from([
            ("app.theme".to_string(), "minimal".to_string()),
            ("app.color_mode".to_string(), "system".to_string()),
            ("app.compact_mode".to_string(), "false".to_string()),
            ("app.clipboard_item_font_size".to_string(), "13".to_string()),
            ("app.clipboard_tag_font_size".to_string(), "10".to_string()),
            ("app.surface_opacity".to_string(), "50".to_string()),
            ("app.custom_background".to_string(), String::new()),
            (
                "app.custom_background_opacity".to_string(),
                "45".to_string(),
            ),
            (
                "app.theme_customization".to_string(),
                r##"{"accentColor":null,"cornerRadius":null}"##.to_string(),
            ),
            (
                "app.appearance_presets".to_string(),
                serde_json::json!([
                    {"id": "local-1", "name": "专注工作", "profile": profile}
                ])
                .to_string(),
            ),
        ]);

        assert!(validate_appearance_settings(&settings).is_ok());
        // Saving a preset may retain an old background path; applying it validates the file separately.
        assert!(validate_appearance_value(
            "app.appearance_presets",
            settings.get("app.appearance_presets").unwrap()
        )
        .is_ok());
    }

    #[test]
    fn appearance_presets_reject_duplicate_ids_and_invalid_profiles() {
        let profile = serde_json::json!({
            "theme": "mica", "colorMode": "dark", "compactMode": true,
            "clipboardItemFontSize": 13, "clipboardTagFontSize": 10,
            "surfaceOpacity": 50, "customBackground": "", "customBackgroundOpacity": 45,
            "customization": {"accentColor": null, "cornerRadius": null}
        });
        let duplicate = serde_json::json!([
            {"id": "same", "name": "A", "profile": profile},
            {"id": "same", "name": "B", "profile": profile}
        ]);
        assert!(
            validate_appearance_value("app.appearance_presets", &duplicate.to_string()).is_err()
        );
        let mut invalid = profile;
        invalid["clipboardItemFontSize"] = serde_json::json!(100);
        let invalid = serde_json::json!([{"id": "valid", "name": "工作", "profile": invalid}]);
        assert!(validate_appearance_value("app.appearance_presets", &invalid.to_string()).is_err());
    }
}

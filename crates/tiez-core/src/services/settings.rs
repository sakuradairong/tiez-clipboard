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
            settings_state
                .delete_after_paste
                .store(value != "false", Ordering::Relaxed);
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
            settings_state
                .delete_after_paste
                .store(value == "true", Ordering::Relaxed);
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

fn validate_appearance_value(key: &str, value: &str) -> AppResult<()> {
    match key {
        "app.theme" if validate_appearance_theme(value) => Ok(()),
        "app.color_mode" if matches!(value, "system" | "light" | "dark") => Ok(()),
        "app.compact_mode" if matches!(value, "true" | "false") => Ok(()),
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
    let mut settings = state.settings_repo.get_all().map_err(AppError::from)?;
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

pub fn set_persistence(state: &SettingsState, db_state: &DbState, enabled: bool) -> AppResult<()> {
    {
        let mut generation = state.capture_generation.write().map_err(|err| AppError::Internal(err.to_string()))?;
        state.persistent.store(enabled, Ordering::Relaxed);
        *generation = generation.wrapping_add(1);
    }
    db_state
        .settings_repo
        .set("app.persistent", &enabled.to_string())
        .map_err(AppError::from)
}

pub fn set_capture_files(
    state: &SettingsState,
    db_state: &DbState,
    enabled: bool,
) -> AppResult<()> {
    {
        let mut generation = state.capture_generation.write().map_err(|err| AppError::Internal(err.to_string()))?;
        state.capture_files.store(enabled, Ordering::Relaxed);
        *generation = generation.wrapping_add(1);
    }
    db_state
        .settings_repo
        .set("app.capture_files", &enabled.to_string())
        .map_err(AppError::from)
}

pub fn set_capture_rich_text(
    state: &SettingsState,
    db_state: &DbState,
    enabled: bool,
) -> AppResult<()> {
    {
        let mut generation = state.capture_generation.write().map_err(|err| AppError::Internal(err.to_string()))?;
        state.capture_rich_text.store(enabled, Ordering::Relaxed);
        *generation = generation.wrapping_add(1);
    }
    db_state
        .settings_repo
        .set("app.capture_rich_text", &enabled.to_string())
        .map_err(AppError::from)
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
    state.delete_after_paste.store(enabled, Ordering::Relaxed);
    db_state
        .settings_repo
        .set("app.delete_after_paste", &enabled.to_string())
        .map_err(AppError::from)
}

pub fn set_privacy_protection(
    state: &SettingsState,
    db_state: &DbState,
    enabled: bool,
) -> AppResult<()> {
    {
        let mut generation = state.capture_generation.write().map_err(|err| AppError::Internal(err.to_string()))?;
        state.privacy_protection.store(enabled, Ordering::Relaxed);
        *generation = generation.wrapping_add(1);
    }
    db_state
        .settings_repo
        .set("app.privacy_protection", &enabled.to_string())
        .map_err(AppError::from)
}

pub fn set_privacy_protection_kinds(
    state: &SettingsState,
    db_state: &DbState,
    kinds: Vec<String>,
) -> AppResult<()> {
    {
        let mut generation = state.capture_generation.write().map_err(|err| AppError::Internal(err.to_string()))?;
        *state.privacy_protection_kinds.lock().unwrap() = kinds.clone();
        *generation = generation.wrapping_add(1);
    }
    let serialized = kinds.join(",");
    db_state
        .settings_repo
        .set("app.privacy_protection_kinds", &serialized)
        .map_err(AppError::from)
}

pub fn set_privacy_protection_custom_rules(
    state: &SettingsState,
    db_state: &DbState,
    rules: String,
) -> AppResult<()> {
    let list = rules
        .lines()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    {
        let mut generation = state.capture_generation.write().map_err(|err| AppError::Internal(err.to_string()))?;
        *state.privacy_protection_custom_rules.lock().unwrap() = list;
        *generation = generation.wrapping_add(1);
    }
    db_state
        .settings_repo
        .set("app.privacy_protection_custom_rules", &rules)
        .map_err(AppError::from)
}

pub fn set_cleanup_rules(
    state: &SettingsState,
    db_state: &DbState,
    rules: String,
) -> AppResult<()> {
    {
        let mut generation = state.capture_generation.write().map_err(|err| AppError::Internal(err.to_string()))?;
        *state.cleanup_rules.lock().unwrap() = rules.clone();
        *generation = generation.wrapping_add(1);
    }
    db_state
        .settings_repo
        .set("app.cleanup_rules", &rules)
        .map_err(AppError::from)
}

pub fn set_app_cleanup_policies(
    state: &SettingsState,
    db_state: &DbState,
    policies: String,
) -> AppResult<()> {
    {
        let mut generation = state.capture_generation.write().map_err(|err| AppError::Internal(err.to_string()))?;
        *state.app_cleanup_policies.lock().unwrap() = policies.clone();
        *generation = generation.wrapping_add(1);
    }
    db_state
        .settings_repo
        .set("app.app_cleanup_policies", &policies)
        .map_err(AppError::from)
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

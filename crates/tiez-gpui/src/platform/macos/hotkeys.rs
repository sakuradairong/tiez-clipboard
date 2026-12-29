use super::{hotkey_label, parse_hotkey, HotkeyCombo};
use std::collections::HashMap;
use tiez_core::error::{AppError, AppResult};
use tiez_core::infrastructure::repository::settings_repo::SettingsRepository;

pub const FIELDS: [(&str, &str); 7] = [
    ("app.hotkey", "呼出或收起"),
    ("app.search_hotkey", "显示搜索框"),
    ("app.rich_paste_hotkey", "粘贴首条，保留格式"),
    ("app.plain_paste_hotkey", "粘贴首条纯文本"),
    ("app.sequential_hotkey", "按采集顺序粘贴"),
    ("app.relay_send_hotkey", "加密发送当前剪贴板文本"),
    ("app.relay_fetch_hotkey", "从接力取回到剪贴板"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action { Toggle, Search, Rich, Plain, Next, RelaySend, RelayFetch, Edge { ticket: u64, row: usize } }

pub type Map = Vec<(HotkeyCombo, Action)>;
const ACTIONS: [Action; 7] = [Action::Toggle, Action::Search, Action::Rich, Action::Plain,
    Action::Next, Action::RelaySend, Action::RelayFetch];
pub const RELAY: &str = "app.gpui_relay_shortcuts";
type Values = HashMap<String, String>;

pub fn save_quick(core: &tiez_core::Core, modifier: String) -> AppResult<String> {
    core.save_setting("app.quick_paste_modifier".into(), modifier.clone())?;
    Ok(modifier)
}

pub fn startup(values: &Values, combo: HotkeyCombo, _disabled: bool) -> Map {
    let mut result = Vec::new();
    for ((key, _), action) in FIELDS.into_iter().zip(ACTIONS) {
        let raw = if action == Action::Toggle {
            values.get(key).map(|v| v.as_str()).unwrap_or("Cmd+Shift+V")
        } else {
            values.get(key).map(|v| v.trim()).unwrap_or_default()
        };
        if raw.is_empty() && action != Action::Toggle { continue; }
        if let Some(parsed) = parse_hotkey(raw).or_else(|| (action == Action::Toggle).then_some(combo)) {
            result.push((parsed, action));
        }
    }
    result
}

pub fn edge_keys(_ticket: u64, _modifier: &str, _rows: u16) {}

pub fn save(core: &tiez_core::Core, draft: Values) -> AppResult<String> {
    for (key, _) in FIELDS {
        if let Some(value) = draft.get(key) {
            if !value.trim().is_empty() && parse_hotkey(value).is_none() {
                return Err(AppError::Validation(format!("快捷键无效: {value}")));
            }
            core.save_setting(key.into(), value.clone())?;
        }
    }
    Ok(hotkey_label(resolve_from_draft(&draft)))
}

fn resolve_from_draft(draft: &Values) -> HotkeyCombo {
    draft.get("app.hotkey").and_then(|v| parse_hotkey(v))
        .unwrap_or_else(|| parse_hotkey("Cmd+Shift+V").expect("fallback"))
}

#[allow(dead_code)]
fn _keep_repo(_: &dyn SettingsRepository) {}

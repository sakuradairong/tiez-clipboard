//! Separate, owned Run value: never replace or remove the legacy Tauri entry.

use std::path::PathBuf;
use winreg::{enums::*, RegKey};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE: &str = "TieZ GPUI";

#[derive(Clone)]
pub struct Autostart {
    command: String,
}

impl Autostart {
    pub fn new(data_dir: Option<PathBuf>) -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut command = format!("{} --minimized", quote(&exe.to_string_lossy()));
        if let Some(dir) = data_dir {
            let dir = std::path::absolute(dir).map_err(|e| e.to_string())?;
            command.push_str(" --data-dir ");
            command.push_str(&quote(&dir.to_string_lossy()));
        }
        Ok(Self { command })
    }

    pub fn enabled(&self) -> Result<bool, String> {
        let key = match RegKey::predef(HKEY_CURRENT_USER).open_subkey(RUN_KEY) {
            Ok(key) => key,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.to_string()),
        };
        match key.get_value::<String, _>(VALUE) {
            Ok(value) if value == self.command => Ok(true),
            Ok(_) => Err("自启项属于另一个 GPUI 路径；请先在原程序中关闭自启".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn set_enabled(&self, enabled: bool) -> Result<bool, String> {
        // Check ownership before any write, including disabling.
        self.enabled()?;
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey_with_flags(RUN_KEY, KEY_READ | KEY_WRITE)
            .map_err(|e| e.to_string())?;
        if enabled {
            key.set_value(VALUE, &self.command).map_err(|e| e.to_string())?;
        } else if let Err(e) = key.delete_value(VALUE) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(e.to_string());
            }
        }
        self.enabled()
    }
}

/// Windows CommandLineToArgvW escaping, including trailing backslashes.
pub(super) fn quote(value: &str) -> String {
    let mut result = String::from("\"");
    let mut slashes = 0;
    for ch in value.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        result.extend(std::iter::repeat_n('\\', slashes * if ch == '"' { 2 } else { 1 }));
        if ch == '"' {
            result.push('\\');
        }
        result.push(ch);
        slashes = 0;
    }
    result.extend(std::iter::repeat_n('\\', slashes * 2));
    result.push('"');
    result
}

use std::path::PathBuf;

#[derive(Clone)]
pub struct Autostart {
    data_dir: Option<PathBuf>,
}

impl Autostart {
    pub fn new(data_dir: Option<PathBuf>) -> Result<Self, String> {
        Ok(Self { data_dir })
    }

    pub fn enabled(&self) -> Result<bool, String> {
        let path = plist_path()?;
        if !path.exists() { return Ok(false); }
        let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        Ok(raw.contains(&expected_program()?))
    }

    pub fn set_enabled(&self, enabled: bool) -> Result<bool, String> {
        let path = plist_path()?;
        if enabled {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(&path, plist_body(self.data_dir.as_deref())?).map_err(|e| e.to_string())?;
        } else if path.exists() {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
        self.enabled()
    }
}

fn plist_path() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or_else(|| "无法读取用户主目录。".to_string())?;
    Ok(PathBuf::from(home).join("Library/LaunchAgents/com.tiez.gpui.plist"))
}

fn expected_program() -> Result<String, String> {
    std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).map_err(|e| e.to_string())
}

fn plist_body(data_dir: Option<&std::path::Path>) -> Result<String, String> {
    let exe = expected_program()?;
    let mut args = format!("    <string>{}</string>\n    <string>--minimized</string>\n", xml(&exe));
    if let Some(dir) = data_dir {
        let dir = std::path::absolute(dir).map_err(|e| e.to_string())?;
        args.push_str(&format!("    <string>--data-dir</string>\n    <string>{}</string>\n", xml(&dir.to_string_lossy())));
    }
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>com.tiez.gpui</string>
  <key>ProgramArguments</key>
  <array>
{args}  </array>
  <key>RunAtLoad</key>
  <true/>
</dict>
</plist>
"#
    ))
}

fn xml(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub(super) fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

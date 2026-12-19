//! Clipboard relay shared key. The secret stays in the Windows credential
//! store and is never written to SQLite, logs, or the cloud snapshot.

use tiez_core::Core;

const SERVICE: &str = "com.tiez.clipboard-relay";
const ACCOUNT: &str = "shared-key-v1";

pub fn status(core: &Core) -> String {
    if let Some(message) = reject_portable(core) {
        return message.into();
    }
    match configured() {
        Ok(true) => "接力密钥已在系统密钥库。界面不显示密钥。".into(),
        Ok(false) => "接力密钥尚未配置。".into(),
        Err(err) => err,
    }
}

pub fn generate(core: &Core) -> String {
    if let Some(message) = reject_portable(core) {
        return message.into();
    }
    let mut bytes = [0u8; 32];
    if let Err(err) = getrandom::getrandom(&mut bytes) {
        return format!("系统安全密钥库不可用：{err}");
    }
    match write_key(&hex_encode(&bytes)) {
        Ok(()) => "已生成并写入系统密钥库。界面不显示密钥，也没有写入数据库。".into(),
        Err(err) => err,
    }
}

pub fn store(core: &Core, raw: &str) -> String {
    if let Some(message) = reject_portable(core) {
        return message.into();
    }
    match write_key(raw) {
        Ok(()) => "已写入系统密钥库。界面不显示密钥，也没有写入数据库。".into(),
        Err(err) => err,
    }
}

pub fn clear(core: &Core) -> String {
    if let Some(message) = reject_portable(core) {
        return message.into();
    }
    let entry = match entry() {
        Ok(entry) => entry,
        Err(err) => return err,
    };
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => "已清除系统密钥库中的接力密钥。".into(),
        Err(err) => format!("系统安全密钥库不可用：{err}"),
    }
}

pub fn migrate(core: &Core) -> String {
    if let Some(message) = reject_portable(core) {
        return message.into();
    }
    let raw = tiez_core::services::settings::get_settings(&core.db)
        .ok()
        .and_then(|map| map.get("clipboard_relay_shared_key").cloned())
        .unwrap_or_default();
    if raw.trim().is_empty() {
        return "设置里没有旧的接力密钥。".into();
    }
    let outcome = match configured() {
        Ok(true) => "系统密钥库里已有接力密钥，没有用设置中的值覆盖。".to_string(),
        Ok(false) => match write_key(&raw) {
            Ok(()) => "已把旧接力密钥迁入系统密钥库。界面不显示密钥。".into(),
            Err(err) => return err,
        },
        Err(err) => return err,
    };
    if let Ok(conn) = core.db.conn.lock() {
        let _ = conn.execute("DELETE FROM settings WHERE key = 'clipboard_relay_shared_key'", []);
    }
    outcome
}

fn configured() -> Result<bool, String> {
    let entry = entry()?;
    match entry.get_password() {
        Ok(value) => validate(&value).map(|_| true),
        Err(keyring::Error::NoEntry) => Ok(false),
        Err(err) => Err(format!("系统安全密钥库不可用：{err}")),
    }
}

fn write_key(raw: &str) -> Result<(), String> {
    let value = validate(raw)?;
    let entry = entry()?;
    entry.set_password(&value).map_err(|err| format!("系统安全密钥库不可用：{err}"))?;
    let stored = entry.get_password().map_err(|err| format!("系统安全密钥库不可用：{err}"))?;
    if stored != value {
        return Err("系统安全密钥库不可用：写入后校验失败".into());
    }
    Ok(())
}

fn validate(raw: &str) -> Result<String, String> {
    let value = raw.trim();
    if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        Ok(value.to_string())
    } else {
        Err("接力共享密钥必须是 64 位小写十六进制字符串".into())
    }
}

fn entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, ACCOUNT).map_err(|err| format!("系统安全密钥库不可用：{err}"))
}

fn reject_portable(core: &Core) -> Option<&'static str> {
    let data_dir = crate::extensions::emoji::data_dir(core);
    let Ok(executable) = std::env::current_exe() else { return None };
    if executable.parent().is_some_and(|parent| parent.join("data") == data_dir) {
        Some("便携数据目录不支持剪贴板接力安全密钥")
    } else {
        None
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

//! Clipboard relay shared key. The secret stays in the Windows credential
//! store and is never written to SQLite, logs, or the cloud snapshot.

use tiez_core::{Core, error::AppError};
use rusqlite::OptionalExtension;

fn unavailable() -> String {
    AppError::Encryption("无法访问系统密钥库，请检查本机凭据管理器。".into()).to_string()
}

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
    if getrandom::getrandom(&mut bytes).is_err() {
        return unavailable();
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
        Err(_) => unavailable(),
    }
}

pub fn migrate(core: &Core) -> String {
    if let Some(message) = reject_portable(core) {
        return message.into();
    }
    // Never expose this entry in the ordinary, filtered settings map. Take
    // just the legacy value, releasing the DB before accessing Credential Manager.
    let read = || -> rusqlite::Result<Option<String>> {
        let conn = core.db.conn.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.query_row(
            "SELECT CASE WHEN length(CAST(value AS BLOB))<=256 THEN value END
             FROM settings WHERE key='clipboard_relay_shared_key'", [], |r| r.get(0),
        ).optional()
    };
    let raw = match read() {
        Ok(Some(v)) if !v.trim().is_empty() => v,
        Ok(_) => return "设置里没有旧的接力密钥。".into(),
        Err(_) => return AppError::Database("读取旧接力密钥失败，已保留原设置。".into()).to_string(),
    };
    let expected = match validate(&raw) { Ok(v) => v, Err(e) => return e };
    let entry = match entry() { Ok(v) => v, Err(e) => return e };
    match entry.get_password() {
        Ok(value) if value == expected => {}
        Ok(_) => return AppError::Validation("系统密钥库已有不同的接力密钥，两份均已保留。".into()).to_string(),
        Err(keyring::Error::NoEntry) => {
            if let Err(e) = write_key(&expected) { return e; }
        }
        Err(_) => return unavailable(),
    }
    let removed = core.db.conn.lock().ok().and_then(|conn| conn.execute(
        "DELETE FROM settings WHERE key='clipboard_relay_shared_key' AND value=?1", [&raw],
    ).ok());
    if removed != Some(1) {
        return AppError::Database("已写入密钥库，但未能清除旧设置，请稍后重试迁入。".into()).to_string();
    }
    "已把旧接力密钥迁入系统密钥库。界面不显示密钥。".into()
}

fn configured() -> Result<bool, String> {
    let entry = entry()?;
    match entry.get_password() {
        Ok(value) => validate(&value).map(|_| true),
        Err(keyring::Error::NoEntry) => Ok(false),
        Err(_) => Err(unavailable()),
    }
}

fn write_key(raw: &str) -> Result<(), String> {
    let value = validate(raw)?;
    let entry = entry()?;
    entry.set_password(&value).map_err(|_| unavailable())?;
    let stored = entry.get_password().map_err(|_| unavailable())?;
    if stored != value {
        return Err(AppError::Encryption("系统密钥库写入后校验失败。".into()).to_string());
    }
    Ok(())
}

fn validate(raw: &str) -> Result<String, String> {
    let value = raw.trim();
    if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        Ok(value.to_string())
    } else {
        Err(AppError::Validation("接力共享密钥必须是 64 位小写十六进制字符串。".into()).to_string())
    }
}

fn entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, ACCOUNT).map_err(|_| unavailable())
}

fn reject_portable(core: &Core) -> Option<&'static str> {
    const ERROR: &str = "便携模式或无法确认数据位置时不支持剪贴板接力。";
    if tiez_core::PORTABLE_BUILD { return Some(ERROR); }
    let Ok(data_dir) = core.data_dir.0.lock().map(|d| d.clone()) else { return Some(ERROR); };
    let Ok(data_dir) = data_dir.canonicalize() else { return Some(ERROR); };
    let Ok(executable) = std::env::current_exe().and_then(|p| p.canonicalize()) else { return Some(ERROR); };
    let Some(parent) = executable.parent() else { return Some(ERROR); };
    match parent.join("data").canonicalize() {
        Ok(path) if path == data_dir => Some(ERROR),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Some(ERROR),
        _ => None,
    }
}

pub(super) fn load(core: &Core) -> tiez_core::error::AppResult<[u8; 32]> {
    use tiez_core::error::AppError;
    if let Some(message) = reject_portable(core) { return Err(AppError::Validation(message.into())); }
    let unavailable = || AppError::Encryption("请在文件传输中设置相同的接力密钥。".into());
    let raw = entry().map_err(|_| unavailable())?.get_password().map_err(|_| unavailable())?;
    let raw = validate(&raw).map_err(|_| unavailable())?;
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&raw[i*2..i*2+2], 16).map_err(|_| unavailable())?;
    }
    Ok(key)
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

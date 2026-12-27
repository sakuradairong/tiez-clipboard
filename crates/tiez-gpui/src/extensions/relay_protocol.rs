//! Encrypted text and receipts use the original WebDAV relay/v1 contract.
//! Never route a relay through the cloud history, paste or AI APIs.
use super::{relay, shutdown};
use crate::{ops::OpReply, UiMsg};
use tiez_core::{Core, database::DbState, error::{AppError, AppResult}, services::exchange::RelayText};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, time::{Duration, Instant}};
use uuid::Uuid;
use std::sync::atomic::{AtomicBool, Ordering};

static ACTIVE: AtomicBool = AtomicBool::new(false);

fn invalid(message: &str) -> AppError { AppError::Validation(message.into()) }
fn failed() -> AppError { AppError::Network("接力请求失败，请检查 WebDAV 地址、权限、网络或证书。".into()) }
fn malformed() -> AppError { invalid("远端接力消息或回执无法验证。") }

const RELAY_SCHEMA_VERSION: u8 = 1;
const RELAY_DEFAULT_TTL_MS: i64 = 10 * 60 * 1000;
const RELAY_MAX_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const RELAY_CLOCK_SKEW_MS: i64 = 5 * 60 * 1000;
const RELAY_MAX_TEXT_BYTES: usize = 64 * 1024;
const RELAY_MAX_JSON_BYTES: usize = 96 * 1024;
const RELAY_MAX_PROPFIND_BYTES: usize = 2 * 1024 * 1024;
const RELAY_MAX_QUEUE_MESSAGES: usize = 2_000;

const RELAY_CONTENT_TYPE: &str = "text/plain; charset=utf-8";
const RELAY_BROADCAST_TARGET: &str = "*";

#[derive(PartialEq, Eq)]
struct RelayConfig {
    send: String,
    fetch: String,
    webdav_url: String,
    webdav_username: String,
    webdav_password: String,
    webdav_base_path: String,
    device_id: String,
    shared_key: [u8; 32],
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RelayTextMessageV1 {
    schema_version: u8,
    message_id: String,
    sender_device_id: String,
    target_device_ids: Vec<String>,
    created_at: i64,
    expires_at: i64,
    content_type: String,
    encryption: String,
    nonce: String,
    ciphertext: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RelayAckV1 {
    schema_version: u8,
    message_id: String,
    recipient_device_id: String,
    nonce: String,
    ciphertext: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RelayAckPayloadV1 {
    message_id: String,
    recipient_device_id: String,
    copied_at: i64,
}

fn ack_aad(message_id: &str, recipient_device_id: &str, file_name: &str) -> Vec<u8> {
    encode_aad_fields(
        &[
            "tiez-relay-ack-v1",
            file_name,
            message_id,
            recipient_device_id,
        ],
        &[RELAY_SCHEMA_VERSION as i64],
    )
}

fn create_ack(
    message_id: &str,
    recipient_device_id: &str,
    file_name: &str,
    copied_at: i64,
    key: &[u8; 32],
) -> AppResult<RelayAckV1> {
    let payload = RelayAckPayloadV1 {
        message_id: message_id.to_string(),
        recipient_device_id: recipient_device_id.to_string(),
        copied_at,
    };
    let plaintext = serde_json::to_vec(&payload)
        .map_err(|_| malformed())?;
    let (nonce, ciphertext) = encrypt_payload(
        &plaintext,
        &ack_aad(message_id, recipient_device_id, file_name),
        key,
    )?;
    Ok(RelayAckV1 {
        schema_version: RELAY_SCHEMA_VERSION,
        message_id: message_id.to_string(),
        recipient_device_id: recipient_device_id.to_string(),
        nonce,
        ciphertext,
    })
}

fn validate_ack(
    ack: &RelayAckV1,
    message_id: &str,
    recipient_device_id: &str,
    file_name: &str,
    key: &[u8; 32],
) -> AppResult<()> {
    if ack.schema_version != RELAY_SCHEMA_VERSION
        || ack.message_id != message_id
        || ack.recipient_device_id != recipient_device_id
    {
        return Err(AppError::Validation(
            "接力消息或回执无效。".to_string(),
        ));
    }
    let plaintext = decrypt_payload(
        &ack.nonce,
        &ack.ciphertext,
        &ack_aad(message_id, recipient_device_id, file_name),
        key,
    )?;
    let payload: RelayAckPayloadV1 = serde_json::from_slice(&plaintext)
        .map_err(|_| AppError::Validation("接力消息或回执无效。".to_string()))?;
    if payload.message_id != message_id
        || payload.recipient_device_id != recipient_device_id
        || payload.copied_at < 0
    {
        return Err(AppError::Validation(
            "接力消息或回执无效。".to_string(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RelayMessageRef {
    created_at: i64,
    message_id: String,
    file_name: String,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn normalize_base_path(raw: &str) -> AppResult<String> {
    let normalized = raw.trim().trim_matches('/');
    if normalized.len() > 512 || normalized.split('/').count() > 12
        || normalized.chars().any(char::is_control) || normalized.contains(['\\', '%', '?', '#']) {
        return Err(invalid("接力根目录格式无效。"));
    }
    if normalized.is_empty() {
        return Ok("tiez-sync".to_string());
    }
    if normalized
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(AppError::Validation(
            "WebDAV 接力目录包含无效路径段".to_string(),
        ));
    }
    Ok(normalized.to_string())
}

fn validate_device_id(device_id: &str) -> AppResult<()> {
    if device_id.is_empty()
        || device_id.len() > 128
        || !device_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    {
        return Err(AppError::Validation(
            "接力消息或回执无效。".to_string(),
        ));
    }
    Ok(())
}

fn validate_text(text: &str) -> AppResult<usize> {
    if text.is_empty() || text.contains('\0') {
        return Err(AppError::Validation("剪贴板中没有可发送的文本".to_string()));
    }
    let byte_len = text.len();
    if byte_len > RELAY_MAX_TEXT_BYTES {
        return Err(AppError::Validation(format!(
            "剪贴板文本超过 {} KiB 接力上限",
            RELAY_MAX_TEXT_BYTES / 1024
        )));
    }
    Ok(byte_len)
}

fn encode_aad_fields(fields: &[&str], numbers: &[i64]) -> Vec<u8> {
    let mut out = Vec::new();
    for field in fields {
        out.extend_from_slice(&(field.len() as u32).to_be_bytes());
        out.extend_from_slice(field.as_bytes());
    }
    for number in numbers {
        out.extend_from_slice(&number.to_be_bytes());
    }
    out
}

fn message_aad(message: &RelayTextMessageV1, file_name: &str) -> Vec<u8> {
    let targets = message.target_device_ids.join("\u{1f}");
    encode_aad_fields(
        &[
            "tiez-relay-message-v1",
            file_name,
            &message.message_id,
            &message.sender_device_id,
            &targets,
            &message.content_type,
            &message.encryption,
        ],
        &[
            message.schema_version as i64,
            message.created_at,
            message.expires_at,
        ],
    )
}

fn encrypt_payload(plaintext: &[u8], aad: &[u8], key: &[u8; 32]) -> AppResult<(String, String)> {
    use base64::Engine;

    let cipher = XChaCha20Poly1305::new_from_slice(key)
        .map_err(|_| AppError::Encryption("无法初始化接力加密".to_string()))?;
    let mut nonce = [0u8; 24];
    getrandom::getrandom(&mut nonce).map_err(|_| AppError::Encryption("无法生成接力随机数。".into()))?;
    let ciphertext = cipher
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| AppError::Encryption("无法加密剪贴板接力内容".to_string()))?;
    Ok((
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(nonce),
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(ciphertext),
    ))
}

fn decrypt_payload(
    nonce: &str,
    ciphertext: &str,
    aad: &[u8],
    key: &[u8; 32],
) -> AppResult<Vec<u8>> {
    use base64::Engine;

    let nonce = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(nonce)
        .map_err(|_| AppError::Encryption("接力消息 nonce 格式无效".to_string()))?;
    let nonce: [u8; 24] = nonce.try_into().map_err(|_| malformed())?;
    let ciphertext = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(ciphertext)
        .map_err(|_| AppError::Encryption("接力消息密文格式无效".to_string()))?;
    let cipher = XChaCha20Poly1305::new_from_slice(key)
        .map_err(|_| AppError::Encryption("无法初始化接力解密".to_string()))?;
    cipher
        .decrypt(
            &XNonce::from(nonce),
            Payload {
                msg: ciphertext.as_ref(),
                aad,
            },
        )
        .map_err(|_| AppError::Encryption("接力消息认证失败，请检查共享密钥".to_string()))
}

fn decrypt_text(
    message: &RelayTextMessageV1,
    file_name: &str,
    key: &[u8; 32],
) -> AppResult<String> {
    let plaintext = decrypt_payload(
        &message.nonce,
        &message.ciphertext,
        &message_aad(message, file_name),
        key,
    )?;
    String::from_utf8(plaintext)
        .map_err(|_| AppError::Encryption("接力消息不是有效 UTF-8 文本".to_string()))
}

struct RelayPaths {
    messages: String,
    recipient_acks: String,
}

fn parse_message_ref(file_name: &str) -> Option<RelayMessageRef> {
    let file_name = file_name.strip_suffix(".json")?;
    let (created_at, message_id) = file_name.split_once("__")?;
    let created_at = created_at.parse::<i64>().ok()?;
    if created_at < 0 {
        return None;
    }
    let message_id = Uuid::parse_str(message_id).ok()?.to_string();
    Some(RelayMessageRef {
        created_at,
        file_name: format!("{}__{}.json", created_at, message_id),
        message_id,
    })
}

fn validate_incoming_message(
    message: &RelayTextMessageV1,
    message_ref: &RelayMessageRef,
    recipient_device_id: &str,
    shared_key: &[u8; 32],
    now: i64,
) -> AppResult<Option<String>> {
    if message.schema_version != RELAY_SCHEMA_VERSION
        || message.message_id != message_ref.message_id
        || message.created_at != message_ref.created_at
        || message.content_type != RELAY_CONTENT_TYPE
    {
        return Err(AppError::Validation(
            "接力消息或回执无效。".to_string(),
        ));
    }
    validate_device_id(&message.sender_device_id)?;
    if message.target_device_ids.is_empty() || message.target_device_ids.len() > 64 {
        return Err(AppError::Validation(
            "接力消息或回执无效。".to_string(),
        ));
    }
    for target in &message.target_device_ids {
        if target != RELAY_BROADCAST_TARGET {
            validate_device_id(target)?;
        }
    }
    let ttl = message.expires_at.saturating_sub(message.created_at);
    if message.created_at > now.saturating_add(RELAY_CLOCK_SKEW_MS)
        || ttl <= 0
        || ttl > RELAY_MAX_TTL_MS
    {
        return Err(AppError::Validation(
            "接力消息或回执无效。".to_string(),
        ));
    }
    if message.encryption != "xchacha20poly1305" {
        return Err(AppError::Validation(
            "接力消息或回执无效。".to_string(),
        ));
    }
    let content = decrypt_text(message, &message_ref.file_name, shared_key)?;
    if message.expires_at <= now { return Ok(None); }
    validate_text(&content)?;
    if message.sender_device_id == recipient_device_id
        || !message
            .target_device_ids
            .iter()
            .any(|target| target == RELAY_BROADCAST_TARGET || target == recipient_device_id)
    {
        return Ok(None);
    }
    Ok(Some(content))
}

fn prune_receipts(db: &DbState, now: i64) -> AppResult<()> {
    let conn = db
        .conn
        .lock()
        .map_err(|_| AppError::Internal("无法读取接力回执。".to_string()))?;
    conn.execute(
        "DELETE FROM clipboard_relay_receipts WHERE expires_at <= ?1",
        params![now],
    )
    .map_err(AppError::from)?;
    Ok(())
}

fn receipt_state(db: &DbState, message_id: &str) -> AppResult<Option<String>> {
    let conn = db
        .conn
        .lock()
        .map_err(|_| AppError::Internal("无法读取接力回执。".to_string()))?;
    let mut stmt = conn
        .prepare("SELECT state FROM clipboard_relay_receipts WHERE message_id = ?1")
        .map_err(AppError::from)?;
    match stmt.query_row(params![message_id], |row| row.get(0)) {
        Ok(state) => Ok(Some(state)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(error) => Err(AppError::from(error)),
    }
}

fn reserve_receipt(db: &DbState, message: &RelayTextMessageV1, now: i64) -> AppResult<bool> {
    let conn = db
        .conn
        .lock()
        .map_err(|_| AppError::Internal("无法读取接力回执。".to_string()))?;
    let inserted = conn
        .execute(
            "INSERT OR IGNORE INTO clipboard_relay_receipts
                (message_id, expires_at, state, ack_json, updated_at)
             VALUES (?1, ?2, 'reserved', '', ?3)",
            params![message.message_id, message.expires_at, now],
        )
        .map_err(AppError::from)?;
    Ok(inserted == 1)
}

fn persist_pending_ack(
    db: &DbState,
    message_id: &str,
    ack: &RelayAckV1,
    now: i64,
) -> AppResult<()> {
    let ack_json = serde_json::to_string(ack)
        .map_err(|_| malformed())?;
    let conn = db
        .conn
        .lock()
        .map_err(|_| AppError::Internal("无法读取接力回执。".to_string()))?;
    conn.execute(
        "UPDATE clipboard_relay_receipts
         SET state = 'copied_pending_ack', ack_json = ?2, updated_at = ?3
         WHERE message_id = ?1",
        params![message_id, ack_json, now],
    )
    .map_err(AppError::from)?;
    Ok(())
}

fn mark_receipt_acked(db: &DbState, message_id: &str, now: i64) -> AppResult<()> {
    let conn = db
        .conn
        .lock()
        .map_err(|_| AppError::Internal("无法读取接力回执。".to_string()))?;
    conn.execute(
        "UPDATE clipboard_relay_receipts SET state = 'acked', updated_at = ?2
         WHERE message_id = ?1",
        params![message_id, now],
    )
    .map_err(AppError::from)?;
    Ok(())
}

fn pending_ack(db: &DbState, message_id: &str) -> AppResult<Option<RelayAckV1>> {
    let conn = db
        .conn
        .lock()
        .map_err(|_| AppError::Internal("无法读取接力回执。".to_string()))?;
    let result: Result<(String, String), rusqlite::Error> = conn.query_row(
        "SELECT state, ack_json FROM clipboard_relay_receipts WHERE message_id = ?1",
        params![message_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    );
    match result {
        Ok((state, ack_json)) if state == "copied_pending_ack" => serde_json::from_str(&ack_json)
            .map(Some)
            .map_err(|_| AppError::Internal("本机接力回执无效。".to_string())),
        Ok(_) | Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(error) => Err(AppError::from(error)),
    }
}

impl RelayConfig {
    fn read(core: &Core) -> AppResult<Self> {
        let values = core.db.settings_repo.connection_options(&[
            "app.anon_id", "app.gpui_relay_id", "cloud_sync_webdav_url", "cloud_sync_webdav_username",
            "cloud_sync_webdav_password", "cloud_sync_webdav_base_path", crate::win32::hotkeys::RELAY,
            "app.relay_send_hotkey", "app.relay_fetch_hotkey",
        ]).map_err(|_| invalid("无法确认接力配置，请检查 WebDAV 凭据。"))?;
        let get = |k| values.get(k).map(String::as_str).unwrap_or_default();
        if get(crate::win32::hotkeys::RELAY) != "true" {
            return Err(invalid("尚未启用本机接力热键。"));
        }
        let raw = get("cloud_sync_webdav_url").trim();
        let url = reqwest::Url::parse(raw).map_err(|_| invalid("请在云同步中填写 HTTPS WebDAV 地址。"))?;
        if url.scheme() != "https" || url.host_str().is_none() || url.password().is_some()
            || !url.username().is_empty() || url.query().is_some() || url.fragment().is_some()
            || raw.len() > 2048 || raw.contains(['\\', '@']) || raw.chars().any(char::is_control)
        { return Err(invalid("接力要求不含账号、参数和片段的 HTTPS WebDAV 地址。")); }
        let device_id = super::normalize_device_id(get("app.anon_id"))
            .or_else(|| super::normalize_device_id(get("app.gpui_relay_id")))
            .ok_or_else(|| invalid("请在常规设置中保存接力热键以初始化本机接力编号。"))?;
        validate_device_id(&device_id)?;
        let username = get("cloud_sync_webdav_username").trim();
        let password = get("cloud_sync_webdav_password");
        if username.is_empty() || username.len() > 512 || password.is_empty() || password.len() > 4096 {
            return Err(invalid("接力需要已保存的 WebDAV 用户名和密码。"));
        }
        Ok(Self {
            webdav_url: url.to_string(), webdav_username: username.to_owned(),
            webdav_password: password.to_owned(),
            webdav_base_path: normalize_base_path(get("cloud_sync_webdav_base_path"))?,
            shared_key: relay::load(core)?, device_id,
            send: get("app.relay_send_hotkey").to_owned(),
            fetch: get("app.relay_fetch_hotkey").to_owned(),
        })
    }
}

struct Transport {
    cfg: RelayConfig,
    client: Client,
    deadline: Instant,
}

impl Transport {
    fn request(&self, method: Method, path: &str, collection: bool) -> RequestBuilder {
        let url = super::cloud_protocol::join_url(&self.cfg.webdav_url, path, collection);
        self.client.request(method, url)
            .basic_auth(&self.cfg.webdav_username, Some(&self.cfg.webdav_password))
    }

    fn current(&self, core: &Core) -> AppResult<()> {
        if shutdown::requested() || Instant::now() >= self.deadline || self.cfg != RelayConfig::read(core)? {
            return Err(invalid("接力已停止、超时或配置发生变化。"));
        }
        Ok(())
    }

    async fn execute(&self, request: RequestBuilder) -> AppResult<Response> {
        if shutdown::requested() || Instant::now() >= self.deadline {
            return Err(invalid("接力已停止或超过等待时间。"));
        }
        request.send().await.map_err(|_| failed())
    }

    async fn ensure(&self) -> AppResult<RelayPaths> {
        let mut path = String::new();
        let method = Method::from_bytes(b"MKCOL").map_err(|_| failed())?;
        let mut create = |segment: &str| {
            if !path.is_empty() { path.push('/'); }
            path.push_str(segment);
            self.request(method.clone(), &path, true)
        };
        for segment in self.cfg.webdav_base_path.split('/').chain(["relay", "v1"]) {
            if !matches!(self.execute(create(segment)).await?.status().as_u16(), 200 | 201 | 204 | 405) {
                return Err(failed());
            }
        }
        let messages = format!("{path}/messages");
        let acks = format!("{path}/acks");
        let recipient_acks = format!("{acks}/{}", self.cfg.device_id);
        for dir in [&messages, &acks, &recipient_acks] {
            let response = self.execute(self.request(method.clone(), dir, true)).await?;
            if !matches!(response.status().as_u16(), 200 | 201 | 204 | 405) { return Err(failed()); }
        }
        Ok(RelayPaths { messages, recipient_acks })
    }

    async fn list(&self, dir: &str) -> AppResult<Vec<RelayMessageRef>> {
        let method = Method::from_bytes(b"PROPFIND").map_err(|_| failed())?;
        let request = self.request(method, dir, true)
            .header("Depth", "1").header("Content-Type", "application/xml")
            .body(r#"<d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/></d:prop></d:propfind>"#);
        let response = self.execute(request).await?;
        if !matches!(response.status().as_u16(), 200 | 207) { return Err(failed()); }
        let data = limited(response, RELAY_MAX_PROPFIND_BYTES).await?;
        let text = std::str::from_utf8(&data).map_err(|_| malformed())?;
        if !text.to_ascii_lowercase().contains("multistatus") { return Err(malformed()); }
        let mut seen = HashSet::new();
        let mut identities = HashSet::new();
        let mut entries = Vec::new();
        // Extract only canonical timestamp/UUID leaf names. Never request an
        // href, authority or path supplied by a directory response.
        for tag in text.split('<') {
            let Some((tag, href)) = tag.split_once('>') else { continue; };
            if tag.starts_with('/') || !tag.trim().rsplit(':').next().is_some_and(|t| t.eq_ignore_ascii_case("href")) {
                continue;
            }
            let Some(leaf) = href.trim().rsplit('/').next().filter(|s| s.len() <= 192) else { continue; };
            let Ok(name) = urlencoding::decode(leaf) else { continue; };
            if !name.ends_with(".json") { continue; }
            let reference = parse_message_ref(&name).filter(|r| r.file_name == name).ok_or_else(malformed)?;
            if seen.insert(reference.file_name.clone()) {
                if !identities.insert(reference.message_id.clone()) { return Err(malformed()); }
                entries.push(reference);
            }
            if entries.len() > RELAY_MAX_QUEUE_MESSAGES + 256 { return Err(invalid("接力队列过大，请整理远端目录。")); }
        }
        entries.sort_unstable_by(|a, b| (b.created_at, &b.file_name).cmp(&(a.created_at, &a.file_name)));
        Ok(entries)
    }

    async fn get(&self, path: &str) -> AppResult<Option<(Vec<u8>, Option<reqwest::header::HeaderValue>)>> {
        let response = self.execute(self.request(Method::GET, path, false)).await?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            StatusCode::OK => {
                let etag = response.headers().get(reqwest::header::ETAG).filter(|v| {
                    let bytes = v.as_bytes();
                    (2..=256).contains(&bytes.len()) && bytes.starts_with(b"\"") && bytes.ends_with(b"\"")
                        && !bytes[1..bytes.len()-1].iter().any(|b| matches!(b, b',' | b'"'))
                }).cloned();
                Ok(Some((limited(response, RELAY_MAX_JSON_BYTES).await?, etag)))
            }
            _ => Err(failed()),
        }
    }

    async fn put(&self, path: &str, value: &impl Serialize) -> AppResult<()> {
        let bytes = serde_json::to_vec(value).map_err(|_| malformed())?;
        if bytes.len() > RELAY_MAX_JSON_BYTES { return Err(malformed()); }
        let request = self.request(Method::PUT, path, false).header("Content-Type", "application/json")
            .header("If-None-Match", "*").body(bytes.clone());
        match self.execute(request).await?.status().as_u16() {
            200 | 201 | 204 => Ok(()),
            409 | 412 if self.get(path).await?.is_some_and(|(existing, _)| existing == bytes) => Ok(()),
            _ => Err(failed()),
        }
    }

    // Only collect authenticated expired objects with a strong conditional
    // delete. Do not evict live messages to make room for a send.
    async fn collect(&self, dir: &str, refs: &mut Vec<RelayMessageRef>) -> AppResult<()> {
        let now = now_ms();
        for _ in 0..8 {
            let Some(old) = refs.last() else { break; };
            if old.created_at > now.saturating_sub(RELAY_DEFAULT_TTL_MS) { break; }
            let path = format!("{dir}/{}", old.file_name);
            if let Some((body, etag)) = self.get(&path).await? {
                let Some(tag) = etag else { break; };
                let message: RelayTextMessageV1 = serde_json::from_slice(&body).map_err(|_| malformed())?;
                validate_incoming_message(&message, old, &self.cfg.device_id, &self.cfg.shared_key, now)?;
                if message.expires_at > now { break; }
                let delete = self.request(Method::DELETE, &path, false).header("If-Match", tag);
                let status = self.execute(delete).await?.status();
                if !status.is_success() && status != StatusCode::NOT_FOUND { break; }
            }
            refs.pop();
        }
        Ok(())
    }
}

async fn limited(mut response: Response, limit: usize) -> AppResult<Vec<u8>> {
    if response.content_length().is_some_and(|n| n > limit as u64) { return Err(malformed()); }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| failed())? {
        if chunk.len() > limit - bytes.len() { return Err(malformed()); }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

impl Transport {
    async fn send(&self, core: &Core, text: RelayText, dir: &str) -> AppResult<String> {
        let created_at = now_ms();
        let message_id = Uuid::new_v4().to_string();
        let file_name = format!("{created_at}__{message_id}.json");
        let mut message = RelayTextMessageV1 {
            schema_version: RELAY_SCHEMA_VERSION, message_id, created_at,
            sender_device_id: self.cfg.device_id.clone(),
            target_device_ids: vec![RELAY_BROADCAST_TARGET.into()],
            expires_at: created_at.saturating_add(RELAY_DEFAULT_TTL_MS),
            content_type: RELAY_CONTENT_TYPE.into(), encryption: "xchacha20poly1305".into(),
            nonce: String::new(), ciphertext: String::new(),
        };
        (message.nonce, message.ciphertext) = encrypt_payload(
            text.text().as_bytes(), &message_aad(&message, &file_name), &self.cfg.shared_key,
        )?;
        self.current(core)?;
        text.validate(core)?;
        self.put(&format!("{dir}/{file_name}"), &message).await?;
        Ok("已发送加密接力，10 分钟内可在其他设备取回。".into())
    }

    async fn fetch(&self, core: &Core, sequence: u32, paths: &RelayPaths, refs: Vec<RelayMessageRef>) -> AppResult<String> {
        let db = &core.db;
        let cfg = &self.cfg;
        prune_receipts(db, now_ms())?;
        let mut retried = false;
        for reference in refs {
            let id = &reference.message_id;
            let name = &reference.file_name;
            if reference.created_at <= now_ms().saturating_sub(RELAY_MAX_TTL_MS + RELAY_CLOCK_SKEW_MS) {
                // The remaining names are older. No valid envelope matching
                // one of those filenames can still be in its delivery window.
                break;
            }
            let ack_path = format!("{}/{name}", paths.recipient_acks);
            if let Some(ack) = pending_ack(db, id)? {
                validate_ack(&ack, id, &cfg.device_id, name, &cfg.shared_key)?;
                self.current(core)?;
                self.put(&ack_path, &ack).await?;
                mark_receipt_acked(db, id, now_ms())?;
                retried = true;
                continue;
            }
            if receipt_state(db, id)?.is_some() { continue; }
            if let Some((body, _)) = self.get(&ack_path).await? {
                let ack: RelayAckV1 = serde_json::from_slice(&body).map_err(|_| malformed())?;
                validate_ack(&ack, id, &cfg.device_id, name, &cfg.shared_key)?;
                continue;
            }
            let Some((body, _)) = self.get(&format!("{}/{name}", paths.messages)).await? else { continue; };
            let message: RelayTextMessageV1 = serde_json::from_slice(&body).map_err(|_| malformed())?;
            let Some(content) = validate_incoming_message(
                &message, &reference, &cfg.device_id, &cfg.shared_key, now_ms(),
            )? else { continue; };
            self.current(core)?;
            if message.expires_at <= now_ms() { continue; }
            let ack = create_ack(id, &cfg.device_id, name, now_ms(), &cfg.shared_key)?;
            if tiez_core::infrastructure::windows_api::win_clipboard::get_clipboard_sequence_number() != sequence {
                return Err(invalid("剪贴板已变化，未覆盖当前内容。"));
            }
            if shutdown::requested() || Instant::now() >= self.deadline {
                return Err(invalid("接力已停止或超过等待时间。"));
            }
            if !reserve_receipt(db, &message, now_ms())? { continue; }
            // From this point do not cancel the local write or roll back an
            // ambiguous delivery. A failed ACK may be retried, never the copy.
            if core.copy_relay_text(&content, sequence).await.is_err() {
                return Err(invalid("无法确认剪贴板写入结果，已保留回执以免重复覆盖。"));
            }
            if persist_pending_ack(db, id, &ack, now_ms()).is_err() {
                return Err(invalid("已复制，但未能保存确认信息。请检查本机存储。"));
            }
            if self.put(&ack_path, &ack).await.is_ok() {
                mark_receipt_acked(db, id, now_ms())?;
                return Ok("接力内容已复制到剪贴板。".into());
            }
            return Ok("已复制，下次取回时将重试上传接力回执。".into());
        }
        Ok(if retried { "已补发接力回执，没有新消息。" } else { "暂无可取回的接力消息。" }.into())
    }
}

async fn run(core: &Core, send: bool, sequence: u32, deadline: Instant) -> AppResult<String> {
    if sequence == 0 || shutdown::requested() || Instant::now() >= deadline {
        return Err(invalid("接力请求已失效。"));
    }
    let cfg = RelayConfig::read(core)?;
    if (if send { &cfg.send } else { &cfg.fetch }).is_empty() {
        return Err(invalid("相应接力热键已停用。"));
    }
    let text = send.then(|| RelayText::current(core, sequence)).transpose()?;
    let client = Client::builder().https_only(true).no_proxy().redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(6)).connect_timeout(Duration::from_secs(4))
        .build().map_err(|_| failed())?;
    let transport = Transport { cfg, client, deadline };
    let paths = transport.ensure().await?;
    let mut refs = transport.list(&paths.messages).await?;
    transport.current(core)?;
    if refs.len() >= RELAY_MAX_QUEUE_MESSAGES.saturating_sub(16) {
        transport.collect(&paths.messages, &mut refs).await?;
    }
    if let Some(text) = text {
        if refs.len() >= RELAY_MAX_QUEUE_MESSAGES {
            return Err(invalid("接力队列已满，未覆盖已有消息。"));
        }
        transport.send(core, text, &paths.messages).await
    } else {
        transport.fetch(core, sequence, &paths, refs).await
    }
}

pub(crate) fn start(
    core: Core, runtime: &'static tokio::runtime::Runtime, send: bool, sequence: u32, at: Instant,
    ui: smol::channel::Sender<UiMsg>,
) {
    let finish = move |result: AppResult<String>| {
        let text = result.unwrap_or_else(|e| match e {
            AppError::Database(_) => AppError::Database("接力回执或配置不可用。".into()).to_string(),
            other => other.to_string(),
        });
        let _ = ui.try_send(UiMsg::Op(OpReply::Relay(text)));
    };
    let Some(guard) = shutdown::try_enter(shutdown::WriteKind::Other) else { return; };
    if ACTIVE.swap(true, Ordering::AcqRel) {
        finish(Err(invalid("上一项接力正在处理。")));
        return;
    }
    runtime.spawn_blocking(move || {
        let _guard = guard;
        let result = runtime.block_on(run(&core, send, sequence, at + Duration::from_secs(30)));
        ACTIVE.store(false, Ordering::Release);
        finish(result);
    });
}

//! LAN file-transfer host. Paths match the React page, including `/ws` and
//! chunked upload. Idle close is local to this host.

use std::collections::HashMap;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use tiez_core::error::{AppError, AppResult};
use tiez_core::services::clipboard::ClipboardData;
use tiez_core::infrastructure::repository::settings_repo::SettingsRepository;
use tiez_core::Core;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

const MAX_BODY: usize = 32 * 1024 * 1024;
const MAX_MESSAGES: usize = 300;
const IDLE_MS: i64 = 5 * 60 * 1000;
const MAX_ASSEMBLED: u64 = 256 * 1024 * 1024;
const MAX_CHUNKS: usize = 1024;
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: u64,
    pub direction: String,
    pub msg_type: String,
    pub content: String,
    pub timestamp: i64,
    pub sender_id: String,
    pub sender_name: String,
    pub file_path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Status {
    pub enabled: bool,
    pub port: u16,
    pub ip: String,
    pub ips: Vec<String>,
    pub path: String,
    pub messages: Vec<ChatMessage>,
    pub error: String,
}

struct OnlineDevice {
    id: String,
    name: String,
    last_seen: i64,
}

struct UploadSession {
    bytes: u64,
}

struct Server {
    stop: AtomicBool,
    switching: AtomicBool,
    port: AtomicU16,
    ip: Mutex<String>,
    display_ip: Mutex<String>,
    messages: Mutex<Vec<ChatMessage>>,
    downloads: Mutex<HashMap<String, String>>,
    handle: Mutex<Option<JoinHandle<()>>>,
    next_id: Mutex<u64>,
    last_activity: AtomicI64,
    auto_close: AtomicBool,
    idle_note: Mutex<Option<String>>,
    ws_tx: Mutex<Option<broadcast::Sender<String>>>,
    devices: Mutex<HashMap<String, OnlineDevice>>,
    uploads: Mutex<HashMap<String, UploadSession>>,
}

fn server() -> &'static Server {
    static SERVER: OnceLock<Server> = OnceLock::new();
    SERVER.get_or_init(|| Server {
        stop: AtomicBool::new(false),
        switching: AtomicBool::new(false),
        port: AtomicU16::new(0),
        ip: Mutex::new(String::new()),
        display_ip: Mutex::new(String::new()),
        messages: Mutex::new(Vec::new()),
        downloads: Mutex::new(HashMap::new()),
        handle: Mutex::new(None),
        next_id: Mutex::new(1),
        last_activity: AtomicI64::new(0),
        auto_close: AtomicBool::new(false),
        idle_note: Mutex::new(None),
        ws_tx: Mutex::new(None),
        devices: Mutex::new(HashMap::new()),
        uploads: Mutex::new(HashMap::new()),
    })
}

pub fn set_auto_close(enabled: bool) {
    server().auto_close.store(enabled, Ordering::SeqCst);
    if enabled {
        touch_activity();
    }
}

pub fn take_idle_note() -> Option<String> {
    server().idle_note.lock().ok().and_then(|mut note| note.take())
}

pub fn snapshot(core: &Core) -> Status {
    let state = server();
    let port = active_port();
    let ips = local_ips();
    let ip = {
        let chosen = state.display_ip.lock().ok().map(|g| g.clone()).unwrap_or_default();
        if !chosen.is_empty() {
            chosen
        } else {
            state.ip.lock().ok().map(|g| g.clone()).unwrap_or_default()
        }
    };
    let ip = if ip.is_empty() { ips.first().cloned().unwrap_or_else(|| "127.0.0.1".into()) } else { ip };
    Status {
        enabled: port != 0,
        port,
        ip,
        ips,
        path: transfer_dir(core).to_string_lossy().to_string(),
        messages: state.messages.lock().map(|g| g.clone()).unwrap_or_default(),
        error: String::new(),
    }
}

pub fn boot_if_enabled(core: &Core, runtime: &'static tokio::runtime::Runtime) -> Status {
    refresh_if_enabled(core, runtime).unwrap_or_else(|| snapshot(core))
}

pub fn refresh_if_enabled(core: &Core, runtime: &'static tokio::runtime::Runtime) -> Option<Status> {
    // A failed write of the off preference must not reopen a stopped receiver.
    if server().stop.load(Ordering::SeqCst) || super::shutdown::requested() { return None; }
    let repo = &core.db.settings_repo;
    if !repo.get("file_server_enabled").ok().flatten().is_some_and(|value| value == "true") {
        return None;
    }
    if active_port() != 0 {
        return Some(snapshot(core));
    }
    let port = repo.get("file_server_port").ok().flatten()
        .and_then(|value| value.parse().ok()).unwrap_or(12345);
    Some(report(core, start(core, runtime, port, Start::Resume)))
}

fn active_port() -> u16 {
    let state = server();
    if state.stop.load(Ordering::SeqCst) { 0 } else { state.port.load(Ordering::SeqCst) }
}

// Port changes run on ops. Idle close runs on Tokio. Neither waits on the
// other, and a timer from a previous listener cannot close its replacement.
struct PortChange;
impl PortChange {
    fn claim() -> Option<Self> {
        server().switching.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok().map(|_| Self)
    }
}
impl Drop for PortChange {
    fn drop(&mut self) { server().switching.store(false, Ordering::SeqCst); }
}

fn report(core: &Core, result: AppResult<()>) -> Status {
    let mut status = snapshot(core);
    if let Err(err) = result { status.error = err.to_string(); }
    status
}

pub fn set_port(core: &Core, runtime: &'static tokio::runtime::Runtime, value: &str) -> Status {
    let current = active_port();
    let result = match value.trim().parse::<u16>() {
        Ok(port) if port != 0 && current != 0 && current != port => start(core, runtime, port, Start::Replace),
        Ok(port) if port != 0 => core.save_setting("file_server_port".into(), port.to_string()),
        _ => Err(AppError::Validation("请输入 1 至 65535 的端口号。".into())),
    };
    report(core, result)
}

pub fn toggle(core: &Core, runtime: &'static tokio::runtime::Runtime, enabled: bool, port: u16) -> Status {
    let result = if enabled {
        if active_port() == 0 { start(core, runtime, port, Start::Enable) } else { Ok(()) }
    } else {
        stop(runtime);
        core.save_setting("file_server_enabled".into(), "false".into())
            .map_err(|_| AppError::Database("接收服务已停止，但未能保存关闭设置。下次启动前请检查数据目录。".into()))
    };
    report(core, result)
}

pub fn set_display_ip(ip: String) {
    if let Ok(mut guard) = server().display_ip.lock() {
        *guard = ip;
    }
}

pub fn send_text(text: String) -> Vec<ChatMessage> {
    push_message("out", "text", text, "pc", "电脑", None);
    messages()
}

pub fn share_file(path: String) -> Result<Vec<ChatMessage>, String> {
    let file = PathBuf::from(path.trim());
    if !file.is_file() {
        return Err("文件不存在".into());
    }
    let stored = file.to_string_lossy().to_string();
    let kind = kind_for_name(&stored);
    push_message("out", kind, stored.clone(), "pc", "电脑", Some(stored));
    Ok(messages())
}

enum Start { Resume, Replace, Enable }

fn start(core: &Core, runtime: &'static tokio::runtime::Runtime, port: u16, mode: Start) -> AppResult<()> {
    let state = server();
    let replacing = matches!(mode, Start::Replace);
    if !replacing { finish_listener(runtime); }
    if matches!(mode, Start::Resume) && state.stop.load(Ordering::SeqCst) { return Ok(()); }
    let (bound_port, listener) = runtime.block_on(bind_port(port))?;
    let ip = local_ips().into_iter().next().unwrap_or_else(|| "127.0.0.1".into());
    let _change = PortChange::claim()
        .ok_or_else(|| AppError::Validation("接收服务正在关闭，请稍后重试。".into()))?;
    if super::shutdown::requested() || (replacing && active_port() == 0) {
        return Err(AppError::Validation("接收服务正在停止，未切换端口。".into()));
    }
    // Do not disturb a live listener if binding or saving the new port fails.
    core.db.settings_repo.set_many(&HashMap::from([
        ("file_server_enabled".into(), "true".into()),
        ("file_server_port".into(), bound_port.to_string()),
    ]))?;
    if replacing { finish_listener(runtime); }
    let _ = take_idle_note();
    state.stop.store(false, Ordering::SeqCst);
    state.auto_close.store(auto_close_setting(core), Ordering::SeqCst);
    touch_activity();
    let (ws_tx, _) = broadcast::channel(32);
    if let Ok(mut guard) = state.ws_tx.lock() {
        *guard = Some(ws_tx);
    }
    let core = core.clone();
    state.port.store(bound_port, Ordering::SeqCst);
    if let Ok(mut guard) = state.ip.lock() {
        *guard = ip;
    }
    // Count the accept loop too: Ready must mean no later accept can
    // create an uncounted connection. Reserve before scheduling the task.
    let listener_guard = crate::extensions::shutdown::enter_transfer_write();
    let task = runtime.spawn(async move {
        let _listener_guard = listener_guard;
        // Only idle reads and device subscriptions observe this signal.
        // Accepted uploads and file/clipboard writes keep their own guards.
        let (_lifetime, clients) = tokio::sync::watch::channel(());
        loop {
            if server().stop.load(Ordering::SeqCst) || crate::extensions::shutdown::requested() {
                break;
            }
            if idle_due() {
                if let Some(_change) = PortChange::claim() {
                    if idle_due() {
                        mark_idle_stop(&core);
                        break;
                    }
                }
            }
            let accepted = tokio::time::timeout(std::time::Duration::from_millis(400), listener.accept()).await;
            if server().stop.load(Ordering::SeqCst) || crate::extensions::shutdown::requested() {
                break;
            }
            let Ok(Ok((stream, _))) = accepted else { continue };
            let core = core.clone();
            let lifetime = clients.clone();
            let guard = crate::extensions::shutdown::enter_transfer_write();
            tokio::spawn(async move {
                let _guard = guard;
                let _ = handle_client(stream, core, lifetime).await;
            });
        }
        drop(listener);
        server().port.store(0, Ordering::SeqCst);
    });
    if let Ok(mut guard) = state.handle.lock() {
        *guard = Some(task);
    }
    Ok(())
}

fn stop(runtime: &'static tokio::runtime::Runtime) {
    let state = server();
    state.stop.store(true, Ordering::SeqCst);
    finish_listener(runtime);
}

fn finish_listener(runtime: &'static tokio::runtime::Runtime) {
    let state = server();
    let task = state.handle.lock().ok().and_then(|mut slot| slot.take());
    if let Some(handle) = task {
        handle.abort();
        // Only the accept loop. Never abort a client handling a transfer.
        let _ = runtime.block_on(handle);
    }
    state.port.store(0, Ordering::SeqCst);
}

async fn bind_port(start: u16) -> AppResult<(u16, TcpListener)> {
    let start = if start == 0 { 12345 } else { start };
    for port in start..=start.saturating_add(20) {
        match TcpListener::bind(("0.0.0.0", port)).await {
            Ok(listener) => return Ok((port, listener)),
            Err(_) => continue,
        }
    }
    Err(AppError::Network(format!("无法使用端口 {start} 至 {}，请更换端口。", start.saturating_add(20))))
}

async fn handle_client(mut stream: TcpStream, core: Core, mut lifetime: tokio::sync::watch::Receiver<()>) -> Result<(), String> {
    // Stop idle connections, but let a started upload finish under its guard.
    let mut first = [0];
    tokio::select! {
        biased;
        _ = lifetime.changed() => return Ok(()),
        result = tokio::time::timeout(std::time::Duration::from_secs(30), stream.peek(&mut first)) =>
            if !matches!(result, Ok(Ok(1))) { return Ok(()); },
    }
    let (head, body) = read_request(&mut stream).await?;
    let mut lines = head.lines();
    let request = lines.next().unwrap_or("");
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if method == "OPTIONS" {
        write_response(&mut stream, 204, "text/plain", b"").await?;
        return Ok(());
    }
    if path == "/ws" {
        let upgrade = header_value(&head, "upgrade").unwrap_or_default();
        if !upgrade.to_ascii_lowercase().contains("websocket") {
            write_response(&mut stream, 400, "text/plain", b"expected websocket").await?;
            return Ok(());
        }
        touch_activity();
        return handle_ws(&mut stream, &head, lifetime).await;
    }
    if path == "/upload_chunk" || path == "/upload-chunk" {
        touch_activity();
        if method != "POST" {
            write_response(&mut stream, 404, "text/plain", b"not found").await?;
            return Ok(());
        }
        let content_type = header_value(&head, "content-type").unwrap_or_default();
        return match receive_chunk(&core, &content_type, &body) {
            Ok(text) => write_response(&mut stream, 200, "text/plain", text.as_bytes()).await,
            Err((status, text)) => write_response(&mut stream, status, "text/plain", text.as_bytes()).await,
        };
    }
    match (method, path) {
        ("GET", "/") => {
            write_response(&mut stream, 200, "text/html; charset=utf-8", PAGE.as_bytes()).await?;
        }
        ("GET", "/poll") => {
            touch_activity();
            let last = query_value(query, "last_id").and_then(|v| v.parse().ok()).unwrap_or(0);
            let body = serde_json::to_vec(&poll_messages(last)).unwrap_or_else(|_| b"[]".to_vec());
            write_response(&mut stream, 200, "application/json", &body).await?;
        }
        ("POST", "/send_text") | ("POST", "/send-text") => {
            touch_activity();
            receive_text(&core, &body)?;
            write_response(&mut stream, 200, "text/plain", b"Text received").await?;
        }
        ("POST", "/upload") => {
            touch_activity();
            let content_type = header_value(&head, "content-type").unwrap_or_default();
            receive_upload(&core, &content_type, &body)?;
            write_response(&mut stream, 200, "text/plain", b"Upload successful").await?;
        }
        ("GET", download) if download.starts_with("/download/") => {
            touch_activity();
            let token = download.trim_start_matches("/download/").split('?').next().unwrap_or("");
            send_download(&mut stream, token).await?;
        }
        _ => {
            write_response(&mut stream, 404, "text/plain", b"not found").await?;
        }
    }
    Ok(())
}

async fn read_request(stream: &mut TcpStream) -> Result<(String, Vec<u8>), String> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let header_end = loop {
        let n = receive_bytes(stream, &mut tmp).await?;
        if n == 0 {
            return Err("连接已关闭".into());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            if pos > 64 * 1024 { return Err("请求头过大".into()); }
            break pos;
        }
        if buf.len() > 64 * 1024 {
            return Err("请求头过大".into());
        }
    };
    let head = std::str::from_utf8(&buf[..header_end]).map_err(|_| "请求头无效")?.to_owned();
    let mut length = None;
    let mut host = None;
    let mut origin = None;
    for line in head.lines().skip(1) {
        let (key, value) = line.split_once(':').ok_or("请求头无效")?;
        let value = value.trim();
        if key.eq_ignore_ascii_case("content-length") {
            if length.is_some() || !value.bytes().all(|c| c.is_ascii_digit()) { return Err("请求大小无效".into()); }
            length = Some(value.parse::<usize>().map_err(|_| "请求大小无效")?);
        } else if key.eq_ignore_ascii_case("transfer-encoding") {
            return Err("请按固定长度传输文件分片".into());
        } else if key.eq_ignore_ascii_case("host") {
            if host.replace(value).is_some() { return Err("请求地址无效".into()); }
        } else if key.eq_ignore_ascii_case("origin") && origin.replace(value).is_some() {
            return Err("请求来源无效".into());
        }
    }
    if let Some(origin) = origin {
        let host = host.ok_or("请求地址无效")?;
        if !origin.eq_ignore_ascii_case(&format!("http://{host}")) {
            return Err("请使用接收服务自身的页面".into());
        }
    }
    let mut body = buf[header_end + 4..].to_vec();
    let len = length.unwrap_or(0);
    if len > MAX_BODY {
        return Err("请求体超过 32MB".into());
    }
    while body.len() < len {
        let n = receive_bytes(stream, &mut tmp).await?;
        if n == 0 { return Err("传输未完成".into()); }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(len);
    Ok((head, body))
}

async fn receive_bytes(stream: &mut TcpStream, buffer: &mut [u8]) -> Result<usize, String> {
    tokio::time::timeout(std::time::Duration::from_secs(30), stream.read(buffer)).await
        .map_err(|_| "等待传输超时".to_string())?.map_err(|_| "无法读取请求".into())
}

async fn write_response(stream: &mut TcpStream, status: u16, content_type: &str, body: &[u8]) -> Result<(), String> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.map_err(|e| e.to_string())?;
    stream.write_all(body).await.map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum WsIncoming {
    #[serde(rename = "identity")]
    Identity { device_id: String, device_name: String },
}

#[derive(Clone, Serialize)]
struct DeviceWire {
    id: String,
    name: String,
    last_seen: i64,
}

async fn handle_ws(stream: &mut TcpStream, head: &str, mut lifetime: tokio::sync::watch::Receiver<()>) -> Result<(), String> {
    let key = header_value(head, "sec-websocket-key").ok_or_else(|| "缺少 Sec-WebSocket-Key".to_string())?;
    let accept = ws_accept(key.trim());
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(response.as_bytes()).await.map_err(|e| e.to_string())?;
    let tx = server().ws_tx.lock().ok().and_then(|guard| guard.clone()).ok_or_else(|| "WebSocket 尚未就绪".to_string())?;
    let mut rx = tx.subscribe();
    let mut current: Option<String> = None;
    loop {
        tokio::select! {
            _ = lifetime.changed() => break,
            incoming = read_ws_frame(stream) => {
                let frame = match incoming {
                    Ok(frame) => frame,
                    Err(_) => break,
                };
                match frame.opcode {
                    0x8 => break,
                    0x9 => {
                        let pong = encode_ws(0xA, &frame.payload);
                        if stream.write_all(&pong).await.is_err() {
                            break;
                        }
                    }
                    0x1 => {
                        touch_activity();
                        let Ok(text) = String::from_utf8(frame.payload) else { continue };
                        if let Ok(WsIncoming::Identity { device_id, device_name }) = serde_json::from_str(&text) {
                            remember_device(&device_id, &device_name);
                            current = Some(device_id);
                        }
                    }
                    _ => {}
                }
            }
            message = rx.recv() => {
                match message {
                    Ok(text) => {
                        if stream.write_all(&encode_ws(0x1, text.as_bytes())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => break,
                }
            }
        }
    }
    if let Some(id) = current {
        forget_device(&id);
    }
    Ok(())
}

struct WsFrame {
    opcode: u8,
    payload: Vec<u8>,
}

async fn read_ws_frame(stream: &mut TcpStream) -> Result<WsFrame, String> {
    let mut head = [0u8; 2];
    stream.read_exact(&mut head).await.map_err(|e| e.to_string())?;
    let opcode = head[0] & 0x0f;
    let masked = head[1] & 0x80 != 0;
    if !masked {
        return Err("客户端 WebSocket 帧没有掩码".into());
    }
    let mut len = (head[1] & 0x7f) as u64;
    if len == 126 {
        let mut ext = [0u8; 2];
        stream.read_exact(&mut ext).await.map_err(|e| e.to_string())?;
        len = u16::from_be_bytes(ext) as u64;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        stream.read_exact(&mut ext).await.map_err(|e| e.to_string())?;
        len = u64::from_be_bytes(ext);
    }
    if len > 64 * 1024 {
        return Err("WebSocket 帧超过 64KB".into());
    }
    let mut mask = [0u8; 4];
    stream.read_exact(&mut mask).await.map_err(|e| e.to_string())?;
    let mut payload = vec![0u8; len as usize];
    if len > 0 {
        stream.read_exact(&mut payload).await.map_err(|e| e.to_string())?;
        for (index, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[index % 4];
        }
    }
    Ok(WsFrame { opcode, payload })
}

fn encode_ws(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 10);
    frame.push(0x80 | opcode);
    if payload.len() < 126 {
        frame.push(payload.len() as u8);
    } else if payload.len() <= u16::MAX as usize {
        frame.push(126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    frame
}

fn ws_accept(key: &str) -> String {
    let digest = Sha1::digest(format!("{key}{WS_GUID}").as_bytes());
    base64::Engine::encode(&base64::engine::general_purpose::STANDARD, digest)
}

fn remember_device(id: &str, name: &str) {
    if let Ok(mut devices) = server().devices.lock() {
        devices.insert(id.to_string(), OnlineDevice { id: id.to_string(), name: name.to_string(), last_seen: now_ms() });
        publish_devices(&devices);
    }
}

fn forget_device(id: &str) {
    if let Ok(mut devices) = server().devices.lock() {
        devices.remove(id);
        publish_devices(&devices);
    }
}

fn publish_devices(devices: &HashMap<String, OnlineDevice>) {
    let wire: Vec<DeviceWire> = devices.values().map(|device| DeviceWire {
        id: device.id.clone(),
        name: device.name.clone(),
        last_seen: device.last_seen,
    }).collect();
    let text = serde_json::json!({ "type": "devices_update", "devices": wire }).to_string();
    if let Ok(guard) = server().ws_tx.lock() {
        if let Some(tx) = guard.as_ref() {
            let _ = tx.send(text);
        }
    }
}

#[derive(Deserialize)]
struct ChunkMetadata {
    upload_id: String,
    chunk_index: usize,
    total_chunks: usize,
    file_name: String,
    sender_id: String,
    sender_name: String,
    #[serde(default)]
    total_size: u64,
    #[serde(default)]
    content_type: Option<String>,
}

fn receive_chunk(core: &Core, content_type: &str, body: &[u8]) -> Result<String, (u16, String)> {
    let boundary = content_type.split("boundary=").nth(1).map(|v| v.trim().trim_matches('"').to_string()).ok_or_else(|| (400, "Missing metadata".into()))?;
    let mut metadata: Option<ChunkMetadata> = None;
    let mut data: Option<Vec<u8>> = None;
    for (name, _, bytes) in split_multipart(body, &boundary) {
        if name == "metadata" {
            metadata = serde_json::from_slice(&bytes).ok();
        } else if name == "data" || name == "file" {
            data = Some(bytes);
        }
    }
    let meta = metadata.ok_or_else(|| (400, "Missing metadata".into()))?;
    let bytes = data.ok_or_else(|| (400, "Missing data".into()))?;
    let upload_id = safe_upload_id(&meta.upload_id).ok_or_else(|| (400, "Bad upload id".into()))?;
    if meta.total_chunks == 0 || meta.total_chunks > MAX_CHUNKS || meta.chunk_index >= meta.total_chunks {
        return Err((400, "Bad chunk index".into()));
    }
    if meta.total_size > MAX_ASSEMBLED {
        return Err((413, "File exceeds 256MB".into()));
    }
    let dir = transfer_dir(core);
    std::fs::create_dir_all(&dir).map_err(|_| (500, "Open failed".into()))?;
    let temp = dir.join(format!(".tmp_{upload_id}"));
    if !temp.starts_with(&dir) {
        return Err((400, "Bad upload path".into()));
    }
    let prior = {
        let sessions = server().uploads.lock().map_err(|_| (500, "Open failed".into()))?;
        sessions.get(&upload_id).map(|session| session.bytes).unwrap_or(0)
    };
    let next = prior.saturating_add(bytes.len() as u64);
    if next > MAX_ASSEMBLED {
        return Err((413, "File exceeds 256MB".into()));
    }
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&temp).map_err(|_| (500, "Open failed".into()))?;
    std::io::Write::write_all(&mut file, &bytes).map_err(|_| (500, "Write failed".into()))?;
    if let Ok(mut sessions) = server().uploads.lock() {
        let session = sessions.entry(upload_id.clone()).or_insert_with(|| UploadSession { bytes: 0 });
        session.bytes = next;
    }
    if meta.chunk_index + 1 != meta.total_chunks {
        return Ok("Chunk received".into());
    }
    let safe_name = Path::new(&meta.file_name).file_name().map(|s| s.to_string_lossy().to_string()).filter(|s| !s.is_empty() && s != "." && s != "..").unwrap_or_else(|| "upload.bin".into());
    let target = dir.join(format!("{}_{safe_name}", now_ms()));
    if !target.starts_with(&dir) {
        return Err((400, "Bad file name".into()));
    }
    std::fs::rename(&temp, &target).map_err(|_| (500, "Finalize failed".into()))?;
    if let Ok(mut sessions) = server().uploads.lock() {
        sessions.remove(&upload_id);
    }
    register_received(core, &target, &safe_name, &meta.sender_id, &meta.sender_name, meta.content_type.as_deref());
    Ok("Upload complete".into())
}

fn receive_text(core: &Core, body: &[u8]) -> Result<(), String> {
    #[derive(Deserialize)]
    struct Incoming {
        content: String,
        #[serde(default)]
        sender_id: String,
        #[serde(default)]
        sender_name: String,
    }
    let incoming: Incoming = serde_json::from_slice(body).map_err(|e| format!("文本格式无效: {e}"))?;
    let sender_id = if incoming.sender_id.is_empty() { "mobile".into() } else { incoming.sender_id };
    let sender_name = if incoming.sender_name.is_empty() { "手机".into() } else { incoming.sender_name };
    push_message("in", "text", incoming.content.clone(), &sender_id, &sender_name, None);
    if core.settings.auto_copy_file.load(Ordering::Relaxed) {
        tiez_core::services::clipboard::process_new_entry(
            core,
            ClipboardData::Text(incoming.content.clone()),
            Some(sender_name),
            None,
        );
        copy_received_text(&incoming.content);
    }
    Ok(())
}

fn receive_upload(core: &Core, content_type: &str, body: &[u8]) -> Result<(), String> {
    let boundary = content_type
        .split("boundary=")
        .nth(1)
        .map(|v| v.trim().trim_matches('"').to_string())
        .ok_or_else(|| "缺少 multipart boundary".to_string())?;
    let mut sender_id = "mobile".to_string();
    let mut sender_name = "手机".to_string();
    let mut file_name = "upload.bin".to_string();
    let mut file_bytes: Option<Vec<u8>> = None;
    for (name, filename, bytes) in split_multipart(body, &boundary) {
        match name.as_str() {
            "sender_id" => sender_id = String::from_utf8_lossy(&bytes).trim().to_string(),
            "sender_name" => sender_name = String::from_utf8_lossy(&bytes).trim().to_string(),
            "file" => {
                if let Some(name) = filename {
                    file_name = name;
                }
                file_bytes = Some(bytes);
            }
            _ => {}
        }
    }
    let bytes = file_bytes.ok_or_else(|| "没有收到文件".to_string())?;
    let dir = transfer_dir(core);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let safe_name = Path::new(&file_name)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "upload.bin".into());
    let stamp = now_ms();
    let target = dir.join(format!("{stamp}_{safe_name}"));
    std::fs::write(&target, &bytes).map_err(|e| e.to_string())?;
    register_received(core, &target, &safe_name, &sender_id, &sender_name, None);
    Ok(())
}

fn register_received(core: &Core, target: &Path, safe_name: &str, sender_id: &str, sender_name: &str, mime: Option<&str>) {
    let stored = target.to_string_lossy().to_string();
    let kind = kind_for(safe_name, mime);
    push_message("in", kind, stored.clone(), sender_id, sender_name, Some(stored.clone()));
    if core.settings.auto_copy_file.load(Ordering::Relaxed) {
        let data = if kind == "image" {
            if let Some(data_url) = inline_image(target) {
                ClipboardData::Image { data_url }
            } else {
                ClipboardData::Files(vec![stored.clone()])
            }
        } else {
            ClipboardData::Files(vec![stored.clone()])
        };
        tiez_core::services::clipboard::process_new_entry(core, data, Some(sender_name.to_string()), None);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let path = stored.clone();
            let guard = crate::extensions::shutdown::enter_transfer_write();
            handle.spawn(async move {
                let _guard = guard;
                let _ = tiez_core::services::clipboard_ops::prepare_clipboard_payload(&path, "file", None, false).await;
            });
        }
    }
    if auto_open(core) {
        if let (Some(parent), Ok(runtime), Some(guard)) = (target.parent(), tokio::runtime::Handle::try_current(),
            super::shutdown::try_enter(super::shutdown::WriteKind::Transfer)) {
            let core = core.clone();
            let folder = parent.to_owned();
            runtime.spawn_blocking(move || {
                let _guard = guard;
                let _ = core.open_local_folder(&folder, crate::win32::open_default);
            });
        }
    }
}

async fn send_download(stream: &mut TcpStream, token: &str) -> Result<(), String> {
    let path = server()
        .downloads
        .lock()
        .ok()
        .and_then(|map| map.get(token).cloned());
    let Some(path) = path else {
        write_response(stream, 404, "text/plain", b"missing file").await?;
        return Ok(());
    };
    match std::fs::read(&path) {
        Ok(bytes) => {
            let name = Path::new(&path).file_name().and_then(|s| s.to_str()).unwrap_or("file");
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nContent-Disposition: attachment; filename=\"{}\"\r\nConnection: close\r\n\r\n",
                bytes.len(),
                name.replace('"', "")
            );
            stream.write_all(head.as_bytes()).await.map_err(|e| e.to_string())?;
            stream.write_all(&bytes).await.map_err(|e| e.to_string())?;
        }
        Err(_) => write_response(stream, 404, "text/plain", b"missing file").await?,
    }
    Ok(())
}

fn poll_messages(last_id: u64) -> Vec<ChatMessage> {
    let Ok(messages) = server().messages.lock() else { return Vec::new() };
    messages
        .iter()
        .filter(|m| m.id > last_id)
        .map(|message| {
            let mut clone = message.clone();
            if let Some(path) = message.file_path.clone() {
                let token = format!("dl_{}", message.id);
                if let Ok(mut map) = server().downloads.lock() {
                    map.insert(token.clone(), path);
                }
                let name = Path::new(&clone.content)
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "file".into());
                clone.content = format!("/download/{token}?name={}", urlencoding::encode(&name));
            }
            clone
        })
        .collect()
}

fn push_message(direction: &str, kind: &str, content: String, sender_id: &str, sender_name: &str, file_path: Option<String>) {
    let state = server();
    let id = {
        let Ok(mut next) = state.next_id.lock() else { return };
        let id = *next;
        *next += 1;
        id
    };
    let message = ChatMessage {
        id,
        direction: direction.into(),
        msg_type: kind.into(),
        content,
        timestamp: now_ms(),
        sender_id: sender_id.into(),
        sender_name: sender_name.into(),
        file_path,
    };
    if let Ok(mut messages) = state.messages.lock() {
        messages.push(message);
        if messages.len() > MAX_MESSAGES {
            let extra = messages.len() - MAX_MESSAGES;
            messages.drain(0..extra);
        }
    }
}

fn messages() -> Vec<ChatMessage> {
    server().messages.lock().map(|g| g.clone()).unwrap_or_default()
}

pub(super) fn locate(core: &Core, id: Option<u64>) -> tiez_core::error::AppResult<()> {
    let Some(id) = id else {
        return core.open_local_folder(&transfer_dir(core), crate::win32::open_default);
    };
    let path = server().messages.lock().ok().and_then(|list| {
        list.iter().find(|row| row.id == id && row.msg_type != "text")
            .and_then(|row| row.file_path.clone())
    }).ok_or_else(|| tiez_core::error::AppError::Validation("传输文件记录不存在或已过期。".into()))?;
    core.reveal_transfer(Path::new(&path), crate::win32::reveal)
}

fn transfer_dir(core: &Core) -> PathBuf {
    let custom = core.db.settings_repo.get("file_transfer_path").ok().flatten()
        .unwrap_or_default();
    if !custom.trim().is_empty() {
        return PathBuf::from(custom.trim());
    }
    crate::extensions::emoji::data_dir(core).join("received")
}

fn auto_open(core: &Core) -> bool {
    core.db.settings_repo.get("file_transfer_auto_open").ok().flatten()
        .map(|v| v == "true")
        .unwrap_or(false)
}

fn kind_for(name: &str, mime: Option<&str>) -> &'static str {
    if let Some(mime) = mime {
        let lower = mime.to_ascii_lowercase();
        if lower.starts_with("image/") {
            return "image";
        }
        if lower.starts_with("video/") {
            return "video";
        }
    }
    kind_for_name(name)
}

fn kind_for_name(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".png") || lower.ends_with(".jpg") || lower.ends_with(".jpeg") || lower.ends_with(".gif") || lower.ends_with(".webp")
    {
        "image"
    } else if lower.ends_with(".mp4") || lower.ends_with(".mov") || lower.ends_with(".mkv") || lower.ends_with(".webm") {
        "video"
    } else {
        "file"
    }
}

fn inline_image(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() || bytes.len() > 2 * 1024 * 1024 {
        return None;
    }
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    let mime = match ext.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    };
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes);
    Some(format!("data:{mime};base64,{b64}"))
}

fn split_multipart(body: &[u8], boundary: &str) -> Vec<(String, Option<String>, Vec<u8>)> {
    let marker = format!("--{boundary}");
    let text_marker = marker.as_bytes();
    let mut parts = Vec::new();
    let mut rest = body;
    while let Some(pos) = find_sub(rest, text_marker) {
        rest = &rest[pos + text_marker.len()..];
        if rest.starts_with(b"--") {
            break;
        }
        if rest.starts_with(b"\r\n") {
            rest = &rest[2..];
        }
        let Some(header_end) = find_sub(rest, b"\r\n\r\n") else { break };
        let header = String::from_utf8_lossy(&rest[..header_end]).to_string();
        rest = &rest[header_end + 4..];
        let end = find_sub(rest, text_marker).unwrap_or(rest.len());
        let mut bytes = rest[..end].to_vec();
        if bytes.ends_with(b"\r\n") {
            bytes.truncate(bytes.len().saturating_sub(2));
        }
        rest = &rest[end..];
        let name = header_attr(&header, "name").unwrap_or_default();
        let filename = header_attr(&header, "filename");
        parts.push((name, filename, bytes));
    }
    parts
}

fn header_attr(header: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=\"");
    if let Some(start) = header.find(&needle) {
        let rest = &header[start + needle.len()..];
        return Some(rest.split('"').next().unwrap_or("").to_string());
    }
    let needle = format!("{key}=");
    let start = header.find(&needle)?;
    let rest = &header[start + needle.len()..];
    Some(rest.split([';', '\r', '\n']).next().unwrap_or("").trim().to_string())
}

fn header_value(head: &str, name: &str) -> Option<String> {
    // The first line is a request line, never a header.
    for line in head.lines().skip(1) {
        let (key, value) = line.split_once(':')?;
        if key.eq_ignore_ascii_case(name) {
            return Some(value.trim().to_string());
        }
    }
    None
}

fn query_value(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then(|| urlencoding::decode(v).ok().map(|s| s.into_owned()).unwrap_or_else(|| v.into()))
    })
}

fn find_sub(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn local_ips() -> Vec<String> {
    let mut ips = Vec::new();
    if let Ok(socket) = UdpSocket::bind("0.0.0.0:0") {
        if socket.connect("192.0.2.1:9").is_ok() {
            if let Ok(addr) = socket.local_addr() {
                if let std::net::IpAddr::V4(ip) = addr.ip() {
                    if !ip.is_unspecified() && !ip.is_loopback() {
                        ips.push(ip.to_string());
                    }
                }
            }
        }
    }
    if ips.is_empty() {
        ips.push("127.0.0.1".into());
    }
    ips
}

fn touch_activity() {
    server().last_activity.store(now_ms(), Ordering::SeqCst);
}

fn idle_due() -> bool {
    if !server().auto_close.load(Ordering::SeqCst) {
        return false;
    }
    let last = server().last_activity.load(Ordering::SeqCst);
    last > 0 && now_ms().saturating_sub(last) >= IDLE_MS
}

fn mark_idle_stop(core: &Core) {
    let _guard = crate::extensions::shutdown::enter_transfer_write();
    let state = server();
    state.stop.store(true, Ordering::SeqCst);
    state.port.store(0, Ordering::SeqCst);
    let result = core.save_setting("file_server_enabled".into(), "false".into());
    if let Ok(mut note) = state.idle_note.lock() {
        *note = Some(if result.is_ok() { "5 分钟无传输，接收服务已关闭。".into() }
            else { AppError::Database("接收服务已因空闲关闭，但保存关闭设置失败。".into()).to_string() });
    }
}

fn auto_close_setting(core: &Core) -> bool {
    core.db.settings_repo.get("file_transfer_auto_close").ok().flatten()
        .map(|value| value == "true")
        .unwrap_or(false)
}

fn safe_upload_id(raw: &str) -> Option<String> {
    let id = raw.trim();
    if (1..=80).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')) {
        Some(id.to_string())
    } else {
        None
    }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}

const PAGE: &str = r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>局域网文件传输</title>
<style>
body{font-family:sans-serif;margin:0;background:#161616;color:#f3f3f3}
main{max-width:640px;margin:0 auto;padding:20px}
h1{font-size:20px} form,section{background:#242424;border-radius:12px;padding:12px;margin:12px 0}
input,button,textarea{font:inherit} textarea,input[type=text]{width:100%;box-sizing:border-box;margin:8px 0;padding:8px;border-radius:8px;border:1px solid #444;background:#111;color:#fff}
button{background:#6ea8fe;color:#111;border:0;border-radius:8px;padding:8px 12px}
#log div{padding:8px 0;border-bottom:1px solid #333;word-break:break-all}
</style></head><body><main>
<h1>局域网文件传输</h1>
<p>把文字或文件发到这台电脑。大文件请一次传完，此页不使用分片。</p>
<form id="text"><textarea id="content" rows="3" placeholder="要发送的文字"></textarea><button>发送文字</button></form>
<form id="file"><input id="pick" type="file"><button>发送文件</button></form>
<section><h2>记录</h2><div id="log">等待消息…</div></section>
<script>
let last=0;
document.getElementById('text').onsubmit=async(e)=>{e.preventDefault();
 const content=document.getElementById('content').value;
 if(!content.trim())return;
 await fetch('/send_text',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({content,sender_id:'phone',sender_name:'手机'})});
 document.getElementById('content').value='';};
document.getElementById('file').onsubmit=async(e)=>{e.preventDefault();
 const file=document.getElementById('pick').files[0]; if(!file)return;
 const body=new FormData(); body.append('sender_id','phone'); body.append('sender_name','手机'); body.append('file',file,file.name);
 await fetch('/upload',{method:'POST',body});};
async function poll(){try{const res=await fetch('/poll?last_id='+last); const rows=await res.json();
 if(rows.length){last=rows[rows.length-1].id; const log=document.getElementById('log'); log.innerHTML='';
  for(const row of rows){const div=document.createElement('div');
   div.textContent=(row.direction==='out'?'电脑':'对方')+' · '+(row.msg_type)+' · '+(row.content.startsWith('/download/')?row.content:row.content.slice(0,180));
   if(row.content.startsWith('/download/')){const a=document.createElement('a'); a.href=row.content; a.textContent=' 下载'; a.style.color='#9cf'; div.appendChild(a);} log.appendChild(div);}}}catch(e){}
 setTimeout(poll,2000);} poll();
</script></main></body></html>"#;

fn copy_received_text(text: &str) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let text = text.to_string();
        let guard = crate::extensions::shutdown::enter_transfer_write();
        handle.spawn(async move {
            let _guard = guard;
            let _ = tiez_core::services::clipboard_ops::set_plain_text_from_app(&text).await;
        });
    }
}

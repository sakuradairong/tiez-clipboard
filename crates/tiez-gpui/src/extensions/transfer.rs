//! LAN file-transfer host. Paths match the React page, including `/ws` and
//! chunked upload. Idle close is local to this host.

use std::collections::HashMap;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use tiez_core::error::{AppError, AppResult};
use tiez_core::transfer_file::{IncomingFile, SharedFile};
use tiez_core::services::clipboard::ClipboardData;
use tiez_core::infrastructure::repository::settings_repo::SettingsRepository;
use tiez_core::Core;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

const MAX_BODY: usize = 32 * 1024 * 1024;
const MAX_MESSAGES: usize = 300;
const TRANSFER_SOURCE: &str = "局域网接收";
const IDLE_MS: i64 = 5 * 60 * 1000;
const MAX_ASSEMBLED: u64 = 256 * 1024 * 1024;
const MAX_CHUNKS: usize = 1024;
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

#[derive(Clone, Serialize)]
struct ChatMessage {
    pub id: u64,
    pub direction: String,
    pub msg_type: String,
    pub content: String,
    pub timestamp: i64,
    pub sender_id: String,
    pub sender_name: String,
    #[serde(skip)]
    file: Option<SharedFile>,
}

#[derive(Debug, Clone)]
pub struct Preview {
    pub id: u64,
    pub outgoing: bool,
    pub sender: String,
    pub content: String,
    pub file: bool,
}

#[derive(Debug, Clone)]
pub struct Status {
    pub enabled: bool,
    pub port: u16,
    pub ip: String,
    pub ips: Vec<String>,
    pub path: String,
    pub messages: Vec<Preview>,
    pub devices: usize,
    pub error: String,
}

struct OnlineDevice {
    id: String,
    name: String,
    last_seen: i64,
}

type Uploads = Arc<Mutex<HashMap<String, Option<UploadSession>>>>;

struct UploadSession {
    file: IncomingFile,
    metadata: ChunkMetadata,
    directory: PathBuf,
    next: usize,
    bytes: u64,
    touched: Instant,
}

struct Server {
    stop: AtomicBool,
    switching: AtomicBool,
    port: AtomicU16,
    ip: Mutex<String>,
    display_ip: Mutex<String>,
    messages: Mutex<Vec<ChatMessage>>,
    handle: Mutex<Option<JoinHandle<()>>>,
    next_id: Mutex<u64>,
    last_activity: AtomicI64,
    auto_close: AtomicBool,
    idle_note: Mutex<Option<String>>,
    ws_tx: Mutex<Option<broadcast::Sender<String>>>,
    devices: Mutex<HashMap<String, OnlineDevice>>,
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
        handle: Mutex::new(None),
        next_id: Mutex::new(1),
        last_activity: AtomicI64::new(0),
        auto_close: AtomicBool::new(false),
        idle_note: Mutex::new(None),
        ws_tx: Mutex::new(None),
        devices: Mutex::new(HashMap::new()),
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
    let (path, error) = match transfer_dir(core) {
        Ok(folder) => (folder.to_string_lossy().into_owned(), String::new()),
        Err(error) => (String::new(), error.to_string()),
    };
    Status {
        enabled: port != 0,
        port,
        ip,
        ips,
        path,
        messages: previews(),
        devices: if port == 0 { 0 } else { state.devices.lock().map(|d| d.len()).unwrap_or(0) },
        error,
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

pub fn send_text(text: String) -> AppResult<()> {
    if text.len() > MAX_BODY || text.trim().is_empty() {
        return Err(AppError::Validation("请填写不超过 32 MiB 的文字。".into()));
    }
    push_message("out", "text", text, "pc", "电脑", None);
    Ok(())
}

pub fn copy_text(runtime: &'static tokio::runtime::Runtime, id: u64) -> AppResult<()> {
    let text = server().messages.lock()?.iter().find(|row| row.id == id && row.file.is_none())
        .map(|row| row.content.clone())
        .ok_or_else(|| AppError::Validation("传输文字不存在或已过期。".into()))?;
    runtime.block_on(tiez_core::services::clipboard_ops::set_plain_text_from_app(&text))
        .map_err(|_| AppError::IO("无法写入剪贴板，请稍后重试。".into()))
}

pub fn share_file(core: &Core, path: String) -> AppResult<()> {
    let file = SharedFile::select(core, Path::new(path.trim()))?;
    let name = file.path().file_name().and_then(|n| n.to_str())
        .ok_or_else(|| AppError::Validation("无法读取共享文件的名称。".into()))?.to_owned();
    push_message("out", kind_for_name(&name), name, "pc", "电脑", Some(file));
    Ok(())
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
        let uploads = Uploads::default();
        loop {
            let expired = uploads.lock().ok().map(|mut sessions|
                sessions.extract_if(|_, session| session.as_ref().is_some_and(|s| s.touched.elapsed() >= Duration::from_secs(300)))
                    .collect::<Vec<_>>());
            drop(expired);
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
            let uploads = uploads.clone();
            let guard = crate::extensions::shutdown::enter_transfer_write();
            tokio::spawn(async move {
                let _guard = guard;
                let _ = handle_client(stream, core, lifetime, uploads).await;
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

async fn handle_client(mut stream: TcpStream, core: Core, mut lifetime: tokio::sync::watch::Receiver<()>, uploads: Uploads) -> Result<(), String> {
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
        return match receive_chunk(&core, &content_type, &body, &uploads) {
            Ok(text) => write_response(&mut stream, 200, "text/plain", text.as_bytes()).await,
            Err((status, text)) => write_response(&mut stream, status, "text/plain", text.as_bytes()).await,
        };
    }
    match (method, path) {
        ("GET", "/") => {
            write_response(&mut stream, 200, "text/html; charset=utf-8", PAGE.as_bytes()).await?;
        }
        ("GET", "/poll") => {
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
                            if device_id.is_empty() || device_id.len() > 128 || device_name.len() > 256
                                || device_id.contains(char::is_control) || device_name.contains(char::is_control)
                                || current.as_ref().is_some_and(|id| id != &device_id) { break; }
                            if !remember_device(&device_id, &device_name, current.is_some()) { break; }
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

fn remember_device(id: &str, name: &str, existing: bool) -> bool {
    if let Ok(mut devices) = server().devices.lock() {
        if !existing && (devices.len() >= 64 || devices.contains_key(id)) { return false; }
        devices.insert(id.to_string(), OnlineDevice { id: id.to_string(), name: name.to_string(), last_seen: now_ms() });
        publish_devices(&devices);
        return true;
    }
    false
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

fn receive_chunk(core: &Core, content_type: &str, body: &[u8], uploads: &Uploads) -> Result<String, (u16, String)> {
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
    if meta.sender_id.len() > 256 || meta.sender_name.len() > 256
        || meta.content_type.as_ref().is_some_and(|v| v.len() > 256) {
        return Err((400, "Invalid upload metadata".into()));
    }
    let dir = transfer_dir(core).map_err(|_| (500, "Folder unavailable".into()))?;
    // Keep a reservation while writing without the session lock. Requests
    // on the old listener cannot continue an upload on a new listener.
    let existing = {
        let mut sessions = uploads.lock().map_err(|_| (500, "Open failed".into()))?;
        if meta.chunk_index == 0 {
            if sessions.len() >= 16 || sessions.contains_key(&upload_id) {
                return Err((400, "Upload slot unavailable".into()));
            }
            sessions.insert(upload_id.clone(), None);
            None
        } else {
            let slot = sessions.get_mut(&upload_id).ok_or_else(|| (400, "Unknown upload".into()))?;
            let current = slot.as_ref().ok_or_else(|| (400, "Busy".into()))?;
            let old = &current.metadata;
            if current.directory != dir || current.next != meta.chunk_index || old.file_name != meta.file_name
                || old.total_chunks != meta.total_chunks || old.total_size != meta.total_size
                || old.sender_id != meta.sender_id || old.sender_name != meta.sender_name || old.content_type != meta.content_type {
                return Err((400, "Unexpected chunk".into()));
            }
            slot.take()
        }
    };
    let next = (|| {
        let mut session = match existing {
            Some(session) => session,
            None => UploadSession {
                file: IncomingFile::begin(core, &dir, &meta.file_name).map_err(|_| (400, "Invalid file or folder".into()))?,
                metadata: meta, directory: dir, next: 0, bytes: 0, touched: Instant::now(),
            },
        };
        let meta = &session.metadata;
        session.bytes = session.bytes.saturating_add(bytes.len() as u64);
        if session.bytes > MAX_ASSEMBLED || (meta.total_size != 0 && session.bytes > meta.total_size) {
            return Err((413, "Upload exceeds declared size".to_string()));
        }
        session.file.append(&bytes).map_err(|_| (500, "Write failed".into()))?;
        session.next += 1;
        session.touched = Instant::now();
        if session.next < meta.total_chunks { return Ok(Some(session)); }
        if meta.total_size != 0 && session.bytes != meta.total_size {
            return Err((400, "Upload incomplete".into()));
        }
        let file = session.file.complete().map_err(|_| (500, "Finalize failed".into()))?;
        register_received(core, file, &meta.file_name, &meta.sender_id, &meta.sender_name, meta.content_type.as_deref());
        Ok(None)
    })();
    let mut sessions = uploads.lock().map_err(|_| (500, "Open failed".into()))?;
    if let Ok(Some(session)) = next {
        sessions.insert(upload_id, Some(session));
        return Ok("Chunk received".into());
    }
    sessions.remove(&upload_id);
    next?;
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
    let incoming: Incoming = serde_json::from_slice(body).map_err(|_| "文本格式无效")?;
    if incoming.sender_id.len() > 256 || incoming.sender_name.len() > 256 { return Err("发送者信息过长".into()); }
    let sender_id = if incoming.sender_id.is_empty() { "mobile".into() } else { incoming.sender_id };
    let sender_name = if incoming.sender_name.is_empty() { "手机".into() } else { incoming.sender_name };
    push_message("in", "text", incoming.content.clone(), &sender_id, &sender_name, None);
    if core.settings.auto_copy_file.load(Ordering::Relaxed) {
        tiez_core::services::clipboard::process_new_entry(
            core,
            ClipboardData::Text(incoming.content.clone()),
            Some(TRANSFER_SOURCE.into()),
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
    if sender_id.len() > 256 || sender_name.len() > 256 { return Err("发送者信息过长".into()); }
    let bytes = file_bytes.ok_or_else(|| "没有收到文件".to_string())?;
    let dir = transfer_dir(core).map_err(|e| e.to_string())?;
    let mut file = IncomingFile::begin(core, &dir, &file_name).map_err(|e| e.to_string())?;
    file.append(&bytes).map_err(|e| e.to_string())?;
    let file = file.complete().map_err(|e| e.to_string())?;
    register_received(core, file, &file_name, &sender_id, &sender_name, None);
    Ok(())
}

fn register_received(core: &Core, file: SharedFile, safe_name: &str, sender_id: &str, sender_name: &str, mime: Option<&str>) {
    let target = file.path();
    let stored = target.to_string_lossy().to_string();
    let kind = kind_for(safe_name, mime);
    push_message("in", kind, safe_name.into(), sender_id, sender_name, Some(file.clone()));
    if core.settings.auto_copy_file.load(Ordering::Relaxed) {
        let data = if kind == "image" {
            if let Some(data_url) = inline_image(&file) {
                ClipboardData::Image { data_url }
            } else {
                ClipboardData::Files(vec![stored.clone()])
            }
        } else {
            ClipboardData::Files(vec![stored.clone()])
        };
        tiez_core::services::clipboard::process_new_entry(core, data, Some(TRANSFER_SOURCE.into()), None);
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
    let id = token.strip_prefix("dl_").and_then(|s| s.parse::<u64>().ok());
    let item = id.and_then(file_for);
    let Some((shared, name)) = item else {
        return write_response(stream, 404, "text/plain", b"missing file").await;
    };
    let Ok(file) = shared.open() else {
        return write_response(stream, 404, "text/plain", b"file changed").await;
    };
    let length = file.metadata().map_err(|_| "无法读取文件")?.len();
    let mut file = tokio::fs::File::from_std(file);
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {length}\r\nContent-Disposition: attachment; filename*=UTF-8''{}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        urlencoding::encode(&name)
    );
    stream.write_all(head.as_bytes()).await.map_err(|_| "无法返回文件信息")?;
    tokio::io::copy(&mut file, stream).await.map_err(|_| "传输中断")?;
    Ok(())
}

fn file_for(id: u64) -> Option<(SharedFile, String)> {
    let messages = server().messages.lock().ok()?;
    let row = messages.iter().find(|row| row.id == id)?;
    Some((row.file.clone()?, row.content.clone()))
}

fn poll_messages(last_id: u64) -> Vec<ChatMessage> {
    let Ok(messages) = server().messages.lock() else { return Vec::new() };
    messages.iter().filter(|m| m.id > last_id).map(|message| {
        let mut row = message.clone();
        if row.file.take().is_some() {
            row.content = format!("/download/dl_{}?name={}", row.id, urlencoding::encode(&row.content));
        }
        row
    }).collect()
}

fn push_message(direction: &str, kind: &str, content: String, sender_id: &str, sender_name: &str, file: Option<SharedFile>) {
    touch_activity();
    let state = server();
    let Ok(mut messages) = state.messages.lock() else { return };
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
        sender_id: sender_id.chars().take(128).collect(),
        sender_name: sender_name.chars().filter(|c| !c.is_control()).take(80).collect(),
        file,
    };
    messages.push(message);
    let mut bytes = 0usize;
    let keep = messages.iter().rev().take(MAX_MESSAGES).take_while(|m| {
        bytes = bytes.saturating_add(m.content.len());
        bytes <= MAX_BODY
    }).count();
    let remove = messages.len() - keep;
    messages.drain(0..remove);
}

fn previews() -> Vec<Preview> {
    let Ok(messages) = server().messages.lock() else { return Vec::new() };
    messages.iter().map(|row| {
        let mut text = row.content.chars();
        let mut content: String = text.by_ref().take(512).collect();
        if text.next().is_some() { content.push('…'); }
        Preview {
            id: row.id, outgoing: row.direction == "out", content,
            sender: row.sender_name.clone(), file: row.file.is_some(),
        }
    }).collect()
}

pub(super) fn locate(core: &Core, id: Option<u64>) -> AppResult<()> {
    let Some(id) = id else {
        let folder = tiez_core::transfer_file::receive_directory(core, &transfer_dir(core)?)?;
        return core.open_local_folder(&folder, crate::win32::open_default);
    };
    let (file, _) = file_for(id).ok_or_else(|| AppError::Validation("传输文件记录不存在或已过期。".into()))?;
    let _checked = file.open()?;
    core.reveal_transfer(file.path(), crate::win32::reveal)
}

fn transfer_dir(core: &Core) -> AppResult<PathBuf> {
    let custom = core.db.settings_repo.get("file_transfer_path")?.unwrap_or_default();
    if !custom.trim().is_empty() {
        return Ok(PathBuf::from(custom.trim()));
    }
    Ok(core.data_dir.0.lock()?.join("received"))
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

fn inline_image(shared: &SharedFile) -> Option<String> {
    let mut handle = shared.open().ok()?;
    if !(1..=2 * 1024 * 1024).contains(&handle.metadata().ok()?.len()) { return None; }
    let path = shared.path();
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut handle, &mut bytes).ok()?;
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
    if !(1..=70).contains(&boundary.len()) || boundary.chars().any(char::is_control) { return Vec::new(); }
    let marker = format!("\r\n--{boundary}");
    let marker = marker.as_bytes();
    let Some(mut rest) = body.strip_prefix(&marker[2..]) else { return Vec::new() };
    let mut parts = Vec::new();
    loop {
        if rest == b"--" || rest == b"--\r\n" { return parts; }
        if parts.len() >= 16 || !rest.starts_with(b"\r\n") { return Vec::new(); }
        rest = &rest[2..];
        let Some(header_end) = find_sub(&rest[..rest.len().min(8192)], b"\r\n\r\n") else { return Vec::new() };
        let Ok(header) = std::str::from_utf8(&rest[..header_end]) else { return Vec::new() };
        let Some(name) = header_attr(header, "name") else { return Vec::new() };
        let filename = header_attr(header, "filename");
        rest = &rest[header_end + 4..];
        let Some(end) = find_sub(rest, marker) else { return Vec::new() };
        // A boundary prefix followed by anything else is malformed. Never
        // publish the first part of an incomplete or ambiguous payload.
        parts.push((name, filename, rest[..end].to_vec()));
        rest = &rest[end + marker.len()..];
    }
}

fn header_attr(header: &str, key: &str) -> Option<String> {
    let disposition = header.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-disposition").then_some(value)
    })?;
    let mut rest = disposition.split_once(';')?.1;
    loop {
        let (attribute, value) = rest.split_once('=')?;
        let (item, tail) = if let Some(text) = value.trim_start().strip_prefix('"') {
            text.split_once('"')?
        } else {
            let n = value.find(';').unwrap_or(value.len());
            (value[..n].trim(), &value[n..])
        };
        if attribute.trim().eq_ignore_ascii_case(key) { return Some(item.to_owned()); }
        rest = tail.trim_start().strip_prefix(';')?;
    }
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
<p>同一网络的设备可以读取传输内容。仅在可信网络使用。单个文件最大 256 MiB。</p>
<form id="text"><textarea id="content" rows="3" placeholder="要发送的文字"></textarea><button>发送文字</button></form>
<form id="file"><input id="pick" type="file"><button>发送文件</button></form>
<p id="status" role="status"></p>
<section><h2>记录</h2><div id="log">等待消息…</div></section>
<script>
const nonce=()=>crypto.getRandomValues(new Uint32Array(4)).join('-');
const sender_id=nonce(),sender_name='手机';
const statusLine=document.getElementById('status');
const ws=new WebSocket('ws://'+location.host+'/ws');
ws.onopen=()=>ws.send(JSON.stringify({type:'identity',device_id:sender_id,device_name:sender_name}));
window.addEventListener('pagehide',()=>ws.close());
async function post(target,body,headers){
 const response=await fetch(target,{method:'POST',body,headers});
 if(!response.ok)throw new Error();
}
document.getElementById('text').onsubmit=async e=>{
 e.preventDefault();
 const input=document.getElementById('content'),button=e.target.querySelector('button'),content=input.value;
 if(!content.trim()||button.disabled)return;
 button.disabled=true;
 try{
  await post('/send_text',JSON.stringify({content,sender_id,sender_name}),{'Content-Type':'application/json'});
  if(input.value===content)input.value='';
  statusLine.textContent='文字已送达';
 }catch{statusLine.textContent='发送失败，请检查连接和内容长度。'}
 finally{button.disabled=false;}
};
document.getElementById('file').onsubmit=async e=>{
 e.preventDefault();
 const file=document.getElementById('pick').files[0],button=e.target.querySelector('button');
 if(!file||button.disabled)return;
 if(file.size>256*1024*1024){statusLine.textContent='文件超过 256 MiB。';return;}
 const upload_id=nonce(),partSize=4*1024*1024,total_chunks=Math.max(1,Math.ceil(file.size/partSize));
 button.disabled=true;
 try{
  for(let chunk_index=0;chunk_index<total_chunks;chunk_index++){
   statusLine.textContent='正在发送 '+(chunk_index+1)+' / '+total_chunks;
   const body=new FormData();
   body.append('metadata',JSON.stringify({upload_id,chunk_index,total_chunks,file_name:file.name,
    sender_id,sender_name,total_size:file.size,content_type:file.type}));
   body.append('data',file.slice(chunk_index*partSize,(chunk_index+1)*partSize),'part');
   await post('/upload_chunk',body);
  }
  statusLine.textContent='文件已送达';
 }catch{statusLine.textContent='发送失败，请检查连接、文件名和电脑上的接收目录。'}
 finally{button.disabled=false;}
};
let last=0,failures=0;
async function poll(){
 try{
  const response=await fetch('/poll?last_id='+last,{cache:'no-store'});
  if(!response.ok)throw new Error();
  const rows=await response.json(),log=document.getElementById('log');
  if(!last&&rows.length)log.replaceChildren();
  for(const row of rows){
   const div=document.createElement('div');
   const prefix=(row.direction==='out'?'电脑':'对方')+' · ';
   if(row.msg_type!=='text'&&row.content.startsWith('/download/dl_')){
    const link=document.createElement('a');
    const url=new URL(row.content,location.origin);
    link.href=url.href;
    link.textContent='下载 '+(url.searchParams.get('name')||'文件');link.style.color='#9cf';
    div.append(prefix,link);
   }else{div.textContent=prefix+row.content.slice(0,2048);}
   log.prepend(div);
   if(log.childElementCount>300)log.lastElementChild.remove();
   last=row.id;
  }
  failures=0;
 }catch{
  if(++failures>=3){statusLine.textContent='已断开。请重新打开服务后刷新本页。';ws.close();return;}
 }
 setTimeout(poll,2000);
}
poll();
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

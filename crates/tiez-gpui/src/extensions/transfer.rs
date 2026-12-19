//! LAN file-transfer host. The phone page talks to the same paths the React
//! client expects for a simple session: `/`, `/poll`, `/send_text`, `/upload`,
//! and `/download/{token}`. Chunked upload and WebSocket stay on the Tauri host.

use std::collections::HashMap;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tiez_core::services::clipboard::ClipboardData;
use tiez_core::Core;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

const MAX_BODY: usize = 32 * 1024 * 1024;
const MAX_MESSAGES: usize = 300;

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

struct Server {
    stop: AtomicBool,
    port: AtomicU16,
    ip: Mutex<String>,
    display_ip: Mutex<String>,
    messages: Mutex<Vec<ChatMessage>>,
    downloads: Mutex<HashMap<String, String>>,
    handle: Mutex<Option<JoinHandle<()>>>,
    next_id: Mutex<u64>,
}

fn server() -> &'static Server {
    static SERVER: OnceLock<Server> = OnceLock::new();
    SERVER.get_or_init(|| Server {
        stop: AtomicBool::new(false),
        port: AtomicU16::new(0),
        ip: Mutex::new(String::new()),
        display_ip: Mutex::new(String::new()),
        messages: Mutex::new(Vec::new()),
        downloads: Mutex::new(HashMap::new()),
        handle: Mutex::new(None),
        next_id: Mutex::new(1),
    })
}

pub fn snapshot(core: &Core) -> Status {
    let state = server();
    let port = state.port.load(Ordering::SeqCst);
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
    let enabled = tiez_core::services::settings::get_settings(&core.db)
        .ok()
        .and_then(|map| map.get("file_server_enabled").cloned())
        .map(|v| v == "true")
        .unwrap_or(false);
    if !enabled {
        return snapshot(core);
    }
    let port = tiez_core::services::settings::get_settings(&core.db)
        .ok()
        .and_then(|map| map.get("file_server_port").cloned())
        .and_then(|v| v.parse().ok())
        .unwrap_or(12345);
    toggle(core, runtime, true, port)
}

pub fn toggle(core: &Core, runtime: &'static tokio::runtime::Runtime, enabled: bool, port: u16) -> Status {
    if enabled {
        if let Err(err) = start(core, runtime, port) {
            let mut status = snapshot(core);
            status.enabled = false;
            status.error = err;
            return status;
        }
    } else {
        stop(runtime);
        let _ = core.save_setting("file_server_enabled".into(), "false".into());
    }
    snapshot(core)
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

fn start(core: &Core, runtime: &'static tokio::runtime::Runtime, port: u16) -> Result<(), String> {
    let state = server();
    if state.port.load(Ordering::SeqCst) != 0 {
        return Ok(());
    }
    state.stop.store(false, Ordering::SeqCst);
    let core = core.clone();
    let (bound_port, listener) = runtime.block_on(bind_port(port))?;
    let ip = local_ips().into_iter().next().unwrap_or_else(|| "127.0.0.1".into());
    state.port.store(bound_port, Ordering::SeqCst);
    if let Ok(mut guard) = state.ip.lock() {
        *guard = ip;
    }
    let _ = core.save_setting("file_server_enabled".into(), "true".into());
    let _ = core.save_setting("file_server_port".into(), bound_port.to_string());
    let task = runtime.spawn(async move {
        loop {
            if server().stop.load(Ordering::SeqCst) {
                break;
            }
            let accepted = tokio::time::timeout(std::time::Duration::from_millis(400), listener.accept()).await;
            let Ok(Ok((stream, _))) = accepted else { continue };
            let core = core.clone();
            tokio::spawn(async move {
                if let Err(err) = handle_client(stream, core).await {
                    eprintln!("[file-transfer] {err}");
                }
            });
        }
    });
    if let Ok(mut guard) = state.handle.lock() {
        *guard = Some(task);
    }
    Ok(())
}

fn stop(runtime: &'static tokio::runtime::Runtime) {
    let state = server();
    state.stop.store(true, Ordering::SeqCst);
    state.port.store(0, Ordering::SeqCst);
    if let Ok(mut guard) = state.handle.lock() {
        if let Some(handle) = guard.take() {
            handle.abort();
        }
    }
    runtime.block_on(async {
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    });
}

async fn bind_port(start: u16) -> Result<(u16, TcpListener), String> {
    let start = if start == 0 { 12345 } else { start };
    for port in start..=start.saturating_add(20) {
        match TcpListener::bind(("0.0.0.0", port)).await {
            Ok(listener) => return Ok((port, listener)),
            Err(_) => continue,
        }
    }
    Err(format!("端口 {start} 起的 20 个端口都无法绑定")).into()
}

async fn handle_client(mut stream: TcpStream, core: Core) -> Result<(), String> {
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
    if path == "/ws" || path.starts_with("/upload_chunk") || path.starts_with("/upload-chunk") {
        write_response(
            &mut stream,
            501,
            "text/plain; charset=utf-8",
            "此 GPUI 主机尚未接入分片上传和 WebSocket，请使用页面上的整文件上传".as_bytes(),
        )
        .await?;
        return Ok(());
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
            receive_text(&core, &body)?;
            write_response(&mut stream, 200, "text/plain", b"Text received").await?;
        }
        ("POST", "/upload") => {
            let content_type = header_value(&head, "content-type").unwrap_or_default();
            receive_upload(&core, &content_type, &body)?;
            write_response(&mut stream, 200, "text/plain", b"Upload successful").await?;
        }
        ("GET", download) if download.starts_with("/download/") => {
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
        let n = stream.read(&mut tmp).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("连接已关闭".into());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > 64 * 1024 {
            return Err("请求头过大".into());
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut body = buf[header_end + 4..].to_vec();
    let len = header_value(&head, "content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if len > MAX_BODY {
        return Err("请求体超过 32MB".into());
    }
    while body.len() < len {
        let n = stream.read(&mut tmp).await.map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(len);
    Ok((head, body))
}

async fn write_response(stream: &mut TcpStream, status: u16, content_type: &str, body: &[u8]) -> Result<(), String> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        404 => "Not Found",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: *\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.map_err(|e| e.to_string())?;
    stream.write_all(body).await.map_err(|e| e.to_string())?;
    Ok(())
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
    let stored = target.to_string_lossy().to_string();
    let kind = kind_for_name(&safe_name);
    push_message("in", kind, stored.clone(), &sender_id, &sender_name, Some(stored.clone()));
    if core.settings.auto_copy_file.load(Ordering::Relaxed) {
        let data = if kind == "image" {
            if let Some(data_url) = inline_image(&target) {
                ClipboardData::Image { data_url }
            } else {
                ClipboardData::Files(vec![stored.clone()])
            }
        } else {
            ClipboardData::Files(vec![stored.clone()])
        };
        tiez_core::services::clipboard::process_new_entry(core, data, Some(sender_name.clone()), None);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let path = stored.clone();
            handle.spawn(async move {
                let _ = tiez_core::services::clipboard_ops::prepare_clipboard_payload(&path, "file", None, false).await;
            });
        }
    }
    if auto_open(core) {
        if let Some(parent) = target.parent() {
            let _ = std::process::Command::new("explorer").arg(parent).spawn();
        }
    }
    Ok(())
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

fn transfer_dir(core: &Core) -> PathBuf {
    let custom = tiez_core::services::settings::get_settings(&core.db)
        .ok()
        .and_then(|map| map.get("file_transfer_path").cloned())
        .unwrap_or_default();
    if !custom.trim().is_empty() {
        return PathBuf::from(custom.trim());
    }
    crate::extensions::emoji::data_dir(core).join("received")
}

fn auto_open(core: &Core) -> bool {
    tiez_core::services::settings::get_settings(&core.db)
        .ok()
        .and_then(|map| map.get("file_transfer_auto_open").cloned())
        .map(|v| v == "true")
        .unwrap_or(false)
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
    for line in head.lines() {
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
        handle.spawn(async move {
            let _ = tiez_core::services::clipboard_ops::set_plain_text_from_app(&text).await;
        });
    }
}

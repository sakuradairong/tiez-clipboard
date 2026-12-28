//! One supervised subscription. Reload and shutdown invalidate the old
//! generation, disconnect it, then (and only then) admit another connection.
use crate::{UiMsg, ops::OpReply, extensions::shutdown};
use rumqttc::{
    AsyncClient, Event, EventLoop, Incoming, MqttOptions, NetworkOptions, Outgoing, QoS,
    SubscribeReasonCode, Transport, tokio_rustls::rustls,
};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, OnceLock, Mutex, atomic::{AtomicBool, Ordering}};
use std::hash::BuildHasher;
use std::time::Duration;
use tiez_core::Core;
use tiez_core::error::{AppError, AppResult};
use tiez_core::infrastructure::repository::settings_repo::SettingsRepository;
use tokio::sync::watch;
use tokio::time::{sleep, timeout, Instant};

pub const FIELDS: [(&str, &str); 6] = [
    ("mqtt_server", "服务器主机名（不含协议）"), ("mqtt_port", "端口"),
    ("mqtt_protocol", "协议  wss://、mqtts://、ws:// 或 mqtt://"),
    ("mqtt_ws_path", "WebSocket 路径"), ("mqtt_topic", "订阅主题前缀（不填 /#）"),
    ("mqtt_client_id", "客户端 ID"),
];

#[derive(Clone)]
pub struct Draft {
    pub values: HashMap<String, String>,
    pub user: String,
    pub password: String,
    pub clear: bool,
    pub notify: bool,
}

#[derive(Clone)]
pub enum Command { Connect(Draft), Disable, Retry }

struct Config {
    host: String,
    port: u16,
    scheme: String,
    path: String,
    topic: String,
    client_id: String,
    user: String,
    password: String,
    notify: bool,
}

fn invalid(message: &str) -> AppError { AppError::Validation(message.into()) }
fn credentials() -> AppError { AppError::Encryption("无法读取或保存 MQTT 凭据，请重新填写或清除。".into()) }

impl Config {
    fn parse(values: &HashMap<String, String>, user: String, password: String, notify: bool) -> AppResult<Self> {
        let value = |k| values.get(k).map(|v| v.trim()).unwrap_or_default();
        let host = value("mqtt_server");
        let port = value("mqtt_port").parse::<u16>().ok().filter(|n| *n != 0)
            .ok_or_else(|| invalid("请设置有效的 MQTT 端口。"))?;
        let scheme = value("mqtt_protocol").trim_end_matches("://").to_ascii_lowercase();
        if !matches!(scheme.as_str(), "mqtt" | "mqtts" | "ws" | "wss") {
            return Err(invalid("不支持该 MQTT 协议。"));
        }
        if host.is_empty() || host.len() > 253 || !host.bytes().all(|c| c.is_ascii_alphanumeric() || b".-".contains(&c))
            || host.split('.').any(|s| s.is_empty() || s.len() > 63 || s.starts_with('-') || s.ends_with('-')) {
            return Err(invalid("请填写服务器域名或 IPv4 地址，不含协议、端口和路径。"));
        }
        if matches!(scheme.as_str(), "mqtt" | "ws") && (!user.is_empty() || !password.is_empty()) {
            return Err(invalid("明文连接不允许发送账户和密码。请改用 mqtts:// 或 wss://。"));
        }
        if user.len() > 512 || password.len() > 2048 || user.chars().any(char::is_control)
            || password.chars().any(char::is_control) || (!password.is_empty() && user.is_empty())
            || [&user, &password].iter().any(|s| s.starts_with("plain:") || s.starts_with("dpapi:")) {
            return Err(invalid("请检查 MQTT 用户名和密码的格式与长度。"));
        }
        let path = if value("mqtt_ws_path").is_empty() { "/mqtt" } else { value("mqtt_ws_path") };
        if !path.starts_with('/') || path.len() > 256 || path.contains("..")
            || !path.bytes().all(|c| c.is_ascii_alphanumeric() || b"/._~-".contains(&c)) {
            return Err(invalid("WebSocket 路径必须以 / 开头，且不能含参数或上级目录。"));
        }
        let topic = value("mqtt_topic").trim_end_matches('/');
        let client_id = value("mqtt_client_id");
        if topic.is_empty() || topic.len() > 512 || topic.contains(['#', '+']) || topic.chars().any(char::is_control)
            || client_id.is_empty() || client_id.len() > 128 || client_id.chars().any(char::is_control) {
            return Err(invalid("请输入具体主题和客户端 ID，主题不可含通配符。"));
        }
        Ok(Self { host: host.to_ascii_lowercase(), port, scheme, path: path.into(), topic: topic.into(),
            client_id: client_id.into(), user, password, notify })
    }

    fn load(core: &Core) -> AppResult<Option<Self>> {
        let repo = &core.db.settings_repo;
        if repo.get("mqtt_enabled")?.as_deref() != Some("true") { return Ok(None); }
        let mut keys = FIELDS.map(|(k, _)| k).to_vec();
        keys.extend(["mqtt_ssl", "mqtt_enabled", "mqtt_password", "mqtt_username", "mqtt_notification_enabled"]);
        let mut values = repo.connection_options(&keys).map_err(|_| credentials())?;
        if values.get("mqtt_enabled").is_none_or(|s| s != "true") { return Ok(None); }
        if values.get("mqtt_protocol").is_none_or(String::is_empty) {
            let secure = values.get("mqtt_ssl").map(|s| s == "true")
                .unwrap_or_else(|| values.get("mqtt_port").is_some_and(|s| matches!(s.as_str(), "443" | "8883")));
            values.insert("mqtt_protocol".into(), if secure { "mqtts://" } else { "mqtt://" }.into());
        }
        let user = values.remove("mqtt_username").unwrap_or_default();
        let password = values.remove("mqtt_password").unwrap_or_default();
        let notify = values.get("mqtt_notification_enabled").is_none_or(|s| s != "false");
        defaults(core, &mut values, false)?;
        Self::parse(&values, user, password, notify).map(Some)
    }

    fn options(&self) -> AppResult<MqttOptions> {
        let tls = || -> AppResult<_> {
            let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            // Same provider as the locked reqwest stack. Do not switch to
            // rumqttc's infallible native-root loader: a bad root can panic.
            #[expect(deprecated, reason = "rustls 0.23.49 deprecates ring for lack of PQ support; the offline dependency graph only supplies ring")]
            let provider = rustls::crypto::ring::default_provider();
            let config = rustls::ClientConfig::builder_with_provider(provider.into())
                .with_safe_default_protocol_versions().map_err(|_| invalid("无法初始化安全连接。"))?
                .with_root_certificates(roots).with_no_client_auth();
            Ok(rumqttc::TlsConfiguration::from(config))
        };
        let address = if matches!(self.scheme.as_str(), "ws" | "wss") {
            format!("{}://{}:{}{}", self.scheme, self.host, self.port, self.path)
        } else { self.host.clone() };
        let transport = match self.scheme.as_str() {
            "wss" => Transport::wss_with_config(tls()?),
            "mqtts" => Transport::tls_with_config(tls()?),
            "ws" => Transport::Ws,
            _ => Transport::Tcp,
        };
        let mut options = MqttOptions::new(self.client_id.clone(), address, self.port);
        options.set_transport(transport).set_clean_session(true)
            .set_keep_alive(Duration::from_secs(25)).set_max_packet_size(16384, 8192).set_inflight(8);
        if !self.user.is_empty() { options.set_credentials(&self.user, &self.password); }
        Ok(options)
    }
}

fn defaults(core: &Core, values: &mut HashMap<String, String>, create: bool) -> AppResult<()> {
    let missing = |k| values.get(k).is_none_or(|s| s.trim().is_empty());
    let (topic, id) = (missing("mqtt_topic"), missing("mqtt_client_id"));
    if !topic && !id { return Ok(()); }
    let mut suffix = core.db.settings_repo.get("app.anon_id")?.as_deref()
        .and_then(crate::extensions::normalize_device_id).unwrap_or_default();
    if suffix.is_empty() {
        if !create { return Err(invalid("请在设置中保存主题和客户端 ID。")); }
        let mut nonce = [0u8; 12];
        getrandom::getrandom(&mut nonce).map_err(|_| invalid("无法生成本机订阅标识。"))?;
        suffix = nonce.iter().map(|b| format!("{b:02x}")).collect();
    }
    if topic { values.insert("mqtt_topic".into(), format!("tiez/tiez_{suffix}")); }
    if id { values.insert("mqtt_client_id".into(), format!("tiez_pc_{suffix}")); }
    Ok(())
}

pub fn configure(core: &Core, action: Command) -> AppResult<String> {
    let repo = &core.db.settings_repo;
    match action {
        Command::Disable => {
            repo.set("mqtt_enabled", "false")?;
            reload();
            Ok("已关闭验证码同步，正在释放连接。".into())
        }
        Command::Retry => {
            if Config::load(core)?.is_none() { return Err(invalid("请先保存并启用 MQTT。")); }
            reload();
            Ok("正在重新连接…".into())
        }
        Command::Connect(mut draft) => {
            defaults(core, &mut draft.values, true)?;
            let mut user = draft.user;
            let mut password = draft.password;
            if draft.clear {
                user.clear();
                password.clear();
            } else if user.is_empty() && password.is_empty() {
                user = repo.protected("mqtt_username").map_err(|_| credentials())?.unwrap_or_default();
                password = repo.protected("mqtt_password").map_err(|_| credentials())?.unwrap_or_default();
                if !user.is_empty() || !password.is_empty() {
                    for key in ["mqtt_server", "mqtt_port", "mqtt_protocol", "mqtt_ws_path"] {
                        let previous = repo.get(key)?.unwrap_or_default();
                        if draft.values.get(key).is_none_or(|v| v.trim() != previous.trim()) {
                            return Err(invalid("更换服务器或连接方式时请重新填写或清除 MQTT 凭据。"));
                        }
                    }
                }
            }
            let config = Config::parse(&draft.values, user, password, draft.notify)?;
            let values = HashMap::from([
                ("mqtt_server".into(), config.host), ("mqtt_port".into(), config.port.to_string()),
                ("mqtt_protocol".into(), format!("{}://", config.scheme)), ("mqtt_ws_path".into(), config.path),
                ("mqtt_ssl".into(), matches!(config.scheme.as_str(), "mqtts" | "wss").to_string()),
                ("mqtt_client_id".into(), config.client_id), ("mqtt_topic".into(), config.topic),
                ("mqtt_username".into(), config.user), ("mqtt_password".into(), config.password),
                ("mqtt_notification_enabled".into(), config.notify.to_string()),
                ("mqtt_enabled".into(), "true".into()), ("mqtt_tls_insecure".into(), "false".into()),
            ]);
            repo.set_many(&values).map_err(|_| credentials())?;
            reload();
            Ok("已保存。连接与订阅状态见本页。".into())
        }
    }
}

struct Subscription {
    generation: u64,
    connected: Arc<AtomicBool>,
}

static CONTROL: OnceLock<watch::Sender<Subscription>> = OnceLock::new();
static STATUS: Mutex<String> = Mutex::new(String::new());
pub const STATUS_KEY: &str = "runtime.mqtt_status";

pub fn status() -> String {
    STATUS.lock().map(|s| s.clone()).unwrap_or_default()
}

pub fn reload() {
    if let Some(tx) = CONTROL.get() {
        tx.send_modify(|v| {
            v.connected.store(false, Ordering::Release);
            v.generation = v.generation.wrapping_add(1);
            v.connected = Arc::new(AtomicBool::new(true));
        });
    }
}

pub fn current(generation: u64) -> bool {
    !shutdown::requested() && CONTROL.get().is_some_and(|tx| tx.borrow().generation == generation)
}

struct Subscriber {
    core: Core,
    ui: smol::channel::Sender<UiMsg>,
    generation: u64,
    live: Option<LiveCode>,
    recent: VecDeque<(u64, Instant)>,
    fingerprints: std::collections::hash_map::RandomState,
}

struct LiveCode {
    id: i64,
    expiry: Instant,
    unused: Arc<AtomicBool>,
}

impl Drop for LiveCode {
    fn drop(&mut self) { self.unused.store(false, Ordering::Release); }
}

impl Subscriber {
    fn report(&self, text: impl Into<String>, notify: bool) {
        if !current(self.generation) { return; }
        let text = text.into();
        if let Ok(mut status) = STATUS.lock() { *status = text.clone(); }
        let _ = self.ui.try_send(UiMsg::Op(OpReply::Mqtt { generation: self.generation, text, notify }));
    }

    fn revoke(&mut self) {
        if let Some(code) = self.live.take() {
            let id = code.id;
            // The card might already have been consumed and the target be
            // undergoing its final check. Revoke before taking a session lock.
            drop(code);
            self.core.expire_code(id);
        }
    }

    fn expire(&mut self, all: bool) {
        let now = Instant::now();
        if self.live.as_ref().is_some_and(|code| all || code.expiry <= now) {
            self.revoke();
        }
        self.recent.retain(|(_, t)| !all && now.duration_since(*t) < Duration::from_secs(10));
    }

    fn receive(&mut self, payload: &[u8], notify: bool) {
        if !current(self.generation) { return; }
        self.expire(false);
        if self.recent.len() >= 5 { return; }
        let Some(code) = extract(payload) else { return; };
        let fingerprint = self.fingerprints.hash_one(&code);
        if self.recent.iter().any(|(prior, _)| *prior == fingerprint) || !current(self.generation) { return; }
        let Some(connected) = CONTROL.get().and_then(|tx| {
            let state = tx.borrow();
            (state.generation == self.generation).then(|| state.connected.clone())
        }) else { return; };
        let now = Instant::now();
        self.recent.push_back((fingerprint, now));
        self.revoke();
        let unused = Arc::new(AtomicBool::new(true));
        if let Ok(id) = self.core.receive_code(code, connected, unused.clone()) {
            self.live = Some(LiveCode { id, expiry: now + Duration::from_secs(300), unused });
            self.report("已订阅 · 最近收到一条验证码", notify);
        } else {
            self.report("已订阅 · 验证码未保存，请检查会话容量。", false);
        }
    }

    async fn connect(&mut self, config: &Config, changes: &mut watch::Receiver<Subscription>, failures: &mut u32) -> bool {
        let Ok(options) = config.options() else {
            self.report("安全连接初始化失败，请检查配置。", false);
            return true;
        };
        let (client, mut events) = AsyncClient::new(options, 8);
        let mut net = NetworkOptions::new();
        net.set_connection_timeout(8);
        events.set_network_options(net);
        self.report("正在连接…", false);
        let mut subscribed = false;
        let mut connected = false;
        let mut packet = None;
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut housekeeping = tokio::time::interval(Duration::from_secs(1));
        let prefix = format!("{}/", config.topic);
        loop {
            // An expiry tick must not cancel an in-flight TLS handshake or
            // partially flushed SUBSCRIBE. Keep polling the same future.
            let event = {
                let poll = events.poll();
                tokio::pin!(poll);
                loop {
                    tokio::select! {
                        biased;
                        _ = changes.changed() => break None,
                        _ = tokio::time::sleep_until(deadline), if !subscribed => return false,
                        _ = housekeeping.tick() => self.expire(false),
                        result = &mut poll => break Some(result),
                    }
                }
            };
            let Some(event) = event else {
                self.revoke();
                if connected { disconnect(&client, &mut events).await; }
                return true;
            };
            match event {
                Ok(Event::Incoming(Incoming::ConnAck(_))) if !connected => {
                    connected = true;
                    self.report("已连接，等待确认订阅…", false);
                    if client.try_subscribe(format!("{prefix}#"), QoS::AtLeastOnce).is_err() { return false; }
                }
                Ok(Event::Outgoing(Outgoing::Subscribe(id))) => packet = Some(id),
                Ok(Event::Incoming(Incoming::SubAck(ack))) => {
                    if packet != Some(ack.pkid) || !matches!(ack.return_codes.as_slice(),
                        [SubscribeReasonCode::Success(QoS::AtMostOnce | QoS::AtLeastOnce)]) {
                        self.report("订阅被拒绝，请检查主题和权限。", false);
                        disconnect(&client, &mut events).await;
                        return false;
                    }
                    subscribed = true;
                    *failures = 0;
                    self.report("已连接并订阅", false);
                }
                Ok(Event::Incoming(Incoming::Publish(message))) if subscribed && !message.retain
                    && (message.topic == config.topic || message.topic.starts_with(&prefix)) => {
                        self.receive(&message.payload, config.notify);
                    }
                Ok(Event::Incoming(Incoming::Disconnect)) | Err(_) => return false,
                _ => (),
            }
        }
    }

    async fn serve(&mut self, config: Config, changes: &mut watch::Receiver<Subscription>) {
        let mut failures = 0;
        while current(self.generation) {
            let stop = self.connect(&config, changes, &mut failures).await;
            self.revoke();
            if stop || !current(self.generation) { break; }
            let seconds = (5u64 << failures.min(4)).min(60);
            failures = failures.saturating_add(1);
            self.report(format!("连接或订阅中断，{seconds} 秒后重试。请检查地址、证书、账户和主题权限。"), false);
            for _ in 0..seconds {
                tokio::select! {
                    _ = changes.changed() => return,
                    _ = sleep(Duration::from_secs(1)) => self.expire(false),
                }
            }
        }
    }
}

async fn disconnect(client: &AsyncClient, events: &mut EventLoop) {
    if client.try_disconnect().is_ok() {
        let _ = timeout(Duration::from_millis(500), async {
            while let Ok(event) = events.poll().await {
                if matches!(event, Event::Outgoing(Outgoing::Disconnect)) { break; }
            }
        }).await;
    }
}

pub fn start(core: Core, runtime: &'static tokio::runtime::Runtime, ui: smol::channel::Sender<UiMsg>) {
    let (tx, mut changes) = watch::channel(Subscription {
        generation: 1, connected: Arc::new(AtomicBool::new(true)),
    });
    if CONTROL.set(tx).is_err() { return; }
    runtime.spawn(async move {
        let mut worker = Subscriber { core, ui, generation: 0, live: None, recent: VecDeque::new(),
            fingerprints: std::collections::hash_map::RandomState::new() };
        loop {
            worker.generation = changes.borrow_and_update().generation;
            if let Some(guard) = shutdown::try_enter(shutdown::WriteKind::Other) {
                let core = worker.core.clone();
                let config = tokio::task::spawn_blocking(move || Config::load(&core)).await;
                if current(worker.generation) {
                    match config {
                        Ok(Ok(Some(config))) => {
                            worker.serve(config, &mut changes).await;
                        }
                        Ok(Ok(None)) => worker.report("未启用", false),
                        Ok(Err(e)) => worker.report(e.to_string(), false),
                        Err(_) => worker.report("无法读取连接配置。", false),
                    }
                }
                worker.expire(true);
                drop(guard);
            }
            // A change consumed by the network loop still has a different
            // generation. Never sleep through a save or an exit recovery.
            let same = changes.borrow().generation == worker.generation;
            if same && changes.changed().await.is_err() { break; }
        }
    });
}

fn extract(payload: &[u8]) -> Option<String> {
    if payload.len() > 8192 { return None; }
    let raw = std::str::from_utf8(payload).ok()?.trim();
    if !raw.starts_with(['{', '[', '"']) { return message_code(raw); }
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    if let Some(text) = value.as_str() { return message_code(text.trim()); }
    // A transport status such as code=200 must not hide an OTP inside msg.
    // Disagreeing valid fields have no unambiguous value, so discard them.
    let mut result = None;
    for field in ["code", "otp", "verification_code", "msg", "content", "body", "text", "message"] {
        let candidate = match value.get(field) {
            Some(serde_json::Value::String(text)) => message_code(text.trim()),
            Some(serde_json::Value::Number(n)) => n.as_u64().and_then(|n| message_code(&n.to_string())),
            _ => None,
        };
        if let Some(code) = candidate {
            if result.as_ref().is_some_and(|seen| seen != &code) { return None; }
            result = Some(code);
        }
    }
    result
}

fn message_code(message: &str) -> Option<String> {
    let digits = |s: &str| (4..=8).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    if digits(message) { return Some(message.to_owned()); }
    let lower = message.to_ascii_lowercase();
    if !["验证码", "校验码", "动态码", "一次性密码", "驗證碼", "otp", "verification code", "one-time", "login code", "security code"]
        .iter().any(|marker| lower.contains(marker)) { return None; }
    let mut found = message.split(|c: char| !c.is_ascii_digit()).filter(|s| digits(s));
    let code = found.next()?;
    found.next().is_none().then(|| code.to_owned())
}

//! Fail-closed GPUI updates. Reuses Tauri's pinned public key and Minisign
//! encoding, never the Tauri artifact/endpoint. Release approval stays off
//! until maintainers confirm key ownership and accept the GPUI NSIS contract.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::sync::mpsc;
use crate::{UiMsg, extensions::shutdown};
use super::UiEvent;
use tiez_core::error::{AppError, AppResult};
#[cfg(windows)]
use tiez_core::services::installer::Package;
use tiez_core::infrastructure::repository::settings_repo::SettingsRepository;
use tokio::runtime::Runtime;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD, Engine};
use minisign_verify::{PublicKey, Signature};
use reqwest::{Client, redirect::Policy, Url};
use semver::Version;
use serde::Deserialize;

const METADATA_LIMIT: u64 = 256 * 1024;
const ARTIFACT_LIMIT: u64 = 256 * 1024 * 1024;
const TARGET: &str = if cfg!(target_arch = "x86_64") {
    "x86_64-pc-windows-msvc"
} else { "aarch64-pc-windows-msvc" };

#[derive(Clone, PartialEq, Eq)]
pub struct UpdateConfig {
    pub enabled: bool,
    pub automatic: bool,
    endpoint: Option<String>,
    releases: Option<String>,
}

#[derive(Clone)]
pub struct AvailableUpdate {
    pub version: String,
    pub notes: String,
    pub releases_url: String,
    pub install_blocked: Option<String>,
    artifact: Option<VerifiedManifest>,
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    #[serde(default)]
    notes: String,
    gpui: Option<SignedEnvelope>,
}

#[derive(Deserialize)]
struct SignedEnvelope {
    /// Base64 of exact JSON bytes. Version/product/target/URL/size and the
    /// artifact signature are all covered by this detached signature.
    manifest: String,
    signature: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifiedManifest {
    product: String,
    version: String,
    target: String,
    installer: String,
    url: String,
    size: u64,
    signature: String,
}

#[derive(Deserialize)]
struct ReleasePolicy {
    existing_tauri_key_ownership_confirmed: bool,
    gpui_nsis_contract_confirmed: bool,
}


pub const ENABLED: &str = "app.gpui_updater_enabled";
pub const AUTO: &str = "app.gpui_update_on_startup";
pub const ENDPOINT: &str = "app.gpui_update_endpoint";
pub const RELEASES: &str = "app.gpui_releases_url";
pub type Ui = smol::channel::Sender<UiMsg>;

fn invalid(msg: &str) -> AppError { AppError::Validation(msg.into()) }
fn network(_: reqwest::Error) -> AppError {
    AppError::Network("更新源不可达、响应中断或证书无效，请检查 HTTPS 地址及网络。".into())
}
fn io(_: std::io::Error) -> AppError {
    AppError::IO("安装包暂存失败，请检查可用空间、临时目录和文件占用。".into())
}
fn bad_signature() -> AppError {
    AppError::Encryption("更新签名、签名清单或公钥无效，禁止安装。".into())
}
fn cancelled() -> AppError { invalid("更新操作已取消。") }

fn install_policy() -> AppResult<()> {
    let policy: ReleasePolicy = serde_json::from_str(include_str!("../../update-policy.json"))
        .map_err(|_| invalid("更新策略不可用，禁止下载安装。"))?;
    if !policy.existing_tauri_key_ownership_confirmed || !policy.gpui_nsis_contract_confirmed {
        return Err(invalid("仅提供版本检查。签名公钥归属与 GPUI 安装器契约尚未全部确认，禁止下载安装。"));
    }
    Ok(())
}

pub fn policy_hint() -> &'static str {
    if install_policy().is_err() {
        "当前仅可检查版本。签名公钥归属和安装器契约须经维护者确认后才可下载安装。"
    } else { "仅可手动下载签名的 GPUI 安装包，安装前还需确认。" }
}

fn public_key() -> AppResult<PublicKey> {
    let encoded = include_str!("../../../../assets/update-public-key.txt").trim();
    PublicKey::decode(&decode_text(encoded)?).map_err(|_| bad_signature())
}

fn decode_text(encoded: &str) -> AppResult<String> {
    String::from_utf8(STANDARD.decode(encoded).map_err(|_| bad_signature())?).map_err(|_| bad_signature())
}

fn signature(encoded: &str) -> AppResult<Signature> {
    if encoded.len() > 16 * 1024 { return Err(bad_signature()); }
    Signature::decode(&decode_text(encoded)?).map_err(|_| bad_signature())
}

fn verified_manifest(envelope: &SignedEnvelope, version: &Version) -> AppResult<VerifiedManifest> {
    let bytes = STANDARD.decode(&envelope.manifest).map_err(|_| bad_signature())?;
    public_key()?.verify(&bytes, &signature(&envelope.signature)?, false).map_err(|_| bad_signature())?;
    let manifest: VerifiedManifest = serde_json::from_slice(&bytes).map_err(|_| bad_signature())?;
    if manifest.product != "tiez-gpui" || manifest.target != TARGET
        || manifest.installer != "gpui-nsis-v1" || !Version::parse(&manifest.version).is_ok_and(|v| v == *version)
    {
        return Err(invalid("签名清单不匹配本 GPUI 产品、版本、架构或安装器协议。"));
    }
    checked_url(&manifest.url)?;
    if manifest.size == 0 || manifest.size > ARTIFACT_LIMIT {
        return Err(invalid("签名包大小不在允许范围内。"));
    }
    public_key()?.verify_stream(&signature(&manifest.signature)?).map_err(|_| bad_signature())?;
    Ok(manifest)
}

fn client(seconds: u64, download: bool) -> AppResult<Client> {
    // Metadata stays on the explicitly selected endpoint. A signed artifact
    // may be served by a CDN, but never downgrade to HTTP or forward credentials.
    let redirects = if download {
        Policy::custom(|attempt| {
            let url = attempt.url();
            if attempt.previous().len() > 3 || url.scheme() != "https"
                || !url.username().is_empty() || url.password().is_some() {
                attempt.stop()
            } else { attempt.follow() }
        })
    } else { Policy::none() };
    Client::builder().timeout(Duration::from_secs(seconds)).connect_timeout(Duration::from_secs(8))
        .https_only(true).referer(false).redirect(redirects)
        .user_agent(concat!("TieZ-GPUI/", env!("CARGO_PKG_VERSION"))).build().map_err(network)
}

fn checked_url(value: &str) -> AppResult<Url> {
    let rejected = || invalid("请使用不含账号、密码、参数或片段的完整 HTTPS 地址。");
    if value.len() > 2048 || value.contains(['\\', '?', '#', '@'])
        || value.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err(rejected());
    }
    let url = Url::parse(value).map_err(|_| rejected())?;
    if url.scheme() != "https" || url.host_str().is_none() || !url.username().is_empty()
        || url.password().is_some() || url.port() == Some(0) { return Err(rejected()); }
    Ok(url)
}

pub fn https_url(value: &str) -> Result<Url, String> {
    checked_url(value).map_err(|e| e.to_string())
}

#[derive(Clone)]
pub enum Change {
    Disable,
    Save { endpoint: String, releases: String, automatic: bool },
}

pub fn configure(core: &tiez_core::Core, change: Change) -> AppResult<String> {
    let mut settings = HashMap::new();
    let result = match change {
        Change::Disable => {
            settings.insert(ENABLED.into(), "false".into());
            settings.insert(AUTO.into(), "false".into());
            "已关闭检查并取消未完成的更新。"
        }
        Change::Save { endpoint, releases, automatic } => {
            let endpoint = checked_url(endpoint.trim())?;
            let releases = checked_url(releases.trim())?;
            settings.insert(ENDPOINT.into(), endpoint.to_string());
            settings.insert(RELEASES.into(), releases.to_string());
            settings.insert(ENABLED.into(), "true".into());
            settings.insert(AUTO.into(), automatic.to_string());
            "已保存检查设置。可从「桌面与更新」手动检查。"
        }
    };
    core.db.settings_repo.set_many(&settings)?;
    Ok(result.into())
}

impl std::fmt::Debug for UpdateConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("UpdateConfig") }
}

impl UpdateConfig {
    pub fn from_settings(settings: &HashMap<String, String>) -> Self {
        Self {
            enabled: settings.get(ENABLED).is_some_and(|s| s == "true"),
            automatic: settings.get(AUTO).is_some_and(|s| s == "true"),
            endpoint: settings.get(ENDPOINT).cloned(),
            releases: settings.get(RELEASES).cloned(),
        }
    }

    pub fn current_for_install(&self, core: &tiez_core::Core) -> bool {
        self.enabled && install_policy().is_ok()
            && core.db.settings_repo.connection_options(&[ENABLED, AUTO, ENDPOINT, RELEASES])
                .is_ok_and(|s| &Self::from_settings(&s) == self)
    }

    pub fn description(&self) -> String {
        if !self.enabled { return "更新检查已关闭。可在「设置 → 关于与快捷键」配置 GPUI 更新源。".into(); }
        match self.endpoint.as_deref().and_then(|s| checked_url(s).ok()) {
            Some(endpoint) => format!("检查来源 {} · {}", endpoint.origin().ascii_serialization(),
                if self.automatic { "启动后检查一次" } else { "手动检查" }),
            None => "请在「设置 → 关于与快捷键」配置有效的 GPUI 更新源。".into(),
        }
    }

    async fn check(&self) -> AppResult<Option<AvailableUpdate>> {
        if !self.enabled { return Err(invalid("更新检查未启用。")); }
        let endpoint = checked_url(self.endpoint.as_deref().unwrap_or_default())?;
        let releases = checked_url(self.releases.as_deref().unwrap_or_default())?;
        let mut response = client(12, false)?.get(endpoint).header("Cache-Control", "no-cache")
            .send().await.map_err(network)?;
        if response.status() == reqwest::StatusCode::NO_CONTENT { return Ok(None); }
        if response.status() != reqwest::StatusCode::OK {
            return Err(AppError::Network("更新源未返回版本信息，请检查地址或重定向。".into()));
        }
        let large = || invalid("更新元数据超过 256 KiB。");
        if response.content_length().is_some_and(|n| n > METADATA_LIMIT) { return Err(large()); }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            if (bytes.len() + chunk.len()) as u64 > METADATA_LIMIT { return Err(large()); }
            bytes.extend_from_slice(&chunk);
        }
        let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|_| invalid("更新元数据格式无效。"))?;
        let raw = manifest.version.strip_prefix('v').unwrap_or(&manifest.version);
        if raw.len() > 80 { return Err(invalid("版本号过长。")); }
        let version = Version::parse(raw).map_err(|_| invalid("更新源的版本号无效。"))?;
        let current = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|_| invalid("本机版本号无效。"))?;
        if !version.cmp_precedence(&current).is_gt() || (!version.pre.is_empty() && current.pre.is_empty()) {
            return Ok(None);
        }
        let artifact = manifest.gpui.as_ref().ok_or_else(|| invalid("没有签名的 GPUI 安装包，禁止安装。"))
            .and_then(|envelope| verified_manifest(envelope, &version))
            .and_then(|verified| install_policy().map(|()| verified));
        let (artifact, install_blocked) = match artifact {
            Ok(artifact) => (Some(artifact), None),
            Err(reason) => (None, Some(reason.to_string())),
        };
        // Unsigned notes are plain text and must not masquerade as UI controls.
        let notes = manifest.notes.chars().filter(|&c| (c == '\n' || !c.is_control())
            && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).take(4000).collect();
        Ok(Some(AvailableUpdate {
            version: version.to_string(), notes, releases_url: releases.to_string(), artifact, install_blocked,
        }))
    }
}

// Cancellation interrupts DNS/connect and stalled reads too. Blocking file
// work is run on a blocking worker, never on a Tokio network thread or GPUI.
async fn interruptible<T>(stop: &AtomicBool, work: impl std::future::Future<Output = AppResult<T>>) -> AppResult<T> {
    tokio::select! {
        biased;
        _ = async {
            while !stop.load(Ordering::SeqCst) && !shutdown::requested() {
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
        } => Err(cancelled()),
        result = work => result,
    }
}

pub fn start_check(runtime: &'static Runtime, ui: Ui, config: UpdateConfig, epoch: u64, stop: Arc<AtomicBool>) -> bool {
    let Some(guard) = shutdown::try_enter(shutdown::WriteKind::Other) else { return false; };
    runtime.spawn_blocking(move || {
        let _guard = guard;
        let result = runtime.block_on(interruptible(&stop, config.check())).map_err(|e| e.to_string());
        let _ = ui.try_send(UiMsg::Desktop(UiEvent::UpdateChecked { epoch, result }));
    });
    true
}

#[cfg(windows)]
struct VerifiedPackage {
    file: Package,
    manifest: VerifiedManifest,
}

#[cfg(not(windows))]
struct VerifiedPackage;

impl AvailableUpdate {
    async fn download(&self, stop: &AtomicBool, mut progress: impl FnMut(u64, u64)) -> AppResult<VerifiedPackage> {
        #[cfg(not(windows))]
        {
            let _ = (stop, &mut progress);
            return Err(invalid("macOS 仅支持查看更新与打开发布页，不下载或安装 Windows 安装包。"));
        }
        #[cfg(windows)]
        {
        install_policy()?;
        let manifest = self.artifact.as_ref().ok_or_else(bad_signature)?.clone();
        let mut response = client(120, true)?.get(checked_url(&manifest.url)?).send().await.map_err(network)?;
        if response.status() != reqwest::StatusCode::OK
            || response.content_length().is_some_and(|n| n != manifest.size) {
            return Err(invalid("下载失败或长度与签名清单不符。"));
        }
        let mut file = Package::create().map_err(io)?;
        let mut total = 0;
        let mut last = Instant::now();
        progress(0, manifest.size);
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            if stop.load(Ordering::SeqCst) { return Err(cancelled()); }
            total += chunk.len() as u64;
            if total > manifest.size { return Err(invalid("下载超过签名清单长度。")); }
            file.append(&chunk).map_err(io)?;
            if last.elapsed() >= Duration::from_millis(120) {
                progress(total, manifest.size);
                last = Instant::now();
            }
        }
        if total != manifest.size { return Err(invalid("下载不完整。")); }
        progress(total, total);
        let mut staged = VerifiedPackage { file, manifest };
        staged.verify(|| stop.load(Ordering::SeqCst))?;
        staged.file.seal().map_err(io)?;
        staged.verify(|| stop.load(Ordering::SeqCst))?;
        Ok(staged)
        }
    }
}

#[cfg(windows)]
impl VerifiedPackage {
    fn verify(&self, interrupted: impl Fn() -> bool) -> AppResult<()> {
        install_policy()?;
        let mut file = self.file.source().map_err(io)?;
        if file.metadata().map_err(io)?.len() != self.manifest.size {
            return Err(invalid("暂存产物长度不匹配。"));
        }
        file.seek(SeekFrom::Start(0)).map_err(io)?;
        let key = public_key()?;
        let signature = signature(&self.manifest.signature)?;
        let mut verifier = key.verify_stream(&signature).map_err(|_| bad_signature())?;
        let mut buffer = [0; 64 * 1024];
        loop {
            if interrupted() { return Err(cancelled()); }
            let count = file.read(&mut buffer).map_err(io)?;
            if count == 0 { break; }
            verifier.update(&buffer[..count]);
        }
        verifier.finalize().map_err(|_| bad_signature())
    }

    // This method is unreachable until the matching Core drain reply, and
    // keeps the verified deny-write/deny-delete handle through CreateProcess.
    fn launch(self, data_dir: String, attempt: u64, deadline: Instant) -> AppResult<()> {
        install_policy()?;
        let path = self.file.launch_path().map_err(io)?;
        let data_dir = std::path::absolute(&data_dir).map_err(|_| invalid("更新数据路径无效。"))?;
        let data_dir = data_dir.to_str().filter(|s| !s.contains('"') && !s.chars().any(char::is_control))
            .ok_or_else(|| invalid("数据路径无法安全传递给安装器。"))?;
        let arguments = format!("/UPDATE /PARENT_PID={} /ARGS {} {}", std::process::id(),
            super::autostart::quote("--data-dir"), super::autostart::quote(data_dir));
        let command_units = super::autostart::quote(&path.to_string_lossy()).encode_utf16().count()
            + 1 + arguments.encode_utf16().count();
        if command_units > 1000 {
            return Err(invalid("更新交接路径过长，超过 NSIS 安全长度。请保留原数据路径并手动安装。"));
        }
        if !shutdown::is_current(attempt) || Instant::now() >= deadline { return Err(cancelled()); }
        std::process::Command::new(&path)
            .current_dir(path.parent().ok_or_else(|| invalid("安装包目录无效。"))?)
            .raw_arg(arguments).spawn()
            .map_err(|_| AppError::IO("启动 GPUI 安装器失败，应用继续运行。".into()))?;
        // The installer now owns the file. See GPUI-UPGRADE for retention.
        self.file.retain_after_launch();
        Ok(())
    }
}

#[cfg(not(windows))]
impl VerifiedPackage {
    fn verify(&self, _interrupted: impl Fn() -> bool) -> AppResult<()> {
        Err(invalid("macOS 不安装 Windows 更新包。"))
    }
    fn launch(self, _data_dir: String, _attempt: u64, _deadline: Instant) -> AppResult<()> {
        Err(invalid("macOS 不启动 NSIS 安装器。"))
    }
}

// GPUI only receives a ticket. Replacing a configuration, closing the
// application or dropping a stale UI reply cannot perform disk I/O on GPUI.
enum Handoff {
    Prepare { attempt: u64, deadline: Instant },
    Launch { attempt: u64, data_dir: String },
}

pub struct StagedUpdate(mpsc::Sender<Handoff>);

impl StagedUpdate {
    pub fn prepare(&self, attempt: u64, deadline: Instant) -> bool {
        self.0.send(Handoff::Prepare { attempt, deadline }).is_ok()
    }

    pub fn launch(self, attempt: u64, data_dir: String) -> bool {
        self.0.send(Handoff::Launch { attempt, data_dir }).is_ok()
    }
}

pub fn start_download(
    runtime: &'static Runtime, ui: Ui, update: AvailableUpdate, epoch: u64, stop: Arc<AtomicBool>,
) -> bool {
    let Some(guard) = shutdown::try_enter(shutdown::WriteKind::Other) else { return false; };
    runtime.spawn_blocking(move || {
        let guard = guard;
        let result = runtime.block_on(interruptible(&stop, update.download(&stop, |received, total| {
            let _ = ui.try_send(UiMsg::Desktop(UiEvent::UpdateProgress { epoch, received, total }));
        })));
        let verified = match result {
            Ok(package) => package,
            Err(e) => {
                let _ = ui.try_send(UiMsg::Desktop(UiEvent::UpdateStaged { epoch, result: Err(e.to_string()) }));
                return;
            }
        };
        let (tx, rx) = mpsc::channel();
        if ui.try_send(UiMsg::Desktop(UiEvent::UpdateStaged { epoch, result: Ok(StagedUpdate(tx)) })).is_err() {
            return;
        }
        // Retain the extension slot until disposal or an explicit install
        // confirmation. A check result can still be queued when exit starts.
        let expires = Instant::now() + Duration::from_secs(15 * 60);
        let (attempt, deadline) = loop {
            if stop.load(Ordering::SeqCst) { return; }
            if Instant::now() >= expires {
                drop(rx);
                let _ = ui.try_send(UiMsg::Desktop(UiEvent::UpdateExpired { epoch }));
                return;
            }
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(Handoff::Prepare { attempt, deadline }) => break (attempt, deadline),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                _ => return,
            }
        };
        let finish = |result: AppResult<()>| {
            let result = result.map_err(|e| e.to_string());
            let _ = ui.try_send(UiMsg::Desktop(UiEvent::InstallerLaunched { attempt, result }));
        };
        let stale = || stop.load(Ordering::SeqCst) || !shutdown::is_current(attempt) || Instant::now() >= deadline;
        if let Err(error) = verified.verify(stale) {
            finish(Err(error));
            return;
        }
        // No pending write remains. A read lease alone is parked while Core
        // drains. Never launch on timeout, config change or an old attempt.
        drop(guard);
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Handoff::Launch { attempt: current, data_dir }) if current == attempt && !stale() => {
                finish(verified.launch(data_dir, attempt, deadline));
            }
            _ => finish(Err(cancelled())),
        }
    });
    true
}

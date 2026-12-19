//! Fail-closed GPUI updates. Reuses Tauri's pinned public key and Minisign
//! encoding, never the Tauri artifact/endpoint. Release approval stays off
//! until maintainers confirm key ownership and accept the GPUI NSIS contract.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine};
use minisign_verify::{PublicKey, Signature};
use reqwest::{blocking::Client, redirect::Policy, Url};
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
    endpoint: Option<String>,
    releases: Option<String>,
}

#[derive(Clone, Debug)]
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

#[derive(Clone, Debug, Deserialize)]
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

fn install_policy() -> Result<(), String> {
    let policy: ReleasePolicy = serde_json::from_str(include_str!("../../update-policy.json"))
        .map_err(|e| e.to_string())?;
    if !policy.existing_tauri_key_ownership_confirmed {
        return Err("阶段 4 尚未确认仓库现有签名公钥的归属，禁止下载安装".into());
    }
    if !policy.gpui_nsis_contract_confirmed {
        return Err("独立 GPUI 安装器与重启契约尚未完成发布验收，禁止下载安装".into());
    }
    Ok(())
}

fn public_key() -> Result<PublicKey, String> {
    // One existing pin only. Neither settings nor the server may replace it.
    let encoded = include_str!("../../../../assets/update-public-key.txt").trim();
    PublicKey::decode(&decode_text(encoded)?).map_err(|e| e.to_string())
}

fn decode_text(encoded: &str) -> Result<String, String> {
    String::from_utf8(STANDARD.decode(encoded).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

fn signature(encoded: &str) -> Result<Signature, String> {
    Signature::decode(&decode_text(encoded)?).map_err(|e| e.to_string())
}

fn verified_manifest(envelope: &SignedEnvelope, version: &Version) -> Result<VerifiedManifest, String> {
    let bytes = STANDARD.decode(&envelope.manifest).map_err(|e| e.to_string())?;
    let key = public_key()?;
    key.verify(&bytes, &signature(&envelope.signature)?, false).map_err(|e| format!("GPUI 元数据签名无效: {e}"))?;
    let manifest: VerifiedManifest = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if manifest.product != "tiez-gpui" || manifest.target != TARGET
        || manifest.installer != "gpui-nsis-v1"
        || Version::parse(&manifest.version).map_err(|e| e.to_string())? != *version
    {
        return Err("签名元数据不匹配本 GPUI 产品、版本、架构或安装器协议".into());
    }
    https_url(&manifest.url)?;
    if manifest.size == 0 || manifest.size > ARTIFACT_LIMIT {
        return Err("签名包大小不在允许范围内".into());
    }
    signature(&manifest.signature)?;
    Ok(manifest)
}

fn client(timeout: u64) -> Result<Client, String> {
    Client::builder().timeout(Duration::from_secs(timeout)).https_only(true)
        .redirect(Policy::limited(3))
        .user_agent(concat!("TieZ-GPUI/", env!("CARGO_PKG_VERSION")))
        .build().map_err(|e| e.to_string())
}

impl UpdateConfig {
    pub fn from_settings(settings: &HashMap<String, String>) -> Self {
        Self {
            enabled: settings.get("app.gpui_updater_enabled").is_some_and(|s| s == "true"),
            endpoint: settings.get("app.gpui_update_endpoint").cloned(),
            releases: settings.get("app.gpui_releases_url").cloned(),
        }
    }

    pub fn check(&self) -> Result<Option<AvailableUpdate>, String> {
        if !self.enabled {
            return Err("更新服务未启用；需由维护者配置本 GPUI 发行版的更新源".into());
        }
        let endpoint = https_url(self.endpoint.as_deref().unwrap_or_default())?;
        let releases = https_url(self.releases.as_deref().unwrap_or_default())?;
        let response = client(10)?.get(endpoint).header("Cache-Control", "no-cache")
            .send().and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?;
        if response.status() == reqwest::StatusCode::NO_CONTENT { return Ok(None); }
        if response.content_length().is_some_and(|n| n > METADATA_LIMIT) {
            return Err("更新元数据过大".into());
        }
        let mut bytes = Vec::new();
        response.take(METADATA_LIMIT + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        if bytes.len() as u64 > METADATA_LIMIT { return Err("更新元数据过大".into()); }
        let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let version = Version::parse(manifest.version.trim_start_matches('v')).map_err(|e| e.to_string())?;
        let current = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|e| e.to_string())?;
        if version <= current || (!version.pre.is_empty() && current.pre.is_empty()) { return Ok(None); }
        let artifact = manifest.gpui.as_ref().ok_or_else(|| "没有经过签名且匹配本程序的 GPUI 产物，禁止安装".to_string())
            .and_then(|envelope| verified_manifest(envelope, &version));
        let (artifact, install_blocked) = match artifact {
            Ok(artifact) => match install_policy() {
                Ok(()) => (Some(artifact), None),
                Err(reason) => (None, Some(reason)),
            },
            Err(reason) => (None, Some(reason)),
        };
        Ok(Some(AvailableUpdate {
            version: version.to_string(), notes: manifest.notes.chars().take(4000).collect(),
            releases_url: releases.to_string(), artifact, install_blocked,
        }))
    }
}

/// Only constructed after the signed GPUI contract and pinned signatures
/// pass. The open Windows handle denies writes/deletion until process launch.
pub struct StagedUpdate {
    file: File,
    directory: tempfile::TempDir,
    manifest: VerifiedManifest,
}

impl AvailableUpdate {
    pub fn download(&self, cancelled: Arc<AtomicBool>, mut progress: impl FnMut(u64, u64)) -> Result<StagedUpdate, String> {
        install_policy()?;
        let manifest = self.artifact.as_ref().ok_or_else(|| "没有可安装的签名 GPUI 产物".to_string())?.clone();
        let mut response = client(60)?.get(https_url(&manifest.url)?)
            .send().and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?;
        if response.content_length().is_some_and(|n| n != manifest.size) { return Err("下载长度与签名清单不符".into()); }
        let directory = tempfile::Builder::new().prefix("tiez-gpui-update-").tempdir().map_err(|e| e.to_string())?;
        let path = directory.path().join("tiez-gpui-setup.exe");
        let mut output = OpenOptions::new().write(true).create_new(true).open(&path).map_err(|e| e.to_string())?;
        let mut buffer = [0; 64 * 1024];
        let mut total = 0;
        loop {
            if cancelled.load(Ordering::SeqCst) { return Err("更新下载已取消".into()); }
            let count = response.read(&mut buffer).map_err(|e| e.to_string())?;
            if count == 0 { break; }
            total += count as u64;
            if total > manifest.size { return Err("下载超过签名清单长度".into()); }
            output.write_all(&buffer[..count]).map_err(|e| e.to_string())?;
            if total % (1024 * 1024) < count as u64 { progress(total, manifest.size); }
        }
        if total != manifest.size { return Err("下载不完整".into()); }
        output.sync_all().map_err(|e| e.to_string())?;
        drop(output);
        // FILE_SHARE_READ only: prevent payload replacement between verification and launch.
        let file = OpenOptions::new().read(true).share_mode(1).open(path).map_err(|e| e.to_string())?;
        let mut staged = StagedUpdate { directory, file, manifest };
        staged.verify()?;
        if cancelled.load(Ordering::SeqCst) { return Err("更新下载已取消".into()); }
        progress(total, total);
        Ok(staged)
    }
}

impl StagedUpdate {
    fn verify(&mut self) -> Result<(), String> {
        install_policy()?;
        if self.file.metadata().map_err(|e| e.to_string())?.len() != self.manifest.size {
            return Err("暂存产物长度不匹配".into());
        }
        self.file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        let key = public_key()?;
        let signature = signature(&self.manifest.signature)?;
        let mut verifier = key.verify_stream(&signature).map_err(|e| e.to_string())?;
        let mut buffer = [0; 64 * 1024];
        loop {
            let count = self.file.read(&mut buffer).map_err(|e| e.to_string())?;
            if count == 0 { break; }
            verifier.update(&buffer[..count]);
        }
        verifier.finalize().map_err(|e| format!("安装包签名校验失败: {e}"))
    }

    /// Called only after a separate explicit install/restart confirmation
    /// and a successful bounded background-write barrier. The independent NSIS
    /// package implements /UPDATE /PARENT_PID /ARGS; release acceptance stays off.
    pub fn launch(mut self, data_dir: String) -> Result<(), String> {
        self.verify()?;
        let data_dir = std::path::absolute(&data_dir).map_err(|e| format!("更新数据路径无效: {e}"))?;
        let data_dir = data_dir.to_str().ok_or_else(|| "更新数据路径无法表示为 UTF-8".to_string())?;
        let path = self.directory.path().join("tiez-gpui-setup.exe");
        let arguments = format!("/UPDATE /PARENT_PID={} /ARGS {} {}", std::process::id(), super::autostart::quote("--data-dir"), super::autostart::quote(data_dir));
        // Standard Unicode NSIS has NSIS_MAX_STRLEN=1024. GetParameters
        // reads the full command line before stripping argv[0]; reject long
        // handoffs instead of allowing a silently truncated data directory.
        let command_units = super::autostart::quote(&path.to_string_lossy()).encode_utf16().count()
            + 1 + arguments.encode_utf16().count();
        if command_units > 1000 { return Err("更新交接路径过长，超过 NSIS 安全长度；请手动安装并保留原数据路径".into()); }
        std::process::Command::new(path)
            .current_dir(self.directory.path())
            .raw_arg(arguments)
            .spawn().map_err(|e| format!("启动 GPUI 安装器失败（应用继续运行）: {e}"))?;
        // A running installer owns this file. Retain its private directory;
        // manual cleanup after all installer processes exit is documented in
        // docs/GPUI-UPGRADE.md. No delayed-delete/system cleanup is registered.
        let _ = self.directory.keep();
        Ok(())
    }
}

pub fn https_url(value: &str) -> Result<Url, String> {
    let url = Url::parse(value).map_err(|_| "请配置有效的 HTTPS 更新地址".to_string())?;
    if url.scheme() != "https" || url.host_str().is_none() || !url.username().is_empty()
        || url.password().is_some() || value.contains('\0')
    { return Err("更新地址必须是无用户名和密码的 HTTPS 地址".into()); }
    Ok(url)
}

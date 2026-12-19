//! Opt-in manual update discovery. Metadata is informational; we never
//! execute an unsigned payload or reuse the inherited Tauri signing key.

use std::collections::HashMap;
use std::io::Read;
use std::time::Duration;

use reqwest::{blocking::Client, redirect::Policy, Url};
use semver::Version;
use serde::Deserialize;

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
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    #[serde(default)]
    notes: String,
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
        let client = Client::builder()
            .timeout(Duration::from_secs(10))
            .https_only(true)
            .redirect(Policy::limited(3))
            .user_agent(concat!("TieZ-GPUI/", env!("CARGO_PKG_VERSION")))
            .build().map_err(|e| e.to_string())?;
        let response = client.get(endpoint)
            .header("Cache-Control", "no-cache")
            .send().and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?;
        if response.status() == reqwest::StatusCode::NO_CONTENT {
            return Ok(None);
        }
        const LIMIT: u64 = 256 * 1024;
        if response.content_length().is_some_and(|n| n > LIMIT) {
            return Err("更新元数据过大".into());
        }
        let mut bytes = Vec::new();
        response.take(LIMIT + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        if bytes.len() as u64 > LIMIT {
            return Err("更新元数据过大".into());
        }
        let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let version = Version::parse(manifest.version.trim_start_matches('v')).map_err(|e| e.to_string())?;
        let current = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|e| e.to_string())?;
        if version <= current || (!version.pre.is_empty() && current.pre.is_empty()) {
            return Ok(None);
        }
        Ok(Some(AvailableUpdate {
            version: version.to_string(),
            notes: manifest.notes.chars().take(4000).collect(),
            releases_url: releases.to_string(),
        }))
    }
}

pub fn https_url(value: &str) -> Result<Url, String> {
    let url = Url::parse(value).map_err(|_| "请配置有效的 HTTPS 更新地址".to_string())?;
    if url.scheme() != "https" || url.host_str().is_none() || !url.username().is_empty()
        || url.password().is_some() || value.contains('\0')
    {
        return Err("更新地址必须是无用户名和密码的 HTTPS 地址".into());
    }
    Ok(url)
}

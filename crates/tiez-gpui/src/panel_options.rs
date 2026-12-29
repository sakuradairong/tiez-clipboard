//! Display and input preferences shared by the header and the list.
use std::collections::HashMap;
use std::sync::{OnceLock, mpsc};

pub(crate) const ASK_APPS: [(&str, &str, &str); 6] = [
    ("text", "app.gpui_ask_text", "纯文本"),
    ("code", "app.gpui_ask_code", "代码"),
    ("rich_text", "app.gpui_ask_rich_text", "富文本"),
    ("image", "app.gpui_ask_image", "图片"),
    ("file", "app.gpui_ask_file", "普通文件"),
    ("video", "app.gpui_ask_video", "视频"),
];

pub(crate) fn can_choose(entry: &tiez_core::database::ClipboardEntry) -> bool {
    ASK_APPS.iter().any(|(kind, _, _)| *kind == entry.content_type)
        && !tiez_core::database::has_sensitive_tag(&entry.tags)
        && !entry.is_code_placeholder()
        && !(entry.content_type == "text" && entry.content.trim_start().get(..7)
            .is_some_and(|s| s.eq_ignore_ascii_case("mailto:")))
}

pub(crate) struct Options {
    pub search: bool,
    pub temporary_search: bool,
    pub to_top: bool,
    pub tags: bool,
    pub quick: String,
    pub volume: f32,
    pub arrows: bool,
    pub border: bool,
    pub mask: Mask,
    ask: Vec<&'static str>,
}

impl Default for Options {
    fn default() -> Self {
        Self { search: true, temporary_search: false, to_top: true, tags: true,
            quick: String::new(), volume: 1.0, arrows: true, border: true, mask: Mask::default(), ask: Vec::new() }
    }
}

impl Options {
    pub fn apply(&mut self, map: &HashMap<String, String>) {
        let enabled = |k| map.get(k).is_none_or(|v| v != "false");
        self.search = enabled("app.show_search_box");
        self.to_top = enabled("app.show_scroll_top_button");
        self.border = enabled("app.show_app_border");
        self.mask = Mask::from_settings(map);
        self.tags = enabled("app.tag_manager_enabled");
        // The old switch controlled system-wide arrow interception. This
        // preference only applies inside the active panel.
        self.arrows = enabled("app.gpui_list_arrows");
        self.quick = map.get("app.quick_paste_modifier").cloned().unwrap_or_default();
        self.ask = ASK_APPS.into_iter().filter_map(|(kind, key, _)|
            map.get(key).is_some_and(|v| v == "true").then_some(kind)).collect();
        self.volume = map.get("app.sound_volume").and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite()).unwrap_or(1.).clamp(0., 1.);
    }

    pub fn choose_app(&self, entry: &tiez_core::database::ClipboardEntry) -> bool {
        self.ask.contains(&entry.content_type.as_str()) && can_choose(entry)
    }

    pub fn matches(&self, modifiers: gpui::Modifiers) -> bool {
        modifiers.number_of_modifiers() == 1 && match self.quick.as_str() {
            "ctrl" => modifiers.control,
            "alt" => modifiers.alt,
            "shift" => modifiers.shift,
            "win" => modifiers.platform,
            _ => false,
        }
    }
}

pub const PREFIX: &str = "app.sensitive_mask_prefix_visible";
pub const SUFFIX: &str = "app.sensitive_mask_suffix_visible";
pub const DOMAIN: &str = "app.sensitive_mask_email_domain";

pub struct Mask {
    prefix: usize,
    suffix: usize,
    domain: bool,
}

impl Default for Mask {
    fn default() -> Self { Self { prefix: 3, suffix: 3, domain: false } }
}

impl Mask {
    fn from_settings(map: &HashMap<String, String>) -> Self {
        let count = |key| map.get(key).and_then(|v| v.parse::<usize>().ok()).filter(|n| *n <= 20).unwrap_or(3);
        Self { prefix: count(PREFIX), suffix: count(SUFFIX), domain: map.get(DOMAIN).is_some_and(|v| v == "true") }
    }

    fn middle(&self, text: &str) -> String {
        // Keep at least two Unicode scalar values concealed, even on a
        // very short card. Allocate only the visible prefix and suffix.
        let requested = self.prefix + self.suffix;
        let available = text.chars().take(requested + 2).count().saturating_sub(2);
        let first = if requested == 0 { 0 } else { available * self.prefix / requested };
        let last = self.suffix.min(available - first);
        let mut result = text.chars().take(first).collect::<String>();
        result.push_str("•••");
        result.extend(text.chars().rev().take(last).collect::<Vec<_>>().into_iter().rev());
        result
    }

    pub fn preview(&self, entry: &tiez_core::database::ClipboardEntry) -> String {
        if !tiez_core::database::is_text_type(&entry.content_type) {
            return "已隐藏敏感内容".into();
        }
        let value = entry.preview.trim();
        if entry.content_type == "url" {
            if let Some((scheme, rest)) = value.split_once("://") {
                if matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https" | "ftp") {
                    return format!("{scheme}://{}", self.middle(rest));
                }
            }
        }
        if let Some((local, domain)) = value.split_once('@') {
            if !local.is_empty() && !local.chars().any(char::is_whitespace)
                && domain.len() <= 253 && domain.contains('.')
                && domain.split('.').all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'))
            {
                let host = if self.domain { self.middle(domain) } else { domain.to_owned() };
                return format!("{}@{host}", self.middle(local));
            }
        }
        self.middle(value)
    }
}

// Only short local UI ticks. Drop bursts instead of queuing stale sounds or
// passing user-supplied file names to the Windows multimedia API.
pub fn tick(paste: bool, volume: f32) {
    static TX: OnceLock<mpsc::SyncSender<(bool, f32)>> = OnceLock::new();
    if volume <= 0. { return; }
    let _ = TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        let _ = std::thread::Builder::new().name("tiez-feedback".into()).spawn(move || {
            for (paste, volume) in rx { play(paste, volume); }
        });
        tx
    }).try_send((paste, volume));
}

fn play(paste: bool, volume: f32) {
    let mut wave = Vec::with_capacity(1644);
    wave.extend_from_slice(b"RIFF");
    wave.extend_from_slice(&1636u32.to_le_bytes());
    wave.extend_from_slice(b"WAVEfmt ");
    wave.extend_from_slice(&16u32.to_le_bytes());
    wave.extend_from_slice(&[1, 0, 1, 0]);
    wave.extend_from_slice(&16000u32.to_le_bytes());
    wave.extend_from_slice(&32000u32.to_le_bytes());
    wave.extend_from_slice(&[2, 0, 16, 0]);
    wave.extend_from_slice(b"data");
    wave.extend_from_slice(&1600u32.to_le_bytes());
    let step = std::f32::consts::TAU * if paste { 680. } else { 920. } / 16000.;
    for n in 0..800 {
        let time = n as f32;
        let amplitude = 4800. * volume * (time / 32.).min(1.) * (1. - time / 800.).powi(3);
        wave.extend_from_slice(&((amplitude * (time * step).sin()) as i16).to_le_bytes());
    }
    #[cfg(windows)]
    {
        #[link(name = "winmm")]
        extern "system" {
            fn PlaySoundW(wave: *const u8, module: *mut std::ffi::c_void, flags: u32) -> i32;
        }
        // SND_MEMORY | SND_NODEFAULT, synchronous on the dedicated worker.
        unsafe { PlaySoundW(wave.as_ptr(), std::ptr::null_mut(), 0x0006); }
    }
    #[cfg(target_os = "macos")]
    {
        let path = std::env::temp_dir().join(format!("tiez-sound-{}.wav", std::process::id()));
        if std::fs::write(&path, &wave).is_ok() {
            let _ = std::process::Command::new("/usr/bin/afplay").arg(&path).status();
            let _ = std::fs::remove_file(&path);
        }
    }
}

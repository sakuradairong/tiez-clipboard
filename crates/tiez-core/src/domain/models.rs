use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct ClipboardEntry {
    pub id: i64,
    pub content_type: String, // 'text', 'image', 'code', 'file', 'video'
    pub content: String,
    #[serde(default)]
    pub html_content: Option<String>,
    pub source_app: String,
    #[serde(default)]
    pub source_app_path: Option<String>,
    pub timestamp: i64,
    pub preview: String,
    pub is_pinned: bool,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub use_count: i32,
    #[serde(default)]
    pub is_external: bool, // New field to track if content is a file path
    #[serde(default)]
    pub pinned_order: i64, // For manual sorting of pinned items
    #[serde(default = "default_true")]
    pub file_preview_exists: bool, // Transient field: does the file exist on disk?
}

pub const CLOUD_SYNC_SOURCE: &str = "云同步";
pub const CLOUD_MANAGED_IMAGE_SOURCE: &str = "云同步（受管图片）";

pub fn is_sync_source(source: &str) -> bool {
    matches!(source, CLOUD_SYNC_SOURCE | CLOUD_MANAGED_IMAGE_SOURCE)
}

/// The legacy sync importer accepted paths as images. Only the typed importer
/// may grant a synchronized image a separate managed-attachment provenance.
pub fn is_legacy_sync_image_path(kind: &str, content: &str, source: &str) -> bool {
    kind == "image" && source == CLOUD_SYNC_SOURCE && !content.starts_with("data:image/")
}

impl ClipboardEntry {
    pub fn has_legacy_sync_image_path(&self) -> bool {
        is_legacy_sync_image_path(&self.content_type, &self.content, &self.source_app)
    }
}

fn default_true() -> bool {
    true
}

/// A source label alone never grants access to a local file.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ExportOrigin { Local, Synchronized, Unknown }

pub fn export_origin(
    source: &str, process: Option<&str>, kind: &str, external: bool,
    content: &str, preview: &str, html: Option<&str>,
) -> ExportOrigin {
    use ExportOrigin::*;
    if reserved_payload(content, preview, html) { return Unknown; }
    if is_sync_source(source) {
        if process.is_some() || !sync_html_matches(kind, html) { return Unknown; }
        return match (source, kind, external) {
            (CLOUD_MANAGED_IMAGE_SOURCE, "image", true) if !content.starts_with("data:") => Synchronized,
            (CLOUD_SYNC_SOURCE, "image", false) if content.starts_with("data:image/") => Synchronized,
            (CLOUD_SYNC_SOURCE, "text" | "rich_text" | "code" | "url" | "file" | "video", false) => Synchronized,
            _ => Unknown,
        };
    }
    let name = source.trim();
    let Some(path) = process.filter(|p| !p.chars().any(char::is_control)).map(std::path::Path::new) else {
        return Unknown;
    };
    if name.is_empty() || name.eq_ignore_ascii_case("unknown") || !path.is_absolute()
        || !path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(name)) {
        return Unknown;
    }
    match (kind, external) {
        ("image", true) if !content.starts_with("data:") => Local,
        ("image", false) if content.starts_with("data:image/") => Local,
        ("file" | "video" | "folder" | "directory", true) => Local,
        ("text" | "code" | "rich_text" | "html" | "url" | "link", false) => Local,
        _ => Unknown,
    }
}

pub fn sync_html_matches(kind: &str, html: Option<&str>) -> bool {
    kind == "rich_text" || html.is_none_or(str::is_empty)
}

pub fn reserved_payload(content: &str, preview: &str, html: Option<&str>) -> bool {
    [Some(content), Some(preview), html].into_iter().flatten().any(|value| {
        ["dpapi:", "enc:"].iter().any(|prefix| value.trim_start().get(..prefix.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(prefix)))
    })
}

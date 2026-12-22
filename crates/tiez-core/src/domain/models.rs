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

mod pipeline;
mod utils;

pub use crate::database::DbState;
use crate::database::{
    calc_image_hash, calc_image_hash_from_bytes, calc_image_hash_from_rgba, calc_text_hash,
};
#[cfg(not(windows))]
use arboard::Clipboard;
use base64::Engine;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use utils::*;
pub(super) use utils::truncate_entry_for_ui;

pub use utils::{is_animated_webp_payload, preview_for_source, validate_rules, AppCleanupPolicy};

const SNIPPING_TOOL_SETTLE_DELAY_MS: u64 = 1200;
const RICH_TEXT_RETRY_DELAYS_MS: [u64; 7] = [0, 40, 80, 140, 220, 360, 560];
const PRESERVED_NAMED_FORMAT_MAX_COUNT: usize = 12;
const PRESERVED_NAMED_FORMAT_MAX_BYTES: usize = 1_500_000;
const PRESERVED_NAMED_FORMAT_TOTAL_BYTES: usize = 4_000_000;
const GIF_SOURCE_FORMAT_NAMES: [&str; 13] = [
    "GIF",
    "Animated GIF",
    "gif",
    "image/gif",
    "Graphics Interchange Format",
    "image/x-gif",
    "PNG",
    "image/png",
    "JFIF",
    "JPEG",
    "image/jpeg",
    "image/webp",
    "WebP",
];

#[cfg(any(target_os = "windows", test))]
fn clipboard_preflight_hash(
    text: Option<&str>,
    image_bytes: Option<&[u8]>,
    files: Option<&[String]>,
) -> Option<u64> {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut has_content = false;
    if let Some(text) = text {
        "text".hash(&mut hasher);
        normalize_clipboard_plain_text(text).hash(&mut hasher);
        has_content = true;
    }
    if let Some(bytes) = image_bytes {
        "image".hash(&mut hasher);
        bytes.hash(&mut hasher);
        has_content = true;
    }
    if let Some(files) = files.filter(|files| !files.is_empty()) {
        "files".hash(&mut hasher);
        files.hash(&mut hasher);
        has_content = true;
    }
    has_content.then(|| hasher.finish())
}

fn clear_recent_image_echo_state() {
    crate::LAST_APP_SET_HASH.store(0, Ordering::SeqCst);
    crate::LAST_APP_SET_HASH_ALT.store(0, Ordering::SeqCst);
    crate::LAST_APP_SET_IMAGE_VISUAL_HASH.store(0, Ordering::SeqCst);
}

fn should_ignore_recent_image_echo(raw_hash: u64, visual_hash: u64) -> bool {
    let last_app_hash = crate::LAST_APP_SET_HASH.load(Ordering::SeqCst);
    let last_app_hash_alt = crate::LAST_APP_SET_HASH_ALT.load(Ordering::SeqCst);
    let last_app_visual_hash = crate::LAST_APP_SET_IMAGE_VISUAL_HASH.load(Ordering::SeqCst);
    let last_app_time = crate::LAST_APP_SET_TIMESTAMP.load(Ordering::SeqCst);
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    if now_secs.saturating_sub(last_app_time) >= 10 {
        return false;
    }

    ((last_app_hash != 0) && (last_app_hash == raw_hash || last_app_hash_alt == raw_hash))
        || ((visual_hash != 0) && last_app_visual_hash == visual_hash)
}

fn should_capture_file_entries(capture_files_enabled: bool) -> bool {
    capture_files_enabled
}

fn is_gif_payload(data: &[u8]) -> bool {
    is_gif_signature(data)
}

fn animated_image_mime(data: &[u8]) -> Option<&'static str> {
    if is_gif_payload(data) {
        Some("image/gif")
    } else if is_animated_webp_payload(data) {
        Some("image/webp")
    } else {
        None
    }
}

fn clipboard_gif_payload() -> Option<Vec<u8>> {
    GIF_SOURCE_FORMAT_NAMES.iter().find_map(|name| {
        let data = unsafe {
            crate::infrastructure::windows_api::win_clipboard::get_clipboard_raw_format(name)
        }?;
        animated_image_mime(&data).is_some().then_some(data)
    })
}

/// Prefer the image pipeline over rich-text when the clipboard is effectively a
/// (possibly HTML-wrapped) animated GIF. Storing as rich text causes paste to
/// emit HTML/static previews instead of GIF clipboard formats.
fn should_prefer_image_over_rich_text(
    text: &str,
    html: &str,
    has_native_gif: bool,
    has_html_animated_gif: bool,
    is_rich_text_source: bool,
    has_raster_image: impl FnOnce() -> bool,
) -> bool {
    if is_rich_text_source {
        return false;
    }
    if has_html_animated_gif {
        return is_standalone_image_html(text, html);
    }
    // Keep the bitmap probe lazy: Office/WPS can crash while rendering CF_DIB.
    text.trim().is_empty() && (has_native_gif || has_raster_image())
}

fn resolve_animated_image_fallback(
    cached_html_image: Option<Option<String>>,
    read_html_image: impl FnOnce() -> Option<String>,
    read_text_image: impl FnOnce() -> Option<String>,
) -> Option<String> {
    // Some(None) means HTML was already probed unsuccessfully in this event.
    cached_html_image
        .unwrap_or_else(read_html_image)
        .or_else(read_text_image)
}

const EXTERNAL_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) fn bounded_file_image(path: &str, animated_only: bool) -> Option<(&'static str, Vec<u8>)> {
    read_bounded_image_file(std::fs::File::open(path).ok()?, EXTERNAL_IMAGE_BYTES, animated_only)
}

pub(crate) fn read_bounded_image_file(
    mut file: std::fs::File, max_bytes: u64, animated_only: bool,
) -> Option<(&'static str, Vec<u8>)> {
    use std::io::Read;
    // Bound reads on the opened handle, including after a concurrent growth.
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > max_bytes { return None; }
    let mut header = [0; 64];
    let n = file.read(&mut header).ok()?;
    let format = image::guess_format(&header[..n]).ok()?;
    if animated_only && !matches!(format, image::ImageFormat::Gif | image::ImageFormat::WebP) { return None; }
    let mime = match format {
        image::ImageFormat::Gif => "image/gif",
        image::ImageFormat::WebP => "image/webp",
        image::ImageFormat::Png => "image/png",
        image::ImageFormat::Jpeg => "image/jpeg",
        image::ImageFormat::Bmp => "image/bmp",
        _ => return None,
    };
    let mut bytes = header[..n].to_vec();
    file.take(max_bytes + 1 - n as u64).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > max_bytes || (animated_only && animated_image_mime(&bytes).is_none()) {
        return None;
    }
    crate::database::bounded_image_format(&bytes)?;
    // Keep the original bounded encoding. Thumbnail and clipboard decoding
    // consume only the supported raster formats above.
    Some((mime, bytes))
}

fn bounded_capture_image(path: &str, animated_only: bool) -> Option<(&'static str, Vec<u8>)> {
    #[cfg(windows)]
    let file = open_local_capture_file(std::path::Path::new(path))?;
    #[cfg(not(windows))]
    let file = std::fs::File::open(path).ok()?;
    read_bounded_image_file(file, EXTERNAL_IMAGE_BYTES, animated_only)
}

#[cfg(windows)]
pub(crate) fn open_local_capture_file(path: &std::path::Path) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Component, PathBuf, Prefix};
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ};

    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else { return None; };
    let (Prefix::Disk(disk) | Prefix::VerbatimDisk(disk)) = prefix.kind() else { return None; };
    if components.next() != Some(Component::RootDir) { return None; }
    let drive = [u16::from(disk), b':' as u16, b'\\' as u16, 0];
    const DRIVE_FIXED: u32 = 3;
    if unsafe { GetDriveTypeW(windows::core::PCWSTR(drive.as_ptr())) } != DRIVE_FIXED { return None; }

    // Walk from the drive root and pin each verified parent before opening
    // the next component. A junction, device or mapped drive is metadata only.
    let mut verified = PathBuf::from(format!("{}:\\", char::from(disk)));
    let mut parents = Vec::new();
    let mut components = components.peekable();
    while let Some(Component::Normal(name)) = components.next() {
        let name_text = name.to_str()?;
        if name_text.contains(':') || name_text.ends_with([' ', '.']) { return None; }
        verified.push(name);
        let leaf = components.peek().is_none();
        let mut options = std::fs::OpenOptions::new();
        options.read(true).share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0);
        if !leaf { options.access_mode(FILE_READ_ATTRIBUTES.0); }
        let file = options.open(&verified).ok()?;
        let metadata = file.metadata().ok()?;
        if crate::managed_file::is_reparse(&metadata) { return None; }
        if leaf { return metadata.is_file().then_some(file); }
        if !metadata.is_dir() { return None; }
        parents.push(file);
    }
    None
}

fn single_gif_file_data_url(files: &[String]) -> Option<String> {
    let [path] = files else { return None; };
    let (mime, bytes) = bounded_capture_image(path, true)?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Some(format!("data:{mime};base64,{encoded}"))
}

fn file_clipboard_data(files: Vec<String>, capture_files_enabled: bool) -> Option<ClipboardData> {
    // Normalize real animated GIF/WebP before either capture-files branch.
    // Otherwise the file pipeline decodes a .jpg/.webp animation as a still
    // image and re-encodes it as PNG.
    if let Some(data_url) = single_gif_file_data_url(&files) {
        Some(ClipboardData::Image { data_url })
    } else if should_capture_file_entries(capture_files_enabled) {
        Some(ClipboardData::Files(files))
    } else {
        None
    }
}

fn is_snipping_tool_source(
    source_snapshot: &crate::infrastructure::windows_api::window_tracker::ActiveAppInfo,
) -> bool {
    let app_name = source_snapshot.app_name.to_ascii_lowercase();
    let process_path = source_snapshot
        .process_path
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();

    [
        "snippingtool.exe",
        "snipping tool",
        "screenclippinghost.exe",
        "screen clipping host",
        "screensketch.exe",
        "screen sketch",
        "snipandsketch",
        "snip & sketch",
    ]
    .iter()
    .any(|needle| app_name.contains(needle) || process_path.contains(needle))
}

#[cfg(windows)]
use crate::infrastructure::windows_api::win_clipboard::DecodedText;

#[cfg(windows)]
fn read_clipboard_text_fresh() -> Option<DecodedText> {
    crate::infrastructure::windows_api::win_clipboard::read_bounded_text().ok().flatten()
        .filter(|text| !text.as_str().trim().is_empty())
}

fn read_clipboard_image_once(
    cache: &mut Option<Option<crate::infrastructure::windows_api::win_clipboard::ImageData>>,
) -> Option<&crate::infrastructure::windows_api::win_clipboard::ImageData> {
    cache.get_or_insert_with(|| unsafe {
        crate::infrastructure::windows_api::win_clipboard::get_clipboard_image()
    }).as_ref()
}

fn is_likely_rich_text_source(
    source_snapshot: &crate::infrastructure::windows_api::window_tracker::ActiveAppInfo,
) -> bool {
    let mut haystack = source_snapshot.app_name.to_ascii_lowercase();
    if let Some(path) = source_snapshot.process_path.as_deref() {
        if !haystack.is_empty() {
            haystack.push(' ');
        }
        haystack.push_str(&path.to_ascii_lowercase());
    }

    [
        "wps",
        "winword",
        "word",
        "excel",
        "powerpoint",
        "onenote",
        "outlook",
        "soffice",
        "libreoffice",
        "writer",
        "calc",
        "impress",
    ]
    .iter()
    .any(|needle| haystack.contains(needle))
}

fn is_wps_writer_source(
    source_snapshot: &crate::infrastructure::windows_api::window_tracker::ActiveAppInfo,
) -> bool {
    let app_name = source_snapshot.app_name.to_ascii_lowercase();
    let process_path = source_snapshot
        .process_path
        .as_deref()
        .unwrap_or("")
        .replace('\\', "/")
        .to_ascii_lowercase();
    let executable = process_path.rsplit('/').next().unwrap_or("");

    executable == "wps.exe"
        || ((app_name.contains("wps") || process_path.contains("/wps/"))
            && executable != "et.exe"
            && !app_name.contains("spreadsheet"))
}

fn is_likely_spreadsheet_source(
    source_snapshot: &crate::infrastructure::windows_api::window_tracker::ActiveAppInfo,
) -> bool {
    let mut haystack = source_snapshot.app_name.to_ascii_lowercase();
    if let Some(path) = source_snapshot.process_path.as_deref() {
        if !haystack.is_empty() {
            haystack.push(' ');
        }
        haystack.push_str(&path.to_ascii_lowercase());
    }

    ["excel", "et.exe", "wps", "spreadsheet", "calc", "numbers"]
        .iter()
        .any(|needle| haystack.contains(needle))
}

fn is_ignored_named_clipboard_format(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }

    if lower == "html format" {
        return true;
    }

    [
        "png",
        "image/png",
        "gif",
        "animated gif",
        "image/gif",
        "jfif",
        "jpeg",
        "image/jpeg",
        "bitmap",
        "dib",
        "dibv5",
        "tiff",
        "image/tiff",
        "webp",
        "image/webp",
        "emf",
        "wmf",
        "metafile",
        "object descriptor",
        "link source descriptor",
        "embed source",
        "embedded object",
        "link source",
        "ownerlink",
        "dataobject",
        "ole private data",
        "ole clipboard persist on flush",
        "shell idlist array",
        "preferred dropeffect",
        "performed dropeffect",
        "logical performed dropeffect",
        "filegroupdescriptorw",
        "filegroupdescriptora",
        "filecontents",
        "uniformresourcelocator",
        "uniformresourcelocatorw",
        "inetturl",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn should_preserve_named_clipboard_format(
    source_snapshot: Option<&crate::infrastructure::windows_api::window_tracker::ActiveAppInfo>,
    format_name: &str,
) -> bool {
    if is_ignored_named_clipboard_format(format_name) {
        return false;
    }

    let lower = format_name.trim().to_ascii_lowercase();
    if lower == "rich text format" {
        return true;
    }

    let Some(source_snapshot) = source_snapshot else {
        return true;
    };

    if !is_likely_spreadsheet_source(source_snapshot) {
        return false;
    }

    true
}

pub fn capture_preserved_named_formats_from_clipboard(
    source_snapshot: Option<&crate::infrastructure::windows_api::window_tracker::ActiveAppInfo>,
) -> Vec<crate::infrastructure::windows_api::win_clipboard::NamedClipboardFormat> {
    let should_retry = source_snapshot
        .map(is_likely_spreadsheet_source)
        .unwrap_or(false);

    for attempt in 0..3 {
        let formats = unsafe {
            crate::infrastructure::windows_api::win_clipboard::get_named_clipboard_formats(
                PRESERVED_NAMED_FORMAT_MAX_COUNT * 2,
                PRESERVED_NAMED_FORMAT_MAX_BYTES,
                PRESERVED_NAMED_FORMAT_TOTAL_BYTES,
            )
        }
        .into_iter()
        .filter(|format| should_preserve_named_clipboard_format(source_snapshot, &format.name))
        .take(PRESERVED_NAMED_FORMAT_MAX_COUNT)
        .collect::<Vec<_>>();

        if !formats.is_empty() || !should_retry || attempt == 2 {
            return formats;
        }

        std::thread::sleep(std::time::Duration::from_millis(35));
    }

    Vec::new()
}

#[cfg(target_os = "windows")]
fn has_rich_text_candidate_format() -> bool {
    use windows::core::w;
    use windows::Win32::System::DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW};
    unsafe {
        [w!("HTML Format"), w!("Rich Text Format")].into_iter().any(|name| {
            let format = RegisterClipboardFormatW(name);
            format != 0 && IsClipboardFormatAvailable(format).is_ok()
        })
    }
}

fn clipboard_html_animated_image_data_url() -> Option<String> {
    unsafe {
        crate::infrastructure::windows_api::win_clipboard::get_clipboard_raw_format("HTML Format")
    }
    .and_then(|raw| parse_cf_html(&raw))
    .and_then(|html| extract_animated_image_data_url_from_html(&html))
}

#[cfg(windows)]
fn probe_rich_text_payload(
    source_snapshot: &crate::infrastructure::windows_api::window_tracker::ActiveAppInfo,
    initial_text: Option<&DecodedText>,
    still_current: impl Fn() -> bool,
) -> Option<(String, String)> {
    let mut refreshed = None;
    let mut saw_candidate_format = false;

    for (attempt_idx, delay_ms) in RICH_TEXT_RETRY_DELAYS_MS.iter().enumerate() {
        if !still_current() { return None; }
        if attempt_idx > 0 {
            std::thread::sleep(std::time::Duration::from_millis(*delay_ms));
        }
        if !still_current() { return None; }

        if attempt_idx > 0 || initial_text.is_none() {
            if let Some(text) = read_clipboard_text_fresh() {
                refreshed = Some(text);
            }
        }
        let latest_text = refreshed.as_ref().or(initial_text);
        if !still_current() { return None; }

        let parsed_html = unsafe {
            let html_raw =
                crate::infrastructure::windows_api::win_clipboard::get_clipboard_raw_format(
                    "HTML Format",
                );
            if html_raw.is_some() {
                saw_candidate_format = true;
            }
            html_raw
                .and_then(|raw| parse_cf_html(&raw))
                .filter(|html| !html.trim().is_empty())
        };

        if let Some(html) = parsed_html {
            if !still_current() { return None; }
            // All three decoders are final. HTML may supply missing text or
            // clean leaked markup, never reinterpret UTF-16 units as bytes.
            let source = latest_text.map(DecodedText::as_str).unwrap_or_default();
            let plain_text = derive_rich_text_content(source, Some(&html));
            let normalized_text = if plain_text.trim().is_empty() {
                normalize_clipboard_plain_text(source)
            } else {
                plain_text
            };

            return still_current().then_some((normalized_text, html));
        }

        if !is_wps_writer_source(source_snapshot) {
            unsafe {
                if crate::infrastructure::windows_api::win_clipboard::get_clipboard_raw_format(
                    "Rich Text Format",
                )
                .map(|raw| !raw.is_empty())
                .unwrap_or(false)
                {
                    saw_candidate_format = true;
                }
            }
        }

        if let Some(text) = latest_text.map(DecodedText::as_str) {
            if let Some(html) = infer_rich_html_from_plain_text(
                text,
                &source_snapshot.app_name,
                source_snapshot.process_path.as_deref(),
            ) {
                let plain_text = derive_rich_text_content(text, Some(&html));
                let normalized_text = if plain_text.trim().is_empty() {
                    normalize_clipboard_plain_text(text)
                } else {
                    plain_text
                };
                return still_current().then_some((normalized_text, html));
            }
        }

        let should_keep_waiting = saw_candidate_format
            || latest_text
                .map(DecodedText::as_str)
                .map(looks_like_cf_html_header_text)
                .unwrap_or(false)
            || is_likely_rich_text_source(source_snapshot);

        if !should_keep_waiting {
            break;
        }
    }

    None
}

pub fn clipboard_image_fallback_data_url() -> Option<String> {
    for _ in 0..3 {
        unsafe {
            // 1. Try GIF/animated WebP first to preserve animation
            if let Some(raw) = clipboard_gif_payload() {
                let mime = animated_image_mime(&raw).unwrap_or("image/gif");
                let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
                return Some(format!("data:{};base64,{}", mime, b64));
            }

            // 2. Some sources (e.g. Office apps) may provide PNG/JPEG custom formats.
            // Avoid the expensive decode→re-encode round-trip when possible.
            for name in [
                "PNG",
                "image/png",
                "JFIF",
                "JPEG",
                "image/jpeg",
                "image/webp",
                "WebP",
            ] {
                if let Some(raw) =
                    crate::infrastructure::windows_api::win_clipboard::get_clipboard_raw_format(
                        name,
                    )
                {
                    if let Some(mime) = animated_image_mime(&raw) {
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
                        return Some(format!("data:{};base64,{}", mime, b64));
                    }
                    // Fast path: if the raw bytes are already valid PNG/JPEG, skip
                    // image::load_from_memory + re-encode (saves ~200-800ms).
                    if raw.len() > 8 && raw[..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]
                    {
                        // Valid PNG header — use directly
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
                        return Some(format!("data:image/png;base64,{}", b64));
                    }
                    if raw.len() > 2 && raw[0] == 0xFF && raw[1] == 0xD8 {
                        // Valid JPEG header — use directly
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
                        return Some(format!("data:image/jpeg;base64,{}", b64));
                    }
                    // Fallback: decode and re-encode if format isn't recognized
                    if let Some(img) = crate::database::decode_bounded_image(&raw) {
                        let mut bytes: Vec<u8> = Vec::new();
                        let mut cursor = std::io::Cursor::new(&mut bytes);
                        if img.write_to(&mut cursor, image::ImageFormat::Png).is_ok() {
                            let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
                            return Some(format!("data:image/png;base64,{}", b64));
                        }
                    }
                }
            }

            // 3. Fallback to CF_DIB/CF_DIBV5 decode.
            if let Some(image) =
                crate::infrastructure::windows_api::win_clipboard::get_clipboard_image()
            {
                if let Some(img_buf) =
                    image::RgbaImage::from_raw(image.width as u32, image.height as u32, image.bytes)
                {
                    let mut bytes: Vec<u8> = Vec::new();
                    let mut cursor = std::io::Cursor::new(&mut bytes);
                    if img_buf
                        .write_to(&mut cursor, image::ImageFormat::Png)
                        .is_ok()
                    {
                        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
                        return Some(format!("data:image/png;base64,{}", b64));
                    }
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(35));
    }
    None
}

#[cfg(target_os = "windows")]
pub fn start_clipboard_monitor(core: crate::Core) {
    crate::infrastructure::windows_api::win_clipboard::start_animation_cleanup();
    use std::sync::{Arc, Mutex};
    use crate::infrastructure::windows_api::window_tracker::{ActiveAppInfo, is_own_process_window};
    use crate::infrastructure::windows_api::win_clipboard::{get_clipboard_sequence_number, ImageData};
    use windows::Win32::System::DataExchange::GetClipboardOwner;

    #[derive(Clone)]
    struct MonitorState {
        last_text: String,
        last_seq: u32,
        last_image_hash: u64,
        last_content_hash: Option<u64>,
        last_process_time: u64,
        history_revision: u64,
    }

    let state = Arc::new(Mutex::new(MonitorState {
        last_text: String::new(),
        last_seq: get_clipboard_sequence_number(),
        last_image_hash: 0,
        last_content_hash: None,
        last_process_time: 0,
        history_revision: 0,
    }));

    // A single producer reads clipboard formats while a single consumer
    // serializes owned snapshots. A full queue blocks the reader, never the
    // window procedure, and never evicts a snapshot already read.
    enum Snapshot {
        Ready(ClipboardData),
        Bitmap(ImageData),
    }
    const QUEUE_BYTES: usize = 96 * 1024 * 1024;
    type ByteBudget = Arc<(Mutex<usize>, std::sync::Condvar)>;
    struct Bytes(ByteBudget, usize);
    impl Drop for Bytes {
        fn drop(&mut self) {
            let (used, ready) = &*self.0;
            if let Ok(mut used) = used.lock() {
                *used -= self.1;
                ready.notify_one();
            }
        }
    }
    let budget: ByteBudget = Arc::new((Mutex::new(0), std::sync::Condvar::new()));
    let (send, receive) = std::sync::mpsc::sync_channel::<(
        crate::shutdown::WriteGuard, Snapshot, ActiveAppInfo, i64, pipeline::CapturePolicy,
        Option<String>, MonitorState, Bytes,
    )>(8);
    let writer = core.clone();
    let write_state = state.clone();
    let writer_status = core.host.clone();
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let mut last_timestamp: i64 = 0;
        while let Ok((_permit, data, source, timestamp, policy, repeated_file, accepted, _bytes)) = receive.recv() {
            if write_state.lock().unwrap().last_seq == accepted.last_seq { continue; }
            if let Some(content) = repeated_file {
                let db = &writer.db;
                let is_missing = db.conn.lock().ok().is_some_and(|conn| {
                    matches!(db.repo.find_by_content_with_conn(&conn, &content, None), Ok(None))
                });
                if !is_missing { continue; }
            }
            let data = match data {
                Snapshot::Ready(data) => data,
                Snapshot::Bitmap(image) => {
                    let Some(bitmap) = image::RgbaImage::from_raw(
                        image.width as u32, image.height as u32, image.bytes,
                    ) else { continue; };
                    let mut bytes = std::io::Cursor::new(Vec::new());
                    if let Err(error) = bitmap.write_to(&mut bytes, image::ImageFormat::Png) {
                        eprintln!("[ERROR] Could not encode copied bitmap: {error}");
                        continue;
                    }
                    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes.into_inner());
                    ClipboardData::Image { data_url: format!("data:image/png;base64,{encoded}") }
                }
            };
            last_timestamp = timestamp.max(last_timestamp.saturating_add(1));
            if run_capture(&writer, data, Some(source), Some((last_timestamp, policy))) {
                *write_state.lock().unwrap() = accepted;
            }
        }
        }));
        if result.is_err() { writer_status.publish(crate::Event::CaptureStatus(Some("剪贴板写入线程异常停止。".into()))); }
    });

    // Start the native Windows listener
    let settings = core.settings.clone();
    let host = core.host.clone();
    crate::services::clipboard_listener::listen_clipboard(
        move || Some(settings.capture_notice_generation.load(Ordering::Acquire)),
        move |current_seq, generation| {
        let app = &core;
        let previous = state.lock().unwrap().clone();

        // 1. Check for pause
        if crate::CLIPBOARD_MONITOR_PAUSED.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }

        // 2. Sequence check (De-bounce Windows firing multiple events for one copy)
        if current_seq == 0 || current_seq == previous.last_seq
            || current_seq != get_clipboard_sequence_number() {
            return;
        }
        if unsafe { GetClipboardOwner() }.ok().is_some_and(is_own_process_window) {
            return;
        }
        let Some(permit) = app.begin_capture() else { return; };
        let policy = {
            let Ok(current_generation) = app.settings.capture_generation.read() else { return; };
            if *current_generation != generation { return; }
            pipeline::CapturePolicy::read(app, generation)
        };
        let still_current = || get_clipboard_sequence_number() == current_seq;
        let mut monitor_state = previous;
        let history_revision = HISTORY_REVISION.load(Ordering::Acquire);
        if monitor_state.history_revision != history_revision {
            monitor_state.last_text.clear();
            monitor_state.last_image_hash = 0;
            monitor_state.last_content_hash = None;
            monitor_state.history_revision = history_revision;
        }
        let mut snapshot = None;
        let mut repeated_file = None;
        let source_snapshot =
            crate::infrastructure::windows_api::window_tracker::get_clipboard_source_app_info();

        // Give source apps time to finish writing clipboard payloads before we start
        // probing formats. Snipping Tool needs a longer quiet period or its save
        // pipeline may race with clipboard-manager reads.
        if is_snipping_tool_source(&source_snapshot) {
            std::thread::sleep(std::time::Duration::from_millis(SNIPPING_TOOL_SETTLE_DELAY_MS));
        }
        if !still_current() { return; }

        for delay in [0, 8, 16, 32] {
            if delay > 0 { std::thread::sleep(std::time::Duration::from_millis(delay)); }
            if !still_current() { return; }
            if crate::infrastructure::windows_api::win_clipboard::readable_now() { break; }
            if delay == 32 {
                app.host.publish(crate::Event::CaptureStatus(Some("剪贴板仍被占用，本次通知未读取。".into())));
                return;
            }
        }

        let mut cached_image: Option<
            Option<crate::infrastructure::windows_api::win_clipboard::ImageData>,
        > = None;
        let mut cached_html_animated_image: Option<Option<String>> = None;

        // 3. Content-based deduplication with time window (for Chrome address bar, etc.)
        // Some apps trigger multiple clipboard updates with different sequence numbers
        // but identical content within a short time window
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        // Include CF_HDROP before deduplication and reuse the same file snapshot.
        let capture_files = policy.capture_files;
        let clipboard_files = if should_capture_file_entries(capture_files) {
            unsafe { crate::infrastructure::windows_api::win_clipboard::get_clipboard_files() }
        } else {
            None
        };
        if !still_current() { return; }
        let mut read_text = crate::infrastructure::windows_api::win_clipboard::read_bounded_text();
        for delay in [8, 16, 32] {
            if read_text.is_ok() || !still_current() { break; }
            std::thread::sleep(std::time::Duration::from_millis(delay));
            if !still_current() { return; }
            read_text = crate::infrastructure::windows_api::win_clipboard::read_bounded_text();
        }
        let preflight_text = match read_text {
            Ok(text) => text,
            Err(()) => {
                if still_current() {
                    app.host.publish(crate::Event::CaptureStatus(Some("无法读取剪贴板文本，数据格式无效、内容过大或剪贴板正被占用。".into())));
                }
                return;
            }
        };
        if !still_current() { return; }
        // Keep bitmap rendering lazy for Office/WPS delayed-rendering providers.
        let preflight_image = if !still_current() || is_likely_rich_text_source(&source_snapshot) {
            None
        } else {
            read_clipboard_image_once(&mut cached_image).filter(|_| still_current())
        };
        let bitmap_from_preflight = preflight_image.is_some();
        let rich_candidate = still_current() && policy.capture_rich_text
            && (is_likely_rich_text_source(&source_snapshot) || has_rich_text_candidate_format());
        let current_content_hash = if rich_candidate {
            None
        } else {
            clipboard_preflight_hash(
                preflight_text.as_ref().map(DecodedText::as_str),
                preflight_image.map(|image| image.bytes.as_slice()),
                clipboard_files.as_deref(),
            )
        };

        // If content is identical to last processed content within 2000ms window, skip.
        // Rich text sources (Office/WPS) may fire multiple clipboard events over >500ms
        // because they write formats sequentially and probe_rich_text_payload retries.
        if current_content_hash == monitor_state.last_content_hash
            && current_content_hash.is_some()
            && now.saturating_sub(monitor_state.last_process_time) < 2000
        {
            return;
        }

        if now.saturating_sub(monitor_state.last_process_time) >= 2_000 {
            monitor_state.last_image_hash = 0;
        }
        monitor_state.last_content_hash = current_content_hash;
        monitor_state.last_process_time = now;

        let mut handled = false;

        // --- Core processing logic (same as before) ---

        // 1. Check Files
        if let Some(files) = clipboard_files {
            let content = files.join("\n");
            if !content.is_empty() {
                {
                    let same_files = content == monitor_state.last_text;
                    let normalized = content.trim().replace("\r\n", "\n");
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    use std::hash::{Hash, Hasher};
                    normalized.hash(&mut hasher);
                    let current_hash = hasher.finish();

                    let last_app_hash = crate::LAST_APP_SET_HASH.load(Ordering::SeqCst);
                    let last_app_hash_alt = crate::LAST_APP_SET_HASH_ALT.load(Ordering::SeqCst);
                    let last_app_time = crate::LAST_APP_SET_TIMESTAMP.load(Ordering::SeqCst);
                    let now_secs = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();

                    if (last_app_hash != 0
                        && (last_app_hash == current_hash || last_app_hash_alt == current_hash))
                        && (now_secs - last_app_time) < 10
                    {
                        crate::LAST_APP_SET_HASH.store(0, Ordering::SeqCst);
                        crate::LAST_APP_SET_HASH_ALT.store(0, Ordering::SeqCst);
                    } else {
                        crate::LAST_APP_SET_HASH.store(0, Ordering::SeqCst);
                        crate::LAST_APP_SET_HASH_ALT.store(0, Ordering::SeqCst);
                        monitor_state.last_text = content.clone();

                        if let Some(data) = file_clipboard_data(
                            files,
                            policy.capture_files,
                        ) {
                            snapshot = Some(Snapshot::Ready(data));

                            repeated_file = same_files.then_some(content);
                        }
                    }
                }
                handled = true;
            }
        }

        let clipboard_gif_data = if !handled && still_current() {
            clipboard_gif_payload()
                .filter(|_| still_current())
        } else {
            None
        };

        if !handled {
            let rich_text_enabled = policy.capture_rich_text;
            let initial_text = preflight_text.as_ref()
                .filter(|text| !text.as_str().trim().is_empty());

            // Fast-path: if the clipboard has a GIF format, skip the expensive
            // rich text probing entirely and let the image handler (section 3)
            // process it directly.  Previously GIFs went through rich text
            // probing → clipboard_image_fallback_data_url → only to be discarded
            // by `prefer_image`, wasting 0.5–2 s.
            let clipboard_has_gif = clipboard_gif_data.is_some();

            // When there's no text and the source isn't a dedicated rich text
            // application, this is almost certainly a pure image copy (e.g.
            // right-click → Copy image in a browser).  Rich text probing would
            // just be discarded by `prefer_image = true` later, so skip it
            // entirely to avoid 100–1400 ms of wasted retries.
            let pure_image_copy =
                initial_text.is_none() && !is_likely_rich_text_source(&source_snapshot);

            let should_probe_rich_text = rich_text_enabled
                && !clipboard_has_gif
                && !pure_image_copy
                && rich_candidate;

            if should_probe_rich_text {
                if let Some((normalized_text, html)) =
                    probe_rich_text_payload(&source_snapshot, initial_text, still_current)
                {
                    let current_hash = calc_text_hash(&normalized_text);
                    let current_html_hash =
                        calc_text_hash(&crate::services::clipboard::repair_html_fragment(&html));

                    let last_app_hash = crate::LAST_APP_SET_HASH.load(Ordering::SeqCst);
                    let last_app_hash_alt = crate::LAST_APP_SET_HASH_ALT.load(Ordering::SeqCst);
                    let last_app_time = crate::LAST_APP_SET_TIMESTAMP.load(Ordering::SeqCst);
                    let now_secs = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();

                    if last_app_hash != 0
                        && ((current_hash == last_app_hash || current_hash == last_app_hash_alt)
                            || (current_html_hash == last_app_hash
                                || current_html_hash == last_app_hash_alt))
                        && (now_secs - last_app_time) < 10
                    {
                        crate::LAST_APP_SET_HASH.store(0, Ordering::SeqCst);
                        crate::LAST_APP_SET_HASH_ALT.store(0, Ordering::SeqCst);
                        monitor_state.last_text = normalized_text;
                        handled = true;
                    } else {
                        let html_animated_gif_fallback =
                            extract_animated_image_data_url_from_html(&html);
                        let prefer_image = should_prefer_image_over_rich_text(
                            &normalized_text,
                            &html,
                            clipboard_gif_data.is_some(),
                            html_animated_gif_fallback.is_some(),
                            is_likely_rich_text_source(&source_snapshot),
                            || read_clipboard_image_once(&mut cached_image).is_some(),
                        );
                        let mut html_to_store = html.clone();

                        // When the HTML already has <img> tags with local/renderable
                        // sources, skip the very expensive clipboard bitmap capture
                        // (clipboard_image_fallback_data_url reads CF_DIB, does PNG
                        // encoding + base64, typically 500–2000 ms).  HtmlContent
                        // renders those images directly via Tauri asset paths.
                        let html_has_renderable_images =
                            html_to_store.to_ascii_lowercase().contains("<img ");

                        let conservative_wps_capture = is_wps_writer_source(&source_snapshot);
                        if let Some(data_url) = html_animated_gif_fallback.clone().or_else(|| {
                            if html_has_renderable_images || conservative_wps_capture {
                                None
                            } else {
                                clipboard_image_fallback_data_url()
                            }
                        }) {
                            html_to_store = attach_rich_image_fallback(&html_to_store, &data_url);
                        }

                        let preserved_named_formats = if conservative_wps_capture || policy.privacy_enabled() {
                            Vec::new()
                        } else {
                            capture_preserved_named_formats_from_clipboard(Some(&source_snapshot))
                        };
                        if !preserved_named_formats.is_empty() {
                            html_to_store =
                                attach_rich_named_formats(&html_to_store, &preserved_named_formats);
                        }

                        cached_html_animated_image = Some(html_animated_gif_fallback);

                        if !still_current() { return; }
                        if !prefer_image {
                            monitor_state.last_text = normalized_text.clone();
                            snapshot = Some(Snapshot::Ready(ClipboardData::RichText {
                                    text: normalized_text,
                                    html: html_to_store,
                            }));

                            handled = true;

                            // Update content hash after rich text processing so that
                            // a subsequent clipboard event with the same raw clipboard
                            // content is correctly deduped within the time window.
                            // We reuse `current_content_hash` (computed from the raw
                            // clipboard text + image at the top of the handler) to
                            // ensure it matches the next event's initial hash.
                            monitor_state.last_content_hash = current_content_hash;
                            monitor_state.last_process_time = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis()
                                as u64;
                        }
                    }
                }
            }
        }

        // 3. Check Image
        if !handled {
            unsafe {
                let gif_data_opt = clipboard_gif_data;

                let animated_image_fallback = if gif_data_opt.is_none() && still_current() {
                    resolve_animated_image_fallback(
                        cached_html_animated_image,
                        clipboard_html_animated_image_data_url,
                        || {
                            if policy.privacy_enabled() { None } else {
                                read_clipboard_text_fresh()
                                    .and_then(|text| extract_animated_image_data_url_from_text(text.as_str()))
                            }
                        },
                    ).filter(|_| still_current())
                } else {
                    None
                };

                if !still_current() { return; }
                if let Some(gif_data) = gif_data_opt {
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    use std::hash::{Hash, Hasher};
                    gif_data.hash(&mut hasher);
                    let hash = hasher.finish();
                    let visual_hash =
                        calc_image_hash_from_bytes(&gif_data).unwrap_or(hash as i64) as u64;
                    handled = true;

                    if hash != monitor_state.last_image_hash {
                        if should_ignore_recent_image_echo(hash, visual_hash) {
                            clear_recent_image_echo_state();
                        } else {
                            let mime = animated_image_mime(&gif_data).unwrap_or("image/gif");
                            let b64 = base64::engine::general_purpose::STANDARD.encode(gif_data);
                            snapshot = Some(Snapshot::Ready(ClipboardData::Image {
                                    data_url: format!("data:{};base64,{}", mime, b64),
                            }));

                            monitor_state.last_text = String::new();
                        }
                        monitor_state.last_image_hash = hash;
                    }
                } else if let Some(data_url) = animated_image_fallback {
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    use std::hash::{Hash, Hasher};
                    data_url.hash(&mut hasher);
                    let hash = hasher.finish();
                    let visual_hash = calc_image_hash(&data_url).unwrap_or(hash as i64) as u64;
                    handled = true;

                    if hash != monitor_state.last_image_hash {
                        if should_ignore_recent_image_echo(hash, visual_hash) {
                            clear_recent_image_echo_state();
                        } else {
                            snapshot = Some(Snapshot::Ready(ClipboardData::Image { data_url }));

                            monitor_state.last_text = String::new();
                        }
                        monitor_state.last_image_hash = hash;
                    }
                }

                if !handled {
                    // Fast path: try native PNG/JPEG clipboard formats first.
                    // Browsers often provide these alongside CF_DIB, and using
                    // them directly avoids the expensive bitmap → PNG encode.
                    let fast_data_url: Option<(String, u64, u64)> = {
                        use std::hash::{Hash, Hasher};
                        let mut result = None;
                        for name in ["PNG", "image/png", "JFIF", "JPEG", "image/jpeg"] {
                            if !still_current() { break; }
                            if let Some(raw) =
                                crate::infrastructure::windows_api::win_clipboard::get_clipboard_raw_format(name)
                            {
                                if !still_current() { break; }
                                if raw.len() > 8 && raw[..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
                                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                                    raw.hash(&mut hasher);
                                    let hash = hasher.finish();
                                    let visual_hash =
                                        calc_image_hash_from_bytes(&raw).unwrap_or(hash as i64) as u64;
                                    let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
                                    result = Some((
                                        format!("data:image/png;base64,{}", b64),
                                        hash,
                                        visual_hash,
                                    ));
                                    break;
                                }
                                if raw.len() > 2 && raw[0] == 0xFF && raw[1] == 0xD8 {
                                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                                    raw.hash(&mut hasher);
                                    let hash = hasher.finish();
                                    let visual_hash =
                                        calc_image_hash_from_bytes(&raw).unwrap_or(hash as i64) as u64;
                                    let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
                                    result = Some((
                                        format!("data:image/jpeg;base64,{}", b64),
                                        hash,
                                        visual_hash,
                                    ));
                                    break;
                                }
                            }
                        }
                        result
                    };

                    if let Some((data_url, hash, visual_hash)) = fast_data_url {
                        if hash != monitor_state.last_image_hash {
                            if should_ignore_recent_image_echo(hash, visual_hash) {
                                clear_recent_image_echo_state();
                                handled = true;
                            } else {
                                snapshot = Some(Snapshot::Ready(ClipboardData::Image { data_url }));

                                handled = true;
                            }
                            monitor_state.last_image_hash = hash;
                        } else {
                            handled = true;
                        }
                    }

                    // Slow fallback: read CF_DIB bitmap and encode to PNG
                    if !handled && (bitmap_from_preflight || still_current()) {
                        read_clipboard_image_once(&mut cached_image);
                        if let Some(image) = cached_image.take().flatten() {

                            use std::hash::{Hash, Hasher};
                            let mut hasher = std::collections::hash_map::DefaultHasher::new();
                            image.bytes.hash(&mut hasher);
                            let hash = hasher.finish();
                            let visual_hash = calc_image_hash_from_rgba(
                                image.width as u32,
                                image.height as u32,
                                &image.bytes,
                            )
                            .unwrap_or(hash as i64)
                                as u64;

                            if hash != monitor_state.last_image_hash {
                                if should_ignore_recent_image_echo(hash, visual_hash) {
                                    clear_recent_image_echo_state();
                                    handled = true;
                                } else {
                                    snapshot = Some(Snapshot::Bitmap(image));

                                    handled = true;
                                }
                                monitor_state.last_image_hash = hash;
                            }
                        }
                    }
                }
            }
        }

        // 4. Check Text
        if !handled {
            if let Some(text) = preflight_text.as_ref() {
                let normalized_text = normalize_clipboard_plain_text(text.as_str());
                if !normalized_text.trim().is_empty() {
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    use std::hash::{Hash, Hasher};
                    normalized_text.hash(&mut hasher);
                    let current_hash = hasher.finish();

                    let last_app_hash = crate::LAST_APP_SET_HASH.load(Ordering::SeqCst);
                    let last_app_time = crate::LAST_APP_SET_TIMESTAMP.load(Ordering::SeqCst);
                    let now_secs = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();

                    if (last_app_hash != 0
                        && (current_hash == last_app_hash
                            || current_hash == crate::LAST_APP_SET_HASH_ALT.load(Ordering::SeqCst)))
                        && (now_secs - last_app_time) < 10
                    {
                        crate::LAST_APP_SET_HASH.store(0, Ordering::SeqCst);
                        crate::LAST_APP_SET_HASH_ALT.store(0, Ordering::SeqCst);
                        return;
                    }

                    if last_app_hash != 0 {
                        crate::LAST_APP_SET_HASH.store(0, Ordering::SeqCst);
                    }
                    monitor_state.last_text = normalized_text.clone();

                    // Update content hash so subsequent events with the same
                    // text content are deduped within the time window.
                    monitor_state.last_content_hash = current_content_hash;
                    monitor_state.last_process_time = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64;
                    snapshot = Some(Snapshot::Ready(ClipboardData::Text(normalized_text)));
                    // Text comes from the preflight cache, validated before
                    // reading any later formats.

                }
            }
        }
        if !still_current() { return; }
        if policy.privacy_enabled() {
            if matches!(snapshot, Some(Snapshot::Bitmap(_) | Snapshot::Ready(ClipboardData::Files(_) | ClipboardData::Image { .. }))) {
                if let Some(text) = preflight_text.map(DecodedText::into_string).filter(|text| !text.is_empty()) {
                    // Keep the text in the privacy pipeline even if it resembles an image URL.
                    snapshot = Some(Snapshot::Ready(ClipboardData::Text(text)));
                } else if has_rich_text_candidate_format() {
                    // An opaque companion HTML/RTF representation may carry text.
                    return;
                }
            }
        }
        if let Some(data) = snapshot.filter(|_| still_current()) {
            let size = match &data {
                Snapshot::Bitmap(image) => image.bytes.capacity(),
                Snapshot::Ready(ClipboardData::Image { data_url }) => data_url.capacity(),
                Snapshot::Ready(ClipboardData::Text(text)) => text.capacity(),
                Snapshot::Ready(ClipboardData::RichText { text, html }) => text.capacity().saturating_add(html.capacity()),
                Snapshot::Ready(ClipboardData::Files(paths)) => paths.iter().map(String::capacity).sum(),
            }.saturating_add(monitor_state.last_text.capacity())
             .saturating_add(repeated_file.as_ref().map_or(0, String::capacity))
             .saturating_add(policy.bytes())
             .saturating_add(source_snapshot.app_name.capacity())
             .saturating_add(source_snapshot.process_path.as_ref().map_or(0, String::capacity));
            if size > QUEUE_BYTES {
                app.host.publish(crate::Event::CaptureStatus(Some("剪贴板内容超过采集大小限制。".into())));
                return;
            }
            let (used, ready) = &*budget;
            let Ok(used) = used.lock() else { return; };
            let Ok(mut used) = ready.wait_while(used, |used| *used > QUEUE_BYTES - size) else { return; };
            *used += size;
            drop(used);
            monitor_state.last_seq = current_seq;
            if !matches!(data, Snapshot::Bitmap(_) | Snapshot::Ready(ClipboardData::Image { .. })) {
                monitor_state.last_image_hash = 0;
            }
            let bytes = Bytes(budget.clone(), size);
            if send.send((permit, data, source_snapshot, now as i64, policy, repeated_file, monitor_state, bytes)).is_err() {
                app.host.publish(crate::Event::CaptureStatus(Some("剪贴板写入线程已停止。".into())));
            }
        }
    }, move |status| host.publish(crate::Event::CaptureStatus(status)));
}

#[cfg(not(target_os = "windows"))]
pub fn start_clipboard_monitor(core: crate::Core) {
    use std::hash::{Hash, Hasher};
    use std::sync::{Arc, Mutex};

    struct MonitorState {
        last_content_hash: u64,
        last_process_time: u64,
    }

    let state = Arc::new(Mutex::new(MonitorState {
        last_content_hash: 0,
        last_process_time: 0,
    }));
    let app_clone = core.clone();
    let state_lock = state.clone();

    crate::services::clipboard_listener::listen_clipboard(Arc::new(move || {
        if crate::CLIPBOARD_MONITOR_PAUSED.load(Ordering::Relaxed) {
            return;
        }

        // Clipboard owners may publish formats in multiple steps. A short delay
        // avoids taking a partial snapshot without adding noticeable latency.
        std::thread::sleep(std::time::Duration::from_millis(40));

        let app = app_clone.clone();
        let mut clipboard = match Clipboard::new() {
            Ok(value) => value,
            Err(error) => {
                eprintln!("[WARN] Failed to open clipboard after change: {error}");
                return;
            }
        };
        let source_snapshot =
            crate::infrastructure::windows_api::window_tracker::get_clipboard_source_app_info();
        let settings = &app.settings;

        let files = clipboard
            .get()
            .file_list()
            .ok()
            .filter(|paths| !paths.is_empty());
        let text = clipboard
            .get_text()
            .ok()
            .map(|value| normalize_clipboard_plain_text(&value))
            .filter(|value| !value.trim().is_empty());
        let html = if settings.capture_rich_text.load(Ordering::Relaxed) {
            use clipboard_rs::{Clipboard as _, ClipboardContext};
            ClipboardContext::new()
                .ok()
                .and_then(|context| context.get_html().ok())
                .filter(|value| !value.trim().is_empty())
        } else {
            None
        };
        let image = clipboard.get_image().ok();

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let mut monitor_state = match state_lock.lock() {
            Ok(value) => value,
            Err(error) => error.into_inner(),
        };

        let mut process_hash = |hash: u64| {
            if hash != 0
                && hash == monitor_state.last_content_hash
                && now.saturating_sub(monitor_state.last_process_time) < 750
            {
                return false;
            }
            monitor_state.last_content_hash = hash;
            monitor_state.last_process_time = now;
            true
        };

        if let Some(paths) = files {
            let display_paths: Vec<String> = paths
                .into_iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect();
            let content = display_paths.join("\n");
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            "files".hash(&mut hasher);
            content.hash(&mut hasher);
            let hash = hasher.finish();

            if process_hash(hash)
                && settings.capture_files.load(Ordering::Relaxed)
                && !is_recent_self_copy(calc_text_hash(&content))
            {
                process_new_entry(
                    &app,
                    ClipboardData::Files(display_paths),
                    None,
                    Some(source_snapshot),
                );
            }
            return;
        }

        if let (Some(text), Some(html)) = (text.as_ref(), html.as_ref()) {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            "rich_text".hash(&mut hasher);
            text.hash(&mut hasher);
            html.hash(&mut hasher);
            let hash = hasher.finish();

            if process_hash(hash) && !is_recent_self_copy(calc_text_hash(text)) {
                process_new_entry(
                    &app,
                    ClipboardData::RichText {
                        text: text.clone(),
                        html: html.clone(),
                    },
                    None,
                    Some(source_snapshot),
                );
            }
            return;
        }

        if let Some(image) = image {
            let raw_bytes = image.bytes.into_owned();
            let mut raw_hasher = std::collections::hash_map::DefaultHasher::new();
            raw_bytes.hash(&mut raw_hasher);
            let raw_hash = raw_hasher.finish();
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            "image".hash(&mut hasher);
            image.width.hash(&mut hasher);
            image.height.hash(&mut hasher);
            raw_bytes.hash(&mut hasher);
            let hash = hasher.finish();
            let visual_hash =
                calc_image_hash_from_rgba(image.width as u32, image.height as u32, &raw_bytes)
                    .unwrap_or(hash as i64) as u64;

            if process_hash(hash) {
                if should_ignore_recent_image_echo(raw_hash, visual_hash) {
                    clear_recent_image_echo_state();
                } else if let Some(buffer) =
                    image::RgbaImage::from_raw(image.width as u32, image.height as u32, raw_bytes)
                {
                    let mut png = Vec::new();
                    if buffer
                        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                        .is_ok()
                    {
                        process_new_entry(
                            &app,
                            ClipboardData::Image {
                                data_url: format!(
                                    "data:image/png;base64,{}",
                                    base64::engine::general_purpose::STANDARD.encode(png)
                                ),
                            },
                            None,
                            Some(source_snapshot),
                        );
                    }
                }
            }
            return;
        }

        if let Some(text) = text {
            let hash = calc_text_hash(&text);
            if process_hash(hash) && !is_recent_self_copy(hash) {
                process_new_entry(&app, ClipboardData::Text(text), None, Some(source_snapshot));
            }
        }
    }));
}

#[cfg(not(target_os = "windows"))]
fn is_recent_self_copy(hash: u64) -> bool {
    let last_hash = crate::LAST_APP_SET_HASH.load(Ordering::SeqCst);
    let last_hash_alt = crate::LAST_APP_SET_HASH_ALT.load(Ordering::SeqCst);
    let last_time = crate::LAST_APP_SET_TIMESTAMP.load(Ordering::SeqCst);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let is_echo = last_hash != 0
        && (hash == last_hash || hash == last_hash_alt)
        && now.saturating_sub(last_time) < 10;
    if is_echo {
        crate::LAST_APP_SET_HASH.store(0, Ordering::SeqCst);
        crate::LAST_APP_SET_HASH_ALT.store(0, Ordering::SeqCst);
    }
    is_echo
}

pub use pipeline::{ClipboardData, ClipboardPipeline, PipelineContext};
pub use utils::{
    attach_rich_image_fallback, attach_rich_named_formats, build_clipboard_text_fingerprint,
    build_entry_preview, derive_rich_text_content, extract_animated_image_data_url_from_html,
    extract_animated_image_data_url_from_text, extract_first_image_data_url_from_html,
    parse_cf_html, repair_html_fragment, split_rich_html_and_image_fallback,
    split_rich_html_and_named_formats, strip_sync_rich_markers, truncate_html_for_preview,
};

/// Apply the same built-in privacy detectors to public index candidates.
/// Custom expressions are compiled once per index policy, outside the DB lock.
pub(crate) fn indexable_text(text: &str, kinds: &[String]) -> bool {
    privacy_scan_complete(text) && !contains_sensitive_info(text, kinds, &[])
}

/// Evaluate only the submitted draft. The response does not echo the sample
/// or the expressions, even when the input is classified as sensitive.
pub fn preview_privacy(kinds: &str, rules: &str, sample: &str) -> crate::error::AppResult<String> {
    use crate::error::AppError;
    if sample.is_empty() || sample.len() > 8192 || kinds.len() > 1024 {
        return Err(AppError::Validation("请填写 8 KiB 以内的预览样本并检查识别类型。".into()));
    }
    let kinds = kinds.split(',').map(str::trim).filter(|k| !k.is_empty()).map(str::to_owned).collect::<Vec<_>>();
    super::settings::check_privacy_kinds(&kinds)?;
    let custom = super::settings::checked_privacy_rules(rules)?;
    if !privacy_scan_complete(sample) {
        Ok("无法完整检查样本，开启隐私保护时仅保留在本次会话。".into())
    } else if contains_sensitive_info(sample, &kinds, &custom) {
        Ok("命中所选类型或自定义正则，开启隐私保护时会标为敏感。".into())
    } else {
        Ok("当前草稿未命中此样本。清洗后的内容仍会单独核对。".into())
    }
}

/// Scan a manual edit without holding a database or session lock. The writer
/// checks the returned generation again after acquiring its storage lock.
pub(crate) fn scan_text_edit(core: &crate::Core, text: &str) -> Option<u64> {
    let settings = &core.settings;
    let (generation, kinds, rules) = {
        let generation = settings.capture_generation.read().ok()?;
        if !settings.privacy_protection.load(Ordering::Relaxed) { return Some(*generation); }
        let kinds = settings.privacy_protection_kinds.lock().ok()?.clone();
        let rules = settings.privacy_protection_custom_rules.lock().ok()?.clone();
        (*generation, kinds, rules)
    };
    (privacy_scan_complete(text) && rules.iter().all(|rule| regex::Regex::new(rule).is_ok())
        && !contains_sensitive_info(text, &kinds, &rules)).then_some(generation)
}

/// Store typed cloud data without consulting the clipboard or dereferencing
/// any path supplied by another device. A matched row is never overwritten.
pub(crate) fn import_sync_entry(
    core: &crate::Core,
    kind: &str,
    content: &str,
    html: Option<&str>,
    tags: &[String],
) -> crate::error::AppResult<Option<(i64, bool)>> {
    use crate::database;
    use crate::domain::models::{CLOUD_MANAGED_IMAGE_SOURCE, CLOUD_SYNC_SOURCE};
    use crate::error::AppError;
    use rusqlite::OptionalExtension;

    const MAX_SYNC_TEXT: usize = 24 * 1024 * 1024;
    if content.trim().is_empty() || database::has_sensitive_tag(tags)
        || !crate::domain::models::sync_html_matches(kind, html)
        || !matches!(kind, "text" | "code" | "url" | "rich_text" | "file" | "video" | "image")
        || (kind != "image" && content.len() > MAX_SYNC_TEXT)
        || html.is_some_and(|html| html.len() > MAX_SYNC_TEXT)
        || std::iter::once(content).chain(html).any(|text| {
            ["dpapi:", "enc:"].iter().any(|prefix| text.trim_start().get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix)))
        })
    {
        return Ok(None);
    }
    let _capture = core.begin_capture().ok_or_else(|| AppError::Validation("剪贴板正在停止，稍后再同步。".into()))?;
    let html = html.filter(|_| kind == "rich_text").and_then(utils::strip_sync_rich_markers);
    let (generation, policy) = {
        let generation = core.settings.capture_generation.read().map_err(|err| AppError::Internal(err.to_string()))?;
        (*generation, pipeline::CapturePolicy::read(core, *generation))
    };
    if !policy.accepts_sync_payload(kind, content, html.as_deref()) {
        return Ok(None);
    }
    let hash = if kind == "image" {
        let Some(hash) = database::sync_inline_image_hash(content) else { return Ok(None); };
        hash
    } else {
        database::calc_text_hash(content) as i64
    };
    let current = || {
        if core.settings.capture_notice_generation.load(Ordering::Acquire) != generation {
            return Err(AppError::Validation("采集隐私设置已更改，稍后再同步。".into()));
        }
        Ok(())
    };
    let duplicate = |conn: &rusqlite::Connection| -> crate::error::AppResult<bool> {
        current()?;
        Ok(conn.query_row(
            "SELECT id FROM clipboard_history WHERE content_type = ?1
               AND (content_hash = ?2 OR content = ?3)
               AND NOT (content_type = 'image' AND source_app = ?4 AND content NOT LIKE 'data:image/%')
             LIMIT 1",
            rusqlite::params![kind, hash, content, CLOUD_SYNC_SOURCE], |row| row.get::<_, i64>(0),
        ).optional()?.is_some())
    };
    // Keep a no-delete/no-write handle across the commit. An incoming
    // duplicate or a changed policy drops only this operation's own stage.
    let mut staged_image = if kind == "image" {
        {
            let conn = core.db.conn.lock().map_err(|_| AppError::Database("历史库暂不可用。".into()))?;
            if duplicate(&conn)? { return Ok(Some((hash, false))); }
        }
        let data_dir = core.data_dir.0.lock().map_err(|_| AppError::Internal("数据目录不可用。".into()))?.clone();
        Some(database::stage_image_file(content, &data_dir)
            .ok_or_else(|| AppError::Validation("无法保存同步图片到托管附件目录，稍后可重试。".into()))?)
    } else {
        None
    };
    let stored_content = match &staged_image {
        Some(image) => image.path.to_str().ok_or_else(|| AppError::Validation("同步图片附件路径无效。".into()))?,
        None => content,
    };
    let entry = database::ClipboardEntry {
        id: 0,
        content_type: kind.into(),
        content: stored_content.into(),
        preview: build_entry_preview(kind, content, html.as_deref()),
        html_content: html,
        source_app: if staged_image.is_some() { CLOUD_MANAGED_IMAGE_SOURCE } else { CLOUD_SYNC_SOURCE }.into(),
        source_app_path: None,
        timestamp: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64,
        is_pinned: false,
        tags: Vec::new(),
        use_count: 0,
        is_external: staged_image.is_some(),
        pinned_order: 0,
        file_preview_exists: staged_image.is_some(),
    };
    let mut conn = core.db.conn.lock().map_err(|_| AppError::Database("历史库暂不可用。".into()))?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if duplicate(&tx)? { return Ok(Some((hash, false))); }
    core.db.repo.save_with_verified_hash(&tx, &entry, None, hash)?;
    tx.commit()?;
    drop(conn);
    if let Some(image) = staged_image.as_mut() { image.keep(); }
    drop(staged_image);
    core.host.publish(crate::Event::ClipboardChanged);
    Ok(Some((hash, true)))
}

pub(crate) const CODE_SOURCE: &str = "MQTT 验证码";

impl crate::database::ClipboardEntry {
    /// Presentation hint only. Only the private session slot can authorize input.
    pub fn is_code_placeholder(&self) -> bool {
        self.id < 0 && self.source_app == CODE_SOURCE && self.content.is_empty()
    }
}

/// Deliberately bypass ordinary capture, stale clipboard markers, history
/// deduplication, sequential queues and sync. Only one code can be live.
impl crate::Core {
    pub fn receive_code(
        &self, code: String, connected: std::sync::Arc<std::sync::atomic::AtomicBool>,
        unused: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> crate::error::AppResult<i64> {
        use crate::error::AppError;
        let _write = self.begin_capture().ok_or_else(|| AppError::Validation("正在退出。".into()))?;
        if !(4..=8).contains(&code.len()) || !code.bytes().all(|v| v.is_ascii_digit()) {
            return Err(AppError::Validation("验证码格式无效。".into()));
        }
        let timestamp = chrono::Utc::now().timestamp_millis();
        let id = pipeline::session_id(timestamp);
        let entry = crate::database::ClipboardEntry {
            id, content_type: "text".into(), content: String::new(), html_content: None, timestamp,
            preview: "验证码 · 点击粘贴".into(), source_app: CODE_SOURCE.into(), source_app_path: None,
            tags: vec!["sensitive".into()], is_external: false, is_pinned: false,
            use_count: 0, pinned_order: 0, file_preview_exists: false,
        };
        {
            let mut session = self.session.0.lock().map_err(|_| AppError::Internal("会话列表不可用。".into()))?;
            if !connected.load(Ordering::Acquire) || !unused.load(Ordering::Acquire) {
                return Err(AppError::Validation("订阅已变更。".into()));
            }
            if let Some(index) = session.iter().position(|e| session.code.as_ref().is_some_and(|c| c.id == e.id)) {
                if let Some(old) = session.remove(index) { self.host.publish(crate::Event::ClipboardRemoved(old.id)); }
            }
            if session.len() >= 500 { return Err(AppError::Validation("会话列表已满，未接收验证码。".into())); }
            session.push_back(entry.clone());
            session.mark_privacy_pending(id);
            session.code = Some(crate::app_state::SessionCode {
                id, digits: code, connected, unused,
                expires: std::time::Instant::now() + std::time::Duration::from_secs(300),
            });
            self.host.publish(crate::Event::ClipboardUpdated(entry));
        }
        Ok(id)
    }

    pub fn expire_code(&self, id: i64) {
        if let Ok(mut session) = self.session.0.lock() {
            if !session.code.as_ref().is_some_and(|c| c.id == id) { return; }
            if let Some(index) = session.iter().position(|e| e.id == id) {
                session.remove(index);
                self.host.publish(crate::Event::ClipboardRemoved(id));
            }
        }
    }
}

pub fn process_new_entry(
    core: &crate::Core,
    data: ClipboardData,
    source_override: Option<String>,
    source_snapshot: Option<crate::infrastructure::windows_api::window_tracker::ActiveAppInfo>,
) {
    let Some(_capture) = core.begin_capture() else { return; };
    let source = source_override.map(|app_name| crate::infrastructure::windows_api::window_tracker::ActiveAppInfo {
        app_name,
        process_path: None,
    }).or(source_snapshot);
    run_capture(core, data, source, None);
}

static HISTORY_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn invalidate_capture_dedup() {
    HISTORY_REVISION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

fn run_capture(
    core: &crate::Core,
    data: ClipboardData,
    source: Option<crate::infrastructure::windows_api::window_tracker::ActiveAppInfo>,
    admitted: Option<(i64, pipeline::CapturePolicy)>,
) -> bool {
    let mut ctx = PipelineContext::new(core.clone(), data, source);
    if let Some((timestamp, policy)) = admitted {
        ctx.timestamp = timestamp;
        ctx.apply_captured_policy(policy);
    }

    let pipeline = ClipboardPipeline::new();
    pipeline.execute(&mut ctx);
    ctx.stored
}

#[cfg(test)]
mod tests {
    use super::{
        file_clipboard_data, is_gif_payload, is_snipping_tool_source, is_wps_writer_source,
        resolve_animated_image_fallback, should_capture_file_entries,
        should_prefer_image_over_rich_text, single_gif_file_data_url, ClipboardData,
    };
    use crate::infrastructure::windows_api::window_tracker::ActiveAppInfo;

    #[test]
    fn detects_snipping_tool_by_process_name() {
        let source = ActiveAppInfo {
            app_name: "SnippingTool.exe".to_string(),
            process_path: Some(r"C:\Windows\System32\SnippingTool.exe".to_string()),
        };

        assert!(is_snipping_tool_source(&source));
    }

    #[test]
    fn detects_legacy_screen_sketch_source() {
        let source = ActiveAppInfo {
            app_name: "ApplicationFrameHost.exe".to_string(),
            process_path: Some(
                r"C:\Program Files\WindowsApps\Microsoft.ScreenSketch_2022.2405.32.0_x64__8wekyb3d8bbwe\ScreenSketch.exe"
                    .to_string(),
            ),
        };

        assert!(is_snipping_tool_source(&source));
    }

    #[test]
    fn ignores_normal_apps() {
        let source = ActiveAppInfo {
            app_name: "WINWORD.EXE".to_string(),
            process_path: Some(
                r"C:\Program Files\Microsoft Office\root\Office16\WINWORD.EXE".to_string(),
            ),
        };

        assert!(!is_snipping_tool_source(&source));
    }

    #[test]
    fn file_capture_follows_setting_when_disabled() {
        assert!(!should_capture_file_entries(false));
    }

    #[test]
    fn file_capture_follows_setting_when_enabled() {
        assert!(should_capture_file_entries(true));
    }

    #[test]
    fn gif_payload_requires_a_real_gif_signature() {
        assert!(is_gif_payload(b"GIF89a\x01"));
        assert!(is_gif_payload(b"GIF87a\x01"));
        assert!(!is_gif_payload(b"https://example.test/image.gif"));
        assert!(!is_gif_payload(b"GIF89a"));
    }

    #[test]
    fn prefers_image_when_html_contains_animated_gif() {
        let html = r#"<div><img src="https://cdn.example/a.gif"></div>"#;
        assert!(should_prefer_image_over_rich_text(
            "https://cdn.example/a.gif",
            html,
            false,
            true,
            false,
            || panic!("an existing GIF must not trigger bitmap rendering"),
        ));
        assert!(should_prefer_image_over_rich_text(
            "",
            html,
            false,
            true,
            false,
            || panic!("an existing GIF must not trigger bitmap rendering"),
        ));
    }

    #[test]
    fn keeps_rich_text_for_office_sources_even_with_gif_fallback() {
        for has_gif in [false, true] {
            for text in ["", "caption"] {
                assert!(!should_prefer_image_over_rich_text(
                    text,
                    r#"<img src="a.gif">"#,
                    false,
                    has_gif,
                    true,
                    || panic!("Office/WPS must not be asked to render a bitmap"),
                ));
            }
        }
    }

    #[test]
    fn prefers_image_for_empty_text_raster_copies() {
        let reads = std::cell::Cell::new(0);
        assert!(should_prefer_image_over_rich_text(
            "", "", false, false, false,
            || {
                reads.set(reads.get() + 1);
                true
            },
        ));
        assert_eq!(reads.get(), 1);
        assert!(!should_prefer_image_over_rich_text(
            "hello",
            "<p>hello</p>",
            false,
            false,
            false,
            || panic!("plain text must not require a bitmap probe"),
        ));
    }

    #[test]
    fn keeps_mixed_html_even_when_it_contains_a_gif() {
        for (text, html) in [
            ("正文", r#"<p>正文</p><img src="a.gif">"#),
            ("", r#"<p>正文</p><img src="a.gif">"#),
            ("", r#"<img src="a.gif"><img src="b.png">"#),
            (
                "链接",
                r#"<a href="https://example.test">链接</a><img src="a.gif">"#,
            ),
            ("caption", r#"<img src="a.gif">"#),
            (
                "https://example.test/other",
                r#"<img src="https://cdn.example/a.gif">"#,
            ),
        ] {
            assert!(
                !should_prefer_image_over_rich_text(text, html, false, true, false, || {
                    panic!("mixed content must not require a bitmap probe")
                }),
                "must preserve text={text:?}, html={html}",
            );
        }
    }

    #[test]
    fn standalone_image_allows_escaped_url_metadata() {
        assert!(should_prefer_image_over_rich_text(
            "https://cdn.example/a.gif?x=1&y=2",
            r#"<div><IMG SRC="https://cdn.example/a.gif?x=1&amp;y=2"></div>"#,
            false,
            true,
            false,
            || panic!("GIF already available"),
        ));
    }

    #[test]
    fn animated_image_fallback_reuses_all_frames_without_refetching() {
        use base64::Engine;
        use image::{AnimationDecoder, Frame, Rgba, RgbaImage};

        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            for color in [[255, 0, 0, 255], [0, 0, 255, 255]] {
                encoder
                    .encode_frame(Frame::new(RgbaImage::from_pixel(2, 2, Rgba(color))))
                    .unwrap();
            }
        }
        let data_url = format!(
            "data:image/gif;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&bytes),
        );
        let html = format!(r#"<img src="{data_url}">"#);
        let recovered = super::extract_animated_image_data_url_from_html(&html).unwrap();
        let resolved = resolve_animated_image_fallback(
            Some(Some(recovered)),
            || panic!("already recovered HTML must not be fetched again"),
            || panic!("already recovered GIF must not probe text"),
        )
        .unwrap();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(resolved.split_once(',').unwrap().1)
            .unwrap();
        assert_eq!(decoded, bytes);
        let frames = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(decoded))
            .unwrap()
            .into_frames()
            .collect_frames()
            .unwrap();
        assert_eq!(frames.len(), 2);
        assert_ne!(frames[0].buffer(), frames[1].buffer());
    }

    #[test]
    fn animated_image_fallback_does_not_repeat_a_failed_html_probe() {
        assert_eq!(
            resolve_animated_image_fallback(
                Some(None),
                || panic!("a failed HTML probe is cached too"),
                || Some("text fallback".to_string()),
            )
            .as_deref(),
            Some("text fallback"),
        );
    }

    #[test]
    fn animated_image_fallback_probes_html_only_when_not_cached() {
        let html_reads = std::cell::Cell::new(0);
        let text_reads = std::cell::Cell::new(0);
        let resolved = resolve_animated_image_fallback(
            None,
            || {
                html_reads.set(html_reads.get() + 1);
                None
            },
            || {
                text_reads.set(text_reads.get() + 1);
                None
            },
        );
        assert!(resolved.is_none());
        assert_eq!(html_reads.get(), 1);
        assert_eq!(text_reads.get(), 1);
    }

    #[test]
    fn single_gif_file_data_url_reads_gif_bytes() {
        let dir = std::env::temp_dir().join(format!(
            "tiez_gif_hdrop_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.gif");
        // Minimal GIF89a header + one extra byte so the signature check passes.
        let gif_bytes = b"GIF89a\x01";
        std::fs::write(&path, gif_bytes).unwrap();

        let data_url = single_gif_file_data_url(&[path.to_string_lossy().into_owned()]).unwrap();
        assert!(data_url.starts_with("data:image/gif;base64,"));
        assert!(single_gif_file_data_url(&[path.to_string_lossy().into_owned(), "x".into()]).is_none());
        assert!(single_gif_file_data_url(&[dir.join("nope.png").to_string_lossy().into_owned()]).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn qq_mislabeled_gif_preserves_all_frames_with_file_capture_on_and_off() {
        use base64::Engine;
        use image::{AnimationDecoder, Frame, Rgba, RgbaImage};

        let dir = std::env::temp_dir().join(format!(
            "tiez_qq_gif_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut gif_bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif_bytes);
            encoder
                .set_repeat(image::codecs::gif::Repeat::Infinite)
                .unwrap();
            for color in [
                [255, 0, 0, 255],
                [0, 255, 0, 255],
                [0, 0, 255, 255],
                [255, 255, 0, 255],
            ] {
                encoder
                    .encode_frame(Frame::new(RgbaImage::from_pixel(2, 2, Rgba(color))))
                    .unwrap();
            }
        }

        for name in ["qq-cache.jpg", "qq-cache.png", "sample.GIF", "no-extension"] {
            let source = dir.join(name);
            std::fs::write(&source, &gif_bytes).unwrap();
            for capture_files in [false, true] {
                let data = file_clipboard_data(
                    vec![source.to_string_lossy().into_owned()],
                    capture_files,
                )
                .unwrap();
                let ClipboardData::Image { data_url } = data else {
                    panic!("GIF must bypass still-image conversion: {name}, {capture_files}");
                };
                assert!(data_url.starts_with("data:image/gif;base64,"));
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(data_url.split_once(',').unwrap().1)
                    .unwrap();
                assert_eq!(decoded, gif_bytes);
                let frames = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(decoded))
                    .unwrap()
                    .into_frames()
                    .collect_frames()
                    .unwrap();
                assert_eq!(frames.len(), 4);
                assert_ne!(frames[0].buffer(), frames[1].buffer());

                let stored = crate::database::save_image_to_file(&data_url, &dir).unwrap();
                assert_eq!(std::path::Path::new(&stored).extension().unwrap(), "gif");
                assert_eq!(std::fs::read(stored).unwrap(), gif_bytes);
            }
        }

        // Ordinary files, including files merely named .gif, must still obey
        // capture-files. A multi-file selection must not lose its other files.
        let png = dir.join("still.png");
        RgbaImage::from_pixel(2, 2, Rgba([0, 0, 0, 255]))
            .save(&png)
            .unwrap();
        let fake_gif = dir.join("fake.gif");
        std::fs::copy(&png, &fake_gif).unwrap();
        let short = dir.join("short.gif");
        std::fs::write(&short, b"GIF89a").unwrap();
        for files in [
            vec![png.to_string_lossy().into_owned()],
            vec![fake_gif.to_string_lossy().into_owned()],
            vec![short.to_string_lossy().into_owned()],
            vec![dir.join("missing.gif").to_string_lossy().into_owned()],
            vec![dir.to_string_lossy().into_owned()],
            vec![
                dir.join("qq-cache.jpg").to_string_lossy().into_owned(),
                png.to_string_lossy().into_owned(),
            ],
        ] {
            assert!(file_clipboard_data(files.clone(), false).is_none());
            let Some(ClipboardData::Files(preserved)) = file_clipboard_data(files.clone(), true)
            else {
                panic!("ordinary files must retain the existing file pipeline");
            };
            assert_eq!(preserved, files);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn decode_hex(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    fn two_frame_animated_webp() -> Vec<u8> {
        decode_hex("52494646ca00000057454250565038580a00000002000000010000010000414e494d06000000000000000000414e4d464a0000000000000000000100000100005000000256503820320000003001009d012a0200020001402625a000037000fef2eb7ffff9b03ff6f3ff047a01ffffd2e0fffe9707fff4b83ff4a4000000414e4d464c0000000000000000000100000100005000000056503820340000003401009d012a0200020000002625a000037000fee9221ffff79f3fffb9f3fffb9f3fe8cfffff29fbfff238ffff238ffe50200000")
    }

    fn static_webp() -> Vec<u8> {
        decode_hex("524946463a00000057454250565038202e0000009001009d012a0200020001402625a00274ba00039800fefb55e3ffa5c1ffd2e0ffe9707fe9707f1bb2ce1ba40000")
    }

    #[test]
    fn mislabeled_animated_webp_preserves_bytes_with_file_capture_on_and_off() {
        use base64::Engine;

        let dir = std::env::temp_dir().join(format!(
            "tiez_webp_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let webp_bytes = two_frame_animated_webp();
        assert_eq!(webp_bytes.windows(4).filter(|w| *w == b"ANMF").count(), 2);

        for name in ["sticker.webp", "cache.jpg", "cache.png", "no-extension"] {
            let source = dir.join(name);
            std::fs::write(&source, &webp_bytes).unwrap();
            for capture_files in [false, true] {
                let data = file_clipboard_data(
                    vec![source.to_string_lossy().into_owned()],
                    capture_files,
                )
                .unwrap();
                let ClipboardData::Image { data_url } = data else {
                    panic!("animated WebP must bypass still-image conversion: {name}, {capture_files}");
                };
                assert!(data_url.starts_with("data:image/webp;base64,"));
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(data_url.split_once(',').unwrap().1)
                    .unwrap();
                assert_eq!(decoded, webp_bytes);

                let stored = crate::database::save_image_to_file(&data_url, &dir).unwrap();
                assert_eq!(std::path::Path::new(&stored).extension().unwrap(), "webp");
                assert_eq!(std::fs::read(stored).unwrap(), webp_bytes);
            }
        }

        let still = dir.join("still.webp");
        std::fs::write(&still, static_webp()).unwrap();
        for files in [
            vec![still.to_string_lossy().into_owned()],
            vec![
                dir.join("sticker.webp").to_string_lossy().into_owned(),
                still.to_string_lossy().into_owned(),
            ],
        ] {
            assert!(file_clipboard_data(files.clone(), false).is_none());
            let Some(ClipboardData::Files(preserved)) = file_clipboard_data(files.clone(), true)
            else {
                panic!("static WebP must retain the existing file pipeline");
            };
            assert_eq!(preserved, files);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_wps_writer_without_treating_spreadsheet_as_writer() {
        let writer = ActiveAppInfo {
            app_name: "WPS Office".to_string(),
            process_path: Some(r"C:\Program Files\Kingsoft\WPS Office\wps.exe".to_string()),
        };
        let spreadsheet = ActiveAppInfo {
            app_name: "WPS Spreadsheets".to_string(),
            process_path: Some(r"C:\Program Files\Kingsoft\WPS Office\et.exe".to_string()),
        };

        assert!(is_wps_writer_source(&writer));
        assert!(!is_wps_writer_source(&spreadsheet));
    }
}
    #[test]
    fn file_only_clipboards_have_distinct_preflight_hashes() {
        let first = vec![r"C:\files\a.txt".to_string()];
        let second = vec![r"C:\files\b.txt".to_string()];
        let first_hash = clipboard_preflight_hash(None, None, Some(&first));
        assert!(first_hash.is_some());
        assert_ne!(first_hash, clipboard_preflight_hash(None, None, Some(&second)));
        assert_eq!(first_hash, clipboard_preflight_hash(None, None, Some(&first)));
        assert_eq!(clipboard_preflight_hash(None, None, None), None);
        assert_eq!(clipboard_preflight_hash(None, None, Some(&[])), None);
    }

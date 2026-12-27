use crate::domain::models::ClipboardEntry;
#[cfg(test)]
use crate::services::local_image_resource::{clipboard_image_roots, read_local_image};
use base64::{engine::general_purpose, Engine as _};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
#[cfg(test)]
use urlencoding::decode;

const HTML_PREVIEW_MAX_CHARS: usize = 5000;
const HTML_PREVIEW_MAX_ROWS: usize = 10;
const HTML_TRUNCATION_SUFFIX: &str = "... [HTML Truncated]";
const TEXT_PREVIEW_MAX_CHARS: usize = 500;
const TEXT_PREVIEW_TRUNCATED_CHARS: usize = TEXT_PREVIEW_MAX_CHARS - 3;
const RICH_TEXT_PREVIEW_FALLBACK: &str = "[Rich Text Content]";
pub const RICH_IMAGE_FALLBACK_PREFIX: &str = "<!--TIEZ_RICH_IMAGE:";
pub const RICH_IMAGE_FALLBACK_SUFFIX: &str = "-->";
pub const RICH_NAMED_FORMATS_PREFIX: &str = "<!--TIEZ_RICH_FORMATS:";
pub const RICH_NAMED_FORMATS_SUFFIX: &str = "-->";
const LOCAL_IMAGE_MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct StoredNamedClipboardFormat {
    name: String,
    data_base64: String,
}

#[cfg(test)]
fn normalize_image_ext(ext: &str) -> Option<&'static str> {
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some("png"),
        "jpg" | "jpeg" => Some("jpg"),
        "gif" => Some("gif"),
        "webp" => Some("webp"),
        "bmp" => Some("bmp"),
        _ => None,
    }
}

pub(crate) fn is_gif_signature(data: &[u8]) -> bool {
    data.len() > 6 && (data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a"))
}

pub(crate) fn is_webp_payload(data: &[u8]) -> bool {
    data.len() >= 12 && data.starts_with(b"RIFF") && data[8..12] == *b"WEBP"
}

/// True for extended WebP with the animation flag, or an ANIM/ANMF chunk.
/// Simple `VP8 `/`VP8L` files are still images and must keep the PNG fallback.
pub fn is_animated_webp_payload(data: &[u8]) -> bool {
    if !is_webp_payload(data) {
        return false;
    }
    let mut offset = 12usize;
    while offset.saturating_add(8) <= data.len() {
        let chunk = &data[offset..offset + 4];
        let size = u32::from_le_bytes(data[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let payload_start = offset + 8;
        if chunk == b"VP8X" {
            return payload_start < data.len() && data[payload_start] & 0x02 != 0;
        }
        if chunk == b"ANIM" || chunk == b"ANMF" {
            return true;
        }
        if chunk == b"VP8 " || chunk == b"VP8L" {
            return false;
        }
        let padded = size + (size & 1);
        if padded == 0 {
            break;
        }
        offset = match payload_start.checked_add(padded) {
            Some(next) => next,
            None => break,
        };
    }
    false
}

fn image_mime_by_ext(ext: &str) -> &'static str {
    match ext {
        "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => "image/png",
    }
}

fn animated_image_data_url_from_bytes(bytes: &[u8]) -> Option<String> {
    let ext = if is_gif_signature(bytes) {
        "gif"
    } else if is_animated_webp_payload(bytes) {
        "webp"
    } else {
        return None;
    };

    let b64 = general_purpose::STANDARD.encode(bytes);
    Some(format!("data:{};base64,{}", image_mime_by_ext(ext), b64))
}

// Clipboard notifications may contain URLs or receiver-local paths. Only
// materialize animation bytes that are already part of the clipboard payload.
fn resolve_inline_animation(src: &str) -> Option<String> {
    let (header, payload) = src.trim().split_once(',')?;
    if !header.starts_with("data:image/") || !header.ends_with(";base64")
        || header.len() > 64 || payload.len() > LOCAL_IMAGE_MAX_BYTES.div_ceil(3) * 4
    {
        return None;
    }
    let bytes = general_purpose::STANDARD.decode(payload).ok()?;
    if bytes.len() > LOCAL_IMAGE_MAX_BYTES { return None; }
    crate::database::bounded_image_format(&bytes)?;
    animated_image_data_url_from_bytes(&bytes)
}

/// Only discard HTML when it represents a single image, not a copied selection.
pub(super) fn is_standalone_image_html(text: &str, html: &str) -> bool {
    if !derive_rich_text_content("", Some(html)).trim().is_empty() {
        return false;
    }

    static IMG_TAG_RE: OnceLock<Regex> = OnceLock::new();
    static SRC_ATTR_RE: OnceLock<Regex> = OnceLock::new();
    let img_tag_re = IMG_TAG_RE.get_or_init(|| Regex::new(r"(?is)<img\b[^>]*>").unwrap());
    let mut images = img_tag_re.find_iter(html);
    let Some(image) = images.next() else {
        return false;
    };
    if images.next().is_some() {
        return false;
    }

    let text = text.trim();
    if text.is_empty() {
        return true;
    }
    // Browsers can supply the image URL as plain text alongside an image-only
    // HTML fragment. Do not treat arbitrary text (even another URL) as metadata.
    let src_attr_re = SRC_ATTR_RE.get_or_init(|| {
        Regex::new(r#"(?is)\s(?:src|data-src|data-original|data-actualsrc)\s*=\s*["']([^"']+)["']"#)
            .unwrap()
    });
    src_attr_re.captures_iter(image.as_str()).any(|caps| {
        caps.get(1)
            .map(|src| decode_basic_html_entities(src.as_str()).trim() == text)
            .unwrap_or(false)
    })
}

pub fn extract_animated_image_data_url_from_html(html: &str) -> Option<String> {
    if html.trim().is_empty() {
        return None;
    }

    static IMG_TAG_RE: OnceLock<Regex> = OnceLock::new();
    static IMG_ATTR_RE: OnceLock<Regex> = OnceLock::new();

    let img_tag_re = IMG_TAG_RE.get_or_init(|| Regex::new(r"(?is)<img\b[^>]*>").unwrap());
    let img_attr_re = IMG_ATTR_RE.get_or_init(|| {
        Regex::new(
            r#"(?is)(src|data-src|data-original|data-actualsrc|srcset)\s*=\s*["']([^"']+)["']"#,
        )
        .unwrap()
    });

    for tag in img_tag_re.find_iter(html) {
        for caps in img_attr_re.captures_iter(tag.as_str()) {
            let Some(raw_src) = caps.get(2).map(|m| m.as_str()) else {
                continue;
            };
            if let Some(data_url) = resolve_inline_animation(raw_src) {
                return Some(data_url);
            }
        }
    }

    None
}

pub fn extract_first_image_data_url_from_html(html: &str) -> Option<String> {
    if html.trim().is_empty() {
        return None;
    }

    static IMG_TAG_RE: OnceLock<Regex> = OnceLock::new();
    static IMG_ATTR_RE: OnceLock<Regex> = OnceLock::new();

    let img_tag_re = IMG_TAG_RE.get_or_init(|| Regex::new(r"(?is)<img\b[^>]*>").unwrap());
    let img_attr_re = IMG_ATTR_RE.get_or_init(|| {
        Regex::new(
            r#"(?is)(src|data-src|data-original|data-actualsrc|srcset)\s*=\s*["']([^"']+)["']"#,
        )
        .unwrap()
    });

    for tag in img_tag_re.find_iter(html) {
        for caps in img_attr_re.captures_iter(tag.as_str()) {
            let Some(raw_src) = caps.get(2).map(|m| m.as_str()) else {
                continue;
            };
            let candidate = raw_src.trim();
            if candidate.starts_with("data:image/")
                && candidate.len() <= crate::database::MAX_ENCODED_IMAGE_BYTES.div_ceil(3) * 4 + 64
            {
                return Some(candidate.to_owned());
            }
        }
    }

    None
}

pub fn extract_animated_image_data_url_from_text(text: &str) -> Option<String> {
    resolve_inline_animation(text)
}

#[cfg(test)]
fn save_image_bytes_to_attachments(
    bytes: &[u8],
    ext: &str,
    attachments_dir: &Path,
) -> Option<String> {
    let ext = normalize_image_ext(ext)?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    use std::hash::{Hash, Hasher};
    bytes.hash(&mut hasher);
    let hash = hasher.finish();

    let file_name = format!("img_{:x}.{}", hash, ext);
    let target = attachments_dir.join(file_name);
    if !target.exists() {
        std::fs::write(&target, bytes).ok()?;
    }
    let path = target.to_string_lossy().replace('\\', "/");
    if path.starts_with('/') {
        Some(format!("file://{}", path))
    } else {
        Some(format!("file:///{}", path))
    }
}

fn collapse_preview_whitespace(text: &str) -> String {
    static WHITESPACE_RE: OnceLock<Regex> = OnceLock::new();

    let normalized = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', " ");
    WHITESPACE_RE
        .get_or_init(|| Regex::new(r"\s+").unwrap())
        .replace_all(&normalized, " ")
        .trim()
        .to_string()
}

pub fn build_clipboard_text_fingerprint(
    content_type: &str,
    content: &str,
    html_content: Option<&str>,
) -> String {
    match content_type {
        "rich_text" => {
            collapse_preview_whitespace(&derive_rich_text_content(content, html_content))
        }
        "text" | "code" | "url" => normalize_clipboard_plain_text(content),
        _ => String::new(),
    }
}

fn collapse_line_whitespace(text: &str) -> String {
    static WHITESPACE_RE: OnceLock<Regex> = OnceLock::new();

    WHITESPACE_RE
        .get_or_init(|| Regex::new(r"[^\S\r\n]+").unwrap())
        .replace_all(text.trim(), " ")
        .trim()
        .to_string()
}

fn normalize_plain_text_layout(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = Vec::new();

    for raw_line in normalized.lines() {
        let line = collapse_line_whitespace(raw_line);
        if line.is_empty() {
            if !lines
                .last()
                .map(|last: &String| last.is_empty())
                .unwrap_or(false)
            {
                lines.push(String::new());
            }
        } else {
            lines.push(line);
        }
    }

    let start = lines
        .iter()
        .position(|line| !line.is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .map(|idx| idx + 1)
        .unwrap_or(start);

    lines[start..end].join("\n")
}

fn decode_basic_html_entities(text: &str) -> String {
    text.replace("&nbsp;", " ")
        .replace("&#160;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

fn is_office_style_definition_text(text: &str) -> bool {
    static OFFICE_STYLE_SIGNAL_RE: OnceLock<Regex> = OnceLock::new();

    let normalized = collapse_preview_whitespace(text);
    normalized.len() > 24
        && OFFICE_STYLE_SIGNAL_RE
            .get_or_init(|| {
                Regex::new(
                    r"(?is)(/\*\s*style definitions\s*\*/|mso-style-name|mso-style-noshow|mso-style-priority|mso-padding-alt|mso-para-margin|table\.mso|mso-|microsoftinternetexplorer\d*|documentnotspecified|wps office|office word|msonormal|mso normal|normal\s+\d+\s+false)"
                )
                .unwrap()
            })
            .is_match(&normalized)
}

fn strip_leading_office_metadata_text(text: &str) -> String {
    static OFFICE_METADATA_PREFIX_RE: OnceLock<Regex> = OnceLock::new();

    let normalized = normalize_plain_text_layout(text);
    if normalized.is_empty() {
        return normalized;
    }

    // This is already body text. Never dispatch it back to the CF_HTML parser.
    let lower = normalized.to_ascii_lowercase();
    if !(lower.contains("microsoftinternetexplorer") || lower.contains("documentnotspecified")) {
        return normalized;
    }

    let stripped = OFFICE_METADATA_PREFIX_RE
        .get_or_init(|| {
            Regex::new(
                r"(?is)^\s*(?:(?:\d+|false|true|[a-z]{2}(?:-[a-z]{2})?|x-none|normal|documentnotspecified|microsoftinternetexplorer\d*|[\d.]+(?:pt|px|磅))\s+)+"
            )
            .unwrap()
        })
        .replace(&normalized, "")
        .trim()
        .to_string();

    if stripped.is_empty() {
        normalized
    } else {
        stripped
    }
}

fn extract_renderable_html_region(html: &str) -> String {
    static BODY_RE: OnceLock<Regex> = OnceLock::new();
    static HEAD_RE: OnceLock<Regex> = OnceLock::new();

    let repaired = repair_html_fragment(html);
    let trimmed = repaired.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    if let Some(start_idx) = trimmed.find("<!--StartFragment-->") {
        let start = start_idx + "<!--StartFragment-->".len();
        if let Some(end_rel) = trimmed[start..].find("<!--EndFragment-->") {
            return trimmed[start..start + end_rel].trim().to_string();
        }
    }

    if let Some(captures) = BODY_RE
        .get_or_init(|| Regex::new(r"(?is)<body\b[^>]*>([\s\S]*?)</body\s*>").unwrap())
        .captures(trimmed)
    {
        if let Some(body) = captures.get(1) {
            return body.as_str().trim().to_string();
        }
    }

    HEAD_RE
        .get_or_init(|| Regex::new(r"(?is)<head\b[\s\S]*?</head\s*>").unwrap())
        .replace_all(trimmed, " ")
        .trim()
        .to_string()
}

pub fn repair_html_fragment(html: &str) -> String {
    static MISSING_LEADING_TAG_RE: OnceLock<Regex> = OnceLock::new();

    let trimmed = html.trim();
    if trimmed.is_empty() || trimmed.starts_with('<') {
        return trimmed.to_string();
    }

    let tag_like = MISSING_LEADING_TAG_RE
        .get_or_init(|| {
            Regex::new(
                r"(?is)^(table|tbody|thead|tfoot|tr|td|th|colgroup|col|div|span|p|ul|ol|li|blockquote|pre|h[1-6]|meta|style|img|a)\b[^>]*>"
            )
            .unwrap()
        })
        .is_match(trimmed);

    if tag_like {
        format!("<{}", trimmed)
    } else {
        trimmed.to_string()
    }
}

fn strip_office_preview_noise(text: &str) -> String {
    static OFFICE_STYLE_BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    static OFFICE_XML_BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    static CONDITIONAL_COMMENT_RE: OnceLock<Regex> = OnceLock::new();
    static RENDERABLE_CONTENT_TAG_RE: OnceLock<Regex> = OnceLock::new();

    let mut processed = extract_renderable_html_region(text);
    if processed.trim().is_empty() {
        return processed.trim().to_string();
    }

    processed = OFFICE_XML_BLOCK_RE
        .get_or_init(|| Regex::new(r"(?is)<xml\b[\s\S]*?</xml>").unwrap())
        .replace_all(&processed, |caps: &regex::Captures| {
            let block = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
            if is_office_style_definition_text(block) {
                " ".to_string()
            } else {
                block.to_string()
            }
        })
        .into_owned();

    processed = OFFICE_STYLE_BLOCK_RE
        .get_or_init(|| Regex::new(r"(?is)<style\b[\s\S]*?</style>").unwrap())
        .replace_all(&processed, |caps: &regex::Captures| {
            let block = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
            if is_office_style_definition_text(block) {
                " ".to_string()
            } else {
                block.to_string()
            }
        })
        .into_owned();

    processed = CONDITIONAL_COMMENT_RE
        .get_or_init(|| Regex::new(r"(?is)<!--[\s\S]*?-->").unwrap())
        .replace_all(&processed, |caps: &regex::Captures| {
            let block = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
            if is_office_style_definition_text(block) {
                " ".to_string()
            } else {
                block.to_string()
            }
        })
        .into_owned();

    if let Some(renderable_match) = RENDERABLE_CONTENT_TAG_RE
        .get_or_init(|| {
            Regex::new(r"(?is)<(table|p|div|span|img|a|ul|ol|li|blockquote|pre|h[1-6])\b").unwrap()
        })
        .find(&processed)
    {
        let prefix = &processed[..renderable_match.start()];
        if is_office_style_definition_text(prefix) {
            processed = processed[renderable_match.start()..].to_string();
        }
    }

    processed.trim().to_string()
}

fn looks_like_html_fragment_shallow(text: &str) -> bool {
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with('<') {
        return true;
    }

    let lower = trimmed.to_ascii_lowercase();
    [
        "table ", "tbody", "thead", "tfoot", "tr ", "td ", "th ", "col ", "colgroup", "div ",
        "span ", "p ", "meta ", "style ",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
        || (lower.contains("cellpadding=") && lower.contains("cellspacing="))
}

fn looks_like_html_fragment(text: &str) -> bool {
    let repaired = strip_office_preview_noise(text);
    looks_like_html_fragment_shallow(&repaired)
}

fn sanitize_rich_text_plain_text(text: &str) -> String {
    let normalized = normalize_plain_text_layout(text);
    if normalized.is_empty() {
        return normalized;
    }

    let stripped = strip_leading_office_metadata_text(&normalized);
    if is_office_style_definition_text(&collapse_preview_whitespace(&stripped)) {
        String::new()
    } else {
        stripped
    }
}

fn collapse_inline_tags(text: &str) -> String {
    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    TAG_RE
        .get_or_init(|| Regex::new(r"(?is)<[^>]+>").unwrap())
        .replace_all(text, " ")
        .into_owned()
}

// Converts HTML to plain text with block-boundary awareness: adjacent
// open/close block tags (e.g. `</div><div>`) must yield a single newline, an
// explicit empty block (`<p></p>`) or a doubled `<br>` keeps one blank line,
// and inline tags never break lines.
fn extract_block_aware_plain_text(html: &str) -> String {
    static BLOCK_TAG_RE: OnceLock<Regex> = OnceLock::new();

    let block_tag_re = BLOCK_TAG_RE.get_or_init(|| {
        Regex::new(
            r"(?is)<\s*(/?)\s*(br|p|div|li|tr|td|th|table|h[1-6]|section|article|ul|ol)\b[^>]*>",
        )
        .unwrap()
    });

    let mut out = String::new();
    // Newlines owed before the next non-whitespace text run.
    let mut pending_newlines: usize = 0;
    // Per currently-open block: (has text, has a nested block/break). Tracking
    // nested structure prevents an empty child and all its wrappers from each
    // adding another blank line.
    let mut block_stack: Vec<(bool, bool)> = Vec::new();

    let emit_text = |out: &mut String,
                     pending_newlines: &mut usize,
                     block_stack: &mut Vec<(bool, bool)>,
                     raw: &str| {
        let text = decode_basic_html_entities(&collapse_inline_tags(raw));
        if text.chars().any(|c| !c.is_whitespace()) {
            if !out.is_empty() {
                for _ in 0..*pending_newlines {
                    out.push('\n');
                }
            }
            out.push_str(&text);
            // Any enclosing block now contains text and must not count as an
            // empty paragraph when its close tag arrives.
            for (has_text, _) in block_stack.iter_mut() {
                *has_text = true;
            }
            *pending_newlines = 0;
        } else if *pending_newlines == 0 && !out.is_empty() {
            // Whitespace between inline markup still separates words
            // (`Alpha<b> </b>Beta` must not glue into `AlphaBeta`).
            out.push(' ');
        }
    };

    let mut last = 0;
    for tag in block_tag_re.captures_iter(html) {
        let whole = tag.get(0).expect("capture group 0 always matches");
        emit_text(
            &mut out,
            &mut pending_newlines,
            &mut block_stack,
            &html[last..whole.start()],
        );
        last = whole.end();

        let is_close = tag.get(1).map(|m| !m.as_str().is_empty()).unwrap_or(false);
        let tag_name = tag
            .get(2)
            .map(|m| m.as_str().to_ascii_lowercase())
            .unwrap_or_default();
        let is_br = tag_name == "br";

        if is_br {
            for (_, has_nested_boundary) in block_stack.iter_mut() {
                *has_nested_boundary = true;
            }
            pending_newlines = pending_newlines.saturating_add(1);
        } else if is_close {
            pending_newlines = pending_newlines.max(1);
            if let Some((block_had_text, block_had_nested_boundary)) = block_stack.pop() {
                if !block_had_text && !block_had_nested_boundary {
                    // An empty block (e.g. `<p></p>`) is an explicit blank line.
                    pending_newlines = pending_newlines.saturating_add(1);
                }
            }
        } else {
            pending_newlines = pending_newlines.max(1);
            if let Some((_, has_nested_block)) = block_stack.last_mut() {
                *has_nested_block = true;
            }
            block_stack.push((false, false));
        }
    }
    emit_text(
        &mut out,
        &mut pending_newlines,
        &mut block_stack,
        &html[last..],
    );

    out
}

fn extract_plain_text_from_htmlish(text: &str) -> String {
    let repaired = strip_office_preview_noise(text);
    if repaired.is_empty() {
        return String::new();
    }
    let collapsed = normalize_plain_text_layout(&extract_block_aware_plain_text(&repaired));
    let cleaned = strip_leading_office_metadata_text(&collapsed);
    if cleaned.is_empty() {
        return String::new();
    }
    if is_office_style_definition_text(&collapse_preview_whitespace(&cleaned)) {
        String::new()
    } else {
        cleaned
    }
}

fn looks_like_obsidian_callout_markdown(text: &str) -> bool {
    static OBSIDIAN_CALLOUT_RE: OnceLock<Regex> = OnceLock::new();

    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let first_non_empty = normalized
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");

    OBSIDIAN_CALLOUT_RE
        .get_or_init(|| Regex::new(r"(?i)^>\s*\[\![a-z0-9_-]+\](?:[+-])?(?:\s+.+)?$").unwrap())
        .is_match(first_non_empty)
}

fn source_app_likely_formats_rich_text(source_app: &str, source_app_path: Option<&str>) -> bool {
    let mut haystack = source_app.to_ascii_lowercase();
    if let Some(path) = source_app_path {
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

fn plain_text_has_rich_html_signals(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();

    lower.contains("<!--startfragment-->")
        || lower.contains("<!--endfragment-->")
        || lower.contains("<html")
        || lower.contains("<body")
        || lower.contains("<meta")
        || lower.contains("<style")
        || lower.contains("mso-")
        || lower.contains("documentnotspecified")
        || lower.contains("microsoftinternetexplorer")
        || lower.contains("class=mso")
        || lower.contains("class=\"mso")
        || lower.contains("cellpadding=")
        || lower.contains("cellspacing=")
}

pub fn looks_like_cf_html_header_text(text: &str) -> bool {
    cf_html_header(text.as_bytes(), false).is_some()
}

pub fn normalize_clipboard_plain_text(text: &str) -> String {
    // Preserve original byte offsets (including CRLF) until after parsing.
    let mut body = text;
    if let Some(header) = cf_html_header(text.as_bytes(), false) {
        if let Some(html) = cf_html_payload(text.as_bytes(), false, Some(&header)) {
            let plain = extract_plain_text_from_htmlish(&html);
            if !plain.trim().is_empty() { return plain; }
        }
        if let Some(rest) = text.get(header.end..).map(str::trim).filter(|s| !s.is_empty()) {
            body = rest;
        }
    }
    body.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn infer_rich_html_from_plain_text(
    text: &str,
    source_app: &str,
    source_app_path: Option<&str>,
) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    let html = parse_cf_html(text.as_bytes())?;
    let plain_text = extract_plain_text_from_htmlish(&html);
    if plain_text.is_empty() {
        return None;
    }

    let normalized_source = collapse_preview_whitespace(trimmed);
    let normalized_plain = collapse_preview_whitespace(&plain_text);
    let materially_differs = normalized_source != normalized_plain;

    if plain_text_has_rich_html_signals(trimmed)
        || (source_app_likely_formats_rich_text(source_app, source_app_path) && materially_differs)
    {
        return Some(html);
    }

    None
}

pub fn derive_rich_text_content(content: &str, html_content: Option<&str>) -> String {
    let normalized_source = normalize_clipboard_plain_text(content);
    let sanitized_plain = sanitize_rich_text_plain_text(content);
    if looks_like_obsidian_callout_markdown(&sanitized_plain) {
        return normalized_source;
    }

    // Ordinary copied text already wins. Avoid extracting the parallel
    // HTML representation at all unless the text looks like leaked markup.
    let readable = !sanitized_plain.trim().is_empty() && !plain_text_has_rich_html_signals(content);
    let markup = looks_like_html_fragment(content);
    if readable && !markup {
        return normalized_source;
    }
    let html_text = html_content
        .map(extract_plain_text_from_htmlish)
        .filter(|text| !text.is_empty());
    if let Some(text) = html_text {
        // The source app's own plain text is exactly what a direct paste would
        // produce, so it wins whenever it is real copied text. HTML extraction
        // is a fallback for Office metadata noise and leaked markup, where the
        // plain text is unreadable (see the WPS regressions below).
        let html_echoes_source =
            collapse_preview_whitespace(&text) == collapse_preview_whitespace(&normalized_source);
        if readable && html_echoes_source {
            return normalized_source;
        }
        return text;
    }

    if markup {
        let content_text = extract_plain_text_from_htmlish(content);
        if !content_text.is_empty() {
            return content_text;
        }
    }

    if readable { normalized_source } else { sanitized_plain }
}

pub fn build_entry_preview(
    content_type: &str,
    content: &str,
    html_content: Option<&str>,
) -> String {
    if content_type == "image" {
        return "[Image Content]".to_string();
    }

    let preview_text = if content_type == "rich_text" {
        let clean_text = derive_rich_text_content(content, html_content);
        let preview = collapse_preview_whitespace(&clean_text);
        let normalized_content = collapse_preview_whitespace(content);

        if clean_text.is_empty()
            || preview.is_empty()
            || (html_content.is_none()
                && looks_like_html_fragment(content)
                && preview == normalized_content)
        {
            RICH_TEXT_PREVIEW_FALLBACK.to_string()
        } else {
            preview
        }
    } else {
        collapse_preview_whitespace(&normalize_clipboard_plain_text(content))
    };

    if preview_text.chars().count() > TEXT_PREVIEW_MAX_CHARS {
        let preview_text: String = preview_text
            .chars()
            .take(TEXT_PREVIEW_TRUNCATED_CHARS)
            .collect();
        format!("{}...", preview_text)
    } else {
        preview_text
    }
}

pub fn attach_rich_image_fallback(html: &str, payload: &str) -> String {
    let mut out = String::with_capacity(
        html.len()
            + RICH_IMAGE_FALLBACK_PREFIX.len()
            + RICH_IMAGE_FALLBACK_SUFFIX.len()
            + payload.len()
            + 1,
    );
    out.push_str(html.trim_end());
    out.push('\n');
    out.push_str(RICH_IMAGE_FALLBACK_PREFIX);
    out.push_str(payload);
    out.push_str(RICH_IMAGE_FALLBACK_SUFFIX);
    out
}

/// Private clipboard markers can contain machine-local paths or opaque formats.
pub fn strip_sync_rich_markers(mut html: &str) -> Option<String> {
    let mut clean = String::with_capacity(html.len());
    while let Some(start) = html.find("<!--") {
        clean.push_str(&html[..start]);
        let comment = &html[start..];
        let private = comment.starts_with(RICH_IMAGE_FALLBACK_PREFIX)
            || comment.starts_with(RICH_NAMED_FORMATS_PREFIX);
        let end = comment.find("-->")?;
        // Nested comment openers are ambiguous to substring-based consumers.
        if comment.get(4..end)?.contains("<!--") { return None; }
        if !private { clean.push_str(&comment[..end + 3]); }
        html = &comment[end + 3..];
    }
    clean.push_str(html);
    // Use the exact prefixes consumed by both clipboard and cleanup readers,
    // including markers that could be joined across a removed comment.
    if clean.contains(RICH_IMAGE_FALLBACK_PREFIX) || clean.contains(RICH_NAMED_FORMATS_PREFIX) {
        return None;
    }
    Some(clean)
}

pub fn split_rich_html_and_image_fallback(html: &str) -> (String, Option<String>) {
    if let Some(start) = html.rfind(RICH_IMAGE_FALLBACK_PREFIX) {
        let marker_start = start + RICH_IMAGE_FALLBACK_PREFIX.len();
        if let Some(end_rel) = html[marker_start..].find(RICH_IMAGE_FALLBACK_SUFFIX) {
            let marker_end = marker_start + end_rel;
            let mut cleaned = String::with_capacity(html.len());
            cleaned.push_str(&html[..start]);
            cleaned.push_str(&html[marker_end + RICH_IMAGE_FALLBACK_SUFFIX.len()..]);
            let payload = html[marker_start..marker_end].trim().to_string();
            return (cleaned.trim().to_string(), Some(payload));
        }
    }
    (html.to_string(), None)
}

pub fn attach_rich_named_formats(
    html: &str,
    formats: &[crate::infrastructure::windows_api::win_clipboard::NamedClipboardFormat],
) -> String {
    let stored: Vec<StoredNamedClipboardFormat> = formats
        .iter()
        .filter(|format| !format.name.trim().is_empty() && !format.data.is_empty())
        .map(|format| StoredNamedClipboardFormat {
            name: format.name.clone(),
            data_base64: general_purpose::STANDARD.encode(&format.data),
        })
        .collect();

    if stored.is_empty() {
        return html.to_string();
    }

    let Ok(payload_json) = serde_json::to_vec(&stored) else {
        return html.to_string();
    };

    let payload = general_purpose::STANDARD.encode(payload_json);
    let mut out = String::with_capacity(
        html.len()
            + RICH_NAMED_FORMATS_PREFIX.len()
            + RICH_NAMED_FORMATS_SUFFIX.len()
            + payload.len()
            + 1,
    );
    out.push_str(html.trim_end());
    out.push('\n');
    out.push_str(RICH_NAMED_FORMATS_PREFIX);
    out.push_str(&payload);
    out.push_str(RICH_NAMED_FORMATS_SUFFIX);
    out
}

pub fn split_rich_html_and_named_formats(
    html: &str,
) -> (
    String,
    Vec<crate::infrastructure::windows_api::win_clipboard::NamedClipboardFormat>,
) {
    if let Some(start) = html.rfind(RICH_NAMED_FORMATS_PREFIX) {
        let marker_start = start + RICH_NAMED_FORMATS_PREFIX.len();
        if let Some(end_rel) = html[marker_start..].find(RICH_NAMED_FORMATS_SUFFIX) {
            let marker_end = marker_start + end_rel;
            let payload = html[marker_start..marker_end].trim();

            let decoded = general_purpose::STANDARD.decode(payload);
            let parsed = decoded
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Vec<StoredNamedClipboardFormat>>(&bytes).ok())
                .map(|items| {
                    items
                        .into_iter()
                        .filter_map(|item| {
                            let data = general_purpose::STANDARD.decode(item.data_base64).ok()?;
                            if item.name.trim().is_empty() || data.is_empty() {
                                return None;
                            }
                            Some(
                                crate::infrastructure::windows_api::win_clipboard::NamedClipboardFormat {
                                    name: item.name,
                                    data,
                                },
                            )
                        })
                        .collect::<Vec<_>>()
                });

            if let Some(formats) = parsed {
                let mut cleaned = String::with_capacity(html.len());
                cleaned.push_str(&html[..start]);
                cleaned.push_str(&html[marker_end + RICH_NAMED_FORMATS_SUFFIX.len()..]);
                return (cleaned.trim().to_string(), formats);
            }
        }
    }
    (html.to_string(), Vec::new())
}


pub fn truncate_entry_for_ui(mut entry: ClipboardEntry) -> ClipboardEntry {
    if matches!(entry.content_type.as_str(), "text" | "code" | "url" | "rich_text")
        && entry.content.len() > 2000
    {
        if let Some((boundary, _)) = entry.content.char_indices().nth(2000) {
            entry.content.truncate(boundary);
            entry.content.push_str("... [Truncated for speed]");
            // Bound capacity too: a multi-megabyte clipboard string can
            // otherwise retain its entire backing buffer after truncation.
            entry.content.shrink_to_fit();
        }
    }

    // Also truncate HTML content up to a certain point for UI preview
    if let Some(ref html) = entry.html_content {
        if html.len() > HTML_PREVIEW_MAX_CHARS && html.chars().nth(HTML_PREVIEW_MAX_CHARS).is_some() {
            entry.html_content = truncate_html_for_preview(html);
        }
    }

    entry
}

pub fn truncate_html_for_preview(html: &str) -> Option<String> {
    let repaired = repair_html_fragment(html);
    if repaired.trim().is_empty() {
        return None;
    }

    let (without_named_formats, named_formats) = split_rich_html_and_named_formats(&repaired);
    let (clean_html, image_fallback) = split_rich_html_and_image_fallback(&without_named_formats);
    let renderable_html = strip_office_preview_noise(&clean_html);
    let cleaned_repaired = repair_html_fragment(if renderable_html.trim().is_empty() {
        &clean_html
    } else {
        &renderable_html
    });
    let reattach_preview_metadata = |html: String| {
        let with_image = if let Some(payload) = image_fallback.as_deref() {
            attach_rich_image_fallback(&html, payload)
        } else {
            html
        };
        if named_formats.is_empty() {
            with_image
        } else {
            attach_rich_named_formats(&with_image, &named_formats)
        }
    };

    if cleaned_repaired.chars().count() <= HTML_PREVIEW_MAX_CHARS {
        return Some(reattach_preview_metadata(cleaned_repaired));
    }

    let trimmed = cleaned_repaired.trim();
    let lower = trimmed.to_ascii_lowercase();

    // Strategy 1: Table-based HTML — truncate by rows
    let table_pos = lower.find("<table");
    let tr_pos = lower.find("<tr");
    let start_pos = match (table_pos, tr_pos) {
        (Some(t), Some(r)) => Some(std::cmp::min(t, r)),
        (Some(t), None) => Some(t),
        (None, Some(r)) => Some(r),
        (None, None) => None,
    };

    if let Some(start) = start_pos {
        let slice = &trimmed[start..];
        let lower_slice = &lower[start..];
        let mut end_rel = 0usize;
        let mut rows = 0usize;
        let mut search_idx = 0usize;

        while rows < HTML_PREVIEW_MAX_ROWS {
            if let Some(pos) = lower_slice[search_idx..].find("</tr") {
                let close_start = search_idx + pos;
                let close_end = lower_slice[close_start..]
                    .find('>')
                    .map(|p| close_start + p + 1)
                    .unwrap_or(close_start + 4);
                end_rel = close_end;
                rows += 1;
                search_idx = close_end;
            } else {
                break;
            }
        }

        if end_rel == 0 {
            return Some(reattach_preview_metadata(slice.to_string()));
        }

        let mut out = slice[..end_rel].to_string();
        if lower_slice.starts_with("<tr") {
            out = format!(
                "<table style=\"border-collapse: collapse; min-width: 100%;\">{}</table>",
                out
            );
        } else if lower_slice.starts_with("<table") {
            if !out.to_ascii_lowercase().contains("</table") {
                out.push_str("</table>");
            }
        }

        return Some(reattach_preview_metadata(out));
    }

    // Strategy 2: Generic HTML — truncate at a safe tag boundary
    // Find the last '>' before the char limit to avoid cutting inside a tag.
    let limit = HTML_PREVIEW_MAX_CHARS;
    let byte_limit = trimmed
        .char_indices()
        .nth(limit)
        .map(|(idx, _)| idx)
        .unwrap_or(trimmed.len());
    let safe_end = trimmed[..byte_limit]
        .rfind('>')
        .map(|p| p + 1)
        .unwrap_or(byte_limit);
    let mut truncated = trimmed[..safe_end].to_string();
    truncated.push_str(HTML_TRUNCATION_SUFFIX);
    Some(reattach_preview_metadata(truncated))
}

#[cfg(test)]
mod tests {
    use super::{
        app_cleanup_policy_matches, apply_cleanup_rules, attach_rich_image_fallback,
        attach_rich_named_formats, build_clipboard_text_fingerprint, build_entry_preview,
        collapse_preview_whitespace, derive_rich_text_content,
        extract_animated_image_data_url_from_html, extract_animated_image_data_url_from_text,
        extract_first_image_data_url_from_html, infer_rich_html_from_plain_text,
        is_animated_webp_payload, is_webp_payload,
        normalize_clipboard_plain_text, parse_app_cleanup_policies, parse_cf_html,
        parse_cleanup_rules, split_rich_html_and_image_fallback, split_rich_html_and_named_formats,
        truncate_html_for_preview, AppCleanupPolicy, HTML_TRUNCATION_SUFFIX,
    };
    use base64::Engine;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn create_test_png_file(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("tiez_clip_utils_{}_{}", std::process::id(), unique));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        image::DynamicImage::new_rgba8(1, 1)
            .save_with_format(&path, image::ImageFormat::Png)
            .unwrap();
        path
    }

    fn cleanup_test_path(path: &Path) {
        if let Some(dir) = path.parent() {
            let _ = fs::remove_dir_all(dir);
        }
    }

    fn file_url_for(path: &Path) -> String {
        let raw = path.to_string_lossy().replace('\\', "/");
        if raw.starts_with('/') {
            format!("file://{}", raw)
        } else {
            format!("file:///{}", raw)
        }
    }

    #[test]
    fn rich_text_extraction_adjacent_divs_single_newline() {
        let text = super::extract_plain_text_from_htmlish("<div>第一行</div><div>第二行</div>");
        assert_eq!(text, "第一行\n第二行");
    }

    #[test]
    fn rich_text_extraction_adjacent_paragraphs_single_newline() {
        let text = super::extract_plain_text_from_htmlish("<p>Alpha</p><p>Beta</p>");
        assert_eq!(text, "Alpha\nBeta");
    }

    #[test]
    fn rich_text_extraction_explicit_empty_paragraph_keeps_blank_line() {
        let text = super::extract_plain_text_from_htmlish("<p>Alpha</p><p></p><p>Beta</p>");
        assert_eq!(text, "Alpha\n\nBeta");
    }

    #[test]
    fn rich_text_extraction_explicit_empty_paragraph_with_padding_keeps_blank_line() {
        let text = super::extract_plain_text_from_htmlish("<p>Alpha</p><p> </p><p>Beta</p>");
        assert_eq!(text, "Alpha\n\nBeta");
    }

    #[test]
    fn rich_text_extraction_nbsp_empty_paragraph_keeps_blank_line() {
        let text = super::extract_plain_text_from_htmlish("<p>Alpha</p><p>&nbsp;</p><p>Beta</p>");
        assert_eq!(text, "Alpha\n\nBeta");
    }

    #[test]
    fn rich_text_extraction_nested_empty_block_counts_one_blank_line() {
        let text = super::extract_plain_text_from_htmlish(
            "<div>Alpha</div><div><p></p></div><div>Beta</div>",
        );
        assert_eq!(text, "Alpha\n\nBeta");
    }

    #[test]
    fn rich_text_extraction_single_br_single_newline() {
        let text = super::extract_plain_text_from_htmlish("Alpha<br>Beta");
        assert_eq!(text, "Alpha\nBeta");
    }

    #[test]
    fn rich_text_extraction_double_br_keeps_blank_line() {
        let text = super::extract_plain_text_from_htmlish("<div>Alpha<br><br>Beta</div>");
        assert_eq!(text, "Alpha\n\nBeta");
    }

    #[test]
    fn rich_text_extraction_list_items_single_newline() {
        let text = super::extract_plain_text_from_htmlish("<ul><li>Alpha</li><li>Beta</li></ul>");
        assert_eq!(text, "Alpha\nBeta");
    }

    #[test]
    fn rich_text_extraction_nested_block_wrappers_no_extra_blank_line() {
        let text =
            super::extract_plain_text_from_htmlish("<div><p>Alpha</p></div><div><p>Beta</p></div>");
        assert_eq!(text, "Alpha\nBeta");
    }

    #[test]
    fn rich_text_extraction_table_cells_and_rows() {
        let text = super::extract_plain_text_from_htmlish(
            "<table><tr><td>Alpha</td><td>Beta</td></tr><tr><td>Gamma</td></tr></table>",
        );
        assert_eq!(text, "Alpha\nBeta\nGamma");
    }

    #[test]
    fn rich_text_extraction_preserves_pre_line_breaks() {
        // Per-line leading whitespace is collapsed by the pre-existing
        // normalize_plain_text_layout contract; this test protects the
        // internal line breaks of <pre> content.
        let text = super::extract_plain_text_from_htmlish("<div><pre>Alpha\n  Beta</pre></div>");
        assert_eq!(text, "Alpha\nBeta");
    }

    #[test]
    fn rich_text_extraction_inline_tags_do_not_break_lines() {
        let text = super::extract_plain_text_from_htmlish("<p>Alpha <b>Bold</b> Tail</p>");
        assert_eq!(text, "Alpha Bold Tail");
    }

    #[test]
    fn rich_text_content_prefers_original_plain_text_over_html_extraction() {
        let text = "第一行\n第二行";
        let html = "<div>第一行</div><div>第二行</div>";

        let content = derive_rich_text_content(text, Some(html));

        assert_eq!(content, "第一行\n第二行");
    }

    #[test]
    fn rich_text_content_preserves_source_whitespace_and_normalizes_line_endings() {
        let text = "  第一行  \r\t第二行 😀  \r\n第三行\n第四行  ";
        let html = "<pre><code>  第一行  \n\t第二行 😀  \n第三行\n第四行  </code></pre>";

        let content = derive_rich_text_content(text, Some(html));

        assert_eq!(content, "  第一行  \n\t第二行 😀  \n第三行\n第四行  ");
    }

    #[test]
    fn rich_text_content_preserves_html_source_code_when_html_echoes_it() {
        let text = "<div class=\"note\">\r\n  hello\r\n</div>";
        let html =
            "<pre><code>&lt;div class=&quot;note&quot;&gt;\n  hello\n&lt;/div&gt;</code></pre>";

        let content = derive_rich_text_content(text, Some(html));

        assert_eq!(content, "<div class=\"note\">\n  hello\n</div>");
    }

    #[test]
    fn rich_text_content_without_html_preserves_source_whitespace() {
        let content = derive_rich_text_content("  indented\rline  ", None);
        assert_eq!(content, "  indented\nline  ");
    }

    #[test]
    fn rich_text_content_keeps_plain_text_blank_lines_from_source() {
        let text = "第一段\n\n第二段";
        let html = "<div>第一段</div><div>第二段</div>";

        let content = derive_rich_text_content(text, Some(html));

        assert_eq!(content, "第一段\n\n第二段");
    }

    #[test]
    fn rich_text_content_uses_html_extraction_for_markup_leaked_plain_text() {
        let text =
            "table border=0 cellpadding=0 cellspacing=0><tr><td>学院意见</td><td>通过</td></tr>";
        let html = "<table><tr><td>学院意见</td><td>通过</td></tr></table>";

        let content = derive_rich_text_content(text, Some(html));

        assert_eq!(content, "学院意见\n通过");
    }

    #[test]
    fn rich_text_content_html_only_falls_back_to_extraction() {
        let content = derive_rich_text_content("", Some("<p>Only Html</p>"));
        assert_eq!(content, "Only Html");
    }

    #[test]
    fn rich_text_preview_prefers_readable_html_text() {
        let html = "<table><tr><td>Alpha</td><td>Beta</td></tr><tr><td>Gamma</td><td>Delta</td></tr></table>";
        let preview = build_entry_preview("rich_text", "table border=0 cellpadding=0", Some(html));

        assert_eq!(preview, "Alpha Beta Gamma Delta");
    }

    #[test]
    fn rich_text_preview_hides_markup_only_plain_text() {
        let preview = build_entry_preview(
            "rich_text",
            "table border=0 cellpadding=0 cellspacing=0 width=288",
            None,
        );

        assert_eq!(preview, "[Rich Text Content]");
    }

    #[test]
    fn rich_text_preview_strips_office_style_definition_noise() {
        let html = concat!(
            "Normal 0 false false false EN-US ZH-CN X-NONE ",
            "/* Style Definitions */ ",
            "table.MsoNormalTable {mso-style-name:普通表格; mso-style-noshow:yes;} ",
            "<table><tr><td>学院意见</td><td>通过</td></tr></table>"
        );

        let preview = build_entry_preview("rich_text", html, Some(html));

        assert_eq!(preview, "学院意见 通过");
    }

    #[test]
    fn rich_text_content_prefers_renderable_html_over_wps_plain_text_noise() {
        let text =
            "1 1 1 1 MicrosoftInternetExplorer4 0 2 DocumentNotSpecified 7.8 磅 Normal 0 顶顶顶顶";
        let html = "<html><head><meta charset=\"utf-8\"><style>body{font-family:\"Times New Roman\";}</style></head><body><p>顶顶顶顶</p></body></html>";

        let content = derive_rich_text_content(text, Some(html));

        assert_eq!(content, "顶顶顶顶");
    }

    #[test]
    fn rich_text_preview_ignores_wps_body_metadata_prefix() {
        let html = "<html><body>1 1 1 1 MicrosoftInternetExplorer4 0 2 DocumentNotSpecified 7.8 磅 Normal 0 <span>顶顶顶顶</span></body></html>";

        let preview = build_entry_preview("rich_text", html, Some(html));

        assert_eq!(preview, "顶顶顶顶");
    }

    #[test]
    fn rich_text_content_preserves_obsidian_callout_markdown() {
        let text = "> [!note]- Important\n> Keep the markdown callout syntax";
        let html =
            "<blockquote><p>Important</p><p>Keep the markdown callout syntax</p></blockquote>";

        let content = derive_rich_text_content(text, Some(html));

        assert_eq!(content, text);
    }

    #[test]
    fn infer_rich_html_from_plain_text_promotes_wps_table_fragment() {
        let text =
            "table border=0 cellpadding=0 cellspacing=0><tr><td>学院意见</td><td>通过</td></tr>";

        let html = infer_rich_html_from_plain_text(
            text,
            "WPS Office",
            Some("C:\\Program Files\\Kingsoft\\wps.exe"),
        )
        .expect("wps html-ish text should promote to rich html");

        assert!(html.starts_with("<table"));
        assert!(html.contains("<td>学院意见</td>"));
        assert_eq!(
            collapse_preview_whitespace(&derive_rich_text_content(text, Some(&html))),
            "学院意见 通过"
        );
    }

    #[test]
    fn infer_rich_html_from_plain_text_keeps_html_source_from_editor_as_code() {
        let text = "<div class=\"note\">hello</div>";

        let html = infer_rich_html_from_plain_text(
            text,
            "Visual Studio Code",
            Some("C:\\Program Files\\Microsoft VS Code\\Code.exe"),
        );

        assert!(html.is_none());
    }

    #[test]
    fn table_html_preview_keeps_valid_table_markup() {
        let row = "<tr><td>WPS</td><td>Preview</td><td>Cell</td></tr>";
        let html = format!(
            "<table border=0 cellpadding=0 cellspacing=0 style='border-collapse:collapse'>{}</table>",
            row.repeat(120)
        );

        let truncated = truncate_html_for_preview(&html).expect("table preview should exist");

        assert!(truncated.starts_with("<table"));
        assert!(truncated.contains("WPS"));
        assert!(truncated.ends_with("</table>"));
    }

    #[test]
    fn mixed_html_preview_keeps_text_context_instead_of_images_only() {
        let html = format!(
            "<div class='card'><img src='https://example.com/card.jpg' alt='cover' /><h2>巴林牵头 阿拉伯国家在理会试图推动武力破局</h2><p>{}</p></div>",
            "后续描述".repeat(2000)
        );

        let truncated = truncate_html_for_preview(&html).expect("mixed html preview should exist");

        assert!(truncated.contains("<img"));
        assert!(truncated.contains("巴林牵头"));
        assert!(!truncated.starts_with("<div style=\"display:flex;flex-wrap:wrap;gap:4px;\">"));
    }

    #[test]
    fn truncated_html_preview_keeps_rich_image_fallback_marker() {
        let base_html = format!("<div><p>GIF 标题</p><p>{}</p></div>", "内容".repeat(3000));
        let html = attach_rich_image_fallback(
            &base_html,
            "data:image/gif;base64,R0lGODlhAQABAPAAAP///wAAACH5BAAAAAAALAAAAAABAAEAAAICRAEAOw==",
        );

        let truncated = truncate_html_for_preview(&html).expect("html preview should exist");
        let (cleaned, fallback) = split_rich_html_and_image_fallback(&truncated);

        assert!(cleaned.contains("GIF 标题"));
        assert_eq!(
            fallback.as_deref(),
            Some("data:image/gif;base64,R0lGODlhAQABAPAAAP///wAAACH5BAAAAAAALAAAAAABAAEAAAICRAEAOw==")
        );
    }

    #[test]
    fn html_preview_prefers_renderable_body_over_leading_head_noise() {
        let html = format!(
            "<html><head><style>{}</style></head><body><div><p>真正可见的网页内容</p></div></body></html>",
            "x".repeat(7000)
        );

        let truncated = truncate_html_for_preview(&html).expect("html preview should exist");

        assert!(truncated.contains("真正可见的网页内容"));
        assert_ne!(truncated.trim(), HTML_TRUNCATION_SUFFIX);
    }

    #[test]
    fn rich_named_formats_round_trip_without_touching_html() {
        let html = "<table><tr><td>A</td><td>B</td></tr></table>";
        let formats = vec![
            crate::infrastructure::windows_api::win_clipboard::NamedClipboardFormat {
                name: "Rich Text Format".to_string(),
                data: b"{\\rtf1\\ansi A\\tab B}".to_vec(),
            },
            crate::infrastructure::windows_api::win_clipboard::NamedClipboardFormat {
                name: "Biff8".to_string(),
                data: vec![1, 2, 3, 4],
            },
        ];

        let tagged = attach_rich_named_formats(html, &formats);
        let (cleaned, restored) = split_rich_html_and_named_formats(&tagged);

        assert_eq!(cleaned, html);
        assert_eq!(restored, formats);
    }

    #[test]
    fn rich_named_formats_and_image_fallback_can_coexist() {
        let html = "<table><tr><td>Excel</td></tr></table>";
        let html = attach_rich_image_fallback(html, "data:image/png;base64,AAAA");
        let formats = vec![
            crate::infrastructure::windows_api::win_clipboard::NamedClipboardFormat {
                name: "Biff12".to_string(),
                data: vec![9, 8, 7],
            },
        ];

        let tagged = attach_rich_named_formats(&html, &formats);
        let (without_formats, restored_formats) = split_rich_html_and_named_formats(&tagged);
        let (cleaned, restored_image) = split_rich_html_and_image_fallback(&without_formats);

        assert_eq!(restored_formats, formats);
        assert_eq!(
            restored_image.as_deref(),
            Some("data:image/png;base64,AAAA")
        );
        assert_eq!(cleaned, "<table><tr><td>Excel</td></tr></table>");
    }

    #[test]
    fn extract_animated_image_data_url_from_html_prefers_data_gif() {
        let gif_data_url =
            "data:image/gif;base64,R0lGODlhAQABAPAAAP///wAAACH5BAAAAAAALAAAAAABAAEAAAICRAEAOw==";
        let html = format!(r#"<div><img src="{gif_data_url}" alt="gif" /></div>"#);

        let extracted = extract_animated_image_data_url_from_html(&html);

        assert_eq!(extracted.as_deref(), Some(gif_data_url));
    }

    #[test]
    fn extract_animated_image_data_url_from_html_sniffs_mislabeled_data_url() {
        let gif_payload = "R0lGODlhAQABAPAAAP///wAAACH5BAAAAAAALAAAAAABAAEAAAICRAEAOw==";
        let html = format!(r#"<img src="data:image/jpeg;base64,{gif_payload}" />"#);

        let extracted = extract_animated_image_data_url_from_html(&html).unwrap();

        assert_eq!(extracted, format!("data:image/gif;base64,{gif_payload}"));
    }

    #[test]
    fn extract_animated_image_data_url_from_html_ignores_static_png() {
        let html = r#"<div><img src="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAUA" /></div>"#;

        let extracted = extract_animated_image_data_url_from_html(html);

        assert!(extracted.is_none());
    }

    fn two_frame_animated_webp() -> Vec<u8> {
        let hex = "52494646ca00000057454250565038580a00000002000000010000010000414e494d06000000000000000000414e4d464a0000000000000000000100000100005000000256503820320000003001009d012a0200020001402625a000037000fef2eb7ffff9b03ff6f3ff047a01ffffd2e0fffe9707fff4b83ff4a4000000414e4d464c0000000000000000000100000100005000000056503820340000003401009d012a0200020000002625a000037000fee9221ffff79f3fffb9f3fffb9f3fe8cfffff29fbfff238ffff238ffe50200000";
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn animated_webp_payload_detects_vp8x_flag_and_ignores_still_vp8() {
        let animated = two_frame_animated_webp();
        assert!(is_webp_payload(&animated));
        assert!(is_animated_webp_payload(&animated));
        assert!(is_animated_webp_payload(&animated[..64]));

        let still_hex = "524946463a00000057454250565038202e0000009001009d012a0200020001402625a00274ba00039800fefb55e3ffa5c1ffd2e0ffe9707fe9707f1bb2ce1ba40000";
        let still = (0..still_hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&still_hex[i..i + 2], 16).unwrap())
            .collect::<Vec<u8>>();
        assert!(is_webp_payload(&still));
        assert!(!is_animated_webp_payload(&still));
        assert!(!is_animated_webp_payload(b"RIFF\x00\x00\x00\x00WEBP"));
        assert!(!is_animated_webp_payload(b"GIF89a\x01"));
    }

    #[test]
    fn extract_animated_image_data_url_from_html_keeps_animated_webp() {
        let webp_bytes = two_frame_animated_webp();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&webp_bytes);
        let html = format!(r#"<div><img src="data:image/webp;base64,{b64}" /></div>"#);

        let extracted = extract_animated_image_data_url_from_html(&html).unwrap();

        assert!(extracted.starts_with("data:image/webp;base64,"));
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(extracted.split_once(',').unwrap().1)
                .unwrap(),
            webp_bytes
        );
    }

    #[test]
    fn extract_animated_image_data_url_from_html_sniffs_webp_served_as_jpeg() {
        let webp_bytes = two_frame_animated_webp();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&webp_bytes);
        let html = format!(r#"<img src="data:image/jpeg;base64,{b64}" />"#);

        let extracted = extract_animated_image_data_url_from_html(&html).unwrap();

        assert_eq!(extracted, format!("data:image/webp;base64,{b64}"));
    }

    #[test]
    fn extract_animated_image_data_url_from_html_ignores_static_webp() {
        let hex = "524946463a00000057454250565038202e0000009001009d012a0200020001402625a00274ba00039800fefb55e3ffa5c1ffd2e0ffe9707fe9707f1bb2ce1ba40000";
        let b64 = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect::<Vec<u8>>();
        let b64 = base64::engine::general_purpose::STANDARD.encode(b64);
        let html = format!(r#"<img src="data:image/webp;base64,{b64}" />"#);

        let extracted = extract_animated_image_data_url_from_html(&html);

        assert!(extracted.is_none());
    }

    #[test]
    fn extract_animated_image_data_url_from_html_keeps_network_reference() {
        let html = r#"<img src="https://example.invalid/image.gif?private=fixture">"#;
        assert!(extract_animated_image_data_url_from_html(html).is_none());
        assert!(extract_animated_image_data_url_from_text(
            "https://example.invalid/image.gif").is_none());
    }

    #[test]
    fn extract_first_image_data_url_from_html_accepts_static_png_data_url() {
        let png_data_url = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAUA";
        let html = format!(r#"<div><img src="{png_data_url}" alt="png" /></div>"#);

        let extracted = extract_first_image_data_url_from_html(&html);

        assert_eq!(extracted.as_deref(), Some(png_data_url));
    }

    #[test]
    fn extract_first_image_data_url_from_html_preserves_local_file_reference() {
        let path = create_test_png_file("rich_local.png");
        let html = format!(
            r#"<div><img src="{}?v=1#preview" /></div>"#,
            file_url_for(&path)
        );

        let extracted = extract_first_image_data_url_from_html(&html);

        assert!(extracted.is_none());

        cleanup_test_path(&path);
    }

    #[test]
    fn extract_animated_image_data_url_from_text_accepts_direct_gif_data_url() {
        let gif_data_url =
            "data:image/gif;base64,R0lGODlhAQABAPAAAP///wAAACH5BAAAAAAALAAAAAABAAEAAAICRAEAOw==";

        let extracted = extract_animated_image_data_url_from_text(gif_data_url);

        assert_eq!(extracted.as_deref(), Some(gif_data_url));
    }

    #[test]
    fn parse_cf_html_repairs_missing_opening_bracket() {
        let raw = b"Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\n<!--StartFragment-->table border=0 cellpadding=0 cellspacing=0><tr><td>A</td></tr><!--EndFragment-->";
        let parsed = parse_cf_html(raw).expect("cf_html should parse");

        assert!(parsed.starts_with("<table"));
        assert!(parsed.contains("<td>A</td>"));
    }

    #[test]
    fn parse_cf_html_handles_fragment_offsets_without_line_break_separator() {
        let raw = b"Version:0.9\r\nStartHTML:0000000105\r\nEndHTML:0000000189\r\nStartFragment:0000000141EndFragment:0000000173\r\n<!--StartFragment--><p>Hello</p><!--EndFragment-->";
        let parsed = parse_cf_html(raw)
            .expect("cf_html should parse from markers when offsets are malformed");

        assert!(!parsed.contains("StartHTML:"));
        assert!(!parsed.contains("StartFragment:"));
        assert!(parsed.contains("<p>Hello</p>"));
    }

    #[test]
    fn parse_cf_html_does_not_return_raw_header_when_only_fragment_like_payload_survives() {
        let raw = b"Version:0.9\r\nStartHTML:0000000105\r\nEndHTML:0000000829\r\nStartFragment:0000000141EndFragment:0000000793\r\ntable border=0 cellpadding=0 cellspacing=0><tr><td>A</td></tr>";
        let parsed = parse_cf_html(raw).expect("cf_html should recover fragment-like payload");

        assert!(parsed.starts_with("<table"), "parsed={parsed:?}");
        assert!(parsed.contains("<td>A</td>"));
        assert!(!parsed.contains("Version:0.9"));
        assert!(!parsed.contains("StartHTML:"));
    }

    #[test]
    fn normalize_clipboard_plain_text_strips_cf_html_header_prefix() {
        let text = "Version:0.9 StartHTML:0000000105 EndHTML:0000000829 StartFragment:0000000141 EndFragment:0000000793 ddd";

        let normalized = normalize_clipboard_plain_text(text);

        assert_eq!(normalized, "ddd");
    }

    #[test]
    fn plain_text_fingerprint_preserves_edge_whitespace() {
        assert_ne!(
            build_clipboard_text_fingerprint("text", "hello", None),
            build_clipboard_text_fingerprint("text", "hello ", None)
        );
        assert_eq!(
            build_clipboard_text_fingerprint("text", "hello\r\n", None),
            build_clipboard_text_fingerprint("text", "hello\n", None)
        );
    }

    #[test]
    fn text_preview_drops_cf_html_header_noise_for_plain_text_items() {
        let text = "Version:0.9 StartHTML:0000000105 EndHTML:0000000829 StartFragment:0000000141 EndFragment:0000000793 ddd";

        let preview = build_entry_preview("text", text, None);

        assert_eq!(preview, "ddd");
    }

    #[test]
    fn cleanup_rules_parse_and_apply_replacements() {
        let rules = parse_cleanup_rules(
            r"(?i)token\s*:\s*\S+ => token: [REDACTED]
\b1[3-9]\d{9}\b => [PHONE]",
        );

        let cleaned = apply_cleanup_rules("token: abc123 13812345678", &rules);

        assert_eq!(cleaned, "token: [REDACTED] [PHONE]");
    }

    #[test]
    fn app_cleanup_policy_parse_filters_disabled_or_unbound_items() {
        let policies = parse_app_cleanup_policies(
            r#"[
                {"id":"1","enabled":true,"appName":"WeChat","contentTypes":["text"]},
                {"id":"2","enabled":false,"appName":"Slack","contentTypes":["text"]},
                {"id":"3","enabled":true,"contentTypes":["text"]}
            ]"#,
        );

        assert_eq!(policies.len(), 1);
        assert_eq!(policies[0].id, "1");
    }

    #[test]
    fn app_cleanup_policy_match_prefers_path_and_respects_content_type() {
        let policy = AppCleanupPolicy {
            id: "1".to_string(),
            enabled: true,
            app_name: "WeChat".to_string(),
            app_path: "C:\\Program Files\\Tencent\\WeChat.exe".to_string(),
            action: "ignore".to_string(),
            content_types: vec!["text".to_string(), "url".to_string()],
            cleanup_rules: String::new(),
        };

        assert!(app_cleanup_policy_matches(
            &policy,
            "Different Name",
            Some("C:\\Program Files\\Tencent\\WeChat.exe"),
            "text",
        ));
        assert!(!app_cleanup_policy_matches(
            &policy,
            "WeChat",
            Some("C:\\Program Files\\Tencent\\WeChat.exe"),
            "image",
        ));
    }

    #[test]
    fn app_cleanup_policy_match_accepts_executable_name_variant() {
        let policy = AppCleanupPolicy {
            id: "1".to_string(),
            enabled: true,
            app_name: "Codex".to_string(),
            app_path: String::new(),
            action: "clean".to_string(),
            content_types: vec!["text".to_string()],
            cleanup_rules: String::new(),
        };

        assert!(app_cleanup_policy_matches(
            &policy,
            "Codex.exe",
            Some(
                "C:\\Program Files\\WindowsApps\\OpenAI.Codex_26.305.950.0_x64__2p2nqsd0c76g0\\app\\Codex.exe",
            ),
            "text",
        ));
    }

    #[test]
    fn app_cleanup_policy_match_accepts_windows_app_id_variant() {
        let policy = AppCleanupPolicy {
            id: "1".to_string(),
            enabled: true,
            app_name: "Codex".to_string(),
            app_path: "OpenAI.Codex_2p2nqsd0c76g0!App".to_string(),
            action: "clean".to_string(),
            content_types: vec!["text".to_string()],
            cleanup_rules: String::new(),
        };

        assert!(app_cleanup_policy_matches(
            &policy,
            "Codex.exe",
            Some(
                "C:\\Program Files\\WindowsApps\\OpenAI.Codex_26.305.950.0_x64__2p2nqsd0c76g0\\app\\Codex.exe",
            ),
            "text",
        ));
    }
}

pub fn detect_content_type(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("mailto:"))
        || trimmed.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("www."))
        || trimmed.contains("://")
            && trimmed.split("://").next().map_or(false, |s| {
                !s.is_empty()
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')
            })
    {
        return "url".to_string();
    }

    const KEYWORDS: &[&str] = &[
        "import ",
        "const ",
        "let ",
        "var ",
        "function ",
        "class ",
        "pub fn ",
        "impl ",
        "#include",
        "package ",
        "interface ",
        "namespace ",
        "void ",
        "return ",
        "if (",
        "for (",
        "while (",
        "=>",
    ];

    static CODE_KEYWORDS: OnceLock<regex::RegexSet> = OnceLock::new();
    let matches = CODE_KEYWORDS.get_or_init(|| {
        regex::RegexSet::new(KEYWORDS.iter().map(|keyword| regex::escape(keyword)))
            .expect("literal code keywords")
    }).matches(text);
    let mut score = matches.iter().take(2).count();
    if score == 2 {
        return "code".to_string();
    }

    if text.contains(";") {
        score += 1;
    }
    if text.contains("{") && text.contains("}") {
        score += 1;
    }
    if text.contains("</") && text.contains(">") {
        score += 2;
    }

    if score >= 2 {
        return "code".to_string();
    }

    if trimmed.starts_with("{")
        && trimmed.ends_with("}")
        && text.contains(":")
        && text.contains("\"")
    {
        return "code".to_string();
    }

    "text".to_string()
}

const PRIVACY_SCAN_BYTES: usize = 32 * 1024;

pub(super) fn privacy_scan_complete(text: &str) -> bool {
    text.len() <= PRIVACY_SCAN_BYTES && !text.to_ascii_lowercase().contains("data:")
}

pub fn contains_sensitive_info(text: &str, kinds: &[String], custom_rules: &[String]) -> bool {
    static PHONE_RE: OnceLock<Regex> = OnceLock::new();
    static IDCARD_RE: OnceLock<Regex> = OnceLock::new();
    static EMAIL_RE: OnceLock<Regex> = OnceLock::new();
    static SECRET_RE: OnceLock<Regex> = OnceLock::new();

    static URL_RE: OnceLock<Regex> = OnceLock::new();

    let inspected = text.floor_char_boundary(text.len().min(PRIVACY_SCAN_BYTES));
    let text = &text[..inspected];

    let has_kind = |k: &str| kinds.iter().any(|t| t == k);

    if has_kind("url") {
        let re = URL_RE
            .get_or_init(|| Regex::new(r"(?i)(?:[a-zA-Z][a-zA-Z0-9+\-.]*://|www\.)\S+").unwrap());
        if re.is_match(text) {
            return true;
        }
    }
    if has_kind("phone") {
        let re = PHONE_RE.get_or_init(|| {
            Regex::new(r"(?:\+?86)?[-\s\(]*1[3-9]\d{1}[-\s\)]*\d{4}[-\s]*\d{4}").unwrap()
        });
        if re.is_match(text) {
            return true;
        }
    }
    if has_kind("idcard") {
        let re = IDCARD_RE.get_or_init(|| {
            Regex::new(
                r"\b[1-9]\d{5}[1-9]\d{3}((0\d)|(1[0-2]))(([0|1|2]\d)|3[0-1])\d{3}([0-9Xx])\b",
            )
            .unwrap()
        });
        if re.is_match(text) {
            return true;
        }
    }
    if has_kind("email") {
        let re = EMAIL_RE
            .get_or_init(|| Regex::new(r"[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}").unwrap());
        if re.is_match(text) {
            return true;
        }
    }
    if has_kind("secret") {
        let re = SECRET_RE.get_or_init(|| Regex::new(r"(?ix)((?:sk|pk|ghp|gho|github_pat|AIza|AKIA|ya29)[-_][\w\-]{20,}|(?:password|secret|api[_-]?key|access[_-]?key|token|bearer)[\s:=]+[\w\-]{16,})").unwrap());
        if re.is_match(text) {
            return true;
        }
    }
    if has_kind("password") {
        if text.len() >= 8 && text.len() <= 64 && !text.contains(' ') && !text.contains('\n') {
            let has_upper = text.chars().any(|c| c.is_uppercase());
            let has_lower = text.chars().any(|c| c.is_lowercase());
            let has_digit = text.chars().any(|c| c.is_numeric());
            let has_special = text.chars().any(|c| !c.is_alphanumeric());
            if has_upper && has_lower && has_digit && has_special {
                return true;
            }
        }
    }

    for rule in custom_rules {
        if let Ok(re) = Regex::new(rule) {
            if re.is_match(text) {
                return true;
            }
        }
    }
    false
}

pub fn parse_cleanup_rules(raw_rules: &str) -> Vec<(Regex, String)> {
    raw_rules
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let (pattern, replacement) = line.split_once("=>")?;
            let pattern = pattern.trim();
            if pattern.is_empty() {
                return None;
            }

            let replacement = replacement
                .trim()
                .replace(r"\n", "\n")
                .replace(r"\r", "\r")
                .replace(r"\t", "\t");

            Regex::new(pattern).ok().map(|regex| (regex, replacement))
        })
        .collect()
}

pub fn apply_cleanup_rules(text: &str, rules: &[(Regex, String)]) -> String {
    // Empty means "do not capture". Never fall back to the uncleaned input
    // after crossing the expansion budget.
    bounded_cleanup(text, rules, 8 * 1024 * 1024).unwrap_or_default()
}

fn bounded_cleanup(text: &str, rules: &[(Regex, String)], limit: usize) -> Option<String> {
    if text.len() > limit { return None; }
    let mut input = text.to_owned();
    for (pattern, replacement) in rules {
        let mut result = String::new();
        let mut offset = 0;
        let references = replacement.matches('$').count();
        for (n, captures) in pattern.captures_iter(&input).enumerate() {
            if replacement == "__IGNORE_CAPTURE__" { return Some(replacement.clone()); }
            let matched = captures.get(0)?;
            let rest = &input[offset..matched.start()];
            if n >= 65536 || result.len().saturating_add(rest.len())
                .saturating_add(replacement.len())
                .saturating_add(references.saturating_mul(matched.len())) > limit
            { return None; }
            result.push_str(rest);
            captures.expand(replacement, &mut result);
            offset = matched.end();
        }
        if result.len().saturating_add(input.len() - offset) > limit { return None; }
        result.push_str(&input[offset..]);
        input = result;
    }
    Some(input)
}

pub fn validate_rules(raw: &str, sample: Option<&str>) -> crate::error::AppResult<String> {
    use crate::error::AppError;
    let invalid = |msg: &str| AppError::Validation(msg.into());
    if raw.len() > 32768 || raw.contains('\0') || raw.lines().count() > 256 {
        return Err(invalid("清洗配置限 32 KiB、256 行，不能含空字符。"));
    }
    let mut count = 0;
    for (index, line) in raw.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        count += 1;
        let valid = line.split_once("=>").is_some_and(|(pattern, replace)| {
            let pattern = pattern.trim();
            !pattern.is_empty() && pattern.len() <= 512 && replace.len() <= 1024
                && regex::RegexBuilder::new(pattern).size_limit(512 * 1024).build().is_ok()
        });
        if !valid || count > 64 {
            return Err(invalid(&format!("第 {} 行规则无效。每行使用 正则 => 替换内容，最多 64 条。", index + 1)));
        }
    }
    let Some(sample) = sample else { return Ok(format!("已保存 {count} 条规则。")); };
    if sample.len() > 8192 { return Err(invalid("预览样本限 8 KiB。")); }
    let output = bounded_cleanup(&sample.replace("\r\n", "\n").replace('\r', "\n"),
        &parse_cleanup_rules(raw), 32768).ok_or_else(|| invalid("替换结果过大，已停止预览。"))?;
    if output.trim().is_empty() || output == "__IGNORE_CAPTURE__" {
        return Ok("当前规则会忽略此样本。".into());
    }
    Ok(format!("规则预览（未保存）\n{}{}", output.chars().take(512).collect::<String>(),
        if output.chars().nth(512).is_some() { "…" } else { "" }))
}

/// Only the user-entered draft is used here. Match the capture stage's order
/// and normalization, without reading files, the clipboard or any saved rows.
pub fn preview_for_source(
    global: &str, policies: &str, app: &str, path: &str, sample: &str,
) -> crate::error::AppResult<String> {
    use crate::error::AppError;
    if sample.len() > 8192 || [app, path].iter().any(|s| s.len() > 1024 || s.chars().any(char::is_control)) {
        return Err(AppError::Validation("样本限 8 KiB，来源名称和路径各限 1 KiB。".into()));
    }
    validate_rules(global, None)?;
    let policies = crate::services::settings::checked_app_policies(policies)?;
    let kind = detect_content_type(sample);
    let normalize = |s: &str| s.replace("\r\n", "\n").replace('\r', "\n");
    let mut text = normalize(sample);
    let mut matched = 0;
    let mut apply = |raw: &str| -> crate::error::AppResult<bool> {
        let rules = parse_cleanup_rules(raw);
        if rules.is_empty() { return Ok(true); }
        let output = bounded_cleanup(&text, &rules, 32768)
            .ok_or_else(|| AppError::Validation("替换结果过大，已停止预览。".into()))?;
        if output.trim().is_empty() || output == "__IGNORE_CAPTURE__" { return Ok(false); }
        text = normalize(&output);
        Ok(true)
    };
    for (i, policy) in policies.iter().enumerate() {
        if !policy.enabled || !app_cleanup_policy_matches(policy, app, Some(path), &kind) { continue; }
        matched += 1;
        if policy.action == "ignore" || !apply(&policy.cleanup_rules)? {
            return Ok(format!("第 {} 条应用策略会忽略此样本。", i + 1));
        }
    }
    if !apply(global)? { return Ok("经过应用策略后，全局规则会忽略此样本。".into()); }
    let label = match kind.as_str() { "code" => "代码", "url" => "链接", _ => "文本" };
    let preview: String = text.chars().take(512).collect();
    Ok(format!("{label}样本 · 命中 {matched} 条应用策略，再应用全局清洗（未保存）\n{preview}{}",
        if preview.len() == text.len() { "" } else { "…" }))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCleanupPolicy {
    #[cfg_attr(not(test), allow(dead_code))]
    #[serde(default)]
    pub id: String,
    #[serde(default = "default_policy_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub app_name: String,
    #[serde(default)]
    pub app_path: String,
    #[serde(default = "default_policy_action")]
    pub action: String,
    #[serde(default = "default_policy_content_types")]
    pub content_types: Vec<String>,
    #[serde(default)]
    pub cleanup_rules: String,
}

fn default_policy_enabled() -> bool {
    true
}

fn default_policy_action() -> String {
    "clean".to_string()
}

fn default_policy_content_types() -> Vec<String> {
    vec![
        "text".to_string(),
        "code".to_string(),
        "url".to_string(),
        "rich_text".to_string(),
        "image".to_string(),
        "file".to_string(),
        "video".to_string(),
    ]
}

fn normalize_executable_name(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }

    let segment = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed).trim();
    if segment.is_empty() {
        return None;
    }

    let lower = segment.to_ascii_lowercase();
    let normalized = lower.strip_suffix(".exe").unwrap_or(&lower).trim();
    if normalized.is_empty() {
        None
    } else {
        Some(normalized.to_string())
    }
}

fn executable_name_matches(left: &str, right: &str) -> bool {
    match (
        normalize_executable_name(left),
        normalize_executable_name(right),
    ) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn app_id_matches_process_path(app_id: &str, process_path: &str) -> bool {
    let trimmed_app_id = app_id.trim();
    let trimmed_process_path = process_path.trim();
    if trimmed_app_id.is_empty() || trimmed_process_path.is_empty() || !trimmed_app_id.contains('!')
    {
        return false;
    }

    let package_family = trimmed_app_id.split('!').next().unwrap_or("").trim();
    let Some((package_name, publisher_id)) = package_family.rsplit_once('_') else {
        return false;
    };

    let normalized_path = trimmed_process_path.replace('/', "\\").to_ascii_lowercase();
    let package_name = package_name.trim().to_ascii_lowercase();
    let publisher_id = publisher_id.trim().to_ascii_lowercase();

    !package_name.is_empty()
        && !publisher_id.is_empty()
        && normalized_path.contains(&package_name)
        && normalized_path.contains(&publisher_id)
}

pub fn parse_app_cleanup_policies(raw_policies: &str) -> Vec<AppCleanupPolicy> {
    serde_json::from_str::<Vec<AppCleanupPolicy>>(raw_policies)
        .unwrap_or_default()
        .into_iter()
        .filter(|policy| {
            policy.enabled
                && (!policy.app_path.trim().is_empty() || !policy.app_name.trim().is_empty())
        })
        .collect()
}

pub fn app_cleanup_policy_matches(
    policy: &AppCleanupPolicy,
    source_app: &str,
    source_app_path: Option<&str>,
    content_type: &str,
) -> bool {
    let allowed = if policy.action.eq_ignore_ascii_case("ignore") {
        // If we are ignoring an app, we should be aggressive in matching unless types are specifically filtered
        policy.content_types.is_empty()
            || policy
                .content_types
                .iter()
                .any(|kind| kind.eq_ignore_ascii_case(content_type))
    } else {
        !policy.content_types.is_empty()
            && policy
                .content_types
                .iter()
                .any(|kind| kind.eq_ignore_ascii_case(content_type))
    };
    if !allowed {
        return false;
    }

    let source_app = source_app.trim();
    let source_app_path = source_app_path.unwrap_or("").trim();
    // An unresolved source cannot rule out any enabled ignore rule for
    // this content type. Never guess which app's cleanup rules to apply.
    if source_app_path.is_empty() && (source_app.is_empty() || source_app.eq_ignore_ascii_case("Unknown")) {
        return policy.action.eq_ignore_ascii_case("ignore");
    }
    let policy_path = policy.app_path.trim();
    if !policy_path.is_empty() && !source_app_path.is_empty() {
        if policy_path.len() >= 2 && policy_path.starts_with('/') && policy_path.ends_with('/') {
            let re_str = &policy_path[1..policy_path.len() - 1];
            if let Ok(re) = Regex::new(re_str) {
                if re.is_match(source_app_path) {
                    return true;
                }
            }
        }
        if policy_path.eq_ignore_ascii_case(source_app_path) {
            return true;
        }
        if executable_name_matches(policy_path, source_app_path)
            || app_id_matches_process_path(policy_path, source_app_path)
        {
            return true;
        }
    }

    let policy_name = policy.app_name.trim();
    if !policy_name.is_empty() {
        if policy_name.len() >= 2 && policy_name.starts_with('/') && policy_name.ends_with('/') {
            let re_str = &policy_name[1..policy_name.len() - 1];
            if let Ok(re) = Regex::new(re_str) {
                if re.is_match(source_app) {
                    return true;
                }
            }
        }
        if policy_name.eq_ignore_ascii_case(source_app) {
            return true;
        }
        if executable_name_matches(policy_name, source_app)
            || executable_name_matches(policy_name, source_app_path)
        {
            return true;
        }
    }

    if !policy_path.is_empty()
        && !source_app.is_empty()
        && executable_name_matches(policy_path, source_app)
    {
        return true;
    }
    false
}

#[cfg(test)]
pub fn embed_local_images(html: &str, data_dir: &Path) -> String {
    let re = match Regex::new(r#"(<img\s+[^>]*src=["'])([^"']+)(["'][^>]*>)"#) {
        Ok(r) => r,
        Err(_) => return html.to_string(),
    };

    re.replace_all(html, |caps: &regex::Captures| {
        let prefix = &caps[1];
        let src = &caps[2];
        let suffix = &caps[3];

        let is_local = src.starts_with("file://")
            || (src.len() > 2
                && src.chars().nth(1) == Some(':')
                && (src.chars().nth(2) == Some('\\') || src.chars().nth(2) == Some('/')));

        if is_local {
            let path_str = if src.starts_with("file://") {
                let raw_path = src.trim_start_matches("file://");
                if raw_path.starts_with('/') && raw_path.chars().nth(2) == Some(':') {
                    &raw_path[1..]
                } else {
                    raw_path
                }
            } else {
                src
            };

            let decoded_path = decode(path_str)
                .map(|p| p.into_owned())
                .unwrap_or(path_str.to_string());
            let clean_path = decoded_path
                .split('?')
                .next()
                .unwrap_or(&decoded_path)
                .split('#')
                .next()
                .unwrap_or(&decoded_path);

            let path = std::path::Path::new(clean_path);
            if let Some(resource) =
                read_local_image(path, &clipboard_image_roots(data_dir), LOCAL_IMAGE_MAX_BYTES)
            {
                let b64 = general_purpose::STANDARD.encode(&resource.bytes);
                return format!(
                    "{}data:{};base64,{}{}",
                    prefix, resource.mime, b64, suffix
                );
            }
        }

        format!("{}{}{}", prefix, src, suffix)
    })
    .to_string()
}

#[cfg(test)]
pub fn process_local_images_in_html(html: &str, data_dir: &std::path::Path) -> String {
    let attachments_dir = data_dir.join("attachments");
    if !attachments_dir.exists() {
        let _ = std::fs::create_dir_all(&attachments_dir);
    }

    let re = match Regex::new(r#"(<img\s+[^>]*src=["'])([^"']+)(["'][^>]*>)"#) {
        Ok(r) => r,
        Err(_) => return html.to_string(),
    };

    re.replace_all(html, |caps: &regex::Captures| {
        let prefix = &caps[1];
        let src = &caps[2];
        let suffix = &caps[3];

        let is_local = src.starts_with("file://")
            || (src.len() > 2
                && src.chars().nth(1) == Some(':')
                && (src.chars().nth(2) == Some('\\') || src.chars().nth(2) == Some('/')));

        if is_local {
            let path_str = if src.starts_with("file://") {
                let raw_path = src.trim_start_matches("file://");
                if raw_path.starts_with('/') && raw_path.chars().nth(2) == Some(':') {
                    &raw_path[1..]
                } else {
                    raw_path
                }
            } else {
                src
            };

            let decoded_path = decode(path_str)
                .map(|p| p.into_owned())
                .unwrap_or(path_str.to_string());
            let clean_path = decoded_path
                .split('?')
                .next()
                .unwrap_or(&decoded_path)
                .split('#')
                .next()
                .unwrap_or(&decoded_path);
            let path = std::path::Path::new(clean_path);

            if let Some(resource) =
                read_local_image(path, &clipboard_image_roots(data_dir), LOCAL_IMAGE_MAX_BYTES)
            {
                if let Some(file_src) = save_image_bytes_to_attachments(
                    &resource.bytes,
                    resource.extension,
                    &attachments_dir,
                ) {
                    return format!("{}{}{}", prefix, file_src, suffix);
                }
            }
        }

        format!("{}{}{}", prefix, src, suffix)
    })
    .to_string()
}

#[cfg(test)]
mod local_resource_tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn captured_resources_validate_bytes_and_preserve_only_images() {
        let dir = std::env::temp_dir().join(format!("tiez-resource-capture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(1, 1)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let source = dir.join("cache.jpg");
        let private = dir.join("private.txt");
        std::fs::write(&source, png.into_inner()).unwrap();
        std::fs::write(&private, b"private local text").unwrap();
        let html = format!(
            "<img src=\"file:///{}\"><img src=\"file:///{}\">",
            source.to_string_lossy().replace('\\', "/"),
            private.to_string_lossy().replace('\\', "/")
        );
        let captured = process_local_images_in_html(&html, &dir);
        assert!(captured.contains("attachments/img_"));
        assert!(captured.contains(".png\""));
        assert!(captured.contains("private.txt"));
        assert_eq!(std::fs::read_dir(dir.join("attachments")).unwrap().count(), 1);
        let embedded = embed_local_images(&html, &dir);
        assert!(embedded.contains("data:image/png;base64,"));
        assert!(!embedded.contains(&general_purpose::STANDARD.encode(b"private local text")));
        assert!(embedded.contains("private.txt"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

fn decode_cf_html_bytes(bytes: &[u8], wide: bool) -> Option<std::borrow::Cow<'_, str>> {
    if wide {
        if bytes.len() % 2 != 0 { return None; }
        let units: Vec<_> = bytes.chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16(&units).ok().map(std::borrow::Cow::Owned)
    } else {
        std::str::from_utf8(bytes).ok().map(std::borrow::Cow::Borrowed)
    }
}

#[derive(Default)]
struct CfHtmlHeader {
    end: usize,
    document: [Option<usize>; 2],
    fragment: [Option<usize>; 2],
}

// Only a leading protocol header supplies offsets. Project the bounded
// prefix to ASCII (one byte per code unit), never decode the body here.
fn cf_html_header(raw: &[u8], wide: bool) -> Option<CfHtmlHeader> {
    static VERSION: OnceLock<Regex> = OnceLock::new();
    static FIELD: OnceLock<Regex> = OnceLock::new();
    let stride = if wide { 2 } else { 1 };
    let bom = if wide && raw.starts_with(b"\xff\xfe") { 2 }
        else if !wide && raw.starts_with(b"\xef\xbb\xbf") { 3 } else { 0 };
    let mut units = raw[bom..raw.len().min(16 * 1024)].chunks_exact(stride).map(|unit| {
        if unit[0].is_ascii() && (!wide || unit[1] == 0) { unit[0] } else { b'?' }
    }).enumerate().skip_while(|(_, ch)| ch.is_ascii_whitespace());
    let (first, b'V' | b'v') = units.next()? else { return None; };
    let prefix: String = std::iter::once(b'V').chain(units.map(|(_, byte)| byte))
        .take_while(|&byte| byte != b'<' && byte != 0).map(char::from).collect();
    let mut cursor = VERSION.get_or_init(|| {
        Regex::new(r"(?i)^version:[ \t]*[0-9]+\.[0-9]+[ \r\n\t]+").unwrap()
    }).find(&prefix)?.end();
    let field = FIELD.get_or_init(|| Regex::new(
        r"(?i)^[ \r\n\t]*(?:(StartHTML|EndHTML|StartFragment|EndFragment|StartSelection|EndSelection):[ \t]*(-1|[0-9]+)|SourceURL:[ \t]*[^ \t\r\n]+)"
    ).unwrap());
    let mut header = CfHtmlHeader::default();
    while let Some(fields) = field.captures(&prefix[cursor..]) {
        cursor += fields.get(0)?.end();
        let Some(key) = fields.get(1) else { continue; };
        let value = fields.get(2)?.as_str().parse::<usize>().ok();
        match key.as_str().to_ascii_lowercase().as_str() {
            "starthtml" => header.document[0] = value,
            "endhtml" => header.document[1] = value,
            "startfragment" => header.fragment[0] = value,
            "endfragment" => header.fragment[1] = value,
            _ => {}
        }
    }
    if prefix.as_bytes().get(cursor).is_some_and(|c| !c.is_ascii_whitespace()) {
        return None;
    }
    header.end = bom + (first + cursor) * stride;
    (header.document.iter().all(Option::is_some) || header.fragment.iter().all(Option::is_some))
        .then_some(header)
}

fn cf_html_payload(raw: &[u8], wide: bool, header: Option<&CfHtmlHeader>) -> Option<String> {
    let stride = if wide { 2 } else { 1 };
    let body = if let Some(header) = header {
        // Each range stands alone. Bad trailing bytes outside it are irrelevant.
        for (range, full) in [(header.document, true), (header.fragment, false)] {
            let [Some(start), Some(end)] = range else { continue; };
            if start < header.end || start >= end || start % stride != 0 || end % stride != 0 {
                continue;
            }
            if let Some(text) = raw.get(start..end).and_then(|part| decode_cf_html_bytes(part, wide)) {
                if !text.trim().is_empty() {
                    return Some(if full { text.into_owned() } else { repair_html_fragment(&text) });
                }
            }
        }
        raw.get(header.end..)?
    } else {
        raw
    };

    // Search markers in the original encoding, including when decoding all
    // the bytes would fail. No header recognition below this point.
    let marker = |bytes: &[u8], label: &str| {
        let encoded: Vec<u8> = if wide {
            label.encode_utf16().flat_map(u16::to_le_bytes).collect()
        } else {
            label.as_bytes().to_vec()
        };
        bytes.windows(encoded.len()).step_by(stride).position(|part| part == encoded)
            .map(|index| (index * stride, encoded.len()))
    };
    if let Some((start, len)) = marker(body, "<!--StartFragment-->") {
        let rest = &body[start + len..];
        if let Some((end, _)) = marker(rest, "<!--EndFragment-->") {
            if let Some(fragment) = decode_cf_html_bytes(&rest[..end], wide) {
                return Some(repair_html_fragment(&fragment));
            }
        }
    }
    let text = decode_cf_html_bytes(body, wide)?;
    let text = text.trim_start_matches('\u{feff}').trim();
    if looks_like_html_fragment_shallow(text) {
        return Some(repair_html_fragment(text));
    }
    header.and_then(|_| text.find('<')).map(|start| repair_html_fragment(&text[start..]))
}

pub fn parse_cf_html(raw: &[u8]) -> Option<String> {
    // CF_HTML is UTF-8. Some legacy publishers use UTF-16LE without a
    // BOM and put whitespace before the version or opening tag.
    let mut pairs = raw.chunks_exact(2).skip_while(|unit| unit[1] == 0 && unit[0].is_ascii_whitespace());
    let wide = raw.starts_with(b"\xff\xfe")
        || (matches!(pairs.next(), Some([b'<' | b'V' | b'v', 0]))
            && pairs.next().is_some_and(|unit| unit[0].is_ascii_graphic() && unit[1] == 0));
    let end = if wide {
        raw.chunks_exact(2).position(|pair| pair == [0, 0]).map(|units| units * 2)
    } else {
        raw.iter().position(|&byte| byte == 0)
    };
    let raw = &raw[..end.unwrap_or(raw.len())];
    let header = cf_html_header(raw, wide);
    cf_html_payload(raw, wide, header.as_ref())
}

#[cfg(test)]
mod classification_tests {
    use super::*;

    mod detect_content_type_tests {
        use super::*;

        #[test]
        fn http_url() {
            assert_eq!(detect_content_type("http://example.com"), "url");
        }

        #[test]
        fn https_url() {
            assert_eq!(detect_content_type("https://example.com/path?q=1"), "url");
        }

        #[test]
        fn ftp_url() {
            assert_eq!(
                detect_content_type("ftp://files.example.com/doc.pdf"),
                "url"
            );
        }

        #[test]
        fn custom_protocol_url() {
            assert_eq!(detect_content_type("myapp+custom://open/page"), "url");
        }

        #[test]
        fn www_url() {
            assert_eq!(detect_content_type("www.example.com"), "url");
        }

        #[test]
        fn url_with_whitespace() {
            assert_eq!(detect_content_type("  https://example.com  "), "url");
        }

        #[test]
        fn plain_text_not_url() {
            assert_eq!(detect_content_type("hello world"), "text");
        }

        #[test]
        fn colon_slash_slash_in_plain_text_no_valid_scheme() {
            // "://foo" alone — the part before :// is empty
            assert_eq!(detect_content_type("://foo"), "text");
        }

        #[test]
        fn code_snippet() {
            assert_eq!(
                detect_content_type("const x = 1; function foo() {}"),
                "code"
            );
        }
    }

    mod contains_sensitive_info_tests {
        use super::*;

        fn kinds(list: &[&str]) -> Vec<String> {
            list.iter().map(|s| s.to_string()).collect()
        }

        #[test]
        fn detects_url() {
            assert!(contains_sensitive_info(
                "visit https://secret.internal/admin",
                &kinds(&["url"]),
                &[],
            ));
        }

        #[test]
        fn detects_ftp_url() {
            assert!(contains_sensitive_info(
                "ftp://files.company.com/secret.zip",
                &kinds(&["url"]),
                &[],
            ));
        }

        #[test]
        fn detects_www_url() {
            assert!(contains_sensitive_info(
                "visit www.example.com/admin",
                &kinds(&["url"]),
                &[],
            ));
        }

        #[test]
        fn no_url_kind_skips_url_check() {
            assert!(!contains_sensitive_info(
                "https://example.com",
                &kinds(&["phone"]),
                &[],
            ));
        }

        #[test]
        fn detects_phone() {
            assert!(contains_sensitive_info(
                "call me 13812345678",
                &kinds(&["phone"]),
                &[],
            ));
        }

        #[test]
        fn detects_email() {
            assert!(contains_sensitive_info(
                "send to user@example.com",
                &kinds(&["email"]),
                &[],
            ));
        }

        #[test]
        fn skips_data_uri() {
            assert!(!contains_sensitive_info(
                "data:image/png;base64,iVBOR...",
                &kinds(&["url", "phone", "email"]),
                &[],
            ));
        }

        #[test]
        fn skips_oversized_text() {
            let big = "a".repeat(5001);
            assert!(!contains_sensitive_info(&big, &kinds(&["phone"]), &[],));
        }

        #[test]
        fn custom_regex_rule() {
            assert!(contains_sensitive_info(
                "order-12345",
                &kinds(&[]),
                &["order-\\d+".to_string()],
            ));
        }
    }
}

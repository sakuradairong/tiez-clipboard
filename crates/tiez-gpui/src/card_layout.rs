//! Stable logical-pixel geometry shared by the virtual list and card renderer.
//! Selection, hover, decoding and window width never change a row's height.

use tiez_core::domain::models::ClipboardEntry;

pub const IMAGE_HEIGHT: f32 = 100.0;
pub const HEADER_HEIGHT: f32 = 26.0;

#[derive(Clone, Copy)]
pub struct CardLayout {
    pub height: f32,
    pub body_height: f32,
    pub text_lines: usize,
    pub tag_height: f32,
}

pub fn for_entry(entry: &ClipboardEntry, item_font: i32, tag_font: i32) -> CardLayout {
    let text_lines = entry.preview.lines().take(2).count().max(1);
    let body_height = if entry.content_type == "image" {
        IMAGE_HEIGHT
    } else {
        (item_font.clamp(11, 18) as f32 * 1.35).ceil() * text_lines as f32
    };
    let tag_height = if entry.tags.is_empty() { 0.0 }
        else { (tag_font.clamp(8, 14) as f32 * 1.3).ceil() + 2.0 };
    // 4 gap + 2 border + 8 padding + 26 header + 4 body separation.
    let minimum = if entry.content_type == "image" { 145.0 } else { 67.0 };
    CardLayout { height: (44.0 + body_height + tag_height).max(minimum), body_height, text_lines, tag_height }
}

#[derive(Clone, Copy, PartialEq)]
pub struct RowKey {
    pub id: i64,
    pub height: f32,
}

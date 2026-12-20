//! Card images are viewport-sized. Original files remain available for paste,
//! export and the full preview.
use std::collections::HashMap;
use std::sync::Arc;

use gpui::{App, RenderImage};

const MAX_ITEMS: usize = 96;
const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_DECODES: usize = 2;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Key {
    pub(crate) path: String,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) external: bool,
}

struct Entry {
    key: Key,
    image: Option<Arc<RenderImage>>,
    bytes: usize,
    last_used: u64,
}

#[derive(Default)]
pub(crate) struct Cache {
    entries: HashMap<(i64, bool), Entry>,
    // A false slot still counts against the cap until its decoder returns.
    pending: HashMap<(i64, bool), (Key, bool)>,
    bytes: usize,
    clock: u64,
}

impl Cache {
    /// A cached failure suppresses repeated file opens during paint.
    pub(crate) fn get(&mut self, id: (i64, bool), path: &str, width: u32, height: u32)
        -> Option<Option<Arc<RenderImage>>>
    {
        let entry = self.entries.get_mut(&id).filter(|row|
            row.key.path == path && row.key.width == width && row.key.height == height)?;
        self.clock += 1;
        entry.last_used = self.clock;
        Some(entry.image.clone())
    }

    pub(crate) fn begin(&mut self, id: (i64, bool), key: &Key) -> bool {
        if let Some((running, valid)) = self.pending.get_mut(&id) {
            if running != key {
                *valid = false;
            }
            return false;
        }
        if self.pending.len() >= MAX_DECODES {
            return false;
        }
        self.pending.insert(id, (key.clone(), true));
        true
    }

    pub(crate) fn finish(&mut self, id: (i64, bool), image: Option<Arc<RenderImage>>, cx: &mut App) {
        let Some((key, true)) = self.pending.remove(&id) else { return };
        let bytes = image.as_ref().map_or(0, |image| {
            let size = image.size(0);
            i32::from(size.width) as usize * i32::from(size.height) as usize * 4
        });
        self.remove(id, cx);
        self.clock += 1;
        self.bytes += bytes;
        self.entries.insert(id, Entry { key, image, bytes, last_used: self.clock });
        // Hold one image even if a single extreme-sized viewport exceeds
        // the budget, so it can paint without entering a decode loop.
        while self.entries.len() > MAX_ITEMS || (self.bytes > MAX_BYTES && self.entries.len() > 1) {
            let oldest = *self.entries.iter().min_by_key(|(_, entry)| entry.last_used)
                .expect("over-budget cache is nonempty").0;
            self.remove(oldest, cx);
        }
    }

    fn remove(&mut self, id: (i64, bool), cx: &mut App) {
        if let Some(entry) = self.entries.remove(&id) {
            self.bytes -= entry.bytes;
            if let Some(image) = entry.image { cx.drop_image(image, None); }
        }
    }

    pub(crate) fn invalidate(&mut self, id: i64, path: Option<&str>, cx: &mut App) {
        for purpose in [false, true] {
            let key = (id, purpose);
            self.remove(key, cx);
            if let Some((_, valid)) = self.pending.get_mut(&key) { *valid = false; }
        }
        if let Some(path) = path {
            let aliases: Vec<_> = self.entries.iter().filter_map(|(id, item)|
                (item.key.path == path).then_some(*id)).collect();
            for id in aliases { self.remove(id, cx); }
            for (key, valid) in self.pending.values_mut() {
                if key.path == path { *valid = false; }
            }
        }
    }

    pub(crate) fn on_summon(&mut self, cx: &mut App) {
        // A linked file can change while hidden without a clipboard event.
        let expired: Vec<_> = self.entries.iter().filter_map(|(id, entry)|
            (entry.key.external || entry.image.is_none()).then_some(*id)).collect();
        for id in expired { self.remove(id, cx); }
        for (key, valid) in self.pending.values_mut() {
            if key.external { *valid = false; }
        }
    }

    pub(crate) fn clear(&mut self, cx: &mut App) {
        for entry in self.entries.drain().map(|(_, entry)| entry) {
            if let Some(image) = entry.image { cx.drop_image(image, None); }
        }
        self.bytes = 0;
        for (_, valid) in self.pending.values_mut() { *valid = false; }
    }
}

pub(crate) fn decode_card(key: &Key) -> Option<Arc<RenderImage>> {
    decode(&key.path, Some((key.width, key.height)))
}

pub(crate) fn decode(path: &str, bounds: Option<(u32, u32)>) -> Option<Arc<RenderImage>> {
    // Guess from bytes as before, using bounded buffered I/O in the decoder
    // instead of holding both the entire compressed file and the pixel buffer.
    let mut image = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?;
    if let Some((width, height)) = bounds {
        if image.width() > width || image.height() > height {
            // Average source pixel blocks before the final Lanczos pass on
            // large reductions. This preserves antialiasing while keeping
            // the expensive resampling pass close to the display size.
            if image.width() > width.saturating_mul(4) || image.height() > height.saturating_mul(4) {
                image = image.thumbnail(width.saturating_mul(2), height.saturating_mul(2));
            }
            image = image.resize(width, height, image::imageops::FilterType::Lanczos3);
        }
    }
    let mut rgba = image.into_rgba8();
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(rgba)])))
}

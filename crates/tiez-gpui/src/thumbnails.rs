//! Card images are viewport-sized. Original files remain available for paste,
//! export and the full preview.
use std::collections::HashMap;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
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

#[derive(Debug, Default)]
pub enum DetailImage {
    #[default]
    Idle,
    Pending { _job: DetailJob },
    Ready(Option<Arc<RenderImage>>),
}

#[derive(Debug, Default)]
pub struct DetailJob {
    pub(crate) cancelled: Arc<AtomicBool>,
}

impl Drop for DetailJob {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

pub(crate) fn decode_detail(
    snapshot: &tiez_core::DetailSnapshot, (width, height): (u32, u32), cancelled: &AtomicBool,
) -> Option<Arc<RenderImage>> {
    let bounds = Some((width.clamp(1, 4096), height.clamp(1, 4096)));
    if let Some(file) = snapshot.open_image().ok()? {
        if file.metadata().ok()?.len() > tiez_core::database::MAX_ENCODED_IMAGE_BYTES as u64 {
            return None;
        }
        return decode_file_with_cancel(file, bounds, cancelled);
    }
    let (header, payload) = snapshot.entry.content.split_once(',')?;
    if !header.starts_with("data:image/") || !header.ends_with(";base64")
        || payload.len() > tiez_core::database::MAX_ENCODED_IMAGE_BYTES.div_ceil(3) * 4
    {
        return None;
    }
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, payload).ok()?;
    if bytes.len() > tiez_core::database::MAX_ENCODED_IMAGE_BYTES { return None; }
    decode_reader(std::io::Cursor::new(bytes), bounds, cancelled)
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
    // A cancelled slot still counts against the cap until its decoder returns.
    pending: HashMap<(i64, bool), (Key, Arc<AtomicBool>)>,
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

    pub(crate) fn begin(&mut self, id: (i64, bool), key: &Key) -> Option<Arc<AtomicBool>> {
        if let Some((running, cancelled)) = self.pending.get(&id) {
            if running != key {
                cancelled.store(true, Ordering::Release);
            }
            return None;
        }
        if self.pending.len() >= MAX_DECODES {
            return None;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        self.pending.insert(id, (key.clone(), cancelled.clone()));
        Some(cancelled)
    }

    pub(crate) fn finish(&mut self, id: (i64, bool), image: Option<Arc<RenderImage>>, cx: &mut App) {
        let Some((key, cancelled)) = self.pending.remove(&id) else { return };
        if cancelled.load(Ordering::Acquire) { return; }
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
            if let Some((_, cancelled)) = self.pending.get(&key) { cancelled.store(true, Ordering::Release); }
        }
        if let Some(path) = path {
            let aliases: Vec<_> = self.entries.iter().filter_map(|(id, item)|
                (item.key.path == path).then_some(*id)).collect();
            for id in aliases { self.remove(id, cx); }
            for (key, cancelled) in self.pending.values() {
                if key.path == path { cancelled.store(true, Ordering::Release); }
            }
        }
    }

    pub(crate) fn on_summon(&mut self, cx: &mut App) {
        // A linked file can change while hidden without a clipboard event.
        let expired: Vec<_> = self.entries.iter().filter_map(|(id, entry)|
            (entry.key.external || entry.image.is_none()).then_some(*id)).collect();
        for id in expired { self.remove(id, cx); }
        for (key, cancelled) in self.pending.values() {
            if key.external { cancelled.store(true, Ordering::Release); }
        }
    }

    pub(crate) fn clear(&mut self, cx: &mut App) {
        for entry in self.entries.drain().map(|(_, entry)| entry) {
            if let Some(image) = entry.image { cx.drop_image(image, None); }
        }
        self.bytes = 0;
        self.cancel_outside(|_| false);
    }

    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) fn cancel_outside(&self, visible: impl Fn((i64, bool)) -> bool) {
        for (&id, (_, cancelled)) in &self.pending {
            if !visible(id) { cancelled.store(true, Ordering::Release); }
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DiskRequest {
    key: tiez_core::thumbnail_cache::Key,
    data: Option<Vec<u8>>,
    cancelled: Arc<AtomicBool>,
    reply: smol::channel::Sender<Option<Vec<u8>>>,
}

impl DiskRequest {
    pub(crate) fn run(self, core: &tiez_core::Core) {
        let bytes = if let Some(data) = self.data {
            core.write_card_thumbnail(&self.key, &data, &self.cancelled);
            None
        } else {
            core.read_card_thumbnail(&self.key, &self.cancelled)
        };
        let _ = self.reply.try_send(bytes);
    }
}

pub(crate) async fn load_card(
    key: Key, public_id: Option<i64>, cancelled: Arc<AtomicBool>,
    ops: std::sync::mpsc::Sender<crate::ops::OpRequest>, executor: gpui::BackgroundExecutor,
) -> Option<Arc<RenderImage>> {
    let disk_key = if let Some(id) = public_id {
        let path = key.path.clone();
        let (width, height) = (key.width, key.height);
        executor.spawn(async move { tiez_core::thumbnail_cache::Key::new(id, Path::new(&path), width, height) }).await
    } else { None };
    if let Some(disk_key) = &disk_key {
        let (reply, receiver) = smol::channel::bounded(1);
        let request = DiskRequest { key: disk_key.clone(), data: None, cancelled: cancelled.clone(), reply };
        if ops.send(crate::ops::OpRequest::CardThumbnail(request)).is_ok() {
            if let Ok(Some(bytes)) = receiver.recv().await {
                if let Some(image) = card_from_bytes(&key, bytes) { return Some(image); }
            }
        }
    }
    let token = cancelled.clone();
    let source = disk_key.as_ref().and_then(tiez_core::thumbnail_cache::Key::source_for_decode);
    let can_publish = source.is_some();
    let image = executor.spawn(async move {
        if let Some(file) = source {
            decode_file_with_cancel(file, Some((key.width, key.height)), &token)
        } else {
            decode_card(&key, &token)
        }
    }).await?;
    if let Some(disk_key) = disk_key.filter(|_| can_publish) {
        if !cancelled.load(Ordering::Acquire) {
            let (reply, receiver) = smol::channel::bounded(1);
            let request = DiskRequest { key: disk_key, data: card_bytes(&image), cancelled, reply };
            if request.data.is_some() && ops.send(crate::ops::OpRequest::CardThumbnail(request)).is_ok() {
                let _ = receiver.recv().await;
            }
        }
    }
    Some(image)
}

pub(crate) fn card_bytes(image: &RenderImage) -> Option<Vec<u8>> {
    let size = image.size(0);
    let pixels = image.as_bytes(0)?;
    let mut data = Vec::with_capacity(8 + pixels.len());
    data.extend(i32::from(size.width).to_le_bytes());
    data.extend(i32::from(size.height).to_le_bytes());
    data.extend(pixels);
    Some(data)
}

pub(crate) fn card_from_bytes(key: &Key, mut data: Vec<u8>) -> Option<Arc<RenderImage>> {
    let width = u32::from_le_bytes(data.get(..4)?.try_into().ok()?);
    let height = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?);
    if width == 0 || height == 0 || width > key.width || height > key.height
        || u64::from(width) * u64::from(height) * 4 != (data.len() - 8) as u64 {
        return None;
    }
    data.drain(..8);
    Some(render_bgra(image::RgbaImage::from_raw(width, height, data)?))
}

pub(crate) fn decode_card(key: &Key, cancelled: &AtomicBool) -> Option<Arc<RenderImage>> {
    decode_with_cancel(&key.path, Some((key.width, key.height)), cancelled)
}

pub(crate) fn decode(path: &str, bounds: Option<(u32, u32)>) -> Option<Arc<RenderImage>> {
    decode_with_cancel(path, bounds, &AtomicBool::new(false))
}

struct CancelReader<'a> {
    file: std::fs::File,
    cancelled: &'a AtomicBool,
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) { return Err(io::Error::other("obsolete thumbnail")); }
    Ok(())
}

impl Read for CancelReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        check_cancelled(self.cancelled)?;
        self.file.read(buffer)
    }
}

impl Seek for CancelReader<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        check_cancelled(self.cancelled)?;
        self.file.seek(position)
    }
}

fn decode_with_cancel(path: &str, bounds: Option<(u32, u32)>, cancelled: &AtomicBool) -> Option<Arc<RenderImage>> {
    let file = std::fs::File::open(path).ok()?;
    decode_file_with_cancel(file, bounds, cancelled)
}

fn decode_file_with_cancel(file: std::fs::File, bounds: Option<(u32, u32)>, cancelled: &AtomicBool) -> Option<Arc<RenderImage>> {
    decode_reader(BufReader::new(CancelReader { file, cancelled }), bounds, cancelled)
}

fn decode_reader(reader: impl io::BufRead + Seek, bounds: Option<(u32, u32)>, cancelled: &AtomicBool) -> Option<Arc<RenderImage>> {
    check_cancelled(cancelled).ok()?;
    let mut decoder = image::ImageReader::new(reader).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    decoder.limits(limits);
    let mut image = decoder.decode().ok()?;
    check_cancelled(cancelled).ok()?;
    if let Some((width, height)) = bounds {
        if image.width() > width || image.height() > height {
            // Average source pixel blocks before the final Lanczos pass on
            // large reductions. This preserves antialiasing while keeping
            // the expensive resampling pass close to the display size.
            if image.width() > width.saturating_mul(4) || image.height() > height.saturating_mul(4) {
                image = image.thumbnail(width.saturating_mul(2), height.saturating_mul(2));
                check_cancelled(cancelled).ok()?;
            }
            image = image.resize(width, height, image::imageops::FilterType::Lanczos3);
        }
    }
    check_cancelled(cancelled).ok()?;
    let mut rgba = image.into_rgba8();
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(render_bgra(rgba))
}

fn render_bgra(rgba: image::RgbaImage) -> Arc<RenderImage> {
    Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(rgba)]))
}

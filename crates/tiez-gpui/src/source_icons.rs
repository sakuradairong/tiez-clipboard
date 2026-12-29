//! Resource extraction only, off the GPUI thread. No executable launch,
//! file association, network fetch, or persistent icon cache.
use crate::model::PanelModel;
use gpui::{AppContext, Context, RenderImage};
use std::{collections::{HashMap, HashSet, VecDeque}, sync::Arc};
#[cfg(windows)]
use windows::Win32::{
    Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, SelectObject,
        BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP, HDC,
    },
    UI::{
        Shell::ExtractIconExW,
        WindowsAndMessaging::{DestroyIcon, DrawIconEx, DI_NORMAL, HICON},
    },
};

type Icon = Arc<RenderImage>;
const SIZE: i32 = 32;
const CAPACITY: usize = 96;

#[derive(Default)]
pub struct Cache {
    enabled: bool,
    pending: HashSet<String>,
    loaded: HashMap<String, Option<Icon>>,
    order: VecDeque<String>,
}

impl Cache {
    pub fn enable(&mut self, enabled: bool, cx: &mut Context<PanelModel>) {
        self.enabled = enabled;
        if !enabled {
            for image in self.loaded.drain().filter_map(|(_, image)| image) {
                cx.drop_image(image, None);
            }
            self.order.clear();
        }
    }
}

impl PanelModel {
    pub(crate) fn source_icon(&mut self, index: usize, cx: &mut Context<Self>) -> Option<Icon> {
        if !self.visible || self.desktop.quitting || !self.icons.enabled { return None; }
        let entry = self.entries.get(index)?;
        let path = entry.source_app_path.as_ref()?;
        let name = &entry.source_app;
        if path.len() > 4096 || name.len() > 1024 || !source_path_matches(path, name)
            || tiez_core::database::has_sensitive_tag(&entry.tags)
            || tiez_core::domain::models::is_sync_source(name) { return None; }
        if let Some(icon) = self.icons.loaded.get(path) { return icon.clone(); }
        if self.icons.pending.len() >= 4 || !self.icons.pending.insert(path.clone()) { return None; }
        let (raw, key, name) = (path.clone(), path.clone(), name.clone());
        let job = cx.background_spawn(async move {
            tiez_core::infrastructure::windows_api::window_tracker::with_icon_source(&raw, &name, extract)
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |model, cx| {
                let cache = &mut model.icons;
                cache.pending.remove(&key);
                if !cache.enabled { return; }
                if cache.order.len() >= CAPACITY {
                    if let Some(old) = cache.order.pop_front() {
                        if let Some(Some(image)) = cache.loaded.remove(&old) { cx.drop_image(image, None); }
                    }
                }
                cache.order.push_back(key.clone());
                cache.loaded.insert(key, result);
                if model.visible { cx.notify(); }
            });
        }).detach();
        None
    }
}

#[cfg(windows)]
struct Drawing {
    icon: HICON,
    dc: HDC,
    bitmap: HBITMAP,
}

#[cfg(windows)]
impl Drop for Drawing {
    fn drop(&mut self) {
        unsafe {
            if !self.dc.is_invalid() { let _ = DeleteDC(self.dc); }
            if !self.bitmap.is_invalid() { let _ = DeleteObject(self.bitmap.into()); }
            if !self.icon.is_invalid() { let _ = DestroyIcon(self.icon); }
        }
    }
}

fn source_path_matches(path: &str, name: &str) -> bool {
    if path.ends_with(name) { return true; }
    #[cfg(target_os = "macos")]
    {
        let file = std::path::Path::new(path);
        return file.file_stem().and_then(|s| s.to_str()).is_some_and(|stem| {
            stem.eq_ignore_ascii_case(name) || name.eq_ignore_ascii_case(stem)
        }) || file.file_name().and_then(|s| s.to_str()).is_some_and(|file| file.eq_ignore_ascii_case(name));
    }
    #[cfg(not(target_os = "macos"))]
    false
}

#[cfg(target_os = "macos")]
fn extract(path: &std::ffi::OsStr) -> Option<Icon> {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::NSString;
    let path = path.to_str()?;
    let image = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(path));
    let tiff = image.TIFFRepresentation()?;
    let decoded = image::load_from_memory(&tiff.to_vec()).ok()?.into_rgba8();
    let resized = image::imageops::resize(&decoded, 32, 32, image::imageops::FilterType::Triangle);
    Some(Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(resized)])))
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn extract(_path: &std::ffi::OsStr) -> Option<Icon> {
    None
}

#[cfg(windows)]
fn extract(path: &std::ffi::OsStr) -> Option<Icon> {
    use std::os::windows::ffi::OsStrExt;
    let path = path.encode_wide().chain([0]).collect::<Vec<_>>();
    let mut draw = Drawing { icon: HICON::default(), dc: HDC::default(), bitmap: HBITMAP::default() };
    // ExtractIconEx reads the first embedded icon resource. Draw into a
    // top-down private BGRA surface, then copy before releasing GDI handles.
    unsafe {
        if ExtractIconExW(windows::core::PCWSTR(path.as_ptr()), 0, Some(&mut draw.icon), None, 1) != 1
            || draw.icon.is_invalid() { return None; }
        draw.dc = CreateCompatibleDC(None);
        if draw.dc.is_invalid() { return None; }
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: SIZE, biHeight: -SIZE,
            biPlanes: 1, biBitCount: 32, ..Default::default()
        };
        let mut pixels = std::ptr::null_mut();
        draw.bitmap = CreateDIBSection(Some(draw.dc), &info, DIB_RGB_COLORS, &mut pixels, None, 0).ok()?;
        if pixels.is_null() || draw.bitmap.is_invalid() { return None; }
        let len = (SIZE * SIZE * 4) as usize;
        std::ptr::write_bytes(pixels.cast::<u8>(), 0, len);
        let old = SelectObject(draw.dc, draw.bitmap.into());
        if old.is_invalid() { return None; }
        let result = DrawIconEx(draw.dc, 0, 0, draw.icon, SIZE, SIZE, 0, None, DI_NORMAL);
        let _ = SelectObject(draw.dc, old);
        if result.is_err() || !GdiFlush().as_bool() { return None; }
        let mut bytes = std::slice::from_raw_parts(pixels.cast::<u8>(), len).to_vec();
        if !bytes.chunks_exact(4).any(|px| px[3] != 0) { return None; }
        for px in bytes.chunks_exact_mut(4) {
            let a = u32::from(px[3]);
            if (1..255).contains(&a) {
                for component in &mut px[..3] { *component = (u32::from(*component) * 255 / a).min(255) as u8; }
            }
        }
        let image = image::RgbaImage::from_raw(SIZE as u32, SIZE as u32, bytes)?;
        Some(Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(image)])))
    }
}

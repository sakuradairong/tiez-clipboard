use windows::Win32::Foundation::{GlobalFree, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardFormatNameW, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GHND};

// Clipboard format constants
const CF_DIB: u32 = 8; // DIB
const CF_DIBV5: u32 = 17; // DIBV5
const CF_UNICODETEXT: u32 = 13; // Unicode text

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct BITMAPINFOHEADER {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

fn read_u32_le(raw_data: &[u8], offset: usize) -> Option<u32> {
    let bytes = raw_data.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn detect_appended_bitfields_masks(
    raw_data: &[u8],
    pixel_data_offset: usize,
    bit_count: usize,
    compression: u32,
) -> usize {
    const BI_BITFIELDS: u32 = 3;
    const BI_ALPHABITFIELDS: u32 = 6;

    if compression != BI_BITFIELDS && compression != BI_ALPHABITFIELDS {
        return 0;
    }

    if bit_count != 16 && bit_count != 24 && bit_count != 32 {
        return 0;
    }

    let Some(red_mask) = read_u32_le(raw_data, pixel_data_offset) else {
        return 0;
    };
    let Some(green_mask) = read_u32_le(raw_data, pixel_data_offset + 4) else {
        return 0;
    };
    let Some(blue_mask) = read_u32_le(raw_data, pixel_data_offset + 8) else {
        return 0;
    };

    let looks_like_known_rgb_masks = matches!(
        (red_mask, green_mask, blue_mask),
        (0x00ff0000, 0x0000ff00, 0x000000ff)
            | (0x000000ff, 0x0000ff00, 0x00ff0000)
            | (0x00007c00, 0x000003e0, 0x0000001f)
            | (0x0000f800, 0x000007e0, 0x0000001f)
    );

    if !looks_like_known_rgb_masks {
        return 0;
    }

    let alpha_mask = read_u32_le(raw_data, pixel_data_offset + 12);
    let looks_like_known_alpha_mask = matches!(
        alpha_mask,
        Some(0x00000000) | Some(0xff000000) | Some(0x00008000)
    );

    if compression == BI_ALPHABITFIELDS {
        if looks_like_known_alpha_mask {
            16
        } else {
            0
        }
    } else if looks_like_known_alpha_mask {
        16
    } else {
        12
    }
}

#[derive(Clone)]
pub struct ImageData {
    pub width: usize,
    pub height: usize,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedClipboardFormat {
    pub name: String,
    pub data: Vec<u8>,
}

const MAX_IMAGE_BYTES: usize = 96 * 1024 * 1024;
const MAX_IMAGE_PIXELS: usize = 16 * 1024 * 1024;
const MAX_IMAGE_EDGE: usize = 8192;
const MAX_NAMED_BYTES: usize = 8 * 1024 * 1024;

struct OpenClipboardGuard;

impl OpenClipboardGuard {
    unsafe fn read() -> Option<Self> {
        OpenClipboard(None).ok().map(|()| Self)
    }
}

impl Drop for OpenClipboardGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

struct LockedClipboardBuffer {
    handle: HGLOBAL,
    bytes: *const u8,
    size: usize,
}

impl LockedClipboardBuffer {
    unsafe fn read(format: u32, budget: usize, _clipboard: &OpenClipboardGuard) -> Option<Self> {
        let handle = GetClipboardData(format).ok()?;
        if handle.is_invalid() { return None; }
        let handle = HGLOBAL(handle.0);
        let size = GlobalSize(handle);
        if size == 0 || size > budget { return None; }
        let bytes = GlobalLock(handle).cast::<u8>();
        if bytes.is_null() { return None; }
        Some(Self { handle, bytes, size })
    }

    fn bytes(&self) -> &[u8] {
        // GlobalSize bounds the locked allocation until Drop.
        unsafe { std::slice::from_raw_parts(self.bytes, self.size) }
    }
}

impl Drop for LockedClipboardBuffer {
    fn drop(&mut self) {
        let _ = unsafe { GlobalUnlock(self.handle) };
    }
}

fn image_dimensions_allowed(width: usize, height: usize) -> bool {
    (1..=MAX_IMAGE_EDGE).contains(&width)
        && (1..=MAX_IMAGE_EDGE).contains(&height)
        && width.checked_mul(height).is_some_and(|pixels| pixels <= MAX_IMAGE_PIXELS)
}

fn named_image(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(),
        "png" | "image/png" | "jfif" | "jpeg" | "image/jpeg" | "gif" | "image/gif" | "webp" | "image/webp")
}

fn named_data_allowed(name: &str, bytes: &[u8]) -> bool {
    !named_image(name) || image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format().ok().and_then(|reader| reader.into_dimensions().ok())
        .is_some_and(|(width, height)| image_dimensions_allowed(width as usize, height as usize))
}

unsafe fn clipboard_format_name(format_id: u32) -> Option<String> {
    let mut buffer = vec![0u16; 256];
    let len = GetClipboardFormatNameW(format_id, &mut buffer);
    if len <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer[..len as usize]))
}

struct ClipboardBuffer(HGLOBAL);

impl ClipboardBuffer {
    unsafe fn new(data: &[u8], trailing_nul: bool) -> Result<Self, String> {
        let size = (data.len() + usize::from(trailing_nul)).max(1);
        let memory = Self(GlobalAlloc(GHND, size).map_err(|e| e.to_string())?);
        let bytes = GlobalLock(memory.0).cast::<u8>();
        if bytes.is_null() {
            return Err("GlobalLock failed".to_string());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), bytes, data.len());
        let _ = GlobalUnlock(memory.0);
        Ok(memory)
    }

    unsafe fn publish(mut self, format_id: u32) -> Result<(), String> {
        SetClipboardData(
            format_id,
            Some(windows::Win32::Foundation::HANDLE(self.0.0 as _)),
        ).map_err(|e| e.to_string())?;
        self.0 = HGLOBAL::default();
        Ok(())
    }
}

impl Drop for ClipboardBuffer {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            let _ = unsafe { GlobalFree(Some(self.0)) };
        }
    }
}

unsafe fn set_named_clipboard_format_bytes(format_id: u32, data: &[u8]) -> Result<(), String> {
    ClipboardBuffer::new(data, false)?.publish(format_id)
}

struct DibLayout {
    width: usize,
    height: usize,
    top_down: bool,
    pixel_width: usize,
    stride: usize,
    offset: usize,
    end: usize,
}

impl DibLayout {
    fn read(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < std::mem::size_of::<BITMAPINFOHEADER>() { return None; }
        // Clipboard bytes may have arbitrary alignment and header values.
        let header = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<BITMAPINFOHEADER>()) };
        let header_size = header.bi_size as usize;
        let width = usize::try_from(header.bi_width).ok()?;
        let height = header.bi_height.unsigned_abs() as usize;
        if !matches!(header_size, 40 | 52 | 56 | 108 | 124)
            || header_size > bytes.len()
            || header.bi_planes != 1
            || !image_dimensions_allowed(width, height)
            || !matches!(header.bi_bit_count, 24 | 32)
            || !matches!(header.bi_compression, 0 | 3 | 6)
        {
            return None;
        }
        let bit_count = usize::from(header.bi_bit_count);
        let mut offset = header_size;
        if header.bi_compression != 0 {
            let mask_size = if header.bi_compression == 6 { 16 } else { 12 };
            if (header_size != 40 && header_size < 40 + mask_size)
                || read_u32_le(bytes, 40)? != 0x00ff0000
                || read_u32_le(bytes, 44)? != 0x0000ff00
                || read_u32_le(bytes, 48)? != 0x000000ff
                || (header.bi_compression == 6 && read_u32_le(bytes, 52)? != 0xff000000)
            {
                return None;
            }
            if header_size == 40 { offset = offset.checked_add(mask_size)?; }
        }
        offset = offset.checked_add((header.bi_clr_used as usize).checked_mul(4)?)?;
        if header_size > 40 {
            offset = offset.checked_add(detect_appended_bitfields_masks(
                bytes, offset, bit_count, header.bi_compression,
            ))?;
        }
        let minimum_stride = width.checked_mul(bit_count)?.checked_add(31)?.checked_div(32)?.checked_mul(4)?;
        let maximum_stride = minimum_stride.checked_add(256)?;
        let reported_size = header.bi_size_image as usize;
        let available = bytes.len().checked_sub(offset)?;
        let stride = if reported_size != 0 {
            let reported_stride = reported_size / height;
            if reported_size % height != 0 || reported_stride % 4 != 0
                || !(minimum_stride..=maximum_stride).contains(&reported_stride)
            {
                return None;
            }
            reported_stride
        } else if (available / height) & !3usize <= maximum_stride {
            ((available / height) & !3usize).max(minimum_stride)
        } else {
            minimum_stride
        };
        let end = offset.checked_add(stride.checked_mul(height)?)?;
        if end > bytes.len() { return None; }
        Some(Self { width, height, top_down: header.bi_height < 0, pixel_width: bit_count / 8, stride, offset, end })
    }

    fn rgba(self, pixels: &[u8]) -> Option<ImageData> {
        let Self { width, height, top_down, pixel_width, stride, .. } = self;
        let mut bytes = vec![0; width.checked_mul(height)?.checked_mul(4)?];
        let mut has_alpha = false;
        for (y, dest) in bytes.chunks_exact_mut(width * 4).enumerate() {
            let row = if top_down { y } else { height - 1 - y };
            let source = &pixels[row * stride..row * stride + width * pixel_width];
            for (pixel, out) in source.chunks_exact(pixel_width).zip(dest.chunks_exact_mut(4)) {
                let alpha = pixel.get(3).copied().unwrap_or(255);
                has_alpha |= alpha != 0;
                out.copy_from_slice(&[pixel[2], pixel[1], pixel[0], alpha]);
            }
        }
        if !has_alpha {
            // Some Office producers supply valid RGB with all alpha bytes unset.
            for alpha in bytes.iter_mut().skip(3).step_by(4) { *alpha = 255; }
        }
        Some(ImageData { width, height, bytes })
    }
}

pub unsafe fn get_clipboard_image() -> Option<ImageData> {
    let (layout, pixels) = {
        let clipboard = OpenClipboardGuard::read()?;
        [CF_DIBV5, CF_DIB].into_iter().find_map(|format| {
            let locked = LockedClipboardBuffer::read(format, MAX_IMAGE_BYTES, &clipboard)?;
            let bytes = locked.bytes();
            let layout = DibLayout::read(bytes)?;
            let pixels = bytes.get(layout.offset..layout.end)?.to_vec();
            Some((layout, pixels))
        })?
    };
    layout.rgba(&pixels)
}

#[cfg(test)]
mod tests {
    use super::detect_appended_bitfields_masks;

    #[test]
    fn detects_extra_32bit_masks_after_extended_header() {
        let mut raw = vec![0u8; 124 + 16 + 64];
        raw[124..128].copy_from_slice(&0x00ff0000u32.to_le_bytes());
        raw[128..132].copy_from_slice(&0x0000ff00u32.to_le_bytes());
        raw[132..136].copy_from_slice(&0x000000ffu32.to_le_bytes());
        raw[136..140].copy_from_slice(&0xff000000u32.to_le_bytes());

        let extra = detect_appended_bitfields_masks(&raw, 124, 32, 3);
        assert_eq!(extra, 16);
    }

    #[test]
    fn ignores_normal_pixel_bytes() {
        let raw = vec![0x11u8; 128];
        let extra = detect_appended_bitfields_masks(&raw, 40, 32, 3);
        assert_eq!(extra, 0);
    }
}
const CF_HDROP: u32 = 15;

/// Read a bounded DROPFILES list. Reject an incomplete double terminator.
pub unsafe fn get_clipboard_files() -> Option<Vec<String>> {
    const MAX_FILES: usize = 512;
    const MAX_PATH_UNITS: usize = 32_767;
    const MAX_LIST_BYTES: usize = 1024 * 1024;
    let clipboard = OpenClipboardGuard::read()?;
    let locked = LockedClipboardBuffer::read(CF_HDROP, MAX_LIST_BYTES, &clipboard)?;
    let bytes = locked.bytes();
    let offset = read_u32_le(bytes, 0)? as usize;
    let wide = read_u32_le(bytes, 16)? != 0;
    if offset < 20 || (wide && offset % 2 != 0) { return None; }
    let mut remaining = bytes.get(offset..)?;
    let mut files = Vec::new();
    loop {
        let path = if wide {
            let end = remaining.chunks_exact(2).position(|unit| unit == [0, 0])?;
            if end == 0 { break; }
            if end > MAX_PATH_UNITS || files.len() == MAX_FILES { return None; }
            let units: Vec<_> = remaining[..end * 2].chunks_exact(2)
                .map(|unit| u16::from_le_bytes([unit[0], unit[1]])).collect();
            remaining = &remaining[(end + 1) * 2..];
            String::from_utf16(&units).ok()?
        } else {
            let end = remaining.iter().position(|&byte| byte == 0)?;
            if end == 0 { break; }
            if end > MAX_PATH_UNITS || files.len() == MAX_FILES { return None; }
            let path = std::str::from_utf8(&remaining[..end]).ok()?.to_owned();
            remaining = &remaining[end + 1..];
            path
        };
        files.push(path);
    }
    (!files.is_empty()).then_some(files)
}

pub(crate) trait ClipboardWrite: Sync {
    fn owner(&self) -> HWND;
    fn check(&self) -> Result<(), String>;
    fn written(&self, sequence: u32);
}

unsafe fn write_clipboard<T>(
    guard: Option<&dyn ClipboardWrite>,
    write: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    OpenClipboard(guard.map(ClipboardWrite::owner)).map_err(|e| e.to_string())?;
    let result = (|| {
        if let Some(guard) = guard {
            guard.check()?;
        }
        write()
    })();
    let closed = CloseClipboard().map_err(|e| e.to_string());
    let result = result?;
    closed?;
    if let Some(guard) = guard {
        use windows::Win32::System::DataExchange::GetClipboardOwner;

        // Closing can publish synthesized formats (for example, text variants).
        // Use the committed sequence, but reject a clipboard replaced after close.
        let sequence = get_clipboard_sequence_number();
        if sequence == 0
            || GetClipboardOwner().ok() != Some(guard.owner())
            || get_clipboard_sequence_number() != sequence
        {
            return Err("系统剪贴板已变化，未继续粘贴。".into());
        }
        guard.written(sequence);
    }
    Ok(result)
}

/// Set files to Windows clipboard (CF_HDROP).
pub(crate) unsafe fn set_clipboard_files(
    paths: Vec<String>, guard: Option<&dyn ClipboardWrite>,
) -> Result<(), String> {
    // DROPFILES header, followed by a double-null-terminated UTF-16 path list.
    let mut buffer = vec![0; 20];
    buffer[0] = 20; // pFiles
    buffer[16] = 1; // fWide
    for path in paths {
        for unit in path.encode_utf16().chain(Some(0)) {
            buffer.extend(unit.to_le_bytes());
        }
    }
    buffer.extend([0, 0]);
    let payload = ClipboardBuffer::new(&buffer, false)?;
    write_clipboard(guard, || {
        EmptyClipboard().map_err(|e| e.to_string())?;
        payload.publish(CF_HDROP)
    })
}

pub fn get_clipboard_sequence_number() -> u32 {
    unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

pub unsafe fn clear_clipboard() -> Result<(), String> {
    if OpenClipboard(None).is_err() {
        return Err("Cannot open clipboard".into());
    }

    let result = EmptyClipboard().map_err(|e| e.to_string());
    let _ = CloseClipboard();
    result.map(|_| ())
}

/// Get raw bytes from a specific clipboard format by name
pub unsafe fn get_clipboard_raw_format(format_name: &str) -> Option<Vec<u8>> {
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;

    let clipboard = OpenClipboardGuard::read()?;
    let name: Vec<u16> = format_name.encode_utf16().chain(std::iter::once(0)).collect();
    let format = RegisterClipboardFormatW(windows::core::PCWSTR(name.as_ptr()));
    if format == 0 { return None; }
    let budget = if named_image(format_name) { MAX_IMAGE_BYTES } else { MAX_NAMED_BYTES };
    let locked = LockedClipboardBuffer::read(format, budget, &clipboard)?;
    let bytes = locked.bytes();
    named_data_allowed(format_name, bytes).then(|| bytes.to_vec())
}

/// Enumerate registered clipboard formats with HGLOBAL-backed payloads.
pub unsafe fn get_named_clipboard_formats(
    max_formats: usize,
    max_format_bytes: usize,
    max_total_bytes: usize,
) -> Vec<NamedClipboardFormat> {
    let Some(clipboard) = OpenClipboardGuard::read() else { return Vec::new(); };
    let mut formats = Vec::new();
    let mut remaining = max_total_bytes;
    let mut format = 0;
    while formats.len() < max_formats && remaining > 0 {
        format = EnumClipboardFormats(format);
        if format == 0 { break; }
        let Some(name) = clipboard_format_name(format) else { continue; };
        let budget = max_format_bytes.min(remaining).min(MAX_NAMED_BYTES);
        let Some(locked) = LockedClipboardBuffer::read(format, budget, &clipboard) else { continue; };
        let bytes = locked.bytes();
        if named_data_allowed(&name, bytes) {
            remaining -= bytes.len();
            formats.push(NamedClipboardFormat { name, data: bytes.to_vec() });
        }
    }
    formats
}

unsafe fn set_clipboard_text_and_html_inner(
    text: &str,
    cf_html: Option<&str>,
    clear_existing: bool,
    guard: Option<&dyn ClipboardWrite>,
) -> Result<(), String> {
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;

    let wide: Vec<_> = text.encode_utf16().chain(Some(0)).collect();
    let text_bytes = std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2);
    let text_payload = ClipboardBuffer::new(text_bytes, false)?;
    let html_payload = if let Some(html) = cf_html {
        let format = RegisterClipboardFormatW(windows::core::w!("HTML Format"));
        if format == 0 {
            return Err("RegisterClipboardFormatW failed".to_string());
        }
        Some((format, ClipboardBuffer::new(html.as_bytes(), true)?))
    } else {
        None
    };
    write_clipboard(guard, || {
        if clear_existing {
            EmptyClipboard().map_err(|e| e.to_string())?;
        }
        text_payload.publish(CF_UNICODETEXT)?;
        if let Some((format, html)) = html_payload {
            html.publish(format)?;
        }
        Ok(())
    })
}

pub(crate) unsafe fn set_clipboard_text(text: &str, guard: &dyn ClipboardWrite) -> Result<(), String> {
    set_clipboard_text_and_html_inner(text, None, true, Some(guard))
}

/// Set Unicode text and CF_HTML, replacing existing clipboard formats.
pub(crate) unsafe fn set_clipboard_text_and_html(
    text: &str, cf_html: &str, guard: Option<&dyn ClipboardWrite>,
) -> Result<(), String> {
    set_clipboard_text_and_html_inner(text, Some(cf_html), true, guard)
}

/// Append/override Unicode text and CF_HTML while keeping existing non-text formats (e.g. image/DIB).
pub(crate) unsafe fn append_clipboard_text_and_html(
    text: &str, cf_html: &str, guard: Option<&dyn ClipboardWrite>,
) -> Result<(), String> {
    set_clipboard_text_and_html_inner(text, Some(cf_html), false, guard)
}

/// Append registered clipboard formats while keeping existing data intact.
pub(crate) unsafe fn append_named_clipboard_formats(
    formats: &[NamedClipboardFormat],
    guard: Option<&dyn ClipboardWrite>,
) -> Result<(), String> {
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;

    if formats.is_empty() {
        return Ok(());
    }

    write_clipboard(guard, || {
        for format in formats {
            if format.name.trim().is_empty() {
                continue;
            }

            let name_w: Vec<u16> = format
                .name
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let format_id = RegisterClipboardFormatW(windows::core::PCWSTR(name_w.as_ptr()));
            if format_id == 0 {
                continue;
            }

            set_named_clipboard_format_bytes(format_id, &format.data)?;
        }

        Ok(())
    })
}

/// Set image (DIB) and optionally a raw format (like GIF) to clipboard in one go
pub unsafe fn set_clipboard_image_and_gif(
    image: ImageData,
    raw_format_name: Option<&str>,
    raw_data: Option<&[u8]>,
) -> Result<(), String> {
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;

    if OpenClipboard(None).is_err() {
        return Err("Cannot open clipboard".into());
    }

    let result = (|| {
        let _ = EmptyClipboard();

        // 1. Set Raw Format (e.g. "GIF")
        if let (Some(primary_name), Some(data)) = (raw_format_name, raw_data) {
            let names = if primary_name == "GIF" {
                vec![
                    "GIF",
                    "Animated GIF",
                    "gif",
                    "image/gif",
                    "Graphics Interchange Format",
                ]
            } else {
                vec![primary_name]
            };

            for name in names {
                let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                let format_id = RegisterClipboardFormatW(windows::core::PCWSTR(name_w.as_ptr()));
                if format_id != 0 {
                    if let Ok(h_global) = GlobalAlloc(GHND, data.len()) {
                        let p_mem = GlobalLock(h_global);
                        if !p_mem.is_null() {
                            std::ptr::copy_nonoverlapping(
                                data.as_ptr(),
                                p_mem as *mut u8,
                                data.len(),
                            );
                            let _ = GlobalUnlock(h_global);
                            let _ = SetClipboardData(
                                format_id,
                                Some(windows::Win32::Foundation::HANDLE(h_global.0 as _)),
                            );
                        }
                    }
                }
            }
        }

        // 2. Set CF_DIB
        // DIB data is BITMAPINFOHEADER + Pixel Data (BGRA, bottom-up)
        let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
        let pixel_data_size = image.width * image.height * 4;
        let total_size = header_size + pixel_data_size;

        let h_global = GlobalAlloc(GHND, total_size).map_err(|e| e.to_string())?;
        let p_mem = GlobalLock(h_global);
        if p_mem.is_null() {
            return Err("GlobalLock failed".to_string());
        }

        let header = BITMAPINFOHEADER {
            bi_size: header_size as u32,
            bi_width: image.width as i32,
            bi_height: image.height as i32, // Top-down if positive in some contexts, but CF_DIB is usually bottom-up
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: 0, // BI_RGB
            bi_size_image: pixel_data_size as u32,
            bi_x_pels_per_meter: 0,
            bi_y_pels_per_meter: 0,
            bi_clr_used: 0,
            bi_clr_important: 0,
        };

        // Write header
        std::ptr::copy_nonoverlapping(
            &header as *const _ as *const u8,
            p_mem as *mut u8,
            header_size,
        );

        // Write pixel data (Convert RGBA to BGRA and flip vertically for DIB)
        let p_pixels = p_mem.add(header_size) as *mut u8;
        for y in 0..image.height {
            let src_y = image.height - 1 - y; // Flip vertically
            let src_offset = src_y * image.width * 4;
            let dst_offset = y * image.width * 4;

            for x in 0..image.width {
                let s = src_offset + x * 4;
                let d = dst_offset + x * 4;
                // RGBA -> BGRA
                *p_pixels.add(d) = image.bytes[s + 2]; // B
                *p_pixels.add(d + 1) = image.bytes[s + 1]; // G
                *p_pixels.add(d + 2) = image.bytes[s]; // R
                *p_pixels.add(d + 3) = image.bytes[s + 3]; // A
            }
        }

        let _ = GlobalUnlock(h_global);
        if SetClipboardData(
            CF_DIB,
            Some(windows::Win32::Foundation::HANDLE(h_global.0 as _)),
        )
        .is_err()
        {
            return Err("SetClipboardData (CF_DIB) failed".to_string());
        }

        Ok(())
    })();

    let _ = CloseClipboard();
    result
}

/// Local sniff for animated WebP so this Win32 module does not depend on the
/// clipboard service. Matches VP8X animation bit / ANIM / ANMF; rejects VP8/VP8L.
fn is_animated_webp_clipboard_bytes(data: &[u8]) -> bool {
    if data.len() < 12 || !data.starts_with(b"RIFF") || data[8..12] != *b"WEBP" {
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

/// Set image with multiple formats: animated GIF/WebP (optional), PNG (optional), and DIB
/// This maximizes compatibility with different applications
/// For animated images: Also sets CF_HDROP with a temp file path (WeChat/QQ need this).
/// Callers should omit `png_data` when animated bytes are set — many apps prefer PNG and
/// would otherwise paste a static frame instead of the animation.
pub(crate) unsafe fn set_clipboard_image_with_formats(
    image: ImageData,
    gif_data: Option<&[u8]>,
    png_data: Option<&[u8]>,
    guard: Option<&dyn ClipboardWrite>,
) -> Result<Option<String>, String> {
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;

    let animated_kind = gif_data.and_then(|bytes| {
        if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            Some("gif")
        } else if is_animated_webp_clipboard_bytes(bytes) {
            Some("webp")
        } else {
            None
        }
    });

    // Create temp file first (before opening clipboard)
    let gif_temp_path: Option<String> = if let (Some(animated_bytes), Some(ext)) =
        (gif_data, animated_kind)
    {
        let temp_dir = std::env::temp_dir();
        let filename = format!(
            "TieZ_Clip_{}.{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
            ext
        );
        let path = temp_dir.join(filename);
        if std::fs::write(&path, animated_bytes).is_ok() {
            path.to_str().map(|s| s.to_string())
        } else {
            None
        }
    } else {
        None
    };

    write_clipboard(guard, || {
        EmptyClipboard().map_err(|e| e.to_string())?;

        // 1. Set CF_HDROP for animated GIF/WebP (WeChat/QQ need a file path)
        if let Some(ref path) = gif_temp_path {
            let mut buffer: Vec<u16> = Vec::new();
            buffer.extend(path.encode_utf16());
            buffer.push(0);
            buffer.push(0); // Double null terminator

            let dropfiles_size = 20;
            let buffer_size = buffer.len() * 2;
            let total_size = dropfiles_size + buffer_size;

            if let Ok(h_global) = GlobalAlloc(GHND, total_size) {
                let p_mem = GlobalLock(h_global);
                if !p_mem.is_null() {
                    // Write DROPFILES struct
                    *(p_mem as *mut u32) = 20; // pFiles offset
                    *(p_mem.add(16) as *mut i32) = 1; // fWide = true

                    // Write file path
                    let p_files = p_mem.add(20) as *mut u16;
                    std::ptr::copy_nonoverlapping(buffer.as_ptr(), p_files, buffer.len());

                    let _ = GlobalUnlock(h_global);
                    let _ = SetClipboardData(
                        CF_HDROP,
                        Some(windows::Win32::Foundation::HANDLE(h_global.0 as _)),
                    );
                }
            }
        }

        // 2. Set animated GIF/WebP formats only when the payload kind is known
        if let (Some(animated_bytes), Some(kind)) = (gif_data, animated_kind) {
            let format_names: &[&str] = match kind {
                "webp" => &["image/webp", "WebP", "webp"],
                "gif" => &[
                    "GIF",
                    "Animated GIF",
                    "gif",
                    "image/gif",
                    "Graphics Interchange Format",
                ],
                _ => &[],
            };

            for name in format_names {
                let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                let format_id = RegisterClipboardFormatW(windows::core::PCWSTR(name_w.as_ptr()));
                if format_id != 0 {
                    if let Ok(h_global) = GlobalAlloc(GHND, animated_bytes.len()) {
                        let p_mem = GlobalLock(h_global);
                        if !p_mem.is_null() {
                            std::ptr::copy_nonoverlapping(
                                animated_bytes.as_ptr(),
                                p_mem as *mut u8,
                                animated_bytes.len(),
                            );
                            let _ = GlobalUnlock(h_global);
                            let _ = SetClipboardData(
                                format_id,
                                Some(windows::Win32::Foundation::HANDLE(h_global.0 as _)),
                            );
                        }
                    }
                }
            }
        }

        // 3. Set PNG format (if available) - many apps prefer PNG over DIB
        if let Some(png_bytes) = png_data {
            let png_format_names = ["PNG", "image/png"];

            for name in png_format_names {
                let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                let format_id = RegisterClipboardFormatW(windows::core::PCWSTR(name_w.as_ptr()));
                if format_id != 0 {
                    if let Ok(h_global) = GlobalAlloc(GHND, png_bytes.len()) {
                        let p_mem = GlobalLock(h_global);
                        if !p_mem.is_null() {
                            std::ptr::copy_nonoverlapping(
                                png_bytes.as_ptr(),
                                p_mem as *mut u8,
                                png_bytes.len(),
                            );
                            let _ = GlobalUnlock(h_global);
                            let _ = SetClipboardData(
                                format_id,
                                Some(windows::Win32::Foundation::HANDLE(h_global.0 as _)),
                            );
                        }
                    }
                }
            }
        }

        // 4. Set CF_DIB (universal fallback)
        let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
        let pixel_data_size = image.width * image.height * 4;
        let total_size = header_size + pixel_data_size;

        let h_global = GlobalAlloc(GHND, total_size).map_err(|e| e.to_string())?;
        let p_mem = GlobalLock(h_global);
        if p_mem.is_null() {
            return Err("GlobalLock failed".to_string());
        }

        let header = BITMAPINFOHEADER {
            bi_size: header_size as u32,
            bi_width: image.width as i32,
            bi_height: image.height as i32,
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: 0,
            bi_size_image: pixel_data_size as u32,
            bi_x_pels_per_meter: 0,
            bi_y_pels_per_meter: 0,
            bi_clr_used: 0,
            bi_clr_important: 0,
        };

        std::ptr::copy_nonoverlapping(
            &header as *const _ as *const u8,
            p_mem as *mut u8,
            header_size,
        );

        let p_pixels = p_mem.add(header_size) as *mut u8;
        for y in 0..image.height {
            let src_y = image.height - 1 - y;
            let src_offset = src_y * image.width * 4;
            let dst_offset = y * image.width * 4;

            for x in 0..image.width {
                let s = src_offset + x * 4;
                let d = dst_offset + x * 4;
                *p_pixels.add(d) = image.bytes[s + 2];
                *p_pixels.add(d + 1) = image.bytes[s + 1];
                *p_pixels.add(d + 2) = image.bytes[s];
                *p_pixels.add(d + 3) = image.bytes[s + 3];
            }
        }

        let _ = GlobalUnlock(h_global);
        if SetClipboardData(
            CF_DIB,
            Some(windows::Win32::Foundation::HANDLE(h_global.0 as _)),
        )
        .is_err()
        {
            return Err("SetClipboardData (CF_DIB) failed".to_string());
        }

        Ok(gif_temp_path.clone())
    })
}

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
const CF_TEXT: u32 = 1;
const CF_LOCALE: u32 = 16;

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

pub(crate) fn readable_now() -> bool {
    unsafe { OpenClipboardGuard::read().is_some() }
}

struct LockedClipboardBuffer<'clipboard> {
    _clipboard: &'clipboard OpenClipboardGuard,
    handle: HGLOBAL,
    bytes: *const u8,
    size: usize,
}

impl<'clipboard> LockedClipboardBuffer<'clipboard> {
    unsafe fn read(format: u32, budget: usize, clipboard: &'clipboard OpenClipboardGuard) -> Option<Self> {
        let handle = GetClipboardData(format).ok()?;
        if handle.is_invalid() { return None; }
        let handle = HGLOBAL(handle.0);
        let size = GlobalSize(handle);
        if size == 0 || size > budget { return None; }
        let bytes = GlobalLock(handle).cast::<u8>();
        if bytes.is_null() { return None; }
        Some(Self { _clipboard: clipboard, handle, bytes, size })
    }

    fn bytes(&self) -> &[u8] {
        // GlobalSize bounds the locked allocation until Drop.
        unsafe { std::slice::from_raw_parts(self.bytes, self.size) }
    }
}

impl Drop for LockedClipboardBuffer<'_> {
    fn drop(&mut self) {
        let _ = unsafe { GlobalUnlock(self.handle) };
    }
}

pub(crate) enum DecodedText {
    Unicode(String),
    RecoveredUtf8(String),
    RecoveredAnsi(String),
}

impl DecodedText {
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Unicode(text) | Self::RecoveredUtf8(text) | Self::RecoveredAnsi(text) => text,
        }
    }

    pub(crate) fn into_string(self) -> String {
        match self {
            Self::Unicode(text) | Self::RecoveredUtf8(text) | Self::RecoveredAnsi(text) => text,
        }
    }
}

pub(crate) fn read_bounded_text() -> Result<Option<DecodedText>, ()> {
    unsafe { read_text_locked(&OpenClipboardGuard::read().ok_or(())?, 4 * 1024 * 1024) }
}

unsafe fn read_text_locked(clipboard: &OpenClipboardGuard, max_bytes: usize) -> Result<Option<DecodedText>, ()> {
    use windows::Win32::System::DataExchange::IsClipboardFormatAvailable;
    // Windows also synthesizes Unicode from correctly published ANSI/OEM text.
    if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() { return Ok(None); }
    let memory = LockedClipboardBuffer::read(CF_UNICODETEXT, max_bytes, clipboard).ok_or(())?;
    let bytes = memory.bytes();
    // A valid declared representation wins even when padding makes a byte
    // string equally plausible. Neither BOM bytes nor CF_TEXT override it.
    if let Some(end) = bytes.chunks_exact(2).position(|unit| unit == [0, 0]) {
        let units: Vec<_> = bytes[..end * 2].chunks_exact(2)
            .map(|unit| u16::from_le_bytes([unit[0], unit[1]])).collect();
        return String::from_utf16(&units).map(DecodedText::Unicode).map(Some).map_err(|_| ());
    }

    // No wide terminator. Require a nonempty byte string followed only by
    // NUL padding. Do not salvage arbitrary prefixes of damaged wide data.
    let end = bytes.iter().position(|&byte| byte == 0).ok_or(())?;
    if end == 0 || bytes[end..].iter().any(|&byte| byte != 0) { return Err(()); }
    let payload = &bytes[..end];
    let utf8 = payload.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(payload);
    if utf8.is_empty() { return Err(()); }
    if let Ok(text) = std::str::from_utf8(utf8) {
        return Ok(Some(DecodedText::RecoveredUtf8(text.to_owned())));
    }
    let ansi = LockedClipboardBuffer::read(CF_TEXT, max_bytes, clipboard).ok_or(())?;
    if ansi.bytes().get(..=end) != Some(&bytes[..=end]) { return Err(()); }
    decode_clipboard_ansi(payload, clipboard).map(DecodedText::RecoveredAnsi).map(Some).ok_or(())
}

unsafe fn decode_clipboard_ansi(bytes: &[u8], clipboard: &OpenClipboardGuard) -> Option<String> {
    use windows::Win32::System::DataExchange::IsClipboardFormatAvailable;
    use windows::Win32::Globalization::{GetLocaleInfoW, MultiByteToWideChar, CP_ACP,
        LOCALE_IDEFAULTANSICODEPAGE, MB_ERR_INVALID_CHARS};
    let code_page = if IsClipboardFormatAvailable(CF_LOCALE).is_ok() {
        let locale = LockedClipboardBuffer::read(CF_LOCALE, 64, clipboard)?;
        let lcid = read_u32_le(locale.bytes(), 0)?;
        let mut decimal = [0u16; 12];
        let len = usize::try_from(GetLocaleInfoW(lcid, LOCALE_IDEFAULTANSICODEPAGE, Some(&mut decimal))).ok()?;
        String::from_utf16(decimal.get(..len.checked_sub(1)?)?).ok()?.parse().ok()?
    } else {
        CP_ACP
    };
    let count = MultiByteToWideChar(code_page, MB_ERR_INVALID_CHARS, bytes, None);
    if count <= 0 { return None; }
    let mut units = vec![0; count as usize];
    if MultiByteToWideChar(code_page, MB_ERR_INVALID_CHARS, bytes, Some(&mut units)) != count { return None; }
    String::from_utf16(&units).ok()
}

pub(crate) fn image_dimensions_allowed(width: usize, height: usize) -> bool {
    (1..=MAX_IMAGE_EDGE).contains(&width)
        && (1..=MAX_IMAGE_EDGE).contains(&height)
        && width.checked_mul(height).is_some_and(|pixels| pixels <= MAX_IMAGE_PIXELS)
}

fn named_image(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(),
        "png" | "image/png" | "jfif" | "jpeg" | "image/jpeg" | "gif" | "image/gif"
            | "animated gif" | "graphics interchange format" | "webp" | "image/webp")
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
    get_files_locked(&OpenClipboardGuard::read()?, 512, 1024 * 1024)
}

unsafe fn get_files_locked(clipboard: &OpenClipboardGuard, max_files: usize, max_bytes: usize) -> Option<Vec<String>> {
    const MAX_PATH_UNITS: usize = 32_767;
    let locked = LockedClipboardBuffer::read(CF_HDROP, max_bytes, clipboard)?;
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
            if end > MAX_PATH_UNITS || files.len() == max_files { return None; }
            let units: Vec<_> = remaining[..end * 2].chunks_exact(2)
                .map(|unit| u16::from_le_bytes([unit[0], unit[1]])).collect();
            remaining = &remaining[(end + 1) * 2..];
            String::from_utf16(&units).ok()?
        } else {
            let end = remaining.iter().position(|&byte| byte == 0)?;
            if end == 0 { break; }
            if end > MAX_PATH_UNITS || files.len() == max_files { return None; }
            use windows::Win32::Globalization::{MultiByteToWideChar, CP_ACP, MB_ERR_INVALID_CHARS};
            let ansi = &remaining[..end];
            let count = usize::try_from(MultiByteToWideChar(CP_ACP, MB_ERR_INVALID_CHARS, ansi, None)).ok()?;
            if count == 0 || count > MAX_PATH_UNITS { return None; }
            let mut utf16 = vec![0; count];
            if MultiByteToWideChar(CP_ACP, MB_ERR_INVALID_CHARS, ansi, Some(&mut utf16)) as usize != count {
                return None;
            }
            let path = String::from_utf16(&utf16).ok()?;
            remaining = &remaining[end + 1..];
            path
        };
        files.push(path);
    }
    (!files.is_empty()).then_some(files)
}

pub(crate) trait ClipboardWrite {
    fn owner(&self) -> HWND;
    fn check(&self) -> Result<(), String>;
    fn written(&self, sequence: u32);
    fn take_snapshot(&self) -> Option<TransientSnapshot> { None }
}

type ClipboardFormats = Vec<(u32, ClipboardBuffer)>;

struct TemporaryClipboardOwner(HWND);

impl TemporaryClipboardOwner {
    unsafe fn new() -> Result<Self, String> {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, HWND_MESSAGE};
        CreateWindowExW(Default::default(), w!("STATIC"), w!(""), Default::default(),
            0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None)
            .map(Self).map_err(|_| "无法建立剪贴板写入窗口。".into())
    }
}

impl Drop for TemporaryClipboardOwner {
    fn drop(&mut self) {
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0) };
    }
}

unsafe fn write_clipboard(
    guard: Option<&dyn ClipboardWrite>,
    formats: ClipboardFormats,
    animation: Option<PendingAnimation>,
) -> Result<Option<String>, String> {
    let fallback_owner = if guard.is_none() { Some(TemporaryClipboardOwner::new()?) } else { None };
    let owner = guard.map(ClipboardWrite::owner).or_else(|| fallback_owner.as_ref().map(|owner| owner.0));
    let mut opened = false;
    for delay in [0, 8, 16, 32] {
        if delay > 0 { std::thread::sleep(std::time::Duration::from_millis(delay)); }
        if let Some(guard) = guard { guard.check()?; }
        if OpenClipboard(owner).is_ok() {
            opened = true;
            break;
        }
    }
    if !opened { return Err("系统剪贴板正被占用，请稍后重试。".into()); }
    let mut animation = animation;
    let result = (|| {
        if let Some(guard) = guard { guard.check()?; }
        EmptyClipboard().map_err(|_| "无法清空系统剪贴板。".to_string())?;
        for (format, payload) in formats {
            if payload.publish(format).is_err() {
                // We still own this open clipboard after EmptyClipboard.
                // Only this operation may consume the preallocated snapshot.
                if let Some(original) = guard.and_then(ClipboardWrite::take_snapshot) {
                    return Err(match original.replace_locked() {
                        Ok(()) => "临时粘贴写入失败，已恢复原剪贴板内容。".to_string(),
                        Err(error) => format!("临时粘贴写入失败，恢复原剪贴板时也出错。{error}"),
                    });
                }
                return Err("系统剪贴板只写入了部分格式，请重新复制或粘贴。".to_string());
            }
            if format == CF_HDROP {
                if let Some(file) = animation.as_mut() { file.published = true; }
            }
        }
        Ok::<(), String>(())
    })();
    let closed = CloseClipboard();
    let sequence = get_clipboard_sequence_number();
    let path = animation.as_ref().filter(|file| file.published).and_then(|file| file.path.to_str().map(str::to_owned));
    if let Err(error) = result {
        return Err(if closed.is_err() {
            format!("{error} 无法确认剪贴板已关闭。")
        } else {
            error
        });
    }
    closed.map_err(|_| "剪贴板格式已写入，但无法确认关闭，请重试。".to_string())?;
    if let Some(guard) = guard {
        use windows::Win32::System::DataExchange::GetClipboardOwner;
        if sequence == 0 || GetClipboardOwner().ok() != Some(guard.owner())
            || get_clipboard_sequence_number() != sequence
        {
            return Err("系统剪贴板已变化，未继续粘贴。".into());
        }
        guard.written(sequence);
    }
    Ok(path)
}

unsafe fn files_payload(paths: impl IntoIterator<Item = String>) -> Result<ClipboardBuffer, String> {
    let mut buffer = vec![0; 20];
    buffer[0] = 20; // pFiles
    buffer[16] = 1; // fWide
    for path in paths {
        if path.is_empty() || path.contains('\0') { return Err("剪贴板文件路径无效。".into()); }
        for unit in path.encode_utf16().chain(Some(0)) {
            buffer.extend(unit.to_le_bytes());
        }
    }
    if buffer.len() == 20 { return Err("剪贴板没有可用的文件路径。".into()); }
    buffer.extend([0, 0]);
    ClipboardBuffer::new(&buffer, false)
}

pub(crate) unsafe fn set_clipboard_files(
    paths: Vec<String>, guard: Option<&dyn ClipboardWrite>,
) -> Result<(), String> {
    let formats = vec![(CF_HDROP, files_payload(paths)?)];
    write_clipboard(guard, formats, None).map(drop)
}

pub fn get_clipboard_sequence_number() -> u32 {
    unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

// Keep the original HGLOBAL formats together, including empty text and any
// formatting. No decoded approximation is used to decide whether to clear.
enum SnapshotContents {
    ConfirmedEmpty,
    Saved(ClipboardFormats),
}

pub(crate) struct TransientSnapshot(SnapshotContents);

impl TransientSnapshot {
    pub(crate) fn capture() -> Result<(Self, u32), String> {
        use windows::Win32::Foundation::{GetLastError, SetLastError, ERROR_SUCCESS};
        const UNREADABLE: &str = "无法完整保存原剪贴板（读取失败、格式不支持或超限，文本上限 4 MiB），已取消临时粘贴。";
        const CF_BITMAP: u32 = 2;
        const CF_OEMTEXT: u32 = 7;
        unsafe {
            let clipboard = OpenClipboardGuard::read().ok_or(UNREADABLE)?;
            let sequence = get_clipboard_sequence_number();
            if sequence == 0 { return Err(UNREADABLE.into()); }
            let mut formats = Vec::new();
            let mut remaining = 128 * 1024 * 1024;
            let mut bitmap = false;
            let mut format = 0;
            loop {
                SetLastError(ERROR_SUCCESS);
                format = EnumClipboardFormats(format);
                if format == 0 {
                    if GetLastError() != ERROR_SUCCESS { return Err(UNREADABLE.into()); }
                    break;
                }
                if formats.len() >= 64 { return Err(UNREADABLE.into()); }
                let limit = match format {
                    CF_TEXT | CF_OEMTEXT | CF_UNICODETEXT => 4 * 1024 * 1024,
                    CF_LOCALE => 64,
                    CF_HDROP => 1024 * 1024,
                    CF_DIB | CF_DIBV5 => MAX_IMAGE_BYTES,
                    // Windows synthesizes CF_BITMAP from a saved DIB. Never
                    // treat a GDI handle as an HGLOBAL.
                    CF_BITMAP => { bitmap = true; continue; }
                    0xc000..=0xffff => {
                        let name = clipboard_format_name(format).ok_or(UNREADABLE)?;
                        if named_image(&name) { 16 * 1024 * 1024 } else { MAX_NAMED_BYTES }
                    }
                    _ => return Err(UNREADABLE.into()),
                };
                let source = LockedClipboardBuffer::read(format, limit.min(remaining), &clipboard)
                    .ok_or(UNREADABLE)?;
                remaining -= source.size;
                // Preallocate the restoration before touching the clipboard.
                // Copy opaque allocation bytes without decoding padding.
                let copy = ClipboardBuffer(GlobalAlloc(GHND, source.size).map_err(|_| UNREADABLE)?);
                let dest = GlobalLock(copy.0).cast::<u8>();
                if dest.is_null() { return Err(UNREADABLE.into()); }
                std::ptr::copy_nonoverlapping(source.bytes, dest, source.size);
                let _ = GlobalUnlock(copy.0);
                formats.push((format, copy));
            }
            if bitmap && !formats.iter().any(|(id, _)| matches!(*id, CF_DIB | CF_DIBV5)) {
                return Err(UNREADABLE.into());
            }
            if formats.iter().any(|(id, _)| matches!(*id, CF_TEXT | CF_OEMTEXT | CF_UNICODETEXT))
                && !matches!(read_text_locked(&clipboard, 4 * 1024 * 1024), Ok(Some(_)))
            {
                return Err(UNREADABLE.into());
            }
            if get_clipboard_sequence_number() != sequence { return Err(UNREADABLE.into()); }
            let contents = if formats.is_empty() {
                SnapshotContents::ConfirmedEmpty
            } else {
                SnapshotContents::Saved(formats)
            };
            Ok((Self(contents), sequence))
        }
    }

    // The caller must keep the clipboard open, either immediately after
    // a failed write or after confirming the temporary owner and sequence.
    unsafe fn replace_locked(self) -> Result<(), String> {
        EmptyClipboard().map_err(|_| "无法清除临时格式。")?;
        let mut incomplete = false;
        if let SnapshotContents::Saved(formats) = self.0 {
            for (format, payload) in formats {
                // Continue to salvage the other formats even if one fails.
                incomplete |= payload.publish(format).is_err();
            }
        }
        if incomplete { Err("部分原剪贴板格式无法恢复。".into()) } else { Ok(()) }
    }

    // The guarded write established a nonzero sequence and owner after
    // CloseClipboard. Recheck under the lock even if the target lost focus.
    pub(crate) fn restore(self, owner: HWND, written: u32) -> Result<(), String> {
        use windows::Win32::System::DataExchange::GetClipboardOwner;
        unsafe {
            if written == 0 || get_clipboard_sequence_number() != written { return Ok(()); }
            OpenClipboard(Some(owner)).map_err(|_| "剪贴板被占用，无法恢复临时粘贴前的内容。")?;
            let _clipboard = OpenClipboardGuard;
            if get_clipboard_sequence_number() != written { return Ok(()); }
            let current = GetClipboardOwner().map_err(|_| "无法确认临时剪贴板所有者，已跳过恢复。")?;
            if current != owner { return Ok(()); }
            if EnumClipboardFormats(0) == 0 {
                return Err("无法确认临时剪贴板格式，已跳过恢复。".into());
            }
            if get_clipboard_sequence_number() != written { return Ok(()); }
            self.replace_locked()
        }
    }
}

/// Get raw bytes from a specific clipboard format by name
pub unsafe fn get_clipboard_raw_format(format_name: &str) -> Option<Vec<u8>> {
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;

    let clipboard = OpenClipboardGuard::read()?;
    let name: Vec<u16> = format_name.encode_utf16().chain(std::iter::once(0)).collect();
    let format = RegisterClipboardFormatW(windows::core::PCWSTR(name.as_ptr()));
    if format == 0 { return None; }
    let budget = if named_image(format_name) { 16 * 1024 * 1024 } else { MAX_NAMED_BYTES };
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

unsafe fn named_payload(
    formats: &mut ClipboardFormats, name: &str, bytes: &[u8], nul: bool,
) -> Result<(), String> {
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
    let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let id = RegisterClipboardFormatW(windows::core::PCWSTR(name.as_ptr()));
    if id == 0 { return Err("无法注册要写入的剪贴板格式。".into()); }
    if !formats.iter().any(|(format, _)| *format == id) {
        formats.push((id, ClipboardBuffer::new(bytes, nul)?));
    }
    Ok(())
}

unsafe fn add_text(
    formats: &mut ClipboardFormats, text: &str, html: Option<(&str, &[NamedClipboardFormat])>,
) -> Result<(), String> {
    let unicode: Vec<_> = text.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect();
    formats.push((CF_UNICODETEXT, ClipboardBuffer::new(&unicode, false)?));
    if let Some((html, preserved)) = html {
        named_payload(formats, "HTML Format", html.as_bytes(), true)?;
        for format in preserved {
            if !format.data.is_empty() && !format.name.contains('\0') {
                named_payload(formats, &format.name, &format.data, false)?;
            }
        }
    }
    Ok(())
}

pub(crate) unsafe fn set_clipboard_text(text: &str, guard: &dyn ClipboardWrite) -> Result<(), String> {
    let mut formats = Vec::new();
    add_text(&mut formats, text, None)?;
    write_clipboard(Some(guard), formats, None).map(drop)
}

pub(crate) unsafe fn set_clipboard_text_and_html(
    text: &str, html: &str, named: &[NamedClipboardFormat], guard: Option<&dyn ClipboardWrite>,
) -> Result<(), String> {
    let mut formats = Vec::new();
    add_text(&mut formats, text, Some((html, named)))?;
    write_clipboard(guard, formats, None).map(drop)
}

pub unsafe fn set_clipboard_image_and_gif(
    image: ImageData, raw_format_name: Option<&str>, raw_data: Option<&[u8]>,
) -> Result<(), String> {
    let mut formats = vec![(CF_DIB, dib_payload(image)?)];
    if let Some((name, data)) = raw_format_name.zip(raw_data) {
        named_payload(&mut formats, name, data, false)?;
    }
    write_clipboard(None, formats, None).map(drop)
}

struct PendingAnimation {
    root: std::path::PathBuf,
    path: std::path::PathBuf,
    marker: std::path::PathBuf,
    published: bool,
}

fn animation_directory() -> std::io::Result<std::path::PathBuf> {
    Ok(crate::managed_file::directory(&std::env::temp_dir())?.join("tiez-clipboard-animations"))
}

pub(crate) fn start_animation_cleanup() {
    static REAPER: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    REAPER.get_or_init(|| {
        if std::thread::Builder::new().name("tiez-clipboard-animation-cleanup".into()).spawn(|| {
            let mut unreferenced = std::collections::HashMap::new();
            loop {
                reap_animations(&mut unreferenced);
                std::thread::sleep(std::time::Duration::from_secs(30));
            }
        }).is_err() {
            eprintln!("Could not start clipboard animation cleanup.");
        }
    });
}

fn reap_animations(unreferenced: &mut std::collections::HashMap<std::path::PathBuf, (u32, std::time::Instant)>) {
    use std::collections::HashSet;
    use std::path::Path;
    let Ok(root) = animation_directory().and_then(|path| crate::managed_file::directory(&path)) else { return; };
    let Ok(entries) = std::fs::read_dir(&root) else { return; };
    let markers: Vec<_> = entries.filter_map(Result::ok).filter_map(|entry| {
        let marker = entry.path();
        let name = marker.file_name()?.to_str()?.strip_suffix(".owned")?;
        let (uuid, extension) = name.rsplit_once('.')?;
        if !matches!(extension, "gif" | "webp") || uuid::Uuid::parse_str(uuid).ok()?.to_string() != uuid { return None; }
        let meta = std::fs::symlink_metadata(&marker).ok()?;
        if !meta.is_file() || crate::managed_file::is_reparse(&meta) || meta.len() != 0 { return None; }
        Some((root.join(name), marker))
    }).collect();
    if markers.is_empty() {
        unreferenced.clear();
        return;
    }
    let Some(snapshot) = animation_clipboard_snapshot() else { unreferenced.clear(); return; };
    let (sequence, files, text, named) = snapshot;
    let basenames: HashSet<_> = files.iter().filter_map(|file| {
        Path::new(file).file_name()?.to_str().map(str::to_ascii_lowercase)
    }).collect();
    let paths = files.iter().map(|file| {
        let path = Path::new(file);
        if path.parent() == Some(root.as_path()) {
            Some(path.to_owned())
        } else {
            let handle = crate::services::clipboard::open_local_capture_file(path)?;
            crate::managed_file::opened_path(&handle).ok()
        }
    }).collect::<Option<HashSet<_>>>();
    let Some(paths) = paths else { unreferenced.clear(); return; };
    let text = text.map(|text| text.to_ascii_lowercase());
    let now = std::time::Instant::now();
    let mut removals = 0;
    for (path, marker) in markers {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else { continue; };
        let utf16: Vec<_> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mentioned = text.as_ref().is_some_and(|text| text.contains(name))
            || named.iter().any(|format| {
                format.windows(name.len()).any(|part| part.eq_ignore_ascii_case(name.as_bytes()))
                    || format.windows(utf16.len()).any(|part| part.eq_ignore_ascii_case(&utf16))
            });
        if mentioned || basenames.contains(name) || paths.contains(&path) {
            unreferenced.remove(&path);
            continue;
        }
        let sample = unreferenced.entry(path.clone()).or_insert((sequence, now));
        if sample.0 != sequence { *sample = (sequence, now); }
        if removals >= 8 || now.duration_since(sample.1) < std::time::Duration::from_secs(120) { continue; }
        if get_clipboard_sequence_number() != sequence {
            unreferenced.clear();
            return;
        }
        removals += 1;
        let removed = match crate::managed_file::remove(&root, &path) {
            Ok(()) => true,
            Err(err) => err.kind() == std::io::ErrorKind::NotFound,
        };
        if removed && crate::managed_file::remove(&root, &marker).is_ok() {
            unreferenced.remove(&path);
        }
    }
}

type AnimationClipboardSnapshot = (u32, Vec<String>, Option<String>, Vec<Vec<u8>>);

fn animation_clipboard_snapshot() -> Option<AnimationClipboardSnapshot> {
    use windows::core::w;
    use windows::Win32::System::DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW};
    const MAX_PATHS: usize = 64;
    const MAX_FILE_LIST: usize = 128 * 1024;
    const MAX_TEXT: usize = 256 * 1024;
    const MAX_NAMED_TOTAL: usize = 512 * 1024;
    unsafe {
        // Register the four known reference formats before taking the lock.
        let formats = [w!("HTML Format"), w!("Rich Text Format"), w!("FileName"), w!("FileNameW")]
            .map(|name| RegisterClipboardFormatW(name));
        if formats.contains(&0) { return None; }
        let clipboard = OpenClipboardGuard::read()?;
        let before = get_clipboard_sequence_number();
        if before == 0 { return None; }
        let files = if IsClipboardFormatAvailable(CF_HDROP).is_ok() {
            get_files_locked(&clipboard, MAX_PATHS, MAX_FILE_LIST)?
        } else {
            Vec::new()
        };
        let text = read_text_locked(&clipboard, MAX_TEXT).ok()?.map(DecodedText::into_string);
        let mut named = Vec::new();
        let mut remaining = MAX_NAMED_TOTAL;
        for format in formats {
            if IsClipboardFormatAvailable(format).is_ok() {
                let locked = LockedClipboardBuffer::read(format, remaining, &clipboard)?;
                let bytes = locked.bytes().to_vec();
                remaining -= bytes.len();
                named.push(bytes);
            }
        }
        (get_clipboard_sequence_number() == before).then_some((before, files, text, named))
    }
}

impl PendingAnimation {
    fn new(bytes: &[u8], extension: &str) -> Result<Self, String> {
        use std::io::Write;
        let root = animation_directory().map_err(|err| err.to_string())?;
        match std::fs::create_dir(&root) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.to_string()),
        }
        let root = crate::managed_file::directory(&root).map_err(|err| err.to_string())?;
        let name = format!("{}.{extension}", uuid::Uuid::new_v4());
        let path = root.join(&name);
        let marker = root.join(format!("{name}.owned"));
        let registration = crate::managed_file::create_new(&root, &marker).map_err(|err| err.to_string())?;
        registration.sync_all().map_err(|err| err.to_string())?;
        drop(registration);
        let pending = Self { root, path, marker, published: false };
        let mut file = crate::managed_file::create_new(&pending.root, &pending.path).map_err(|err| err.to_string())?;
        let written = file.write_all(bytes);
        drop(file);
        written.map_err(|err| err.to_string())?;
        start_animation_cleanup();
        Ok(pending)
    }
}

impl Drop for PendingAnimation {
    fn drop(&mut self) {
        if !self.published {
            let removed = crate::managed_file::remove(&self.root, &self.path);
            if removed.is_ok() || matches!(removed, Err(err) if err.kind() == std::io::ErrorKind::NotFound) {
                let _ = crate::managed_file::remove(&self.root, &self.marker);
            }
        }
    }
}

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
    animated: Option<&[u8]>,
    png: Option<&[u8]>,
    text: Option<(&str, &str, &[NamedClipboardFormat])>,
    guard: Option<&dyn ClipboardWrite>,
) -> Result<Option<String>, String> {
    if let Some(guard) = guard { guard.check()?; }
    let mut formats = Vec::new();
    let animation = if let Some(bytes) = animated {
        let (extension, names): (&str, &[&str]) =
            if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
                ("gif", &["GIF", "Animated GIF", "image/gif", "Graphics Interchange Format"])
            } else if is_animated_webp_clipboard_bytes(bytes) {
                ("webp", &["image/webp", "WebP"])
            } else {
                return Err("动图格式无效。".into());
            };
        for name in names {
            named_payload(&mut formats, name, bytes, false)?;
        }
        Some(PendingAnimation::new(bytes, extension)?)
    } else {
        None
    };
    if let Some(png) = png {
        named_payload(&mut formats, "PNG", png, false)?;
        named_payload(&mut formats, "image/png", png, false)?;
    }
    if let Some((text, html, named)) = text {
        add_text(&mut formats, text, Some((html, named)))?;
    }
    formats.push((CF_DIB, dib_payload(image)?));
    if let Some(file) = &animation {
        let path = file.path.to_str().ok_or_else(|| "动图临时文件路径无效。".to_string())?;
        formats.push((CF_HDROP, files_payload([path.to_owned()])?));
    }
    write_clipboard(guard, formats, animation)
}

unsafe fn dib_payload(image: ImageData) -> Result<ClipboardBuffer, String> {
    if !image_dimensions_allowed(image.width, image.height)
        || image.bytes.len() != image.width * image.height * 4
    {
        return Err("图片尺寸超出剪贴板预算。".into());
    }
    let header = BITMAPINFOHEADER {
        bi_size: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        bi_width: image.width as i32,
        bi_height: image.height as i32,
        bi_planes: 1,
        bi_bit_count: 32,
        bi_compression: 0,
        bi_size_image: image.bytes.len() as u32,
        bi_x_pels_per_meter: 0,
        bi_y_pels_per_meter: 0,
        bi_clr_used: 0,
        bi_clr_important: 0,
    };
    let header = std::slice::from_raw_parts(std::ptr::from_ref(&header).cast::<u8>(), header.bi_size as usize);
    let mut dib = Vec::with_capacity(header.len() + image.bytes.len());
    dib.extend_from_slice(header);
    for row in image.bytes.chunks_exact(image.width * 4).rev() {
        for pixel in row.chunks_exact(4) {
            dib.extend([pixel[2], pixel[1], pixel[0], pixel[3]]);
        }
    }
    ClipboardBuffer::new(&dib, false)
}

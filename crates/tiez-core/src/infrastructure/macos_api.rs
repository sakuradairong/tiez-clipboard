//! macOS clipboard, focus and paste helpers. Accessibility is required for
//! synthetic Cmd+V; missing permission returns a Chinese settings hint.
#![cfg(target_os = "macos")]

use objc2::rc::autoreleasepool;
use objc2_app_kit::{
    NSPasteboard, NSPasteboardTypeHTML, NSPasteboardTypePNG, NSPasteboardTypeString,
    NSPasteboardTypeTIFF, NSWorkspace,
};
use objc2_foundation::{NSArray, NSData, NSString, NSURL};
use std::ptr::NonNull;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

pub fn accessibility_trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

pub fn accessibility_error() -> String {
    "未获得辅助功能权限。请打开“系统设置 → 隐私与安全性 → 辅助功能”，允许 TieZ 后重试。".into()
}

fn nsdata_bytes(data: &NSData) -> Vec<u8> {
    let len = data.length();
    let mut buf = vec![0u8; len];
    if len > 0 {
        unsafe {
            data.getBytes_length(NonNull::new(buf.as_mut_ptr().cast()).unwrap(), len);
        }
    }
    buf
}

pub fn change_count() -> u32 {
    autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount() as u32)
}

pub fn read_text() -> Option<String> {
    autoreleasepool(|_| {
        NSPasteboard::generalPasteboard()
            .stringForType(unsafe { NSPasteboardTypeString })
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
    })
}

pub fn read_html() -> Option<String> {
    autoreleasepool(|_| {
        NSPasteboard::generalPasteboard()
            .stringForType(unsafe { NSPasteboardTypeHTML })
            .map(|s| s.to_string())
            .filter(|s| !s.trim().is_empty())
    })
}

pub fn read_png_or_tiff() -> Option<Vec<u8>> {
    autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        board
            .dataForType(unsafe { NSPasteboardTypePNG })
            .or_else(|| board.dataForType(unsafe { NSPasteboardTypeTIFF }))
            .map(|data| nsdata_bytes(&data))
            .filter(|bytes| !bytes.is_empty())
    })
}

pub fn read_files() -> Option<Vec<String>> {
    autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        if let Some(url) = board.stringForType(unsafe { objc2_app_kit::NSPasteboardTypeFileURL }) {
            let raw = url.to_string();
            if let Some(path) = raw.strip_prefix("file://") {
                return Some(vec![urlencoding::decode(path).map(|s| s.into_owned()).unwrap_or_else(|_| path.to_string())]);
            }
        }
        None
    })
}

pub fn write_text(text: &str) -> Result<(), String> {
    autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        board.clearContents();
        if board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString }) {
            Ok(())
        } else {
            Err("无法写入系统剪贴板文本。".into())
        }
    })
}

pub fn write_html(text: &str, html: &str) -> Result<(), String> {
    autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        board.clearContents();
        let text_ok = board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
        let html_ok = board.setString_forType(&NSString::from_str(html), unsafe { NSPasteboardTypeHTML });
        if text_ok && html_ok { Ok(()) } else { Err("无法写入系统剪贴板富文本。".into()) }
    })
}

pub fn write_png(bytes: &[u8]) -> Result<(), String> {
    autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        board.clearContents();
        let data = NSData::with_bytes(bytes);
        if board.setData_forType(Some(&data), unsafe { NSPasteboardTypePNG }) {
            Ok(())
        } else {
            Err("无法写入系统剪贴板图片。".into())
        }
    })
}

pub fn write_files(paths: &[String]) -> Result<(), String> {
    autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        board.clearContents();
        let first = paths.first().ok_or_else(|| "文件列表为空。".to_string())?;
        let url = NSURL::fileURLWithPath(&NSString::from_str(first));
        let value = url.absoluteString().ok_or_else(|| "无法生成文件 URL。".to_string())?;
        if board.setString_forType(&value, unsafe { objc2_app_kit::NSPasteboardTypeFileURL }) {
            Ok(())
        } else {
            Err("无法写入系统剪贴板文件列表。".into())
        }
    })
}

pub fn send_cmd_v() -> Result<(), String> {
    if !accessibility_trusted() {
        return Err(accessibility_error());
    }
    use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventTapLocation};
    let down = CGEvent::new_keyboard_event(None, 0x09, true).ok_or_else(|| "无法创建粘贴按键。".to_string())?;
    let up = CGEvent::new_keyboard_event(None, 0x09, false).ok_or_else(|| "无法创建粘贴按键。".to_string())?;
    CGEvent::set_flags(Some(&down), CGEventFlags::MaskCommand);
    CGEvent::set_flags(Some(&up), CGEventFlags::MaskCommand);
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&down));
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&up));
    Ok(())
}

pub fn frontmost() -> Option<(String, Option<String>, u32)> {
    let workspace = NSWorkspace::sharedWorkspace();
    let app = workspace.frontmostApplication()?;
    let name = app.localizedName().map(|s| s.to_string()).unwrap_or_else(|| "Unknown".into());
    let path = app.bundleURL().and_then(|url| url.path()).map(|p| p.to_string());
    let pid = app.processIdentifier();
    (pid > 0).then_some((name, path, pid as u32))
}

pub fn recognize_text(path: &std::path::Path) -> Result<(String, Option<String>), String> {
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{class, msg_send};

    #[link(name = "Vision", kind = "framework")]
    extern "C" {}

    autoreleasepool(|_| {
        let path = path.to_str().ok_or_else(|| "OCR 路径无效。".to_string())?;
        unsafe {
            let url = NSURL::fileURLWithPath(&NSString::from_str(path));
            let request: *mut AnyObject = msg_send![class!(VNRecognizeTextRequest), new];
            if request.is_null() {
                return Err("无法创建 Vision 识别请求。".into());
            }
            let langs = NSArray::from_slice(&[
                &*NSString::from_str("zh-Hans"),
                &*NSString::from_str("zh-Hant"),
                &*NSString::from_str("en-US"),
            ]);
            let _: () = msg_send![request, setRecognitionLanguages: &*langs];
            let _: () = msg_send![request, setRecognitionLevel: 0isize];
            let handler_cls = AnyClass::get(c"VNImageRequestHandler").ok_or_else(|| "系统未提供 Vision。".to_string())?;
            let handler: *mut AnyObject = msg_send![handler_cls, alloc];
            let handler: *mut AnyObject = msg_send![handler, initWithURL: &*url, options: std::ptr::null::<AnyObject>()];
            if handler.is_null() {
                return Err("无法读取待识别图片。".into());
            }
            let requests: *mut AnyObject = msg_send![class!(NSArray), arrayWithObject: request];
            let mut error: *mut AnyObject = std::ptr::null_mut();
            let ok: bool = msg_send![handler, performRequests: requests, error: &mut error];
            if !ok {
                return Err("Vision 识别失败。".into());
            }
            let results: *mut AnyObject = msg_send![request, results];
            if results.is_null() {
                return Ok((String::new(), Some("zh-Hans".into())));
            }
            let count: usize = msg_send![results, count];
            let mut lines = Vec::new();
            for index in 0..count {
                let item: *mut AnyObject = msg_send![results, objectAtIndex: index];
                let candidates: *mut AnyObject = msg_send![item, topCandidates: 1usize];
                if candidates.is_null() { continue; }
                let first: *mut AnyObject = msg_send![candidates, firstObject];
                if first.is_null() { continue; }
                let text: *mut NSString = msg_send![first, string];
                if !text.is_null() {
                    lines.push((*text).to_string());
                }
            }
            Ok((lines.join("\n"), Some("zh-Hans+en-US".into())))
        }
    })
}

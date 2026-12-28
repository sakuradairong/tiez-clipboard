//! Admission only: no process termination, impersonation or persistent OS changes.
//! A user-scoped global mutex excludes cooperating GPUI hosts across sessions.
//! WTS observation rejects another session belonging to the current SID before
//! data is resolved; it cannot fence a future, unmodified legacy process.

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, HANDLE, HLOCAL, ERROR_ALREADY_EXISTS};
use windows::Win32::Security::{EqualSid, GetTokenInformation, IsValidSid, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSEnumerateProcessesW, WTSFreeMemory, WTS_PROCESS_INFOW};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, GetCurrentProcessId, OpenProcessToken};

pub struct UserGuard(HANDLE);

impl Drop for UserGuard {
    fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } }
}

struct ProcessList(*mut WTS_PROCESS_INFOW);
impl Drop for ProcessList {
    fn drop(&mut self) { unsafe { WTSFreeMemory(self.0.cast()); } }
}

impl UserGuard {
    pub fn acquire() -> Result<Self, String> {
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
                .map_err(|_| "无法读取本进程用户身份，已停止数据启动。".to_owned())?;
            let token_guard = Self(token);
            let mut size = 0;
            let _ = GetTokenInformation(token_guard.0, TokenUser, None, 0, &mut size);
            if size == 0 { return Err("无法确定本进程用户身份大小，已停止数据启动".into()); }
            // TOKEN_USER contains a pointer; keep the backing storage aligned
            // and alive until all SID comparisons and conversion are complete.
            let mut storage = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
            GetTokenInformation(token_guard.0, TokenUser, Some(storage.as_mut_ptr().cast()), size, &mut size)
                .map_err(|_| "无法读取本进程用户身份，已停止数据启动。".to_owned())?;
            let user = &*(storage.as_ptr().cast::<TOKEN_USER>());
            let sid = user.User.Sid;
            if !IsValidSid(sid).as_bool() { return Err("本进程用户身份无效，已停止数据启动".into()); }
            let mut text_sid = PWSTR::null();
            ConvertSidToStringSidW(sid, &mut text_sid).map_err(|_| "无法核对当前 Windows 用户身份。".to_owned())?;
            let name = text_sid.to_string();
            let _ = LocalFree(Some(HLOCAL(text_sid.0.cast())));
            let name: Vec<u16> = format!("Global\\TieZ.GPUI.User.{}.Instance", name.map_err(|_| "无法核对当前 Windows 用户身份。".to_owned())?)
                .encode_utf16().chain(Some(0)).collect();
            let mutex = CreateMutexW(None, false, PCWSTR(name.as_ptr()))
                .map_err(|_| "无法建立本用户跨会话互斥，已停止数据启动。".to_owned())?;
            let exists = GetLastError() == ERROR_ALREADY_EXISTS;
            let guard = Self(mutex);
            if exists { return Err("本用户已有 GPUI 宿主或安装器（可能在其他会话），请先关闭该宿主或完成安装".into()); }

            let pid = GetCurrentProcessId();
            let mut session = 0;
            ProcessIdToSessionId(pid, &mut session).map_err(|_| "无法确认当前 Windows 会话。".to_owned())?;
            let mut entries = std::ptr::null_mut();
            let mut count = 0;
            WTSEnumerateProcessesW(None, 0, 1, &mut entries, &mut count)
                .map_err(|_| "无法核对本用户的其他 Windows 会话，保守停止数据启动（不会请求提权）。".to_owned())?;
            let list = ProcessList(entries);
            if list.0.is_null() || count == 0 { return Err("Windows 会话观察结果为空，已停止数据启动".into()); }
            let mut saw_self = false;
            for process in std::slice::from_raw_parts(list.0, count as usize) {
                if process.pUserSid.0.is_null() || !IsValidSid(process.pUserSid).as_bool() {
                    let name = process_name(process.pProcessName);
                    if is_legacy_name(&name) { return Err("发现无法确认归属的旧 TieZ 进程，保守停止本次启动；不会结束该进程".into()); }
                    continue;
                }
                if EqualSid(sid, process.pUserSid).is_err() { continue; }
                if process.ProcessId == pid && process.SessionId == session { saw_self = true; }
                if process.SessionId != session {
                    return Err("本用户另一个 Windows 会话仍有进程（可能已断开连接），为避免旧宿主共用数据，本次不打开数据库；请先结束自己的另一登录会话".into());
                }
                let name = process_name(process.pProcessName);
                if process.ProcessId != pid && is_legacy_name(&name) {
                    return Err("本用户的旧 TieZ 宿主仍在运行，本次不打开数据；请先从旧版托盘退出".into());
                }
            }
            if !saw_self { return Err("会话观察未确认本进程身份，已停止数据启动".into()); }
            Ok(guard)
        }
    }
}

fn is_legacy_name(name: &str) -> bool {
    ["TieZ.exe", "tiez-app.exe", "tie-z.exe", "贴汁.exe"].iter().any(|candidate| name.eq_ignore_ascii_case(candidate))
}

unsafe fn process_name(name: PWSTR) -> String {
    if name.is_null() { String::new() } else { name.to_string().unwrap_or_default() }
}

; Independent, per-user GPUI package. Never invoke the legacy uninstaller:
; its old hooks can kill processes or change Windows Clipboard settings.
Unicode true
ManifestDPIAware true
RequestExecutionLevel user
SetCompressor /SOLID lzma
!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"

!define PRODUCT "TieZ GPUI"
!define KEY "Software\TieZ\GPUI"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\TieZ GPUI"
Name "${PRODUCT} ${VERSION}"
OutFile "${OUTPUT}"
InstallDir "$LOCALAPPDATA\Programs\TieZ GPUI"
InstallDirRegKey HKCU "${KEY}" "InstallDir"
Icon "${REPO}\assets\icons\icon.ico"
UninstallIcon "${REPO}\assets\icons\icon.ico"
VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=1033 "ProductName" "${PRODUCT}"
VIAddVersionKey /LANG=1033 "FileDescription" "TieZ GPUI offline installer (unsigned)"
VIAddVersionKey /LANG=1033 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=1033 "LegalCopyright" "TieZ contributors; GPL-3.0"

Var Parameters
Var UpdateMode
Var ParentPid
Var RestartArgs
Var InstanceMutex
Var SetupMutex
Var UserMutex

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${REPO}\LICENSE"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
; Normal installs never launch the app. Update mode restarts only after success.
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

!macro CheckLegacy NAME
  ${Do}
  System::Call 'kernel32::OpenMutexW(i 0x100000, i 0, w "${NAME}") p.r0 ?e'
  Pop $1
  ${If} $0 P<> 0
    System::Call 'kernel32::CloseHandle(p r0)'
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "旧版 TieZ 仍在后台运行，暂时不能安装。$\r$\n$\r$\n1. 点击任务栏右下角的“显示隐藏的图标”（向上箭头）。$\r$\n2. 右键 TieZ 托盘图标，选择“退出”。仅关闭面板不会退出。$\r$\n3. 等待保存完成，再点“重试”。$\r$\n$\r$\n安装器不会强制结束进程，也不会删除旧版或用户数据。" IDRETRY +2
    Abort
    ${Continue}
  ${ElseIf} $1 != 2
    MessageBox MB_RETRYCANCEL|MB_ICONSTOP "暂时无法确认旧版 TieZ 是否已退出。$\r$\n请先从右下角托盘菜单退出 TieZ，等待保存完成后重试；如果仍无法确认，请取消安装。$\r$\n为保护剪贴板数据，本次不会绕过检查。" IDRETRY +2
    Abort
    ${Continue}
  ${EndIf}
  ${Break}
  ${Loop}
!macroend

; Match the Rust UserGuard name using this installer's own token SID. This
; neither enumerates nor terminates other processes, and does not write ACLs.
!macro UserMutexFunction PREFIX
Function ${PREFIX}AcquireUserMutex
  System::Call 'advapi32::OpenProcessToken(p -1, i 0x8, *p.r0) i.r1'
  ${If} $1 == 0
    Abort "Cannot read this installer's user identity. No installation change was made."
  ${EndIf}
  ; TOKEN_USER plus the maximum Windows SID fits well within 256 bytes.
  System::Alloc 256
  Pop $2
  ${If} $2 P= 0
    System::Call 'kernel32::CloseHandle(p r0)'
    Abort "Cannot allocate the user identity buffer."
  ${EndIf}
  System::Call 'advapi32::GetTokenInformation(p r0, i 1, p r2, i 256, *i.r3) i.r1'
  System::Call 'kernel32::CloseHandle(p r0)'
  ${If} $1 == 0
    System::Free $2
    Abort "Cannot establish this installer's user identity."
  ${EndIf}
  System::Call '*$2(p.r3)'
  System::Call 'advapi32::ConvertSidToStringSidW(p r3, *p.r4) i.r1'
  System::Free $2
  ${If} $1 == 0
    Abort "Cannot encode this installer's user identity."
  ${EndIf}
  System::Call '*$4(&w${NSIS_MAX_STRLEN}.r3)'
  System::Call 'kernel32::LocalFree(p r4)'
  ${If} $3 == ""
    Abort "The installer user identity is empty."
  ${EndIf}
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Global\TieZ.GPUI.User.$3.Instance") p.r0 ?e'
  Pop $1
  StrCpy $UserMutex $0
  ${If} $0 P= 0
  ${OrIf} $1 == 183
    MessageBox MB_ICONSTOP "当前账户还有 TieZ GPUI 或安装器在运行，可能位于另一登录会话。$\r$\n请从托盘菜单退出 TieZ，或等其他安装完成，再重新运行本安装器。$\r$\n安装器不会强制结束任何进程。"
    Abort
  ${EndIf}
FunctionEnd
!macroend

!insertmacro UserMutexFunction ""
!insertmacro UserMutexFunction "un."

Function .onInit
  SetShellVarContext current
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "This package requires 64-bit Windows."
    Abort
  ${EndIf}
  IfSilent 0 +3
    MessageBox MB_ICONSTOP "Silent installation is disabled for this unsigned package."
    Abort
  StrCpy $UpdateMode 0
  ${GetParameters} $Parameters
  ClearErrors
  ${GetOptions} $Parameters "/UPDATE" $0
  ${IfNot} ${Errors}
    StrCpy $UpdateMode 1
    ${GetOptions} $Parameters "/PARENT_PID=" $ParentPid
    ${GetOptions} $Parameters "/ARGS " $RestartArgs
    ${If} $ParentPid == ""
    ${OrIf} $RestartArgs == ""
      MessageBox MB_ICONSTOP "Incomplete GPUI update handoff."
      Abort
    ${EndIf}
    ; The launcher keeps /ARGS last. Parse the *whole* remainder, preserving
    ; slash-containing data paths and Windows command-line quotes.
    StrLen $1 $Parameters
    StrCpy $2 0
    find_args:
      StrCpy $0 $Parameters 6 $2
      ${If} $0 == "/ARGS "
        IntOp $2 $2 + 6
        StrCpy $RestartArgs $Parameters "" $2
        Goto args_found
      ${EndIf}
      IntOp $2 $2 + 1
      ${If} $2 < $1
        Goto find_args
      ${EndIf}
      Abort
    args_found:
    StrCpy $0 $RestartArgs 13
    ${If} $0 != '$\"--data-dir$\" '
      MessageBox MB_ICONSTOP "Only an explicit data directory may be passed to the restart."
      Abort
    ${EndIf}
    ; OpenProcess SYNCHRONIZE: no termination, no writes to the parent.
    System::Call 'kernel32::OpenProcess(i 0x100000, i 0, i $ParentPid) p.r0'
    ${If} $0 P<> 0
      System::Call 'kernel32::WaitForSingleObject(p r0, i 15000) i.r1'
      System::Call 'kernel32::CloseHandle(p r0)'
      ${If} $1 != 0
        MessageBox MB_ICONSTOP "The GPUI host has not exited. Installation was cancelled."
        Abort
      ${EndIf}
    ${Else}
      ; Only ERROR_INVALID_PARAMETER (already exited PID) is acceptable.
      System::Call 'kernel32::GetLastError() i.r1'
      ${If} $1 != 87
        MessageBox MB_ICONSTOP "Cannot confirm that the previous GPUI host exited."
        Abort
      ${EndIf}
    ${EndIf}
  ${EndIf}
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\TieZ.GPUI.Setup") p.r0 ?e'
  Pop $1
  StrCpy $SetupMutex $0
  ${If} $0 P= 0
  ${OrIf} $1 == 183
    MessageBox MB_ICONSTOP "另一个 TieZ GPUI 安装器正在运行。请先完成或取消它，再重新安装。"
    Abort
  ${EndIf}
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\TieZ.GPUI.Instance") p.r0 ?e'
  Pop $1
  StrCpy $InstanceMutex $0
  ${If} $0 P= 0
  ${OrIf} $1 == 183
    MessageBox MB_ICONSTOP "TieZ GPUI 仍在后台运行。$\r$\n请点击右下角“显示隐藏的图标”，右键 TieZ 托盘图标并选择“退出”。$\r$\n等待保存完成后，重新运行安装器。仅关闭面板不会退出，安装器不会强制结束进程。"
    Abort
  ${EndIf}
  Call AcquireUserMutex
  ; Refuse a live legacy host. We do not uninstall it or touch its settings.
  !insertmacro CheckLegacy "com.tiez-sim"
  !insertmacro CheckLegacy "com.tiez.app-sim"
FunctionEnd

Section "TieZ GPUI" SEC_MAIN
  ; Fixed separate product directory. Do not overlay an old TieZ install.
  ${If} ${FileExists} "$INSTDIR\TieZ.exe"
  ${OrIf} ${FileExists} "$INSTDIR\tiez-app.exe"
    MessageBox MB_ICONSTOP "Choose a separate GPUI directory. Legacy installations are kept for rollback."
    Abort
  ${EndIf}
  SetOutPath "$INSTDIR"
  ClearErrors
  File /oname=tiez-gpui.new.exe "${APP_EXE}"
  ${If} ${Errors}
    Abort "Unable to stage the GPUI executable."
  ${EndIf}
  CreateDirectory "$INSTDIR\rollback"
  ${If} ${FileExists} "$INSTDIR\tiez-gpui.exe"
    ; Keep the most recent GPUI executable for manual binary rollback.
    Delete "$INSTDIR\rollback\tiez-gpui.previous.exe"
    ClearErrors
    Rename "$INSTDIR\tiez-gpui.exe" "$INSTDIR\rollback\tiez-gpui.previous.exe"
    ${If} ${Errors}
      Delete "$INSTDIR\tiez-gpui.new.exe"
      Abort "Unable to preserve the previous executable; no upgrade was applied."
    ${EndIf}
  ${EndIf}
  ClearErrors
  Rename "$INSTDIR\tiez-gpui.new.exe" "$INSTDIR\tiez-gpui.exe"
  ${If} ${Errors}
    Rename "$INSTDIR\rollback\tiez-gpui.previous.exe" "$INSTDIR\tiez-gpui.exe"
    Abort "Unable to activate the new executable."
  ${EndIf}
  File "${REPO}\LICENSE"
  File "${REPO}\THIRD-PARTY-NOTICES.md"
  File /oname=UPGRADE.md "${REPO}\docs\GPUI-UPGRADE.md"
  File /oname=DEPENDENCY-LICENSES.txt "${DEPENDENCY_LICENSES}"
  File /oname=LICENSE-PROVENANCE.json "${REPO}\third-party\licenses\catalog.json"
  File /oname=LICENSE-NOTES.md "${REPO}\third-party\licenses\README.md"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKCU "${KEY}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${PRODUCT}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '$\"$INSTDIR\uninstall.exe$\"'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
  CreateDirectory "$SMPROGRAMS\TieZ GPUI"
  CreateShortcut "$SMPROGRAMS\TieZ GPUI\TieZ GPUI.lnk" "$INSTDIR\tiez-gpui.exe"
  CreateShortcut "$SMPROGRAMS\TieZ GPUI\Uninstall.lnk" "$INSTDIR\uninstall.exe"
  ; No data copy, schema edit, legacy auto-start edit, Clipboard policy edit,
  ; service, elevation, network access, signer or automatic normal launch.
SectionEnd

Function .onInstSuccess
  ${If} $UpdateMode == 1
    System::Call 'kernel32::CloseHandle(p $InstanceMutex)'
    StrCpy $InstanceMutex 0
    System::Call 'kernel32::CloseHandle(p $UserMutex)'
    StrCpy $UserMutex 0
    ClearErrors
    Exec '$\"$INSTDIR\tiez-gpui.exe$\" $RestartArgs'
    ${If} ${Errors}
      MessageBox MB_ICONEXCLAMATION "Installation finished; restart GPUI manually with the same --data-dir."
    ${EndIf}
  ${EndIf}
FunctionEnd

Function un.onInit
  SetShellVarContext current
  Call un.AcquireUserMutex
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\TieZ.GPUI.Instance") p.r0 ?e'
  Pop $1
  ${If} $0 P= 0
  ${OrIf} $1 == 183
    MessageBox MB_ICONSTOP "卸载前请从右下角托盘菜单退出 TieZ GPUI。仅关闭面板不会退出。$\r$\n等待保存完成后，重新运行卸载程序。用户数据会保留。"
    Abort
  ${EndIf}
  ; Keep the handle until the uninstaller process exits.
FunctionEnd

Section "Uninstall"
  ; Remove only known package files. Never recursively remove $INSTDIR.
  Delete "$INSTDIR\tiez-gpui.exe"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\THIRD-PARTY-NOTICES.md"
  Delete "$INSTDIR\DEPENDENCY-LICENSES.txt"
  Delete "$INSTDIR\LICENSE-PROVENANCE.json"
  Delete "$INSTDIR\LICENSE-NOTES.md"
  Delete "$INSTDIR\UPGRADE.md"
  Delete "$INSTDIR\uninstall.exe"
  Delete "$SMPROGRAMS\TieZ GPUI\TieZ GPUI.lnk"
  Delete "$SMPROGRAMS\TieZ GPUI\Uninstall.lnk"
  RMDir "$SMPROGRAMS\TieZ GPUI"
  ; Preserve a changed/foreign Run value. Legacy Run values are never touched.
  ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "TieZ GPUI"
  StrLen $1 '$\"$INSTDIR\tiez-gpui.exe$\" --minimized'
  StrCpy $2 $0 $1
  ${If} $2 == '$\"$INSTDIR\tiez-gpui.exe$\" --minimized'
    StrCpy $2 $0 1 $1
    ${If} $2 == ""
    ${OrIf} $2 == " "
      DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "TieZ GPUI"
    ${EndIf}
  ${EndIf}
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegKey HKCU "${KEY}"
  ; rollback/, data/, custom paths and unknown files are intentionally retained.
  RMDir "$INSTDIR"
SectionEnd

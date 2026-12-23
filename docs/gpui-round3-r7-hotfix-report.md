# GPUI r7 实机反馈热修

本次从 `26a0203` 开始。对照实机所用的 r6 生产提交 `5916d3f`，下文区分源码可确定的行为与仍待桌面复验的条件。

| 本地提交 | 内容 |
| --- | --- |
| `1efeda55b49fb1b789ad00b8d742fb1ef5cc5c65` | 文本读取及 HTML 字节偏移 |
| `39a256660a5edee4f1014708f612415afcc08816` | 直贴焦点与状态提示，r7 打包所用生产提交 |

## P0-A 文本乱码

r6 的 `crates/tiez-core/src/infrastructure/windows_api/win_clipboard.rs:135` 使用 `GlobalSize` 取得 HGLOBAL 的分配大小，用 `GlobalLock` 读取起始字节。`read_text_locked` 在同文件第 162–170 行查找按两个字节对齐的 NUL，然后无条件将之前每对字节按小端拼成一个 `u16`。若生产方在 `CF_UNICODETEXT` 里放的是 UTF-8/ASCII，而终止符和分配余量恰好能组成对齐的双零，`String::from_utf16` 会成功交出另一串 Unicode 字符。合成例子 `41 42 43 44 00 00` 会得到 `U+4241 U+4443`。这条路径能精确解释所报的乱码字形。此次没有原始格式和字节，无法确认截图中错标内容的生产方、格式来源，或该记录是否由旧版采集后同步过来。QQNT 是已确认的粘贴目标，现有证据无法将乱码归因于 QQNT 的复制端。

- r7 的 `read_text_locked` 将标准 `CF_UNICODETEXT` 按 UTF-16LE 处理。只提供 `CF_TEXT` 或 `CF_OEMTEXT` 的正常生产方仍走 Windows 的 Unicode 合成路径。错标数据有 UTF-8 BOM、或只有单字节终止且 UTF-8 有效时走 UTF-8。候选数据与同轮 `CF_TEXT` 的 NUL 前字节完全一致时，按 `CF_LOCALE` 对应 ANSI 代码页读取，缺少 locale 时使用系统 ACP。锁定 buffer 的生命周期现在受打开的剪贴板 guard 约束，普通文本采集与临时粘贴快照共用有界读取。[`win_clipboard.rs:130`](../crates/tiez-core/src/infrastructure/windows_api/win_clipboard.rs#L130) · [`clipboard_ops.rs:61`](../crates/tiez-core/src/services/clipboard_ops.rs#L61)
- 同序列发布的富文本允许用独立 HTML 复核：把已解出的 UTF-16LE 码元还原为候选字节，仅当有效 UTF-8 的正文与 HTML 提取结果一致时才采用。只有一种格式、字节同时可解释为合法 UTF-16LE 和 UTF-8 且缺少旁证时，采用格式声明。旧历史无需迁移，已保存的乱码只能借助原始内容重新复制或手动编辑。[`clipboard/mod.rs:508`](../crates/tiez-core/src/services/clipboard/mod.rs#L508) · [`clipboard/utils.rs:881`](../crates/tiez-core/src/services/clipboard/utils.rs#L881)
- r6 的 `parse_cf_html`（`clipboard/utils.rs:2395`）在没有 UTF-16LE BOM 时只看两个位置上的零字节来猜编码，UTF-8 分支还会用原偏移直接切经过有损解码的字符串。遇到错误字节或偏移落在多字节字符中间，切片可能失效甚至 panic。r7 对源字节范围做边界检查，再严格解码，并在范围不可用时尝试片段。有效 UTF-8 维持原字节偏移。有明确宽字符特征的旧 HTML 单独按 UTF-16LE 解析。[`clipboard/utils.rs:2407`](../crates/tiez-core/src/services/clipboard/utils.rs#L2407)
- 写入侧 `set_clipboard_text`、`set_clipboard_text_and_html` 和图片附带富文本共用 `add_text`。标准文本通过 `encode_utf16`、`to_le_bytes` 和宽 NUL 写入格式 13。`generate_cf_html` 计算 UTF-8 字节偏移，`HTML Format` 用独立注册格式写入 UTF-8 和单字节 NUL。`get_clipboard_raw_format` 按注册名返回有界原始字节，RTF 在这里按格式探测和保留，不当作宽文本解码。`CF_HDROP` 只在自身格式内按 `fWide` 判定编码。Windows 普通复制仍可走 arboard，其 `clipboard-win` 实现使用 `MultiByteToWideChar(CP_UTF8, …)` 写格式 13。[`win_clipboard.rs:423`](../crates/tiez-core/src/infrastructure/windows_api/win_clipboard.rs#L423) · [`win_clipboard.rs:570`](../crates/tiez-core/src/infrastructure/windows_api/win_clipboard.rs#L570) · [`win_clipboard.rs:621`](../crates/tiez-core/src/infrastructure/windows_api/win_clipboard.rs#L621) · [`clipboard_ops.rs:1027`](../crates/tiez-core/src/services/clipboard_ops.rs#L1027)
- 采集管线收到的是已经解码的 Rust 字符串，随后做类型识别、换行清理和持久化。SQLite 正文与 HTML 是 `TEXT`，读取时取回 `String`。同步正文用 JSON 字符串或严格的 `String::from_utf8` 读取正文 blob。这些后续环节可能传播已产生的乱码，字节按 UTF-16LE 拼对的环节在 Win32 采集或旧版 HTML 解析处。[`pipeline.rs:165`](../crates/tiez-core/src/services/clipboard/pipeline.rs#L165) · [`database.rs:727`](../crates/tiez-core/src/database.rs#L727) · [`clipboard_repo.rs:1532`](../crates/tiez-core/src/infrastructure/repository/clipboard_repo.rs#L1532) · [`cloud_protocol.rs:1027`](../crates/tiez-gpui/src/extensions/cloud_protocol.rs#L1027)

## P0-B 直贴误报

r6 有两个文案出口。截图中的完整文案来自 `crates/tiez-gpui/src/model.rs:1738`，此时还没有提交剪贴板写入。另一个出口 `crates/tiez-core/src/services/clipboard_ops.rs:248–254` 由操作线程返回，在读取条目前、准备粘贴前、打开及清空剪贴板前、发送输入前及等待修饰键期间复核。该出口把用户取消与窗口或子控件变化共用一条提示。`ops.rs:391` 传递 `Validation` 的正文。

| 场景 | r6 源码触发条件 | r7 行为 |
| --- | --- | --- |
| 热键呼出后向 QQNT 粘贴 | `win32.rs:289` 在 `WM_HOTKEY` 捕获。旧 `window_tracker.rs:55–79` 需要 `GetGUIThreadInfo` 成功、`hwndActive` 精确等于前台 HWND，以及可见的 `hwndFocus` 且 `GA_ROOT` 一致。第 109–114 行还要求焦点子窗身份以后完全相同。QQNT 的 Chromium 主窗和渲染子窗切换、临时空焦点或跨进程查询失败都能触发。截图无法分辨具体哪一次 Win32 查询失败。 | 呼出只显示面板。点击后捕获当前外部前台窗口，用 HWND、PID 和 GUI 线程校验其身份。Chrome、Electron、普通编辑器等无需提供稳定的子控件 HWND。 |
| 被动点击卡片、拖滚动条 | `ui.rs:387` 由左键事件进入粘贴。`gpui_platform_windows 0.3.0` 的 `events.rs:97` 默认返回 `MA_ACTIVATE`，r6 的 `win32.rs:766` 只在样式存在时拦截。其 `events.rs:483` 的普通按下只调用 `SetCapture` 再分发。卡片的 `track_focus` 和 `gpui 0.3.0` 的 `window.rs:3061` 更新 GPUI 控件焦点。Windows 的 `SetFocus`、`SetForegroundWindow` 在平台的显式 `activate` 路径（`window.rs:836`）。正常卡片点击没有调用这条路径的源码证据。 | 主面板在安装子类时设 `WS_EX_NOACTIVATE`，对子类收到的 `WM_MOUSEACTIVATE` 返回 `MA_NOACTIVATE`，同时保留鼠标消息。搜索和其他文字输入显式激活。 |
| 托盘左键、溢出区和右键菜单 | `desktop/native.rs:320,358` 直接使用前台捕获。当前台已经是任务栏或旧版溢出窗口时，旧跟踪器排除它们后返回空。Win11 新溢出窗口也可能通过旧类名过滤，随后在子控件校验处失败或落到错误目标。右键菜单只尝试交回给打开菜单前捕获的目标。 | 仅在明确的托盘操作中，复用跟踪到的连续「外部应用 → 托盘」前台转换。验证仍是同一个托盘窗口再尝试交还，或在本进程仍持有菜单前台时交还。托盘记录从不直接授权发送按键。卡片仍以当时真实的外部前台窗口为准，Shell 占据前台时提示无法找到目标。 |
| 钉住后连续粘贴，或点击前切到其他应用 | `model.rs:2387` 只在面板从隐藏变为可见时保存目标。旧目标此后被卡片动作反复使用，切窗口或替换输入控件都会被拒绝。 | 每次动作独立捕获当前的外部前台。动作提交后固定该目标，若用户随后切走或取消，操作线程中止。 |
| 点击搜索、清空搜索及编辑后交还 | `model.rs:2439–2450` 激活之前可能清掉旧目标。旧的 `restore_from_owned_window` 还要求捕获的子窗存活，面板仍为前台、`SetForegroundWindow` 成功，等待最多 100 ms 后再精确比对子窗。Esc 清空查询时仍处于编辑状态。 | 仅在显式激活前记录当时的外部目标。只从仍持有前台的 TieZ 窗口交还，`WM_NULL` 保留为有界等待，最后检查实际前台与窗口身份。编辑后前台已是其他合法应用时按该应用处理，否则用不同提示说明原目标缺失或交还失败。 |

实现入口见 [`model.rs:1718`](../crates/tiez-gpui/src/model.rs#L1718)、[`model.rs:2452`](../crates/tiez-gpui/src/model.rs#L2452)、[`window_tracker.rs:55`](../crates/tiez-core/src/infrastructure/windows_api/window_tracker.rs#L55)、[`window_tracker.rs:314`](../crates/tiez-core/src/infrastructure/windows_api/window_tracker.rs#L314)、[`win32.rs:768`](../crates/tiez-gpui/src/win32.rs#L768) 和 [`desktop/native.rs:320`](../crates/tiez-gpui/src/desktop/native.rs#L320)。

前台校验排除本进程窗口、任务栏、已识别的开始菜单和其他壳窗口。操作线程仍在写入前和发送输入前核对取消、目标和剪贴板。成功关闭剪贴板后仍核对新的序列号及所有者，沿用 r6 针对合成格式的修复。目标丢失、用户取消、系统剪贴板变化分别提示。`SendInput` 受 Windows UIPI 限制，发往更高完整性窗口时可能被系统拒绝，现有发送计数错误仍保留。窗口前台检查与发送按键是两次 Win32 调用，无法原子完成，也无法确认目标应用已处理按键。[`clipboard_ops.rs:248`](../crates/tiez-core/src/services/clipboard_ops.rs#L248) · [`win_clipboard.rs:516`](../crates/tiez-core/src/infrastructure/windows_api/win_clipboard.rs#L516)

## 编译与产物

Rust 1.100.1，目标 `x86_64-pc-windows-msvc`。生产提交工作树干净。默认和 `--features tiez-core/portable` 的 Release 构建均使用 `CARGO_NET_OFFLINE=true`、`--locked --offline`，均为零错误、零编译警告。NSIS 3.11 使用默认 Release 生成下列产物，独立报告作为后续文档提交。

```powershell
$env:CARGO_NET_OFFLINE = 'true'
./scripts/build-windows.ps1 -Package -ArtifactSuffix performance-round3-r7 -MakeNsis "$env:LOCALAPPDATA/tauri/NSIS/makensis.exe"
```

| 产物 | 字节数 |
| --- | ---: |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r7-windows-x64-setup.exe` | 11,293,519 |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r7-windows-x64.exe` | 46,036,992 |
| `artifacts/windows/DEPENDENCY-LICENSES-performance-round3-r7.txt` | 4,525,859 |

## 待实机复验

- 从 QQNT、Chrome/Edge、VS Code、记事本和终端分别复制新建的中英混合、表情、多行纯文本和富文本。另用隔离生成的 ANSI-only、错标与错误偏移样本核对正文及格式。
- 在 QQNT 输入框用全局热键呼出，点击卡片和纯文本按钮。再核对浏览器、编辑器和终端，观察光标原位是否收到内容，以及滚动条点击时原目标是否仍在前台。
- 核对普通托盘、Win11 托盘溢出区和右键菜单。钉住面板后连续粘贴两次，切换输入控件后再点，切到另一合法前台应用后再点。
- 点击搜索并用 IME 输入，分别核对 Enter、清空查询后点击、Esc 隐藏。动作开始后切到另一应用、隐藏取消或覆盖系统剪贴板，确认没有向错误窗口发送输入，错误提示与阶段相符。核对开始菜单等壳窗口和提权目标。
- 在不同 DPI 核对右端六个顶部图标、搜索框、卡片动作、时间、滚动条和底边圆角。继续检查剪贴板序列误报与 `Validation(...)` 外壳未复现。

本轮验证范围为源码审查、默认和 portable 离线 Release 编译、NSIS 打包及产物文件大小。实机验收待完成。

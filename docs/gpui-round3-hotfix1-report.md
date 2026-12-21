# GPUI 第三轮性能分支实机热修

## P0-1 直贴误报与错误提示

`crates/tiez-gpui/src/model.rs` 的 `PanelModel::paste_selected` 捕获点击时的剪贴板序列和原目标。`crates/tiez-gpui/src/ops.rs` 将请求交给 Core，`crates/tiez-core/src/services/clipboard_ops.rs` 的 `PanelPaste::check` 在写入前核对序列、目标焦点和取消状态，`validate_input` 在注入按键前还核对剪贴板所有者。

带 `PanelPaste` 的纯文本、富文本转纯文本及文件列表的文本回退进入原生 `set_clipboard_text`。富文本的文本与 HTML、补写的命名格式和图片回退都传入同一个 guard。常规图片的 DIB、PNG 或动图附加格式，以及文件和本地视频的 `CF_HDROP` 也走带 guard 的写入。上述路径都从 `crates/tiez-core/src/infrastructure/windows_api/win_clipboard.rs` 的 `write_clipboard` 以面板 HWND 调用 `OpenClipboard`。`arboard` 文本回退属于未传 guard 的路径。

共享写入函数原先在 `CloseClipboard` **之前**保存序列。系统可以在关闭剪贴板时登记合成格式并推进序列，例如由 Unicode 文本提供其它文本格式。因此同一次写入可能让后续 `validate_input` 误报剪贴板已变化，分步富文本的下一次写入也可能在 `check` 处被拦。这个源码缺陷能解释实机报错，截图无法给出当时序列的具体数值。[Windows 合成格式](https://learn.microsoft.com/windows/win32/dataxchg/clipboard-formats#synthesized-clipboard-formats) · [剪贴板序列规范](https://learn.microsoft.com/windows/win32/api/winuser/nf-winuser-getclipboardsequencenumber) · [Wine 关闭时登记合成格式的实现对照](https://github.com/wine-mirror/wine/blob/master/server/clipboard.c)

每个写入步骤现在等 `CloseClipboard` 成功后再采样。在两次相同的非零序列读数之间核对所有者仍是面板 HWND，再记录该序列供下一步或输入前复核。保留了原目标焦点、取消和输入前校验，不在被动呼出时抢焦点。剪贴板关闭后与按键送达之间仍存在系统级竞争窗口，检测到外部覆盖时会中止，已写入的有效内容不会回滚。

错误文本的问题来自 `ops.rs` 的 `err_string` 用 `Debug` 格式化 `AppError`，`model.rs` 再把该字符串加到失败提示。已统一使用 `AppError::Display`，搜索、详情、标签和粘贴等操作回复都采用用户可读文案。

## P0-2 右侧裁切

`crates/tiez-gpui/src/main.rs` 以逻辑尺寸传入 `WindowOptions.window_bounds`，创建隐藏的 `PopUp`。本地 Cargo 缓存的 `gpui-0.3.0` Windows manifest 声明 `PerMonitorV2`，`gpui_platform_windows-0.3.0/src/window.rs` 的 `retrieve_window_placement` 用目标显示器比例转换初始位置和尺寸。实际被动呼出由 `win32.rs` 的 `show_panel_near_cursor` 按光标所在显示器 DPI 将逻辑尺寸转换一次，再用物理工作区和 `SetWindowPos` 定位。

缺陷出在 `PanelModel::show_panel_with_target` 在持有 GPUI 的 App 和 Window 更新借用时同步调用 `SetWindowPos`。Windows 立即发出 `WM_SIZE`，平台缓存的 `events.rs::handle_size_change` 用实际客户区像素更新平台逻辑尺寸和渲染器。随后 `gpui-0.3.0/src/window.rs` 注册的 `on_resize` 经 `app/async_context.rs::update_window` 试图再次借用 App，此时无法进入 `Window::bounds_changed`。底层表面已更新，GPUI 的 `viewport_size` 仍可能是旧值。`draw_roots` 用该视口排版，所以旧宽度大于客户区时，最右一列会同时失去标题按钮、搜索末端和卡片右侧内容。`ui.rs` 的标题、搜索、分类和虚拟列表都以根宽度为约束，分类栏保留横向滚动。

呼出结束后，在已有的 App 和 Window 上直接运行 `Window::bounds_changed`，把平台最新逻辑尺寸和比例同步到布局并请求重绘。`win32.rs::panel_frame_proc` 继续先把 `WM_DPICHANGED` 交给 GPUI 更新比例、应用系统建议矩形。如果这个过程中没有 `WM_SIZE`，会用 `GetClientRect` 的实测物理尺寸补给 GPUI，以覆盖像素尺寸恰好不变的 DPI 切换。正常尺寸消息继续使用原路径。

## P0-3 底部亮白条

`ui.rs::render_panel` 的外层主题底色覆盖 GPUI 视口。若旧逻辑高度换算后小于新表面，底部没有深色背景图元覆盖。`gpui_renderer_d3d11-0.3.0/src/directx_renderer.rs::render` 的 `Opaque` 分支以 `[1.0; 4]` 清屏，未覆盖的表面会显示白色。DirectComposition 使用预乘 alpha 交换链，常规 HWND 交换链忽略 alpha，两条路径都在 `try_resize` 使用收到的物理客户区尺寸调用 `ResizeBuffers`。

面板的 `WM_NCCALCSIZE` 已将整个窗口矩形作为客户区，覆盖了 GPUI 默认只收回标题栏顶部空间的逻辑。`WS_THICKFRAME` 继续供缩放使用。GPUI 注册的 Win32 类背景刷是黑色，`WM_ERASEBKGND` 采用系统默认处理，`WM_PAINT` 进入 `draw_window`。面板路径没有扩展 DWM 玻璃边距。源码因此指向视口未覆盖整个 D3D 表面，截图本身无法测量两个渲染尺寸或验证白条消失。

底部与右侧共用视口同步修复。主题底色继续填满视口，DWM 圆角、旧系统的圆角区域及外圈命中沿用现有机制。顶部拖动、四边四角缩放、混合 DPI 和被动激活的组合仍需实机验证。

## 构建与交付

| 本地提交 | 变更 |
| --- | --- |
| `1e9d124e2344944790ab84e0bb379205dfcdff9a` | 直贴序列采样与错误文案 |
| `44d927fc2b60e3a08b6f5d2eafd1c63b56b191f5` | 右侧裁切与底部白条的共用窗口修复，产物对应的源码提交 |

Rust 1.100.1 Windows x64 Release 在 `CARGO_NET_OFFLINE=true`、`--locked --offline` 下成功完成，最终编译无错误和警告。`scripts/build-windows.ps1 -Package -ArtifactSuffix performance-round3-hotfix1` 使用 NSIS 3.11 完成本地打包。验收依据为源码、编译和文件字节数。测试、烟测、应用与安装器启动、真实数据库访问、SHA 校验及 500k 基准均未执行。

| 产物 | 字节数 |
| --- | ---: |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-hotfix1-windows-x64-setup.exe` | 11,026,710 |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-hotfix1-windows-x64.exe` | 45,004,288 |
| `artifacts/windows/DEPENDENCY-LICENSES-performance-round3-hotfix1.txt` | 4,525,859 |

## 待实机复验

- 安装上述热修包。在普通编辑器和支持对应格式的程序中，用合成测试数据验证普通文本、富文本及转纯文本、静态与动态图、文件的直贴。分别检查普通与钉住模式、从搜索恢复原目标、外部覆盖剪贴板或切换焦点时中止，以及错误提示的可读性。
- 用 100%、125%、150% 和 175% 缩放验证首次与再次呼出。检查 6 个标题图标、搜索清除按钮、分类横滚、卡片时间与操作按钮以及滚动条。
- 验证明暗主题底边和四角，特别是错误栏显示时。把窗口拖过不同 DPI 的显示器并验证顶部拖动、四边四角缩放、最小尺寸、底边命中及被动呼出期间的原窗口焦点。

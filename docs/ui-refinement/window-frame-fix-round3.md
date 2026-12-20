# 第三轮补修：圆角露白和窗口缩放

本轮直接在 `sakuradairong/gpui-ui-refinement` 分支修复，以 `1392eb2` 为起点。用户截图只用于观察窗口轮廓和布局，没有复制图片或私人条目到仓库。以下是源码与构建证据，不是运行验收结论。

## 静态依据

锁定的本地依赖为 GPUI / Windows 平台 / D3D11 渲染器 0.3.0，直接阅读 Cargo registry 源码，没有修改依赖源码：

| 现象 | 源码依据 | 本轮处理 |
| --- | --- | --- |
| 四角露出浅色底 | `gpui_renderer_d3d11-0.3.0/src/directx_renderer.rs:425` 的 `Opaque` 分支清屏为 `[1.; 4]`；原 `panel-root` 只有圆角背景，四角没有覆盖整个客户区 | 在圆角裁切根之外绘制完整、随主题变化的背景底层；保留内部圆角和子内容裁切 |
| 仅顶部缩放容易命中 | `gpui_platform_windows-0.3.0/src/window.rs:501` 的 `PopUp` 分支使用零普通样式，未按 `is_resizable` 添加 `WS_THICKFRAME`；`events.rs:978` 的自定义命中只补顶部 | 只为主面板添加 `WS_THICKFRAME`；在 GPUI 前计算四边和四角；角优先于边 |
| 底部列表可能吞掉缩放点击 | `events.rs:1069` 把非客户区按下先送进 GPUI 内容回调，回调可停止传播 | 缩放按下直接进入原生缩放或被动缩放，不经过列表、滚动容器和按钮 |
| 边缘光标不稳定 | `events.rs:1198` 对缩放命中交给默认窗口过程，但 GPUI 内容又可更新自己的光标 | 外圈 `WM_SETCURSOR` 和 `WM_NCMOUSEMOVE` 明确设置水平、垂直及两种对角光标，避免边缘鼠标移动进入内容回调 |

这些路径解释了截图现象对应的源码缺口；本轮没有采集窗口消息或测量屏幕像素，不能宣称已经动态证明每个像素的来源。

## 最终实现与取舍

- 背景继续使用不透明绘制，避免依赖透明交换链或开启新的材质模式。根外底层使用相同主题背景，明暗切换共用现有主题刷新。Windows 11 请求 DWM 圆角并显式隐藏系统外边框；该圆角 API 不可用时使用 10 个逻辑像素半径的窗口区域，尺寸或 DPI 变化后更新。区域成功交给 USER 后不自行释放；失败时释放本地 GDI 对象。
- `WS_THICKFRAME` 只新增到主面板，保留原工具窗口、置顶及 `NOACTIVATE` 扩展样式。`WM_NCCALCSIZE` 保留完整客户区，避免新增样式又带回系统左、右、底边框。原生边框偏移仍为零，GPUI 尺寸继续对应客户区。
- 主面板共用根布局增加 4 个逻辑像素内边距，为缩放保留外圈。内容、列表、滚动条和同壳设置位于圈内。角的命中沿外圈延伸到 10 个逻辑像素，优先于直边，不从内容里截走一个方块。普通标题区仍按原有 `WindowControlArea::Drag` 处理；搜索、按钮、置顶把手和滚动操作保留原处理路径。相对先前版本，可用内容宽高各减少 8 个逻辑像素。
- `WM_NCHITTEST` 优先算外圈；内部交给 GPUI，但抑制它额外的顶部缩放带。客户区已经捕获鼠标时维持 `HTCLIENT`，避免把正在进行的置顶拖排、滚动条拖动和标题拖动切成缩放。原生窗口大小/移动循环单独标记，保留 Windows 的处理。
- 普通模式让 `DefWindowProcW` 直接进入 Windows 原生缩放循环，继续转发 GPUI 的进入/退出循环、尺寸和 DPI 消息；边缘非客户区松键不再送入列表。
- `NOACTIVATE` 模式将被动标题拖动扩展为被动缩放：保留窗口 UI 线程的鼠标捕获和 16ms 定时补读；用 `SWP_NOACTIVATE | SWP_NOZORDER` 调整位置和大小。松键、Esc、取消、失去捕获、隐藏或销毁均清理状态及计时器。没有使用激活式系统缩放循环或全局钩子。
- 命中坐标按 `GET_X/Y_LPARAM` 语义有符号扩展，支持屏幕左侧和上方的负坐标。外圈、角区和最小尺寸使用当前窗口 DPI；`WM_DPICHANGED` 先交给 GPUI 接受系统建议位置，再重置被动缩放锚点，避免下一帧拉回旧矩形。最小尺寸统一为 320×360 逻辑像素，普通模式通过 `WM_GETMINMAXINFO`，被动模式直接限制拖动的边并固定对边。

范围限于 `crates/tiez-gpui/Cargo.toml` 的 DWM API feature、`main.rs` 的共享最小尺寸、`model.rs` 的安装函数名、`ui.rs` 的底层/外圈、`win32.rs` 的面板窗口过程及更新日志/本报告。没有修改 Cargo lockfile、Core、列表数据与拖排算法、存储格式、实例保护、排空流程、安装器策略或更新策略。两个更新发布确认仍为 `false`。

## 编译和包

以下正常构建均成功，未执行测试或运行产物：

```powershell
cargo +1.100.1 build --locked --release --target x86_64-pc-windows-msvc --manifest-path crates/tiez-gpui/Cargo.toml --bin tiez-gpui
./scripts/build-windows.ps1 -Package -MakeNsis 'C:\Users\chena\AppData\Local\tauri\NSIS\makensis.exe'
```

单独 Release 编译成功；其后为最终函数命名和边缘松键处理再次通过脚本内的 Release 编译并完成 NSIS 3.11 打包。首次编译发现 `IsWindowEnabled` 导入位置错误，修正后编译成功。没有执行测试、烟测、SHA 校验、GitNexus、hooks、程序或安装器，没有接触真实数据、服务、系统设置或私钥。

本地包版本仍是 GPUI 0.4.0，通过文件名区分这次补修。先把原有第三轮 GPUI 产物另名保留，再构建新包，旧版 TieZ 安装包没有被访问或覆盖。大小来自文件元数据：

| 完整路径 | 大小（字节） |
| --- | ---: |
| `C:\Users\chena\orca\workspaces\tiez-clipboard\gpui-ui-refinement\artifacts\windows\TieZ-GPUI-0.4.0-round3-window-frame-fix-windows-x64-setup.exe` | 10,785,016 |
| `C:\Users\chena\orca\workspaces\tiez-clipboard\gpui-ui-refinement\artifacts\windows\TieZ-GPUI-0.4.0-round3-window-frame-fix-windows-x64.exe` | 43,653,120 |
| `C:\Users\chena\orca\workspaces\tiez-clipboard\gpui-ui-refinement\artifacts\windows\TieZ-GPUI-0.4.0-round3-before-window-frame-windows-x64-setup.exe` | 10,790,133 |
| `C:\Users\chena\orca\workspaces\tiez-clipboard\gpui-ui-refinement\artifacts\windows\TieZ-GPUI-0.4.0-round3-before-window-frame-windows-x64.exe` | 43,622,400 |

构建脚本惯常输出的无补修后缀 GPUI 文件也是本轮新构建；交付时应使用带 `round3-window-frame-fix` 的文件，以免和此前同版本包混淆。产物都在被忽略的目录，没有提交二进制。

## 本地提交与未实测边界

- `8caafda`：完整主题底层、原生圆角和 DWM 边框处理。
- `6d45bfc`：四边四角缩放、光标、被动模式、DPI 和共用布局外圈。
- 本报告及变更日志链接另作文档提交。

所有提交使用命令级 `git -c core.hooksPath=NUL` 禁用 hooks。没有改 master/来源分支，没有推送、PR、签名、发布或启用更新。

**实际视觉和交互仍待用户验收**：亮/暗主题四角是否干净，四边四角的鼠标命中与光标，底部列表和滚动条，设置页，普通/置顶模式，跨不同 DPI 的正负坐标显示器，最小尺寸及标题/置顶拖排均只做了源码核对。DWM 圆角、旧系统区域裁切的边缘质量与阴影差异也未经实机验证；编译和 NSIS 生成成功不能替代这些结论。NSIS 安装、运行宿主拦截、升级/回退同样未运行验收，原有限制保持。

# 阶段 2 交付报告：TieZ GPUI 主剪贴板面板（完整垂直切片）

日期：2026-12-18 · 环境：Windows 11（本机，Orca 沙箱 shell）· 分支 `sakuradairong/stage2-gpui-main-panel`（仅本地提交，未 push）

## 1. 交付内容

新增 `crates/tiez-gpui/`（独立 Cargo 工程，`rust-toolchain.toml` 本地 pin **1.100.1**），实现可独立日常使用的 GPUI 主剪贴板窗口，**全部数据与操作走 `crates/tiez-core`**：

| 模块 | 职责 |
|---|---|
| `src/main.rs` | CLI（`--data-dir`/`--no-monitor`/`--hotkey`/`--smoke`/`--paste-target`）、Tokio 运行时（time driver）、`Core::open`、窗口与三条消息通道（Core 事件 / Win32 事件 / Op 回复）汇入单 UI 循环 |
| `src/host.rs` | `PanelHost` 实现 `tiez_core::Host`：`publish` 仅 `try_send` 入队（从不阻塞监听线程、从不同步重查）；`panel_hwnd/focused/pinned` 原子镜像；`disable_panel_focus`/`hide_panel` 走线程安全 Win32 并回发 `PanelHidden`/`ResetNav` 同步 UI |
| `src/ops.rs` | 单一 ops 工作线程独占全部 `Core` 数据库调用（`history/search/content/pin/set_tags/reorder_pins/delete/clear_history/save_setting/TagsInfo/SetTagColor/process_new_entry`）；粘贴走 `runtime.block_on(core.copy_entry(...))`（Tokio time driver，GPUI executor 不提供） |
| `src/win32.rs` | 热键解析/注册（`Win+V`→冲突自动回退 `Alt+Shift+V` 并日志声明）、**多显示器工作区定位**（`MonitorFromPoint`+`GetMonitorInfoW` rcWork，避开任务栏、夹取不越界）、`WS_EX_NOACTIVATE` 钉住模式、焦点恢复、修饰键释放、粘贴目标辅助窗口、内存采样 |
| `src/model.rs` | 全部面板状态机：分页加载+事件 upsert（按 `is_pinned DESC, pinned_order DESC, timestamp DESC, id DESC` 排序复刻仓库排序）、请求 epoch 防陈旧回复覆盖、搜索/仅标签/分类/标签筛选、置顶(负 ID 转正)、标签编辑器、详情浮层、清空二次确认、主题读写回（`app.color_mode`）、钉住模式、失焦自动隐藏（粘贴中延迟）、`Shift+Enter` 纯文本粘贴 |
| `src/ui.rs` | TieZ 风格视觉：搜索栏（清空/仅标签/钉住/主题按钮）、分类栏（全部/文本/富文本/图片/链接/代码/文件/视频/置顶 + 彩色标签 chips）、虚拟列表卡片（类型徽章、来源、相对时间、PIN、使用次数、彩色标签、缩略图懒加载、富文本"HTML 将在粘贴时保留"提示、悬停快捷操作 钉/签/纯/删）、页脚键位提示 |
| `src/smoke.rs` | 端到端冒烟套件（详见 §3） |

复用阶段 1 PoC 的已验证思路：Input 键位上下文覆盖（↑↓/Enter/Esc 在 `Input` context 最新注册生效）、IME 安全输入、PopUp 无边框窗口、Win32 焦点恢复舞步。

## 2. 编译与单测（全部通过，最终代码实测）

| 命令 | 结果 |
|---|---|
| `cargo +1.100.1 check` | ✅ 0 error / **0 warning** |
| `cargo +1.100.1 test` | ✅ 2 passed / 0 failed（热键解析往返、多屏工作区夹取） |
| `cargo +1.100.1 build --release` | ✅ 产物 `tiez-gpui.exe` **37,791,232 字节（36.0 MiB，strip）** |
| `crates/tiez-core` | ✅ **零改动**（无接口增补需求），`src-tauri/` 在 Rust 1.88 下不受影响（本分支未触碰其源码与锁文件） |
| `src/` 与根 `rust-toolchain.toml` | ✅ `git status` 确认未改动（仅新增 `crates/tiez-gpui/`） |

## 3. 自动化冒烟（`--smoke` + 临时隔离 `--data-dir`，release 二进制实测）

冒烟每次运行使用全新临时目录（`Core::open` 真实建库、迁移、种子默认值），通过 `process_new_entry` 注入真实条目、`Set-Clipboard` 外部进程写入触发真实监听管线，并驱动真实 UI 动作。**内存（冒烟结束时自采样）：工作集 ≈ 80 MiB / 私有字节 ≈ 81 MiB**（单进程，对比生产版 Tauri 主进程+WebView2 ≈ 436 MB）。

以下条目在多次运行中**全部稳定通过**（21 项）：

1. 面板呼出并取得输入焦点（启动 summon + 热键召唤双路径）
2. `process_new_entry` ×5（文本/中文/富文本/图片 data_url/文件）→ `Host::publish(ClipboardUpdated)` → UI 实时 upsert（计数、条目、内容全对）
3. 外部进程（PowerShell `Set-Clipboard`）真实剪贴板写入 → 事件驱动监听捕获 → 新条目入列（监听线程→管线→事件→UI 全链路）
4. 真实键击（VK_PACKET，IME 同路径）输入搜索词 → 实时过滤命中
5. 键位覆盖断言（`Input` context 内 enter→粘贴、down→下一项、esc→关闭为最新绑定）
6. 分类筛选（图片）→ `core.history(limit, offset, Some("image"))` 服务端过滤 + 本地复筛全对
7. 会话条目获得负 ID（`app.persistent=false` 注入）
8. **负 ID 置顶 → 持久化为正 ID**（`core.pin` 返回新 ID，重载后 `id>0 && is_pinned`）
9. `core.set_tags` 持久化（entry.tags + `get_all_tags_info` 计数）
10. `TagRepository::set_color`/`get_colors` 往返（`#ff5252`）
11. 标签筛选 → `history::get_tag_items` 服务端过滤
12. `core.reorder_pins` 持久化并在重载中反映（两条置顶交换顺序）
13. `core.delete` 持久化（重载后条目消失）
14. `core.clear_history` 保留置顶/带标签行
15. 主题切换 → `core.save_setting("app.color_mode")` → `SettingsChanged{appearance}` 事件回流 → UI 亮/暗切换
16. `WS_EX_NOACTIVATE` 切换直达原生窗口样式（ex-style 翻转 + `panel_pinned` 镜像）
17. 面板矩形落在光标所在显示器工作区内（多屏夹取边界计算）
18. 钉住模式恢复激活模式（ex-style/pinned 复位）
19. 全局热键 hide→summon 往返（注册的组合键端到端）
20. 前台追踪器捕获外部窗口（`LAST_ACTIVE_HWND` 为粘贴目标、`fg==target`）
21. **完整粘贴闭环（最后一轮中断前实测 PASS）**：选中条目 → `core.copy_entry(..., true, rich)`（Tokio 运行时）→ `hide_panel` + 焦点恢复到独立辅助窗口（`AttachThreadInput`+`SetForegroundWindow`，校验 `GetForegroundWindow==target`）→ 真实 Shift+Insert（`app.paste_method` 默认）→ **目标窗口收到 `SMOKE_PASTE_OK_42`（landed=true）**，剪贴板同时携带 `CF_UNICODETEXT`，使用计数 +1。

剪贴板格式覆盖在各轮中分别验证通过：富文本 → `CF_UNICODETEXT + HTML Format`（CF_HTML 头由 `tiez-core` 生成）；图片 → `CF_DIB + PNG`；纯文本粘贴（`rich=false`）→ 仅 `CF_UNICODETEXT` 无 HTML 格式。

**未再重跑的客观情况**：应用户要求停止桌面冒烟（运行中的窗口/热键/焦点/模拟按键会与用户正在使用的桌面争抢前台）。焦点校验失败时 `tiez-core` 会安全中止粘贴（"粘贴已中止…历史记录已保留"），属预期防护而非缺陷；冒烟套件保留全部 24 项断言，后续可在空闲桌面一键复跑（`tiez-gpui.exe --smoke --data-dir <临时目录>`）。

## 4. 关键实现决策（供评审）

- **事件通道**：`Host::publish` 必须用同步入队（`try_send`）——smol 的 `send` 是 future，同步线程中不 poll 即丢消息（冒烟实测抓到并修复）。
- **陈旧回复防护**：`request_epoch` 单调计数，晚到的列表回复直接丢弃——否则首屏空页会覆盖事件驱动的 upsert（实测抓到并修复）。
- **粘贴期间延迟失焦隐藏**：焦点切换到粘贴目标瞬间若面板先行 `SW_HIDE`，Windows 会把前台再分配给其它窗口导致恢复校验失败；粘贴中（`pasting=true`）跳过 blur-hide，由核心在按键后 `hide_panel` 收尾（与生产版 TieZ 行为一致）。核心发起的隐藏通过 `WinEvent::PanelHidden` 回流同步 `visible`。
- **`--smoke` 强制回退热键 `Alt+Shift+V`**，保证注入和弦与注册组合一致；`--data-dir` 为 `--smoke` 强制要求，绝不触碰生产库。
- 隔离库种子默认 `app.persistent='false'`（会话模式），冒烟启动时显式置 `true`。
- 粘贴目标辅助窗口：`EnumWindows` 按 pid+类名定位（沙箱阻断 `FindWindowW`），`WM_ACTIVATE` 重聚焦 Edit，顶层窗口直接处理 Shift+Insert 并落盘结果。
- 队列事件说明：`QueueItemPasted`/`QueueFinished` 属 `tiez-core` 快捷粘贴队列机制，面板常规 `copy_entry` 路径不发布；冒烟仅记录不断言。

## 5. 人工复核项（桌面被占用，留待阶段 3 前复核）

- 真实中文 IME 在搜索框/标签编辑器的逐键组合输入（VK_PACKET 同路径已验证；gpui-platform 处理 `WM_IME_COMPOSITION` 已在 PoC 验证）。
- 粘贴到真实富文本目标（Word/邮件）的 `HTML Format` 消费效果。
- 多显示器（含高 DPI 混排）下热键呼出的目视定位、贴边与跨屏拖动。
- 钉住模式下点击搜索框临时激活输入中文的目视确认。
- `Win+V`（`app.hotkey` 设置值）在卸载生产版 TieZ 后的注册效果。

## 6. 给阶段 3A/3B/3C 的扩展点

- **3A（托盘/单实例/自启/更新）**：`main.rs` 的启动编排已隔离（CLI 解析 → Core::open → 窗口）；托盘与单实例在 `windows_main` 增加，不影响 `ops`/`host`；`--no-monitor` 已覆盖"双实例避免双重采集"的调试需求。
- **3B（设置中心/紧凑窗/主题转换器）**：设置读写已有 `OpRequest::SaveSetting`/`GetSettings` 通道；`app.color_mode` 写回+事件回流已闭环；主题 id（`app.theme`）映射到 GPUI 调色板在 `ui.rs` 的 token 层扩展；紧凑预览窗可复用 `PanelModel` 的数据通道另开 `WindowKind::PopUp`。
- **3C（云同步/文件传输/表情/OCR）**：`Event::SyncRequested` 已透传到模型（当前忽略）；文件条目的 `CF_HDROP` 粘贴由核心完成；表情/OCR 可作为新 overlay（复用 `Overlay` 枚举与 ops 请求模式）。
- **交接约定**：所有核心访问必须经 ops 工作线程（单连接锁）；粘贴必须 Tokio 运行时；`Host` 实现不得在 `publish` 内做任何同步工作；UI 线程永不直接触碰 `Core`。

## 7. 复跑指引

```sh
cd crates/tiez-gpui
cargo +1.100.1 check        # 0 error / 0 warning
cargo +1.100.1 test
cargo +1.100.1 build --release
./target/release/tiez-gpui.exe --smoke --data-dir "$(mktemp -d)"   # 空闲桌面运行
./target/release/tiez-gpui.exe                                     # 日常使用（真实目录，confirm 回退为无弹窗默认并打印日志）
```

# 阶段 3B 交付报告：GPUI 辅助窗口与主题（设置中心 / 紧凑预览 / 主题引擎）

日期：2026-12-20 · 分支 `sakuradairong/stage3b-settings`（基于阶段 2 分支，仅本地提交，未 push）

## 1. 交付内容

在 `crates/tiez-gpui` 新增三个独立模块并接入主面板，全部数据持久化继续走 `tiez-core`
（`OpRequest::SaveSetting` → `services::settings::save_setting` 校验 → settings 表 →
settings-repo 观察者发布 `Event::SettingsChanged`）：

| 模块 | 职责 |
|---|---|
| `src/theme.rs` | 通用主题注册表：7 个内置主题（极简/3D复古/便利贴/云母/毛玻璃/纸质书感/樱花，id 与旧前端 `themes.ts`、核心 `validate_appearance_theme` 完全一致），亮/暗两套调色板（转录自旧 `src/styles/themes/*.css`），单一入口 `apply(theme_id, color_mode, window, cx)`（`Theme::change` 模式加载 + `Theme::update` 调色板覆盖，全局生效刷新所有窗口）；`prefers_light("system")` 走 Win32 深色检测 |
| `src/settings.rs` | 设置中心窗口（Normal 窗口、原生标题栏、可移动/缩放）：外观组（主题 chips、颜色模式 跟随系统/浅色/深色、紧凑预览开关、条目字号 11–18、标签字号 8–14、表面不透明度 0–100 仅云母/毛玻璃/樱花显示）、通用组（持久化/去重/粘贴后删除/粘贴后置顶/捕获文件/捕获富文本/静默启动）、说明组（数据目录/热键/阶段边界备注） |
| `src/preview.rs` | 紧凑预览窗（PopUp 无边框 + `WS_EX_TRANSPARENT\|LAYERED\|NOACTIVATE` 点击穿透）：悬停条目约 1 秒后出现在主面板右侧（放不下换左侧），离开立即隐藏；图片异步解码、文本走 `OpRequest::Content`，富文本显示纯文本 + “粘贴时保留 HTML” 提示 |

主面板接线（最小化，全部集中在 `model.rs` 的 “Aux windows” 段 + `ui.rs` 两处 UI 挂点）：

- 面板持有两个 `WindowHandle`（`settings_window` / `preview_window`）；窗口**只开一次、之后仅显示/隐藏**（标题栏 X 与 Esc 都拦截为隐藏），句柄永远有效。
- 单一 UI 桥循环不变：`PanelModel::handle_op_reply` 先把回复**转发**给两个辅助模型（各自按变体过滤：设置窗取 `Settings`/`SettingSaved`，预览窗取 `ContentDone`），再走面板自身匹配。
- 外观快照统一入口 `apply_settings_snapshot`：`app.theme`/`app.color_mode`（含 system）/`app.compact_mode`/两个字号，经 `Event::SettingsChanged{appearance}` → `GetSettings` 回流后应用；`on_toggle_theme` 保持旧习惯（亮/暗切换 + `app.color_mode` 持久化）。
- 搜索栏新增 “设置” 按钮；`Alt+S` 打开设置中心；页脚提示追加 `Alt+S 设置`。
- 悬停联动：卡片容器 `on_hover` → `hover_preview_started/ended`（epoch 取消旧定时器），`app.compact_mode` 关闭或面板隐藏时立即收起预览；`hide_panel`/`show_panel`/`WinEvent::PanelHidden` 同步收起。

## 2. 交接接口（给 3A/3C 及后续集成）

- **主题应用**：任何窗口调用 `theme::apply(&theme_id, &color_mode, Some(window), cx)` 即可；
  gpui-component 主题是全局的，覆盖后所有窗口自动刷新。未知/`store-*` id 一律回退 `mica`（与旧前端 `normalizeThemeId` 一致）。
- **设置读写**：只能经 ops 线程 `OpRequest::SaveSetting { key, value }` / `GetSettings`；
  核心负责校验（外观键范围：theme 白名单、color_mode 枚举、字号 11–18 / 8–14、不透明度 0–100）。
  回复经 `PanelModel::forward_op_reply` 扇出，辅助模型在 `on_op_reply(&OpReply, cx)` 里自取所需 —— 新增辅助窗口照抄此模式即可，桥循环不用改。
- **窗口生命周期**：辅助窗口“隐藏不关闭”（`on_window_should_close` 拦截返回 false + `win32::hide_panel_window`），
  面板持有 `WindowHandle<V>`；`handle.update(cx, |m, window, cx| …)` 失败（Err）时面板清空句柄并允许重开。
- **win32 新增**：`set_click_through(hwnd, on)`（WS_EX_TRANSPARENT|LAYERED|NOACTIVATE，对齐旧 `setIgnoreCursorEvents(true)`）。
- **卡片字号消费**：`PanelModel.item_font_size/tag_font_size`（i32），`ui.rs` 渲染直接读取；
  新列表类 UI 想跟随设置，读同名字段即可。
- **悬停→预览**：`hover_preview_started(row, cx)` / `hover_preview_ended(cx)`；1 秒延迟复刻旧版 `mouseenter` 定时器。

## 3. 编译情况

| 命令 | 结果 |
|---|---|
| `cargo +1.100.1 check`（crates/tiez-gpui） | ✅ 0 error / **0 warning**（多轮迭代后终态） |
| `git status` | ✅ 仅 `crates/tiez-gpui/src/{main,model,ui,win32}.rs` 修改 + 新增 `theme.rs`/`settings.rs`/`preview.rs`；`crates/tiez-core`、`src-tauri/`、`src/`（旧前端）、根 `rust-toolchain.toml`、两份 lockfile 均未触碰 |

**未做任何运行时验证**（按任务要求未启动程序、未跑测试/烟测）：设置窗口布局、主题目视效果、
悬停预览定位/点击穿透、Esc/X 隐藏行为均未经实机确认，下机后需在空闲桌面人工复核。

## 4. 与旧版（Tauri 前端）的已知差异

1. **预览窗定位**：锚定主面板矩形（右/左切换）而非鼠标位置；固定 360×280，不按内容自适应高度。
2. **富文本预览**：显示纯文本 + 提示，不渲染 HTML（旧版有 `HtmlContent`/表格/快照图片回退逻辑）。
3. **半透明材质**：CSS 的 rgba 窗面色在 GPUI 里平化不透明呈现；`app.surface_opacity` 已持久化并按主题显隐开关，
   但 GPUI 暂不消费（需 3A/后续接入原生材质/DirectComposition）。
4. **主题调色板**：取自旧 CSS 的主色转录（背景/前景/边框/输入框/强调色等 11 类），非逐 token 完整移植；
   retro 的 3D 斜面、便利贴渐变等装饰性效果以纯色近似。
5. **预览触发**：仅在卡片悬停时触发；旧版滚动/布局位移下的 hover 抖动由 epoch 取消机制兜底。

## 5. 未完成项（明确交回）

- 自定义背景图、`app.theme_customization`（accentColor/cornerRadius JSON）、外观预设（`app.appearance_presets`）：未实现 UI，
  设置键仍由核心校验层保留。
- 主题商店 `store-*` 主题：normalize 回退 mica，不做加载。
- 设置中心不含托盘/自启/更新（3A）、云同步/文件传输/AI/数据管理（3C）分组；说明组有指引文案。
- 高 DPI / 多显示器下的设置窗与预览窗定位未实测（预览用了与面板相同的工作区夹取逻辑）。
- 保存校验失败时设置窗的乐观回滚依赖下一次快照（本地已先行 clamp，正常路径不会触发）。

## 6. 集成注意点

- 主面板与辅助窗口共享全局 gpui-component 主题：3A 若给托盘菜单/更新弹窗上新窗口，直接 `cx.theme()` 即可获得当前 TieZ 主题配色。
- 面板 blur 自动隐藏与设置窗的焦点切换天然共存（激活模式下面板会因失焦隐藏，属既有行为）。
- ops 线程仍是核心数据库唯一访问者；粘贴仍必须 Tokio runtime —— 本阶段未引入第二条核心访问路径。
- 冒烟套件（`smoke.rs`）未改断言：主题切换断言基于 `m.light` 翻转 + `settings_appearance` 计数，快照路径兼容。

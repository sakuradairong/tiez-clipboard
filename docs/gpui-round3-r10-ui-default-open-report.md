# GPUI r10 表情收藏、默认打开与外部点击隐藏

基于 `sakuradairong/gpui-round3-fts5-cache` 的 r9 `2a7c808`，生产代码截至 `d842d67`。改动前用 `git ls-tree` 和 `git show` 读取 WebView2 基准 `644f19cd`。下文旧版路径均指该提交，GPUI 和 Core 分别位于 `crates/tiez-gpui/src/`、`crates/tiez-core/src/`。结论限源码、离线编译和打包，尚未完成桌面交互或像素验收。

## r11 复审勘误

表格记录 r10 当时的设计与构建。复审发现以下边界，现以 [r11 修订报告](gpui-round3-r11-rework-report.md) 为准。

- r10 对未知来源、负 ID 的保留前缀、独立复制与收藏的附件身份检查不完整。普通文件当时只拦截部分高风险后缀。旧邮件链接可能落入文本分支，临时副本清理只核对目录和文件名。
- r10 保存正文后会发出同步请求，HTTP 仍可能按原时间漏传。WebDAV 按内容键合并，不保证跨设备原地替换。
- r10 目录补扫可吸收未导入的普通文件，移除也没有核对实际内容哈希。收藏增删没有完整的失败补偿，部分离页路径未释放预览。同步可能在编码后才拒绝超限集合或跳过接收写入失败。
- r10 在外部按下时会清空正文编辑态，可能丢失未保存的内容或遗漏保存结果。图标位置查询失败和明确未命中均可能触发 350 ms 抑制，独立的后续点击也可能受影响。安装、投递与卸载异常未全部反馈。

## 表情收藏

原版依据为 `src/features/app/components/AppHeader.tsx`、`src/features/app/components/AppMainContent.tsx`、`src/features/emoji/components/EmojiPanel.tsx`、`src/styles/components/emoji.css`、`src/styles/base.css`、`src/styles/themes/mica.css`、`src-tauri/src/app/commands/file_cmd.rs`。本次主要修改 GPUI 的 `ui.rs`、`model.rs`、`extensions/emoji_view.rs`、`extensions/emoji.rs`、`extensions/mod.rs`、`thumbnails.rs` 及 Core 的 `services/local_image_resource.rs`。

| 项目 | WebView2 基准 | GPUI r10 |
| --- | --- | --- |
| 导航 | 表情包页面有返回、标题拖动、钉住、传输启用时的聊天、关闭 | 在主面板标题栏复用这些操作。聊天返回原表情页，关闭收起面板。保留原生圆角、实色底层和四周 4 px 缩放带 |
| 页签 | Emoji / 收藏，`app.emoji_panel_tab` 记住选择。没有表情搜索、另建分组或单独管理页 | 固定双页签，选中项有底色和边框，两个内容区分别记录滚动位置 |
| 间距 | 上 12、左右 14、下 14，区间 12。页签内距 3、外圆角 12，按钮高 32、圆角 9、字号 12、字重 700 | 沿用这些逻辑像素和字重，按视口宽度扣除边框、缩放带和 4 px 滚动条 |
| Unicode | 分组间距 16，标题 11 / 800、下距 8。自动填充，格宽至少 36、高 36、间距 6、圆角 8，字号 18 | 读取 `assets/emoji-data.json` 的 10 组。默认宽 362 时按公式排 7 列，悬停显示提示、强调边框，字号变 21，按下变 16，近似原版 1.15 / 0.9 缩放 |
| 收藏网格 | 自动填充，格宽至少 78，间距 10，方卡圆角 12、内距 6、预览圆角 8，图片等比完整显示 | 按行虚拟化，默认宽 362 时为 3 列。网格两侧留 4 px 给删除角标，原版内距 2。列数随窗口变化，数值为静态推算 |
| 管理 | 悬停或右键显示右上删除按钮，直径 20，外移 4，悬停红色 `#ff4757`。尾格虚线加号 22 | 删除和粘贴分开处理，点击空白取消常显。加号支持系统多选，接受文件拖入，历史图片菜单新增“收藏为表情” |
| 空态与拖入 | “点击添加或直接拖拽图片到这里”“可直接拖拽表情添加”“拖拽添加表情” | 沿用三处提示，拖入时显示强调色遮罩，坏图显示“图片不可用”。提示栏显示缺少目标、导入失败或收藏结果 |
| 持久化 | `app.emoji_favorites` 中的顺序优先，再合并 `list_emoji_favorites`。有 `save_emoji_favorite`、数据与网址变体和 `remove_emoji_favorite` | 设置优先，磁盘补充，去重追加。受管目录 `emoji_favorites` 仅新建文件，同名时核对字节，移除当时主要依赖目录与扩展名。先返回本地结果，再排队按现有设置同步 |
| 粘贴 | 字符调用 `paste_text_directly`，图片调用 `paste_content_transiently` | 两种入口统一经 `submit_paste` 绑定目标、序列和取消标记，ops 复核，缺目标则报错。保留 r9 焦点交还与临时剪贴板恢复逻辑，不回退到历史窗口句柄 |

Mica 浅色的主文字、次文字和弱文字依次为 `#1a2435`、`#607188`、`#8c97ab`，页签底、选中底、按钮分别使用白色 62%、48%、46%，边线为 `#283854` 的 12% / 20%。深色文字为 `#e8e8e8`、`#a8a8a8`、`#8b8b8b`，对应底色为 `#2d2d2d` 65%、`#242424` 52%、白色 5%，边线为白色 10% / 16%。默认强调色 `#4f7dff` 可被自定义颜色覆盖，其他主题使用现有主题色。

每批最多 32 张，单张最多 8 MiB，接受 PNG、JPEG、GIF、WebP。选择器在选择后校验格式和解码限制。收藏预览由后台读取受管文件，按 160 px 解码，独立缓存最多 192 项、32 MiB、同时两项。读取计入退出等待，隐藏或通过部分入口离页会取消待处理解码并释放缓存。动图保留原文件，缩略图只显示静帧。

**与原版仍有差异**。GPUI Windows 的 `ExternalPaths` 提供文件路径，支持系统拖入的本地文件。WebView2 的 DOM 拖入还可接收纯网址和内嵌数据，本次未接入这两种网页拖入，也没有自动下载远端图片。页签没有复刻网页滑动动画。

## 使用默认程序打开

原版主路径为 `src/features/clipboard/components/ClipboardItem.tsx` → `src/shared/hooks/useClipboardItemRenderer.tsx` → `src/shared/hooks/useClipboardActions.ts` → `src-tauri/src/services/content_handler.rs` 的 `open_content`。另有 `src/features/tag/components/TagManager.tsx`、`src/features/file-transfer/components/FileTransferChatView.tsx`、设置中的云同步和同步链接、`src/shared/components/Announcement.tsx`。本次替换的是历史卡片与其菜单，不把聊天附件或设置链接当作历史 ID。

| 入口或内容 | WebView2 基准 | GPUI r10 |
| --- | --- | --- |
| 主卡 | 12 px ExternalLink 在纯文本按钮之后、置顶和标签之前，提示翻译为“打开”。按钮阻止冒泡，未见打开专用双击或快捷键 | 同位置使用 `assets/ui/external-link.svg`，提示“使用默认程序打开 · Alt+D”。沿用 r9 快捷键，更多和右键菜单首项同名。原版右键用于带格式粘贴，GPUI 保留主卡直贴和单独纯文本粘贴 |
| 正文、标签和预览 | 标签管理中普通文本、代码可单独编辑，打开是另一按钮 | 普通文本与代码可从更多或右键“编辑正文”，上限 256 KiB，显式保存。另有“复制到剪贴板”，不会发粘贴键。保留标签增删改、置顶和排序、图片悬停预览、OCR、收藏与删除确认 |
| 取值 | 正 ID 取数据库，负 ID 取会话，正 ID 在尝试前计次 | 按 ID 取完整快照，检查两份标签，拦截部分敏感、加密和隐私待核对条目，来源与会话检查仍有缺口。正 ID 成功后尝试计次。编辑另核对原快照、版本和当前隐私规则，负 ID 只改会话，正 ID 在事务内更新并发出刷新与同步请求 |
| 网络与邮件 | 支持 HTTP(S)、FTP(S)、mailto，www 补 HTTPS | 仅 HTTP、HTTPS 和 mailto，不区分大小写。解析主机或邮件路径，对输入限制 8192 字节，原文与解码后的禁用字符规则当时有差异 |
| 文件、文件夹、视频 | 多文件仅查首行，存在则交给关联程序 | 只处理首行本地绝对盘符路径，核对外部文件标志、目录可枚举或文件可读，拒绝上级跳转、额外冒号、重解析点、程序脚本及快捷方式等高风险后缀。同步来的文件路径、缺失文件报错，不尝试下一项 |
| 图片 | 已有文件直接打开，内嵌图片保留 GIF、动画 WebP，其他转 PNG | 本地图片检查扩展名与可读性。同步图片只接受可确认的受管附件。内嵌图片校验 MIME、实际格式及有界解码，保留 PNG、JPEG、GIF、WebP、BMP 原字节 |
| 文本、代码、富文本 | 文本和代码写 TXT。富文本有 HTML 时写 HTML，否则写 TXT | 文本和代码固定 TXT。HTML 去除私有格式标记，仅重建基础排版标签，不带原属性，加入禁止加载外部资源和表单提交的 CSP。无可用 HTML 时用 TXT |
| 关联与后续 | 可配置分类型应用，默认调用 Windows 关联。部分临时文件监视一小时并尝试写回历史。打开动作没有主动收起，另有失焦处理 | 只用系统默认关联，不监视外部修改，不回写历史或剪贴板。无焦点呼出不因打开命令主动收起。原已激活时成功后延迟 200 ms 复核，前台确实切到外部并满足收起条件才隐藏。钉住保持显示 |

- 删除只读详情面板、专用加载状态、全尺寸解码、详情粘贴分支和旧图标，更新帮助。删除确认与正文编辑使用独立的 `EntrySnapshot`，保留紧凑预览窗口。
- `model.rs` 核对列表目标与面板代次，`ops.rs` 在后台调用 Core 的 `default_open.rs`。读完即释放会话、数据库和数据目录互斥锁。GPUI 的 `win32.rs` 在该线程配对初始化和释放 COM，调用 `ShellExecuteW`，动词为 `open`，参数和工作目录为空，不拼接命令行。失败经 `AppError::Display` 送到中文错误栏。
- 临时文件位于系统临时目录的专用子目录 `TieZ-GPUI-Open`。随机 UUID v4 文件名、固定扩展名白名单、受管目录与文件句柄检查、独占新建。每份最多 16 MiB，每次创建前清理过期 24 小时或超量的自有命名副本，保留上限 32 份。写入或启动失败时尝试移除。文件可能留到下次创建，外部编辑需另存。系统按路径调起关联程序，文件校验与关联程序实际读取之间仍有时间差。

## 点击外部自动隐藏

原版 `src-tauri/src/app/hooks/mod.rs` 在左右键按下时检查窗口矩形及 5 px 容差，`src-tauri/src/app/setup.rs` 另有延迟失焦复核，`src-tauri/src/app/window_manager.rs` 处理无焦点显示。r9 的 `model.rs` 只在曾经激活、之后失活且没有粘贴时自动隐藏。热键呼出保留 `WS_EX_NOACTIVATE`、`SWP_NOACTIVATE` 与 `WM_MOUSEACTIVATE` 返回的 `MA_NOACTIVATE`，因此可能根本没有失焦通知。搜索框激活后也只有前台切换信号，不能覆盖每一次外部按下。`host.rs` 仅同步 Core 发起的隐藏。以上解释了静态路径缺口，未采集用户桌面事件。

1. `main.rs` 和 `win32.rs` 复用现有热键消息线程。`win32/outside.rs` 在可见、未钉住时安装 `WH_MOUSE_LL`。回调只投递左、右、中键按下的有符号屏幕坐标与代次，并继续 `CallNextHookEx`。不查数据库、不争用 UI 锁、不吞点击。
2. 面板线程按代次过滤过期消息。窗口内部、原生拖动、八向缩放、鼠标捕获、置顶排序、活动拖拽、禁用窗口、设置页、文件选择器以及同进程窗口或本应用拥有的窗口均跳过。普通外部按下清除编辑目标后经 `hide_panel` 收起，清理编辑、菜单、预览和可见状态，取消未完成的直贴，不强制把焦点还给旧窗口。仅键盘切换前台没有作为外部点击处理。
3. `desktop/native.rs` 和 `desktop/mod.rs` 用 `Shell_NotifyIconGetRect` 排除本图标，左键抬起统一切换显隐。任务栏或溢出区域按下引起的隐藏会抑制随后 350 ms 内的切换，当时未区分查询失败和明确未命中，也未配对按键。托盘设置入口会先显示隐藏面板。
4. 隐藏、Core 通知隐藏、钉住、退出时撤销监听并更新代次。消息循环退出时再次由析构释放钩子，无新常驻线程。安装失败显示提示。托盘与热键同时不可用时保留原有防失联保护。退出仍沿用扩展计数、Core 排队屏障、尝试编号和共享 8 秒期限。

## 离线编译和产物

Windows x64，Rust 1.100.1，设置 `CARGO_NET_OFFLINE=true`。两次均使用 `cargo +1.100.1 build --locked --offline --release --target x86_64-pc-windows-msvc --manifest-path crates/tiez-gpui/Cargo.toml --bin tiez-gpui`。

| 模式 | 附加参数 | 最终编译结果 |
| --- | --- | --- |
| portable | `--features tiez-core/portable` | 退出码 0，零错误、零警告，31.59 秒 |
| 默认 | 无 | 退出码 0，零错误、零警告，32.50 秒 |

`scripts/build-windows.ps1` 使用 `-Package`、`-MakeNsis` 指定本机 NSIS 3.11，`-ArtifactSuffix performance-round3-r10`。打包脚本再次离线编译默认版并成功退出。独立 EXE 和安装包均使用默认版，portable 仅编译。产物由 Git 忽略。

| 仓库相对路径 | 字节数 |
| --- | ---: |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r10-windows-x64-setup.exe` | 11,284,441 |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r10-windows-x64.exe` | 46,165,504 |
| `artifacts/windows/DEPENDENCY-LICENSES-performance-round3-r10.txt` | 4,525,859 |

## 本地提交

| 提交 | 标题 |
| --- | --- |
| `a639b97` | fix(gpui): dismiss passive and active panels on outside clicks |
| `0d15c97` | feat(core): validate default open targets and bound temporary exports |
| `bf3b365` | feat(gpui): replace detail viewer with system default open |
| `929fd6b` | feat(gpui): restore grouped emoji and managed favorite image grids |
| `d1c2554` | fix(gpui): guard protected exports and defer open dismissal until blur |
| `ba723e4` | fix(gpui): scope tray debounce to taskbar clicks and show settings on request |
| `6ea7685` | feat(gpui): separate explicit copy and revision-checked text editing from open |
| `d842d67` | fix(gpui): respect owned windows on launch and show local favorite changes before sync |
| 本报告提交 | docs(gpui): record r10 UI alignment and offline artifacts |

## 待实机验收

以下项目均未执行。没有启动应用或安装器，没有执行测试、烟测或 SHA 校验，没有读取生产库或真实剪贴板，没有修改来源分支或推送。

1. 无焦点热键呼出后直接点击外部，及点击搜索框再用左、右、中键点外部。观察点击是否到达目标、面板是否只收起一次。再核对钉住、输入法、设置、预览、文件选择器和托盘溢出区域。
2. 在不同 DPI 和多屏环境核对拖动、八向缩放、圆角、最小宽度、底部滚动、最右列和删除按钮。分别检查明暗主题、页签记忆、文件拖放、多选、重复导入、图片收藏及删除。
3. 在隔离数据环境核对字符直输与图片临时粘贴，覆盖缺目标、切窗、编辑后交还、快速收起再唤出、钉住连贴和退出时有读取任务的情形。
4. 用合成样本核对默认打开的各内容类型、无效路径、不支持的链接和系统未配置关联时的提示。分别核对复制、正文保存冲突、标签、置顶、预览和删除，确认仅主动复制或粘贴时改变剪贴板。
5. 由获准的桌面验收环节核对安装、启动、退出及回退。当前包未签名，未改变发布策略。

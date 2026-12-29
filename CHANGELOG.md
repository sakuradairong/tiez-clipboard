# Changelog

All notable changes to this fork will be documented in this file.

The format is inspired by [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Fixed

- 设置界面不再接收已保存的连接密钥或同步删除回执。无法确认剪贴板所有者时保留未知来源，清洗改写正文后丢弃旧富文本。附件删除、备份恢复和文件传输增加文件身份复核。
- 修复局域网传输请求头解析和端口切换失败可能中断原监听的问题。上传使用限额分片和独占暂存，下载绑定确认时的文件。
- WebDAV 同步删除按内容类型、哈希版本、内容哈希和删除时间登记本机回执，同一删除再次到达时不再选中同内容的另一条记录。本地与同步删除都只清理受管图片记录的附件，文件列表、富文本回退路径和仍被引用的文件不删除。同步删除在禁止并发写入的同一句柄内核对受管目录、文件名、文件身份、图片格式和内容哈希后才移除文件，无法核对时保留文件并提示。
- WebDAV 设备头重建阶段未通过校验的设备与本轮拉取使用同一份拦截名单。覆盖已有的本机历史快照前核对设备标识和条目类型，不符时保留远端文档和本机操作日志并提示。
- WebDAV 清理日志前逐条核对版本和内容。历史快照拒绝设备不符和夹带表情的内容。删除或附件读取失败时暂停该设备的批次确认，其他设备可继续同步。
- 表情收藏仅使用后台核对后的列表，刷新普通设置时不再重复显示同一受管文件的路径别名。
- 同步来源的非富文本记录若带有非空 HTML，将拒绝导出。只有富文本条目会发布 HTML 剪贴板格式。
- 编辑后再置顶、重排、移顶或修改标签时，历史条目的同步版本继续递增。WebDAV 会核对每条日志的设备与序号。
- WebDAV 表情收藏有独立的设备快照，历史清理保留表情日志。表情超限时其他可用历史和设置仍可同步。
- 移除收藏会核对其他引用的文件身份。默认打开拒绝路径分量末尾的空格和句点，清理临时副本时跳过被替换的文件。收窄输入法判断，减少外部点击误判。

- 仅允许来源和内容可核对的条目默认打开、独立复制、收藏或上传。普通文件按安全扩展名白名单打开，旧邮件链接也会校验。临时副本清理时核对文件身份。
- 正文编辑按变更版本参与 HTTP 增量同步。WebDAV 按内容合并，其他设备可能保留旧版本。收起面板后，本次会话内可以继续编辑未保存的草稿。
- 表情入口遵循设置开关。收藏只读取已登记记录，导入或移除失败时尝试回滚。表情同步提前核算 24 MiB 编码上限，写入失败会提示重试。
- 外部点击避开输入法合成和候选窗口。托盘只对图标位置不明的同一次左键点击做配对处理。

- 未钉住的主面板在点击外部时收起，无焦点呼出和搜索输入均适用。托盘左键切换显隐。
- 卡片、更多菜单和 Alt+D 改为使用系统默认程序打开。文本与富文本以受限临时副本打开，外部修改不会写回历史。
- 更多菜单和右键菜单可单独复制条目，也可编辑普通文本与代码。保存时复核原条目和隐私设置。
- 表情包恢复 Emoji 与收藏双页签、分组网格和图片预览。可多选或拖入本地图片，也可从图片条目收藏，悬停或右键显示删除按钮。

- 复制来源无法确认时不再归给旧应用。若有适用于该内容类型的应用忽略规则，来源不明的条目不写入历史。
- 恢复向系统资源管理器的普通文件夹窗口粘贴，桌面、任务栏、托盘和其他壳界面仍会被拒绝。
- 表情字符和收藏图片在点击时绑定目标，与主面板共用焦点交还、换框中止和取消保护。编辑前没有可用目标时取消粘贴，钉住面板不会切回更早的应用。
- Windows 临时粘贴会先完整保存可恢复的剪贴板格式。文本超过 4 MiB、读取失败或格式不支持时取消，临时格式写入失败时会在解锁前尽力恢复原内容。期间另有复制时保留新内容。
- 修复正文中的版本字样可能引发无限递归的问题。HTML 头、正文与片段独立解析，保留有效范围外带坏尾字节的剪贴板片段。
- Windows 剪贴板优先保留有对齐终止符且能严格解码的 UTF-16LE 文本。只在缺少宽终止符时尝试有限纠错，富文本与 ANSI 旁证不会改变有效宽文本的编码。
- GPUI 被动面板在点击条目时选择当前外部前台应用。钉住后可以连续粘贴，显式编辑结束后会尝试交回焦点。系统壳窗口、身份不明的窗口不接收直贴。提交后若切窗、明确换到另一个原生编辑框或取消，停止后续粘贴。网页和 Electron 内部焦点仍按窗口判断。

### Added

- GPUI 宿主接入 macOS：无焦点浮窗、状态栏、全局热键、单实例唤醒、LaunchAgents 自启、NSPasteboard 读写、辅助功能粘贴和 Vision OCR。新增 `scripts/build-macos.sh` 生成本地未签名 `.app` / `.dmg`。本轮只做了编译和打包，没有启动应用，真机桌面交互仍待验收。
- 新增可配置热键与按键录入、数字快贴、钉住贴边收起、来源图标、声音、敏感遮罩、界面语言，以及逐条编辑和本地预览应用策略、隐私与正则清洗规则。
- 新增本地公开历史、偏好和主题 JSON 交换，下次普通启动的数据目录选择，文件定位与系统应用选择器，局域网会话和加密 WebDAV 文本接力。
- 新增 MQTT 验证码订阅和限时一次性输入，AI 翻译、润色、总结和回复等手动操作。AI 发送前核对来源、保护状态和当前配置，结果可复制或粘贴。
- Windows 11 主面板可选云母或亚克力。默认使用实色，合成条件不满足时回退。富文本预览支持有限的标题、列表和表格。
- GPUI 主面板增加云同步、局域网文件传输、表情和图片识别入口。四项功能走独立扩展模块，经现有操作线程复用 `tiez-core`；原 React 前端、Tauri 和根工具链保持不变。详见[扩展交接说明](docs/stage3c-gpui-extensions-handoff.md)。本阶段只做了编译检查，没有运行程序。
- GPUI 云同步补上与原版相同形状的 WebDAV 操作日志、附件、完整设备快照、设置快照，以及显式 HTTP 同步。远程 JSON 解析失败、缺字段或带有不认识的字段时不覆盖。没有和旧客户端实测互通。
- GPUI 局域网传输补上 WebSocket 身份广播、分片追加、路径拖放和 5 分钟空闲关闭。接力密钥只进系统密钥库，启动时不读取。没有和旧客户端实测互通。
- GPUI 普通退出与更新重启接入扩展排空：先停止接收新任务，在独立线程等扩展收尾，再等待 Core 写入屏障；两段共用 8 秒。超时恢复接收和界面，不取消在途调用，旧退出回复不能结束新一轮退出。仅编译检查，未运行验证；见[阶段 3 集成交接](docs/stage3-integration-report.md)。

### Changed

- GPUI 版本检查可配置来源与启动检查。下载、取消、签名和安装交接绑定当前请求及退出排空，两个发布确认仍关闭。详细差异及未做的运行验收见[本轮报告](docs/gpui-stage-next-feature-parity-fts5-report.md)。
- 本机历史超过容量上限时，只淘汰本机超限记录。用户主动删除仍按原有规则同步。

- 旧云同步图片路径无法用于预览、粘贴、识别或附件清理。新同步图片保存为托管附件并遵循历史留存规则。
- WebDAV 同时按条数和附件字节数分批。超出接收上限的快照会保留远端原快照和操作日志。

- 详情图片按打开时的文件快照读取。详情和菜单打开时暂停底层条目快捷键，删除确认会展示条目标识及摘要，并复核记录版本。
- 自动采集只解析剪贴板和本地有界格式，保留富文本中的网络引用。云同步将收到的文件路径作为文字元数据，发送前复核历史保护状态。

- 详情和更多菜单动作绑定打开时的条目。标签编辑遇到关联记录或保护状态变化时会提示刷新。
- 粘贴后只报告按键已发送。启用原删除选项时会提示确认后手动删除，历史与附件继续保留。
- 云同步只发送通过本地保护校验的历史和明确允许的偏好。旧版可能被同步的敏感对齐标记会忽略并重新对齐。
- Windows 采集在转换前限制文本、文件和图片尺寸。隐私检查未完成的会话条目无法通过置顶或标签转存。
- 恢复日志只在实际数据库及附件布局验证通过后消费。托管图片清理和缩略图读取进一步核对来源文件。

- GPUI 仅允许对已匹配当前搜索和筛选条件的结果使用键盘粘贴。尾页加载期间仍可使用已确认的行。
- Windows 采集在复制前限制文件列表、位图和命名格式的大小，关闭文件捕获时跳过文件列表读取。
- 标签修改、OCR 清理与正文保护同事务提交。历史读取不再把密文改写到磁盘，清空和留存会保留标签状态不明的记录。
- 恢复备份时记录安装和回滚阶段。无法确认数据状态时暂停启动并保留恢复材料。附件与缩略图清理仅处理能够验证的托管文件。
- 剪贴板多格式一次写入。占用、内容变化、目标变更和部分写入分别提示。粘贴后自动删除会再次校验原条目。
- 采集队列限制总字节数，并按捕获时的策略处理。开启隐私保护时，超出检查范围的文本和 HTML 只保留在当次会话。
- 搜索按时间合并公开与受保护的匹配结果，索引回填会为采集和搜索让出连接。缩略图读写的大部分文件操作移到数据库锁外。
- 会话条目先完成持久化置顶，再替换原会话记录。退出超时后等 Core 恢复确认，再重开采集。
- 面板在输入法组合期间让出候选键。预览跟随目标屏幕 DPI，缩放结束后记住尺寸。托盘与热键都不可用时面板保持可达。

- GPUI 默认版与便携版在独立的本地 SQLite 文件中缓存公开历史的 FTS5 候选，正常退出并通过核对后可续用。短词、受保护条目和缓存不可用时沿用原有匹配规则。主库表结构、备份及同步格式保持不变。
- GPUI 为公开、已入库的本地图片保存有容量上限的卡片缩略图，离开可见范围时停止过期的预览任务。
- 连续入库使用 SQLite 默认自动 WAL checkpoint，保留 NORMAL 同步等级、逐条提交和退出排空。
- GPUI 粘贴校验唤出时的输入控件和剪贴板序列，搜索后只尝试恢复原窗口。Windows 已读到的剪贴板快照按顺序入库并参加退出排空。历史搜索缩小候选集，稳定分页使用当前页末条继续查询。详见 [第二轮性能报告](docs/gpui-performance-round2-report.md)。

- GPUI 以不激活方式显示普通和钉住面板。点击条目向唤出前的有效外部窗口直贴。点击搜索框或编辑控件后可以使用 IME 和面板快捷键，焦点校验失败时暂停粘贴并提示重新唤出。
- GPUI 长历史滚动追加当前页，保留已测量的列表行与选中位置。大图片在后台生成按显示像素尺寸适配的预览并限制缓存容量。禁用的同步和传输服务停止周期唤醒，OCR 与历史读取分开调度。剪贴板入库减少正文、HTML 和会话合并的重复复制，短时间连续复制的会话条目使用独立 ID。

- GPUI 浮窗补齐原生缩放样式与优先于滚动内容的四边/四角命中及光标，共用外圈为列表、滚动条和同壳设置保留空间；普通模式交给 Windows 缩放，置顶不激活模式使用带最小尺寸约束的被动缩放，处理跨屏负坐标和 DPI。尚待实机验收，构建依据及区分后的安装包见[第三轮窗口补修报告](docs/ui-refinement/window-frame-fix-round3.md)。

- GPUI 窗口增加随明暗主题变化的完整背景底层，覆盖圆角裁切外的白色清屏；保留圆角并显式关闭 DWM 外边框，旧版 Windows 回退到随尺寸和 DPI 更新的圆角区域。仅静态核对及构建，未运行验收。

- GPUI 第三轮按原版 362×752 面板恢复六个顶部细线图标、分类顺序与亮蓝选中、置顶箭头/徽章和卡片常用操作，移除来源文字及常驻提示栏；保留分高虚拟列表、等比图和置顶拖排。全局标签管理、单条/标签删除确认、Core 备份恢复及不清历史/凭据的本机偏好重置接入操作队列；设置十类按原图排列，未迁移功能显示明确说明。修复按钮 Enter 被全局粘贴抢先处理、空白拖动与滚轮命中冲突，以及呼出窗口的目标屏幕 DPI 换算。仅静态复核、release 编译、NSIS 打包及虚构离线预览，见[第三轮差异报告](docs/ui-refinement/report-round3.md)。

- GPUI 第二轮恢复原版列表密度：分高虚拟列表默认单行文本 67、图片行 145、等比预览高 100 逻辑像素，按字号、多行与标签增加高度；以条目 ID 保留滚动、选中与焦点，新增置顶六点拖排及边缘滚动，保留快捷键和操作队列。
- 修复输入框拦截外层点击时搜索/设置输入无法显式激活的静态问题；被动标题拖动补充松键、取消与客户区外移动收尾，搜索清除显式刷新筛选。仅静态核对、正常 release 编译与本地打包，实际焦点、DPI 和拖排仍待运行验收；见[第二轮报告](docs/ui-refinement/report.md)。

- GPUI 界面改为紧凑标题栏、独行搜索、横滚分类、可收起的置顶计数与满宽卡片，操作固定在卡片上排并提供中文更多菜单；底栏不再显示完整数据路径，保留键盘操作与不激活粘贴。变更、静态示意与运行边界见[界面改版报告](docs/ui-refinement/report.md)。
- 设置改为同一窗口内的分类卡片和子页，保留现有设置、扩展与桌面入口，显示真实版本与快捷键；未实现的旧版功能不放空入口。统一字体和主题对比度，改善窄窗输入、空态和图片比例。
- 安装器使用中文旧宿主拦截说明，提示从隐藏托盘图标退出、等待保存后重试；保留互斥、失败停止和数据保护。此轮仅静态核对、普通 release 编译和本地 NSIS 打包，未做运行验收。
- GPUI 主面板和子页标题留出原生拖动区域；置顶窗口的拖动及点击保留不激活行为，避免 GPUI 默认鼠标激活抢走粘贴目标焦点。仅静态核对及编译，跨屏 DPI 和实际交互尚待运行验收。

- 阶段4后续核对 14 项 Windows 构建依赖，纳入同版本 rust-i18n 根许可、可适用标准条款、原始作者/源码版权声明及机器可读来源目录；AccessKit 的 Chromium 许可、SeaHash/Taffy 专属声明与未取得的原始 NOTICE 证据继续列为发布缺项。新增按用户 SID 的跨会话 GPUI/安装器互斥和只读 WTS 启动准入；观察到本用户另一会话或核对不可靠时不打开数据，不终止进程、不提权，未来旧宿主竞态和跨用户共享仍受限制。仅静态核对、正常编译和本地打包，见[补充报告](docs/stage4-license-session-followup.md)。
- 阶段4将 Windows x64 应用切换为独立 GPUI：移除旧 React/Tauri/WebView2 专用源码和 Node/Vite 构建链，迁移共享图标、表情及继承公钥，保留 GPL 授权与核心数据/备份格式。新增纯编译/NSIS 打包脚本、独立当前用户产品和保留数据的卸载路径；旧安装保留用于回退。普通安装不自动运行应用，更新下载/安装及发布继续关闭。版本改为 GPUI 0.4.0；仅编译和本地打包，未运行验收，详见[阶段4报告](docs/stage4-gpui-packaging-report.md)。
- GPUI 启动增加已知旧 Tauri IPC/mutex 兼容互斥及按数据目录持有的 Windows 文件锁；安装器等待更新父进程退出并保留 `--data-dir`，拒绝运行中的宿主，不强杀进程或调用旧卸载钩子。跨会话旧宿主和历史变种不在该兼容锁保证范围内，发布前仍需独立验收。
- 在独立 GPUI 集成分支合并 Windows 桌面集成与设置中心：统一托盘设置入口，补齐保存失败回流、系统主题及预览背景刷新，并在退出等待期间关闭辅助窗口的设置写入入口。本轮仅做编译检查，未验证运行交互；见[阶段 3 集成交接](docs/stage3-integration-report.md)。
- GPUI Windows 面板增加独立的桌面集成模块：托盘菜单、重复启动唤起、开机启动开关、静默启动、系统通知及有界写入收尾；原前端、Tauri 和根工具链保持不变。更新服务默认关闭，补充 Minisign 校验的 GPUI 专属清单、受限下载、安装重启确认与安装器交接代码，公钥归属和 GPUI 安装器契约未确认时禁止下载安装并保留手动提示；Core 增加采集/对齐/加密队列收尾接口。本轮仅做编译检查，未验证桌面或更新运行行为。接口与阶段 4 依赖见 [阶段 3A 交接报告](docs/stage3a-desktop-report.md)。
- 将剪贴板管线、SQLite 存储、设置、备份及原生粘贴抽到独立的 `crates/tiez-core`。Tauri 通过适配层继续使用原有命令和事件。贡献者需分别检查两个 Cargo 项目，详见[核心接入说明](docs/stage1-core-handoff.md)。本阶段仅验证 Windows。

## [0.3.13] - 2026-10-03

### Added

- 新增适合快捷剪贴板浮窗的「极简」主题，支持明暗和紧凑列表；外观设置增加强调色、圆角实时预览和本地个人预设，保存或应用预设时原子更新外观设置，不改变现有默认主题与复制粘贴行为。
- 全面打磨「极简」主题与主窗口视觉层级：重构深浅色调板（现代深色 Slate 调板与纯净浅色调板）、升级多阶阴影体系（`--shadow-xs` 至 `--shadow-lg`）、移除复古虚线分隔并替换为微光边框；优化条目选中态为左侧平滑内嵌色条，消除选中与悬停带来的列表跳动。
- 美化主窗口顶栏、搜索栏与分类筛选区：统一定制 26×26px 圆角操作按钮、规范搜索框内边距与一键清除（X）交互；新增「全部」分类胶囊并优化横向滚动条流式滚动，精细化紧凑模式内边距防止时间徽章与两行文本重叠。
- 重构外观自定义与个人预设面板：内置 6 种精选现代强调色圆点与 4 档圆角快捷药丸按钮；新增实时交互预览卡片与预设管理卡片，让主题与自定义效果一目了然。
- 完善浏览器预览运行时的环境守卫（`isTauriRuntime`），保证独立 Vite 预览时数据正常渲染且不阻塞 Vitest 单元测试运行。

### Fixed

- GPUI 直贴按关闭后的系统剪贴板序列校验，避免把本次写入误判成外部覆盖。操作失败时显示可读的中文说明。
- GPUI 呼出时同步 Windows 客户区与 GPUI 视口，修复面板右侧内容被切掉、底部露出白条的问题。跨屏 DPI 变化时同步逻辑尺寸。

- 优化重新打开窗口和返回主界面的过渡：搜索栏恢复时直接采用最终高度，滚动位置在界面绘制前统一复位；页面使用单层短淡入，移除设置页重复滑入，并尊重系统减少动态效果偏好。Windows 托盘左键仅在松开时打开窗口，避免一次点击重复触发复位。
- 修复中文输入法快捷键冲突：外观预设名称输入框（Enter）和主窗口搜索框（Escape）增加输入法组合状态保护（检查 `isComposing`、`nativeEvent.isComposing` 及 `keyCode === 229`），防止候选确认或取消时意外保存预设并清空输入框或清空查询；并在保存期间防止重复提交。
- 修复外观保存期间草稿被覆盖的问题：为外观调色板、快捷圆角、跟随主题重置按钮和预设操作统一切换保存期间（`busy`）禁用逻辑，保持颜色输入框、滑块与按钮行为一致，避免异步保存完成时旧状态覆盖正在调整的草稿。
- 恢复条目操作按钮的主题与自定义圆角：移除条目操作按钮固定的 `4px` 圆角，恢复使用 `--button-radius` token 与主题按钮 token（`--bg-button`、`--button-border`、`--button-shadow`），确保自定义 `0px`、`6px`、`24px` 圆角均能对操作按钮生效；极简专属透明效果收敛至 `minimal.css`，统一普通列表与紧凑模式的表现。
- 修复极简主题下已激活图标按钮（如窗口置顶、条目置顶）在悬停时背景变成浅灰底导致白色图标不可见的问题：在共享 `buttons.css` 与 `minimal.css` 中为 `.btn-icon.active:hover` 明确保留强调色悬停背景（`--accent-hover`）与对比色图标（`--button-active-filled-color`），确保深浅色模式下悬停均具备清晰对比度。
- 主窗口、高级设置与紧凑预览同步自定义主题参数、背景及透明度；修复樱花主题未使用自定义背景、纸质主题暗色选中状态对比不足，以及标题栏按钮和紧凑置顶标识绕过主题变量的问题。样式与设置实现影响所有平台，构建与行为验证以 Windows 为准。
- 修复动态 WebP 被转成静态 PNG 的问题：采集时按真实字节签名保留动画 WebP（含被标成 `.jpg`/`.png` 的缓存文件），粘贴时不再附带 PNG 剪贴板格式，并写入 `image/webp` 与 `.webp` 文件剪贴板，避免目标应用优先取第一帧。静态 WebP 仍走原来的 PNG 兼容路径。
- Windows 默认 URL 打开改用经过协议校验的原生处理程序，避免查询参数被命令解释器执行或截断。
- 备份恢复拒绝 Windows 根路径、盘符路径、备用数据流、设备名及重复路径，避免文件逃出恢复暂存目录。
- 富文本本地图片仅从受控目录读取，并检查实际图片格式、体积与解码限制；云同步仅读取管理附件和收藏表情。自动拷贝的接收图片保存管理副本，保留原下载文件和动画字节。
- 敏感标签统一按大小写不敏感规则判断；紧凑悬停预览遵守遮罩和揭示状态，隐私变化时取消并清除旧预览。
- 全局标签重命名在事务内执行加解密和 OCR 清理；OCR 完成后重查当前条目与敏感状态，加解密队列丢弃已过期任务。
- Windows 粘贴检查输入发送和目标窗口恢复结果，失败时保留历史与顺序粘贴队列，并清理临时输入状态。
- 历史首屏保留全部有界会话记录，数据库分页仅计算持久记录；输入法候选确认不再触发历史粘贴。
- Windows 文件剪贴板纳入采集哈希，避免连续复制不同文件列表被误判为重复；MQTT 长时间重连退避保持上限且不会溢出。
- Windows 卸载保留安装目录中的便携数据和其他用户文件；系统剪贴板设置仅在存在原值备份且当前值仍匹配 TieZ 写入值时恢复。

### Changed

- 忽略 WinUI 实验下载的依赖包、Rust 构建目录和生成代码，以及本地 `.mimosa/` 会话产物，避免误提交大文件阻塞 GitHub 推送。
- 更新应用图标为方案 A「Z-折角」v2（蓝渐变 + 白几何 Z）：Windows 安装器/磁贴、主窗口与文档用图同步替换；托盘改为透明底单色 Z，并按系统任务栏浅/深主题切换墨蓝 / 白色 glyph（含高分屏 `@2x` 墨蓝资源）。未覆盖未随包提供的 `ios/`、`android/` 移动端图标树。
- GitNexus 索引排除本地实验和诊断目录，避免生成或第三方源码阻塞项目调用图更新。
- 本轮备份、图片资源、标签和前端修复采用共用实现，会影响其他平台；构建与行为验证仍以 Windows 为准。

## [0.3.12] - 2026-09-17

### Fixed

- 修复 QQ 通过文件剪贴板提供 `.jpg` 后缀、实际为多帧 GIF 的缓存图片时变成静态 PNG 的问题：在 Windows 文件采集入口优先检查真实文件签名，无论“捕获文件”是否开启，都按 GIF 原始字节保存；非 GIF 和多文件复制保持原有行为。
- 修复 Windows 上 GIF 复制进历史后粘贴仍变成 PNG 的问题：粘贴 GIF 时不再附带 PNG 剪贴板格式（避免目标应用优先取静态 PNG）；从 CF_HTML 恢复的动画 GIF 改为按图片条目保存；关闭“捕获文件”时仍会从 CF_HDROP 保留单个 GIF。
- 修复 GIF 采集判定引入的回归：保留包含正文或多张图片的富文本，避免在 Office/WPS 分支提前读取位图，并复用本次采集已恢复的 GIF，防止重复下载失败后降级为静态图片。

## [0.3.11] - 2026-09-16

### Fixed

- 修复 Windows 从浏览器复制动态图片时 GIF 不显示、伪装为 `.jpg`/`image/jpeg` 的 GIF 被降级为静态图的问题；现在会从 CF_HTML 恢复原始动画，并按实际字节签名持久化附件格式。
- 修复 Windows 上使用自定义/便携数据目录时，已外置保存的图片在重启、切换分类或重新加载历史后因 Tauri 资源协议权限不足而消失的问题；运行时权限仅覆盖 `attachments` 与 `emoji_favorites` 图片目录。
- 修复富文本复制后粘贴会在相邻块元素之间重复插入空行的问题；优先保留来源提供的有效纯文本及其首尾空白，并为 HTML-only 内容按块边界生成纯文本。
- 修复位于用户目录外的自定义背景在重启后消失、必须调整透明度才看似恢复的问题；启动时重新授权已保存图片，保存时限制为受支持的实际图片文件，缺失/不可读时安全回退并反馈，主窗口与高级设置窗口同步更新。
- Startup race where the history list could appear empty after a reboot: the main window can load before Rust setup finishes managing the database state, causing the initial history fetch to fail with no retry. The frontend now retries failed history fetches with backoff, refreshes on the `app-ready` event emitted when backend setup completes, and polls the new `is_app_ready` command as a fallback once retries are exhausted.
- 修复升级后读取错误数据目录、旧历史看似丢失的问题。历史提交 972cb86 将应用标识从 `com.tiez.app` 改为 `com.tiez`，默认数据目录随之从 `%APPDATA%\com.tiez.app` 变为 `%APPDATA%\com.tiez`，旧目录中的历史记录不再被使用。现在启动时会按以下非破坏性规则兼容旧标识目录（`src-tauri/src/migration.rs`、`src-tauri/src/app/setup.rs`）：
  - 显式配置优先：启动先读取当前 `datapath.txt` 重定向（含无效内容）与可执行文件旁的 `data/` 便携目录再执行迁移，优先级保持便携 > 重定向 > 默认；存在任一显式配置时，所有数据迁移整体跳过，**绝不覆盖已有重定向**（重复启动同样安全）。
  - 旧标识目录自身的 `datapath.txt` 按旧版运行时语义解析：重定向有效时实际数据目录是重定向目标（即使 `com.tiez.app` 目录里已没有数据库），无效/为空时回落到旧目录本身；解析出的数据目录没有数据库则视为无数据。
  - 仅旧数据目录有数据库（新目录未初始化）：自动写入 `datapath.txt` 指向旧目录，**原地采用**——不复制、不移动、不删除任何文件，WAL/SHM、附件及数据库内的绝对路径全部保持一致。
  - 两边都有数据库：不按体积或修改时间静默覆盖、合并或删除；弹出“是/否”对话框让用户明确选择（“是”写入重定向采用旧数据，“否”保持当前目录），不选择则双方数据原样保留。
  - v0.2.8 的“贴汁”目录迁移移除了按文件大小替换数据库并递归删除旧目录的逻辑：默认目录不存在时仍整目录重命名；否则同样以原地重定向采用或保留双方数据。旧安装目录清理增加护栏：目录本身或其 `data/` 子目录（便携模式）含 `clipboard.db`、`datapath.txt` 或 `attachments` 时一律跳过；当前数据目录、显式重定向目标、便携目录及其任何祖先目录也不会被当作安装残留删除。**候选与受保护目录在比较前先解析为真实路径**（消除 8.3 短路径、`..`、`\\?\` 扩展前缀、目录联接等 Windows 路径别名），任何一方无法解析、候选为符号链接/联接时即跳过删除（fail closed），不回退到字符串比较；受保护目录**存在性无法判定**（权限不足、元数据错误等，与“明确不存在”严格区分）或运行中程序目录不可得/无法解析时整体放弃目录清理；运行中程序目录的祖先目录同样受保护。
  - **手动恢复指引**：若升级后历史“消失”，旧数据通常仍在 `%APPDATA%\com.tiez.app`。在本机 `%APPDATA%\com.tiez\datapath.txt` 写入旧数据目录绝对路径（单行、无引号）即可切回旧数据；也可在 设置 → 数据目录 中切换（该流程会完整迁移数据库、WAL/SHM、附件并重写库内绝对路径）。升级前请自行备份两个数据目录。

## [0.3.10] - 2026-09-12

### Added

- Collapsible pinned section in the clipboard history: a header with item count toggles the pinned block, the collapsed state persists across restarts (`app.pinned_collapsed`), and keyboard navigation skips hidden pinned items while collapsed.

### Fixed

- Keyboard navigation no longer selects or pastes hidden pinned entries when the pinned section is collapsed and no visible history entries remain.
- Turning off “Show Source App Icon” now hides the source app name in clipboard items and the compact preview header, not just the icon.

## [0.3.9] - 2026-08-18

### Added

- Sound effect preview button in settings so volume can be verified before copying.
- Setting to choose whether number quick paste stays active while the window is edge-docked/hidden.
- Per-item plain text paste action on text and rich-text clipboard entries.

### Changed

- Documented that active development and release validation currently target Windows only.

### Fixed

- Restored audible copy/paste sound effects by fixing the volume scale (`0~1` was incorrectly divided by 100).
- Rich-text paste no longer falls back to the preview image snapshot when HTML content is available.
- Duplicate-content merge no longer clears tags when updating an existing persisted entry.
- Silent startup and `--minimized` autostart now hide the main window instead of leaving it visible.
- Settings hotkey labels no longer force macOS symbols on Windows.
- Global hotkey re-sync no longer fails with `Win+V already registered` when the same shortcut is registered twice during sync.
- Pressing Backspace while recording a shortcut now clears it instead of trying to register `Backspace` as a global hotkey.

## [0.3.8] - 2026-07-27

### Added

- Added explicit desktop clipboard relay shortcuts for sending or fetching one encrypted text item through a separate WebDAV `relay/v1` namespace.
- Added native OS credential-store management for the relay shared key and an authenticated local delivery receipt ledger.

### Security

- Relay requires HTTPS, authenticates message metadata and acknowledgements, and exposes no plaintext content fingerprint or shared key through general settings.

### Fixed

- Restored the Windows-only “Use Win+V Shortcut” setting with persisted state, immediate hotkey switching, and rollback when applying the takeover fails.

## [0.3.7] - 2026-07-26

### Added

- Linux X11 clipboard round-trip integration coverage for text, HTML, images, and file lists
- Native macOS pasteboard revision monitoring and Linux XFixes event monitoring with a resilient polling fallback
- Wayland data-control clipboard support and explicit Linux automatic-paste capability detection
- Cross-platform release preflight builds for NSIS, MSI, DEB, AppImage, macOS app bundles, and DMGs
- Community-maintainer takeover notice in `README.md` and `README.zh-CN.md`
- `CONTRIBUTING.md` for contributor onboarding
- `SECURITY.md` for responsible disclosure guidance
- `.github/pull_request_template.md` for consistent pull requests
- `.github/CODEOWNERS` placeholder for future ownership assignment

### Changed

- Split Windows and non-Windows clipboard capture paths so Linux and macOS no longer depend on Windows API stubs
- Preserve text, rich HTML, image, and file-list clipboard snapshots during transient paste where supported
- Propagate macOS/Linux paste-injection failures before use counts, ordering, or delete-after-paste actions are applied
- Enabled four-platform release documentation and platform-specific local build commands
- Expanded settings, hotkey, appearance, clipboard, database migration, and cloud-sync behavior
- Simplified release workflow to remove a broken portable build/upload path
- Replaced legacy maintainer-facing README support links with fork-maintenance guidance
- Removed outdated issue-template contact links that pointed to legacy upstream infrastructure
- Switched inherited app links and hosted-service defaults to fork-safe configuration and environment variables
- Replaced generic fork placeholders with the maintainer fork URL `sakuradairong/tiez-clipboard`

### Fixed

- Linux automatic paste no longer invokes macOS `osascript`
- Linux and macOS image, file, and rich-text copy operations no longer report success without writing clipboard data
- Linux and macOS direct-text and emoji paste now stages the requested text and safely restores the previous clipboard after a successful paste
- Non-Windows clipboard monitoring no longer exits permanently after a single initialization failure
- Transient paste no longer overwrites a clipboard value changed by the user or target application during restoration

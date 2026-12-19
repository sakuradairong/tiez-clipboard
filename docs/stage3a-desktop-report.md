# 阶段 3A：GPUI 桌面驻留与系统集成交接

日期：2026-12-20（Asia/Hong_Kong）。工作分支：`sakuradairong/stage3a-desktop`。

本轮以 `docs/stage2-gpui-panel-report.md` 和旧版对应实现为依据，只修改独立的 `crates/tiez-gpui` 及交接文档、变更记录。未修改 `crates/tiez-core`、旧前端、Tauri 源码、根工具链或根锁文件；托盘图标在编译时引用旧版现有资源。

## 已实现的代码路径

| 功能 | 入口与行为 |
| --- | --- |
| 托盘 | 沿用左键松开显示主面板、右键菜单的习惯。菜单包含显示、桌面设置、自启、静默启动、通知、检查更新和退出；使用现有单色 Z 图标，按系统任务栏主题切换，响应 Explorer 重启重新注册图标。 |
| 单实例 | 在解析数据目录、打开 Core 和监听剪贴板之前取得 Windows 会话内命名对象；后续启动只设置唤起事件并退出，不打开数据库。隐藏桌面宿主每 100 ms 接收唤起事件，显示已有主面板；可找到已有宿主时转交前台激活权限。 |
| 开机启动 | 桌面设置和托盘菜单可读写 HKCU Run 下独立的 `TieZ GPUI` 项，命令为当前 EXE 加 `--minimized`；显式 `--data-dir` 转为绝对路径后保留。读取系统实际值，并在写入后重读。已存在但不匹配当前命令的同名项视为其他路径所有，不覆盖或删除。 |
| 静默启动 | 读取既有 `app.silent_start`；兼容 `--minimized`、`--autostart`。托盘初始化失败或全局热键注册失败时显示面板；托盘与热键均不可用时阻止面板自行隐藏，保留退出入口。 |
| 关闭与退出 | Alt+F4/窗口关闭请求隐藏面板，GPUI 使用 `QuitMode::Explicit`。明确退出先关闭交互、向 ops 追加 FIFO 退出屏障，收到回复后退出；运行循环返回后删除托盘图标、停止桌面线程、注销热键、停止热键线程并释放单实例句柄。 |
| 通知 | 使用 Windows 托盘气泡通知，通知点击显示主面板；提供通知开关、示例通知入口、粘贴队列完成提示和发现更新提示。内置通知不携带剪贴板正文；隐藏托盘时暂停通知。系统策略仍可抑制气泡显示。 |
| 更新 | 默认关闭，不继承旧 Tauri 更新地址、公钥或前端环境变量。显式配置后，用户可通过托盘或桌面设置检查 HTTPS JSON 元数据；发现较新稳定版本时显示版本与说明，并可打开预配置的 HTTPS 下载页供手动更新。无启动时自动联网。 |

主面板新增“桌面”按钮，打开同一 GPUI 窗口内的独立设置层。设置层打开时拦截底下列表的鼠标与操作快捷键，Esc/关闭按钮返回主面板，保留旧有搜索、筛选和粘贴操作。

## 模块与公共接线

| 文件 | 职责 |
| --- | --- |
| `src/desktop/instance.rs` | 单实例命名事件与互斥量的 RAII 生命周期；仅负责唤起，不传递剪贴板数据或第二次启动参数。 |
| `src/desktop/native.rs` | 独立 Win32 线程、隐藏顶层宿主、托盘、菜单、通知与原生资源释放。WndProc 只入队；右键菜单的嵌套消息循环不会重入可变控制器状态。 |
| `src/desktop/autostart.rs` | 自启项读取、所有权检查、写入/删除与 Windows 命令行参数引用。 |
| `src/desktop/updater.rs` | 默认关闭的更新配置、版本比较、HTTPS 请求、元数据解析；10 秒超时、最多 3 次 HTTPS 重定向、256 KiB 响应上限，稳定版不提示预发布版。 |
| `src/desktop/mod.rs` | UI 状态与控制器、桌面设置视图、设置保存回流、更新结果的 epoch 检查。 |

公共文件只增加以下接线：

- `main.rs`：声明 `desktop`，新增 `UiMsg::Desktop`，在 Core 前取得单实例锁，启动桌面服务、传入面板初始状态并保留资源守卫，设置隐藏启动和显式退出模式。
- `model.rs`：持有 `desktop::State`，转发桌面消息；将设置快照和保存回复交给桌面模块；处理关闭即隐藏、失效时保持面板可见、队列通知和退出屏障回复。
- `ops.rs`：增加 `OpRequest::Shutdown` / `OpReply::ShutdownReady`，依照已有 FIFO 队列完成之前的操作后终止 ops worker；其他 Core 调用继续留在该线程。
- `ui.rs`：增加桌面按钮、独立设置层及设置层打开时的快捷键隔离。
- `win32.rs`：热键服务返回生命周期守卫，退出时投递 `WM_QUIT`、注销热键并 join；注册失败不再永久 park。

## 3B / 3C 集成接口

1. 继续使用既有 `UiMsg` 通道，不另建数据库连接。系统动作可投递 `UiMsg::Desktop(desktop::UiEvent::Show | OpenSettings | Quit | CheckUpdates | SetAutostart(bool))`，由 UI 线程统一调用 `desktop::dispatch`。
2. 3B 若整合统一设置页，可复用 `desktop::render`，或通过 `UiEvent::SavePreference { key, enabled }` 操作下表前三个设置。该入口具备保存中保护；仅在 ops 成功回复后更新原生状态。
3. `OpReply::Settings(map)` 必须继续调用 `model.desktop.apply_settings(&map)`；`SettingSaved` 必须继续调用 `setting_saved`。`SettingsChanged` 无论 `appearance` 是否为真均请求快照，保证 3B 保存桌面设置时同步生效。不得在 `Host::publish` 中读取设置或执行原生系统操作。
4. 3C 可在 UI 事件处理期间调用 `model.desktop.notify(title, body)`；这只向原生线程入队，且服从通知开关。调用方应继续避免发送剪贴板正文、密码、令牌或其他敏感内容。
5. 保留 `Shutdown`/`ShutdownReady` 的队列次序和退出期间屏蔽交互的处理。以后增加的 ops 请求必须在屏障之前完成，不能在收到 `ShutdownReady` 后再向 worker 投递请求。

| 设置键 | 默认与含义 |
| --- | --- |
| `app.silent_start` | 沿用 Core 默认 `true`；下次普通启动时隐藏。 |
| `app.hide_tray_icon` | 沿用 Core 默认 `false`；立即更新托盘。全局热键不可用时，桌面 UI 拒绝新开启隐藏。 |
| `app.desktop_notifications` | 缺省视为 `true`；立即生效，不需新增 Core schema/default。 |
| `app.gpui_updater_enabled` | 只有字面值 `true` 才启用；缺省关闭。维护者在确认发行基础设施归属后通过既有 ops 保存。 |
| `app.gpui_update_endpoint` | 必须显式配置 HTTPS 元数据地址，无继承默认值。 |
| `app.gpui_releases_url` | 必须显式配置 HTTPS 下载页地址，不采信服务端返回的可执行文件 URL。 |

后三项面向发行维护者，当前桌面页不提供地址编辑器。通过既有 `OpRequest::SaveSetting` 保存后，设置事件会触发快照回流；更新源变更/禁用时旧检查结果被 epoch 丢弃，不再展示旧下载入口。元数据最小格式为 `{"version":"0.2.1","notes":"更新说明"}`，HTTP 204 表示无更新。比较基准为 GPUI 自己的 Cargo package version，不能直接指向旧 Tauri 发行源。

## 编译证据与未完成项

本轮只执行 `cargo +1.100.1 check --manifest-path crates/tiez-gpui/Cargo.toml`。首轮发现 Windows 0.62 错误构造 API 差异，改为 `Error::from_thread()` 后编译成功；后续源码边界修订后最后一次检查 exit code 为 0，无编译错误或警告。未执行任何测试、烟测、SHA 校验或 GitNexus；没有启动程序，没有读写真实数据库、剪贴板、自启注册表或更新服务。

以下仍需后续处理，**不能将本轮编译结果视为桌面行为通过**：

- 托盘点击、Explorer 重启恢复、前台激活、关闭即隐藏、单实例竞态、真实登录自启、通知策略和原生资源清理均未运行验证；高 DPI 下图标的视觉效果也未确认。
- 自动下载安装、签名验证与安装后重启尚未实现。当前只提供手动检查和打开下载页；启用自动安装前仍需本 GPUI 发行版的受控更新源、公钥、签名包和安装器接线。
- 当前通知是 `Shell_NotifyIconW` 气泡，不是持久化的 WinRT 通知中心 Toast；隐藏托盘时不通知。
- 单实例范围为同一 Windows 会话的 GPUI 程序，包含显式 `--data-dir` 启动；不会为不同数据目录各开一个实例，也不接收第二次启动传入的其他配置。旧 Tauri 有独立的单实例机制，本模块不会阻止它同时运行；不要让两个宿主同时采集同一真实库。
- 退出屏障只等待 ops 中已排队的 UI 操作。现有 Core 监听器、敏感对齐、加密队列等仍按原有进程生命周期退出，Core 尚无全局 stop/flush 接口；不能宣称所有后台工作都完成了优雅排空。
- 如果原生线程初始化失败，界面会显示失败并保持可访问，但这次运行不具备托盘通知或单实例事件消费能力；需解决显示的初始化错误后重新启动。

交付仅本工作区本地提交；未推送、未开 PR、未合并。

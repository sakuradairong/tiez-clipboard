# 阶段 3A：GPUI 桌面驻留与系统集成交接

日期：2026-12-20（Asia/Hong_Kong）。工作分支：`sakuradairong/stage3a-desktop`。

本轮以 `docs/stage2-gpui-panel-report.md` 和旧版对应实现为依据。首轮桌面集成提交为 `da8e826`；接续工作补充 GPUI 签名更新流程及有界写入收尾，并向 `crates/tiez-core` 增加小范围的生命周期接口。旧前端、Tauri 源码、发布工作流、根工具链和根锁文件保持不变；托盘图标在编译时引用旧版现有资源。

Core 修改是共享实现，可能影响其他宿主和平台；本轮只检查 Windows GPUI 及其 Core 依赖的编译，未独立编译旧 Tauri，也未检查 Linux/macOS。

## 已实现的代码路径

| 功能 | 入口与行为 |
| --- | --- |
| 托盘 | 沿用左键松开显示主面板、右键菜单的习惯。菜单包含显示、桌面设置、自启、静默启动、通知、检查更新和退出；使用现有单色 Z 图标，按系统任务栏主题切换，响应 Explorer 重启重新注册图标。 |
| 单实例 | 在解析数据目录、打开 Core 和监听剪贴板之前取得 Windows 会话内命名对象；后续启动只设置唤起事件并退出，不打开数据库。隐藏桌面宿主每 100 ms 接收唤起事件，显示已有主面板；可找到已有宿主时转交前台激活权限。 |
| 开机启动 | 桌面设置和托盘菜单可读写 HKCU Run 下独立的 `TieZ GPUI` 项，命令为当前 EXE 加 `--minimized`；显式 `--data-dir` 转为绝对路径后保留。读取系统实际值，并在写入后重读。已存在但不匹配当前命令的同名项视为其他路径所有，不覆盖或删除。 |
| 静默启动 | 读取既有 `app.silent_start`；兼容 `--minimized`、`--autostart`。托盘初始化失败或全局热键注册失败时显示面板；托盘与热键均不可用时阻止面板自行隐藏，保留退出入口。 |
| 关闭与退出 | Alt+F4/窗口关闭请求隐藏面板，GPUI 使用 `QuitMode::Explicit`。明确退出先关闭交互并暂停采集，向 ops 追加 FIFO 写入屏障；Core 等待在途采集、启动对齐和排队加密，并检查 SQLite。成功才退出，错误或 UI 等待超过 8 秒则取消退出并恢复交互，不会因为超时直接杀进程。OS 线程退出各最多等待 1 秒。 |
| 通知 | 使用 Windows 托盘气泡通知，通知点击显示主面板；提供通知开关、示例通知入口、粘贴队列完成提示和发现更新提示。内置通知不携带剪贴板正文；隐藏托盘时暂停通知。系统策略仍可抑制气泡显示。 |
| 更新 | 默认关闭，不继承旧 Tauri 更新地址或前端环境变量。复用仓库现有固定公钥的编码及旧版使用的 `minisign-verify 0.2.5`，但不擅自认定公钥归属。具备 HTTPS 检查、签名 GPUI 清单匹配、受限下载、产物验签、单独的安装重启确认及 NSIS 交接代码；当前发布审批策略两项均为 `false`，因此禁止下载安装，保留手动下载页提示。无启动时自动联网。 |

主面板新增“桌面”按钮，打开同一 GPUI 窗口内的独立设置层。设置层打开时拦截底下列表的鼠标与操作快捷键，Esc/关闭按钮返回主面板，保留旧有搜索、筛选和粘贴操作。

## 模块与公共接线

| 文件 | 职责 |
| --- | --- |
| `src/desktop/instance.rs` | 单实例命名事件与互斥量的 RAII 生命周期；仅负责唤起，不传递剪贴板数据或第二次启动参数。 |
| `src/desktop/native.rs` | 独立 Win32 线程、隐藏顶层宿主、托盘、菜单、通知与原生资源释放。WndProc 只入队；右键菜单的嵌套消息循环不会重入可变控制器状态。 |
| `src/desktop/autostart.rs` | 自启项读取、所有权检查、写入/删除与 Windows 命令行参数引用。 |
| `src/desktop/updater.rs` | 默认关闭的更新配置、签名清单和产物验证、受限下载及安装器交接。元数据 10 秒超时，产物请求 60 秒超时，最多 3 次 HTTPS 重定向，分别限制为 256 KiB / 256 MiB；稳定版不提示预发布版。 |
| `src/desktop/mod.rs` | UI 状态与控制器、桌面设置视图、设置保存回流、更新结果的 epoch 检查。 |

公共文件只增加以下接线：

- `main.rs`：声明 `desktop`，新增 `UiMsg::Desktop`，在 Core 前取得单实例锁，启动桌面服务、传入面板初始状态并保留资源守卫，设置隐藏启动和显式退出模式。
- `model.rs`：持有 `desktop::State`，转发桌面消息；将设置快照和保存回复交给桌面模块；处理关闭即隐藏、失效时保持面板可见、队列通知和退出屏障回复。
- `ops.rs`：`OpRequest::Shutdown { attempt }` / `OpReply::ShutdownReady { attempt, error }` 在已有 FIFO 操作之后调用 `Core::flush_pending_writes(4 秒)`。worker 不立即停止，以便超时/错误后处理 `CancelShutdown`，恢复 Core 写入门和后续操作；其他 Core 调用继续留在该线程。
- `ui.rs`：增加桌面按钮、独立设置层及设置层打开时的快捷键隔离。
- `win32.rs`：热键服务返回生命周期守卫，退出时投递 `WM_QUIT` 并注销热键；桌面和热键线程的 join 均限时 1 秒，超时记录后交给进程退出清理，注册失败不再永久 park。

## 3B / 3C 集成接口

1. 继续使用既有 `UiMsg` 通道，不另建数据库连接。系统动作可投递 `UiMsg::Desktop(desktop::UiEvent::Show | OpenSettings | Quit | CheckUpdates | SetAutostart(bool))`，由 UI 线程统一调用 `desktop::dispatch`。
2. 3B 若整合统一设置页，可复用 `desktop::render`，或通过 `UiEvent::SavePreference { key, enabled }` 操作下表前三个设置。该入口具备保存中保护；仅在 ops 成功回复后更新原生状态。
3. `OpReply::Settings(map)` 必须继续调用 `model.desktop.apply_settings(&map)`；`SettingSaved` 必须继续调用 `setting_saved`。`SettingsChanged` 无论 `appearance` 是否为真均请求快照，保证 3B 保存桌面设置时同步生效。不得在 `Host::publish` 中读取设置或执行原生系统操作。
4. 3C 可在 UI 事件处理期间调用 `model.desktop.notify(title, body)`；这只向原生线程入队，且服从通知开关。调用方应继续避免发送剪贴板正文、密码、令牌或其他敏感内容。
5. 保留 `Shutdown`/`ShutdownReady` 的 attempt 标识、FIFO 次序和 `CancelShutdown`。过期屏障回复不能触发退出；取消退出后重载列表、标签和设置，补回等待期间忽略的事件。安装必须在匹配 attempt 的写入屏障成功后启动，不能在错误/超时分支启动安装器。
6. `Core::flush_pending_writes` 只覆盖 Core 自己的采集管线、启动隐私对齐、加密队列和 SQLite 当前事务。3C 的云同步、文件接力、OCR 等宿主自建任务必须先停止生产并单独排空，再进入此屏障；这仍是三线整合和阶段 4 启用安装前的依赖。

| 设置键 | 默认与含义 |
| --- | --- |
| `app.silent_start` | 沿用 Core 默认 `true`；下次普通启动时隐藏。 |
| `app.hide_tray_icon` | 沿用 Core 默认 `false`；立即更新托盘。全局热键不可用时，桌面 UI 拒绝新开启隐藏。 |
| `app.desktop_notifications` | 缺省视为 `true`；立即生效，不需新增 Core schema/default。 |
| `app.gpui_updater_enabled` | 只有字面值 `true` 才启用；缺省关闭。维护者在确认发行基础设施归属后通过既有 ops 保存。 |
| `app.gpui_update_endpoint` | 必须显式配置 HTTPS 元数据地址，无继承默认值。 |
| `app.gpui_releases_url` | 必须显式配置 HTTPS 下载页地址，不采信服务端返回的可执行文件 URL。 |

后三项面向发行维护者，当前桌面页不提供地址编辑器。通过既有 `OpRequest::SaveSetting` 保存后，设置事件会触发快照回流；更新源变更/禁用时旧检查/下载结果被 epoch 丢弃，暂存安装包被释放。元数据最小格式仍为 `{"version":"0.2.1","notes":"更新说明"}`，仅供版本提示，不足以安装；HTTP 204 表示无更新。比较基准为 GPUI 自己的 Cargo package version，不能直接指向旧 Tauri 发行源。

## 签名更新契约与阶段 4 依赖

源码核对依据：`src-tauri/tauri.conf.json` 的固定公钥、旧版 `useAutoUpdate.ts`、本地已缓存的 `tauri-plugin-updater 2.10.1` 实现、`src-tauri/Cargo.lock` 的 `minisign-verify 0.2.5` 以及 `.github/workflows/release.yml`。当前发布工作流只产生 Tauri Windows NSIS/MSI，**没有 GPUI 安装器或 GPUI 签名清单，也没有本轮可确认的密钥归属证据**。未复用旧版安装包，也没有给 GPUI 设置新的更新地址或信任公钥。

可安装元数据需要额外的 `gpui` 对象：`{"manifest":"<base64 of exact signed JSON bytes>","signature":"<base64 of Minisign signature text>"}`。签名 JSON 的暂定 GPUI 协议为：

```json
{
  "product": "tiez-gpui",
  "version": "0.2.1",
  "target": "x86_64-pc-windows-msvc",
  "installer": "gpui-nsis-v1",
  "url": "<maintainer-controlled HTTPS GPUI installer URL>",
  "size": 12345678,
  "signature": "<base64 of Minisign signature text over installer bytes>"
}
```

这是**待阶段 4 发布端实现和确认的契约**，示例不是现存产物或可信地址。版本、产品、架构、安装器协议、URL、长度和产物签名由清单签名覆盖；外层版本必须与签名版本一致。`windows-x86_64` 等旧 Tauri 平台包不会被当作 GPUI 包选择；没有匹配的签名清单就只展示手动提示。外层说明文本是更新源信息，不作为已认证的安装依据。签名只调用成熟库，不实现自己的密码算法，也不执行 SHA 校验。

安装门槛分为三层，缺一项都不安装：

1. 用户设置 `app.gpui_updater_enabled=true`，且显式配置 HTTPS 元数据与手动下载页地址。
2. 编译进程序的 `crates/tiez-gpui/update-policy.json` 中 `existing_tauri_key_ownership_confirmed`、`gpui_nsis_contract_confirmed` 均已被维护者审阅确认；当前均为 `false`。本地设置和服务端响应不能替换固定公钥或绕过这两个门槛。
3. 清单签名与当前产品/版本/架构/协议匹配，下载长度精确匹配，产物签名验证成功，随后用户单独点击“安装并重启…”及“确认安装并重启”，且后台写入屏障成功。

下载使用随机临时目录和固定本地文件名，不解压服务端归档，不接受服务端传入的本地路径。产物在校验和进程启动之间保留 Windows 只读共享句柄，拒绝写入或删除；启动前再次验签。下载可取消，取消或失败会释放暂存文件；已交给安装器的目录会保留以免安装途中被清理。安装器按旧版成熟 NSIS `/UPDATE /ARGS` 交接协议启动，重启时保留当前 `--data-dir`，只在进程创建成功后退出本应用；启动失败恢复应用。没有添加静默安装参数，也不自动提权；需提权而无法启动时保留应用并显示错误。

阶段 4 必须提供并核实：现有密钥的控制权、独立 GPUI 构建/签名/元数据发布、GPUI 安装器独立产品标识与安装目录、`/UPDATE /ARGS` 及成功后重启语义、与 3C 后台任务的收尾接线，以及保留目录的安装后清理策略。确认前不得把策略改为 `true`；本轮没有启用任何发布设施。

## 写入收尾接口

复用现有 `CLIPBOARD_MONITOR_PAUSED` 暂停开关，并为原有队列增加最小的可等待边界：

- `Core::flush_pending_writes(timeout)` 关闭新采集管线入口，等待已进入管线的工作及 `Core::open` 启动的敏感对齐完成，再等待原有加密 FIFO 队列的屏障回复。
- 加密队列任一较早的处理错误会使 flush 失败，不将失败的隐私写入报告为完成；不重建加密队列或修改加解密算法。
- 最后用 `try_lock` 取得 SQLite，检查 autocommit 并执行 `wal_checkpoint(PASSIVE)`；不删除 WAL/SHM，不把 checkpoint 忙写成事务丢失。
- Core 预算 4 秒；UI 从请求入队起独立等待最多 8 秒，包含此前排队操作的时间。错误/超时恢复之前的采集暂停状态并追加 `CancelShutdown`；迟到回复因 attempt 不匹配被忽略，不会突然关闭已恢复的面板。
- `Core::resume_after_shutdown()` 用于取消退出后的恢复；原始监听线程仍按进程生命周期存在。`spawn_sensitive_alignment` 现在返回完成信号，旧 Tauri 可继续忽略返回值，`Core::open` 会保存它。完成信号表明线程已结束，不是对历史逐条对齐结果的重新验证。

`Core::from_connection` 的外部宿主若自行启动对齐或其他后台写入，需要自行管理这些任务；它没有自动关联外部启动的对齐完成信号。这里新增的是写入收尾边界，不是完整的跨宿主服务停止框架。

## 编译证据与未完成项

本轮只执行 `cargo +1.100.1 check --manifest-path crates/tiez-gpui/Cargo.toml`，并设置 `CARGO_NET_OFFLINE=true` 以使用现有依赖缓存、不访问外部服务。接续工作已修复 GPUI 异步闭包参数数量和一个 must_use 警告；最终检查 exit code 为 0，无错误或警告，输出同时包含 `Checking tiez-core` 与 `Checking tiez-gpui`。锁文件仅新增与旧版相同版本的 Minisign 验证库和两项直接依赖声明，没有保留离线解析器尝试产生的无关版本调整。未执行任何测试、烟测、SHA 校验或 GitNexus；没有启动程序，没有读写真实数据库、剪贴板、自启注册表或更新服务。

以下仍需后续处理，**不能将本轮编译结果视为桌面行为通过**：

- 托盘点击、Explorer 重启恢复、前台激活、关闭即隐藏、单实例竞态、真实登录自启、通知策略和原生资源清理均未运行验证；高 DPI 下图标的视觉效果也未确认。
- 检查、下载、签名验证、二次安装确认和安装器交接只有源码及编译证据，均未实际访问服务、下载安装或重启。由于现有公钥归属和 GPUI 安装器契约尚未确认，安装策略保持关闭，当前仍只允许手动提示；不能宣称 GPUI 自动更新已经可发布。
- 当前通知是 `Shell_NotifyIconW` 气泡，不是持久化的 WinRT 通知中心 Toast；隐藏托盘时不通知。
- 单实例范围为同一 Windows 会话的 GPUI 程序，包含显式 `--data-dir` 启动；不会为不同数据目录各开一个实例，也不接收第二次启动传入的其他配置。旧 Tauri 有独立的单实例机制，本模块不会阻止它同时运行；不要让两个宿主同时采集同一真实库。
- 收尾屏障、8 秒恢复路径和 OS 线程限时清理未运行验证。宿主拥有的同步/OCR 等任务不在该 Core 屏障范围内，必须在三线整合时补齐；不能宣称所有后台工作都已排空。系统强制关机仍可能提前终止进程。
- 8 秒限制针对 UI 等待；底层同步 SQLite/OS 调用不能被强制取消，超时后 worker 可能仍需时间完成原请求，后续恢复请求会按 FIFO 执行。加密队列历史处理错误在本次进程中持续阻止成功 flush，需要修复原因，不会通过反复点退出自动忽略错误。
- 如果原生线程初始化失败，界面会显示失败并保持可访问，但这次运行不具备托盘通知或单实例事件消费能力；需解决显示的初始化错误后重新启动。

交付仅本工作区本地提交；未推送、未开 PR、未合并。

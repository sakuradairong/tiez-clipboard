# 阶段4：GPUI 清理与 Windows 独立打包报告

日期：2026-12-20。工作分支：`sakuradairong/stage4-gpui-packaging`。
来源基线：阶段3集成 `869b4e989ea8a14edc7aa01300714828c5550fee`。

> 本文保留首轮交付的构建大小与当时缺项。后续任务已补充 14 项授权证据、按用户 SID 的跨会话互斥和 WTS 准入，并重建同名本地包；
> **当前产物大小、已补与仍缺的授权证据及新增限制以[授权与会话补充报告](stage4-license-session-followup.md)为准**，不要把下表旧大小当成当前文件元数据。

本轮已完成本分支旧宿主移除、Windows x64 GPUI release 编译和独立 NSIS 本地打包。
**这不是运行验收，也不满足生产发布条件。** 未启动应用或安装器；更新下载安装与发布继续关闭。

## 1. 先读资料和静态依赖结论

已阅读阶段3集成报告、3A 桌面、3B 设置/预览和 3C 扩展交接，以及 CONTRIBUTING.md。
移除前用 Git、rg 和源码梳理了以下共享依赖；没有使用 GitNexus 或 hooks。

| 旧位置/行为 | 阶段4处理 |
| --- | --- |
| `src-tauri/icons/` | 整目录原样搬到 `assets/icons/`，包含托盘图、安装图标、源矢量与其他平台素材，未改变授权 |
| `public/emoji-data.json` | 原样搬到 `assets/emoji-data.json`，更新 GPUI include 路径 |
| `src-tauri/tauri.conf.json` 中的 updater 公钥 | 原值搬到 `assets/update-public-key.txt`；与基线 JSON 字段做文本比较相等，没有更换信任根 |
| 根 LICENSE 与文档图片 | 保留原 GPL 文本、版权行及文档资源；新增第三方说明和依赖授权归集脚本 |
| `src/`、`src-tauri/`、旧 public 模板图、package/lock、Vite/TypeScript 配置 | 仅本分支移除；旧 Tauri commands、专用同步/窗口/卸载钩子等随旧宿主删除，共享 Core 与 GPUI 扩展保留 |
| npm/Tauri 测试、构建、签名和发布工作流 | 改成手动触发的 Windows 编译/NSIS 产物归档；生产发布工作流明确失败，无 tag 触发、私钥和写权限 |
| 旧 GitNexus 本地技能和过期指引 | 移除；AGENTS/CLAUDE 改为当前 GPUI 指引并明确禁止使用 |

GPUI UI、托盘、设置/预览、主题、云同步、传输、表情、OCR 的现有模块保留。
没有改变数据库 schema、repository、加密实现、备份格式或阶段3退出排空逻辑。
GPUI 版本统一到自己的 Cargo.toml/Cargo.lock 的 **0.4.0**；旧前端的四处版本副本随构建链移除。
根与 GPUI 工具链均为 1.100.1；Core 的最低版本声明仍为 1.88。

Cargo.lock 仍可能出现 `tauri-winrt-notification` 这一跨平台通知库名称（来自 notify-rust 的传递锁定条目），
它不代表保留了 Tauri 应用、wry 或 WebView2 宿主；未为了改名字而删除 GPUI 的合法锁文件条目。
历史阶段报告保留原文，主题/接力文档顶部补充其旧前端语境，不把历史状态当作本分支现状。

## 2. 数据继承、单宿主与回退

完整用户约定见 [GPUI-UPGRADE.md](GPUI-UPGRADE.md)。关键源码结果：

- GPUI 在解析数据前先取得自己的会话级实例 mutex，并创建旧 Tauri 所需的 IPC 兼容窗口，再占用
  `com.tiez-sim` / `com.tiez.app-sim`。依据是基线锁定的 `tauri-plugin-single-instance 2.4.0` 源码：
  只占 mutex 而没有 `{identifier}-sic` / `{identifier}-siw` 窗口，旧插件仍可能进入启动流程。
  兼容窗口不解释或执行传入参数；只唤起既有 GPUI 实例。旧宿主先运行时，GPUI 显示错误并拒绝打开数据。
- 在实际数据目录以 Windows `share_mode(0)` 独占打开 `.tiez-host.lock`，先于 Core::open 和待恢复处理，持有至进程退出。
  锁文件不靠存在性判活、不在退出时删除，避免旧句柄与新文件错开；目录别名也受 Windows 文件对象共享规则约束。
- 新增共享 Core 的 `resolve_data_dir_preserving_installations`，复用便携/重定向/旧标识决策，
  GPUI 不再调用旧入口的注册表/快捷方式/安装残留清理，也不重命名旧“贴汁”数据目录。
  路径解析只读取配置，随后先拿数据锁再允许 Core 恢复与数据库迁移；不再为了采用旧目录写入新的重定向。
- 默认仍为 `%APPDATA%\com.tiez`，保留 datapath、程序旁 `data/`、`com.tiez.app` 兼容。
  没有默认库且旧“贴汁”数据只有一份时原地采用，多份不同旧库时拒绝并要求显式选择。
  默认与旧标识都有库时继续选择默认，不合并；需要另一份时用 `--data-dir`。
- 分离安装目录后，旧程序旁的便携库需用户明确传入原绝对路径；安装器不推断、不复制真实数据。
  自启和更新重启保留显式路径，普通开始菜单入口仍使用默认解析，不能在便携场景混用。
- 保留旧版安装作为回退；升级 GPUI 还保留最近的 `rollback/tiez-gpui.previous.exe`。
  回退前必须退出当前宿主，数据回退依赖用户切换前的完整备份，不能把 EXE 回退当作数据库回退。

边界：已知旧版 IPC/mutex 兼容只保证同一 Windows 会话的源码约定；目录文件锁约束升级后的 GPUI。
其他会话里的未修改旧版、未知 identifier/插件变种和直接 SQLite 客户端不会理解新文件锁。
不能宣称实现了对所有历史宿主、所有会话的绝对排他；这些场景仍是部署/发布阻碍，且本轮未运行竞态验收。

## 3. 独立 NSIS 和更新重启静态契约

安装脚本：`packaging/windows/tiez-gpui.nsi`。产品/卸载项为 `TieZ GPUI`，默认
`%LOCALAPPDATA%\Programs\TieZ GPUI`，当前用户权限，独立于旧版 TieZ。
安装包含主 EXE、GPL、第三方说明、归集授权文本、升级说明和卸载器；没有数据库、配置、WebView2 引导程序或私钥。
安装器不强杀进程、不调用旧卸载钩子、不注册服务、不改 Windows 剪贴板策略、不接管旧自启。
普通安装结束不自动运行应用。

安装器拒绝运行中的 GPUI/已知旧宿主；写新程序前先暂存，保留前一个 GPUI EXE。
卸载只删除明确列出的程序文件，使用非递归 RMDir；保留所有数据目录、rollback 和未知文件。
自启清理只匹配本目录主程序与参数边界，保留其他路径的值；旧版自启始终留给用户明确处理。

阶段3扩展排空、Core 屏障、共用 8 秒 deadline、attempt 核对和二次安装确认未改。
安装交接从 `/UPDATE /ARGS` 补成：

```text
/UPDATE /PARENT_PID=<pid> /ARGS "--data-dir" "<absolute resolved data directory>"
```

NSIS 最多等待原父进程 15 秒，再取得 GPUI mutex，避免父应用刚创建安装器、尚未退出时覆盖文件。
失败停止，不 taskkill；只有安装节成功后才放开 mutex 并按原数据目录重启。完整命令超过 1000 UTF-16 单元时，
启动器拒绝交接，避免标准 NSIS 1024 字符缓冲截断。没有启用静默安装。
父应用只能确认安装器进程已创建，不能确认后续安装成功；取消/失败需要用户手动恢复。
已交接的随机更新临时目录保留，所有安装器退出后由用户手动清理；不部署后台清理或重启删除机制。

`update-policy.json` 两个确认仍为 **false**。继承公钥归属没有本轮可确认的证据；
虽然已有独立安装包源码和本地产物，契约尚未运行验收，所以不把 `gpui_nsis_contract_confirmed` 改为 true。
更新设置缺省关闭，没有自动检查/下载/安装计时器；没有配置生产源、调用签名器、读取私钥或发布。

## 4. 工具与构建结果

实际使用本机已有工具，无新安装、无系统设置更改：

| 工具 | 本轮证据/用途 |
| --- | --- |
| Rust | rustc 1.100.1，host/target `x86_64-pc-windows-msvc`，LLVM 23.1.5 |
| MSVC | Visual Studio 2022 BuildTools；默认工具版本 14.44.35207；dumpbin 14.44.35230.0 |
| Windows SDK | 本机目录 10.0.26100.0 |
| PowerShell | 7.6.10；脚本要求 PowerShell 7 |
| NSIS | 3.11 Unicode，标准 System 插件/头文件，`NSIS_MAX_STRLEN=1024` |
| NSIS 实际路径 | `C:\Users\chena\AppData\Local\tauri\NSIS\makensis.exe`，只是复用已有独立编译器缓存，不调用 Tauri CLI |

可复现入口（缓存齐全时离线）：

```powershell
$env:CARGO_NET_OFFLINE = 'true'
./scripts/build-windows.ps1 -Package -MakeNsis 'C:\Users\chena\AppData\Local\tauri\NSIS\makensis.exe'
```

脚本正常编译：`cargo +1.100.1 build --locked --release --target x86_64-pc-windows-msvc --manifest-path crates/tiez-gpui/Cargo.toml --bin tiez-gpui`。
然后只读取 Cargo 元数据/依赖授权文件，调用 `makensis /NOCONFIG` 压缩打包。
已静态排查入口，无 npm、测试、烟测、SHA 校验、Git hooks、签名和应用执行步骤；
`/NOCONFIG` 阻止外部 nsisconf.nsh 注入编译期命令。NSIS 里的 Exec 是未来更新安装成功后的逻辑，不在编译时执行。

初次常规 release 编译成功（6 分 17 秒）。静态 PE 依赖检查发现动态 VCRUNTIME140 后，
增加 `.cargo/config.toml` 的目标专用 `+crt-static`，显式 target 重编译成功（3 分 23 秒），
最后同入口确认增量编译成功（0.79 秒）并完成 NSIS，命令退出码均为 0，无编译/打包错误或警告。
dumpbin 静态依赖表中最终没有 VCRUNTIME140、MSVCP 或 WebView2 DLL 导入；仍依赖系统的 ICU、D3D11、
DirectComposition、DWrite、WinRT 等 Windows 组件。没有据此声称各 Windows 版本/GPU 已能运行。
NSIS 自身为标准 x86 Unicode 安装器引擎，载荷为 Windows x64 GPUI；没有把引擎位数当作应用位数。

## 5. 实际产物

仓库绝对目录：`C:\Users\chena\orca\workspaces\tiez-clipboard\stage4-gpui-packaging`。
下表按该目录给出实际相对路径，大小来自文件元数据读取，没有计算 SHA。

| 产物 | 实际路径 | 大小（字节） |
| --- | --- | ---: |
| GPUI release 原文件 | `crates/tiez-gpui/target/x86_64-pc-windows-msvc/release/tiez-gpui.exe` | 41,655,296 |
| 独立 EXE 副本 | `artifacts/windows/TieZ-GPUI-0.4.0-windows-x64.exe` | 41,655,296 |
| 独立 NSIS 安装包 | `artifacts/windows/TieZ-GPUI-0.4.0-windows-x64-setup.exe` | 10,497,665 |
| 依赖授权归集 | `artifacts/windows/DEPENDENCY-LICENSES.txt` | 4,408,315 |

产物全部为本地未签名文件，位于忽略目录，不提交二进制。
归集了目标解析图中的 505 个包（含构建时依赖），保留归档提供的 LICENSE/NOTICE/COPYING/OFL 等原文。
有 14 个 crate 归档未单独附授权文本，仅有 SPDX/仓库记录：accesskit、accesskit_consumer、accesskit_windows、
clipboard-win、lyon_geom、lyon_path、mac、profiling、profiling-procmacros、rust-i18n-macro、
rust-i18n-support、seahash、svg_fmt、taffy。没有联网补文本或编造版权；外部分发前须补齐审核，
并履行 GPL 匹配源码提供义务。本地包存在不等于可公开发布。

## 6. 本地提交和未解决项目

逻辑提交：`b667f6f` 移除旧宿主并迁移资源；`14f9b9c` 互斥与保留旧安装的数据路径；
包含本报告的 `build(windows)` 提交承载版本、静态 CRT、NSIS、构建/发布配置与文档。
提交均使用命令级 `-c core.hooksPath=NUL`。仅修改本 stage4 分支；未推送、未开 PR，未切换或修改 master/来源分支。

未解决的发布/部署阻碍：

- 固定更新公钥的控制归属、未来更新端点和签名/发布责任未确认；两个策略门槛保持关闭。
- 安装/取消/失败/升级重启、更新临时目录手动清理约定及安全回退尚未运行验收。
- 跨 Windows 会话的未修改旧宿主与未知历史变种不受新兼容互斥的完整保护。
- 14 个依赖归档的授权文本缺口需分发前补齐审核；本次未访问上游服务。
- Windows 10/11、不同 GPU/高 DPI/多屏兼容性，杀毒信誉和未签名安装提示尚未确认；没有 MSI、ARM64 或其他系统安装包。
- 阶段3遗留功能边界继续存在：透明材质未实现、商店主题配色回退、富 HTML 预览受限，MQTT 等旧版专用 UI/服务不在 GPUI 功能集合。

严格未执行：任何测试或烟测、SHA 校验、GitNexus/钩子、应用/安装器启动、真实库读写、
剪贴板采集、托盘/热键操作、自启注册表更改、密钥库访问、云同步/文件接收服务、私钥使用、签名和发布。
单实例竞态、WAL/恢复/回退数据正确性、卸载保留数据、退出 8 秒时序、云协议互通和原生交互都没有运行结论。
**本报告交付的是静态实现、编译成功和本地包，不是安装或桌面功能通过证明。**

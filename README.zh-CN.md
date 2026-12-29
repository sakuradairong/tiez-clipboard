# TieZ GPUI

[English](README.md) · [更新记录](CHANGELOG.md) · [贡献说明](CONTRIBUTING.md)

这是 TieZ 的原生 GPUI 分支。剪贴板、SQLite、设置和备份由共享的
`crates/tiez-core` 提供；本分支已移除旧 React/Tauri 前端和 Node/Vite/WebView2 构建链。
其他来源分支与 master 不因此改变。Windows x64 仍是已验证发布目标。macOS Apple
Silicon 可本地编译和未签名打包，尚未做真机桌面验收。本分支不提供 Linux 安装包。

现有 GPUI 源码涵盖历史、搜索、标签、置顶、粘贴、设置、预览、托盘、主题、云同步、
局域网会话与文件传输、表情和 OCR。默认版和便携版都能在正常退出后复用本地 FTS5 缓存。
检查或重建期间仍可通过原有 SQL 搜索。缓存不参与备份和同步。

可选功能包括 MQTT 短时验证码、逐次确认的公开文本 AI 操作、本地 JSON 交换和 Windows 11
原生材质。主面板默认使用实色，富文本预览只显示安全子集。兼容范围、编译打包记录和待实机
验收项见[功能对照与持久化搜索报告](docs/gpui-stage-next-feature-parity-fts5-report.md)。

## 编译与打包

需要 Windows x64、Visual Studio 2022 Build Tools 的 C++ 桌面工具和 Windows SDK、
Rust 1.100.1 MSVC、PowerShell 7。打包还需 Unicode NSIS 3，包含标准头文件与 System 插件。
不需要 Node.js、Tauri CLI、WebView2 SDK/运行时或私钥。离线编译需提前有 Cargo 缓存。
显式 MSVC 目标通过 `.cargo/config.toml` 静态链接 CRT，避免单独安装 VC++ 运行库。
图形、ICU 和 Windows API 仍由系统提供；Windows 10/11 版本及显卡兼容性未运行验收。

```powershell
./scripts/build-windows.ps1
./scripts/build-windows.ps1 -Package -MakeNsis 'C:\path\to\NSIS\makensis.exe'
```

脚本只编译、整理授权文本和生成安装包，不执行测试、烟测、SHA 校验、签名或应用。
产物位于 `artifacts/windows/`；版本以 GPUI 的 Cargo.toml 和 Cargo.lock 为准。

macOS Apple Silicon 本地编译与未签名打包，不启动应用：

```sh
./scripts/build-macos.sh
./scripts/build-macos.sh --dmg
```

产物位于 `artifacts/macos/`。状态栏、跨 Space 浮窗、辅助功能粘贴、钥匙串、Vision
OCR 和登录项仍需在真实桌面会话中人工验收。
安装包产品名为 **TieZ GPUI**，使用独立的当前用户安装目录和卸载项，无需管理员权限。
依赖授权补充及缺项见[版本清单](third-party/licenses/catalog.json)和[阶段4后续报告](docs/stage4-license-session-followup.md)。通用条款不能替代缺失的项目原始版权声明。

## 切换旧版

先读[升级与回退说明](docs/GPUI-UPGRADE.md)。先从托盘退出旧版，并由用户明确关闭旧版自启。
安装器保留旧安装，不运行旧卸载钩子，普通安装完成不自动打开应用。默认数据目录仍是
`%APPDATA%\com.tiez`，重定向、便携目录、旧标识迁移与备份格式由原共享核心处理。
安装包不携带数据库，也不新建会抢占原数据选择的 `data/` 目录。卸载只删已知程序文件，保留用户数据。
启动前按当前用户 SID 检查跨会话风险；观察到本用户另一会话或无法可靠核对时拒绝打开数据，
不同 SID 使用不同全局互斥对象。未来才启动的旧版和跨用户共用目录仍无法完整保护，多会话共用数据继续不受支持。

更新下载和安装仍关闭：没有确认继承公钥的归属，也没有运行验收安装/重启契约，两个策略标记均为 false。
当前没有启用生产发布。许可证见 [LICENSE](LICENSE) 与[第三方说明](THIRD-PARTY-NOTICES.md)。

# GPUI r9 增量热修

基线 `979439b`，干净生产提交 `bc2846ecb41418d5d6ac20f7255cef3260df8214`。行号按生产提交，`G/`、`S/`、`W/` 分别指 `crates/tiez-gpui/src/`、`crates/tiez-core/src/services/`、`crates/tiez-core/src/infrastructure/windows_api/`。

| 项目与提交 | 源码及边界 |
| --- | --- |
| P0 表情目标 `f85f1401d20e3347a05a8319a0425439fba15424` | `G/extensions/view.rs:260,300`、`G/extensions/mod.rs:27`、`G/model.rs:1714–1783`、`G/ops.rs:404–406`、`G/extensions/emoji.rs:102–129`。共用主面板点击选窗。编辑时仅从仍在前台的本面板交还，失败即取消。入队前绑定顶层和可识别的同进程原生编辑框。 |
| P0 缺少目标提示 `bc2846ecb41418d5d6ac20f7255cef3260df8214` | `G/model.rs:1750`、`G/ui.rs:90`。提示符合现有错误栏显示条件。 |
| P0 来源隔离 `59b2773d73510eede9120f3f51ab9e6ab52836c8` | `W/window_tracker.rs:182–241`、`S/clipboard/utils.rs:2071–2112`、`S/clipboard/pipeline.rs:263–280`。仅在无所有者时尝试当前前台。若来源未知，采集或写入时只要存在适用于该类型的应用忽略规则，就跳过该记录。这可能漏收普通内容。 |
| P1 普通文件夹 `c6bf93062cb3ae9145b109a7d3c676cf9d52db67` | `W/window_tracker.rs:295–348`、`crates/tiez-core/Cargo.toml:41`。仅放行系统 Windows 目录下 `explorer.exe` 的 `CabinetWClass` 顶层窗（`GA_ROOT` 为自身）。最终复核可见性、句柄、进程与线程。其他 Explorer 界面及身份不明的窗口仍拒绝。 |
| 可选回填 `18d76aef9cfd02609335aad4cad6daee6a004cb3` | `W/win_clipboard.rs:513–552,659–689`、`S/clipboard_ops.rs:221–235,520–582`。清空后若发布失败，解锁前用预分配快照逐格式尝试回填，分别报告写入与恢复错误。正常延迟恢复仍复核所有者、非空格式和序列。多格式发布不保证原子性。 |

`S/clipboard_ops.rs:168–218,394–406,470–511,1384–1405,1501–1509,1593–1618` 在操作线程只复核传入目标。字符直输不要求剪贴板所有权，图片在工作线程取快照序列。钉住不再按旧句柄交还，托盘专用规则保留（`G/host.rs:72–78`、`G/win32.rs:427–437`、`W/window_tracker.rs:61–90,103–179`）。网页内部换框无法识别，前台检查与发键之间仍可能切窗。

## 离线构建

Rust 1.100.1，Windows x64，`CARGO_NET_OFFLINE=true`、`--locked --offline --release`。默认与 `tiez-core/portable` 均零错误、零编译警告。NSIS 3.11 使用默认配置。

| 产物 | 字节数 |
| --- | ---: |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r9-windows-x64-setup.exe` | 11,297,510 |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r9-windows-x64.exe` | 46,181,888 |
| `artifacts/windows/DEPENDENCY-LICENSES-performance-round3-r9.txt` | 4,525,859 |

## 待实机复验

- 字符与收藏图片分别核对被动点击、钉住、编辑交还失败、排队或读盘时切窗换框、按住修饰键及隐藏取消。复核 QQNT、Chromium 和托盘交还。
- 核对未知来源与新旧忽略规则、文件夹地址栏和重命名框、桌面和溢出区拒贴。用隔离数据核对部分写入失败、回填失败和期间另行复制。

仅静态核对、编译和本地打包。未测试、烟测、校验 SHA、启动应用或安装器，未接触真实剪贴板或数据库。

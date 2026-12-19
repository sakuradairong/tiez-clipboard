# 阶段4补充：依赖授权与跨会话准入

日期：2026-12-20。分支：`sakuradairong/stage4-gpui-packaging`，起点 `55c3653`。

已逐项核对前轮标记的 14 个版本，补入本地可证实的许可、作者和版权原文，并重建 Windows x64 release 与 NSIS。
同时增加按用户 SID 的跨会话 GPUI/安装器互斥，以及保守的旧宿主启动准入。
**仍有原始授权证据缺口，仍不能完全隔离未来才启动的旧宿主；没有运行验收，更新与发布保持关闭。**

## 1. 核对范围和实际打包关系

只读本地 Cargo 缓存、锁定元数据和源码，未访问上游服务、真实数据库或进程列表。
用于依赖关系核对的命令为 `cargo +1.100.1 metadata --offline --locked --filter-platform x86_64-pc-windows-msvc`
和 `cargo +1.100.1 tree --offline --locked --target x86_64-pc-windows-msvc --edges normal,build`，均指定现有 GPUI manifest。
它们不会执行应用或测试。许可归集器从根节点遍历 normal/build 依赖，排除仅 dev 路径；本轮仍有 505 个许可条目。

以下“目标”指进入 Windows 应用的目标依赖图，不表示优化后的每个符号都留在 EXE 中。
安装包没有单独分发这些 crate 的 DLL；两个 proc-macro 是编译器宿主工具，其 DLL 不安装，但仍保守保留生成代码相关授权。
`mac` 是 Rust 宏工具库，不是 macOS 路径。

| 对应版本 | Windows 默认构建中的实际路径（省略根 tiez-gpui） | 关系 | 本地补充与仍缺项 |
| --- | --- | --- | --- |
| accesskit 0.24.1 | gpui → accesskit | 目标 | 选该版本明示的 Apache-2.0；保留 AccessKit、2018 Chromium 和 kurbo 源码版权；`LICENSE.chromium` 原文仍缺，原项目根 LICENSE/NOTICE 未取得 |
| accesskit_consumer 0.38.0 | gpui_platform → gpui_platform_windows → accesskit_windows → accesskit_consumer | 目标 | Apache 标准条款及该版本源码版权原文；原项目根 LICENSE/NOTICE 未取得 |
| accesskit_windows 0.34.0 | gpui_platform → gpui_platform_windows → accesskit_windows | 目标 | Apache 标准条款及该版本源码版权原文；原项目根 LICENSE/NOTICE 未取得 |
| clipboard-win 5.5.0 | tiez-core → arboard → clipboard-win | 目标 | 明示 BSL-1.0，补原始标准条款与其机器目标代码例外；保留作者字段，未取得本项目原始根许可，不猜版权年份 |
| lyon_geom 1.0.20 | gpui → lyon_path → lyon_geom | 目标 | 选 Apache-2.0，补标准条款及原版本作者元数据；根 LICENSE/NOTICE 未取得 |
| lyon_path 1.0.19 | gpui → lyon_path | 目标 | 同上，单独记录本版本原始 package 块 |
| mac 0.1.1 | gpui-component → gpui-base → html5ever → mac | 目标宏工具 | README 明示 MIT/Apache-2.0；选 Apache 并保留 README 原文、作者字段；根许可未取得 |
| profiling 1.0.18 | gpui → profiling | 目标 | default/procmacros，未选外部 profiler 功能；选 Apache，保留 README 授权部分与作者元数据；根 LICENSE/NOTICE 未取得 |
| profiling-procmacros 1.0.18 | gpui → profiling → profiling-procmacros | 宿主 proc-macro | 选 Apache，保留本版本证据；不安装编译器 DLL，不复制其 logo/字体；根 LICENSE/NOTICE 未取得 |
| rust-i18n-macro 4.2.4 | gpui-component → rust-i18n → rust-i18n-macro | 宿主 proc-macro | **找回同版本同源根 MIT LICENSE**，完整保留 Longbridge 2021 版权，未伪造子 crate 自己的许可文件 |
| rust-i18n-support 4.2.4 | gpui-component → rust-i18n → rust-i18n-support；另由 rust-i18n-macro 走宿主 codegen | 目标及宿主 | 同上，两个编译位置均记录，并非仅构建时依赖 |
| seahash 4.1.0 | gpui → seahash | 目标 | 明示 MIT，保留原版本作者字段，补通用授予/免责条款片段；**本项目原始版权/完整许可仍缺** |
| svg_fmt 0.4.5 | gpui → etagere → svg_fmt | 目标 | 选 Apache-2.0，补标准条款与原作者元数据；根 LICENSE/NOTICE 未取得 |
| taffy 0.16.1 | gpui → taffy | 目标 | 明示 MIT，保留原版本三位作者字段，补通用授予/免责条款片段；**本项目原始版权/完整许可仍缺** |

## 2. 原始文本来源及没有冒充补齐的部分

实际缓存基目录：`C:\Users\chena\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f`。
可审阅的原文副本与目录位于 [third-party/licenses](../third-party/licenses/README.md)。
`catalog.json` 对每项锁定 name/version、原始 license 声明、选用分支、真实依赖路径、文本来源和 remaining 字段。

- `rust-i18n-4.2.4/LICENSE` 原样复制自该缓存中同名根包；其 `.cargo_vcs_info.json` 的根路径与
  macro/support 的 `crates/macro`、`crates/support` 对应，三者声明相同上游 revision。
  这里只做声明文本比较，没有计算或校验 SHA。完整原文含 `Copyright (c) 2021 Longbridge`。
- 九个双许可版本选用它们明确提供的 Apache-2.0 分支。标准法律全文原样来自本地
  `serde-1.0.230/LICENSE-APACHE`；并列的原版本源码头/README/package 块证明相应授权选择和可见署名。
  **不把这份标准条款说成找回了九个项目各自的根 LICENSE 或 NOTICE**。
- BSL-1.0 标准全文原样来自本地 `error-code-3.4.0/LICENSE`，与 clipboard-win 5.5.0 的明确 SPDX 许可对应。
  其“仅机器可执行目标代码”的声明保留，不凭此编造版权人或删除已发现的署名。
- MIT 通用片段是从 rust-i18n 原 LICENSE 的 `Permission is hereby granted` 到末尾逐字保留；
  没有把 Longbridge 的版权套给 SeaHash/Taffy，也没有填一个猜测年份。它不是这两个项目完整的原始许可。
- 每个 `PACKAGE.txt` 保留发布归档原始 `[package]` 块；`SOURCE-NOTICES.txt` 保留原文件名/行号和实际源码评论、README 授权段落。
  `authors` 是作者字段，不能改名宣称为版权声明。

摘录包装统一为仓库 LF，并去掉摘录外层多余的结尾空行；原始许可全文、版权内容和行号证据没有改写。

重点未解决：AccessKit 0.24.1 的实际源码明确引用 Chromium 的 BSD 风格 `LICENSE.chromium`，该原文件在本地对应归档中缺失。
没有拿另一版本或另一个 Chromium 项目的 BSD 文件来冒充。SeaHash/Taffy 的原项目版权及完整许可仍缺。
其他未取得的项目根许可/NOTICE 也保持待核对状态，不能因为通用标准条款已提供，就断言不存在额外上游 NOTICE。
未联网补文件、未合成版权行；没有把“归集器不再输出无补充项”当成所有合规问题清零。

安装节现包含 `DEPENDENCY-LICENSES.txt`（505 项、14 个补充块）、`LICENSE-PROVENANCE.json` 和 `LICENSE-NOTES.md`。
后两项记录来源与缺项；catalog 内文件引用以匹配源码树为基准，相关原文已嵌入前一个文本，不承诺安装目录存在那些源码子目录。
卸载只逐项删除这些新加入的程序说明文件，仍不递归删除用户目录。

## 3. 跨会话风险及本轮保护

原阶段4会话内旧 mutex/IPC 兼容和按数据目录的 Windows 文件共享锁保留。
未修改的旧 Tauri 不认识 `.tiez-host.lock`，且它的 IPC/mutex 在自己的会话中；因此原方案无法对另一会话做完整排他。

新增 `desktop/session.rs::UserGuard`，在 `InstanceGuard::acquire` 中、数据路径解析及 Core::open **之前**执行：

1. 只读取当前进程 `TOKEN_QUERY` / TokenUser，用真实 SID 构造
   `Global\TieZ.GPUI.User.<SID>.Instance` 并持有到退出。不同 SID 使用不同对象，未添加全机器共用 TieZ 锁，
   不把 SID 写入配置、数据库、日志或网络。新 GPUI、安装器及卸载器采用相同名字，实现合作方的同用户跨会话互斥。
2. GPUI 调用本机 `WTSEnumerateProcessesW`，以 SID 精确比较，忽略已确认属于其他用户的普通进程。
   观察到同一用户在另一 Windows 会话有进程时，保守拒绝打开数据；不等到已经发现旧 TieZ 才拒绝，
   因而包含断连会话、本用户后台/计划任务造成的保守拒绝。
3. 当前会话的同用户已知旧进程名 `TieZ.exe` / `tiez-app.exe` / `tie-z.exe` / `贴汁.exe` 也导致拒绝。
   已知旧名的 SID 无法确认时拒绝本次启动；WTS 失败、结果为空或未观察到本进程的正确身份也拒绝。
   不请求管理员权限、不关闭查询保护、不结束或注销任何进程/会话。
4. NSIS 只读自己的 token，在修改安装文件前取得相同用户全局锁，卸载也如此；更新先等待原父进程退出，
   成功安装后释放会话级和用户全局锁再启动 GPUI，避免安装器自己挡住重启。

这减少了已经存在的同用户跨会话风险，也不以“其他用户正在运行普通程序”为由阻止他们。
但若已知旧进程归属查不清，会拒绝的是**自己的本次 GPUI 启动**，不会替别的用户结束进程。
没有查询真实运行环境来确认普通权限下 WTS 的可用性：权限、系统能力、调用延迟及 NSIS token/字符串交接均未运行验收。
无法获得可靠观察的机器可能不能启动本版本，这是明确的保守代价。
按 SID 区分的是新增的全局对象；历史会话级实例名和旧 IPC 命名仍保留，未承诺同一会话内以 runas 混用不同身份也能并行。

### 仍不能保证的情况

- WTS 是一次观察，不是旧宿主会遵守的写入锁。检查以后才新建的同用户会话、观察与打开数据之间的竞态仍可能出现。
- 其他用户故意指向同一个可写目录、无法识别身份/名称的改版旧宿主、直接 SQLite 客户端仍不受完整约束。
- 没有通过限制 ACL、拦截其他用户程序、终止进程、改旧安装或持续强制退出等方式兜底；不能将全局合作 mutex 说成旧 Tauri 也会遵守它。

**多会话/跨用户共用一份数据继续不受支持**；进入另一个用户会话前应由用户先退出当前 GPUI。
需要这些场景时，必须等后续获授权的隔离环境验收与旧宿主共同改造，不能在本轮解锁更新或发布来绕过限制。

## 4. 构建、打包和实际产物

使用上轮已有 Rust 1.100.1 x86_64 MSVC、VS 2022 BuildTools/Windows SDK、PowerShell 7 和 NSIS 3.11。
没有安装/更新工具。目标继续使用 `.cargo/config.toml` 的静态 CRT。

```powershell
$env:CARGO_NET_OFFLINE = 'true'
./scripts/build-windows.ps1 -Package -MakeNsis 'C:\Users\chena\AppData\Local\tauri\NSIS\makensis.exe'
```

新增 Windows Security/RemoteDesktop 特性后的 release 编译成功（3 分 05 秒）；最终源文件重编译成功（25.93 秒），
授权摘录包装规范换行后，最终同入口增量编译 1.36 秒并再次完成本地 NSIS，退出码 0，无编译/打包错误或警告。
静态 dumpbin 导入表新增预期的系统 `wtsapi32.dll`；
仍没有 VCRUNTIME/MSVCP 或 WebView2 导入。没有从 DLL 导入表推断 WTS 权限或功能运行通过。

以下绝对目录下的大小来自最终文件元数据，不是 SHA 校验：
`C:\Users\chena\orca\workspaces\tiez-clipboard\stage4-gpui-packaging`。

| 产物 | 该目录下的实际路径 | 字节 |
| --- | --- | ---: |
| release 原文件 | `crates/tiez-gpui/target/x86_64-pc-windows-msvc/release/tiez-gpui.exe` | 42,085,376 |
| 独立 EXE 副本 | `artifacts/windows/TieZ-GPUI-0.4.0-windows-x64.exe` | 42,085,376 |
| 独立 NSIS | `artifacts/windows/TieZ-GPUI-0.4.0-windows-x64-setup.exe` | 10,581,464 |
| 归集授权全文 | `artifacts/windows/DEPENDENCY-LICENSES.txt` | 4,525,859 |

同名本地未发布文件已更新，旧报告的大小仅属前轮快照；不把旧大小写成当前结果。二进制继续在忽略目录，不提交。

## 5. 交付状态

本轮分为 `f319394` 本地许可/来源补充，以及包含本报告的跨会话准入/安装交接 `fix(gpui)` 两组提交，
使用 `git -c core.hooksPath=NUL` 禁用 hooks。
仅 stage4 分支有改动，未修改 master 或阶段来源分支，未推送、未创建 PR。
`update-policy.json` 两项仍为 false，生产发布工作流未解锁，未配置新信任根或使用私钥。

仍待处理：上述原始授权/NOTICE 证据缺口；未来旧宿主/跨用户共库竞态；WTS 在普通权限和断连会话下的行为；
NSIS 自己读 token、全局锁释放和更新重启；以及前轮已有的安装取消/失败/卸载保留数据、8 秒收尾、系统/GPU 与原生交互验收。

严格未执行任何测试、烟测、SHA 校验、GitNexus/钩子、应用或安装器运行；未读取真实用户数据、调用实际 WTS 观察、
连接业务服务、访问私钥/密钥库、修改系统设置、终止进程、签名或发布。
**本轮结论仅为静态实现、源码与授权证据核对、正常编译和本地打包成功。**

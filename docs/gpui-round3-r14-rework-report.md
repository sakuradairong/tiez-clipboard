# GPUI r14 终审收口修订与构建记录

基线为 `70f4be9`，代码截至 `cf05762`，分支与 r13 报告所记相同。本次收口 r13 终审留下的两项同步删除 P1 和两项 WebDAV P2，并完成 Windows x64 打包。证据限于源码静态核对、离线编译和打包。未执行测试、烟测或 SHA 校验，未启动应用与安装器，仍待非 GLM 独立复审与实机验收。

[r13 报告](gpui-round3-r13-rework-report.md) 第 14、22–25 行已收窄旧版受管保留与重复删除的表述，并区分设备头重建阶段与实际拉取阶段。同步更新了 `CHANGELOG.md`。

下表中 `C/` 指 `crates/tiez-core/src/`，`G/` 指 `crates/tiez-gpui/src/`，`P` 指 `crates/tiez-gpui/src/extensions/cloud_protocol.rs`。行号按代码提交 `cf05762` 记录。

## 修订清单

| 项目 | 本地提交 | 源码定位 | 变化 |
| --- | --- | --- | --- |
| P1-1 同步删除回执 | `6e3bc60` | `C/infrastructure/repository/clipboard_repo.rs:28,33,37,450,459,462,502,506,549`、`C/panel.rs:261`、`G/extensions/cloud.rs:345` | 每次提交同步删除都在同一事务内按四元组写入本机回执。回执存在时不再按内容选行，只续办已登记的附件清理；没有待清理附件时幂等返回 `Ok(false)`。 |
| P1-2 受管来源与单句柄核验 | `6e3bc60` | `C/infrastructure/repository/clipboard_repo.rs:50,60,482,489,490,518,535,542,861,872,881,939,990`、`C/managed_file.rs:128,134,248,261,279,290,291,292,296,297,299,308`、`C/services/local_image_resource.rs:60,69,76,77,372` | 只有受管图片记录可以发起文件清理，全部剩余记录继续作为保护引用。登记前、首次清理和重试在同一句柄上核对父目录、实际文件名、身份、图片格式和内容哈希，再经该句柄删除。 |
| P2-1 重建前建立拦截名单 | `cf05762` | `P:115,446,447,634,656,676,704,847` | 当轮 `blocked` 名单在首次设备头重建之前建立。两处重建路径把历史快照未通过 `checked_snapshot` 的设备登记进名单，与实际拉取共用。 |
| P2-2 覆盖本机快照前核对 | `cf05762` | `P:1324,1334`、校验函数 `P:919` | `put_guarded` 覆盖已有的本机历史快照前调用 `checked_snapshot` 核对设备标识与历史条目类型。未通过时拒绝覆盖，保留原远端文档和本机操作日志，并返回中文提示。 |

## P1-1 同步删除回执

- 回执保存在本地 `settings` 表，键为 `cloud_sync_delete_applied:{content_type}:{hash_version}:{content_hash}:{deleted_at}`，值为应用时刻的毫秒数。四元组与操作日志、历史快照携带的字段一致。`hash_version` 由 `G/extensions/cloud.rs:345` 传入，`C/panel.rs:261` 的签名相应增加该参数。
- 回执键不在 `P:1917` 的同步设置清单内，设置拉取只应用清单内的键。它与待清理附件键 `cloud_sync_pending_cleanup:{content_type}:{content_hash}:{deleted_at}` 前缀不同，不会冲突。待清理键沿用 r13 的格式，升级前写入的待清理记录仍可续办。
- `delete_for_sync` 进入 Immediate 事务后先查回执。回执存在时不执行选行：有待清理记录则复核剩余引用并清理，成功后只删除待清理记录；没有待清理记录则直接返回 `Ok(false)`。
- 回执不存在时按原条件选行（允许删除、未置顶、非受保护、本地版本不晚于远端删除时间）。命中并删除该行后，在同一事务内写入回执，不论该行有没有附件、附件是否被其他行共享；只有存在需清理的受管附件时才额外写入待清理记录。
- 远端删除时间严格更晚的删除对应不同的键，仍作为新删除生效。没有命中记录、记录置顶、受保护或版本较新时不写回执，与 r13 相同。
- 回执在附件清理完成后保留，本版不裁剪。单条键约 47–72 字节，值 13 字节，连同主键索引估计不超过约 250 字节。数量上限是本机应用过的远端逻辑删除次数，回执不随清空历史删除，也没有界面入口。

## P1-2 受管附件来源与单句柄核验

- 可发起清理的来源只有 `collect_managed_deletion_candidates`（`clipboard_repo.rs:872`）：记录类型为 `image`、内容是外部路径，来源是本机应用或 `CLOUD_MANAGED_IMAGE_SOURCE`。`file`、`video` 的文件列表、本地外部路径、`rich_text` 回退路径都不是候选；旧同步图片路径继续视为不可核对，不发起清理。`attachment_cleanup_paths`（`clipboard_repo.rs:861`）改用同一收集器，本地删除、全局标签删除和留存也只清理受管图片记录的附件。
- 保护引用由 `remaining_references`（`clipboard_repo.rs:990`）扫描全部剩余记录的全部类型，`has_remaining_references`（`clipboard_repo.rs:60`）按规范化目录加文件名判断。其他记录中以受管样式名称或旧短别名出现、无法解析的引用，在同步删除中报错并保留文件，在本地删除中保留文件。
- 打开句柄由 std 的 `OpenOptions` 发出 `CreateFileW`：`dwDesiredAccess = FILE_READ_DATA | FILE_READ_ATTRIBUTES | DELETE`（0x1、0x80、0x10000）；`dwShareMode = FILE_SHARE_READ | FILE_SHARE_DELETE`（0x1、0x4），不含 `FILE_SHARE_WRITE`；`OPEN_EXISTING`；`FILE_FLAG_OPEN_REPARSE_POINT`（0x00200000）。std 在未指定属性时是否附带 `FILE_ATTRIBUTE_NORMAL` 未在本机核对源码，该值只在单独使用时有意义。
- 同一句柄上依次核验（`C/managed_file.rs:279`）：
  1. `GetFileInformationByHandle` 读到的属性不含 `FILE_ATTRIBUTE_REPARSE_POINT`（0x400）和 `FILE_ATTRIBUTE_DIRECTORY`（0x10）；`GetFinalPathNameByHandleW` 的直接父目录等于受管附件目录。打开前 `directory` 还逐级拒绝重解析点，请求路径的父目录须已是该目录。
  2. 句柄的实际文件名等于请求的文件名，并符合 `img_<1..16 位十六进制>.<png|jpg|jpeg|gif|webp|bmp>`（`C/managed_file.rs:5`）。
  3. 首次清理和重试时，卷序列号与文件索引组成的身份须等于登记值（`C/managed_file.rs:128`）。
  4. 经同一句柄读取全部字节，上限取 `C/database.rs:149` 的 72 MiB，做有界解码；由真实图片格式和内容哈希重新生成的名称须与文件名完全一致。规则与 `C/database.rs:305` 的写入和 `C/services/local_image_resource.rs:36` 的读取相同。
  5. 以上全部通过后，经同一句柄调用 `SetFileInformationByHandle`（`FileDispositionInfo`）删除（`C/managed_file.rs:248,308`）。
- 登记前、首次清理和重试共用 `VerifiedAttachment::open`（`C/services/local_image_resource.rs:69`）。登记发生在事务内，行删除已执行但未提交。
- 错误语义：
  - 登记前打开失败且不是文件不存在（占用、拒绝访问、共享冲突），或任一核验失败：返回“待删除历史的受管附件无法核对：文件被占用或已被替换，或图片格式、内容哈希与文件名不符。已停止删除并保留文件，稍后重试。”事务回滚，历史行、回执、待清理记录都不变。
  - 文件已不存在：不登记，删除照常提交。
  - 提交后的首次清理或重试中核验或删除失败：保留文件和待清理记录，返回“历史已删除，附件被占用、身份或内容已变化而无法核对。文件和清理进度都保留，下次收到同一删除时重试。”记录已删除时仍通知界面移除。文件不存在时结束清理。
  - 名称不符合受管图片格式的文件不是候选，保留且不报错，只写标准错误输出，与 r13 一致。

## P2-1 与 P2-2

- `blocked` 名单在 `resolve_head` 之前建立（`P:446`）。`rebuild_head`（`P:676`）在设备历史快照未通过 `checked_snapshot` 时，把请求的设备名登记进名单（`P:704`），`device_blocked`（`P:1986`）同时按规范化标识匹配。首次重建和日志缺失后的第二次重建走同一函数。
- 重建阶段被拒的设备本轮不再拉取操作日志、历史快照和表情快照，历史拉取与表情拉取都保持未完成。r13 只使历史拉取保持未完成。
- `SyncHead` 的 `invalid_history` 字段随之删除，其唯一用途由名单覆盖。
- `put_guarded`（`P:1324`）遇到已有的本机历史快照时改用 `checked_snapshot`（`P:1334`）核对设备标识和历史条目类型。未通过时不写入，返回“已拒绝覆盖，保留原远端文档和本机操作日志。”；外层仍提示“本次没有覆盖设备快照”和“历史快照发布失败”。日志清理只在快照发布成功后进行，本机操作日志因此保留。

## 边界

- 无法核对的受管附件会让该次同步删除持续失败，对应设备的批次不会被确认，直到文件恢复、被移走或用户在本地删除该记录。没有自动跳过，也不会改认新文件。正常写入的受管附件满足读取校验：同步导入在写入前做同一有界解码；本地采集记录若解码失败则按字节计算内容哈希，不会被远端按像素哈希发出的删除选中。因此触发停止的是被外部替换、改写或占用的文件。
- 需要清理附件的同步删除会读取并解码该图片两次（登记前、提交后），期间持有数据库连接锁。大图会延长该次同步并短暂阻塞其他数据库访问。
- `file`、`video`、`rich_text` 记录引用的附件目录内文件不再清理，可能留下无人引用的文件。
- 同一逻辑删除只应用一次。同内容的多条公开记录不会由同一条远端删除全部移除。
- 本机文件名下若已有另一设备的文档或夹带非历史项的文档（包括其他客户端写入的），历史快照发布会持续被拒，需要手动处理远端文件。
- 设备标识一致性检查不能证明远端写入者身份。共享目录、设备头或全局存储故障仍可能影响多个设备。

## 离线构建与打包

PowerShell 7.6.10 设置 `$env:CARGO_NET_OFFLINE = 'true'`。两种模式使用 `cargo +1.100.1 build --locked --offline --release --target x86_64-pc-windows-msvc --manifest-path crates/tiez-gpui/Cargo.toml --bin tiez-gpui`，在两次代码提交之后、工作树干净时运行。

| 模式 | 附加参数 | 退出码 | 错误 | 警告 | Cargo 用时 |
| --- | --- | ---: | ---: | ---: | ---: |
| portable | `--features tiez-core/portable` | 0 | 0 | 0 | 28.90 秒 |
| 默认 | 无 | 0 | 0 | 0 | 0.75 秒（缓存命中） |

默认模式的缓存来自提交前对同一份源码的完整编译：最后一次编辑之后重新编译，用时 28.58 秒，退出码 0、零警告，随后未再改动即提交。

运行 `scripts/build-windows.ps1`，使用 `-Package`、`-MakeNsis` 指定本机 NSIS 3.11，附加 `-ArtifactSuffix performance-round3-r14`。脚本再次离线构建默认版（0.78 秒）并完成打包，退出码 0，用时 19.49 秒。独立 EXE 为 46,234,624 字节，与默认模式的编译单元一致；portable 编译单元为 46,118,400 字节。打包曾运行两次，两次之间没有改动源码或产物，首次输出的控制台记录未保留且安装包为 11,332,689 字节，已删除后重跑，差异原因未核对。以下为重跑产物，留在 Git 忽略目录。

| 仓库相对路径 | 字节数 |
| --- | ---: |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r14-windows-x64-setup.exe` | 11,329,709 |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r14-windows-x64.exe` | 46,234,624 |
| `artifacts/windows/DEPENDENCY-LICENSES-performance-round3-r14.txt` | 4,525,859 |

## 待验收

后续获准后，建议在隔离环境用合成数据复核：同一删除重复到达且无待清理附件时不再选行；更晚的删除仍生效；被替换、被占用或被改写的受管附件使删除停止且文件保留；重放时文件已被其他记录引用则保留文件并结束清理；重建阶段坏快照设备的日志和表情不再拉取；本机文件名下错放文档时拒绝覆盖。安装、回退与真实桌面交互仍待验收。

本轮未执行测试、烟测或 SHA 校验，未启动应用或安装器，未读取真实剪贴板或生产数据库，未修改 `Cargo.toml`、`Cargo.lock`、其他分支或推送远端。

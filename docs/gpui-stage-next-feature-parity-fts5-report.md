# GPUI r15 · 持久化搜索与 WebView2 功能对照

## 交付范围与证据

旧版对照为 `644f19cd`（WebView2 v0.3.13），开发基线为 `345e466`（GPUI r14）。
在独立分支 `codex/gpui-persistent-search-parity` 开发，程序版本沿用 0.4.0。
先只读列举两个版本的目录，读取旧版组件、hooks、命令和仓库实现，再从基线按模块开发、静态自审和提交。
下表中的现状属于源码证据。Windows x64 两种构建均已离线完成，NSIS 已在本地生成。未运行应用或安装器。

- **搜索**可在正常退出后复用完整索引或继续上次回填。启动检查和首次回填在后台进行。磁盘占用、内存及延迟收益均未测量。
- **对外发送**受来源、隐私、版本和用户操作约束。历史 JSON 为明文。局域网传输适用于可信网络，同网设备可访问。
- **更新**允许配置和检查版本。发布者密钥归属和安装器契约仍待确认，两个策略值均为 `false`，当前构建拒绝下载与安装。
- **界面**默认实色，材质需单独开启。未验收透明合成、外部点击、直贴焦点、输入法或多屏显示。

## 逐页对照

旧版设置列按 `src/features/settings/components/groups/*SettingsGroup.tsx` 的十个文件名前缀列出。
GPUI 的设置入口在 [settings.rs](../crates/tiez-gpui/src/settings.rs)，按用途分到设置页、工具菜单和扩展页。
表中的“已有”指 r14 在源码上已有相应能力。

| 原版页面或入口 | `644f19cd` 的行为 | `345e466` 的基础与缺口 | 本轮 GPUI 实现及差异 |
| --- | --- | --- | --- |
| 历史搜索 | 仓库按正文、应用、标签及图片分析字段匹配，另有受保护路径 | 连接内存 FTS5，普通版每次回填，便携版停用 | 两种构建共用独立缓存，主库复核。数据管理可查看本次进度和查询计数，细节见下节 |
| General 常规 | 自启、静默、托盘、Dock、贴边、声音、搜索栏、回顶、表情、标签、方向键 | 已有托盘和自启，部分偏好没有相应控件或行为 | 保留桌面入口，补显示开关、音量与试听、钉住后顶边和左右贴边、展开与临时数字键。箭头在面板内生效，Windows 无 macOS Dock |
| Appearance 外观 | 明暗、语言、主题商店、字号、背景、透明度、边框、来源图标、个性预设 | 已有不透明主题、字号、背景、强调色、圆角和预设 | 简中、繁中、英文界面选项，异步加载本机来源图标，可选原生材质和本地外观 JSON。保留商店 ID，显示默认配色，不执行远程 CSS |
| Clipboard 剪贴板 | 保存与容量、去重、文件与富文本、预览、粘贴后处理、顺序和数字快贴、热键、隐私及遮罩 | 已有基本采集、去重、置顶、粘贴与编辑，配置面不全 | 补数量限制、粘贴方式、顺序队列、数字快贴、按键录入、敏感类型和遮罩。富文本安全预览，粘贴后删除仍需用户确认。仅正常尝试注册 Win+V |
| Advanced 高级 | 全局规则、已安装应用、按应用忽略与清洗、命名及替换 | Core 有策略解析，原生页缺编辑流程 | 逐条增删改、排序、类型选择、程序名或路径匹配、捕获组替换、忽略、全局及来源样本预览。按需读取已注册 EXE 名称，允许手填，无法保证覆盖所有 UWP 应用 |
| Data 数据 | 打开数据目录、变更数据路径、创建和检查备份、安排恢复 | 已接备份恢复，缺目录选择与受限的公开数据交换 | 新增下次普通启动选择、查看与恢复原目录规则，备份恢复绑定原文件和确认信息。新增分页面向公开历史的 JSON、偏好及主题交换，详见下文 |
| DefaultApps 默认程序 | 按类型选择应用，旧命令可定位文件 | 默认程序白名单和受管临时副本已有，缺定位与选用程序 | 卡片菜单定位本机文件，传输会话也可定位。六类内容可按次或按类别询问 Windows。链接和目录沿用系统默认，保留旧程序路径但不执行，不写回外部编辑 |
| Ai 助手 | 模型管理、连通性、三个任务组、语言和思考预算，卡片调用 | 有配置兼容和 OCR，缺助手交互 | 任务、翻译、代拟回复及独立润色、总结。显示实际待发纯文本并确认，支持取消、显示结果、复制或直贴。独立的模型连接检查只发固定问候 |
| Sync 验证码 | 协议、路径、账户、订阅和通知。旧后端可写整条消息到剪贴板与历史 | 保留旧设置，缺运行订阅和前台状态 | 后台订阅、开关、状态、重连、去重和不含正文的通知。只保留最新明确数字验证码，限时一次性输入，不自动改剪贴板 |
| CloudSync 云同步 | WebDAV 账户、间隔、快照、内容分类与手动同步 | 已有 WebDAV、显式 HTTP、附件、表情快照和删除回执 | 保留分类、自动和手动同步。分批读取历史，核对版本与受管附件，设置消息排除密码和删除回执。另有 HTTPS WebDAV 加密文本接力 |
| FileTransfer 文件传输 | 监听、地址、端口、二维码、自动打开目录、自动拷贝、空闲关闭、会话与路径 | 已有接收服务、分片、拖放、二维码等，缺应用内会话闭环 | 增加应用内会话分页、全文复制、设备数、目录及文件选择与发送确认。修复请求头、切换端口、空闲收尾，限制文件发布与下载。沿用可信局域网范围 |
| 更新与关于 | `useAutoUpdate.ts` 通过 Tauri 插件检查、报告下载、安装和重启 | 已有 GPUI 专用签名契约、下载与退出框架，发布门禁关闭 | 增加检查源配置、启动检查、进度、取消、过期清理和确认移交。下载和安装继续受双门禁控制 |
| 主面板、表情与预览 | 卡片操作、富文本快照、表情和收藏 | 已有分高虚拟列表、筛选、拖排、无焦点直贴、收藏网格、图片预览与 OCR | 复用原列表、表情、缩略图、编辑和复制入口。补工具菜单、遮罩、图标、AI、选择器及原生富文本子集，保留点击目标绑定 |

旧版主要取证点还包括 `src/shared/hooks/useHotkeyConfig.ts`、`useAiActions.ts`、`useMqttListener.ts`、
`useAutoUpdate.ts`，以及 `src-tauri/src/app/commands/ai_cmd.rs`、`system_cmd.rs` 的
`open_file_location`、`src-tauri/src/services/mqtt_sub.rs` 和
`src-tauri/src/infrastructure/repository/clipboard_repo.rs`。
原版文件传输的打开入口经 `App.tsx` 切换到 `FileTransferChatView.tsx`，因此 GPUI 也在应用内展示会话。
未引入 Tauri、WebView2、React 或 Vite 构建链。

## 独立 FTS5 的工作方式

实现入口为 [search_index.rs](../crates/tiez-core/src/infrastructure/repository/search_index.rs)，
[tracking.rs](../crates/tiez-core/src/infrastructure/repository/search_index/tracking.rs) 负责变更，
[disk.rs](../crates/tiez-core/src/infrastructure/repository/search_index/disk.rs) 管理恢复与句柄，
[erasure.rs](../crates/tiez-core/src/infrastructure/repository/search_index/erasure.rs) 负责词项及删除材料，
[clipboard_repo.rs](../crates/tiez-core/src/infrastructure/repository/clipboard_repo.rs) 负责最终匹配。

### 文件、主库和隐私

| 对象 | 记录内容与使用条件 |
| --- | --- |
| `clipboard.db` | 仍是历史、标签、设置和同步状态的依据。主连接只安装 TEMP 表、TEMP 触发器和唤醒函数。没有向主库附加持久索引或增加业务表、列、迁移。迁移源文件只放宽了已有留存谓词常量在 crate 内的可见范围 |
| `search-cache/history.fts5` | 实际数据目录下的独立 SQLite 连接。格式 7，`stamp` 保存来源、策略、处理水位、回填游标、就绪状态、留存计数及行数。水位为已处理变更行数，和云同步游标独立 |
| `postings` | 仅索引符合准入条件的正文和来源应用。按 Unicode 字符取三个一组，按 SQLite 默认 LIKE 规则折叠 ASCII 大小写。每个窗口只交给 FTS5 一个带密钥的 HMAC 词项，截取 96 位后编码。使用 `ascii` 分词和 `detail=none`，不保存明文三元组或位置 |
| `erasure` 与 `erase_source` | 对每个已索引 ID，单独以 AES-256-GCM 加密原正文与应用名，ID 参与认证。仅为删除恢复精确旧词项，不依赖主库仍有旧值。词项与密文使用不同密钥。启用 SQLite `secure_delete` 和 FTS5 `secure-delete` |
| `scan` | 未入索引的行只记录 ID 和受保护分类，供原查询合并。ID、分类、大小和重复词项等结构信息可见，缓存并非全文件加密 |
| `search-cache/history.seal` | 正常收尾时用 Windows 当前用户 DPAPI 保护索引密钥及恢复信息。启动先消费这份凭据，活跃期和异常退出后没有可直接沿用的有效标记。换账户或换机时可重建 |

复用 [database.rs](../crates/tiez-core/src/database.rs) 的 `public_history_payload_sql()`。
JSON 标签必须可读，且和 `entry_tags` 双向一致。任一侧有敏感标签，或正文、预览、HTML 带已知密文前缀，均不进入公开词项。
另检查保留标记、隐私开关、类型和自定义规则。正文、预览和 HTML 各限 32 KiB，来源应用限 8 KiB。
超限、空字符等不能安全分词的记录走原查询。未入库会话和隐私待核对内容不参与磁盘分词。
启用新规则后会重新判定缓存准入，不把新规则追溯写成旧记录的标签。

缓存目录由 `managed_file` 检查本地卷、规范父目录、重解析点、文件身份和单链接约束。
Windows 对目录和索引持有防改名或删除的句柄。非预期的 SQLite 旁文件会阻止打开，无法确认时不沿重定向清理。
[备份](../crates/tiez-core/src/services/backup.rs) 只打包主库快照和受管的附件、表情收藏，拒绝缓存路径与不安全别名。
WebDAV、HTTP 同步按历史、设置白名单和受管附件组包，均不枚举搜索缓存。备份恢复后仍需重新核对主库身份。

### 增量、回退与损坏处理

1. **先登记变更。** 恢复处理后、主库初始化前读取文件身份、大小、SQLite 文件头、修改时间和 WAL 状态。
   在采集、标签对齐及扩展写入前装好临时触发器。新增、编辑、换 ID、改标签、单删、清空、留存及云端删除随主事务登记 ID 和修订号。回滚时登记一起回滚。
2. **后台核对。** 启动时先验证之前关闭的索引文件认证值，再交给 SQLite。检查格式、主库身份、策略、结构白名单、计数、水位和 `quick_check(1)`。
   完整索引可接着处理本次变更，部分索引从上次游标续建。封印缺失、损坏、主库不一致或旧 WAL 未收干时，安全移除可确认归属的旧文件并重建。路径异常或锁冲突时保留 SQL 并退避。
3. **及时停止使用旧结果。** 查询记录索引序号，在取得独立 WAL 快照前后复核主连接的 `data_version`、主库修订和策略代次。
   已变更 ID 同时进入公开和受保护候选，再由这次主库快照判定。转敏感或删除后，旧词项不能直接授权返回正文。已删除行没有主库匹配，转敏感行仍按原有受保护搜索规则处理。
4. **异步清理词项。** 优先处理变更。独立事务按旧输入删除词项和材料，需要替换时先刷新 FTS5 删除列表再写入新值。提交后先递增序号，最后按 ID 和修订号一起核销，保留并发新变更。
   主库提交与缓存清理之间存在时间窗，窗口内旧的带密钥词项可能仍在文件中。应用的查询即时复核主库，退出前有未处理变更时不封印旧缓存。不承诺文件系统、备份介质或 SSD 的物理零残留。
5. **切换策略。** 完整索引遇到策略变更时暂停加速，分批检查既有行，只调整准入发生变化的行。未完成的初建、变更配额耗尽或外部写入导致的版本不符会使旧快照失效，必要时重建。无法解析隐私策略时停用加速。
6. **复核查询。** 用 LIKE 关键词中最长的连续字面段取首、中、末最多三个词项求交，原 LIKE 复核，保留 `%`、`_` 语义。标签、OCR、二维码和受保护内容走原分支合并。少于三个连续字符、缓存锁忙、尚未就绪、候选过多或代次变化均回退。
   只读快照暂时无法安全取得时短暂重试，再失败则提示重新搜索。新查询可中止独立旧读，不能打断主写事务。

| 限制 | 触发后的处理 |
| --- | --- |
| 每批最多 96 行、512 KiB 载荷，读取预算参考 8 ms | 按读取时间缩放批量。优先让采集和交互搜索通行，持续繁忙约 150 ms 后尝试最多 8 行。实际耗时取决于 I/O 和调度 |
| 16,384 次未清空的变更配额 | 耗尽时立即停用旧候选，清空跟踪并重建。留存计数按独立的 256 行窗口推进 |
| 4,096 个命中、32,768 个需另查的 ID、1,024 个待处理 ID | 任一超限，直接使用原 SQL，避免向主库传递无界集合 |
| 文件上限 512 MiB，索引页缓存目标 4 MiB，独立读连接页缓存目标 2 MiB | 使用内存回滚日志，不另开持久 WAL。空间耗尽后本进程改用 SQL。页缓存设置不能代表进程总内存上限 |
| Windows 延迟刷新主库修改时间 | 仅在身份、长度和文件头仍一致时，允许用完整主库认证值补充判断。退出时只对不超过 512 MiB 的主库尝试，使用剩余时限的四分之一且至多 900 ms。缺少证据时重建 |

**性能边界。** 干净重启可省去重新分词，但索引文件认证和结构检查仍有随文件增长的后台读取。
大库若文本很长、词项重复少或例外多，可能触及容量或查询阈值。没有 WAL 的环境沿用普通 SQL。
本轮没有吞吐、P95、内存节省或 50 万条重启时间的实测结论。

## 设置、文件和联网契约

### 本地设置与数据交换

- [热键](../crates/tiez-gpui/src/win32/hotkeys.rs)覆盖呼出、显示搜索、首条保留格式、首条纯文本、按采集顺序粘贴、接力发送和取回。保存时用是否填写顺序热键控制顺序模式。录入仅在用户主动进入、前台窗口和焦点均匹配时记录草稿，最长 15 秒，Esc、失焦、切页、收起或退出撤销。先检查格式、保留键、重复和数字键冲突，再尝试注册。保存成功才撤旧组合。系统占用 Win+V 时不改注册表或重启 Explorer。
- 面板获得焦点后可用修饰键加 1–9。钉住并贴边收起时，另行启用的临时全局 Ctrl 或 Alt 数字键只绑定前九项中的完整公开文本，五分钟、展开或列表与设置变化时撤销。禁用贴边不会改变普通窗口的外部点击策略。
- [清洗规则](../crates/tiez-gpui/src/settings/cleanup.rs)支持命名、顺序、匹配、替换和忽略。可在本机输入样本，按来源策略后全局规则预览。采集清洗前后均检查隐私，清洗改变正文时不沿用旧 HTML。遮罩仅影响显示，无法替代敏感标签或加密。来源不明时不再用当前前台进程补成已验证的剪贴板所有者。历史数据中是否曾以旧逻辑推测来源无法追溯。
- [数据位置](../crates/tiez-core/src/startup/location.rs)仅接受可信的本机固定磁盘空目录或已有 TieZ 目录，防止和当前目录相互嵌套。单实例守卫在前，固定目标身份并取得目录锁后复核，之后才允许打开 Core 或恢复。GPUI 用 DPAPI 保存选择，下次普通启动生效。`--data-dir` 和便携目录优先。不热切库，不搬迁或自动合并。旧版回退、跨会话限制见[升级指南](GPUI-UPGRADE.md)。
- [JSON 交换](../crates/tiez-core/src/services/exchange.rs)只使用当前数据目录中的 `exchange/`。只接收由 1 至 64 个英文字母、数字、短横线或下划线构成的文件名，可带 `.json`。核对目录、文件实际路径、链接数和大小，独占暂存，写前和发布前复核后同句柄改名，不覆盖已有文件。**导出文件是明文**，不用于完整恢复。

| 格式 | 约束 |
| --- | --- |
| 历史 `version=1`、`entries[{kind,content}]` | 每页最多 512 条、4 MiB。限通过公开检查的 text、code、url。不接受文件、HTML、ID、标签、来源、置顶或凭据字段。按 ID 递减并提示下一页起点。导入同类去重，当前策略不符、持久化关闭或超留存上限则整批拒绝。新记录标为本地 JSON 导入，无 AI 和云上传资格 |
| 偏好 `version=1`、`settings[{key,value}]` | 最多 32 KiB，逐键白名单及类型、范围检查。不导入账户、网络、隐私、热键、遮罩、背景路径和原生材质开关 |
| 外观 `AppearanceProfile` | 最多 32 KiB，保留原版字段形式及本机材质选择，不载入外部背景路径、远程主题脚本或 CSS。未知字段拒绝 |

### 对外发送和接收

**AI。** [assistant.rs](../crates/tiez-gpui/src/assistant.rs) 使用兼容 OpenAI 的 `chat/completions`，新增模型时总数上限 16 个，旧库读取上限为 64 个。
允许 HTTPS 和本机回环 HTTP，禁用重定向和代理。翻译、任务、代拟回复各选模型，润色和总结使用任务模型。
翻译目标包括中文、英文、日文、德文、法文和中英自动切换，可选思考预算 1,024–8,192。
提示词按原功能区分，代拟回复采用简短克制的表达，未复制旧版全部人设和采样参数。

- 先加载可核实本机进程来源的文本快照，正文最多 10,000 个字符。检查两套标签、密文标记、预览、HTML、内置敏感检测与自定义规则，拒绝未知来源、外部路径、敏感、加密或隐私待核对记录。正 ID 按持久记录核对，负 ID 按当前会话再核对。
- 用户查看纯文本和任务并确认后，发送前、HTTP 取正文时和结果交付前再核对。请求体交付时还要求版本及模型授权有效。并发变更、锁忙可能要求重新选择。取消不能收回已经发送的数据。
- 连接 8 秒、请求 45 秒，响应累计不超过 512 KiB，结果不超过 64 KiB。错误不拼接服务响应或密钥。已保存的模型密钥和 MQTT 凭据由 DPAPI 保护，设置界面仅接收经过筛选的模型和状态信息。连接检查是单独的手动网络请求，可能产生费用。

**MQTT。** [mqtt.rs](../crates/tiez-gpui/src/mqtt.rs) 提供 MQTT、MQTTS、WS、WSS，明文只允许匿名。
使用 rustls 与 WebPKI 根证书集，不沿用跳过证书检查的逻辑。订阅主题前缀及 `/#` 子主题，要求收到对应订阅确认，断线按 5、10、20、40、60 秒封顶重连。
仅处理最多 8 KiB 的 UTF-8 文本或受支持 JSON 字段。忽略保留消息、有歧义的验证码和短时重复。
4–8 位数字只放会话，五分钟内可手动使用一次，替换、重配、断线、退出或到期撤销输入许可。
通知不含验证码。不把整条消息或验证码写入历史库、云端或系统剪贴板。会话代次和扩展排空共同管理断开，优雅断开尝试上限 500 ms。

**云同步、接力与局域网。** 旧 WebDAV/HTTP 同步继续使用既有协议和附件规则。
同步删除按内容类型、哈希版本、内容哈希和删除时间记本机回执。附件只对受管图片核对，分批检查引用，
删除前保持同一文件句柄且不授予 `FILE_SHARE_WRITE`，不能确认时保留文件。读取附件前释放历史写锁。
[接力](../crates/tiez-gpui/src/extensions/relay_protocol.rs)使用 HTTPS WebDAV 和加密消息、回执，发送只接受当前剪贴板和已采集文本、来源与序列一致的公开文本，最多 32 KiB。
便携模式禁用。两端需手动导入相同的 64 字符小写十六进制共享密钥。系统密钥库中的已生成密钥不会回显，分别生成不会自动配对。

[局域网传输](../crates/tiez-gpui/src/extensions/transfer.rs)沿用 HTTP 和 WebSocket。改端口先绑定并保存新值，再撤销旧监听。
上传分片按序，每文件最多 256 MiB，最多 16 个在途上传槽，闲置五分钟过期。手机页面使用 4 MiB 分片。
下载仅公布名称和下载地址，按文件身份、长度和修改时间复核，以拒绝写入和改名的同一打开句柄读取。
接收暂存和发布见 [transfer_file.rs](../crates/tiez-core/src/transfer_file.rs)。设备标识用于展示连接数，未提供配对认证或传输加密。仅应在可信网络开启。

### 窗口、外部打开和材质

- [model.rs](../crates/tiez-gpui/src/model.rs) 的 `submit_paste` 统一处理历史、表情、AI 结果、数字键及新增快捷入口。点击或按键时绑定目标和序列，保留切窗、同窗换框、取消和系统壳限制。仅允许系统资源管理器的 `explorer.exe` 与 `CabinetWClass` 组合等原有安全条件，未用裸 `LAST_ACTIVE_HWND` 补选目标。QQNT、Electron 的窗口内部焦点仍受原生可观察范围限制。
- 保留 `WS_EX_NOACTIVATE`、外部点击收起、托盘三态、拖动与八向缩放、输入法合成和候选窗口豁免。设置、文件选择器及正在编辑状态单独保护。上述均为静态追踪。
- [默认打开](../crates/tiez-core/src/default_open.rs)按 ID 重新解析并复核来源、白名单和附件，阻止把同步文件路径当作本机文件。文本、代码、富文本、图片、普通文件和视频可选系统应用选择器。保留受管临时副本和内置正文编辑，不监视外部文件，也不把改动自动写回历史。
- [预览](../crates/tiez-gpui/src/preview/content.rs)只把与纯文本一致的有限结构转为原生标题、列表和表格。超限或不一致时显示纯文本。没有 WebView DOM、网络图片或脚本执行。
- [原生材质](../crates/tiez-gpui/src/win32/material.rs)在主面板上使用 `DWMWA_SYSTEMBACKDROP_TYPE`。检查锁定的 GPUI 0.3.0 Windows 源码可见，普通 HWND 交换链忽略 alpha，DirectComposition 路径才使用预乘 alpha。以 `WS_EX_NOREDIRECTIONBITMAP`、非 layered、DWM 合成、高对比度和边框圆角结果限制启用。云母及樱花选择主窗口背景，亚克力选择瞬时窗口背景。失败回退实色，不为材质扩展非客户区或重建窗口。系统接受请求仍可能受节电、远程桌面和透明效果设置影响。白边、闪烁和裁切没有实机结论。

## 并发、退出与更新

| 阶段 | 锁、任务和失败处理 |
| --- | --- |
| 界面与操作 | UI 通过消息投递，Host 仅排队。常规写操作在 ops 串行处理。可取消搜索、来源图标、凭据处理、文件、Shell 和网络工作由后台承担。持久 ID 为正，会话 ID 为负，置顶转存后再按原事件替换。业务错误通过 `AppError::Display` 转成中文提示，网络错误不带密钥、响应正文或堆栈 |
| 数据与索引 | 取得目录路径副本后释放目录互斥量。索引后台任务持缓存锁，短时尝试获取主连接以读取策略、修订和变更 ID。文件打开、分词、认证和索引提交在主连接锁外完成。搜索只尝试缓存锁，取得候选后释放再做主库检查。读快照独立，取消旧读不调用写连接的中断接口 |
| 普通退出 | [桌面宿主](../crates/tiez-gpui/src/desktop/mod.rs)暂停采集并关闭新任务准入，先等[扩展](../crates/tiez-gpui/src/extensions/shutdown.rs)的云、传输、OCR 和其他任务，再经 ops 进入 [Core](../crates/tiez-core/src/shutdown.rs) 的采集、对齐、加密及索引收尾。所有阶段使用同一轮请求号和同一个 8 秒期限 |
| 检查点与封印 | 只追平在途变更，不要求补完整库。检查事务状态后尝试 PASSIVE，再以零等待尝试 TRUNCATE 并恢复原等待设置。无脏项、策略与版本一致、检查点完成才可关索引并写恢复标记。普通退出可以保留 WAL 并放弃缓存复用。超时或收尾失败时取消本轮，等待 Core 恢复后重新接收操作，不强杀或放弃在途主写 |
| 更新重启 | 安装前另核对最新配置、当前退出轮次及剩余时间，要求确认完整主库检查点。超时、设置变更、旧回复、签名或文件身份不符均禁止交接。系统调用自身无法保证在固定时间内返回，8 秒是允许退出或安装的共同期限 |

[更新器](../crates/tiez-gpui/src/desktop/updater.rs)默认关闭检查。配置专用 HTTPS 源后可手动检查，或另行启用启动检查。
元数据上限 256 KiB，禁用重定向。未签名说明只显示为文本。下载授权要求 Minisign 签名清单绑定
`tiez-gpui`、版本、目标架构、`gpui-nsis-v1`、HTTPS 下载地址、长度和包签名。包上限 256 MiB，按接收字节报告进度，支持取消。
[暂存文件](../crates/tiez-core/src/services/installer.rs)在校验和改名后由禁止并发写入及删除的句柄固定，
等待安装确认最多 15 分钟。取消或过期按原身份尝试清理。二次确认后复核，排空成功才允许传递父进程 ID 和当前数据目录。

[update-policy.json](../crates/tiez-gpui/update-policy.json) 中
`existing_tauri_key_ownership_confirmed=false`、`gpui_nsis_contract_confirmed=false`。
本轮没有替换信任根、使用私钥、签名或开放生产安装。安装器成功启动也不能证明最终安装和重启成功。

## Windows x64 离线构建与本地打包

程序源码截至 `9db3fb3`，此后的提交仅整理文档。Rust 1.100.1，目标 `x86_64-pc-windows-msvc`，
GPUI 0.3.0、gpui-component 1.0.0。依赖均在离线缓存中可用。两个 Cargo 项目分别保留 manifest 和 lockfile。
Core 使用 rusqlite 的进度回调和 ring 0.17.14。GPUI 新增或直接使用 rumqttc 0.25.1、webpki-roots、bytes、http-body、
chacha20poly1305、uuid、html5ever 及已有 Tokio、Windows 的文件与 Shell 功能。

按以下顺序构建。两种配置共用 Cargo 目标文件名，便携产物在切回默认配置前已单独复制到本轮产物目录。
NSIS 使用默认配置。脚本首轮在沙箱读取 rustc 版本时出现本地管道拒绝访问，获准后用原脚本和相同参数完成，没有跳过工具链检查。
更新安装器随附的升级和授权说明后，以新后缀 `r15-final` 重新打包。下表以这次输出为准，先前后缀 `r15-parity` 的安装器仅为中间产物。

```powershell
$env:CARGO_NET_OFFLINE = 'true'
cargo +1.100.1 build --locked --offline --release --target x86_64-pc-windows-msvc --manifest-path crates/tiez-gpui/Cargo.toml --bin tiez-gpui --features tiez-core/portable
cargo +1.100.1 build --locked --offline --release --target x86_64-pc-windows-msvc --manifest-path crates/tiez-gpui/Cargo.toml --bin tiez-gpui
./scripts/build-windows.ps1 -Package -MakeNsis "$env:LOCALAPPDATA\tauri\NSIS\makensis.exe" -ArtifactSuffix r15-final
```

| 最终命令 | 退出码 | 警告 / 错误 | 记录 |
| --- | ---: | ---: | --- |
| 便携 Release | 0 | 0 / 0 | Cargo 37.25 秒 |
| 默认 Release | 0 | 0 / 0 | Cargo 0.63 秒，复用已有构建 |
| NSIS 打包 | 0 | 0 / 0 | 脚本内默认 Cargo 0.63 秒，MakeNSIS v3.11，LZMA |

以上为 Cargo 输出的构建时间，不能用来比较两种程序的运行性能。NSIS 的 x86-unicode 指安装器引擎，内含应用目标为 Windows x64。

| 相对于独立工作树的文件 | 字节 |
| --- | ---: |
| `artifacts/windows/TieZ-GPUI-0.4.0-r15-final-windows-x64.exe` | 51,332,608 |
| `artifacts/windows/TieZ-GPUI-0.4.0-r15-final-windows-x64-setup.exe` | 12,312,928 |
| `artifacts/windows/TieZ-GPUI-0.4.0-r15-final-portable-windows-x64.zip` | 18,908,018 |
| `artifacts/windows/portable-r15-parity/TieZ-GPUI-0.4.0-r15-parity-portable-windows-x64.exe` | 50,957,824 |
| `artifacts/windows/DEPENDENCY-LICENSES-r15-final.txt` | 4,711,065 |

便携 ZIP 使用本机 .NET 压缩库按清单另行封装。已核对目录项，包括 `TieZ-GPUI-Portable/tiez-gpui.exe`、
空 `data/`、升级指南和五份许可及来源文件。**保留整个目录**。仅传递 `tiez-core/portable` 构建开关不会创建
独立数据目录。将 EXE 单独移出后，如无显式路径或同目录的 `data/`，仍可能按原有规则打开已有数据库。

产物保留在忽略目录，不进入提交。依赖许可汇总中有 528 个包标题（含构建依赖）、17 项本地补充，
含 rumqttc 0.25.1、pharos 0.5.3 和 ws_stream_tungstenite 0.15.0 的原始包声明及可取得的声明。
脚本未列出完全缺少许可文本和补充的条目。部分上游原始 LICENSE、NOTICE 或项目专属版权文字仍缺，
包括 AccessKit 引用的 Chromium 许可。详见[精确版本来源清单](../third-party/licenses/catalog.json)。
汇总成功不代表已完成发布授权审查。

## 静态自审与待实机验收

模块提交前按改动核对了公开准入、查询回退、锁范围、文件身份、连接代次、退出恢复和窗口粘贴目标。
本轮没有运行测试、烟测、应用、安装器、网络服务互通、SHA 校验或性能基准，没有读取生产库和真实系统剪贴板，
没有推送、创建 PR 或发布。以下项目全部待另行授权，不能以编译通过代替。

| 优先级 | 待检查场景 | 应观察的结果 |
| --- | --- | --- |
| P0 | 敏感标签增删改、两份标签不一致、加密、待核对、来源不明、正文与策略在请求中变化 | 主库复核阻断旧公开命中和未经允许的 AI 外发。检查独立缓存旧词项清理、备份和云端隔离、错误与通知不含密钥 |
| P0 | 默认与便携交替、正常与异常退出、续建、损坏或缺失封印、恢复和换库、WAL 占用、重解析点及文件替换 | 不串库、不从未认证索引读结果。回退搜索可用，策略复核后更新，拒绝不安全路径。退出超时不强杀在途写入 |
| P0 | QQNT、Electron、同窗原生编辑框切换、资源管理器、表情、多次快贴、验证码和 AI 结果 | 呼出不抢焦点，目标变化即停，过期或重复验证码不可再用，不破坏更新的剪贴板内容 |
| P0 | 受管图片并发替换和多引用、同步删除重放、过期更新包、无效签名、超时后迟到回复 | 保留未核验附件，删除幂等。未通过发布策略、签名、检查点和当前退出轮次的安装请求均被拦截 |
| P1 | 外部点击、IME 候选、托盘、拖排、文件选择与八向缩放，多屏 DPI、Windows 10/11、高对比度、节电与远程桌面 | 普通面板按约定收起，交互例外稳定，材质失效回退实色。逐边检查圆角白边、底条、右裁切、焦点及拖动闪烁 |
| P1 | 新旧客户端的 WebDAV、HTTP、接力、局域网分片与空闲关闭，MQTT TLS、断线和重配，AI 超时与取消 | 真实互通、失败恢复、设备显示、文件一致、连接收尾及无凭据泄露。确认密钥库和便携限制 |
| P1 | 热键冲突、正则草稿、JSON 上限与非法字段、备份恢复、三语显示、富文本和系统应用选择器 | 冲突保留旧键，导入拒绝越界且不覆盖，复核语言与布局。部分动态提示和错误仍为中文 |
| 性能 | 另行确认后仅用完全隔离临时目录和 12k、100k、500k 合成数据 | 比较冷启动、干净重启、部分续建、查询正确性与 P50/P95、采集 P95、内存、缓存大小、WAL 增长、退出耗时。记录复用、回退及达到容量上限的比例 |

## 本地提交清单

共 58 项，按 `345e466` 之后的提交顺序列出。最后一项为本报告自身，用主题标识，避免在文件中自引用尚未生成的提交号。

```text
f9ecb88 feat(search): persist isolated FTS5 candidates across clean restarts
715d244 feat(hotkeys): reserve configurable shortcuts and bind guarded pastes
aaf04c3 feat(settings): edit and preview bounded cleanup and privacy policies
49c4aec feat(data): exchange bounded public text and portable preferences as local JSON
a0711d4 feat(panel): restore list preferences, numeric paste and audio feedback
b98d85d feat(shell): locate validated history and transfer files in Explorer
a77f29c feat(assistant): confirm privacy-checked requests and guard result paste
467d286 feat(mqtt): supervise subscriptions and type short-lived codes into guarded targets
6823f9e feat(theme): opt into guarded DWM materials and exchange local appearance profiles
ef2e546 feat(updates): bind cancellable signed downloads to the current exit barrier
73e62a1 fix(search): erase old postings securely and bound dirty tracking
6364985 docs(licenses): retain exact MQTT package declarations and standard terms
b83a359 fix(data): reject ambiguous sources and redirected backup inputs
662fd7c feat(panel): mask sensitive previews and preserve display preferences
23d6746 feat(panel): load verified local source icons off the UI thread
c16c94d fix(search): protect persisted trigrams and invalidate overflow snapshots
072dffc fix(assistant): recheck disclosure at upload and surface model status
6a30c7c fix(mqtt): bind one-shot code input to the live session and target
97b0040 feat(relay): restore guarded WebDAV clipboard shortcuts and receipts
54ae194 fix(search): authenticate the closed index before resuming saved candidates
704d10e perf(search): move cold scans and backfill off the history writer
d7cad7d feat(storage): choose a guarded GPUI data directory for the next launch
fd35a98 feat(settings): preview source filters and exchange safe display and sound options
811ccaf fix(assistant): invalidate delayed disclosures on history or model changes
29c05ef fix(backup): bind restore approval and isolate snapshot writes
8a884df perf(search): avoid duplicate index scans and bound checkpoint waits
f7cbed4 fix(storage): keep derived data and staging on local volumes
11a56c2 feat(panel): dock pinned panels with bounded public text shortcuts
ae774d6 fix(search): verify the checkpoint image when Windows finalizes timestamps late
ab15cf0 perf(search): verify candidates on an independent WAL snapshot
b7a3a0c feat(preview): render bounded text and tables from verified rich entries
25dd265 feat(shell): offer an opt-in Windows app chooser for validated files
1550364 fix(mqtt): consume codes once and revoke them before disconnect
44a0dcd fix(core): release directory and credential locks before external work
0bb53f0 fix(settings): isolate credentials and exclude sync receipts from panel refreshes
6fae61c perf(search): read changed rows and retention windows outside the writer lock
1fdf743 feat(search): show local index progress and service changes during sustained use
f6f7117 fix(capture): discard stale rich formats when cleanup changes text
a478f9b feat(settings): edit ordered application rules and preview privacy locally
3c32c44 feat(i18n): restore display language choices across the panel and tray
27b77a9 feat(panel): expose tools and guard selection while the menu is open
3367df6 fix(data): keep staged exports private and recheck history outside the writer lock
fe252e7 fix(mqtt): revoke consumed code permits on disconnect and replacement
c0f785b fix(storage): verify attachment removals outside the history writer
29467f4 perf(capture): prepare managed images before taking the writer lock
e141a7e fix(errors): translate storage and clipboard failures without exposing diagnostics
cca0bfb perf(search): cancel superseded WAL reads without delaying paste operations
63809c1 fix(privacy): keep foreground hints out of verified clipboard origins
47cf354 perf(sync): page public history and release the writer before attachment reads
d2f88df fix(settings): explain the local scope of imported JSON history
cbd4f05 feat(settings): choose registered program names for source rules on demand
cff75c8 feat(hotkeys): capture a focused shortcut draft with bounded lifetime
d2e2883 fix(transfer): preserve live ports on failure and drain idle clients
3481bbe fix(transfer): stage uploads privately and bind downloads to selected files
9db3fb3 feat(transfer): open native chat and confirm files before sharing
730f908 docs(gpui): describe cache reuse and native feature boundaries
ad631ca docs(packaging): clarify portable storage and MQTT license provenance
        docs(gpui): record search recovery and WebView2 parity evidence
```

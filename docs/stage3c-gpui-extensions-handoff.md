# 阶段 3C 交接：GPUI 扩展（云同步、文件传输、表情、OCR）

> 本文件记录 3C 来源分支。三线集成后的退出接线、恢复接口、共用截止时间与补充修正见
> [阶段 3 集成交接](stage3-integration-report.md)；下述“未接入 3A”描述仅指来源提交。

日期：2026-12-20。工作区分支只做了本地提交。本文件记录接线，不记录运行结果。`cargo +1.100.1 check` 的结论以提交说明和 worker 报告为准。程序没有启动，没有连真实 WebDAV，没有绑定端口，没有打开系统密钥库，没有读写用户的生产数据库。

## 1. 公共入口

只通过 `crates/tiez-gpui/src/extensions/mod.rs` 进入四条业务线：

| 类型 | 作用 |
|---|---|
| `Lane` | `Cloud` / `Transfer` / `Emoji` / `Ocr`。打开时盖住历史列表，搜索栏保留。 |
| `Field` | 各表单共用的一个草稿输入框。`setting_key()` 为 `None` 的四项不是设置：发给手机的文字、文件路径、收藏图片路径、接力密钥。 |
| `Request` | UI 投递给 ops 线程的全部扩展动作。 |
| `Reply` | `hint`、`reload_history`，以及可选的云状态、传输状态、收藏路径、OCR 快照。 |
| `Hub` | 面板持有的扩展状态。`ingest` 读设置，`apply` 收回复。 |
| `perform` | ops 线程上的唯一分发函数。 |
| `render_lane` | 唯一绘制函数。 |
| `arm_background` | 由 `Request::Boot` 调用一次，之后每 5 秒把 `Request::Pulse` 送回 ops 通道。退出请求之后不再投递。 |
| `cloud_apply_active` / `request_cloud_soon` | 同步回声防护，以及“下次 pulse 不必等满间隔”。 |
| `shutdown` | 给 3A 的退出排空。本分支不主动调用它。 |

`cloud`、`transfer`、`emoji`、`ocr`、`relay`、`view` 互不调用业务。`cloud_protocol` 只由 `cloud` 调用。表情收藏保存成功后，入口会 `request_soon` 再 `pulse` 一次，这样在自动同步开启时不必再等满间隔。除此之外，模块之间没有直接调用。`relay` 只在用户明确查询、生成、写入、清除或迁入时由入口调用。Boot 和 Pulse 不打开密钥库。

主面板只做这些事：

- 搜索栏芯片：`云`、`传`、`表情`（`app.emoji_panel_enabled=false` 时不显示表情）、`识别`。
- 图片卡片元信息上的「识别文字」。卡片右侧仍是原来的四个按钮。
- `Esc` 先关扩展页，再关浮层，再清搜索。
- 扩展页打开时 `Enter` 只提交草稿；没有草稿则什么也不做，不会粘贴当前剪贴板条目。
- 打开扩展页时清掉详情、标签和清空确认浮层。

## 2. 线程

与阶段 2 相同。UI 不碰 `Core`。`OpRequest::Ext` 在 `tiez-gpui-ops` 线程执行。粘贴和 OCR 用进程级 Tokio 运行时 `block_on`。`Host::publish` 仍然只入队。

`Request::Boot` 在第一次 `GetSettings` 回复之后发出，且 `--smoke` 不发。因此 `cargo check` 和冒烟都不会按设置去连云或监听端口。默认 `cloud_sync_enabled` 与 `file_server_enabled` 都是 false。

一次云同步会占住这条 ops 线程，最长约 45 秒（HTTP 超时）。这段时间里置顶、删除、粘贴等请求会在通道里排队。这是单连接所有者的代价，不是另开了一条数据库线程。传输监听在 Tokio 任务上；绑定端口的短等待仍在 ops 线程，而且只在用户打开接收服务或 Boot 看到 `file_server_enabled=true` 时发生。Pulse 会取走空闲关闭提示，但不会打开密钥库。

## 2.1 退出时先排空扩展写入

3A 要启动 Core 写入屏障之前，按这个顺序调用 `crates/tiez-gpui/src/extensions/shutdown.rs`。调用方是 3A 的退出线程，不是 GPUI 界面线程。`wait_for_drain` 会睡在调用它的线程上。界面线程只可以调用 `poll_drain`，它只读原子计数。

1. `begin_shutdown()`。只把「停止接收」置位，立刻返回。已经开始的云同步、OCR 和传输写入继续跑完。这里没有取消函数。
2. 退出线程调用 `wait_for_drain(EXIT_DRAIN_TIMEOUT)`。`EXIT_DRAIN_TIMEOUT` 是 8 秒，和 3A 的退出恢复时间相同。
3. 得到 `DrainOutcome::Ready` 时，在途计数已经是 0。这时 3A 才可以启动 Core 写入屏障。
4. 得到 `DrainOutcome::StillRunning(snapshot)` 时，恢复路径不得把它当成成功，也不得取消底层的同步、识别或传输调用。屏障不要启动。`snapshot.ready_for_core_barrier()` 在这种结果里是 false。进程可以继续留着这些调用，直到它们自己结束。

`perform` 在置位之后直接拒绝新的扩展请求，提示「扩展宿主正在退出，已拒绝新的云同步、识别和传输任务」。5 秒脉冲也不再入队。传输接受循环看到置位后退出，不再 `spawn` 新连接，也不 `abort` 已经在跑的连接。已经接受的连接把整段处理和随后的剪贴板收尾记在传输计数里。空闲关闭若在置位前触发，仍会写 `file_server_enabled`，这次写入计入传输计数。置位之后的退出不再为了自己写这条设置。

计数分四路：`cloud`（脉冲、立即同步、会顺带同步的表情收藏变更）、`ocr`、`transfer`（传输请求和已经在跑的接收），`other`（其余设置、粘贴和接力密钥）。同一数据库只运行一个主机。这个接口没有在退出路径上被调用过，编译检查也不会走到 8 秒等待。

## 3. 云同步

实现在 `extensions/cloud.rs`（回声防护和应用）和 `extensions/cloud_protocol.rs`（线协议）。旧 Tauri 客户端没有改。React 设置里 HTTP 提供商仍是注释，Tauri `get_config` 仍强制 WebDAV。

提供商：

- `cloud_sync_webdav_url` 非空时只用 WebDAV，即使 `cloud_sync_provider=http`。
- 没有 WebDAV 地址、`cloud_sync_provider` 恰好是 `http`、且 `cloud_sync_server` 非空时，才 `POST {server}/api/v1/clipboard/sync`。请求体是 `device_id`、`cursor`、`entries`，密钥非空时带 Bearer `cloud_sync_api_key`。响应只接受 `cursor` 和 `entries`。
- 没有 WebDAV 地址且提供商不是 `http` 时，沿用旧客户端的回退：把 `cloud_sync_server` 当成 WebDAV 根。不要把这种配置理解成 HTTP。

WebDAV 路径与旧客户端相同：`{base}/devices`、`settings`、`ops`、`blobs`、`head.json`。默认 base 是 `tiez-sync`。操作日志文件名是 `{device}__{seq:020}.json`，每批最多 400 条。附件是 `{blobs}/{hash前两位}/{kind}_{sha256}.blob`，`kind` 为 `image`、`content` 或 `html`。图片在上传操作日志前外置；正文超过 12KB、HTML 超过 24KB 同样外置。设备快照仍带完整正文字段，不把附件哈希当成快照正文。

写入门：`PUT` 之前先 `GET`。404、409 或空白正文可以新建。JSON 不完整、根对象缺必要字段、字段类型不符，或出现已知名单以外的键时，不 `PUT`、不 `DELETE`，状态记为异常。名单是旧结构里的字段：快照 `device_id`、`updated_at`、`latest_op_seq`、`entries`；条目含 `content_blob_hash` 和 `html_blob_hash`；`head.json` 只有 `updated_at` 和 `devices`。设置快照里的值必须全是字符串，并且排除身份、接力密钥、表情收藏、窗口几何和全部 `cloud_sync_*` 记账键。

不完整条目不插入，也不当删除处理。附件下载失败则这一批不合并、不推进该设备游标。哈希对不上或哈希格式无效的条目跳过。图片只从 `attachments` 和 `emoji_favorites` 读取，且不超过 8MB；读不出的图片不进入快照，本次也不覆盖设备快照。

`app.anon_id` 必须能按旧规则收成 8 或 9 位十六进制。空值或无法归一就停止，不生成 uuid，不读机器码，不清 `cloud_sync_local_index`。能归一但和原值不同时，只把设置改成短身份，不删索引。这和 Tauri 在迁移身份时清空索引不同。

本地表 `cloud_sync_tombstones` 或 `cloud_sync_local_index` 不存在时停止 WebDAV，不另建表。HTTP 不要求索引表，但仍要求删除记录表。

游标键沿用 `cloud_sync_webdav_local_seq`、`cloud_sync_webdav_op_cursor_map`、`cloud_sync_webdav_blob_cache`、三次快照/重建时间、`cloud_sync_settings_applied_at` 和 `cloud_sync_cursor`。快照间隔用 `cloud_sync_snapshot_interval_min`（5–1440 分钟，默认 720）。手动同步强制一轮快照。成功的 WebDAV 轮次也会把 `cloud_sync_cursor` 写成当前毫秒，与旧客户端相同。

回声防护没变：`APPLYING` 只在真正应用非空批次时置位，代数匹配才清除。`unchanged` 不覆盖状态、不清防护。单库只运行一个主机；两个进程会各自同步。界面和错误文案都写了这句话。

和旧客户端的差异，不能当成已经互通：

- 不读机器码，因此空的 `app.anon_id` 不能自己变成旧客户端的设备号。
- 身份迁移不清本地索引。
- 富文本图片地址用字符串扫描改写，不是旧代码里的正则。
- 图片附件拉下来后仍以 data URL 交给 `process_new_entry`，不先写成旧客户端那种历史路径。
- 拉操作日志一轮最多 2000 批，其余留到下一轮。
- 自己的操作日志只在快照和 `head.json` 都成功发布、且该文件本身通过字段门之后才删除。
- PROPFIND 仍只抠 `href>`。MKCOL 仍把 200/201/204/301/405/409 当成目录已在。
- 一次同步占住 ops 线程。单次 HTTP 超时 45 秒，失败最多重试 3 次，所以大库会比 45 秒更久。
- 没有和正在运行的 Tauri 或 WebDAV 服务对过。编译通过不是互通。

## 4. 文件传输

默认端口 12345，`file_server_enabled` 默认 false。Boot 时若设置为 true 才绑定。绑定从配置端口起，最多再试 20 个。`cargo check` 不执行 Boot，因此不会监听。

页面路径：`/`、`/poll`、`/upload`、`/send_text`、`/send-text`、`/download/{token}`、`OPTIONS`、`/ws`、`/upload_chunk`、`/upload-chunk`。`/ws` 完成握手后接受 `{"type":"identity","device_id","device_name"}`，并广播 `{"type":"devices_update","devices":[{"id","name","last_seen"}]}`。分片请求带 `metadata` 以及 `data` 或 `file`，按到达顺序追加到 `.tmp_{upload_id}`，最后一片改名为 `{毫秒时间戳}_{文件名}`。

收到的文字或文件，仅当 `file_transfer_auto_copy` 为 true 时进入历史。文本用 `process_new_entry`，再在当前 Tokio 句柄上 `spawn` `set_plain_text_from_app`。文件同样入库，并 `spawn` `prepare_clipboard_payload`，以便监听器的回声哈希被设上。这里不能 `block_on`，因为接收循环已经在运行时里。接收路径上的同步数据库调用跑在 Tokio 工作线程上，和 ops 线程抢同一把 SQLite 锁。

`file_transfer_auto_open` 为 true 时，对保存目录的父文件夹执行 `explorer`。这只在真正收到文件时发生。

`file_transfer_auto_close` 为 true 时，接收循环大约每 400 毫秒看一次活动时间。轮询、整文件上传、文字、下载、WebSocket 和分片都会刷新它。满 5 分钟没有这些活动就停止监听，端口记为 0，把 `file_server_enabled` 写成 false。下一轮 Pulse 把「5分钟无传输，接收服务已关闭」交给界面。原版 `update_activity` 只写时间戳。这个关闭只存在于 GPUI。

本机地址用 UDP `connect` 到 `192.0.2.1:9` 选择出口 IPv4，不发送业务数据。失败则 `127.0.0.1`。

手机页的二维码由 `qrcode` 在界面里生成。轮询脚本只把最新一批消息画进页面。发出的文字和文件只进聊天记录，不粘贴。单请求正文上限 32MB，消息最多 300 条。WebSocket 单帧上限 64KB。客户端帧必须带掩码，服务端帧不带掩码。握手用 SHA-1 摘要，只服务协议，不是构建校验。

拖放只作用在「发给手机的文件路径」和「要收藏的图片路径」。放下后填入第一个路径，并提示「已填入路径，按 Enter 才会读取或发送」。不读文件字节，不自动发送，不打开系统文件框。

同一数据库只运行一个主机。两个进程会抢同一个端口，也会各自写接收目录。

和旧传输实现的差异，不能当成已经互通：

- WebSocket 是手写 TCP，不是 axum。没有 `online-devices-updated` 事件。
- `upload_id` 只允许 1 到 80 位字母、数字、减号和下划线。总片数是 1 到 1024。声明大小和已写入字节都不超过 256MB。超限的一片不追加，失败的字节也不计入累计。
- 分片按到达顺序追加，不按 `chunk_index` 定位。文件名只保留最后一段。最终名字用毫秒时间戳。
- 分片 `content_type` 以 `image/` 或 `video/` 开头时，记录类型跟它；否则按扩展名。整文件上传仍只按扩展名。
- 空闲关闭只在 GPUI。监听套接字随任务结束才释放，紧接着再开可能用到后面的端口。
- 没有和正在运行的手机页或 Tauri 对过。编译通过不是互通。

### 接力密钥

服务名 `com.tiez.clipboard-relay`，账户 `shared-key-v1`。值必须是 64 位小写十六进制。写入后立刻读回核对。生成用 `getrandom` 取 32 字节再编码。界面、日志和 `Debug` 都不包含密钥；`Request::RelayStore` 的调试输出只写 `RelaySecret`。

只有用户点「查询密钥」「生成密钥」「清除密钥」「迁入旧密钥」，或在接力密钥行按 Enter，ops 线程才打开密钥库。Boot 和 Pulse 不打开。数据目录与可执行文件旁的 `data` 路径相等时拒绝，提示「便携数据目录不支持剪贴板接力安全密钥」。比较前不规范化路径。GPUI 没有 portable 编译特性。

迁入读取 `clipboard_relay_shared_key`。密钥库已有值时不覆盖，然后删除这一设置行。写入失败时保留设置行。密钥不进 SQLite，不进云快照，不进日志。

和旧客户端的差异：Tauri 在启动时自动迁入，GPUI 不自动迁。编译检查没有调用密钥库，也没有和 Windows 凭据管理器对过。

## 5. 表情

数据仍是 `{data_dir}/emoji_favorites/` 和 `app.emoji_favorites`。分组来自仓库里的 `public/emoji-data.json`（`include_str!`）。文字点击走 `paste_text_directly`，收藏图片转 data URL 后走 `paste_content_transiently`。页签键是 `app.emoji_panel_tab`。关闭 `app.emoji_panel_enabled` 会藏起搜索栏上的表情入口。

## 6. OCR

`Request::Ocr` 在 ops 线程上 `block_on(analyze_image_entry)`。结果面板有识别文字、逐条二维码、复制、重新识别。复制走 `set_plain_text_from_app`，不粘贴。没有选中图片时提示「请选择图片」。敏感图片是否落库由 `tiez-core` 决定；界面在 `persisted=false` 时提示不会保存。

## 7. 不要动的边界

未改 `src/`、`src-tauri/`、`crates/tiez-core` 的源码，也未改根目录 `rust-toolchain.toml`。GPUI 自己的工具链仍是 `crates/tiez-gpui/rust-toolchain.toml` 里的 1.100.1。依赖只加在 `crates/tiez-gpui/Cargo.toml`：`serde`、`serde_json`、`reqwest`（rustls，无 blocking）、`rusqlite`（bundled）、`qrcode`、`urlencoding`、`sha2`（附件内容哈希，不是构建校验）、`sha1`（WebSocket 握手摘要，不是构建校验）、`getrandom` 0.2、`keyring` 4.1.5 且只开 `v1`。不再用 `uuid` 生成设备号。Tokio 有 `net`、`io-util`、`sync`、`macros`。

检查命令只有在 `crates/tiez-gpui` 目录执行的 `cargo +1.100.1 check`。退出排空这轮检查结束时退出码为 0，输出里没有警告。没有测试、没有 `--smoke`、没有启动 exe、没有绑定端口、没有打开密钥库、没有 GitNexus。编译通过不等于同步、监听、粘贴、识别、空闲关闭、接力密钥或 8 秒退出排空已经在桌面上跑通。

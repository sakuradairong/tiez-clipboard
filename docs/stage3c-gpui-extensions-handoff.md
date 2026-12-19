# 阶段 3C 交接：GPUI 扩展（云同步、文件传输、表情、OCR）

日期：2026-12-20。工作区分支只做了本地提交。本文件记录接线，不记录运行结果。`cargo +1.100.1 check` 的结论以提交说明和 worker 报告为准。程序没有启动，没有连真实 WebDAV，没有绑定端口，没有读写用户的生产数据库。

## 1. 公共入口

只通过 `crates/tiez-gpui/src/extensions/mod.rs` 进入四条业务线：

| 类型 | 作用 |
|---|---|
| `Lane` | `Cloud` / `Transfer` / `Emoji` / `Ocr`。打开时盖住历史列表，搜索栏保留。 |
| `Field` | 各表单共用的一个草稿输入框。`setting_key()` 为 `None` 的三项不是设置：发给手机的文字、文件路径、收藏图片路径。 |
| `Request` | UI 投递给 ops 线程的全部扩展动作。 |
| `Reply` | `hint`、`reload_history`，以及可选的云状态、传输状态、收藏路径、OCR 快照。 |
| `Hub` | 面板持有的扩展状态。`ingest` 读设置，`apply` 收回复。 |
| `perform` | ops 线程上的唯一分发函数。 |
| `render_lane` | 唯一绘制函数。 |
| `arm_background` | 由 `Request::Boot` 调用一次，之后每 5 秒把 `Request::Pulse` 送回 ops 通道。 |
| `cloud_apply_active` / `request_cloud_soon` | 同步回声防护，以及“下次 pulse 不必等满间隔”。 |

`cloud`、`transfer`、`emoji`、`ocr`、`view` 互不调用业务。表情收藏保存成功后，入口会 `request_soon` 再 `pulse` 一次，这样在自动同步开启时不必再等满间隔。除此之外，模块之间没有直接调用。

主面板只做这些事：

- 搜索栏芯片：`云`、`传`、`表情`（`app.emoji_panel_enabled=false` 时不显示表情）、`识别`。
- 图片卡片元信息上的「识别文字」。卡片右侧仍是原来的四个按钮。
- `Esc` 先关扩展页，再关浮层，再清搜索。
- 扩展页打开时 `Enter` 只提交草稿；没有草稿则什么也不做，不会粘贴当前剪贴板条目。
- 打开扩展页时清掉详情、标签和清空确认浮层。

## 2. 线程

与阶段 2 相同。UI 不碰 `Core`。`OpRequest::Ext` 在 `tiez-gpui-ops` 线程执行。粘贴和 OCR 用进程级 Tokio 运行时 `block_on`。`Host::publish` 仍然只入队。

`Request::Boot` 在第一次 `GetSettings` 回复之后发出，且 `--smoke` 不发。因此 `cargo check` 和冒烟都不会按设置去连云或监听端口。默认 `cloud_sync_enabled` 与 `file_server_enabled` 都是 false。

一次云同步会占住这条 ops 线程，最长约 45 秒（HTTP 超时）。这段时间里置顶、删除、粘贴等请求会在通道里排队。这是单连接所有者的代价，不是另开了一条数据库线程。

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

默认端口 12345，`file_server_enabled` 默认 false。Boot 时若设置为 true 才绑定。绑定从配置端口起，最多再试 20 个，不是扫完整段端口。

页面路径：`/`、`/poll`、`/upload`、`/send_text`、`/send-text`、`/download/{token}`、`OPTIONS`。`/ws`、`/upload_chunk`、`/upload-chunk` 返回 501。

收到的文字或文件，仅当 `file_transfer_auto_copy` 为 true 时进入历史。文本用 `process_new_entry`，再在当前 Tokio 句柄上 `spawn` `set_plain_text_from_app`。文件同样入库，并 `spawn` `prepare_clipboard_payload`，以便监听器的回声哈希被设上。这里不能 `block_on`，因为接收循环已经在运行时里。接收路径上的同步数据库调用跑在 Tokio 工作线程上，和 ops 线程抢同一把 SQLite 锁。

`file_transfer_auto_open` 为 true 时，对保存目录的父文件夹执行 `explorer`。这只在真正收到文件时发生。

`file_transfer_auto_close` 会通过 `set_file_server_auto_close` 写入设置并更新内存原子。Tauri 里 `update_activity` 只记下时间，没有读取它的空闲退出逻辑。GPUI 不另做 10 分钟看门狗，因此这个开关不会把服务关掉。

本机地址用 UDP `connect` 到 `192.0.2.1:9` 选择出口 IPv4，不发送业务数据。失败则 `127.0.0.1`。

手机页的二维码由 `qrcode` 在界面里生成。轮询脚本只把最新一批消息画进页面，不是完整历史。发出的文字和文件只进聊天记录，不粘贴。正文上限 32MB，消息最多 300 条。拖放和系统文件对话框没有做，发送文件要填路径。

## 5. 表情

数据仍是 `{data_dir}/emoji_favorites/` 和 `app.emoji_favorites`。分组来自仓库里的 `public/emoji-data.json`（`include_str!`）。文字点击走 `paste_text_directly`，收藏图片转 data URL 后走 `paste_content_transiently`。页签键是 `app.emoji_panel_tab`。关闭 `app.emoji_panel_enabled` 会藏起搜索栏上的表情入口。

## 6. OCR

`Request::Ocr` 在 ops 线程上 `block_on(analyze_image_entry)`。结果面板有识别文字、逐条二维码、复制、重新识别。复制走 `set_plain_text_from_app`，不粘贴。没有选中图片时提示「请选择图片」。敏感图片是否落库由 `tiez-core` 决定；界面在 `persisted=false` 时提示不会保存。

## 7. 不要动的边界

未改 `src/`、`src-tauri/`、`crates/tiez-core` 的源码，也未改根目录 `rust-toolchain.toml`。GPUI 自己的工具链仍是 `crates/tiez-gpui/rust-toolchain.toml` 里的 1.100.1。依赖只加在 `crates/tiez-gpui/Cargo.toml`：`serde`、`serde_json`、`reqwest`（rustls，无 blocking）、`rusqlite`（bundled）、`qrcode`、`urlencoding`、`sha2`（附件内容哈希，不是构建校验）。不再用 `uuid` 生成设备号。Tokio 有 `net`、`io-util`、`sync`。

检查命令只有在 `crates/tiez-gpui` 目录执行的 `cargo +1.100.1 check`。这次检查结束时退出码为 0，输出里没有警告。没有测试、没有 `--smoke`、没有启动 exe、没有 GitNexus。编译通过不等于同步、监听、粘贴或识别已经在桌面上跑通。

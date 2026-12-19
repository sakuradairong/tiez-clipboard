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

对齐当前 Tauri 客户端：**没有 HTTP 提供商开关**，只读 WebDAV 设置。

已做：

- 设置键沿用 `cloud_sync_enabled`、`cloud_sync_auto`、`cloud_sync_webdav_url`、`cloud_sync_webdav_username`、`cloud_sync_webdav_password`（空则回退 `cloud_sync_api_key`）、`cloud_sync_webdav_base_path`（默认 `tiez-sync`）、`cloud_sync_interval_sec`（5–3600，默认 120）、`cloud_sync_content_prefs`。
- `app.anon_id` 为空时写一个 uuid v4，不读机器码。
- `PUT {base}/devices/{device_id}.json`，正文是 `device_id`、`updated_at`、`latest_op_seq`、`entries`。
- `PROPFIND` Depth 1 列出其他 `*.json`，最多 24 个设备，本地快照最多 500 条。
- 合并走 `process_new_entry`，删除走内容哈希查询后 `core.delete`。敏感标签条目不上传。
- 图片只有已经是 data URL，或文件位于应用数据目录内且不超过 8MB，才会内联。其他路径的剪贴板图片不会进快照。
- 表情收藏以 `content_type=emoji_sync` 放进同一份快照。
- 应用远程变更时置 `APPLYING`。代数与回复一起回到 UI；只有代数仍是最新一次应用时才清除。因此远程写入触发的 `SyncRequested` 不会再开一轮同步。
- 本地变更的 `SyncRequested` 会 `request_soon`。自动同步开启时，下一次 pulse 不等满间隔。自动同步关闭时该标志被丢掉，与 Tauri `request_cloud_sync` 一致。
- 「立即同步」不看间隔，也不看自动同步开关，但必须已启用且 WebDAV 地址非空。

未做，不要当成已经互通：

- HTTP API、操作日志批次、blob 侧车、`head.json`、设置快照。
- 不写 `cloud_sync_cursor`，也不写 Tauri 的 WebDAV 游标或 blob 缓存键。
- `cloud_sync_snapshot_interval_min` 只解析并保存，供原版客户端。本主机的自动周期是间隔秒数，因为这里没有操作日志。
- 剪贴板接力共享密钥仍在 Tauri 的系统密钥库，GPUI 没有这块界面。
- PROPFIND 只从 `href>` 里抠 `.json` 文件名，不是完整 XML 解析。
- MKCOL 把 200/201/204/301/405/409 当成目录已存在。目录是否真的建出来没有跑过。
- 同一条图片若哈希和正文都对不上，仍可能重复插入。
- 没有和正在运行的 Tauri 客户端对过快照。两个进程同时打开同一数据库会各做一轮同步。只运行一个主机。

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

未改 `src/`、`src-tauri/`、`crates/tiez-core` 的源码，也未改根目录 `rust-toolchain.toml`。GPUI 自己的工具链仍是 `crates/tiez-gpui/rust-toolchain.toml` 里的 1.100.1。新增依赖只在 `crates/tiez-gpui/Cargo.toml`：`serde`、`serde_json`、`reqwest`（rustls，无 blocking）、`rusqlite`（bundled）、`qrcode`、`urlencoding`、`uuid`。Tokio 增加了 `net`、`io-util`、`sync`。

检查命令只有在 `crates/tiez-gpui` 目录执行的 `cargo +1.100.1 check`。这次检查结束时退出码为 0，输出里没有警告。没有测试、没有 `--smoke`、没有启动 exe、没有 GitNexus。编译通过不等于同步、监听、粘贴或识别已经在桌面上跑通。

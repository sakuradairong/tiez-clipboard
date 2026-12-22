# GPUI 第三轮 Astra 复审收口交付

基线为 `f725b3e`，本轮生产提交为 `1edda0c09ee42da4df5c42a7c923db7f67025c65`。下列是源码变更、离线编译与本地打包结果，等待 Astra 静态复审及实机验收。

## 复审条目

| Astra 编号 | 提交 | 关键文件与符号 | 行为与边界 |
| --- | --- | --- | --- |
| A · P0 | `a788fab994e982ecb5917144e6f37081c40dc196`、`1edda0c09ee42da4df5c42a7c923db7f67025c65` | `crates/tiez-gpui/src/model.rs` `list_shortcuts_enabled`、`open_delete_for`、`confirm_delete`、`detail_thumbnail`；`crates/tiez-gpui/src/ui.rs` `render_confirm_delete`、`render_detail_overlay`；`crates/tiez-core/src/panel.rs` `delete_confirmed`、`DetailSnapshot::open_image`；`crates/tiez-gpui/src/thumbnails.rs` `decode_detail` | 弹层或菜单打开时暂停底层行快捷键。删除展示条目 ID 和摘要，提交前核对展示目标，执行时在数据库事务或会话锁下核对版本。详情图使用快照的已核验句柄。关闭弹层即失效打开令牌并取消在途读取。 |
| D · P0 | `1edda0c09ee42da4df5c42a7c923db7f67025c65` | `crates/tiez-gpui/src/extensions/cloud.rs` `apply_items`；`crates/tiez-gpui/src/extensions/cloud_protocol.rs` `collect_local`、`enrich`、`download_blob`；`crates/tiez-core/src/services/clipboard/mod.rs` `import_sync_entry`；`crates/tiez-core/src/database.rs` `sync_inline_image_hash`；`crates/tiez-gpui/src/extensions/emoji.rs` `materialize_one` | 远端文件和视频以路径文字保存和复制。图片只从内联字节或协议附件导入，校验格式、字节、边长和像素预算。富文本剥离应用私有附件标记，普通引用按原文保留，自动同步不把引用展开成本机文件内容。旧记录已内联的字节无法追溯其来源。 |
| F · P0 | `4d88f31812c108c6ccbeab8ef19b0c8d203dc307`、`1edda0c09ee42da4df5c42a7c923db7f67025c65` | `crates/tiez-core/src/services/clipboard/utils.rs` `resolve_inline_animation`、`extract_animated_image_data_url_from_html`、`extract_animated_image_data_url_from_text`；`crates/tiez-core/src/services/clipboard/mod.rs` `bounded_capture_image`、`open_local_capture_file`；`crates/tiez-core/src/services/clipboard/pipeline.rs` `DiscoveryStage` | 富文本和图片后备都从已有内联数据提取动画。自动采集移除 HTTP 请求，保留网络引用。单文件自动转图仅遍历本地固定卷的非重解析路径，其他路径按文件元数据处理。 |
| B · 图片往返 | `4d88f31812c108c6ccbeab8ef19b0c8d203dc307`、`2be6bd7c4ab3405b26ef238e1eda53e898bf21b3` | `crates/tiez-core/src/services/clipboard/mod.rs` `read_bounded_image_file`；`crates/tiez-core/src/services/clipboard_ops.rs` `copy_content_to_system_clipboard` | 核验托管目录、文件名和句柄后按 72 MiB 编码预算读取，普通外部输入继续限制为 16 MiB。两条路径均校验格式和像素预算。 |
| D · 发送代次 | `1edda0c09ee42da4df5c42a7c923db7f67025c65` | `crates/tiez-gpui/src/extensions/cloud_protocol.rs` `collect_local`、`UploadRevision::check`、`sync_http`、`send_retry_checked`、`push_full_snapshot` | 同一连接追踪历史与两份标签变更。HTTP POST、WebDAV 操作批、附件和快照在发起请求及重试前复核代次，快照在入站合并后重新收集。代次变化会停止剩余请求，已发出的请求无法撤回。 |
| M · 多文件清理 | `b8f41af67cbc7050fbe133576b66900bff2992d5`、`1edda0c09ee42da4df5c42a7c923db7f67025c65` | `crates/tiez-core/src/infrastructure/repository/clipboard_repo.rs` `collect_attachment_paths_for_cleanup`、`cleanup_unreferenced_attachment_paths_with_conn` | 文件和视频字段按行识别引用，无法规范化的可能托管引用按文件名或短路径别名范围保留。无法解读存活行时保留候选附件。 |
| C · 标签请求 | `a788fab994e982ecb5917144e6f37081c40dc196` | `crates/tiez-gpui/src/model.rs` `tag_loading`、`tag_saving`、`begin_global_tag_edit`；`crates/tiez-gpui/src/ops.rs` `OpRequest`、`OpReply` | 全局读取与保存各用独立的请求状态，旧回复不能操作新编辑器。成功的写入仍刷新列表和标签信息。 |
| H · 回收锁域 | `fc2d0cfb7b5f50c92d2316e005500436560dadad` | `crates/tiez-core/src/infrastructure/windows_api/win_clipboard.rs` `animation_clipboard_snapshot`、`reap_animations` | 剪贴板锁内最多读取 64 个路径、128 KiB 文件列表、256 KiB Unicode 文本和合计 512 KiB 的四种命名格式。路径核对、引用扫描和删除在锁外执行。序列变化、超限或读取不确定时保留临时文件。 |

## 构建与产物

Rust 1.100.1，目标 `x86_64-pc-windows-msvc`。默认及 `tiez-core/portable` Release 均设置 `CARGO_NET_OFFLINE=true`，使用 `--locked --offline`，编译零错误、零警告。NSIS 从上述干净生产提交的默认 Release 构建。下表的独立 EXE 使用默认配置。

| 产物 | 字节数 |
| --- | ---: |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r4-windows-x64.exe` | 46,095,872 |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r4-windows-x64-setup.exe` | 11,307,437 |
| `artifacts/windows/DEPENDENCY-LICENSES-performance-round3-r4.txt` | 4,525,859 |

## 验收范围

- 性能沿用 `dfee9af9f1e989d1ef463ab5938ecdce80fa6b69` 的合成记录。该修订在 500,000 条场景的磁盘百条入库 P95 为 729.14 ms，性能门槛仍待解决。本轮没有重跑基准，历史数值不用于判断本次提交的性能。[基准记录](gpui-round3-rework-report.md)
- 待实机核对弹层和菜单快捷键、图片同路径替换、删除确认与并发修改、标签编辑切换、超过 16 MiB 的托管图片往返、Windows 剪贴板变代与动图回收。
- 待用隔离数据核对 WebDAV 与 HTTP 的远端路径和图片附件、并发敏感标记后的上传中止、富文本引用保留，以及 NSIS 安装升级与回滚。本轮未执行测试、烟测、SHA 校验或应用及安装器启动。

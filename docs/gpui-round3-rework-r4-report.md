# GPUI 第三轮 Astra 终审增量交付

生产提交 `de20e4cb054dfbe13b0e8453d6f70b4af4b8ecca`，基于 `78d6f38`。Windows x64 默认和 `tiez-core/portable` Release 均用 Rust 1.100.1 离线锁定编译，零错误、零警告。NSIS 从干净生产提交的默认 Release 打包。

| 终审项 | 提交与关键源码 | 处理结果 |
| --- | --- | --- |
| D · 旧同步图片与富文本来源隔离 | `ae49c4607d61206b264d26e7adf1c3ac062e48ee`，`crates/tiez-core/src/domain/models.rs:is_legacy_sync_image_path`，`crates/tiez-core/src/services/clipboard/utils.rs:strip_sync_rich_markers`，`crates/tiez-core/src/services/clipboard_ops.rs:authorize_entry_paste`，`crates/tiez-core/src/services/image_analysis.rs:analyze_image_entry`，`crates/tiez-core/src/infrastructure/repository/clipboard_repo.rs:visit_attachment_references`，`crates/tiez-gpui/src/preview.rs:decode_image` | 旧同步图片路径在预览、粘贴、OCR、导出及回收时拒绝解引用。同步 HTML 剥离私有标记，含混注释或残余前缀降级为纯文本。读取历史也复核来源，仅本机来源的 HTML 可提供命名格式或附件引用。旧同步路径保留原文件，历史内联字节的来源仍无法追溯。 |
| WebDAV · 收发限额与日志清理 | `de20e4cb054dfbe13b0e8453d6f70b4af4b8ecca`，`crates/tiez-gpui/src/extensions/cloud_protocol.rs:PendingOp::prepare`、`sync_webdav`、`encode_document`、`push_full_snapshot`、`cleanup_own_ops` | 操作批最多 400 条，序列化条目和每次附件引用累计最多 127 MiB，为 128 MiB 接收预算预留 1 MiB。快照序列化时限制为 128 MiB，超限明确提示并保留旧快照及全部操作日志。只有快照、设置快照和 head 发布成功后，才按已发布快照的序号清理旧日志。 |
| P1 · 留存与同步图片外置 | `ae49c4607d61206b264d26e7adf1c3ac062e48ee`，`crates/tiez-core/src/services/clipboard/mod.rs:import_sync_entry`，`crates/tiez-core/src/panel.rs:enforce_sync_retention`，`crates/tiez-gpui/src/extensions/cloud.rs:apply_items` | 验证过的图片从内联字节写入托管附件，数据库提交后保留文件。附件保存失败时返回错误，留待重试。入站批结束时使用现有留存规则，遵从 `app.persistent_limit`。 |
| P1 · 8.3 短扩展名 | `54206eb2dd248aedaf254638ca431e4f99bebe72`，`crates/tiez-core/src/infrastructure/repository/clipboard_repo.rs:cleanup_unreferenced_attachment_paths_with_conn` | 无法解析短名别名时，按三字符扩展名前缀保留可能匹配的长扩展名附件，例如 `web` 保留 `webp`。 |

| 产物 | 字节数 |
| --- | ---: |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r5-windows-x64.exe` | 46,049,792 |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r5-windows-x64-setup.exe` | 11,289,781 |
| `artifacts/windows/DEPENDENCY-LICENSES-performance-round3-r5.txt` | 4,525,859 |

性能沿用 `dfee9af9f1e989d1ef463ab5938ecdce80fa6b69` 的合成记录。历史 500k 场景磁盘百条入库 P95 为 729.14 ms，本轮未重跑，性能门槛仍待解决。[历史基准](gpui-round3-rework-report.md)

待隔离环境实机核对旧库三处图片消费、同步富文本与附件归属、导入留存和预览、Windows 8.3 别名、WebDAV 分批及超限快照保留日志、NSIS 安装升级和回滚。本轮未运行测试、烟测或应用和安装器，未访问真实数据库，未做 SHA 校验。

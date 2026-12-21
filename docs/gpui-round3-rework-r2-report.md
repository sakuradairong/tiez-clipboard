# GPUI 第三轮 Astra 复审整改

本轮以 `0c75432` 为起点，生产修订为 `3e9cfce03ccf65ffa5320c73000425e5a5925dae`。

| 复审项 | 提交 | 关键路径、符号与验证边界 |
| --- | --- | --- |
| A | `b25bf70`、`3e9cfce` | `crates/tiez-gpui/src/model.rs` 的 `ListTarget`、`open_detail_for` 和 `paste_target_entry` 绑定展示修订与详情目标。列表导航在弹层期间停用，窗口重呼、筛选变更和目标更新会关闭详情。`crates/tiez-core/src/panel.rs` 的 `DetailSnapshot` 复核条目、标签版本和外部图片身份。 |
| B | `3857033`、`b25bf70` | `crates/tiez-core/src/infrastructure/windows_api/win_clipboard.rs` 的 `read_bounded_text` 在转换前限制 Unicode 块为 4 MiB。`crates/tiez-core/src/services/clipboard/mod.rs` 的 `bounded_file_image` 按实际文件类型处理，单文件读取上限 16 MiB。 `crates/tiez-core/src/database.rs` 的 `bounded_image_format` 和 `decode_bounded_image` 核对尺寸、像素和解码预算。超限文件可作为路径保存，文件内容不解码。 |
| C | `b25bf70`、`3e9cfce` | `crates/tiez-core/src/infrastructure/repository/tag_repo.rs` 的 `TagRevision`、`GlobalTagRevision` 与 `write_entry_tags` 在事务中核对编辑起点。 `crates/tiez-gpui/src/ops.rs` 先加载基准版本再打开表单。全局操作逐条核对，关联会话复采后的版本保留并提示。 |
| D | `3857033`、`c705f93`、`b25bf70` | `crates/tiez-core/src/infrastructure/repository/clipboard_repo.rs` 的 `public_sync_rows`、`delete_for_sync` 复用本地保护，入站删除另核对本地时间与置顶。 `crates/tiez-gpui/src/extensions/cloud_protocol.rs` 的 `SYNCABLE_SETTINGS` 双向限制键和值。WebDAV 同步设置，HTTP 保持历史同步协议。 `crates/tiez-core/src/infrastructure/repository/settings_repo.rs` 的 `maybe_encrypt` 失败保留旧值。`sensitive_align.rs` 忽略旧 v2 完成位，使用本机 v3 重跑。既有远端副本未在本轮访问。 |
| E | `c415723` | `crates/tiez-core/src/services/backup.rs` 的 `RestorePlan::verify_installed` 在已提交重入时复核主库、附件、回滚阶段和边车布局，以只读且不可创建的方式打开主库，成功后才消费日志。`crates/tiez-core/src/relocate.rs` 的 `rewrite_protected_field` 在保护失败时中止路径重写事务。 |
| F | `3857033`、`b25bf70` | `crates/tiez-core/src/services/settings.rs` 的 `save_capture_policy` 在 SQLite 保存成功后发布运行时策略。`clipboard/mod.rs` 的 `probe_rich_text_payload` 与入队处核对剪贴板序列。`clipboard/pipeline.rs` 在改型前检查文本，启用隐私保护时剥离 RTF 等独立编码，未查完的文本只保留在会话。 `entries.rs` 阻止这类记录通过置顶、打标签持久化。富文本采集保留图像引用，不在采集过程中下载远端图片。 |
| G | `3857033`、`b25bf70` | `crates/tiez-core/src/services/settings.rs` 的 `save_setting` 分开更新 `sound_paste_enabled` 与 `delete_after_paste`，`clipboard_ops.rs` 读取声音开关。 |
| H | `3857033`、`b25bf70` | `crates/tiez-core/src/infrastructure/windows_api/win_clipboard.rs` 的 `PendingAnimation`、`reap_animations` 使用持久所有权标记。回收前在打开的剪贴板中检查文件及常见路径表示，确认无引用后再等待宽限期。旧版本无标记的文件与无法核对的条目保留。 `clipboard_ops.rs` 对混合无效路径给出错误。 |
| I | `b25bf70`、`3e9cfce` | `crates/tiez-core/src/services/paste_queue.rs` 的 `paste_next_step` 在存储报错时保留队首。`clipboard_ops.rs` 的 `handle_post_paste_actions` 将已发送按键与目标消费分开，保留记录、附件与同步状态。原自动删除选项改为提示确认后手动删除。 |
| J | `3857033`、`b25bf70`、`3e9cfce` | `crates/tiez-core/src/services/clipboard/mod.rs` 的监听去重绑定两秒窗口及历史删除代次。`history.rs` 的全局删标签推进代次。`model.rs` 单独显示采集问题。最新通知合并仍可能丢掉被系统覆盖的中间版本。 |
| K | `c705f93`、`b25bf70`、`3e9cfce` | `crates/tiez-core/src/infrastructure/repository/clipboard_repo.rs` 的 `search_with_status` 隔离未知标签及无法解密的字段，遇到影响当前页的记录时返回结果不完整。Windows portable 共用保护扫描，保留其无 FTS 的行为。普通 LIKE 与受保护 contains 的通配语义仍沿用各自规则。 |
| L | `c705f93` | `crates/tiez-core/src/infrastructure/repository/search_index.rs` 的 `tracked` 为所有 TEMP 触发器加可用状态检查，失败时关闭索引并短时重试卸载。8 ms 仍是批后调节目标。 |
| M | `3857033`、`c705f93` | `crates/tiez-core/src/thumbnail_cache.rs` 的 `Key::source_for_decode` 用同一来源句柄记录文件身份并供 GPUI 解码。 `database.rs` 的 `stage_image_file` 只在托管目录新建文件，数据库保存失败清理新附件。`clipboard_repo.rs` 无法规范化存活引用时保守停止清理。提交点与触发器仍有定点 I/O。 |
| N | `c705f93`、`b25bf70`、`3e9cfce` | `crates/tiez-core/src/services/entries.rs` 的 `EntryMutation` 在会话竞争时返回已提交的新正 ID 与冲突，UI 刷新数据库和会话。`clipboard_repo.rs` 的 `toggle_pin_with_conn` 要求恰好影响一行。 |
| O | `3857033`、`3e9cfce` | `crates/tiez-gpui/src/win32.rs` 与 `main.rs` 共用逻辑尺寸 320×360 到 900×1200，工作区裁限独立。`win_clipboard.rs` 以 Windows ANSI 代码页读取旧格式路径。 |
| P | `3e9cfce` | `crates/tiez-gpui/src/desktop/mod.rs` 的 `cancel_shutdown` 发送失败会清除恢复标记，采集仍暂停。 `model.rs` 的 `load_more_near` 处理发送失败并清除 loading。操作线程不可用时仍要求写入屏障。 |
| Q | `3e9cfce` | `crates/tiez-gpui/src/win32.rs` 的热键线程退出时撤回状态。`desktop/native.rs` 检查托盘重试计时器，双入口失效时恢复面板可达。 |
| 锁域与绘制 | `3857033`、`3e9cfce` | `clipboard/mod.rs` 先用原子代次采样，读取配置快照才短暂加锁。提交在已持数据库连接后复验代次。`crates/tiez-gpui/src/ui.rs` 先比较行号再检查选择资格，更多菜单按 ID 查位置，渲染期间不改选中行。 |

## 构建与验证

使用 Rust 1.100.1、`--locked --offline` 生成生产制品。

默认 Windows x64 与 Windows portable 两条 Release 编译均零错误、零警告。默认生产修订的 NSIS 3.11 本地打包成功。已核对以下制品存在及实际字节数。

| 产物 | 字节 |
| --- | ---: |
| [TieZ-GPUI-0.4.0-performance-round3-r3-windows-x64.exe](../artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r3-windows-x64.exe) | 45,751,296 |
| [TieZ-GPUI-0.4.0-performance-round3-r3-windows-x64-setup.exe](../artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r3-windows-x64-setup.exe) | 11,140,178 |
| [DEPENDENCY-LICENSES-performance-round3-r3.txt](../artifacts/windows/DEPENDENCY-LICENSES-performance-round3-r3.txt) | 4,525,859 |

本轮沿用 `dfee9af` 的合成性能记录，详见 [上轮交付报告](gpui-round3-rework-report.md)。其中 500,000 条场景的磁盘百条入库 P95 为 729.14 ms，历史性能放行问题仍未关闭。本轮性能不作推断。

本轮只进行了源码与配置核对、离线 Release 编译和本地打包。真实数据库、生产应用、安装器、测试、烟测和散列校验均未执行。Astra 静态复核以及原生剪贴板、IME、多屏 DPI、托盘、备份恢复和同步互操作仍待后续验收。

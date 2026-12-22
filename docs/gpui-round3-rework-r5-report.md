# GPUI 第三轮 Astra R5 终审增量交付

生产提交 `5916d3f819bd679c8ca48cee2176b9884a028c7c` 修复本机容量淘汰产生跨设备删除指令的问题。

- `crates/tiez-core/src/services/clipboard/pipeline.rs:PersistenceStage::process` 和 `crates/tiez-core/src/panel.rs:Core::enforce_sync_retention` 共用 `crates/tiez-core/src/infrastructure/repository/clipboard_repo.rs:enforce_limit_with_conn`。本机采集和入站同步批末都只淘汰符合原有保护条件的本机超限行。该分支直接删除本机历史及关联元数据，发布给界面的移除通知，且不会生成同步 tombstone 或同步删除指令。
- `crates/tiez-core/src/infrastructure/repository/clipboard_repo.rs:delete_batch_with_conn` 在最外层保存点提交后核对存活附件引用，再按既有托管文件规则清理。`crates/tiez-core/src/thumbnail_cache.rs:purge_evicted_cards` 在提交后执行本轮淘汰的缩略图清理。清理失败时仍可在下次启动清理遗留缩略图。
- 单删、清空和删标签继续通过 `crates/tiez-core/src/infrastructure/repository/clipboard_repo.rs:delete_with_conn` 生成符合既有条件的同步删除记录，并在提交后清理附件。旧版已写入的删除记录缺少产生原因，本轮未迁移这类历史记录。

## 构建与产物

Rust 1.100.1，目标 `x86_64-pc-windows-msvc`。默认及 `tiez-core/portable` Release 均以 `CARGO_NET_OFFLINE=true` 和 `--locked --offline` 编译，零错误、零警告。NSIS 从干净生产提交的默认 Release 打包。

| 产物 | 字节数 |
| --- | ---: |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r6-windows-x64.exe` | 46,035,456 |
| `artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r6-windows-x64-setup.exe` | 11,270,428 |
| `artifacts/windows/DEPENDENCY-LICENSES-performance-round3-r6.txt` | 4,525,859 |

性能沿用 `dfee9af9f1e989d1ef463ab5938ecdce80fa6b69` 的合成基准，历史 500k 磁盘百条入库 P95 为 729.14 ms。本轮未重测，性能门槛仍待解决。[历史基准](gpui-round3-rework-report.md)

待隔离环境核对双设备容量淘汰、显式删除传播、附件和缩略图清理及 NSIS 安装升级。本轮只做源码核对、编译和打包，未执行测试、烟测、应用或安装器、真实数据库访问及 SHA 校验。

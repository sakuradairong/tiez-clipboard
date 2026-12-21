# GPUI 第三轮 Astra 返工交付报告

生产修订为 `dfee9af9f1e989d1ef463ab5938ecdce80fa6b69`，对照修订为 `df98aafe583b0b2d99b5a6153f55498dbbb6c29e`。Windows x64 离线 Release 编译零错误、零警告，NSIS 本地打包成功。三规模完整合成对照使用上述同一生产修订。

**性能放行未通过。** 12,000 和 100,000 条场景的磁盘百条入库 P95 分别为 55.02 ms 和 55.62 ms。500,000 条场景为 729.14 ms，超过约 50 ms 的目标。该规模英文稀疏、中文稀疏和无命中搜索 P95 分别为 22.88、15.68 和 0.63 ms，4K 跨进程缩略图热取 P95 为 2.81 ms。三规模两版的六类搜索命中数逐样本一致。

## 审查整改

| 编号 | 本地提交 | 关键路径和符号 |
| --- | --- | --- |
| P0-4 | `acdd4f5`、`dfee9af` | `crates/tiez-gpui/src/model.rs` 的 `ListRevision`、`accept_list` 和 `paste_selected` 绑定查询、分类、标签模式与修订。新条件立即禁用旧选择，尾页追加继续使用已确认的行。`crates/tiez-gpui/src/ui.rs` 同步取消旧高亮。 |
| P0-5 | `5b8e1cf`、`f78ca08`、`7a5e868` | `crates/tiez-core/src/infrastructure/windows_api/win_clipboard.rs` 的 `LockedClipboardBuffer`、`DibLayout::read` 和 `get_clipboard_files` 在复制前校验 HGLOBAL、路径、尺寸和格式预算，使用 RAII。 `crates/tiez-core/src/services/clipboard/mod.rs` 先检查文件捕获开关。 |
| P0-6 | `79d1a5b`、`c267966` | `crates/tiez-core/src/database.rs` 统一标签校验。`crates/tiez-core/src/infrastructure/repository/tag_repo.rs` 的 `write_entry_tags` 核对同步版本并原子修改标签、正文保护与 OCR。`clipboard_repo.rs` 的 `get_history_page` 只在内存中解密，清空与留存使用同一保留条件。`crates/tiez-core/src/services/sensitive_align.rs` 的 `run_alignment` 只在全部成功后记录完成。 |
| P0-7 | `79d1a5b`、`be7b53f` | `crates/tiez-core/src/managed_file.rs` 验证托管目录、末端和打开的 Windows 文件句柄。`clipboard_repo.rs` 的附件清理和 `thumbnail_cache.rs` 的缩略图清理复用验证。`crates/tiez-core/src/services/backup.rs` 的 `RestorePlan` 记录安装、回滚和归档消费阶段。`crates/tiez-core/src/lib.rs` 的 `Core::open` 与 `crates/tiez-gpui/src/main.rs` 遇到恢复错误会停止启动。 |
| P1-1 | `f78ca08`、`1dc06dc` | `win_clipboard.rs` 的 `write_clipboard` 先备齐格式，再在一次打开期间写入。清空前有限重试，清空后失败提示部分写入。`crates/tiez-core/src/services/clipboard_ops.rs` 的 `copy_content_to_system_clipboard` 按 Windows 路径语义识别 UNC。动图经 `PendingAnimation` 创建，以剪贴板换代和宽限期回收。`crates/tiez-gpui/src/ops.rs` 去掉粘贴提示中的重复错误分类。 |
| P1-2 | `79d1a5b`、`f78ca08`、`1dc06dc` | `clipboard_repo.rs` 的 `paste_version`、`delete_after_paste` 在删除事务中验证版本、置顶、两份标签和字段可读性。`clipboard_ops.rs` 的 `handle_post_paste_actions` 独立处理负 ID 和移除事件，`send_paste_keystroke_guarded` 等待用户松开修饰键。`model.rs` 的 `activate_for_input` 报告激活失败。 |
| P1-3 | `1dc06dc`、`c267966`、`dfee9af` | `crates/tiez-gpui/src/preview.rs` 的 `show_entry` 通过 `Window::bounds_changed` 同步实际尺寸。`win32.rs` 的 `logical_size_on_monitor`、`install_panel_frame` 和 `panel_frame_proc` 处理显示器 DPI、工作区裁限和 Win32 返回值。`model.rs` 合并布局核对并保存用户拖拽产生的逻辑尺寸。 |
| P1-4 | `7a5e868`、`1dc06dc` | `crates/tiez-core/src/services/clipboard/mod.rs` 的 `start_clipboard_monitor` 设置 8 槽和 96 MiB 快照预算，保存成功才更新序列与去重信息，删除历史使缓存失效。`clipboard_listener.rs` 及 `model.rs` 显示监听和写入异常。 |
| P1-5 | `7a5e868`、`6acf510`、`dfee9af` | `crates/tiez-core/src/services/clipboard/pipeline.rs` 的 `CapturePolicy` 持有快照。`clipboard_listener.rs` 携带序列与策略代次。`clipboard/utils.rs` 检查有界文本和 HTML，启用隐私保护时只把未完全检查的内容保留在会话。`search_index.rs` 限制 FTS 正文和 HTML 范围。 |
| P1-6 | `79d1a5b`、`1dc06dc`、`c267966` | `crates/tiez-gpui/src/desktop/mod.rs` 的 `cancel_shutdown` 和 `CoreResumed` 使旧请求失效，等匹配 attempt 后再恢复采集。`crates/tiez-core/src/services/encryption_queue.rs` 的 `worker` 跟踪失败任务并在屏障重试。 |
| P1-7 | `79d1a5b`、`6acf510` | `clipboard_repo.rs` 的 `search` 将两类命中按时间和 ID 合并去重后截断。`search_index.rs` 跟踪需要回退的 ID。`crates/tiez-core/src/services/image_analysis.rs` 的 `persist_current_image_analysis` 与普通检索共用公开行判定。 |
| P1-8 | `6acf510`、`c267966` | `crates/tiez-core/src/infrastructure/repository/search_index.rs` 的 `bounded_last`、`spawn` 和 `discard` 依据批次字节数和持锁时间调节，为采集和交互查询让出连接。回退先禁用搜索和留存计数，再核对卸载结果。 |
| P1-9 | `79d1a5b`、`be7b53f` | `crates/tiez-core/src/thumbnail_cache.rs` 的 `read_card_thumbnail`、`write_card_thumbnail` 和 `make_room` 将读取、准备与常规淘汰移出 SQLite 锁，发布前核对授权。触发器按文件记录定点清理，附件批量删除合并引用扫描。 |
| P1-10 | `bdc34c9` | `crates/tiez-core/src/lib.rs` 和 `clipboard/pipeline.rs` 移除固定每 48 次写入的工作线程，并移除 `wal_checkpoint.rs`。继续使用 WAL、`synchronous=NORMAL`、逐条提交、SQLite 自动 checkpoint 与退出排空。 |
| P1-11 | `b314058` | `crates/tiez-core/src/services/entries.rs` 的 `toggle_clipboard_pin` 先保存会话快照，在同一事务入库和置顶，提交后按原 ID 和快照内容移除会话副本。会话锁与数据库锁分开持有。 |
| P2-1 | `1dc06dc`、`dfee9af` | `crates/tiez-gpui/src/model.rs` 与 `settings.rs` 的 `input_is_composing` 检查当前获得焦点的输入组件，组合时让出 Enter、Shift+Enter、Esc、方向和翻页动作。 |
| P2-2 | `1dc06dc` | `crates/tiez-gpui/src/desktop/native.rs` 的 `tray_changed` 跟踪实际图标状态，注册失败时可以重试。`desktop/mod.rs` 的 `can_hide_panel` 只认实际托盘图标或已注册热键。 |

表中使用 Git 缩写。完整修订如下。

```text
dfee9af dfee9af9f1e989d1ef463ab5938ecdce80fa6b69
c267966 c2679664b02267bb44d31dbaef8512d417404607
b53b986 b53b9861bf7967b5ca1ee39c6e11a972a142900a
1dc06dc 1dc06dc12802a264ab85da4c9e5953b4b9c29658
6acf510 6acf51082dd38e230c34de22d80b9a46790e4be1
7a5e868 7a5e8683bd12a7ef7016da87cfd14e083c9c6f53
b314058 b31405820bb6b3cb6967d10d7ef850b593a59ecf
f78ca08 f78ca085e4cf2200ce38c9776abe79d79023083e
be7b53f be7b53f87ea981f5c355e920a68b3f4cfa9b1109
79d1a5b 79d1a5b40815c02c9e78966ef1c9f422cb5d4225
5b8e1cf 5b8e1cfe5d0bd8dcc67d44462e98e661a2a828bd
acdd4f5 acdd4f540f1fbb5c0f006d2fdc95d63473b293b1
bdc34c9 bdc34c9eacabd0947882d655689d26a478adda56
```

## 同口径性能对照

使用 `scripts/performance/run-windows.ps1 -Round3 -Rows 12000,100000,500000 -Repeats 3`。两版各运行三遍，交错顺序，进程隔离。两版从相同的合成旧库复制件开始，历史库的行数用于分组。每次磁盘入库测量使用相邻的独立空库，逐条提交 1,300 条合成内容。每版每规模有 36 个稳态百条批次。表中单位为 ms，格式为基线 P50 / P95 → 生产 P50 / P95。索引就绪值从 Core 打开后开始计时，基线未建 FTS。

| 指标 | 12,000 | 100,000 | 500,000 |
| --- | ---: | ---: | ---: |
| 磁盘入库，每百条 | 37.29 / 147.44 → 36.71 / 55.02 | 37.02 / 50.24 → 33.86 / 55.62 | 37.43 / 167.72 → 46.15 / 729.14 |
| 内存入库，每百条 | 19.47 / 33.78 → 19.68 / 34.59 | 20.63 / 34.51 → 20.20 / 34.46 | 19.22 / 32.53 → 19.60 / 33.72 |
| 磁盘事务提交，每百条 | 11.81 / 133.38 → 11.78 / 22.59 | 12.19 / 26.69 → 11.76 / 12.86 | 12.18 / 146.12 → 18.47 / 712.03 |
| SQLite 自动 checkpoint，每百条 | 7.22 / 129.30 → 7.19 / 18.12 | 7.51 / 22.44 → 7.21 / 8.07 | 7.58 / 141.89 → 13.88 / 707.50 |
| 英文稀疏搜索 | 99.73 / 113.11 → 0.36 / 0.49 | 846.95 / 886.85 → 5.01 / 8.77 | 4101.91 / 4445.24 → 21.92 / 22.88 |
| 中文稀疏搜索 | 92.10 / 101.21 → 0.15 / 0.18 | 790.99 / 842.96 → 2.87 / 3.84 | 3746.64 / 4141.91 → 14.91 / 15.68 |
| 无命中搜索 | 91.13 / 114.00 → 0.06 / 0.07 | 777.95 / 811.93 → 0.15 / 0.25 | 3737.47 / 3782.62 → 0.48 / 0.63 |
| 单字搜索 | 25.85 / 27.59 → 25.82 / 34.12 | 26.01 / 27.37 → 27.10 / 32.44 | 25.71 / 31.33 → 25.94 / 31.02 |
| 双字搜索 | 25.22 / 37.02 → 25.88 / 27.73 | 26.47 / 40.88 → 26.44 / 37.97 | 25.42 / 28.41 → 25.83 / 28.31 |
| 标签搜索 | 17.66 / 26.91 → 18.74 / 20.18 | 27.87 / 31.95 → 29.73 / 33.38 | 28.23 / 28.99 → 29.70 / 32.85 |
| 深页查询 | 4.93 / 7.05 → 4.90 / 5.51 | 5.05 / 6.19 → 4.85 / 5.36 | 4.75 / 5.07 → 4.79 / 5.31 |
| 窗口首批历史 | 514.63 / 535.32 → 379.13 / 688.28 | 1849.42 / 1857.97 → 674.46 / 682.66 | 13735.00 / 22602.11 → 12483.79 / 15949.76 |
| 列表追加页 | 5.54 / 6.80 → 5.59 / 6.82 | 5.88 / 7.33 → 5.86 / 8.70 | 5.89 / 7.19 → 5.55 / 6.67 |
| 长列表 CPU 绘制 | 1.13 / 1.95 → 2.23 / 3.47 | 1.22 / 1.94 → 2.31 / 3.53 | 1.18 / 1.97 → 2.19 / 3.15 |
| 4K 缩略图冷取 | 65.65 / 76.66 → 71.12 / 79.98 | 68.12 / 74.61 → 73.12 / 77.96 | 64.27 / 70.17 → 71.41 / 79.90 |
| 4K 缩略图跨进程热取 | 62.64 / 63.99 → 2.50 / 3.27 | 63.94 / 65.91 → 2.38 / 2.80 | 62.73 / 64.58 → 2.30 / 2.81 |
| Core 打开旧库 | 201.44 / 213.07 → 60.43 / 359.25 | 1524.24 / 1524.79 → 343.74 / 353.51 | 13304.54 / 22226.76 → 12089.38 / 15631.76 |
| 索引就绪 | — → 894.26 / 904.99 | — → 8257.22 / 8921.66 | — → 43194.16 / 49093.89 |
| 浅页查询 | 5.74 / 8.62 → 5.53 / 7.33 | 4.99 / 6.32 → 4.96 / 6.01 | 4.82 / 5.66 → 4.83 / 5.28 |
| 中页查询 | 5.67 / 8.91 → 5.46 / 6.61 | 4.91 / 5.64 → 4.83 / 5.44 | 4.76 / 5.40 → 4.83 / 5.49 |

| 搜索命中数 | 12,000 | 100,000 | 500,000 |
| --- | ---: | ---: | ---: |
| 英文稀疏 | 7 | 64 | 324 |
| 中文稀疏 | 6 | 53 | 266 |
| 无命中 | 0 | 0 | 0 |
| 单字、双字 | 各 500 | 各 500 | 各 500 |
| 标签 | 324 | 500 | 500 |

- 三个规模各有 36 个跨进程热取样本。生产版 108/108 命中，基线 0/108 命中。每次磁盘及内存入库实际保存 1,300 条。
- 500,000 条场景的生产版各轮稳态最慢批分别为 975.76、59.25 和 150.87 ms。第一轮最慢批中，SQLite 自动 checkpoint 占 957.32 ms，数据库锁等待为 0.0052 ms。合并 P95 对应第一轮第 4 号采样批，总耗时 729.14 ms，其中自动 checkpoint 为 707.50 ms。第三轮最慢批中也有 133.24 ms 记录在自动 checkpoint 内。两版固定频率后台 checkpoint 调用数都为 0。基线第二轮也出现 168.38 ms 的慢批，其中自动 checkpoint 为 141.89 ms。样本把主要等待定位到自动 checkpoint 路径，尚无法归因到具体存储设备或 Windows VFS 调用。
- 500,000 条场景加载完整列表后的进程私有提交中位数由 105.54 MiB 增至 177.20 MiB。索引回填 P95 为 49.09 秒。长列表 CPU 绘制和缩略图冷取也有增加，原始样本可查看分段和每轮波动。
- 本报告使用 `artifacts/performance/round3-r2-final/` 下的三个规模。早期修订与探查样本另存，表中的统计均来自最终修订。

| 规模 | 汇总 | 原始样本 | 运行参数 |
| --- | --- | --- | --- |
| 12,000 | [summary.csv](../artifacts/performance/round3-r2-final/rows-12000/summary.csv) | [samples.csv](../artifacts/performance/round3-r2-final/rows-12000/samples.csv) | [environment.json](../artifacts/performance/round3-r2-final/rows-12000/environment.json) |
| 100,000 | [summary.csv](../artifacts/performance/round3-r2-final/rows-100000/summary.csv) | [samples.csv](../artifacts/performance/round3-r2-final/rows-100000/samples.csv) | [environment.json](../artifacts/performance/round3-r2-final/rows-100000/environment.json) |
| 500,000 | [summary.csv](../artifacts/performance/round3-r2-final/rows-500000/summary.csv) | [samples.csv](../artifacts/performance/round3-r2-final/rows-500000/samples.csv) | [environment.json](../artifacts/performance/round3-r2-final/rows-500000/environment.json) |

## 同修订本地产物

| 产物 | 字节 |
| --- | ---: |
| [Windows x64 Release EXE](../artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r2-windows-x64.exe) | 45,621,248 |
| [NSIS 安装包](../artifacts/windows/TieZ-GPUI-0.4.0-performance-round3-r2-windows-x64-setup.exe) | 11,110,952 |
| [依赖许可汇总](../artifacts/windows/DEPENDENCY-LICENSES-performance-round3-r2.txt) | 4,525,859 |

本地使用 Rust 1.100.1、`--locked --offline` 和 NSIS 3.11。计时程序从两笔修订的归档分别构建，使用隔离的合成数据。生产 EXE 和安装包从已核对的干净生产工作树构建。产物只核对存在与文件字节数。生产应用及安装器未启动。本轮没有单元测试、烟测、散列校验、真实数据库访问或远端发布。

## 待实机复验

- 搜索快回车、搜索错误与尾页追加，中文 IME 在搜索、标签和设置中的候选键。
- 多屏 DPI、隐藏首呼与再次呼出、八向缩放、工作区裁限、拖拽尺寸记忆和紧凑预览。
- 剪贴板占用与失焦、外部复制打断、富文本和图片的多格式组合、UNC 路径、动图宽限回收、修饰键和粘贴后删除。Windows 输入注入只提供事件进入输入流的反馈，目标接收仍待实机观察。
- 监听注册失败、快照积压、隐私设置切换、长正文和 HTML、退出超时恢复以及托盘图标和热键双失效。
- 旧库标签分歧、DPAPI 失败、受保护 OCR、负 ID 并发转换、文件重解析点、备份中断与回滚、NSIS 安装和旧版共存。归属不明的文件会被跳过。备份归档、阶段记录及回滚副本由本次实现保留，供人工恢复。
- 500,000 条场景的磁盘慢批复核。现有样本支持继续保持 SQLite 默认自动 checkpoint、NORMAL 与逐条提交，尚不足以确认生产环境的尾延迟达标。

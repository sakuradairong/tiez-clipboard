# GPUI 性能优化与直贴修复

比较基线为 `0965184`，含圆角背景和八向缩放修复。改动在 `sakuradairong/gpui-performance` 本地分支上。性能版以文件名区分，NSIS 沿用既有 GPUI 产品与安装标识。

## 源码核对

| 路径 | 优化前后的工作量 | 资源上限、行为风险和余项 |
| --- | --- | --- |
| [启动](../crates/tiez-gpui/src/main.rs)、[唤出](../crates/tiez-gpui/src/model.rs)、[窗口](../crates/tiez-gpui/src/win32.rs) | 启动仍先获得实例及目录锁，再打开 Core。旧唤出重套主题、重新查询历史并激活搜索框。新版复用未过期的列表和主题，清除搜索或空列表加载失败时补查。 | 普通和钉住模式都被动显示。点击搜索或编辑控件后可用 IME 和原面板键位。被动显示时，外部窗口继续接收键盘。 |
| [桌面常驻](../crates/tiez-gpui/src/desktop/native.rs)、[偏好](../crates/tiez-gpui/src/desktop/mod.rs) | 单实例每 100 ms 轮询改为等待激活事件与 Windows 消息。只有偏好变化才下发托盘偏好。 | 该轮询源在空闲时没有周期唤醒。托盘回调、Explorer 重建和线程收尾仍经消息循环，实际托盘和重复启动待验证。 |
| [历史请求和行索引](../crates/tiez-gpui/src/model.rs)、[虚拟卡片](../crates/tiez-gpui/src/ui.rs) | 稳定时每翻一页从重读整个历史前缀变为取下一页、1 条边界记录和 1 条后续探测记录。读取期间历史发生变化或边界不匹配时，重新核对前缀。绘制通过行 ID 映射与累计高度，省去逐帧全表查找和整条正文复制。 | 1 条列表请求在途，1 个待更新标志。用户加载越多，保留的历史行越多。SQLite 深页仍遍历 OFFSET。追加保留旧测量，新行逐步测量以修正滚动条。按条目 ID 保留选中和滚动锚点。 |
| [搜索及历史服务](../crates/tiez-core/src/services/history.rs)、[SQLite 查询](../crates/tiez-core/src/infrastructure/repository/clipboard_repo.rs) | 复用历史和普通搜索的预编译语句。查询转交普通行的已有字符串，会话合并用 ID 集合代替逐条扫描结果。过期关键字和类别结果在补发请求前丢弃。 | 保留搜索上限 500 条及正文、标签、来源、OCR、QR、敏感条目规则。前置通配符、缺少命中和加密候选仍可能扫描整段历史。SQLite 表、索引和数据格式保持兼容。持续写入时过期页可能多次重查。 |
| [入库管道](../crates/tiez-core/src/services/clipboard/pipeline.rs)、[捕获入口](../crates/tiez-core/src/services/clipboard/mod.rs)、[预览裁剪](../crates/tiez-core/src/services/clipboard/utils.rs) | 移动捕获得到的正文、图片和 HTML，去重借用字段，无 CR 的文本跳过换行转换，预览裁剪只遍历到截断边界。会话去重先检查正文再处理富文本等价性。同一毫秒捕获的多条会话记录各有独立负 ID。 | Windows 仍为消息驱动，通知槽保留 1 个待处理信号。剪贴板快速覆盖时，Windows 只暴露当前内容，监听器无法保证取回每次被覆盖的旧值。持久上限的 SQLite COUNT 和会话大图片比较仍可能耗时。 |
| [图片解码与缓存](../crates/tiez-gpui/src/thumbnails.rs)、[主面板](../crates/tiez-gpui/src/ui.rs)、[悬浮预览](../crates/tiez-gpui/src/preview.rs) | 从 UI 文件检测和全尺寸解码改为后台流式读文件并按实际 DPI 适配显示像素。图片详情另有尺寸键。悬浮只保留当前计时，一次完成一张最新需要的悬浮图。 | 卡片和详情合计 96 条和 32 MiB BGRA，单张显示图超预算时可独占缓存。两张卡片/详情最多同时解码，过时工作释放槽后由视口重选。解码临时像素与 GPU atlas 页另计。文件数据和粘贴格式保留。删除、替换和全局变更清理缓存。再次唤出时重读外链文件；面板持续可见时，外链原地改写要等下一次失效。 |
| [同步和 OCR](../crates/tiez-gpui/src/extensions/mod.rs)、[操作队列](../crates/tiez-gpui/src/ops.rs)、[OCR 写入](../crates/tiez-core/src/services/image_analysis.rs) | 关闭同步和传输时，周期任务停在配置通知上。脉冲至多保留 1 个等待项。空回复在操作线程消化。OCR 从串行操作线程移到有排空凭证的后台，单次处理 1 项。 | 现有 8 秒退出截止时间继续覆盖在途写入。OCR 写索引前复核条目、内容和敏感标签，迟到结果不切换页面。启用的云同步仍可能阻塞操作线程，启用的 LAN 服务仍可周期性复制状态和聊天记录。 |
| [目标快照](../crates/tiez-core/src/infrastructure/windows_api/window_tracker.rs)、[粘贴执行](../crates/tiez-core/src/services/clipboard_ops.rs) | 旧版唤出先激活面板，异步粘贴过程中依赖最近活动窗口。新版在唤出前记录外部窗口与可识别的输入控件。显式编辑后只尝试恢复原目标；写剪贴板前以及每批键事件前复核焦点。 | 无目标、窗口失效或焦点变化时提示重唤，历史仍在。Windows 前台校验和发送键事件之间存在很小的时序窗口。使用同一个原生 HWND 的应用内部输入焦点变化可能无法区分。真实直贴、IME、拖动和八向缩放待实机验收。 |

复核入口为 `show_panel_with_target`、`append_history`、`sync_list_rows`、`get_clipboard_history`、`search_clipboard_history`、`read_capture_metadata`、`decode_card`、`arm_background`、`start_ocr` 和 `send_paste_keystroke_guarded`。互斥、目录继承、数据加密、备份、同步协议和升级确认沿用当前分支的生产路径。逐条剪贴板通知和用户操作仍走 FIFO 通道。正在运行的同步可能推迟这些消息，以及已离开条目的全文读取。

## 隔离测量方法

- [脚本](../scripts/performance/run-windows.ps1) 从两个修订生成独立源码副本，注入同一 [Rust 性能入口](../scripts/performance/harness.rs) 和 [隔离桌面状态](../scripts/performance/isolated-desktop.rs)。两个变体使用 Rust 1.100.1 Windows x64 Release 和锁定依赖，按轮次交替执行。
- 每次启动独立进程和 SQLite 副本。合成历史含 12,000 条和 8 张 3840×2160 PNG，覆盖长文本、富文本、标签和置顶。入库使用另一个合成库。区分进程内首样本和预热样本，Windows 文件缓存自然保留。
- 真实的 GPUI 视图、列表、CPU 场景构建、操作线程和 Core 查询参与测量。HWND 始终隐藏。首帧数据反映静置后第一次 CPU 绘制，滚动数据计时 `Window::draw`。实际热键派发、DWM 呈现、真实输入和前台切换处于测量范围外。
- 工作集和私有提交内存是测量阶段结束时的进程快照。CPU 时间只读取测量进程本身。空闲比较排除了双方的托盘、剪贴板监听、真实同步与服务。图片微基准按卡片用途解码。入库在新磁盘库和内存库分别跑实际捕获管道，再对内存库测重复制入。
- `samples.csv` 保留全部样本，`summary.csv` 使用中位数和最近秩 P95。P95 为有序样本中第 `ceil(0.95 × N)` 个值，样本少时接近最慢样本。运行配置另存 `environment.json`。

```powershell
./scripts/performance/run-windows.ps1 -Baseline 0965184 -Optimized 29e7703 -Repeats 3
$env:CARGO_NET_OFFLINE = 'true'
./scripts/build-windows.ps1 -Package -MakeNsis "$env:LOCALAPPDATA/tauri/NSIS/makensis.exe"
```

## 最终对照结果

基线 `0965184` 与优化版 `29e7703` 各执行 3 次独立进程，每个进程记录 240 个样本。同一台 Windows 10.0.26300 x64 机器，20 个逻辑处理器，Rust 1.100.1。下表为基线 → 优化版，使用每个变体的样本中位数和 P95。[原始样本](../artifacts/performance/run-20261220-134041-453/samples.csv) · [统计表](../artifacts/performance/run-20261220-134041-453/summary.csv) · [环境](../artifacts/performance/run-20261220-134041-453/environment.json)

| 指标 | 每版本样本数 | 中位数 | P95 |
| --- | ---: | ---: | ---: |
| Core 打开数据库 | 3 | 51.19 → 51.25 ms | 511.58 → 78.01 ms |
| 新进程打开隐藏窗口 | 3 | 376.95 → 345.08 ms | 944.33 → 373.34 ms |
| 新进程首批历史就绪 | 3 | 396.30 → 362.69 ms | 961.39 → 390.66 ms |
| 隐藏静置后的第一次 CPU 绘制 | 3 | 1.84 → 2.12 ms | 2.28 → 2.49 ms |
| 静置 6 秒的 CPU 占用，按单核计 | 3 | 0.260% → 0.260% | 0.520% → 0.781% |
| 追加 100 条历史 | 60 | 65.76 → 5.96 ms | 125.31 → 7.32 ms |
| 已加载 2,100 条时滚动的 CPU 绘制 | 60 | 1.19 → 1.27 ms | 2.03 → 2.31 ms |
| 预热后的搜索，正文稀疏命中 | 45 | 130.48 → 126.27 ms | 146.97 → 153.90 ms |
| 预热后的搜索，按标签 | 45 | 104.09 → 101.91 ms | 116.40 → 112.75 ms |
| 预热后的搜索，无命中 | 45 | 177.73 → 178.59 ms | 202.02 → 188.41 ms |
| 4K 卡片首张解码 | 3 | 61.35 → 68.24 ms | 64.27 → 75.21 ms |
| 4K 卡片解码，预热 | 33 | 60.97 → 65.62 ms | 66.74 → 70.77 ms |
| 首张绘制后的 UI 回合，含 20 ms 计时触发间隔 | 3 | 59.26 → 28.40 ms | 61.76 → 28.68 ms |
| 磁盘库每批 100 条入库，预热 | 36 | 61.55 → 50.96 ms | 1,045.81 → 986.41 ms |
| 内存库每批 100 条入库，预热 | 36 | 32.96 → 28.86 ms | 53.67 → 52.70 ms |
| 内存库每批 100 条去重复用 | 18 | 28.37 → 24.07 ms | 34.85 → 26.99 ms |
| 加载历史并浏览图片后的工作集 | 3 | 363.3 → 80.5 MiB | 363.6 → 80.7 MiB |
| 加载历史并浏览图片后的私有内存 | 3 | 367.7 → 83.5 MiB | 367.9 → 83.6 MiB |

两版每次都加载到 2,100 条可见历史数据。磁盘库和内存库每次各入库 1,300 条，内存库重复制入 600 条后仍为 1,300 条。单张卡片的 BGRA 从 33,177,600 字节降到 71,200 字节。

最稳定的收益来自翻页、浏览图片后的内存和首图后的 UI 调度。单独解码需要额外缩放，用时仍略高。长列表 CPU 绘制的中位数和 P95 略高，翻页收益来自读取和构建的数据更少。短时间空闲 CPU 和首开 P95 的样本较少，实际驻留和开窗表现仍需独立测量。磁盘入库的最终复测较快，前两轮与尾部样本仍有明显抖动。

## 回归调查

第一轮每个版本运行 5 个进程。当时卡片直接对大图执行 Lanczos，4K 解码预热中位数从 78.28 ms 增至 155.69 ms，P95 从 88.76 ms 增至 199.30 ms。磁盘库每批 100 条入库的预热中位数从 76.09 ms 增至 252.86 ms，同时批次 P95 从 1,466.24 ms 降至 1,288.25 ms，批次抖动很大。原始样本在 [第一轮](../artifacts/performance/run-20261220-132652-788/samples.csv)。

大图先按像素块平均缩小到接近显示尺寸，再做最后一段 Lanczos，让最终高质量采样处理更少的像素。入库热路径复用去重、写入和设置 SQL，正文和 HTML 只在需要转换或加密时另外分配字符串。把磁盘版和内存版分开测量，并记录每 100 条的进程 CPU 时间，可以看到持久化等待对批次耗时的影响。最终静态复核补齐去重复用的置顶顺序、标签、使用次数，以及图片外置后的路径，免去靠下一次完整加载纠正卡片的情况。

第二轮每个版本复测 5 个进程。4K 卡片解码预热中位数收敛到 70.08 → 79.86 ms，首次绘制后的 UI 回合从 79.13 → 28.75 ms。回合计时含 20 ms 的统一计时触发间隔。磁盘入库预热中位数和 P95 仍较基线高，内存路径的 P95 较低。磁盘路径的尾延迟还缺少 SQLite 和 Windows I/O 分段证据。[第二轮原始样本](../artifacts/performance/run-20261220-133413-387/samples.csv)

## 本地构建产物

生产代码修订为 `29e7703`。使用默认 Windows x64 Release 配置与 Unicode NSIS 3.11 完成构建，两个文件以性能版命名。普通程序和安装器的运行验收待完成。

| 文件 | 大小 |
| --- | ---: |
| [TieZ-GPUI-0.4.0-performance-windows-x64.exe](../artifacts/windows/TieZ-GPUI-0.4.0-performance-windows-x64.exe) | 44,509,696 字节 |
| [TieZ-GPUI-0.4.0-performance-windows-x64-setup.exe](../artifacts/windows/TieZ-GPUI-0.4.0-performance-windows-x64-setup.exe) | 10,943,258 字节 |

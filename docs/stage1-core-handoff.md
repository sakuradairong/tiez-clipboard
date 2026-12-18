# 阶段 2 接入 TieZ 共享核心

## 入口

仓库没有根 Cargo workspace。`src-tauri/` 和 `crates/tiez-core/` 各自维护 manifest 和锁文件。核心使用 Rust 2021，最低版本 1.88。保持根工具链不变，在 GPUI 项目目录用 `cargo +1.100.1`。假设新项目位于 `crates/tiez-gpui/`，可这样声明依赖。

```toml
[dependencies]
tiez-core = { path = "../tiez-core" }
tokio = { version = "1", features = ["rt-multi-thread", "time"] }
```

新项目会自行解析版本。若还需要直接访问 SQLite，沿用 `rusqlite 0.31` 的 bundled 版本，避免多个 `libsqlite3-sys` 链接冲突。仅在原有便携构建需要时启用 `tiez-core/portable`，它影响加密策略。EXE 同级 `data/` 的路径优先级独立于此开关。

## 启动与事件

先实现 [Host](../crates/tiez-core/src/lib.rs)，可参考 [TauriHost](../src-tauri/src/core_bridge.rs)。以下是 Windows 启动函数，调用方传入宿主和旧数据目录冲突确认框。

```rust
use std::{path::{Path, PathBuf}, sync::Arc};
use tiez_core::{startup, Core, Host};

fn open(host: Arc<dyn Host>, confirm: &dyn Fn(&Path, &Path) -> bool)
    -> Result<Core, Box<dyn std::error::Error>>
{
    let base = PathBuf::from(std::env::var_os("APPDATA").ok_or("APPDATA missing")?)
        .join("com.tiez");
    let dir = startup::resolve_data_dir(&base, confirm)?;
    let core = Core::open(dir, host)?;
    core.start_monitoring();
    Ok(core)
}
```

- `resolve_data_dir` 沿用 `datapath.txt`、便携目录、旧版迁移及残留清理。确认回调参数依次是旧目录、默认目录，返回 true 采用旧目录。初始化会改写数据，开发时可直接给 `Core::open` 传隔离目录。
- `Core::open` 先处理待恢复备份，再打开 `clipboard.db`，执行 WAL、迁移和默认值初始化，载入运行设置并启动加密队列与敏感数据对齐。Tauri 需要额外处理接力密钥、权限及资源授权，因此在 setup 中分步初始化并调用 `Core::from_connection`。
- `Core` 克隆共享状态。每进程只建一个运行实例，窗口回调就绪后只调用一次 `start_monitoring()`。Win32 前台追踪和剪贴板监听线程持续到进程退出，回写抑制和当前图片目录也是进程级状态。调试时退出另一套壳，避免双重采集。
- 在 `Host::publish(&self, event: Event)` 中用 `std::sync::mpsc::Sender<Event>` 的 `send(event)` 投递。由界面线程消费或唤醒界面刷新。回调可能来自监听线程，也可能还持有数据库或队列锁，禁止在回调内同步重查或等待 UI。
- `ClipboardUpdated(entry)` 按 ID 替换或插入，`ClipboardRemoved(id)` 移除，`ClipboardChanged` 重新加载。收到 `SettingsChanged { appearance }` 后按需读取设置，事件不携带值。另有 `QueueFinished`、`QueueItemPasted(id)`、`PlaySound(kind)`、`SyncRequested`。Tauri 按旧约定只将外观设置事件转成 `settings-changed`。部分动作如单条改标签和使用计数依赖调用结果刷新，避免假设每次写入都会广播列表变化。

## 面板 API

[Core 方法](../crates/tiez-core/src/panel.rs) 返回 `error::AppResult<T>`。列表项类型为 `domain::models::ClipboardEntry`。

| 调用 | 返回值及约定 |
| --- | --- |
| `core.history(limit: i32, offset: i32, content_type: Option<String>)` | `Vec<ClipboardEntry>`，首屏合并会话记录，offset 只计数据库行 |
| `core.search(term: String, limit: i32, tag_only: bool)` | `Vec<ClipboardEntry>`，可只搜标签 |
| `core.content(id: i64)` | `String`，取全文，列表和事件可能只有截断预览 |
| `core.pin(id, bool)`、`core.set_tags(id, Vec<String>)` | `i64`，必须替换旧 ID。负 ID 是会话行，最多 500 条，置顶或打标签可转成正 ID |
| `core.reorder_pins(Vec<(i64, i64)>)`、`core.delete(id)`、`core.clear_history()` | `()`，排序传 ID 和顺序，清空保留置顶或有标签的行 |
| `core.save_setting(key: String, value: String)` | `()`，沿用通用设置逻辑。去重、隐私规则等有专用 setter |
| `core.copy_entry(&entry, paste: bool, rich: bool).await` | `()`，按 ID 回读完整格式。paste 为 true 时处理焦点、模拟按键和用后动作 |

其他入口位于 `tiez_core::services`，低层仓库 trait 位于 `infrastructure::repository`。

- `history::get_tag_items(&core.db, tag)`、`get_all_tags_info(&core.db)`、`get_db_count(&core.db)`。颜色用 `TagRepository::get_colors` / `set_color`。修改条目标签优先用 `core.set_tags`，保留敏感加解密和 OCR 索引清理。
- `settings::get_settings(&core.db)`、`settings::set_deduplication(&core.settings, &core.db, enabled)`、`settings::set_cleanup_rules(&core.settings, &core.db, rules)`。直接写 `SettingsRepository::set` 不会同步内存开关。不要记录设置值或剪贴板正文。
- `clipboard::process_new_entry(&core, ClipboardData, source_override, source_snapshot)` 可接手动输入源。图片用 `image_analysis::analyze_image_entry(&core.db, id, force).await`，返回 OCR 与二维码结果。备份用 `backup::create_backup(&core.db, &core.data_dir, destination, app_version)`，版本由宿主提供。
- `clipboard_ops::prepare_clipboard_payload(content, content_type, html, rich).await` 只写剪贴板，`paste_text_directly(&core, text).await` 直接粘贴。使用计数与时间戳由粘贴流程维护，低层 API 为 `ClipboardRepository::increment_use_count` / `touch_entry`。

## 线程与边界

数据库仓库共享一把 `Arc<Mutex<Connection>>`。查询、图片解码和迁移放后台执行，避免持锁跨 await、持锁重复调用仓库或直接复制打开中的 WAL 数据库。粘贴与 OCR 需要启用时间驱动的 Tokio 运行时，GPUI executor 本身不提供该环境。

宿主维护面板 HWND、是否获得焦点和置顶状态，实现 `disable_panel_focus` 与 `hide_panel`。通过线程安全句柄将请求发往 UI，及时隐藏、释放修饰键，粘贴后清除导航状态。核心通过前台事件追踪外部目标并在恢复后复核，失败时向用户显示错误。请在 Windows 上另行验收真实焦点切换、多格式粘贴、OCR 和快捷键。

阶段 3 留在 `src-tauri/` 的部分包括托盘、单实例、更新、全局快捷键注册和钩子、窗口与拖放、资源授权、系统通知、接力密钥库、云同步、MQTT、文件传输及系统集成。GPUI 不需要链接 Tauri。两端的 Cargo 测试独立运行，测试壳层时 Cargo 不会代跑路径依赖的单元测试。

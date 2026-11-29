# Windows performance baseline checklist

Use this checklist before publishing a Windows maintenance release when performance-related changes land.

## Environment

- Windows 10/11 x64
- TieZ release build (`TieZ_*_x64-setup.exe`)
- Task Manager or Process Explorer for process metrics
- Optional: Chrome DevTools Performance for the Tauri webview

## Scenarios

| Scenario | Steps | Metrics |
| --- | --- | --- |
| Idle (edge docking off) | Launch app, leave main window visible for 10 minutes | CPU %, working set, private bytes |
| Idle (edge docking on) | Enable edge docking, dock window to top edge, wait 10 minutes | CPU % should stay low vs fixed 150ms polling baseline |
| Rapid copy | Copy 50 mixed text/rich-text/image clips in 2 minutes | Peak memory, UI responsiveness |
| List scroll | Load 300+ history entries, scroll quickly for 30 seconds | FPS / scripting time in DevTools |
| Settings churn | Toggle 10 settings while list is visible | React Profiler: `App` rerender count should not spike on unrelated toggles |
| Cloud sync (if enabled) | Copy 20 items with auto-sync on | Sync should coalesce within ~5s, not run 20 immediate cycles |

## Regression signals

- Idle CPU constantly above ~1% with no user input
- WebView memory climbing linearly while only scrolling
- Clipboard capture delay >2s for plain text on Windows
- Edge-docked window fails to restore on mouse hover

## Related optimizations (0.3.10+)

- Adaptive edge-docking monitor (event wake + 150ms/800ms intervals)
- Cached quick-paste modifier in global hook path
- Deferred rich-text snapshot generation via `IntersectionObserver`
- Cloud sync request debounce (5s)
- Clipboard pipeline reuse + shorter monitor mutex hold during settle delay
- Session image-hash cache during deduplication
- `get_clipboard_history_summaries` for lighter list payloads

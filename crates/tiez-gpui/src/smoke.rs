//! Stage-2 automated end-to-end smoke suite.
//!
//! Runs against an isolated `--data-dir` (mandatory for `--smoke`), drives
//! the REAL pipeline: `tiez-core` `process_new_entry` injections, live
//! clipboard monitoring, search/filter/pin/tag/reorder/delete/clear flows,
//! theme write-back, `WS_EX_NOACTIVATE` toggle, multi-monitor placement
//! bounds, the global hotkey, and the full paste closed loop
//! (`core.copy_entry` → focus restore → real keystroke into a helper window,
//! with CF_UNICODETEXT / `HTML Format` / CF_DIB+PNG coverage checks).
//! Prints a report and exits; never touches a production database.
//!
//! Harness notes:
//! - `Window::dispatch_action` defers to the next effect flush; every
//!   dispatch is followed by a flush update + settle sleep before reads.
//! - State that depends on request→reply round trips or events is asserted
//!   with poll loops, never one-shot reads.

#![cfg(windows)]

use std::os::windows::process::CommandExt as _;

use base64::Engine as _;
use gpui::{AsyncApp, Context, Focusable as _, WindowHandle, prelude::*};

use crate::model::{Category, PanelModel};
use crate::ops::OpRequest;
use crate::win32;

const MARKER: &str = "SMOKE_PASTE_OK_42";
const RICH_TEXT_MARK: &str = "MEET_NOTES_RICH";
const LIVE_CLIP_MARK: &str = "LIVE_CLIP_MONITOR_99";
const TAG_A: &str = "smoke-tag";
const TAG_B: &str = "smoke-test";

fn step(report: &mut Vec<String>, ok: bool, line: String, pass: &mut bool) {
    report.push(format!("{line} {}", if ok { "OK" } else { "FAIL" }));
    *pass &= ok;
}

/// Dispatch an action, then flush gpui's deferred action queue and give the
/// UI a moment to settle, so subsequent reads observe the effect.
async fn dispatch_act(
    handle: &WindowHandle<PanelModel>,
    cx: &mut AsyncApp,
    action: Box<dyn gpui::Action>,
) {
    let _ = handle.update(cx, |_m, window, cx| {
        window.dispatch_action(action, cx);
    });
    sleep_ms(cx, 150).await;
    let _ = handle.update(cx, |_m, _w, _cx| {}); // flush deferred actions
    sleep_ms(cx, 250).await;
}

/// Poll a predicate against the model until it holds or ~6s elapse.
/// Returns the last observed sample for reporting.
async fn poll_until<T: Clone + Default>(
    cx: &mut AsyncApp,
    handle: &WindowHandle<PanelModel>,
    mut f: impl FnMut(&mut PanelModel, &mut Context<PanelModel>) -> (bool, T),
) -> Option<T> {
    let last = T::default();
    for _ in 0..30 {
        let sample = handle
            .update(cx, |m, _w, cx| {
                let (done, sample) = f(m, cx);
                if done { Some(sample) } else { None }
            })
            .ok()
            .flatten();
        if let Some(sample) = sample {
            return Some(sample);
        }
        sleep_ms(cx, 200).await;
    }
    handle
        .update(cx, |m, _w, cx| f(m, cx).1)
        .ok()
        .or_else(|| Some(last))
}

pub async fn run(handle: WindowHandle<PanelModel>, cx: &mut AsyncApp) {
    let mut report: Vec<String> = Vec::new();
    let mut pass = true;

    // ------------------------------------------------------------------
    // 0. Panel ready (summon + focus)
    // ------------------------------------------------------------------
    sleep_ms(cx, 1500).await;
    if !panel_ready(&handle, cx).await {
        win32::send_toggle_hotkey();
        sleep_ms(cx, 1500).await;
    }
    let ready = panel_ready(&handle, cx).await;
    step(&mut report, ready, "panel summoned and focused".into(), &mut pass);
    if !ready {
        finish(&report, pass);
    }

    let ops_tx = handle
        .update(cx, |m, _w, _cx| m.ops_tx.clone())
        .expect("model access");

    // A fresh isolated DB seeds `app.persistent='false'` (session-only).
    // Force persistence so injections behave like the production default.
    let _ = ops_tx.send(OpRequest::SaveSetting {
        key: "app.persistent".into(),
        value: "true".into(),
    });
    sleep_ms(cx, 300).await;

    // ------------------------------------------------------------------
    // 1. Inject entries through the real pipeline (process_new_entry)
    // ------------------------------------------------------------------
    let image_data_url = sample_gradient_png_data_url();
    let file_path = sample_text_file();

    let _ = ops_tx.send(OpRequest::InjectEntry {
        data: tiez_core::services::clipboard::ClipboardData::Text(format!(
            "{MARKER} plain text note"
        )),
        source: "SmokeInject.exe".into(),
    });
    sleep_ms(cx, 250).await;
    let _ = ops_tx.send(OpRequest::InjectEntry {
        data: tiez_core::services::clipboard::ClipboardData::Text(
            "会议纪要：阶段 2 验证 中文内容 injection".into(),
        ),
        source: "SmokeInject.exe".into(),
    });
    sleep_ms(cx, 250).await;
    let _ = ops_tx.send(OpRequest::InjectEntry {
        data: tiez_core::services::clipboard::ClipboardData::RichText {
            text: format!("{RICH_TEXT_MARK} bold draft"),
            html: format!("<p>{RICH_TEXT_MARK} <b>bold</b> draft</p>"),
        },
        source: "SmokeInject.exe".into(),
    });
    sleep_ms(cx, 250).await;
    let _ = ops_tx.send(OpRequest::InjectEntry {
        data: tiez_core::services::clipboard::ClipboardData::Image {
            data_url: image_data_url.clone(),
        },
        source: "SmokeInject.exe".into(),
    });
    sleep_ms(cx, 250).await;
    let _ = ops_tx.send(OpRequest::InjectEntry {
        data: tiez_core::services::clipboard::ClipboardData::Files(vec![file_path.clone()]),
        source: "SmokeInject.exe".into(),
    });

    let (updated, entries_len, has_marker) = poll_until(
        cx,
        &handle,
        |m, _cx| {
            (
                m.counters.clipboard_updated >= 5
                    && m.entries.len() >= 5
                    && m.entries.iter().any(|e| e.content.contains(MARKER)),
                (
                    m.counters.clipboard_updated,
                    m.entries.len(),
                    m.entries.iter().any(|e| e.content.contains(MARKER)),
                ),
            )
        },
    )
    .await
    .unwrap_or((0, 0, false));
    step(
        &mut report,
        updated >= 5 && entries_len >= 5 && has_marker,
        format!("pipeline injects → ClipboardUpdated events: updated={updated} entries={entries_len} marker={has_marker}"),
        &mut pass,
    );

    // ------------------------------------------------------------------
    // 2. Live clipboard monitoring: capture a write from ANOTHER process
    //    (same-process writes are app-originated by definition, so an
    //    external PowerShell writer proves the listener path).
    // ------------------------------------------------------------------
    let updated_before = handle
        .update(cx, |m, _w, _cx| m.counters.clipboard_updated)
        .unwrap_or(0);
    let live = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("Set-Clipboard -Value '{LIVE_CLIP_MARK}'"),
        ])
        .output();
    let live_spawned = live.as_ref().is_ok_and(|o| o.status.success());
    let (updated_after, has_live) = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let grew = m.counters.clipboard_updated > updated_before;
            let present = m.entries.iter().any(|e| e.content.contains(LIVE_CLIP_MARK));
            (grew && present, (m.counters.clipboard_updated, present))
        },
    )
    .await
    .unwrap_or((updated_before, false));
    step(
        &mut report,
        live_spawned && updated_after > updated_before && has_live,
        format!("live monitor capture (external writer): spawned={live_spawned} {updated_before}→{updated_after} entry_present={has_live}"),
        &mut pass,
    );

    // ------------------------------------------------------------------
    // 3. Search: real keystrokes into the IME-safe input
    // ------------------------------------------------------------------
    refocus(&handle, cx).await;
    win32::send_unicode_text(MARKER);
    let (input_value, filtered, selected) = poll_until(
        cx,
        &handle,
        |m, cx| {
            let v = m.input.read(cx).value().to_string();
            (
                v.contains(MARKER) && m.filtered.len() >= 1 && m.selected == 0,
                (v, m.filtered.len(), m.selected),
            )
        },
    )
    .await
    .unwrap_or((String::new(), 0, 0));
    step(
        &mut report,
        input_value.contains(MARKER) && filtered >= 1 && selected == 0,
        format!("type→search: query={input_value:?} filtered={filtered}"),
        &mut pass,
    );

    // Binding overrides: the LAST matching binding for the nav keys inside
    // the "Input" context must be ours, not the editor's caret action.
    let binds_ok = handle
        .update(cx, |_m, _w, cx| crate::model::verify_keybinding_overrides(cx))
        .unwrap_or(false);
    step(
        &mut report,
        binds_ok,
        "keybinding overrides (enter→paste, down→next, esc→dismiss)".into(),
        &mut pass,
    );

    // ------------------------------------------------------------------
    // 4. Category filter (image) on the server-side history query
    // ------------------------------------------------------------------
    clear_query(&handle, cx).await;
    set_category(&handle, cx, Category::Image).await;
    let (n, all_images, diag) = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let ok = m.filtered.len() >= 1
                && m.filtered.iter().all(|&i| m.entries[i].content_type == "image");
            let diag = format!(
                "query_empty={} cat={:?} entries={} filtered={} loading={} epoch={}",
                m.query.is_empty(),
                m.category,
                m.entries.len(),
                m.filtered.len(),
                m.loading,
                m.request_epoch
            );
            (ok, (m.filtered.len(), ok, diag))
        },
    )
    .await
    .unwrap_or((0, false, "poll exhausted".into()));
    step(
        &mut report,
        n >= 1 && all_images,
        format!("category filter image: n={n} all_images={all_images} [{diag}]"),
        &mut pass,
    );
    set_category(&handle, cx, Category::All).await;

    // ------------------------------------------------------------------
    // 5. Session-only (negative id) entry → pin → positive persisted id
    // ------------------------------------------------------------------
    let _ = ops_tx.send(OpRequest::SaveSetting {
        key: "app.persistent".into(),
        value: "false".into(),
    });
    sleep_ms(cx, 300).await;
    let _ = ops_tx.send(OpRequest::InjectEntry {
        data: tiez_core::services::clipboard::ClipboardData::Text(
            "SESSION_ONLY_NEGATIVE_ID_ENTRY".into(),
        ),
        source: "SmokeInject.exe".into(),
    });
    let session_id = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let found = m
                .entries
                .iter()
                .find(|e| e.content.contains("SESSION_ONLY_NEGATIVE_ID_ENTRY"))
                .map(|e| e.id);
            (found.is_some_and(|id| id < 0), found)
        },
    )
    .await
    .unwrap_or(None);
    step(
        &mut report,
        session_id.is_some_and(|id| id < 0),
        format!("session entry got negative id: {session_id:?}"),
        &mut pass,
    );
    let _ = ops_tx.send(OpRequest::SaveSetting {
        key: "app.persistent".into(),
        value: "true".into(),
    });
    sleep_ms(cx, 300).await;

    let mut converted_ok = false;
    if let Some(neg) = session_id.filter(|id| *id < 0) {
        let _ = ops_tx.send(OpRequest::Pin { id: neg, pinned: true });
        converted_ok = poll_until(
            cx,
            &handle,
            |m, _cx| {
                let done = m.entries.iter().any(|e| {
                    e.id > 0 && e.content.contains("SESSION_ONLY_NEGATIVE_ID_ENTRY") && e.is_pinned
                });
                (done, done)
            },
        )
        .await
        .unwrap_or(false);
    }
    step(
        &mut report,
        converted_ok,
        "pin negative id → persisted positive id (is_pinned in DB)".into(),
        &mut pass,
    );

    // ------------------------------------------------------------------
    // 6. Tags: set_tags on the marker entry, colors, pin, tag filter
    // ------------------------------------------------------------------
    let marker_id = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let found = m.entries.iter().find(|e| e.content.contains(MARKER)).map(|e| e.id);
            (found.is_some(), found)
        },
    )
    .await
    .unwrap_or(None);
    let mut tags_ok = false;
    if let Some(id) = marker_id {
        let _ = handle.update(cx, |model, window, cx| {
            if model.select_entry(id) {
                model.on_tag_editor(&crate::model::TagEditorAct, window, cx);
            }
        });
        let editor_opened = poll_until(cx, &handle, |model, _cx| {
            let ready = matches!(model.overlay, crate::model::Overlay::TagEditor { .. });
            (ready, ready)
        }).await.unwrap_or(false);
        if editor_opened {
            let _ = handle.update(cx, |model, window, cx| {
                model.toggle_entry_tag(TAG_A, cx);
                model.toggle_entry_tag(TAG_B, cx);
                model.on_paste_selected(&crate::model::PasteSelected, window, cx);
            });
        }
        tags_ok = poll_until(
            cx,
            &handle,
            |m, _cx| {
                let done = m
                    .entries
                    .iter()
                    .any(|e| e.content.contains(MARKER) && e.tags.iter().any(|t| t == TAG_A))
                    && m.tags_info.contains_key(TAG_A);
                (done, done)
            },
        )
        .await
        .unwrap_or(false);
    }
    step(&mut report, tags_ok, "set_tags persisted (entry.tags + tags_info)".into(), &mut pass);

    let _ = ops_tx.send(OpRequest::SetTagColor {
        tag: TAG_A.to_string(),
        color: "#ff5252".into(),
    });
    let color_ok = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let ok = m.tag_colors.get(TAG_A).map(|c| c == "#ff5252").unwrap_or(false);
            (ok, ok)
        },
    )
    .await
    .unwrap_or(false);
    step(&mut report, color_ok, "TagRepository::set_color/get_colors roundtrip".into(), &mut pass);

    // Pin the marker entry as well so reorder below has two pinned rows.
    let mut marker_pinned_ok = marker_id.is_none(); // nothing to pin → vacuous
    if let Some(id) = marker_id {
        let _ = ops_tx.send(OpRequest::Pin { id, pinned: true });
        marker_pinned_ok = poll_until(
            cx,
            &handle,
            |m, _cx| {
                let done = m
                    .entries
                    .iter()
                    .any(|e| e.content.contains(MARKER) && e.is_pinned && e.id > 0);
                (done, done)
            },
        )
        .await
        .unwrap_or(false);
    }
    step(
        &mut report,
        marker_pinned_ok,
        format!("pin marker entry reflected in list (id={marker_id:?})"),
        &mut pass,
    );

    set_category(&handle, cx, Category::Tag(TAG_A.to_string())).await;
    let tag_filter_ok = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let ok = m.filtered.len() >= 1
                && m.filtered.iter().all(|&i| m.entries[i].tags.iter().any(|t| t == TAG_A));
            (ok, ok)
        },
    )
    .await
    .unwrap_or(false);
    step(&mut report, tag_filter_ok, "tag filter → get_tag_items".into(), &mut pass);
    set_category(&handle, cx, Category::All).await;

    // ------------------------------------------------------------------
    // 7. reorder_pins: swap the first two pinned entries
    // ------------------------------------------------------------------
    let pinned_ids = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let ids: Vec<i64> = m.entries.iter().filter(|e| e.is_pinned).map(|e| e.id).collect();
            (ids.len() >= 2, Some(ids))
        },
    )
    .await
    .flatten()
    .unwrap_or_default();
    let reorder_ok = if pinned_ids.len() >= 2 {
        let mut order = pinned_ids.clone();
        order.swap(0, 1);
        let n = order.len() as i64;
        let orders: Vec<(i64, i64)> =
            order.iter().enumerate().map(|(i, &id)| (id, n - i as i64)).collect();
        let _ = ops_tx.send(OpRequest::ReorderPins { orders });
        poll_until(
            cx,
            &handle,
            |m, _cx| {
                let now: Vec<i64> =
                    m.entries.iter().filter(|e| e.is_pinned).map(|e| e.id).collect();
                let ok = now.len() >= 2 && now[0] == order[0] && now[1] == order[1];
                (ok, ok)
            },
        )
        .await
        .unwrap_or(false)
    } else {
        // Degenerate but valid: a single pinned row needs no reorder.
        pinned_ids.len() == 1
    };
    step(
        &mut report,
        reorder_ok,
        format!("reorder_pins persisted and reflected in reload (pinned={})", pinned_ids.len()),
        &mut pass,
    );

    // ------------------------------------------------------------------
    // 8. delete: remove one unpinned entry
    // ------------------------------------------------------------------
    let victim = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let found = m
                .entries
                .iter()
                .find(|e| e.content.contains("中文内容"))
                .map(|e| e.id);
            (found.is_some(), found)
        },
    )
    .await
    .unwrap_or(None);
    let mut delete_ok = false;
    if let Some(id) = victim {
        let _ = ops_tx.send(OpRequest::Delete { id });
        delete_ok = poll_until(
            cx,
            &handle,
            |m, _cx| {
                let gone = !m.entries.iter().any(|e| e.id == id);
                (gone, gone)
            },
        )
        .await
        .unwrap_or(false);
    }
    step(
        &mut report,
        delete_ok,
        format!("delete persisted (entry removed after reload, victim={victim:?})"),
        &mut pass,
    );

    // ------------------------------------------------------------------
    // 9. clear_history: pinned/tagged survive, the rest goes
    // ------------------------------------------------------------------
    let _ = ops_tx.send(OpRequest::ClearHistory);
    let clear_ok = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let ok = !m.entries.is_empty()
                && m.entries.iter().all(|e| e.is_pinned || !e.tags.is_empty())
                && m.entries.iter().any(|e| e.content.contains(MARKER));
            (ok, ok)
        },
    )
    .await
    .unwrap_or(false);
    step(
        &mut report,
        clear_ok,
        "clear_history keeps pinned/tagged rows".into(),
        &mut pass,
    );

    // Re-inject the rich + image entries that clear_history legitimately
    // removed (they were unpinned and untagged); later steps paste them.
    let _ = ops_tx.send(OpRequest::InjectEntry {
        data: tiez_core::services::clipboard::ClipboardData::RichText {
            text: format!("{RICH_TEXT_MARK} bold draft"),
            html: format!("<p>{RICH_TEXT_MARK} <b>bold</b> draft</p>"),
        },
        source: "SmokeInject.exe".into(),
    });
    sleep_ms(cx, 300).await;
    let _ = ops_tx.send(OpRequest::InjectEntry {
        data: tiez_core::services::clipboard::ClipboardData::Image {
            data_url: image_data_url.clone(),
        },
        source: "SmokeInject.exe".into(),
    });
    let _ = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let ok = m.entries.iter().any(|e| e.content_type == "image")
                && m.entries.iter().any(|e| e.content.contains(RICH_TEXT_MARK));
            (ok, ok)
        },
    )
    .await;

    // ------------------------------------------------------------------
    // 10. Theme write-back: save app.color_mode → SettingsChanged event
    // ------------------------------------------------------------------
    let (appearance_before, light_before) = handle
        .update(cx, |m, _w, _cx| (m.counters.settings_appearance, m.light))
        .unwrap_or((0, false));
    dispatch_act(&handle, cx, Box::new(crate::model::ToggleThemeAct)).await;
    let theme_ok = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let ok = m.counters.settings_appearance > appearance_before && m.light != light_before;
            (ok, ok)
        },
    )
    .await
    .unwrap_or(false);
    step(
        &mut report,
        theme_ok,
        "theme toggle → save_setting + SettingsChanged{appearance} event".into(),
        &mut pass,
    );

    // ------------------------------------------------------------------
    // 11. WS_EX_NOACTIVATE (pinned mode) toggle reaches the native style
    // ------------------------------------------------------------------
    dispatch_act(&handle, cx, Box::new(crate::model::TogglePinModeAct)).await;
    let (style_on, pinned_flag, hwnd_diag) = handle
        .update(cx, |m, _w, _cx| {
            (
                win32::ex_style_has_noactivate(win32::HWND(m.shared.hwnd() as *mut _)),
                m.pinned_mode,
                m.shared.hwnd(),
            )
        })
        .unwrap_or((false, false, 0));
    step(
        &mut report,
        style_on && pinned_flag,
        format!(
            "noactivate toggle applied: style={style_on} pinned_flag={pinned_flag} (hwnd={hwnd_diag:#x})"
        ),
        &mut pass,
    );

    // ------------------------------------------------------------------
    // 12. Multi-monitor work-area placement bounds
    // ------------------------------------------------------------------
    let bounds_ok = handle
        .update(cx, |m, _w, _cx| {
            let hwnd = m.shared.hwnd();
            if hwnd == 0 || !m.visible {
                return false;
            }
            let h = win32::HWND(hwnd as *mut _);
            match win32::window_rect(h) {
                Some((l, t, r, b)) => {
                    let (wl, wt, wr, wb) = win32::window_monitor_work_area(h);
                    l >= wl && t >= wt && r <= wr && b <= wb
                }
                None => false,
            }
        })
        .unwrap_or(false);
    step(
        &mut report,
        bounds_ok,
        "panel rect inside cursor-monitor work area".into(),
        &mut pass,
    );

    // Restore activate (focusable) mode: the paste loop needs the panel to
    // take OS focus for keyboard search input.
    dispatch_act(&handle, cx, Box::new(crate::model::TogglePinModeAct)).await;
    let restored = handle
        .update(cx, |m, _w, _cx| {
            !win32::ex_style_has_noactivate(win32::HWND(m.shared.hwnd() as *mut _)) && !m.pinned_mode
        })
        .unwrap_or(false);
    step(&mut report, restored, "pinned mode restored to activate mode".into(), &mut pass);

    // ------------------------------------------------------------------
    // 13. Global hotkey end-to-end (registered chord)
    // ------------------------------------------------------------------
    clear_query(&handle, cx).await;
    dispatch_act(&handle, cx, Box::new(crate::model::DismissPanel)).await;
    let (hidden, dismiss_diag) = handle
        .update(cx, |m, _w, _cx| {
            (
                !m.visible,
                format!(
                    "visible={} overlay_open={} query_empty={} tag_only={} pinned_mode={}",
                    m.visible,
                    !matches!(m.overlay, crate::model::Overlay::None),
                    m.query.is_empty(),
                    m.tag_only,
                    m.pinned_mode
                ),
            )
        })
        .unwrap_or((false, "update failed".into()));
    win32::send_toggle_hotkey();
    let shown = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let shown = m.visible;
            (shown, shown)
        },
    )
    .await
    .unwrap_or(false);
    step(
        &mut report,
        hidden && shown,
        format!("hotkey hide→summon cycle (hidden={hidden} shown={shown}) [{dismiss_diag}]"),
        &mut pass,
    );
    win32::send_toggle_hotkey(); // hide again for the paste loop
    sleep_ms(cx, 800).await;

    // ------------------------------------------------------------------
    // 14. Paste closed loop: text entry → focus restore → real keystroke
    // ------------------------------------------------------------------
    let _ = std::fs::remove_file(win32::paste_result_path());
    // Kill leftover paste-target children from earlier runs: stale windows
    // would otherwise race this run's paste target.
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/FI", "WINDOWTITLE eq TieZ GPUI Paste Target"])
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .output();
    sleep_ms(cx, 300).await;
    summon_and_search(&handle, cx, MARKER).await;
    if !win32::spawn_paste_target() {
        report.push("spawn paste target: FAIL".into());
        finish(&report, false);
    }
    // The target takes the foreground (tracked by tiez-core) and the panel
    // auto-hides on activation loss; re-summon for the search.
    sleep_ms(cx, 2500).await;
    // Precondition: tiez-core's foreground tracker must have captured an
    // external window (the paste target); otherwise focus restore aborts.
    let (last_active, panel_hwnd) = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let last = tiez_core::global_state::LAST_ACTIVE_HWND.load(
                std::sync::atomic::Ordering::SeqCst,
            );
            let panel = m.shared.hwnd();
            let ok = last != 0 && last != panel;
            (ok, (last, panel))
        },
    )
    .await
    .unwrap_or((0, 0));
    step(
        &mut report,
        last_active != 0 && last_active != panel_hwnd,
        format!(
            "foreground tracker captured external window: last_active={last_active:#x} panel={panel_hwnd:#x} current_fg={:#x}",
            win32::foreground_hwnd()
        ),
        &mut pass,
    );
    summon_and_search(&handle, cx, MARKER).await;
    dispatch_act(&handle, cx, Box::new(crate::model::PasteSelected)).await;
    let pasted = wait_paste_result(cx, MARKER).await;
    let clip = win32::clipboard_text_now().unwrap_or_default();
    let (paste_done, paste_err) = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let done = !m.pasting && m.paste_status.is_some();
            (done, (m.pasting, m.paste_status.clone()))
        },
    )
    .await
    .unwrap_or((true, None));
    // Note: QueueItemPasted/QueueFinished are emitted by tiez-core's paste
    // QUEUE machinery (quick-paste), not by the panel's copy_entry path —
    // reported but not asserted.
    let (target_hwnd, target_focus) = win32::paste_target_focus_info();
    let target_edit = win32::paste_target_edit_text().unwrap_or_default();
    let fg_now = win32::foreground_hwnd();
    step(
        &mut report,
        pasted && clip.contains(MARKER) && !paste_done,
        format!(
            "text paste loop: landed={pasted} clip={} paste_status={paste_err:?} [fg={fg_now:#x} target={target_hwnd:#x} target_focus={target_focus:#x} edit={target_edit:?}]",
            clip.chars().take(30).collect::<String>()
        ),
        &mut pass,
    );

    // ------------------------------------------------------------------
    // 15. Rich text paste: CF_UNICODETEXT + "HTML Format"
    // ------------------------------------------------------------------
    summon_and_search(&handle, cx, RICH_TEXT_MARK).await;
    dispatch_act(&handle, cx, Box::new(crate::model::PasteSelected)).await;
    let rt_ok = poll_until(
        cx,
        &handle,
        |_m, _cx| {
            let clip = win32::clipboard_text_now().unwrap_or_default();
            let ok = clip.contains(RICH_TEXT_MARK) && win32::clipboard_has_html();
            (ok, ok)
        },
    )
    .await
    .unwrap_or(false);
    step(&mut report, rt_ok, "rich paste: text + HTML Format on clipboard".into(), &mut pass);

    // ------------------------------------------------------------------
    // 16. Image paste: CF_DIB + PNG. Select via the category filter (the
    //     image entry's content is a data URL / file path, not searchable).
    // ------------------------------------------------------------------
    summon_clear(&handle, cx).await;
    set_category(&handle, cx, Category::Image).await;
    let image_selected = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let ok = m.filtered.len() >= 1
                && m.entries[m.filtered[0]].content_type == "image";
            (ok, ok)
        },
    )
    .await
    .unwrap_or(false);
    let _ = handle.update(cx, |m, _w, _cx| m.selected = 0);
    dispatch_act(&handle, cx, Box::new(crate::model::PasteSelected)).await;
    let (dib, png) = poll_until(
        cx,
        &handle,
        |_m, _cx| {
            let (dib, png) = win32::clipboard_has_image();
            (dib && png, (dib, png))
        },
    )
    .await
    .unwrap_or((false, false));
    step(
        &mut report,
        image_selected && dib && png,
        format!("image paste: selected={image_selected} CF_DIB={dib} PNG={png}"),
        &mut pass,
    );
    set_category(&handle, cx, Category::All).await;

    // ------------------------------------------------------------------
    // 17. Plain-text paste (Shift+Enter path): no HTML format
    // ------------------------------------------------------------------
    summon_and_search(&handle, cx, RICH_TEXT_MARK).await;
    dispatch_act(&handle, cx, Box::new(crate::model::PasteSelectedPlain)).await;
    let plain_ok = poll_until(
        cx,
        &handle,
        |_m, _cx| {
            let clip = win32::clipboard_text_now().unwrap_or_default();
            let ok = clip.contains(RICH_TEXT_MARK) && !win32::clipboard_has_html();
            (ok, ok)
        },
    )
    .await
    .unwrap_or(false);
    step(
        &mut report,
        plain_ok,
        "plain paste (rich=false): text without HTML Format".into(),
        &mut pass,
    );

    // ------------------------------------------------------------------
    // 18. Use-count bookkeeping through the paste flow
    // ------------------------------------------------------------------
    let _ = handle.update(cx, |m, _w, _cx| m.request_list());
    let use_count_ok = poll_until(
        cx,
        &handle,
        |m, _cx| {
            let ok = m
                .entries
                .iter()
                .filter(|e| e.content.contains(MARKER) || e.content.contains(RICH_TEXT_MARK))
                .any(|e| e.use_count >= 1);
            (ok, ok)
        },
    )
    .await
    .unwrap_or(false);
    step(&mut report, use_count_ok, "use_count incremented by paste flow".into(), &mut pass);

    // ------------------------------------------------------------------
    // Final
    // ------------------------------------------------------------------
    win32::log_memory("smoke final");
    finish(&report, pass);
}

// ---------------------------------------------------------------------------

async fn panel_ready(handle: &WindowHandle<PanelModel>, cx: &mut AsyncApp) -> bool {
    handle
        .update(cx, |m, w, cx| {
            let input_focused = m.input.read(cx).focus_handle(cx).is_focused(w);
            input_focused && w.is_window_active() && m.visible
        })
        .unwrap_or(false)
}

async fn refocus(handle: &WindowHandle<PanelModel>, cx: &mut AsyncApp) {
    let (visible, active) = handle
        .update(cx, |m, w, _cx| (m.visible, w.is_window_active()))
        .unwrap_or((false, false));
    if !visible {
        win32::send_toggle_hotkey();
        sleep_ms(cx, 1500).await;
        return;
    }
    if !active {
        // Visible but not OS-active: activate directly (a hotkey toggle
        // would HIDE the visible panel).
        let _ = handle.update(cx, |m, _w, _cx| {
            #[cfg(windows)]
            win32::ensure_panel_foreground(win32::HWND(m.shared.hwnd() as *mut _), 10);
        });
        sleep_ms(cx, 600).await;
    }
}

async fn clear_query(handle: &WindowHandle<PanelModel>, cx: &mut AsyncApp) {
    let _ = handle.update(cx, |m, window, cx| {
        m.clear_search(window, cx);
    });
    sleep_ms(cx, 500).await;
}

/// Summon (if hidden) and clear the query, leaving the list unfiltered.
async fn summon_clear(handle: &WindowHandle<PanelModel>, cx: &mut AsyncApp) {
    refocus(handle, cx).await;
    clear_query(handle, cx).await;
}

async fn set_category(handle: &WindowHandle<PanelModel>, cx: &mut AsyncApp, category: Category) {
    let _ = handle.update(cx, |m, _w, cx| {
        m.set_category(category, cx);
    });
    sleep_ms(cx, 300).await;
}

/// Summon via hotkey, focus the input, and type a search query.
async fn summon_and_search(handle: &WindowHandle<PanelModel>, cx: &mut AsyncApp, query: &str) {
    let visible = handle.update(cx, |m, _w, _cx| m.visible).unwrap_or(false);
    if !visible {
        win32::send_toggle_hotkey();
        sleep_ms(cx, 1500).await;
    }
    refocus(handle, cx).await;
    let _ = handle.update(cx, |m, window, cx| {
        m.clear_search(window, cx);
    });
    sleep_ms(cx, 400).await;
    win32::send_unicode_text(query);
    sleep_ms(cx, 600).await;
}

async fn wait_paste_result(cx: &mut AsyncApp, marker: &str) -> bool {
    let mut last_diag = String::new();
    for _ in 0..30 {
        // Decisive: read the target Edit control directly.
        if let Some(text) = win32::paste_target_edit_text() {
            if text.contains(marker) {
                return true;
            }
            let (_t, focus) = win32::paste_target_focus_info();
            last_diag = format!("edit={text:?} focus={focus:#x} fg={:#x}", win32::foreground_hwnd());
        }
        if let Ok(text) = std::fs::read_to_string(win32::paste_result_path()) {
            if text.contains(marker) {
                return true;
            }
        }
        sleep_ms(cx, 500).await;
    }
    eprintln!("[smoke] paste poll exhausted: {last_diag}");
    false
}

async fn sleep_ms(cx: &mut AsyncApp, ms: u64) {
    let (tx, rx) = smol::channel::bounded::<()>(1);
    cx.background_spawn(async move {
        smol::Timer::after(std::time::Duration::from_millis(ms)).await;
        let _ = tx.send(()).await;
    })
    .detach();
    let _ = rx.recv().await;
}

/// 64×64 gradient PNG as a data URL (deterministic smoke image).
fn sample_gradient_png_data_url() -> String {
    let mut img = image::RgbaImage::new(64, 64);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgba([x as u8 * 4, y as u8 * 4, 180, 255]);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("encode gradient");
    let b64 = base64::engine::general_purpose::STANDARD.encode(out.into_inner());
    format!("data:image/png;base64,{b64}")
}

/// A real temp file for the Files(...) injection.
fn sample_text_file() -> String {
    let path = std::env::temp_dir().join("tiez-gpui-smoke-file-entry.txt");
    let _ = std::fs::write(&path, "smoke file entry payload");
    path.to_string_lossy().into_owned()
}

fn finish(report: &[String], pass: bool) -> ! {
    println!("=== STAGE 2 SMOKE REPORT ===");
    for line in report {
        println!("{line}");
    }
    println!("SMOKE: {}", if pass { "PASS" } else { "FAIL" });
    #[allow(clippy::exit)]
    std::process::exit(if pass { 0 } else { 1 });
}

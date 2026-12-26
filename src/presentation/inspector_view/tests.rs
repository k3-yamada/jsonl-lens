use std::io::Write;
use std::sync::Arc;

use gpui::{AppContext, Entity, Focusable, TestAppContext, VisualTestContext};

use super::LogInspectorView;
use super::actions::{
    CopyRawLine, ExportFiltered, ResetFilters, SelectLast, SelectNext, SelectPrev, ToggleError,
    ToggleFollow, ToggleInvalidOnly, register_keybindings,
};
use crate::domain::LogLevel;
use crate::domain::parser::{parse_jsonl_bytes_from_line, parse_jsonl_str};
use crate::infra::file_exporter::FileLogExporter;
use crate::infra::file_source::FileLogSource;
use crate::infra::sample_source::{SampleLogSource, sample_jsonl};
use crate::infra::stdin_source::{StdinLogSource, StreamingStdinSource};
use crate::test_util::TempFileGuard;
use crate::usecase::port::{LogExporter, LogSource, LogUpdate};

async fn open_inspector_window(
    source: Arc<dyn LogSource>,
    exporter: Option<Arc<dyn LogExporter>>,
    cx: &mut TestAppContext,
) -> (VisualTestContext, Entity<LogInspectorView>) {
    let window = cx
        .update(|cx| {
            cx.open_window(Default::default(), move |window, cx| {
                let view = cx.new(|cx| {
                    let view = LogInspectorView::new(source, cx);
                    match exporter {
                        Some(exp) => view.with_exporter(exp),
                        None => view,
                    }
                });
                view.focus_handle(cx).focus(window, cx);
                view
            })
        })
        .await
        .unwrap();
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    vcx.run_until_parked();
    let view = window.root(&mut vcx).unwrap();
    (vcx, view)
}

fn make_jsonl_lines(start: usize, count: usize, format_line: impl Fn(usize) -> String) -> String {
    let mut out = String::new();
    for i in start..(start + count) {
        out.push_str(&format_line(i));
        out.push('\n');
    }
    out
}

fn make_error_lines(start: usize, count: usize) -> String {
    make_jsonl_lines(start, count, |i| {
        format!(r#"{{"level":"ERROR","service":"api","msg":"err {i}"}}"#)
    })
}

#[core::prelude::v1::test]
fn parses_standard_pino_and_malformed_lines() {
    let entries = parse_jsonl_str(sample_jsonl());
    assert_eq!(entries.len(), 12);
    assert_eq!(entries[0].level, LogLevel::Info);
    assert_eq!(entries[4].level, LogLevel::Error);
    assert_eq!(entries[6].level, LogLevel::Warn);
    assert_eq!(entries[7].level, LogLevel::Error);
    assert!(!entries[9].is_valid_json);
}

#[gpui::test]
fn filters_by_structured_field_and_negation(cx: &mut TestAppContext) {
    let source: Arc<dyn LogSource> = Arc::new(SampleLogSource);
    let view = cx.new(|cx| LogInspectorView::new(source, cx));
    cx.run_until_parked();

    view.update(cx, |v, cx| v.set_query("service:checkout", cx));
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 2);

    // Negation filter excludes ERROR entries
    view.update(cx, |v, cx| v.set_query("service:checkout -level:error", cx));
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 1);
    assert_eq!(
        view.read_with(cx, |v, _| v.selected_entry().map(|e| e.message.to_string())),
        Some("Order created".to_string())
    );

    // Clicking a field appends key:value token
    view.update(cx, |v, cx| {
        v.append_field_filter("region", "ap-northeast-1", cx)
    });
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 1);
}

#[gpui::test]
async fn search_accepts_all_shortcut_characters_and_restores_shortcuts_after_escape(
    cx: &mut TestAppContext,
) {
    cx.update(register_keybindings);

    let (mut cx, view) = open_inspector_window(Arc::new(SampleLogSource), None, cx).await;

    // Enter search mode via `/` keybinding
    cx.simulate_keystrokes("/");
    assert!(view.read_with(&cx, |v, _| v.search_focused));

    // Type ALL characters that overlap with shortcuts: c, C, e, E, f, g, G, j, k, r, 0-7, /
    cx.simulate_input("cCeEfgGjkr01234567/");
    assert!(view.read_with(&cx, |v, _| v.search_focused));
    assert_eq!(
        view.read_with(&cx, |v, _| v.query().to_string()),
        "cCeEfgGjkr01234567/"
    );

    // Exit search mode via Escape, then verify shortcuts work again (`0` resets filters, `j` moves down)
    cx.simulate_keystrokes("escape");
    assert!(!view.read_with(&cx, |v, _| v.search_focused));

    cx.simulate_keystrokes("0");
    assert_eq!(view.read_with(&cx, |v, _| v.query().to_string()), "");
    assert_eq!(view.read_with(&cx, |v, _| v.filtered_len()), 12);

    cx.simulate_keystrokes("j");
    assert_eq!(
        view.read_with(&cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(2)
    );
}

#[gpui::test]
async fn typing_service_checkout_char_by_char_keeps_line_12_selected(cx: &mut TestAppContext) {
    cx.update(register_keybindings);

    let (mut cx, view) = open_inspector_window(Arc::new(SampleLogSource), None, cx).await;

    // Jump to last entry (line #12, service:checkout)
    cx.simulate_keystrokes("shift-g");
    assert_eq!(
        view.read_with(&cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(12)
    );

    // Enter search mode and type `service:checkout` one character at a time
    cx.simulate_keystrokes("/");
    for ch in "service:checkout".chars() {
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        cx.simulate_input(s);
        assert_eq!(
            view.read_with(&cx, |v, _| v.selected_entry().map(|e| e.line_number)),
            Some(12),
            "line #12 should stay selected while typing `{}`",
            view.read_with(&cx, |v, _| v.query().to_string())
        );
    }

    assert_eq!(
        view.read_with(&cx, |v, _| v.query().to_string()),
        "service:checkout"
    );
    assert_eq!(view.read_with(&cx, |v, _| v.filtered_len()), 2);
}

#[gpui::test]
async fn visual_action_dispatch_moves_selection_and_toggles_levels(cx: &mut TestAppContext) {
    let (mut cx, view) = open_inspector_window(Arc::new(SampleLogSource), None, cx).await;

    let focus = view.read_with(&cx, |v, _| v.focus_handle.clone());
    assert_eq!(view.read_with(&cx, |v, _| v.filtered_len()), 12);

    cx.update(|window, cx| {
        focus.dispatch_action(&SelectNext, window, cx);
        focus.dispatch_action(&SelectNext, window, cx);
        focus.dispatch_action(&SelectPrev, window, cx);
    });
    assert_eq!(
        view.read_with(&cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(2)
    );

    cx.update(|window, cx| {
        focus.dispatch_action(&SelectLast, window, cx);
    });
    assert_eq!(
        view.read_with(&cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(12)
    );

    // Hide ERROR entries (3 errors in sample data)
    cx.update(|window, cx| {
        focus.dispatch_action(&ToggleError, window, cx);
    });
    assert_eq!(view.read_with(&cx, |v, _| v.filtered_len()), 9);

    cx.update(|window, cx| {
        focus.dispatch_action(&ToggleInvalidOnly, window, cx);
    });
    assert_eq!(view.read_with(&cx, |v, _| v.filtered_len()), 1);

    cx.update(|window, cx| {
        focus.dispatch_action(&ResetFilters, window, cx);
    });
    assert_eq!(view.read_with(&cx, |v, _| v.filtered_len()), 12);
}

#[gpui::test]
async fn loads_from_file_and_stdin_sources_and_surfaces_errors(cx: &mut TestAppContext) {
    let guard = TempFileGuard::unique("jsonl_lens_clean_arch_test");
    {
        let mut file = std::fs::File::create(guard.path()).unwrap();
        writeln!(
            file,
            r#"{{"timestamp":"2026-12-22T00:00:01Z","level":"ERROR","service":"worker","message":"disk full","code":28}}"#
        )
        .unwrap();
        writeln!(
            file,
            r#"{{"timestamp":"2026-12-22T00:00:02Z","level":"INFO","service":"worker","message":"recovered"}}"#
        )
        .unwrap();
    }

    let file_source: Arc<dyn LogSource> = Arc::new(FileLogSource::new(guard.to_path_buf()));
    let file_view = cx.new(|cx| LogInspectorView::new(file_source, cx));
    cx.run_until_parked();

    assert_eq!(file_view.read_with(cx, |v, _| v.filtered_len()), 2);
    assert_eq!(
        file_view.read_with(cx, |v, _| v.selected_entry().map(|e| e.message.to_string())),
        Some("disk full".to_string())
    );

    let stdin_source: Arc<dyn LogSource> = Arc::new(StdinLogSource::from_string(
        r#"{"level":"WARN","service":"pipe","message":"from stdin"}"#.to_string(),
    ));
    let stdin_view = cx.new(|cx| LogInspectorView::new(stdin_source, cx));
    cx.run_until_parked();

    assert_eq!(stdin_view.read_with(cx, |v, _| v.filtered_len()), 1);
    assert_eq!(
        stdin_view.read_with(cx, |v, _| v.selected_entry().map(|e| e.message.to_string())),
        Some("from stdin".to_string())
    );

    // Stdin error must surface in the UI instead of silently loading sample logs
    let err_source: Arc<dyn LogSource> = Arc::new(StdinLogSource::from_error(
        "Failed to read stdin: broken pipe",
    ));
    let err_view = cx.new(|cx| LogInspectorView::new(err_source, cx));
    cx.run_until_parked();

    assert_eq!(err_view.read_with(cx, |v, _| v.filtered_len()), 0);
    assert_eq!(
        err_view.read_with(cx, |v, _| v.load_error().map(|s| s.to_string())),
        Some("Failed to read stdin: broken pipe".to_string())
    );
}

#[gpui::test]
async fn background_search_cancels_stale_queries_on_large_datasets(cx: &mut TestAppContext) {
    let raw = make_jsonl_lines(0, 3_000, |i| {
        let svc = if i % 10 == 0 { "checkout" } else { "api" };
        format!(r#"{{"level":"INFO","service":"{svc}","message":"req {i}","idx":{i}}}"#)
    });
    let source: Arc<dyn LogSource> = Arc::new(StdinLogSource::from_string(raw));
    let view = cx.new(|cx| LogInspectorView::new(source, cx));
    cx.run_until_parked();

    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 3_000);

    // Rapidly issue two queries without yielding so the first background search is cancelled.
    view.update(cx, |v, cx| v.set_query("service:api", cx));
    assert!(view.read_with(cx, |v, _| v.searching));

    view.update(cx, |v, cx| v.set_query("service:checkout idx:2990", cx));
    assert!(view.read_with(cx, |v, _| v.searching));

    cx.run_until_parked();
    assert!(!view.read_with(cx, |v, _| v.searching));
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 1);
    assert_eq!(
        view.read_with(cx, |v, _| v.selected_entry().map(|e| e.message.to_string())),
        Some("req 2990".to_string())
    );
}

#[gpui::test]
async fn raw_copy_preserves_original_line_and_export_reopens_cleanly(cx: &mut TestAppContext) {
    let original_line = r#"{"z":1,"a":12345678901234567890123,"f":1.10,"a2":1,"a2":2}"#;
    let second_line = r#"{"level":"INFO","msg":"filtered out"}"#;
    let export_guard = TempFileGuard::unique("jsonl_lens_export_roundtrip_test");

    let source: Arc<dyn LogSource> = Arc::new(StdinLogSource::from_string(format!(
        "  {original_line}  \n{second_line}\n"
    )));
    let exporter: Arc<dyn LogExporter> =
        Arc::new(FileLogExporter::with_path(export_guard.to_path_buf()));

    let (mut cx, view) = open_inspector_window(source, Some(exporter), cx).await;

    let focus = view.read_with(&cx, |v, _| v.focus_handle.clone());
    cx.update(|window, cx| {
        focus.dispatch_action(&CopyRawLine, window, cx);
    });
    let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some(original_line));

    // Filter to only the first line, export to JSONL, and reopen via FileLogSource
    view.update(&mut cx, |v, cx| v.set_query("12345678901234567890123", cx));
    assert_eq!(view.read_with(&cx, |v, _| v.filtered_len()), 1);

    cx.update(|window, cx| {
        focus.dispatch_action(&ExportFiltered, window, cx);
    });

    let reopened = FileLogSource::new(export_guard.to_path_buf())
        .load_entries()
        .unwrap();
    assert_eq!(reopened.len(), 1);
    assert_eq!(reopened[0].raw_json.as_ref(), original_line);
}

#[gpui::test]
async fn search_supports_clipboard_paste_middle_edit_and_ime_commit(cx: &mut TestAppContext) {
    use gpui::{ClipboardItem, EntityInputHandler};

    cx.update(register_keybindings);

    let source: Arc<dyn LogSource> = Arc::new(StdinLogSource::from_string(
        r#"{"level":"INFO","order_id":"ord_9f82a","msg":"決済完了"}
{"level":"ERROR","order_id":"ord_other","msg":"timeout"}"#
            .to_string(),
    ));
    let (mut cx, view) = open_inspector_window(source, None, cx).await;

    // Enter search mode and paste an order ID containing a newline from clipboard
    cx.simulate_keystrokes("/");
    cx.update(|_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(
            "order_id:ord_9f82a\n".to_string(),
        ));
    });
    cx.simulate_keystrokes("ctrl-v");
    assert_eq!(
        view.read_with(&cx, |v, _| v.query().to_string()),
        "order_id:ord_9f82a "
    );
    assert_eq!(view.read_with(&cx, |v, _| v.filtered_len()), 1);

    // Clear via ctrl-u, type partial text, move cursor left to edit in the middle
    cx.simulate_keystrokes("ctrl-u");
    assert_eq!(view.read_with(&cx, |v, _| v.query().to_string()), "");
    cx.simulate_input("timeut");
    cx.simulate_keystrokes("left left");
    cx.simulate_input("o");
    assert_eq!(view.read_with(&cx, |v, _| v.query().to_string()), "timeout");
    assert_eq!(view.read_with(&cx, |v, _| v.filtered_len()), 1);

    // Simulate Japanese IME composition -> commit via EntityInputHandler
    cx.simulate_keystrokes("ctrl-u");
    view.update_in(&mut cx, |v, window, cx| {
        v.replace_and_mark_text_in_range(None, "けっさい", None, window, cx);
    });
    assert_eq!(
        view.read_with(&cx, |v, _| v.query().to_string()),
        "けっさい"
    );
    assert!(view.read_with(&cx, |v, _| v.search_input.marked_range().is_some()));

    view.update_in(&mut cx, |v, window, cx| {
        v.replace_text_in_range(None, "決済完了", window, cx);
    });
    assert_eq!(
        view.read_with(&cx, |v, _| v.query().to_string()),
        "決済完了"
    );
    assert!(view.read_with(&cx, |v, _| v.search_input.marked_range().is_none()));
    assert_eq!(view.read_with(&cx, |v, _| v.filtered_len()), 1);
}

#[gpui::test]
async fn streaming_stdin_and_follow_preserves_older_selection(cx: &mut TestAppContext) {
    use std::io::Cursor;

    let input = concat!(
        r#"{"level":"INFO","service":"stream","msg":"first"}"#,
        "\n",
        r#"{"level":"WARN","service":"stream","msg":"second"}"#,
        "\n",
    );
    let source: Arc<dyn LogSource> = Arc::new(StreamingStdinSource::from_reader(Cursor::new(
        input.as_bytes().to_vec(),
    )));
    let view = cx.new(|cx| LogInspectorView::new(source, cx));

    // Streaming sources start in follow mode and drain until EOF without blocking creation.
    assert!(view.read_with(cx, |v, _| v.is_following()));
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(50));
        cx.run_until_parked();
        if view.read_with(cx, |v, _| v.filtered_len()) == 2 {
            break;
        }
    }
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 2);
    assert_eq!(
        view.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(2)
    );

    // Move to older line #1; incoming entries must NOT steal selection while reading history.
    view.update(cx, |v, cx| v.select_pos(0, cx));
    assert_eq!(
        view.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(1)
    );

    let (batch_a, _) =
        parse_jsonl_bytes_from_line(br#"{"level":"ERROR","service":"stream","msg":"third"}"#, 3);
    view.update(cx, |v, cx| {
        v.apply_log_update(LogUpdate::Append(batch_a), cx)
    });
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 3);
    assert_eq!(
        view.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(1)
    );

    // Jump to the latest row; with follow_mode still ON, next arrival auto-advances to line #4.
    view.update(cx, |v, cx| v.select_pos(2, cx));
    let (batch_b, _) =
        parse_jsonl_bytes_from_line(br#"{"level":"INFO","service":"stream","msg":"fourth"}"#, 4);
    view.update(cx, |v, cx| {
        v.apply_log_update(LogUpdate::Append(batch_b), cx)
    });
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 4);
    assert_eq!(
        view.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(4)
    );
}

#[gpui::test]
async fn scrolling_up_while_following_releases_the_tail_until_scrolled_back_to_the_end(
    cx: &mut TestAppContext,
) {
    use gpui::{Modifiers, ScrollDelta, ScrollEvent, point, px};

    fn scroll_list(cx: &mut VisualTestContext, delta_y: f32) {
        let position = point(px(200.), px(300.));
        cx.simulate_mouse_move(position, None, Modifiers::default());
        cx.simulate_event(ScrollEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.), px(delta_y))),
            ..Default::default()
        });
        cx.run_until_parked();
    }

    let source: Arc<dyn LogSource> =
        Arc::new(StdinLogSource::from_string(make_error_lines(1, 500)));
    let (mut cx, view) = open_inspector_window(source, None, cx).await;
    view.update(&mut cx, |v, cx| {
        v.follow_mode = true;
        v.session.select_last();
        v.sync_scroll();
        cx.notify();
    });
    cx.run_until_parked();
    assert!(view.read_with(&cx, |v, _| v.session.stick_to_tail()));

    // Wheel up: the tail is released, so new rows no longer move the selection
    // (and therefore no longer scroll the list back to the end) (#45).
    scroll_list(&mut cx, 120.);
    assert!(!view.read_with(&cx, |v, _| v.session.stick_to_tail()));
    let (batch, _) = parse_jsonl_bytes_from_line(make_error_lines(501, 3).as_bytes(), 501);
    view.update(&mut cx, |v, cx| {
        v.apply_log_update(LogUpdate::Append(batch), cx)
    });
    assert_eq!(view.read_with(&cx, |v, _| v.filtered_len()), 503);
    assert_eq!(
        view.read_with(&cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(500)
    );

    // Wheel down, but not to the end: still released.
    cx.run_until_parked();
    scroll_list(&mut cx, -30.);
    assert!(!view.read_with(&cx, |v, _| v.session.stick_to_tail()));

    // Wheel down to the end: the tail is pinned again and following continues.
    scroll_list(&mut cx, -1_000_000.);
    assert!(view.read_with(&cx, |v, _| v.session.stick_to_tail()));
    let (batch, _) = parse_jsonl_bytes_from_line(make_error_lines(504, 2).as_bytes(), 504);
    view.update(&mut cx, |v, cx| {
        v.apply_log_update(LogUpdate::Append(batch), cx)
    });
    assert_eq!(
        view.read_with(&cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(505)
    );

    // Paused, then a filter shortens the list so it no longer scrolls: there is
    // no "end" left to reach, so scrolling down resumes following.
    scroll_list(&mut cx, 120.);
    assert!(view.read_with(&cx, |v, _| v.follow_paused()));
    view.update(&mut cx, |v, cx| v.set_query("\"err 50\"", cx));
    cx.run_until_parked();
    assert!(view.read_with(&cx, |v, _| v.filtered_len()) < 15);
    assert!(view.read_with(&cx, |v, _| v.follow_paused()));
    scroll_list(&mut cx, -30.);
    assert!(!view.read_with(&cx, |v, _| v.follow_paused()));
    view.update(&mut cx, |v, cx| v.set_query("", cx));
    cx.run_until_parked();

    // Without follow mode, scrolling never changes the tail state.
    view.update(&mut cx, |v, _| v.follow_mode = false);
    scroll_list(&mut cx, 120.);
    assert!(view.read_with(&cx, |v, _| v.session.stick_to_tail()));
}

#[gpui::test]
async fn retention_eviction_keeps_the_rows_on_screen_in_place(cx: &mut TestAppContext) {
    use gpui::{Modifiers, ScrollDelta, ScrollEvent, point, px};

    let source: Arc<dyn LogSource> = Arc::new(StdinLogSource::from_string(String::new()));
    let window = cx
        .update(|cx| {
            cx.open_window(Default::default(), move |window, cx| {
                let view = cx.new(|cx| LogInspectorView::new(source, cx).with_max_entries(1_000));
                view.focus_handle(cx).focus(window, cx);
                view
            })
        })
        .await
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let view = window.root(&mut cx).unwrap();

    let (initial, _) = parse_jsonl_bytes_from_line(make_error_lines(1, 1_000).as_bytes(), 1);
    view.update(&mut cx, |v, cx| {
        v.follow_mode = true;
        v.apply_log_update(LogUpdate::Append(initial), cx);
        cx.notify();
    });
    cx.run_until_parked();

    // Scroll to the middle of the list (row 400 at the top) and stop following.
    let position = point(px(200.), px(300.));
    cx.simulate_mouse_move(position, None, Modifiers::default());
    cx.simulate_event(ScrollEvent {
        position,
        delta: ScrollDelta::Pixels(point(px(0.), px(1_000_000.))),
        ..Default::default()
    });
    cx.run_until_parked();
    let row_height = px(super::LIST_ROW_HEIGHT);
    view.update(&mut cx, |v, cx| {
        let state = v.scroll_handle.0.borrow();
        state
            .base_handle
            .set_offset(point(px(0.), -(row_height * 400.)));
        drop(state);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(!view.read_with(&cx, |v, _| v.session.stick_to_tail()));
    let top_line = |v: &LogInspectorView| {
        let offset = v.scroll_handle.0.borrow().base_handle.offset();
        let top_pos = (-offset.y / row_height).round() as usize;
        v.session
            .entry_at_filtered_pos(top_pos)
            .map(|e| e.line_number)
    };
    assert_eq!(view.read_with(&cx, |v, _| top_line(v)), Some(401));

    // 100 more rows evict the 100 oldest: the same row must stay at the top (#46).
    let (more, _) = parse_jsonl_bytes_from_line(make_error_lines(1_001, 100).as_bytes(), 1_001);
    view.update(&mut cx, |v, cx| {
        v.apply_log_update(LogUpdate::Append(more), cx);
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(view.read_with(&cx, |v, _| v.dropped_count()), 100);
    assert_eq!(view.read_with(&cx, |v, _| top_line(v)), Some(401));

    // When the rows on screen themselves are evicted, the list shows its first row.
    let (flood, _) = parse_jsonl_bytes_from_line(make_error_lines(1_101, 900).as_bytes(), 1_101);
    view.update(&mut cx, |v, cx| {
        v.apply_log_update(LogUpdate::Append(flood), cx);
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(view.read_with(&cx, |v, _| top_line(v)), Some(1_001));
}

#[gpui::test]
async fn background_search_handles_concurrent_append_replace_and_eviction(cx: &mut TestAppContext) {
    let make_lines = |start: usize, count: usize| {
        make_jsonl_lines(start, count, |i| {
            let lvl = if i % 100 == 0 { "ERROR" } else { "INFO" };
            format!(r#"{{"level":"{lvl}","service":"api","msg":"line {i}"}}"#)
        })
    };

    // Scenario 1: 5,000 lines (50 ERROR), start `level:error` search, append 300 lines (3 ERROR) -> expect 53
    let source1: Arc<dyn LogSource> = Arc::new(StdinLogSource::from_string(make_lines(1, 5_000)));
    let view1 = cx.new(|cx| LogInspectorView::new(source1, cx));
    cx.run_until_parked();
    assert_eq!(view1.read_with(cx, |v, _| v.filtered_len()), 5_000);

    view1.update(cx, |v, cx| v.set_query("level:error", cx));
    assert!(view1.read_with(cx, |v, _| v.searching));
    let (appended, _) = parse_jsonl_bytes_from_line(make_lines(5_001, 300).as_bytes(), 5_001);
    view1.update(cx, |v, cx| {
        v.apply_log_update(LogUpdate::Append(appended), cx)
    });
    cx.run_until_parked();
    assert!(!view1.read_with(cx, |v, _| v.searching));
    assert_eq!(view1.read_with(cx, |v, _| v.filtered_len()), 53);

    // Scenario 2: While `level:error` is searching, replace with 10 INFO-only lines -> expect 0
    view1.update(cx, |v, cx| v.set_query("level:error", cx));
    assert!(view1.read_with(cx, |v, _| v.searching));
    let info_only = make_jsonl_lines(1, 10, |i| format!(r#"{{"level":"INFO","msg":"info {i}"}}"#));
    let (replacement, _) = parse_jsonl_bytes_from_line(info_only.as_bytes(), 1);
    view1.update(cx, |v, cx| {
        v.apply_log_update(LogUpdate::Replace(replacement), cx)
    });
    cx.run_until_parked();
    assert!(!view1.read_with(cx, |v, _| v.searching));
    assert_eq!(view1.read_with(cx, |v, _| v.filtered_len()), 0);
    assert!(view1.read_with(cx, |v, _| v.selected_entry().is_none()));

    // Scenario 3: At retention cap, start `level:error` search, append enough lines to evict front -> ONLY ERROR entries appear
    let source3: Arc<dyn LogSource> = Arc::new(StdinLogSource::from_string(make_lines(1, 3_000)));
    let view3 = cx.new(|cx| LogInspectorView::new(source3, cx).with_max_entries(3_000));
    cx.run_until_parked();
    assert_eq!(view3.read_with(cx, |v, _| v.filtered_len()), 3_000);

    view3.update(cx, |v, cx| v.set_query("level:error", cx));
    assert!(view3.read_with(cx, |v, _| v.searching));
    let (evict_batch, _) = parse_jsonl_bytes_from_line(make_lines(3_001, 250).as_bytes(), 3_001);
    view3.update(cx, |v, cx| {
        v.apply_log_update(LogUpdate::Append(evict_batch), cx)
    });
    cx.run_until_parked();
    assert!(!view3.read_with(cx, |v, _| v.searching));
    assert!(view3.read_with(cx, |v, _| v.dropped_count() > 0));
    view3.read_with(cx, |v, _| {
        assert!(v.filtered_len() > 0);
        for pos in 0..v.filtered_len() {
            assert_eq!(
                v.session.entry_at_filtered_pos(pos).unwrap().level,
                LogLevel::Error,
                "non-ERROR entry leaked into filtered results at pos {pos}"
            );
        }
    });
}

#[gpui::test]
async fn background_search_preserves_follow_at_end_and_keeps_older_selection(
    cx: &mut TestAppContext,
) {
    // Case 1: Follow ON + selected last row -> search + concurrent append + subsequent appends keep following (#33)
    let source1: Arc<dyn LogSource> =
        Arc::new(StdinLogSource::from_string(make_error_lines(1, 3_000)));
    let view1 = cx.new(|cx| LogInspectorView::new(source1, cx));
    cx.run_until_parked();

    view1.update(cx, |v, cx| {
        v.follow_mode = true;
        v.select_pos(2_999, cx);
    });
    assert_eq!(
        view1.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(3_000)
    );

    view1.update(cx, |v, cx| v.set_query("level:error", cx));
    assert!(view1.read_with(cx, |v, _| v.searching));

    // Append 5 lines while search is running
    let (during, _) = parse_jsonl_bytes_from_line(make_error_lines(3_001, 5).as_bytes(), 3_001);
    view1.update(cx, |v, cx| {
        v.apply_log_update(LogUpdate::Append(during), cx)
    });
    cx.run_until_parked();
    assert!(!view1.read_with(cx, |v, _| v.searching));
    assert_eq!(
        view1.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(3_005)
    );

    // Append 3 more batches of 5 lines after search completes -> must keep following to 3,020!
    for batch_ix in 0..3 {
        let start = 3_006 + batch_ix * 5;
        let (batch, _) = parse_jsonl_bytes_from_line(make_error_lines(start, 5).as_bytes(), start);
        view1.update(cx, |v, cx| v.apply_log_update(LogUpdate::Append(batch), cx));
    }
    assert_eq!(view1.read_with(cx, |v, _| v.filtered_len()), 3_020);
    assert_eq!(
        view1.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(3_020)
    );

    // Case 2: Follow ON + viewing a middle row -> search + concurrent append does NOT steal selection (#33)
    view1.update(cx, |v, cx| v.select_pos(100, cx));
    assert_eq!(
        view1.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(101)
    );

    view1.update(cx, |v, cx| v.set_query("service:api", cx));
    assert!(view1.read_with(cx, |v, _| v.searching));
    let (more, _) = parse_jsonl_bytes_from_line(make_error_lines(3_021, 5).as_bytes(), 3_021);
    view1.update(cx, |v, cx| v.apply_log_update(LogUpdate::Append(more), cx));
    cx.run_until_parked();
    assert_eq!(view1.read_with(cx, |v, _| v.filtered_len()), 3_025);
    assert_eq!(
        view1.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(101)
    );
}

#[gpui::test]
async fn zero_match_search_restores_middle_row_and_keeps_tail_follow_on_large_dataset(
    cx: &mut TestAppContext,
) {
    let source: Arc<dyn LogSource> =
        Arc::new(StdinLogSource::from_string(make_error_lines(1, 3_000)));
    let view = cx.new(|cx| LogInspectorView::new(source, cx));
    cx.run_until_parked();

    // Enable follow mode and select a middle row (#101).
    view.update(cx, |v, cx| {
        v.follow_mode = true;
        v.select_pos(100, cx);
    });
    assert_eq!(
        view.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(101)
    );

    // Typo query (0 matches), then fix query -> must return to line #101, NOT line #3,000 (#36).
    view.update(cx, |v, cx| v.set_query("level:errpr", cx));
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 0);

    view.update(cx, |v, cx| v.set_query("level:error", cx));
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 3_000);
    assert_eq!(
        view.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(101)
    );

    // Now select the tail row (#3,000), pass through 0 matches, fix query, and append -> follow continues (#36).
    view.update(cx, |v, cx| v.select_pos(2_999, cx));
    assert_eq!(
        view.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(3_000)
    );

    view.update(cx, |v, cx| v.set_query("level:errpr", cx));
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 0);

    view.update(cx, |v, cx| v.set_query("level:error", cx));
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(3_000)
    );

    let (more, _) = parse_jsonl_bytes_from_line(make_error_lines(3_001, 5).as_bytes(), 3_001);
    view.update(cx, |v, cx| v.apply_log_update(LogUpdate::Append(more), cx));
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 3_005);
    assert_eq!(
        view.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(3_005)
    );
}

#[gpui::test]
async fn reload_large_dataset_with_active_filter_defers_search_and_preserves_selection(
    cx: &mut TestAppContext,
) {
    let make_mixed_lines = |start: usize, count: usize| {
        make_jsonl_lines(start, count, |i| {
            let svc = if i % 10 == 1 { "checkout" } else { "api" };
            format!(r#"{{"level":"INFO","service":"{svc}","msg":"line {i}"}}"#)
        })
    };

    let source: Arc<dyn LogSource> =
        Arc::new(StdinLogSource::from_string(make_mixed_lines(1, 3_000)));
    let view = cx.new(|cx| LogInspectorView::new(source, cx));
    cx.run_until_parked();

    view.update(cx, |v, cx| v.set_query("service:checkout", cx));
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 300);

    view.update(cx, |v, cx| v.select_pos(50, cx));
    let expected_line = view.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number));
    assert_eq!(expected_line, Some(501));

    // Replace with 3,000 fresh lines -> filter must be deferred to background task (#37.1).
    let (fresh, _) = parse_jsonl_bytes_from_line(make_mixed_lines(1, 3_000).as_bytes(), 1);
    view.update(cx, |v, cx| {
        v.apply_log_update(LogUpdate::Replace(fresh), cx)
    });
    assert!(view.read_with(cx, |v, _| v.searching));
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 0);

    cx.run_until_parked();
    assert!(!view.read_with(cx, |v, _| v.searching));
    assert_eq!(
        view.read_with(cx, |v, _| v.query().to_string()),
        "service:checkout"
    );
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 300);
    assert_eq!(
        view.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        expected_line
    );
}

#[cfg(unix)]
#[gpui::test]
async fn named_pipe_reload_does_not_block_and_preserves_loaded_entries(cx: &mut TestAppContext) {
    use std::fs::OpenOptions;

    cx.update(register_keybindings);

    let guard = TempFileGuard::unique("jsonl_lens_view_fifo_test");
    let fifo_path = guard.to_path_buf();
    let _ = std::fs::remove_file(&fifo_path);
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo_path)
        .status()
        .expect("mkfifo should succeed on Unix");
    assert!(status.success());

    // Start writer BEFORE opening the view so the initial FIFO read finishes cleanly.
    let writer_path = fifo_path.clone();
    let writer = std::thread::spawn(move || {
        let mut f = OpenOptions::new().write(true).open(&writer_path).unwrap();
        writeln!(f, r#"{{"level":"INFO","msg":"fifo line 1"}}"#).unwrap();
        writeln!(f, r#"{{"level":"ERROR","msg":"fifo line 2"}}"#).unwrap();
    });

    let file_source = Arc::new(FileLogSource::new(fifo_path));
    let (mut cx, view) = open_inspector_window(file_source.clone(), None, cx).await;
    writer.join().unwrap();

    assert!(!view.read_with(&cx, |v, _| v.loading));
    assert_eq!(view.read_with(&cx, |v, _| v.filtered_len()), 2);
    assert!(!file_source.supports_reload());

    // Press `r` with NO writer attached -> must not block, must keep the 2 loaded lines (#37.2).
    cx.simulate_keystrokes("r");
    cx.run_until_parked();
    assert!(!view.read_with(&cx, |v, _| v.loading));
    assert_eq!(view.read_with(&cx, |v, _| v.filtered_len()), 2);
    assert!(view.read_with(&cx, |v, _| v.load_error().is_none()));
    assert!(
        view.read_with(&cx, |v, _| v.status_message.contains("not supported")),
        "unexpected status message: {}",
        view.read_with(&cx, |v, _| v.status_message.to_string())
    );
}

#[gpui::test]
async fn enabling_follow_during_zero_matches_follows_incoming_lines(cx: &mut TestAppContext) {
    for initial_count in [500_usize, 3_000_usize] {
        let guard = TempFileGuard::unique("jsonl_lens_follow_zero_match");
        let content = make_jsonl_lines(1, initial_count, |i| {
            format!(r#"{{"level":"INFO","msg":"info {i}"}}"#)
        });
        std::fs::write(guard.path(), &content).unwrap();

        let source: Arc<dyn LogSource> = Arc::new(FileLogSource::new(guard.to_path_buf()));
        let (mut vcx, view) = open_inspector_window(source, None, cx).await;
        let focus = view.read_with(&vcx, |v, _| v.focus_handle.clone());

        // 1. Select middle row (#101).
        view.update(&mut vcx, |v, cx| v.select_pos(100, cx));
        assert_eq!(
            view.read_with(&vcx, |v, _| v.selected_entry().map(|e| e.line_number)),
            Some(101)
        );

        // 2. Search `level:error` -> 0 matches.
        view.update(&mut vcx, |v, cx| v.set_query("level:error", cx));
        vcx.run_until_parked();
        assert_eq!(view.read_with(&vcx, |v, _| v.filtered_len()), 0);

        // 3. Turn follow ON while 0 lines match (#39).
        vcx.update(|window, cx| {
            focus.dispatch_action(&ToggleFollow, window, cx);
        });
        assert!(view.read_with(&vcx, |v, _| v.is_following()));
        assert!(view.read_with(&vcx, |v, _| v.session.stick_to_tail()));

        // 4. Append 2 ERROR lines x 3 batches (= 6 matching lines).
        for batch_ix in 0..3 {
            let start = initial_count + 1 + batch_ix * 2;
            let batch_str = format!(
                "{{\"level\":\"ERROR\",\"msg\":\"err {start}\"}}\n{{\"level\":\"ERROR\",\"msg\":\"err {}\"}}\n",
                start + 1
            );
            let (entries, _) = parse_jsonl_bytes_from_line(batch_str.as_bytes(), start);
            view.update(&mut vcx, |v, cx| {
                v.apply_log_update(LogUpdate::Append(entries), cx)
            });
        }

        assert_eq!(view.read_with(&vcx, |v, _| v.filtered_len()), 6);
        assert_eq!(
            view.read_with(&vcx, |v, _| v.session.selected_pos()),
            Some(5),
            "expected follow to track 6th of 6 lines for initial_count={initial_count}"
        );
    }
}

#[gpui::test]
async fn follow_updates_racing_with_reload_are_neither_lost_nor_duplicated(
    cx: &mut TestAppContext,
) {
    use super::PolledUpdate;
    use crate::usecase::session::PreparedEntries;

    fn append_error_lines(path: &std::path::Path, start: usize, count: usize) {
        let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        f.write_all(make_error_lines(start, count).as_bytes())
            .unwrap();
    }

    let guard = TempFileGuard::unique("jsonl_lens_view_reload_race_test");
    std::fs::write(guard.path(), make_error_lines(1, 3_000)).unwrap();
    let file_source = Arc::new(FileLogSource::new(guard.to_path_buf()));
    let source: Arc<dyn LogSource> = file_source.clone();
    let view = cx.new(|cx| LogInspectorView::new(source, cx));
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 3_000);
    view.update(cx, |v, _| {
        v.follow_mode = true;
        v.session.select_last();
    });

    // Case 1: a follow read is in flight when the user reloads (#44).
    append_error_lines(guard.path(), 3_001, 5);
    let in_flight = file_source.poll_follow().unwrap().expect("5 new lines");
    append_error_lines(guard.path(), 3_006, 1);
    view.update(cx, |v, cx| v.reload_async(cx));
    assert!(view.read_with(cx, |v, _| v.loading));

    // Delivered while the reload is still running: dropped, not shown.
    let applied = view.update(cx, |v, cx| {
        v.apply_follow_update(PolledUpdate::Other(in_flight.update), in_flight.receipt, cx)
    });
    assert!(!applied);
    cx.run_until_parked();
    assert!(!view.read_with(cx, |v, _| v.loading));
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 3_006);

    // Case 2: a read taken before the reload is delivered after it: rejected as stale,
    // because the reload already contains those lines.
    append_error_lines(guard.path(), 3_007, 2);
    let before_reload = file_source.poll_follow().unwrap().expect("2 new lines");
    view.update(cx, |v, cx| v.reload_async(cx));
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 3_008);
    let applied = view.update(cx, |v, cx| {
        v.apply_follow_update(
            PolledUpdate::Other(before_reload.update),
            before_reload.receipt,
            cx,
        )
    });
    assert!(!applied);
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 3_008);

    // Case 3: a read that was dropped is returned again by the next poll, so the
    // lines appended meanwhile still reach the list exactly once.
    append_error_lines(guard.path(), 3_009, 3);
    let dropped = file_source.poll_follow().unwrap().expect("3 new lines");
    view.update(cx, |v, _| v.loading = true);
    let applied = view.update(cx, |v, cx| {
        v.apply_follow_update(PolledUpdate::Other(dropped.update), dropped.receipt, cx)
    });
    assert!(!applied);
    view.update(cx, |v, _| v.loading = false);

    let retried = file_source
        .poll_follow()
        .unwrap()
        .expect("same 3 lines again");
    let applied = view.update(cx, |v, cx| {
        v.apply_follow_update(PolledUpdate::Other(retried.update), retried.receipt, cx)
    });
    assert!(applied);
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 3_011);
    assert_eq!(
        view.read_with(cx, |v, _| v.selected_entry().map(|e| e.line_number)),
        Some(3_011)
    );
    assert!(file_source.poll_follow().unwrap().is_none());

    // A rotation (`Replace`) that arrives during a reload is dropped without being
    // committed as well, and the reload result is what ends up on screen.
    std::fs::write(guard.path(), make_error_lines(1, 4)).unwrap();
    let rotated = file_source.poll_follow().unwrap().expect("truncation");
    let prepared = match rotated.update {
        LogUpdate::Replace(entries) => PreparedEntries::from_vec(entries),
        other => panic!("expected Replace, got {other:?}"),
    };
    view.update(cx, |v, cx| v.reload_async(cx));
    let applied = view.update(cx, |v, cx| {
        v.apply_follow_update(PolledUpdate::Replace(prepared), rotated.receipt, cx)
    });
    assert!(!applied);
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 4);
    assert!(file_source.poll_follow().unwrap().is_none());
}

#[gpui::test]
async fn detail_pane_keeps_field_value_visible_for_long_keys(cx: &mut TestAppContext) {
    use gpui::px;

    let long_val_key = "k8s.pod.labels.app.kubernetes.io/another-very-long-key-for-long-values";
    let long_key = "k8s.pod.labels.app.kubernetes.io/very-long-key-name-that-does-not-fit!";
    assert_eq!(long_val_key.len(), 70);
    assert_eq!(long_key.len(), 70);
    let long_value = "x".repeat(80);
    let line = format!(
        r#"{{"level":"INFO","msg":"m","{long_key}":"web-frontend","{long_val_key}":"{long_value}"}}"#
    );
    let source: Arc<dyn LogSource> = Arc::new(StdinLogSource::from_string(line));
    let (mut cx, _view) = open_inspector_window(source, None, cx).await;

    if cfg!(debug_assertions) {
        let detail = cx
            .debug_bounds("detail-pane")
            .expect("detail-pane bounds should be recorded");
        for (ix, (key_sel, val_sel)) in [
            ("field-key-0", "field-value-0"),
            ("field-key-1", "field-value-1"),
        ]
        .into_iter()
        .enumerate()
        {
            let key = cx
                .debug_bounds(key_sel)
                .expect("field-key bounds should be recorded");
            let val = cx
                .debug_bounds(val_sel)
                .expect("field-value bounds should be recorded");
            assert!(
                key.size.width <= px(180.5),
                "expected key {ix} width capped at 180px, got {:?}",
                key.size.width
            );
            assert!(
                val.size.width > px(50.),
                "expected visible value {ix} width > 50px, got {:?}",
                val.size.width
            );
            assert!(
                val.left() >= key.right(),
                "expected value {ix} left {:?} >= key right {:?}",
                val.left(),
                key.right()
            );
            assert!(
                val.right() <= detail.right(),
                "expected value {ix} right {:?} <= detail right {:?}",
                val.right(),
                detail.right()
            );
        }
    }
}

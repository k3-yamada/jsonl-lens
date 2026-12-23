use std::ops::Range;
use std::sync::Arc;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, ElementInputHandler, EntityInputHandler,
    FocusHandle, Focusable, KeyBinding, KeyDownEvent, Pixels, Point, Render, ScrollStrategy,
    SharedString, Task, UTF16Selection, UniformListScrollHandle, Window, actions, canvas, div,
    prelude::*, px, rgb, uniform_list,
};

use crate::domain::timestamp::format_short_timestamp;
use crate::domain::{LogEntry, LogLevel};
use crate::presentation::components::{KeyHint, LevelBadge, theme};
use crate::presentation::search_input::SearchInputBuffer;
use crate::usecase::port::{LogExporter, LogSource, LogUpdate};
use crate::usecase::session::{LogSession, PreparedEntries, filter_snapshot};

enum PolledUpdate {
    Replace(PreparedEntries),
    Other(LogUpdate),
}

const ASYNC_FILTER_THRESHOLD: usize = 2_000;
const STREAM_POLL_INTERVAL: Duration = Duration::from_millis(50);
const FILE_FOLLOW_POLL_INTERVAL: Duration = Duration::from_millis(250);

actions!(
    jsonl_lens,
    [
        SelectNext,
        SelectPrev,
        SelectFirst,
        SelectLast,
        ToggleError,
        ToggleWarn,
        ToggleInfo,
        ToggleDebug,
        ToggleTrace,
        ToggleOther,
        ToggleInvalidOnly,
        ResetFilters,
        ToggleSearch,
        ToggleFollow,
        CopySelectedJson,
        CopyRawLine,
        CopyFilteredLines,
        ExportFiltered,
        ReloadFile,
    ]
);

pub fn register_keybindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("down", SelectNext, Some("LogInspector")),
        KeyBinding::new("j", SelectNext, Some("LogInspector")),
        KeyBinding::new("up", SelectPrev, Some("LogInspector")),
        KeyBinding::new("k", SelectPrev, Some("LogInspector")),
        KeyBinding::new("g", SelectFirst, Some("LogInspector")),
        KeyBinding::new("shift-g", SelectLast, Some("LogInspector")),
        KeyBinding::new("1", ToggleError, Some("LogInspector")),
        KeyBinding::new("2", ToggleWarn, Some("LogInspector")),
        KeyBinding::new("3", ToggleInfo, Some("LogInspector")),
        KeyBinding::new("4", ToggleDebug, Some("LogInspector")),
        KeyBinding::new("5", ToggleTrace, Some("LogInspector")),
        KeyBinding::new("6", ToggleOther, Some("LogInspector")),
        KeyBinding::new("7", ToggleInvalidOnly, Some("LogInspector")),
        KeyBinding::new("0", ResetFilters, Some("LogInspector")),
        KeyBinding::new("/", ToggleSearch, Some("LogInspector")),
        KeyBinding::new("f", ToggleFollow, Some("LogInspector")),
        KeyBinding::new("c", CopySelectedJson, Some("LogInspector")),
        KeyBinding::new("shift-c", CopyRawLine, Some("LogInspector")),
        KeyBinding::new("e", ExportFiltered, Some("LogInspector")),
        KeyBinding::new("shift-e", CopyFilteredLines, Some("LogInspector")),
        KeyBinding::new("r", ReloadFile, Some("LogInspector")),
    ]);
}

pub struct LogInspectorView {
    source: Arc<dyn LogSource>,
    exporter: Option<Arc<dyn LogExporter>>,
    session: LogSession,
    search_input: SearchInputBuffer,
    search_focused: bool,
    follow_mode: bool,
    has_loaded: bool,
    loading: bool,
    searching: bool,
    load_error: Option<SharedString>,
    status_message: SharedString,
    focus_handle: FocusHandle,
    scroll_handle: UniformListScrollHandle,
    _load_task: Option<Task<()>>,
    _search_task: Option<Task<()>>,
    _stream_task: Option<Task<()>>,
    _follow_task: Option<Task<()>>,
}

impl LogInspectorView {
    /// Creates a view backed by an injected `LogSource` port and loads entries asynchronously.
    pub fn new(source: Arc<dyn LogSource>, cx: &mut Context<Self>) -> Self {
        let label = source.label();
        let is_streaming = source.is_streaming();
        let mut view = Self {
            source,
            exporter: None,
            session: LogSession::new().with_stick_to_tail(is_streaming),
            search_input: SearchInputBuffer::new(),
            search_focused: false,
            follow_mode: is_streaming,
            has_loaded: false,
            loading: !is_streaming,
            searching: false,
            load_error: None,
            status_message: if is_streaming {
                format!("Streaming from {label}...").into()
            } else {
                format!("Loading {label}...").into()
            },
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            _load_task: None,
            _search_task: None,
            _stream_task: None,
            _follow_task: None,
        };
        if is_streaming {
            view.start_streaming(cx);
        } else {
            view.start_load_async(cx);
        }
        view
    }

    pub fn with_exporter(mut self, exporter: Arc<dyn LogExporter>) -> Self {
        self.exporter = Some(exporter);
        self
    }

    fn start_streaming(&mut self, cx: &mut Context<Self>) {
        let Some(rx) = self.source.start_stream() else {
            return;
        };
        let label = self.source.label();

        self._stream_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let mut batch = Vec::new();
                let mut disconnected = false;
                loop {
                    match rx.try_recv() {
                        Ok(update) => batch.push(update),
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }

                if !batch.is_empty() {
                    let ok = this.update(cx, |view, cx| {
                        for update in batch {
                            view.apply_log_update(update, cx);
                        }
                        cx.notify();
                    });
                    if ok.is_err() {
                        break;
                    }
                }

                if disconnected {
                    let _ = this.update(cx, |view, cx| {
                        if view.load_error.is_none() {
                            let total = view.session.total_len();
                            view.status_message =
                                format!("Stream ended ({total} lines from {label})").into();
                        }
                        cx.notify();
                    });
                    break;
                }

                cx.background_executor().timer(STREAM_POLL_INTERVAL).await;
            }
        }));
    }

    fn start_file_follow(&mut self, cx: &mut Context<Self>) {
        if !self.source.supports_follow() {
            return;
        }
        let source = Arc::clone(&self.source);
        self._follow_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(FILE_FOLLOW_POLL_INTERVAL)
                    .await;
                let source_for_poll = Arc::clone(&source);
                let result = cx
                    .background_spawn(async move {
                        source_for_poll.poll_follow().map(|opt| {
                            opt.map(|update| match update {
                                LogUpdate::Replace(entries) => {
                                    PolledUpdate::Replace(PreparedEntries::from_vec(entries))
                                }
                                other => PolledUpdate::Other(other),
                            })
                        })
                    })
                    .await;
                let ok = this.update(cx, |view, cx| {
                    if !view.follow_mode {
                        return;
                    }
                    match result {
                        Ok(Some(PolledUpdate::Replace(prepared))) => {
                            let label = view.source.label();
                            let total = prepared.len();
                            view.apply_replaced_entries(
                                prepared,
                                format!("File rotated/reloaded ({total} lines from {label})"),
                                cx,
                            );
                            cx.notify();
                        }
                        Ok(Some(PolledUpdate::Other(update))) => {
                            view.apply_log_update(update, cx);
                            cx.notify();
                        }
                        Ok(None) => {}
                        Err(err) => {
                            view.apply_log_update(LogUpdate::Error(err), cx);
                            cx.notify();
                        }
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        }));
    }

    fn apply_replaced_entries(
        &mut self,
        prepared: PreparedEntries,
        status_message: String,
        cx: &mut Context<Self>,
    ) {
        // Cancel any in-flight search against the previous dataset.
        self._search_task = None;
        self.searching = false;
        self.load_error = None;
        let should_defer_filter = prepared.len() > ASYNC_FILTER_THRESHOLD;
        let old_entries = self
            .session
            .replace_prepared_entries_without_filter(prepared);
        if !old_entries.is_empty() {
            cx.background_spawn(async move {
                drop(old_entries);
            })
            .detach();
        }
        self.status_message = status_message.into();
        if should_defer_filter {
            self.schedule_filter_refresh(cx);
        } else {
            self.session.rebuild_filtered_with_follow(self.follow_mode);
            self.sync_scroll();
        }
    }

    fn apply_log_update(&mut self, update: LogUpdate, cx: &mut Context<Self>) {
        let label = self.source.label();
        match update {
            LogUpdate::Replace(entries) => {
                let prepared = PreparedEntries::from_vec(entries);
                let total = prepared.len();
                self.apply_replaced_entries(
                    prepared,
                    format!("File rotated/reloaded ({total} lines from {label})"),
                    cx,
                );
            }
            LogUpdate::Append(entries) => {
                self.load_error = None;
                let auto_followed = self.session.append_entries_with_search_state(
                    entries,
                    self.follow_mode,
                    self.searching,
                );
                if auto_followed {
                    self.sync_scroll();
                }
                let total = self.session.total_len();
                self.status_message = if self.source.is_streaming() {
                    format!("Streaming {total} lines from {label}").into()
                } else {
                    format!("Following {label} ({total} lines)").into()
                };
            }
            LogUpdate::ReplaceLastAndAppend(entries) => {
                self.load_error = None;
                let auto_followed = self.session.replace_last_and_append_with_search_state(
                    entries,
                    self.follow_mode,
                    self.searching,
                );
                if auto_followed {
                    self.sync_scroll();
                }
                let total = self.session.total_len();
                self.status_message = format!("Following {label} ({total} lines)").into();
            }
            LogUpdate::Error(err) => {
                let err_msg: SharedString = err.into();
                self.load_error = Some(err_msg.clone());
                self.status_message = err_msg;
            }
        }
    }

    pub fn reload_async(&mut self, cx: &mut Context<Self>) {
        if self.source.is_streaming() {
            self.status_message = "Streaming source updates automatically".into();
            cx.notify();
            return;
        }
        if (self.has_loaded || self.loading) && !self.source.supports_reload() {
            self.status_message = "Reload is not supported for this source".into();
            cx.notify();
            return;
        }
        self.start_load_async(cx);
    }

    fn start_load_async(&mut self, cx: &mut Context<Self>) {
        let source = Arc::clone(&self.source);
        let label = source.label();
        self.loading = true;
        self.load_error = None;
        self.status_message = format!("Loading {label}...").into();
        cx.notify();

        self._load_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(
                    async move { source.load_entries().map(PreparedEntries::from_vec) },
                )
                .await;

            let _ = this.update(cx, |view, cx| {
                view.loading = false;
                match result {
                    Ok(prepared) => {
                        view.has_loaded = true;
                        let total = prepared.len();
                        view.apply_replaced_entries(
                            prepared,
                            format!("Loaded {total} lines from {label}"),
                            cx,
                        );
                    }
                    Err(err) => {
                        let err_msg: SharedString = err.into();
                        view.load_error = Some(err_msg.clone());
                        view.status_message = err_msg;
                    }
                }
                cx.notify();
            });
        }));
    }

    pub fn with_max_entries(mut self, max_entries: usize) -> Self {
        self.session = self.session.with_max_entries(max_entries);
        self
    }

    pub fn is_following(&self) -> bool {
        self.follow_mode
    }

    pub fn dropped_count(&self) -> usize {
        self.session.dropped_count()
    }

    pub fn selected_entry(&self) -> Option<&LogEntry> {
        self.session.selected_entry()
    }

    pub fn filtered_len(&self) -> usize {
        self.session.filtered_len()
    }

    pub fn query(&self) -> &str {
        &self.session.filter().query
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn set_query(&mut self, query: impl Into<String>, cx: &mut Context<Self>) {
        let query = query.into();
        self.search_input.set_text(query.clone());
        self.session.set_query_state(query);
        self.schedule_filter_refresh(cx);
    }

    pub fn append_field_filter(&mut self, key: &str, value: &str, cx: &mut Context<Self>) {
        if let Some(token) = self.session.append_field_filter_state(key, value) {
            self.search_input
                .set_text(self.session.filter().query.clone());
            self.status_message = format!("Added filter `{token}`").into();
            self.schedule_filter_refresh(cx);
        } else {
            self.status_message = format!("Filter `{key}:{value}` is already active").into();
            cx.notify();
        }
    }

    fn schedule_filter_refresh(&mut self, cx: &mut Context<Self>) {
        if self.session.total_len() <= ASYNC_FILTER_THRESHOLD {
            self._search_task = None;
            self.searching = false;
            self.session.rebuild_filtered_with_follow(self.follow_mode);
            self.sync_scroll();
            cx.notify();
            return;
        }

        let snapshot = self.session.snapshot_for_search();
        let generation = snapshot.generation;
        let snapshot_base_index = snapshot.snapshot_base_index;
        let snapshot_len = snapshot.snapshot_len;
        self.searching = true;
        cx.notify();

        // Overwriting `_search_task` cancels any previous in-flight search immediately.
        self._search_task = Some(cx.spawn(async move |this, cx| {
            let indices = cx
                .background_spawn(async move {
                    filter_snapshot(&snapshot.entries, &snapshot.filter, &snapshot.parsed_query)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                let auto_follow = view.follow_mode;
                if !view.session.apply_background_search_result(
                    generation,
                    snapshot_base_index,
                    snapshot_len,
                    indices,
                    auto_follow,
                ) {
                    // Dataset was replaced or tail-replaced while searching; re-run against fresh state.
                    view.schedule_filter_refresh(cx);
                    return;
                }
                view.searching = false;
                view.sync_scroll();
                cx.notify();
            });
        }));
    }

    fn sync_scroll(&self) {
        if let Some(pos) = self.session.selected_pos() {
            self.scroll_handle
                .scroll_to_item(pos, ScrollStrategy::Nearest);
        }
    }

    fn select_pos(&mut self, pos: usize, cx: &mut Context<Self>) {
        if self.session.select_pos(pos).is_some() {
            self.sync_scroll();
            cx.notify();
        }
    }

    fn on_select_next(&mut self, _: &SelectNext, _window: &mut Window, cx: &mut Context<Self>) {
        if self.session.select_next().is_some() {
            self.sync_scroll();
            cx.notify();
        }
    }

    fn on_select_prev(&mut self, _: &SelectPrev, _window: &mut Window, cx: &mut Context<Self>) {
        if self.session.select_prev().is_some() {
            self.sync_scroll();
            cx.notify();
        }
    }

    fn on_select_first(&mut self, _: &SelectFirst, _window: &mut Window, cx: &mut Context<Self>) {
        if self.session.select_first().is_some() {
            self.sync_scroll();
            cx.notify();
        }
    }

    fn on_select_last(&mut self, _: &SelectLast, _window: &mut Window, cx: &mut Context<Self>) {
        if self.session.select_last().is_some() {
            self.sync_scroll();
            cx.notify();
        }
    }

    fn on_toggle_error(&mut self, _: &ToggleError, _window: &mut Window, cx: &mut Context<Self>) {
        self.session.toggle_error_state();
        self.schedule_filter_refresh(cx);
    }

    fn on_toggle_warn(&mut self, _: &ToggleWarn, _window: &mut Window, cx: &mut Context<Self>) {
        self.session.toggle_warn_state();
        self.schedule_filter_refresh(cx);
    }

    fn on_toggle_info(&mut self, _: &ToggleInfo, _window: &mut Window, cx: &mut Context<Self>) {
        self.session.toggle_info_state();
        self.schedule_filter_refresh(cx);
    }

    fn on_toggle_debug(&mut self, _: &ToggleDebug, _window: &mut Window, cx: &mut Context<Self>) {
        self.session.toggle_debug_state();
        self.schedule_filter_refresh(cx);
    }

    fn on_toggle_trace(&mut self, _: &ToggleTrace, _window: &mut Window, cx: &mut Context<Self>) {
        self.session.toggle_trace_state();
        self.schedule_filter_refresh(cx);
    }

    fn on_toggle_other(&mut self, _: &ToggleOther, _window: &mut Window, cx: &mut Context<Self>) {
        self.session.toggle_other_state();
        self.schedule_filter_refresh(cx);
    }

    fn solo_level(&mut self, level: LogLevel, cx: &mut Context<Self>) {
        self.session.solo_level_state(level);
        self.schedule_filter_refresh(cx);
    }

    fn on_toggle_invalid_only(
        &mut self,
        _: &ToggleInvalidOnly,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session.toggle_invalid_only_state();
        self.schedule_filter_refresh(cx);
    }

    fn on_reset_filters(&mut self, _: &ResetFilters, _window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.clear();
        self.session.reset_filters_state();
        self.status_message = "Filters cleared".into();
        self.schedule_filter_refresh(cx);
    }

    fn on_toggle_search(&mut self, _: &ToggleSearch, _window: &mut Window, cx: &mut Context<Self>) {
        self.search_focused = true;
        cx.notify();
    }

    fn sync_search_query_from_input(&mut self, cx: &mut Context<Self>) {
        self.session
            .set_query_state(self.search_input.text().to_string());
        self.schedule_filter_refresh(cx);
    }

    fn on_copy_selected(
        &mut self,
        _: &CopySelectedJson,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.session.selected_entry() {
            let line = entry.line_number;
            let text = entry.format_pretty_json();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.status_message = format!("Copied line #{line} formatted JSON").into();
            cx.notify();
        }
    }

    fn on_copy_raw_line(&mut self, _: &CopyRawLine, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self.session.selected_entry() {
            let line = entry.line_number;
            let text = entry.raw_json.to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.status_message = format!("Copied line #{line} raw JSONL").into();
            cx.notify();
        }
    }

    fn on_copy_filtered_lines(
        &mut self,
        _: &CopyFilteredLines,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.session.filtered_len();
        if count == 0 {
            self.status_message = "No filtered lines to copy".into();
            cx.notify();
            return;
        }
        let content = self.session.filtered_raw_lines_jsonl();
        cx.write_to_clipboard(ClipboardItem::new_string(content));
        self.status_message = format!("Copied {count} filtered raw lines to clipboard").into();
        cx.notify();
    }

    fn on_export_filtered(
        &mut self,
        _: &ExportFiltered,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.session.filtered_len();
        if count == 0 {
            self.status_message = "No filtered lines to export".into();
            cx.notify();
            return;
        }
        let Some(exporter) = self.exporter.as_ref().map(Arc::clone) else {
            self.status_message = "Export is not configured".into();
            cx.notify();
            return;
        };
        let content = self.session.filtered_raw_lines_jsonl();
        match exporter.export_jsonl(&content) {
            Ok(dest) => {
                self.status_message = format!("Exported {count} lines to {dest}").into();
            }
            Err(err) => {
                self.status_message = err.into();
            }
        }
        cx.notify();
    }

    fn copy_field_value(&mut self, key: &str, value: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(value.to_string()));
        self.status_message = format!("Copied `{key}` value to clipboard").into();
        cx.notify();
    }

    fn on_reload_file(&mut self, _: &ReloadFile, _window: &mut Window, cx: &mut Context<Self>) {
        self.reload_async(cx);
    }

    fn on_toggle_follow(&mut self, _: &ToggleFollow, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.source.supports_follow() && !self.source.is_streaming() {
            self.status_message = "Follow mode is not supported for this source".into();
            cx.notify();
            return;
        }
        self.follow_mode = !self.follow_mode;
        if self.follow_mode {
            if self.session.select_last().is_some() {
                self.sync_scroll();
            }
            if self.source.supports_follow() {
                self.start_file_follow(cx);
            }
            self.status_message = "Follow mode ON".into();
        } else {
            self._follow_task = None;
            self.status_message = "Follow mode OFF".into();
        }
        cx.notify();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.search_focused {
            return;
        }
        let mods = event.keystroke.modifiers;
        let primary = mods.platform || mods.control;

        match event.keystroke.key.as_str() {
            "escape" | "enter" => {
                self.search_input.unmark();
                self.search_focused = false;
                cx.notify();
            }
            "v" if primary => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.search_input.paste_text(&text);
                    self.sync_search_query_from_input(cx);
                }
            }
            "a" if primary => {
                self.search_input.select_all();
                cx.notify();
            }
            "u" if mods.control => {
                self.search_input.clear();
                self.sync_search_query_from_input(cx);
            }
            "backspace" if mods.platform => {
                self.search_input.clear();
                self.sync_search_query_from_input(cx);
            }
            "backspace" => {
                if self.search_input.backspace() {
                    self.sync_search_query_from_input(cx);
                }
            }
            "delete" => {
                if self.search_input.delete() {
                    self.sync_search_query_from_input(cx);
                }
            }
            "left" => {
                self.search_input.move_left(mods.shift);
                cx.notify();
            }
            "right" => {
                self.search_input.move_right(mods.shift);
                cx.notify();
            }
            "home" => {
                self.search_input.move_home(mods.shift);
                cx.notify();
            }
            "end" => {
                self.search_input.move_end(mods.shift);
                cx.notify();
            }
            _ => {}
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let source_label = self.source.label();
        let can_follow = self.source.supports_follow() || self.source.is_streaming();
        let following = self.follow_mode;

        div()
            .h(px(46.))
            .flex_shrink_0()
            .px_4()
            .bg(rgb(theme::BG_MANTLE))
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_base()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(theme::BLUE))
                            .child("JSONL Lens"),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(theme::BG_SURFACE0))
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SUBTEXT))
                            .child(source_label),
                    )
                    .when(self.loading, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::YELLOW))
                                .child("Loading..."),
                        )
                    })
                    .when(!self.loading && self.searching, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::YELLOW))
                                .child("Searching..."),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SUBTEXT))
                            .child(format!(
                                "Showing {} / {} lines",
                                self.session.filtered_len(),
                                self.session.total_len()
                            )),
                    )
                    .when(self.session.dropped_count() > 0, |this| {
                        this.child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(theme::YELLOW_BG))
                                .text_xs()
                                .text_color(rgb(theme::YELLOW))
                                .child(format!(
                                    "{} older lines dropped",
                                    self.session.dropped_count()
                                )),
                        )
                    })
                    .when(can_follow, |this| {
                        this.child(
                            div()
                                .id("follow-btn")
                                .px_2p5()
                                .py_1()
                                .rounded_md()
                                .border_1()
                                .when(following, |el| {
                                    el.bg(rgb(theme::TEAL_BG))
                                        .border_color(rgb(theme::TEAL))
                                        .text_color(rgb(theme::TEAL))
                                })
                                .when(!following, |el| {
                                    el.bg(rgb(theme::BG_SURFACE0))
                                        .border_color(rgb(theme::BORDER))
                                        .text_color(rgb(theme::TEXT_SUBTEXT))
                                })
                                .hover(|s| s.bg(rgb(theme::BG_SURFACE1)))
                                .cursor_pointer()
                                .text_xs()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.search_focused = false;
                                    this.on_toggle_follow(&ToggleFollow, window, cx);
                                }))
                                .child(if following { "Follow: ON" } else { "Follow" }),
                        )
                    })
                    .child(
                        div()
                            .id("export-btn")
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(theme::BG_SURFACE0))
                            .hover(|s| s.bg(rgb(theme::BG_SURFACE1)))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.search_focused = false;
                                this.on_export_filtered(&ExportFiltered, window, cx);
                            }))
                            .child("Export"),
                    )
                    .child(
                        div()
                            .id("reload-btn")
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(theme::BG_SURFACE0))
                            .hover(|s| s.bg(rgb(theme::BG_SURFACE1)))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.search_focused = false;
                                this.on_reload_file(&ReloadFile, window, cx);
                            }))
                            .child("Reload"),
                    ),
            )
            .into_any_element()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let filter = self.session.filter();
        let counts = self.session.counts();

        div()
            .flex_shrink_0()
            .px_4()
            .py_2()
            .bg(rgb(theme::BG_BASE))
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.render_level_pill(
                        "pill-err",
                        "ERROR",
                        counts.error,
                        filter.show_error,
                        theme::RED,
                        theme::RED_BG,
                        cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                            this.search_focused = false;
                            if event.modifiers().alt {
                                this.solo_level(LogLevel::Error, cx);
                            } else {
                                this.on_toggle_error(&ToggleError, window, cx);
                            }
                        }),
                    ))
                    .child(self.render_level_pill(
                        "pill-warn",
                        "WARN",
                        counts.warn,
                        filter.show_warn,
                        theme::YELLOW,
                        theme::YELLOW_BG,
                        cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                            this.search_focused = false;
                            if event.modifiers().alt {
                                this.solo_level(LogLevel::Warn, cx);
                            } else {
                                this.on_toggle_warn(&ToggleWarn, window, cx);
                            }
                        }),
                    ))
                    .child(self.render_level_pill(
                        "pill-info",
                        "INFO",
                        counts.info,
                        filter.show_info,
                        theme::BLUE,
                        theme::BLUE_BG,
                        cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                            this.search_focused = false;
                            if event.modifiers().alt {
                                this.solo_level(LogLevel::Info, cx);
                            } else {
                                this.on_toggle_info(&ToggleInfo, window, cx);
                            }
                        }),
                    ))
                    .child(self.render_level_pill(
                        "pill-debug",
                        "DEBUG",
                        counts.debug,
                        filter.show_debug,
                        theme::TEAL,
                        theme::TEAL_BG,
                        cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                            this.search_focused = false;
                            if event.modifiers().alt {
                                this.solo_level(LogLevel::Debug, cx);
                            } else {
                                this.on_toggle_debug(&ToggleDebug, window, cx);
                            }
                        }),
                    ))
                    .child(self.render_level_pill(
                        "pill-trace",
                        "TRACE",
                        counts.trace,
                        filter.show_trace,
                        theme::TEXT_SUBTEXT,
                        theme::BG_SURFACE0,
                        cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                            this.search_focused = false;
                            if event.modifiers().alt {
                                this.solo_level(LogLevel::Trace, cx);
                            } else {
                                this.on_toggle_trace(&ToggleTrace, window, cx);
                            }
                        }),
                    ))
                    .when(counts.other > 0, |this| {
                        this.child(self.render_level_pill(
                            "pill-other",
                            "OTHER",
                            counts.other,
                            filter.show_other,
                            theme::MAUVE,
                            theme::MAUVE_BG,
                            cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                                this.search_focused = false;
                                if event.modifiers().alt {
                                    this.solo_level(LogLevel::Unknown, cx);
                                } else {
                                    this.on_toggle_other(&ToggleOther, window, cx);
                                }
                            }),
                        ))
                    })
                    .when(counts.invalid_json > 0, |this| {
                        this.child(self.render_level_pill(
                            "pill-invalid",
                            "INVALID JSON",
                            counts.invalid_json,
                            filter.only_invalid_json,
                            theme::MAUVE,
                            theme::MAUVE_BG,
                            cx.listener(|this, _, window, cx| {
                                this.search_focused = false;
                                this.on_toggle_invalid_only(&ToggleInvalidOnly, window, cx);
                            }),
                        ))
                    })
                    .when(!filter.is_default(), |this| {
                        this.child(
                            div()
                                .id("clear-filters-btn")
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(rgb(theme::BG_SURFACE0))
                                .hover(|s| s.bg(rgb(theme::BG_SURFACE1)))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_SUBTEXT))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.search_focused = false;
                                    this.on_reset_filters(&ResetFilters, window, cx);
                                }))
                                .child("Clear"),
                        )
                    }),
            )
            .child(self.render_search_box(cx))
            .into_any_element()
    }

    fn render_search_box(&self, cx: &mut Context<Self>) -> AnyElement {
        let search_border = if self.search_focused {
            theme::BLUE
        } else {
            theme::BORDER
        };
        let is_empty = self.search_input.is_empty();
        let focus_handle = self.focus_handle.clone();
        let entity = cx.entity().clone();
        let search_focused = self.search_focused;

        let content: AnyElement = if is_empty {
            let placeholder = if self.search_focused {
                "Type or paste query (Esc to exit)"
            } else {
                "Press / to filter (supports key:value, \"quotes\", -exclude)..."
            };
            div()
                .text_color(rgb(theme::TEXT_MUTED))
                .child(placeholder)
                .into_any_element()
        } else if self.search_focused {
            let (before, mid, after) = self.search_input.display_parts();
            div()
                .flex()
                .items_center()
                .text_color(rgb(theme::TEXT_PRIMARY))
                .when(!before.is_empty(), |el| el.child(before))
                .when_some(mid, |el, (segment, is_marked)| {
                    el.child(
                        div()
                            .when(is_marked, |s| {
                                s.bg(rgb(theme::BG_SURFACE0))
                                    .border_b_1()
                                    .border_color(rgb(theme::YELLOW))
                            })
                            .when(!is_marked, |s| s.bg(rgb(theme::BLUE_BG)))
                            .child(segment),
                    )
                })
                .when(
                    self.search_input.marked_range().is_none()
                        && self.search_input.selected_range().is_empty(),
                    |el| el.child(div().text_color(rgb(theme::BLUE)).child("|")),
                )
                .when(!after.is_empty(), |el| el.child(after))
                .into_any_element()
        } else {
            div()
                .text_color(rgb(theme::TEXT_PRIMARY))
                .child(self.search_input.text().to_string())
                .into_any_element()
        };

        div()
            .id("search-box")
            .relative()
            .w(px(360.))
            .px_3()
            .py_1()
            .rounded_md()
            .bg(rgb(theme::BG_MANTLE))
            .border_1()
            .border_color(rgb(search_border))
            .cursor_text()
            .text_xs()
            .overflow_hidden()
            .on_click(cx.listener(|this, _, _, cx| {
                this.search_focused = true;
                cx.notify();
            }))
            .child(content)
            .when(search_focused, |el| {
                el.child(
                    canvas(
                        |bounds, _, _| bounds,
                        move |bounds, _, window, cx| {
                            window.handle_input(
                                &focus_handle,
                                ElementInputHandler::new(bounds, entity),
                                cx,
                            );
                        },
                    )
                    .absolute()
                    .size_full(),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_level_pill(
        &self,
        id: &'static str,
        label: &'static str,
        count: usize,
        active: bool,
        fg: u32,
        bg: u32,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        div()
            .id(id)
            .px_2p5()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .border_1()
            .when(active, |this| {
                this.bg(rgb(bg)).border_color(rgb(fg)).text_color(rgb(fg))
            })
            .when(!active, |this| {
                this.bg(rgb(theme::BG_MANTLE))
                    .border_color(rgb(theme::BORDER))
                    .text_color(rgb(theme::TEXT_MUTED))
            })
            .hover(|s| s.bg(rgb(theme::BG_SURFACE0)))
            .flex()
            .items_center()
            .gap_1p5()
            .text_xs()
            .font_weight(gpui::FontWeight::MEDIUM)
            .on_click(on_click)
            .child(label)
            .child(div().text_xs().child(count.to_string()))
            .into_any_element()
    }

    fn render_list_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let item_count = self.session.filtered_len();
        if item_count == 0 {
            let (empty_text, color): (SharedString, u32) = if let Some(err) = &self.load_error {
                (err.clone(), theme::RED)
            } else if self.loading {
                ("Loading log entries...".into(), theme::TEXT_MUTED)
            } else if self.searching {
                ("Filtering log entries...".into(), theme::TEXT_MUTED)
            } else {
                (
                    "No log lines match the active filters.".into(),
                    theme::TEXT_MUTED,
                )
            };

            return div()
                .flex_1()
                .h_full()
                .px_6()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgb(color))
                .child(empty_text)
                .into_any_element();
        }

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .border_r_1()
            .border_color(rgb(theme::BORDER))
            .child(
                uniform_list(
                    "log-rows",
                    item_count,
                    cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                        range
                            .filter_map(|pos| {
                                let entry = this.session.entry_at_filtered_pos(pos)?;
                                let is_selected = this.session.selected_pos() == Some(pos);
                                let ts = entry
                                    .timestamp
                                    .as_deref()
                                    .map(format_short_timestamp)
                                    .unwrap_or_else(|| "—".to_string());
                                let target = entry.target.as_deref().unwrap_or("-");

                                Some(
                                    div()
                                        .id(("log-row", pos))
                                        .h(px(30.))
                                        .w_full()
                                        .px_3()
                                        .flex()
                                        .items_center()
                                        .gap_2p5()
                                        .cursor_pointer()
                                        .border_b_1()
                                        .border_color(rgb(theme::BG_MANTLE))
                                        .when(is_selected, |el| el.bg(rgb(theme::BG_SELECTED)))
                                        .when(!is_selected, |el| {
                                            el.hover(|s| s.bg(rgb(theme::BG_SURFACE0)))
                                        })
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.search_focused = false;
                                            view.select_pos(pos, cx);
                                        }))
                                        .child(
                                            div()
                                                .w(px(38.))
                                                .flex_shrink_0()
                                                .text_xs()
                                                .text_color(rgb(theme::TEXT_MUTED))
                                                .child(format!("#{}", entry.line_number)),
                                        )
                                        .child(
                                            div()
                                                .w(px(96.))
                                                .flex_shrink_0()
                                                .text_xs()
                                                .text_color(rgb(theme::TEXT_SUBTEXT))
                                                .child(ts),
                                        )
                                        .child(LevelBadge::new(entry.level))
                                        .child(
                                            div()
                                                .w(px(110.))
                                                .flex_shrink_0()
                                                .overflow_hidden()
                                                .text_xs()
                                                .text_color(rgb(theme::MAUVE))
                                                .child(target.to_string()),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .text_xs()
                                                .text_color(rgb(
                                                    if entry.level == LogLevel::Error {
                                                        theme::RED
                                                    } else {
                                                        theme::TEXT_PRIMARY
                                                    },
                                                ))
                                                .child(entry.message.to_string()),
                                        ),
                                )
                            })
                            .collect()
                    }),
                )
                .track_scroll(&self.scroll_handle)
                .size_full(),
            )
            .into_any_element()
    }

    fn render_detail_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.session.selected_entry() else {
            return div()
                .w(px(440.))
                .flex_shrink_0()
                .h_full()
                .bg(rgb(theme::BG_MANTLE))
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgb(theme::TEXT_MUTED))
                .child("Select a log entry to inspect")
                .into_any_element();
        };

        let line_number = entry.line_number;
        let level = entry.level;
        let timestamp = entry.timestamp.as_deref().unwrap_or("N/A").to_string();
        let target = entry.target.as_deref().unwrap_or("N/A").to_string();
        let message = entry.message.to_string();
        let fields: Vec<(String, String)> = entry
            .fields
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let pretty_json = entry.format_pretty_json();
        let is_valid_json = entry.is_valid_json;
        let has_invalid_utf8 = entry.has_invalid_utf8;

        div()
            .id("detail-pane")
            .w(px(440.))
            .flex_shrink_0()
            .h_full()
            .bg(rgb(theme::BG_MANTLE))
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(LevelBadge::new(level))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child(format!("Line #{line_number}")),
                            )
                            .when(!is_valid_json, |this| {
                                this.child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgb(theme::RED_BG))
                                        .text_xs()
                                        .text_color(rgb(theme::RED))
                                        .child("Malformed JSON"),
                                )
                            })
                            .when(has_invalid_utf8, |this| {
                                this.child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgb(theme::YELLOW_BG))
                                        .text_xs()
                                        .text_color(rgb(theme::YELLOW))
                                        .child("Invalid UTF-8"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("copy-raw-btn")
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(rgb(theme::BG_SURFACE0))
                                    .hover(|s| s.bg(rgb(theme::BG_SURFACE1)))
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.search_focused = false;
                                        this.on_copy_raw_line(&CopyRawLine, window, cx);
                                    }))
                                    .child("Copy Raw"),
                            )
                            .child(
                                div()
                                    .id("copy-json-btn")
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(rgb(theme::BG_SURFACE0))
                                    .hover(|s| s.bg(rgb(theme::BG_SURFACE1)))
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.search_focused = false;
                                        this.on_copy_selected(&CopySelectedJson, window, cx);
                                    }))
                                    .child("Copy JSON"),
                            ),
                    ),
            )
            .child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(theme::BG_BASE))
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("MESSAGE"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(message),
                    )
                    .child(
                        div()
                            .pt_1()
                            .flex()
                            .gap_4()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SUBTEXT))
                            .child(format!("time: {timestamp}"))
                            .child(format!("service: {target}")),
                    ),
            )
            .when(!fields.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child("STRUCTURED FIELDS (click: filter, Alt+click: copy value)"),
                        )
                        .child(
                            div()
                                .rounded_md()
                                .bg(rgb(theme::BG_BASE))
                                .border_1()
                                .border_color(rgb(theme::BORDER))
                                .flex()
                                .flex_col()
                                .children(fields.into_iter().enumerate().map(|(ix, (k, v))| {
                                    let key_for_click = k.clone();
                                    let val_for_click = v.clone();
                                    div()
                                        .id(("field-row", ix))
                                        .px_3()
                                        .py_1p5()
                                        .border_b_1()
                                        .border_color(rgb(theme::BG_MANTLE))
                                        .hover(|s| s.bg(rgb(theme::BG_SURFACE0)))
                                        .cursor_pointer()
                                        .flex()
                                        .justify_between()
                                        .gap_3()
                                        .text_xs()
                                        .on_click(cx.listener(
                                            move |view, event: &gpui::ClickEvent, _, cx| {
                                                view.search_focused = false;
                                                if event.modifiers().alt {
                                                    view.copy_field_value(
                                                        &key_for_click,
                                                        &val_for_click,
                                                        cx,
                                                    );
                                                } else {
                                                    view.append_field_filter(
                                                        &key_for_click,
                                                        &val_for_click,
                                                        cx,
                                                    );
                                                }
                                            },
                                        ))
                                        .child(
                                            div()
                                                .text_color(rgb(theme::BLUE))
                                                .flex_shrink_0()
                                                .child(k),
                                        )
                                        .child(
                                            div().text_color(rgb(theme::GREEN)).min_w_0().child(v),
                                        )
                                })),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("RAW / FORMATTED PAYLOAD"),
                    )
                    .child(
                        div()
                            .p_3()
                            .rounded_md()
                            .bg(rgb(theme::BG_BASE))
                            .border_1()
                            .border_color(rgb(theme::BORDER))
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SUBTEXT))
                            .child(pretty_json),
                    ),
            )
            .into_any_element()
    }

    fn render_footer(&self) -> AnyElement {
        div()
            .h(px(30.))
            .flex_shrink_0()
            .px_4()
            .bg(rgb(theme::BG_MANTLE))
            .border_t_1()
            .border_color(rgb(theme::BORDER))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(KeyHint::new("j/k", "Move"))
                    .child(KeyHint::new("1-7", "Levels"))
                    .child(KeyHint::new("Alt+Click", "Solo"))
                    .child(KeyHint::new("/", "Filter"))
                    .child(KeyHint::new("0", "Reset"))
                    .child(KeyHint::new("c/C", "Copy/Raw"))
                    .child(KeyHint::new("e/E", "Export"))
                    .child(KeyHint::new("f", "Follow"))
                    .child(KeyHint::new("r", "Reload")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_SUBTEXT))
                    .child(self.status_message.clone()),
            )
            .into_any_element()
    }
}

impl Focusable for LogInspectorView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for LogInspectorView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (text, adjusted) = self.search_input.text_for_utf16_range(range_utf16);
        *adjusted_range = Some(adjusted);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if !self.search_focused {
            return None;
        }
        Some(self.search_input.utf16_selection())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.search_input.marked_utf16_range()
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.unmark();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.search_focused {
            return;
        }
        self.search_input.replace_utf16_range(range_utf16, text);
        self.sync_search_query_from_input(cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.search_focused {
            return;
        }
        self.search_input.replace_and_mark_utf16_range(
            range_utf16,
            new_text,
            new_selected_range_utf16,
        );
        self.sync_search_query_from_input(cx);
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.search_input.text_length_utf16())
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.search_input.set_selected_utf16_range(range_utf16);
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.search_input.text_length_utf16())
    }
}

impl Render for LogInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("jsonl-lens-root")
            .key_context(if self.search_focused {
                "LogSearch"
            } else {
                "LogInspector"
            })
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_action(cx.listener(Self::on_select_next))
            .on_action(cx.listener(Self::on_select_prev))
            .on_action(cx.listener(Self::on_select_first))
            .on_action(cx.listener(Self::on_select_last))
            .on_action(cx.listener(Self::on_toggle_error))
            .on_action(cx.listener(Self::on_toggle_warn))
            .on_action(cx.listener(Self::on_toggle_info))
            .on_action(cx.listener(Self::on_toggle_debug))
            .on_action(cx.listener(Self::on_toggle_trace))
            .on_action(cx.listener(Self::on_toggle_other))
            .on_action(cx.listener(Self::on_toggle_invalid_only))
            .on_action(cx.listener(Self::on_reset_filters))
            .on_action(cx.listener(Self::on_toggle_search))
            .on_action(cx.listener(Self::on_toggle_follow))
            .on_action(cx.listener(Self::on_copy_selected))
            .on_action(cx.listener(Self::on_copy_raw_line))
            .on_action(cx.listener(Self::on_copy_filtered_lines))
            .on_action(cx.listener(Self::on_export_filtered))
            .on_action(cx.listener(Self::on_reload_file))
            .size_full()
            .bg(rgb(theme::BG_BASE))
            .text_color(rgb(theme::TEXT_PRIMARY))
            .flex()
            .flex_col()
            .child(self.render_header(cx))
            .child(self.render_toolbar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(self.render_list_pane(cx))
                    .child(self.render_detail_pane(cx)),
            )
            .child(self.render_footer())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::Arc;

    use gpui::{AppContext, Focusable, TestAppContext, VisualTestContext};

    use crate::domain::LogLevel;
    use crate::domain::parser::parse_jsonl_str;
    use crate::infra::file_source::FileLogSource;
    use crate::infra::sample_source::{SampleLogSource, sample_jsonl};
    use crate::infra::stdin_source::StdinLogSource;
    use crate::presentation::inspector_view::{
        LogInspectorView, ResetFilters, SelectLast, SelectNext, SelectPrev, ToggleError,
        ToggleInvalidOnly, register_keybindings,
    };
    use crate::usecase::port::LogSource;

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

        let source: Arc<dyn LogSource> = Arc::new(SampleLogSource);
        let window = cx
            .update(|cx| {
                let source = Arc::clone(&source);
                cx.open_window(Default::default(), move |window, cx| {
                    let view = cx.new(|cx| LogInspectorView::new(source, cx));
                    view.focus_handle(cx).focus(window, cx);
                    view
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let view = window.root(&mut cx).unwrap();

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

        let source: Arc<dyn LogSource> = Arc::new(SampleLogSource);
        let window = cx
            .update(|cx| {
                let source = Arc::clone(&source);
                cx.open_window(Default::default(), move |window, cx| {
                    let view = cx.new(|cx| LogInspectorView::new(source, cx));
                    view.focus_handle(cx).focus(window, cx);
                    view
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let view = window.root(&mut cx).unwrap();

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
        let source: Arc<dyn LogSource> = Arc::new(SampleLogSource);
        let window = cx
            .update(|cx| {
                let source = Arc::clone(&source);
                cx.open_window(Default::default(), move |_, cx| {
                    cx.new(|cx| LogInspectorView::new(source, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let view = window.root(&mut cx).unwrap();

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
        let path = std::env::temp_dir().join("jsonl_lens_clean_arch_test.jsonl");
        {
            let mut file = std::fs::File::create(&path).unwrap();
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

        let file_source: Arc<dyn LogSource> = Arc::new(FileLogSource::new(path.clone()));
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

        let _ = std::fs::remove_file(path);
    }

    #[gpui::test]
    async fn background_search_cancels_stale_queries_on_large_datasets(cx: &mut TestAppContext) {
        let mut raw = String::new();
        for i in 0..3_000 {
            let svc = if i % 10 == 0 { "checkout" } else { "api" };
            raw.push_str(&format!(
                r#"{{"level":"INFO","service":"{svc}","message":"req {i}","idx":{i}}}"#
            ));
            raw.push('\n');
        }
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
        use crate::infra::file_exporter::FileLogExporter;
        use crate::presentation::inspector_view::{CopyRawLine, ExportFiltered};

        let original_line = r#"{"z":1,"a":12345678901234567890123,"f":1.10,"a2":1,"a2":2}"#;
        let second_line = r#"{"level":"INFO","msg":"filtered out"}"#;
        let export_path = std::env::temp_dir().join("jsonl_lens_export_roundtrip_test.jsonl");

        let source: Arc<dyn LogSource> = Arc::new(StdinLogSource::from_string(format!(
            "  {original_line}  \n{second_line}\n"
        )));
        let exporter: Arc<dyn crate::usecase::port::LogExporter> =
            Arc::new(FileLogExporter::with_path(export_path.clone()));

        let window = cx
            .update(|cx| {
                let source = Arc::clone(&source);
                let exporter = Arc::clone(&exporter);
                cx.open_window(Default::default(), move |window, cx| {
                    let view =
                        cx.new(|cx| LogInspectorView::new(source, cx).with_exporter(exporter));
                    view.focus_handle(cx).focus(window, cx);
                    view
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let view = window.root(&mut cx).unwrap();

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

        let reopened = FileLogSource::new(export_path.clone())
            .load_entries()
            .unwrap();
        assert_eq!(reopened.len(), 1);
        assert_eq!(reopened[0].raw_json.as_ref(), original_line);

        let _ = std::fs::remove_file(export_path);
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
        let window = cx
            .update(|cx| {
                let source = Arc::clone(&source);
                cx.open_window(Default::default(), move |window, cx| {
                    let view = cx.new(|cx| LogInspectorView::new(source, cx));
                    view.focus_handle(cx).focus(window, cx);
                    view
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let view = window.root(&mut cx).unwrap();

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

        use crate::domain::parser::parse_jsonl_bytes_from_line;
        use crate::infra::stdin_source::StreamingStdinSource;
        use crate::usecase::port::LogUpdate;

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

        let (batch_a, _) = parse_jsonl_bytes_from_line(
            br#"{"level":"ERROR","service":"stream","msg":"third"}"#,
            3,
        );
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
        let (batch_b, _) = parse_jsonl_bytes_from_line(
            br#"{"level":"INFO","service":"stream","msg":"fourth"}"#,
            4,
        );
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
    async fn background_search_handles_concurrent_append_replace_and_eviction(
        cx: &mut TestAppContext,
    ) {
        use crate::domain::parser::parse_jsonl_bytes_from_line;
        use crate::usecase::port::LogUpdate;

        fn make_lines(start: usize, count: usize) -> String {
            let mut out = String::new();
            for i in start..(start + count) {
                let lvl = if i % 100 == 0 { "ERROR" } else { "INFO" };
                out.push_str(&format!(
                    r#"{{"level":"{lvl}","service":"api","msg":"line {i}"}}"#
                ));
                out.push('\n');
            }
            out
        }

        // Scenario 1: 5,000 lines (50 ERROR), start `level:error` search, append 300 lines (3 ERROR) -> expect 53
        let source1: Arc<dyn LogSource> =
            Arc::new(StdinLogSource::from_string(make_lines(1, 5_000)));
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
        let mut info_only = String::new();
        for i in 1..=10 {
            info_only.push_str(&format!(r#"{{"level":"INFO","msg":"info {i}"}}"#));
            info_only.push('\n');
        }
        let (replacement, _) = parse_jsonl_bytes_from_line(info_only.as_bytes(), 1);
        view1.update(cx, |v, cx| {
            v.apply_log_update(LogUpdate::Replace(replacement), cx)
        });
        cx.run_until_parked();
        assert!(!view1.read_with(cx, |v, _| v.searching));
        assert_eq!(view1.read_with(cx, |v, _| v.filtered_len()), 0);
        assert!(view1.read_with(cx, |v, _| v.selected_entry().is_none()));

        // Scenario 3: At retention cap, start `level:error` search, append enough lines to evict front -> ONLY ERROR entries appear
        let source3: Arc<dyn LogSource> =
            Arc::new(StdinLogSource::from_string(make_lines(1, 3_000)));
        let view3 = cx.new(|cx| LogInspectorView::new(source3, cx).with_max_entries(3_000));
        cx.run_until_parked();
        assert_eq!(view3.read_with(cx, |v, _| v.filtered_len()), 3_000);

        view3.update(cx, |v, cx| v.set_query("level:error", cx));
        assert!(view3.read_with(cx, |v, _| v.searching));
        // Append 250 lines (> 5% slack of 150) to trigger front eviction during background search
        let (evict_batch, _) =
            parse_jsonl_bytes_from_line(make_lines(3_001, 250).as_bytes(), 3_001);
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
        use crate::domain::parser::parse_jsonl_bytes_from_line;
        use crate::usecase::port::LogUpdate;

        fn make_error_lines(start: usize, count: usize) -> String {
            let mut out = String::new();
            for i in start..(start + count) {
                out.push_str(&format!(
                    r#"{{"level":"ERROR","service":"api","msg":"err {i}"}}"#
                ));
                out.push('\n');
            }
            out
        }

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
            let (batch, _) =
                parse_jsonl_bytes_from_line(make_error_lines(start, 5).as_bytes(), start);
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
        use crate::domain::parser::parse_jsonl_bytes_from_line;
        use crate::usecase::port::LogUpdate;

        fn make_error_lines(start: usize, count: usize) -> String {
            let mut out = String::new();
            for i in start..(start + count) {
                out.push_str(&format!(
                    r#"{{"level":"ERROR","service":"api","msg":"err {i}"}}"#
                ));
                out.push('\n');
            }
            out
        }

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
        use crate::domain::parser::parse_jsonl_bytes_from_line;
        use crate::usecase::port::LogUpdate;

        fn make_mixed_lines(start: usize, count: usize) -> String {
            let mut out = String::new();
            for i in start..(start + count) {
                let svc = if i % 10 == 1 { "checkout" } else { "api" };
                out.push_str(&format!(
                    r#"{{"level":"INFO","service":"{svc}","msg":"line {i}"}}"#
                ));
                out.push('\n');
            }
            out
        }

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
    async fn named_pipe_reload_does_not_block_and_preserves_loaded_entries(
        cx: &mut TestAppContext,
    ) {
        use std::fs::OpenOptions;

        cx.update(register_keybindings);

        let fifo_path = std::env::temp_dir().join(format!(
            "jsonl_lens_view_fifo_test_{}.jsonl",
            std::process::id()
        ));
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

        let file_source = Arc::new(FileLogSource::new(fifo_path.clone()));
        let source_for_view: Arc<dyn LogSource> = file_source.clone();
        let window = cx
            .update(|cx| {
                cx.open_window(Default::default(), move |window, cx| {
                    let view = cx.new(|cx| LogInspectorView::new(source_for_view, cx));
                    view.focus_handle(cx).focus(window, cx);
                    view
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        writer.join().unwrap();

        let view = window.root(&mut cx).unwrap();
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

        let _ = std::fs::remove_file(fifo_path);
    }

    #[gpui::test]
    async fn enabling_follow_during_zero_matches_follows_incoming_lines(cx: &mut TestAppContext) {
        use crate::domain::parser::parse_jsonl_bytes_from_line;
        use crate::presentation::inspector_view::ToggleFollow;
        use crate::usecase::port::LogUpdate;

        for initial_count in [500_usize, 3_000_usize] {
            let path = std::env::temp_dir().join(format!(
                "jsonl_lens_follow_zero_match_{}_{}.jsonl",
                std::process::id(),
                initial_count
            ));
            let mut content = String::new();
            for i in 1..=initial_count {
                content.push_str(&format!(r#"{{"level":"INFO","msg":"info {i}"}}"#));
                content.push('\n');
            }
            std::fs::write(&path, &content).unwrap();

            let source: Arc<dyn LogSource> = Arc::new(FileLogSource::new(path.clone()));
            let window = cx
                .update(|cx| {
                    cx.open_window(Default::default(), move |window, cx| {
                        let view = cx.new(|cx| LogInspectorView::new(source, cx));
                        view.focus_handle(cx).focus(window, cx);
                        view
                    })
                })
                .await
                .unwrap();
            let mut vcx = VisualTestContext::from_window(window.into(), cx);
            vcx.run_until_parked();
            let view = window.root(&mut vcx).unwrap();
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

            let _ = std::fs::remove_file(path);
        }
    }
}

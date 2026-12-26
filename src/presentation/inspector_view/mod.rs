mod actions;
mod input_handler;
mod render;
mod row_text;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;

use gpui::{
    App, ClipboardItem, Context, FocusHandle, Focusable, KeyDownEvent, Render, ScrollEvent,
    ScrollStrategy, SharedString, Task, UniformListScrollHandle, Window, div, point, prelude::*,
    px, rgb,
};

pub use actions::*;

use crate::domain::{LogEntry, LogLevel};
use crate::presentation::components::theme;
use crate::presentation::search_input::SearchInputBuffer;
use crate::usecase::port::{FollowReceipt, LogExporter, LogSource, LogUpdate};
use crate::usecase::session::{LogSession, PreparedEntries, filter_snapshot};

enum PolledUpdate {
    Replace(PreparedEntries),
    Other(LogUpdate),
}

const ASYNC_FILTER_THRESHOLD: usize = 2_000;
/// Fixed height of one row of the log list, in pixels.
pub(super) const LIST_ROW_HEIGHT: f32 = 30.0;
const STREAM_POLL_INTERVAL: Duration = Duration::from_millis(50);
const FILE_FOLLOW_POLL_INTERVAL: Duration = Duration::from_millis(250);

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
                // A (re)load re-reads the whole file, so polling while it runs is wasted work.
                match this.update(cx, |view, _| view.loading) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(_) => break,
                }
                let source_for_poll = Arc::clone(&source);
                let result = cx
                    .background_spawn(async move {
                        source_for_poll.poll_follow().map(|opt| {
                            opt.map(|polled| {
                                let update = match polled.update {
                                    LogUpdate::Replace(entries) => {
                                        PolledUpdate::Replace(PreparedEntries::from_vec(entries))
                                    }
                                    other => PolledUpdate::Other(other),
                                };
                                (update, polled.receipt)
                            })
                        })
                    })
                    .await;
                let ok = this.update(cx, |view, cx| {
                    match result {
                        Ok(Some((update, receipt))) => {
                            if view.follow_mode {
                                view.apply_follow_update(update, receipt, cx);
                            } else {
                                Self::discard_follow_update(update, cx);
                            }
                        }
                        Ok(None) => {}
                        // A (re)load re-reads the file and reports its own errors, so a
                        // transient poll error (e.g. mid-rotation) is not shown over it.
                        Err(_) if !view.follow_mode || view.loading => {}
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

    /// Apply an update returned by `LogSource::poll_follow`.
    ///
    /// The read position is committed only here, in the same step that shows the
    /// update. An update that arrives while a (re)load is running, or whose read
    /// position was superseded in the meantime, is dropped without committing, so
    /// the source returns those lines again on a later poll instead of losing them (#44).
    fn apply_follow_update(
        &mut self,
        update: PolledUpdate,
        receipt: FollowReceipt,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.loading || !self.source.commit_follow(receipt) {
            Self::discard_follow_update(update, cx);
            return false;
        }
        match update {
            PolledUpdate::Replace(prepared) => {
                let label = self.source.label();
                let total = prepared.len();
                self.apply_replaced_entries(
                    prepared,
                    format!("File rotated/reloaded ({total} lines from {label})"),
                    cx,
                );
            }
            PolledUpdate::Other(update) => self.apply_log_update(update, cx),
        }
        cx.notify();
        true
    }

    /// Drop a follow update that will not be shown. A `Replace` can hold a whole
    /// file, so it is freed off the UI thread like replaced entries are.
    fn discard_follow_update(update: PolledUpdate, cx: &mut Context<Self>) {
        if let PolledUpdate::Replace(prepared) = update {
            cx.background_spawn(async move {
                drop(prepared);
            })
            .detach();
        }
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
                self.keep_scroll_position_after_append(auto_followed);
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
                self.keep_scroll_position_after_append(auto_followed);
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
        // Loads are never run concurrently: the running one already returns the latest content.
        if self.loading {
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

    /// After an append: follow the tail when it was auto-selected; otherwise keep
    /// the rows on screen where they are. Retention-cap eviction removes rows from
    /// the top of the list, which would shift everything below by that many rows
    /// if the pixel offset stayed the same (#46).
    fn keep_scroll_position_after_append(&mut self, auto_followed: bool) {
        let evicted_rows = self.session.take_evicted_visible_rows();
        if auto_followed {
            self.sync_scroll();
            return;
        }
        if evicted_rows == 0 {
            return;
        }
        let state = self.scroll_handle.0.borrow();
        let offset = state.base_handle.offset();
        let shifted = offset.y + px(LIST_ROW_HEIGHT) * evicted_rows as f32;
        state
            .base_handle
            .set_offset(point(offset.x, shifted.min(px(0.))));
    }

    /// Scrolling the list expresses whether the user wants to stay at the newest
    /// rows: scrolling up releases the tail so incoming rows no longer pull the
    /// list back down, and scrolling back to the end pins it again (#45).
    fn on_list_scrolled(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.follow_mode {
            return;
        }
        let delta_y = event.delta.pixel_delta(px(LIST_ROW_HEIGHT)).y;
        if delta_y > px(0.) {
            self.release_tail_by_scroll(cx);
        } else if delta_y < px(0.) && self.scroll_handle.is_scrolled_to_end() != Some(false) {
            // Also covers a list that no longer scrolls (e.g. a filter shortened it
            // while paused): there is no further "end" to reach, so scrolling down
            // resumes following.
            self.pin_tail_by_scroll(cx);
        }
    }

    fn release_tail_by_scroll(&mut self, cx: &mut Context<Self>) {
        if self.session.stick_to_tail() && self.scroll_handle.is_scrollable() {
            self.session.set_stick_to_tail(false);
            self.status_message =
                "Follow paused (scroll to the end or press Shift+G to resume)".into();
            cx.notify();
        }
    }

    /// Follow mode is on but the list is not tracking the newest rows, because
    /// the user scrolled up or selected an older row.
    pub(super) fn follow_paused(&self) -> bool {
        self.follow_mode && !self.session.stick_to_tail()
    }

    fn pin_tail_by_scroll(&mut self, cx: &mut Context<Self>) {
        if !self.session.stick_to_tail() {
            self.session.set_stick_to_tail(true);
            self.status_message = "Follow resumed".into();
            cx.notify();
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

    fn toggle_level(&mut self, level: LogLevel, cx: &mut Context<Self>) {
        self.session.toggle_level_state(level);
        self.schedule_filter_refresh(cx);
    }

    fn on_toggle_error(&mut self, _: &ToggleError, _window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_level(LogLevel::Error, cx);
    }

    fn on_toggle_warn(&mut self, _: &ToggleWarn, _window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_level(LogLevel::Warn, cx);
    }

    fn on_toggle_info(&mut self, _: &ToggleInfo, _window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_level(LogLevel::Info, cx);
    }

    fn on_toggle_debug(&mut self, _: &ToggleDebug, _window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_level(LogLevel::Debug, cx);
    }

    fn on_toggle_trace(&mut self, _: &ToggleTrace, _window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_level(LogLevel::Trace, cx);
    }

    fn on_toggle_other(&mut self, _: &ToggleOther, _window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_level(LogLevel::Unknown, cx);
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
}

impl Focusable for LogInspectorView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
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
                    .child(
                        div()
                            .id("log-list-area")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .on_scroll(cx.listener(Self::on_list_scrolled))
                            .child(self.render_list_pane(cx)),
                    )
                    .child(self.render_detail_pane(cx)),
            )
            .child(self.render_footer())
    }
}

use std::path::PathBuf;

use gpui::{
    AnyElement, App, ClipboardItem, Context, FocusHandle, Focusable, KeyBinding, KeyDownEvent,
    Render, ScrollStrategy, SharedString, Task, UniformListScrollHandle, Window, actions, div,
    prelude::*, px, rgb, uniform_list,
};

use crate::components::{KeyHint, LevelBadge, theme};
use crate::model::{
    LevelCounts, LogEntry, LogFilter, LogLevel, parse_jsonl_file, parse_jsonl_str, sample_jsonl,
};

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
        ToggleInvalidOnly,
        ResetFilters,
        ToggleSearch,
        CopySelectedJson,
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
        KeyBinding::new("5", ToggleInvalidOnly, Some("LogInspector")),
        KeyBinding::new("0", ResetFilters, Some("LogInspector")),
        KeyBinding::new("/", ToggleSearch, Some("LogInspector")),
        KeyBinding::new("c", CopySelectedJson, Some("LogInspector")),
        KeyBinding::new("r", ReloadFile, Some("LogInspector")),
    ]);
}

pub struct LogInspectorView {
    source_path: Option<PathBuf>,
    entries: Vec<LogEntry>,
    filtered_indices: Vec<usize>,
    counts: LevelCounts,
    filter: LogFilter,
    selected_pos: Option<usize>,
    search_focused: bool,
    loading: bool,
    status_message: SharedString,
    focus_handle: FocusHandle,
    scroll_handle: UniformListScrollHandle,
    _load_task: Option<Task<()>>,
}

impl LogInspectorView {
    pub fn new(source_path: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let initial_entries = if source_path.is_none() {
            parse_jsonl_str(sample_jsonl())
        } else {
            Vec::new()
        };
        let counts = LevelCounts::from_entries(&initial_entries);
        let filtered_indices: Vec<usize> = (0..initial_entries.len()).collect();
        let selected_pos = if filtered_indices.is_empty() {
            None
        } else {
            Some(0)
        };
        let status_message: SharedString = if source_path.is_some() {
            "Loading log file...".into()
        } else {
            "Loaded built-in sample logs (pass a .jsonl file path as CLI arg to inspect your own)"
                .into()
        };

        let mut view = Self {
            source_path: source_path.clone(),
            entries: initial_entries,
            filtered_indices,
            counts,
            filter: LogFilter::default(),
            selected_pos,
            search_focused: false,
            loading: source_path.is_some(),
            status_message,
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            _load_task: None,
        };

        if let Some(path) = source_path {
            view.load_file_async(path, cx);
        }

        view
    }

    pub fn from_entries(entries: Vec<LogEntry>, cx: &mut Context<Self>) -> Self {
        let counts = LevelCounts::from_entries(&entries);
        let filtered_indices: Vec<usize> = (0..entries.len()).collect();
        let selected_pos = (!filtered_indices.is_empty()).then_some(0);
        Self {
            source_path: None,
            entries,
            filtered_indices,
            counts,
            filter: LogFilter::default(),
            selected_pos,
            search_focused: false,
            loading: false,
            status_message: "Ready".into(),
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            _load_task: None,
        }
    }

    pub fn load_file_async(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.loading = true;
        self.source_path = Some(path.clone());
        self.status_message = format!("Reading {}...", path.display()).into();
        cx.notify();

        self._load_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { parse_jsonl_file(&path) })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.loading = false;
                match result {
                    Ok(entries) => {
                        let total = entries.len();
                        view.entries = entries;
                        view.counts = LevelCounts::from_entries(&view.entries);
                        view.rebuild_filtered();
                        view.status_message = format!("Loaded {total} log lines").into();
                    }
                    Err(err) => {
                        view.status_message = err.into();
                    }
                }
                cx.notify();
            });
        }));
    }

    pub fn selected_entry(&self) -> Option<&LogEntry> {
        let pos = self.selected_pos?;
        let idx = *self.filtered_indices.get(pos)?;
        self.entries.get(idx)
    }

    pub fn filtered_len(&self) -> usize {
        self.filtered_indices.len()
    }

    pub fn set_query(&mut self, query: impl Into<String>, cx: &mut Context<Self>) {
        self.filter.query = query.into();
        self.rebuild_filtered();
        cx.notify();
    }

    fn rebuild_filtered(&mut self) {
        self.filtered_indices = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(ix, entry)| self.filter.matches(entry).then_some(ix))
            .collect();

        if self.filtered_indices.is_empty() {
            self.selected_pos = None;
        } else {
            let clamped = self
                .selected_pos
                .unwrap_or(0)
                .min(self.filtered_indices.len().saturating_sub(1));
            self.selected_pos = Some(clamped);
            self.scroll_handle
                .scroll_to_item(clamped, ScrollStrategy::Nearest);
        }
    }

    fn select_pos(&mut self, pos: usize, cx: &mut Context<Self>) {
        if pos < self.filtered_indices.len() {
            self.selected_pos = Some(pos);
            self.scroll_handle
                .scroll_to_item(pos, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn on_select_next(&mut self, _: &SelectNext, _window: &mut Window, cx: &mut Context<Self>) {
        if self.search_focused || self.filtered_indices.is_empty() {
            return;
        }
        let next = self
            .selected_pos
            .map(|p| (p + 1).min(self.filtered_indices.len() - 1))
            .unwrap_or(0);
        self.select_pos(next, cx);
    }

    fn on_select_prev(&mut self, _: &SelectPrev, _window: &mut Window, cx: &mut Context<Self>) {
        if self.search_focused || self.filtered_indices.is_empty() {
            return;
        }
        let prev = self.selected_pos.map(|p| p.saturating_sub(1)).unwrap_or(0);
        self.select_pos(prev, cx);
    }

    fn on_select_first(&mut self, _: &SelectFirst, _window: &mut Window, cx: &mut Context<Self>) {
        if self.search_focused || self.filtered_indices.is_empty() {
            return;
        }
        self.select_pos(0, cx);
    }

    fn on_select_last(&mut self, _: &SelectLast, _window: &mut Window, cx: &mut Context<Self>) {
        if self.search_focused || self.filtered_indices.is_empty() {
            return;
        }
        self.select_pos(self.filtered_indices.len() - 1, cx);
    }

    fn on_toggle_error(&mut self, _: &ToggleError, _window: &mut Window, cx: &mut Context<Self>) {
        if self.search_focused {
            return;
        }
        self.filter.show_error = !self.filter.show_error;
        self.rebuild_filtered();
        cx.notify();
    }

    fn on_toggle_warn(&mut self, _: &ToggleWarn, _window: &mut Window, cx: &mut Context<Self>) {
        if self.search_focused {
            return;
        }
        self.filter.show_warn = !self.filter.show_warn;
        self.rebuild_filtered();
        cx.notify();
    }

    fn on_toggle_info(&mut self, _: &ToggleInfo, _window: &mut Window, cx: &mut Context<Self>) {
        if self.search_focused {
            return;
        }
        self.filter.show_info = !self.filter.show_info;
        self.rebuild_filtered();
        cx.notify();
    }

    fn on_toggle_debug(&mut self, _: &ToggleDebug, _window: &mut Window, cx: &mut Context<Self>) {
        if self.search_focused {
            return;
        }
        self.filter.show_debug = !self.filter.show_debug;
        self.rebuild_filtered();
        cx.notify();
    }

    fn on_toggle_invalid_only(
        &mut self,
        _: &ToggleInvalidOnly,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search_focused {
            return;
        }
        self.filter.only_invalid_json = !self.filter.only_invalid_json;
        self.rebuild_filtered();
        cx.notify();
    }

    fn on_reset_filters(&mut self, _: &ResetFilters, _window: &mut Window, cx: &mut Context<Self>) {
        if self.search_focused {
            return;
        }
        self.filter = LogFilter::default();
        self.rebuild_filtered();
        self.status_message = "Filters cleared".into();
        cx.notify();
    }

    fn on_toggle_search(&mut self, _: &ToggleSearch, _window: &mut Window, cx: &mut Context<Self>) {
        self.search_focused = !self.search_focused;
        cx.notify();
    }

    fn on_copy_selected(
        &mut self,
        _: &CopySelectedJson,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search_focused {
            return;
        }
        if let Some(entry) = self.selected_entry() {
            let line = entry.line_number;
            let text = entry.pretty_json.clone();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.status_message = format!("Copied line #{line} JSON to clipboard").into();
            cx.notify();
        }
    }

    fn on_reload_file(&mut self, _: &ReloadFile, _window: &mut Window, cx: &mut Context<Self>) {
        if self.search_focused {
            return;
        }
        if let Some(path) = self.source_path.clone() {
            self.load_file_async(path, cx);
        } else {
            self.entries = parse_jsonl_str(sample_jsonl());
            self.counts = LevelCounts::from_entries(&self.entries);
            self.rebuild_filtered();
            self.status_message = "Reloaded sample logs".into();
            cx.notify();
        }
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
        match event.keystroke.key.as_str() {
            "escape" | "enter" => {
                self.search_focused = false;
                cx.notify();
            }
            "backspace" => {
                self.filter.query.pop();
                self.rebuild_filtered();
                cx.notify();
            }
            _ => {
                if !event.keystroke.modifiers.control
                    && !event.keystroke.modifiers.platform
                    && !event.keystroke.modifiers.alt
                    && let Some(ch) = &event.keystroke.key_char
                {
                    self.filter.query.push_str(ch);
                    self.rebuild_filtered();
                    cx.notify();
                }
            }
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let source_label = self
            .source_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "sample.jsonl (built-in)".to_string());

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
                                self.filtered_indices.len(),
                                self.entries.len()
                            )),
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
                                this.on_reload_file(&ReloadFile, window, cx);
                            }))
                            .child("Reload"),
                    ),
            )
            .into_any_element()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let search_border = if self.search_focused {
            theme::BLUE
        } else {
            theme::BORDER
        };
        let search_text = if self.filter.query.is_empty() {
            if self.search_focused {
                "Type query (e.g. service:checkout status:504) | Esc to exit".to_string()
            } else {
                "Press / or click to filter (supports key:value)...".to_string()
            }
        } else if self.search_focused {
            format!("{}|", self.filter.query)
        } else {
            self.filter.query.clone()
        };
        let search_text_color = if self.filter.query.is_empty() {
            theme::TEXT_MUTED
        } else {
            theme::TEXT_PRIMARY
        };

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
                        self.counts.error,
                        self.filter.show_error,
                        theme::RED,
                        theme::RED_BG,
                        cx.listener(|this, _, window, cx| {
                            this.search_focused = false;
                            this.on_toggle_error(&ToggleError, window, cx);
                        }),
                    ))
                    .child(self.render_level_pill(
                        "pill-warn",
                        "WARN",
                        self.counts.warn,
                        self.filter.show_warn,
                        theme::YELLOW,
                        theme::YELLOW_BG,
                        cx.listener(|this, _, window, cx| {
                            this.search_focused = false;
                            this.on_toggle_warn(&ToggleWarn, window, cx);
                        }),
                    ))
                    .child(self.render_level_pill(
                        "pill-info",
                        "INFO",
                        self.counts.info,
                        self.filter.show_info,
                        theme::BLUE,
                        theme::BLUE_BG,
                        cx.listener(|this, _, window, cx| {
                            this.search_focused = false;
                            this.on_toggle_info(&ToggleInfo, window, cx);
                        }),
                    ))
                    .child(self.render_level_pill(
                        "pill-debug",
                        "DEBUG",
                        self.counts.debug,
                        self.filter.show_debug,
                        theme::TEAL,
                        theme::TEAL_BG,
                        cx.listener(|this, _, window, cx| {
                            this.search_focused = false;
                            this.on_toggle_debug(&ToggleDebug, window, cx);
                        }),
                    ))
                    .when(self.counts.invalid_json > 0, |this| {
                        this.child(self.render_level_pill(
                            "pill-invalid",
                            "INVALID JSON",
                            self.counts.invalid_json,
                            self.filter.only_invalid_json,
                            theme::MAUVE,
                            theme::MAUVE_BG,
                            cx.listener(|this, _, window, cx| {
                                this.search_focused = false;
                                this.on_toggle_invalid_only(&ToggleInvalidOnly, window, cx);
                            }),
                        ))
                    })
                    .when(!self.filter.is_default(), |this| {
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
            .child(
                div()
                    .id("search-box")
                    .w(px(340.))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(theme::BG_MANTLE))
                    .border_1()
                    .border_color(rgb(search_border))
                    .cursor_text()
                    .text_xs()
                    .text_color(rgb(search_text_color))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.search_focused = true;
                        cx.notify();
                    }))
                    .child(search_text),
            )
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
        if self.filtered_indices.is_empty() {
            return div()
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgb(theme::TEXT_MUTED))
                .child("No log lines match the active filters.")
                .into_any_element();
        }

        let item_count = self.filtered_indices.len();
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
                            .map(|pos| {
                                let entry_idx = this.filtered_indices[pos];
                                let entry = &this.entries[entry_idx];
                                let is_selected = this.selected_pos == Some(pos);
                                let ts = entry
                                    .timestamp
                                    .as_deref()
                                    .map(short_timestamp)
                                    .unwrap_or("—");
                                let target = entry.target.as_deref().unwrap_or("-");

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
                                            .child(ts.to_string()),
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
                                            .text_color(rgb(if entry.level == LogLevel::Error {
                                                theme::RED
                                            } else {
                                                theme::TEXT_PRIMARY
                                            }))
                                            .child(entry.message.clone()),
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
        let Some(entry) = self.selected_entry() else {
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
        let timestamp = entry.timestamp.clone().unwrap_or_else(|| "N/A".to_string());
        let target = entry.target.clone().unwrap_or_else(|| "N/A".to_string());
        let message = entry.message.clone();
        let fields = entry.fields.clone();
        let pretty_json = entry.pretty_json.clone();
        let is_valid_json = entry.is_valid_json;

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
                            }),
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
                                .child("STRUCTURED FIELDS"),
                        )
                        .child(
                            div()
                                .rounded_md()
                                .bg(rgb(theme::BG_BASE))
                                .border_1()
                                .border_color(rgb(theme::BORDER))
                                .flex()
                                .flex_col()
                                .children(fields.into_iter().map(|(k, v)| {
                                    div()
                                        .px_3()
                                        .py_1p5()
                                        .border_b_1()
                                        .border_color(rgb(theme::BG_MANTLE))
                                        .flex()
                                        .justify_between()
                                        .gap_3()
                                        .text_xs()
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
                    .child(KeyHint::new("1-4", "Levels"))
                    .child(KeyHint::new("/", "Filter"))
                    .child(KeyHint::new("0", "Reset"))
                    .child(KeyHint::new("c", "Copy"))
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

impl Render for LogInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("jsonl-lens-root")
            .key_context("LogInspector")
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
            .on_action(cx.listener(Self::on_toggle_invalid_only))
            .on_action(cx.listener(Self::on_reset_filters))
            .on_action(cx.listener(Self::on_toggle_search))
            .on_action(cx.listener(Self::on_copy_selected))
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

fn short_timestamp(ts: &str) -> &str {
    // Extract HH:MM:SS.mmm from ISO-8601 strings when possible.
    if let Some((_, time_part)) = ts.split_once('T') {
        let trimmed = time_part.trim_end_matches('Z');
        return &trimmed[..trimmed.len().min(12)];
    }
    &ts[..ts.len().min(12)]
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use gpui::{AppContext, TestAppContext, VisualTestContext};

    use crate::app::{
        LogInspectorView, ResetFilters, SelectLast, SelectNext, SelectPrev, ToggleError,
        ToggleInvalidOnly,
    };
    use crate::model::{LogLevel, parse_jsonl_str, sample_jsonl};

    #[core::prelude::v1::test]
    fn parses_standard_pino_and_malformed_lines() {
        let entries = parse_jsonl_str(sample_jsonl());
        assert_eq!(entries.len(), 12);
        assert_eq!(entries[0].level, LogLevel::Info);
        assert_eq!(entries[4].level, LogLevel::Error);
        assert_eq!(entries[6].level, LogLevel::Warn); // pino numeric 40
        assert_eq!(entries[7].level, LogLevel::Error); // pino numeric 50
        assert!(!entries[9].is_valid_json);
    }

    #[gpui::test]
    fn filters_by_query_and_structured_field(cx: &mut TestAppContext) {
        let view = cx.new(|cx| LogInspectorView::new(None, cx));

        view.update(cx, |v, cx| v.set_query("service:checkout", cx));
        assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 2);

        view.update(cx, |v, cx| v.set_query("status:504 retryable:true", cx));
        assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 1);
        let msg = view.read_with(cx, |v, _| v.selected_entry().map(|e| e.message.clone()));
        assert_eq!(
            msg.as_deref(),
            Some("Upstream gateway timeout after 3 retries")
        );
    }

    #[gpui::test]
    async fn visual_action_dispatch_moves_selection_and_toggles_levels(cx: &mut TestAppContext) {
        let window = cx
            .update(|cx| {
                cx.open_window(Default::default(), |_, cx| {
                    cx.new(|cx| LogInspectorView::new(None, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut cx).unwrap();

        let focus = view.read_with(&cx, |v, _| v.focus_handle.clone());
        let initial_len = view.read_with(&cx, |v, _| v.filtered_len());
        assert_eq!(initial_len, 12);

        // Move selection down twice, then up once
        cx.update(|window, cx| {
            focus.dispatch_action(&SelectNext, window, cx);
            focus.dispatch_action(&SelectNext, window, cx);
            focus.dispatch_action(&SelectPrev, window, cx);
        });
        assert_eq!(
            view.read_with(&cx, |v, _| v.selected_entry().map(|e| e.line_number)),
            Some(2)
        );

        // Jump to last line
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

        // Toggle invalid-only filter (1 malformed line)
        cx.update(|window, cx| {
            focus.dispatch_action(&ToggleInvalidOnly, window, cx);
        });
        assert_eq!(view.read_with(&cx, |v, _| v.filtered_len()), 1);

        // Reset filters back to all 12 entries
        cx.update(|window, cx| {
            focus.dispatch_action(&ResetFilters, window, cx);
        });
        assert_eq!(view.read_with(&cx, |v, _| v.filtered_len()), 12);
    }

    #[gpui::test]
    async fn loads_jsonl_file_asynchronously(cx: &mut TestAppContext) {
        let path = std::env::temp_dir().join("jsonl_lens_test_sample.jsonl");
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

        let view = cx.new(|cx| LogInspectorView::new(Some(path.clone()), cx));
        cx.run_until_parked();

        assert_eq!(view.read_with(cx, |v, _| v.filtered_len()), 2);
        assert_eq!(
            view.read_with(cx, |v, _| v
                .selected_entry()
                .map(|e| e.message.as_str().to_string())),
            Some("disk full".to_string())
        );

        let _ = std::fs::remove_file(path);
    }
}

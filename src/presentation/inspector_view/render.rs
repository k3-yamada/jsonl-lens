use gpui::{
    AnyElement, App, ClickEvent, Context, ElementInputHandler, SharedString, Window, canvas, div,
    prelude::*, px, rgb, uniform_list,
};

use super::LIST_ROW_HEIGHT;
use super::LogInspectorView;
use super::actions::{
    CopyRawLine, CopySelectedJson, ExportFiltered, ReloadFile, ResetFilters, ToggleFollow,
    ToggleInvalidOnly,
};
use crate::domain::LogLevel;
use crate::domain::timestamp::format_short_timestamp;
use crate::presentation::components::{
    KeyHint, LevelBadge, StatusTag, action_button, level_colors, theme,
};
use crate::presentation::display_text::{
    DETAIL_FIELDS_MAX, DETAIL_TEXT_MAX_CHARS, FIELD_TEXT_MAX_CHARS, ROW_PREVIEW_MAX_CHARS,
    line_number_column_width, payload_truncation_note, single_line_preview, truncate_for_display,
};

/// Text that fits in the search box, in half-width character units (ASCII = 1,
/// full-width = 2). The box is 360px wide and uses the extra-small text size.
const SEARCH_BOX_WIDTH_UNITS: usize = 50;

const LEVEL_PILLS: [(&str, LogLevel, bool); 6] = [
    ("pill-err", LogLevel::Error, false),
    ("pill-warn", LogLevel::Warn, false),
    ("pill-info", LogLevel::Info, false),
    ("pill-debug", LogLevel::Debug, false),
    ("pill-trace", LogLevel::Trace, false),
    ("pill-other", LogLevel::Unknown, true),
];

impl LogInspectorView {
    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let source_label = self.source.label();
        let can_follow = self.source.supports_follow() || self.source.is_streaming();
        let following = self.follow_mode;
        let follow_label = if self.follow_paused() {
            "Follow: PAUSED"
        } else if following {
            "Follow: ON"
        } else {
            "Follow"
        };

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
                        this.child(StatusTag::new(
                            format!("{} older lines dropped", self.session.dropped_count()),
                            theme::YELLOW,
                            theme::YELLOW_BG,
                        ))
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
                                .child(follow_label),
                        )
                    })
                    .child(action_button(
                        "export-btn",
                        "Export",
                        cx.listener(|this, _, window, cx| {
                            this.search_focused = false;
                            this.on_export_filtered(&ExportFiltered, window, cx);
                        }),
                    ))
                    .child(action_button(
                        "reload-btn",
                        "Reload",
                        cx.listener(|this, _, window, cx| {
                            this.search_focused = false;
                            this.on_reload_file(&ReloadFile, window, cx);
                        }),
                    )),
            )
            .into_any_element()
    }

    pub(super) fn render_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let filter = self.session.filter();
        let counts = self.session.counts();

        let mut pills_row = div().flex().items_center().gap_2();
        for (id, level, hide_when_zero) in LEVEL_PILLS {
            let count = counts.count(level);
            if hide_when_zero && count == 0 {
                continue;
            }
            pills_row = pills_row.child(self.render_filter_pill(
                id,
                level.label(),
                count,
                filter.is_level_enabled(level),
                level_colors(level),
                cx.listener(move |this, event: &ClickEvent, _, cx| {
                    this.search_focused = false;
                    if event.modifiers().alt {
                        this.solo_level(level, cx);
                    } else {
                        this.toggle_level(level, cx);
                    }
                }),
            ));
        }

        if counts.invalid_json > 0 {
            pills_row = pills_row.child(self.render_filter_pill(
                "pill-invalid",
                "INVALID JSON",
                counts.invalid_json,
                filter.only_invalid_json,
                (theme::MAUVE, theme::MAUVE_BG),
                cx.listener(|this, _, window, cx| {
                    this.search_focused = false;
                    this.on_toggle_invalid_only(&ToggleInvalidOnly, window, cx);
                }),
            ));
        }

        if !filter.is_default() {
            pills_row = pills_row.child(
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
            );
        }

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
            .child(pills_row)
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
            let (before, mid, after) = self
                .search_input
                .display_parts_within(SEARCH_BOX_WIDTH_UNITS);
            div()
                .flex()
                .items_center()
                .whitespace_nowrap()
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
                .truncate()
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

    fn render_filter_pill(
        &self,
        id: &'static str,
        label: &'static str,
        count: usize,
        active: bool,
        colors: (u32, u32),
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let (fg, bg) = colors;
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

    pub(super) fn render_list_pane(&self, cx: &mut Context<Self>) -> AnyElement {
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

        let line_number_width =
            line_number_column_width(self.session.last_line_number().unwrap_or(0));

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
                    cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                        range
                            .filter_map(|pos| {
                                let entry = this.session.entry_at_filtered_pos(pos)?;
                                let is_selected = this.session.selected_pos() == Some(pos);
                                let ts = entry
                                    .timestamp
                                    .as_deref()
                                    .map(|raw| {
                                        single_line_preview(
                                            &format_short_timestamp(raw),
                                            ROW_PREVIEW_MAX_CHARS,
                                        )
                                    })
                                    .unwrap_or_else(|| "—".to_string());
                                // Rows have a fixed height: every cell is a single clipped
                                // line so long or multi-line values never spill into
                                // neighbouring rows (#43).
                                let target = single_line_preview(
                                    entry.target.as_deref().unwrap_or("-"),
                                    ROW_PREVIEW_MAX_CHARS,
                                );
                                let message =
                                    single_line_preview(&entry.message, ROW_PREVIEW_MAX_CHARS);

                                Some(
                                    div()
                                        .id(("log-row", pos))
                                        .h(px(LIST_ROW_HEIGHT))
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
                                                .w(line_number_width)
                                                .flex_shrink_0()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_xs()
                                                .text_color(rgb(theme::TEXT_MUTED))
                                                .child(format!("#{}", entry.line_number)),
                                        )
                                        .child(
                                            div()
                                                .w(px(96.))
                                                .flex_shrink_0()
                                                .truncate()
                                                .text_xs()
                                                .text_color(rgb(theme::TEXT_SUBTEXT))
                                                .child(ts),
                                        )
                                        .child(LevelBadge::new(entry.level))
                                        .child(
                                            div()
                                                .w(px(110.))
                                                .flex_shrink_0()
                                                .truncate()
                                                .text_xs()
                                                .text_color(rgb(theme::MAUVE))
                                                .child(target),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_xs()
                                                .text_color(rgb(
                                                    if entry.level == LogLevel::Error {
                                                        theme::RED
                                                    } else {
                                                        theme::TEXT_PRIMARY
                                                    },
                                                ))
                                                .child(message),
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

    pub(super) fn render_detail_pane(&self, cx: &mut Context<Self>) -> AnyElement {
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
        let timestamp = truncate_for_display(
            entry.timestamp.as_deref().unwrap_or("N/A"),
            FIELD_TEXT_MAX_CHARS,
        );
        let target = truncate_for_display(
            entry.target.as_deref().unwrap_or("N/A"),
            FIELD_TEXT_MAX_CHARS,
        );
        // Everything drawn here is length-limited so one huge value cannot make
        // every frame slow (#47). Copy actions still use the complete text.
        let message = truncate_for_display(&entry.message, DETAIL_TEXT_MAX_CHARS);
        let total_fields = entry.fields.len();
        let fields: Vec<(String, String)> = entry
            .fields
            .iter()
            .take(DETAIL_FIELDS_MAX)
            .map(|(k, v)| {
                (
                    truncate_for_display(k, FIELD_TEXT_MAX_CHARS),
                    truncate_for_display(v, FIELD_TEXT_MAX_CHARS),
                )
            })
            .collect();
        let hidden_fields = total_fields - fields.len();
        let (mut pretty_json, payload_truncated) =
            entry.format_pretty_json_capped(Some(DETAIL_TEXT_MAX_CHARS));
        if payload_truncated {
            pretty_json.push_str(&payload_truncation_note(entry.raw_json.chars().count()));
        }
        let is_valid_json = entry.is_valid_json;
        let has_invalid_utf8 = entry.has_invalid_utf8;

        div()
            .id("detail-pane")
            .debug_selector(|| "detail-pane".to_string())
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
                                this.child(StatusTag::new(
                                    "Malformed JSON",
                                    theme::RED,
                                    theme::RED_BG,
                                ))
                            })
                            .when(has_invalid_utf8, |this| {
                                this.child(StatusTag::new(
                                    "Invalid UTF-8",
                                    theme::YELLOW,
                                    theme::YELLOW_BG,
                                ))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(action_button(
                                "copy-raw-btn",
                                "Copy Raw",
                                cx.listener(|this, _, window, cx| {
                                    this.search_focused = false;
                                    this.on_copy_raw_line(&CopyRawLine, window, cx);
                                }),
                            ))
                            .child(action_button(
                                "copy-json-btn",
                                "Copy JSON",
                                cx.listener(|this, _, window, cx| {
                                    this.search_focused = false;
                                    this.on_copy_selected(&CopySelectedJson, window, cx);
                                }),
                            )),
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
                                    div()
                                        .id(("field-row", ix))
                                        .px_3()
                                        .py_1p5()
                                        .border_b_1()
                                        .border_color(rgb(theme::BG_MANTLE))
                                        .hover(|s| s.bg(rgb(theme::BG_SURFACE0)))
                                        .cursor_pointer()
                                        .flex()
                                        .items_start()
                                        .justify_between()
                                        .gap_3()
                                        .text_xs()
                                        .on_click(cx.listener(
                                            move |view, event: &ClickEvent, _, cx| {
                                                view.search_focused = false;
                                                // Look the full value up at click time: the
                                                // drawn text may be a shortened copy.
                                                let Some((key, value)) = view
                                                    .session
                                                    .selected_entry()
                                                    .and_then(|entry| entry.fields.get(ix))
                                                    .map(|(k, v)| (k.to_string(), v.to_string()))
                                                else {
                                                    return;
                                                };
                                                if event.modifiers().alt {
                                                    view.copy_field_value(&key, &value, cx);
                                                } else {
                                                    view.append_field_filter(&key, &value, cx);
                                                }
                                            },
                                        ))
                                        .child(
                                            div()
                                                .debug_selector(move || format!("field-key-{ix}"))
                                                .max_w(px(180.))
                                                .flex_shrink_0()
                                                .truncate()
                                                .text_color(rgb(theme::BLUE))
                                                .child(k),
                                        )
                                        .child(
                                            div()
                                                .debug_selector(move || format!("field-value-{ix}"))
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .text_right()
                                                .text_color(rgb(theme::GREEN))
                                                .child(v),
                                        )
                                }))
                                .when(hidden_fields > 0, |this| {
                                    this.child(
                                        div()
                                            .px_3()
                                            .py_1p5()
                                            .text_xs()
                                            .text_color(rgb(theme::TEXT_MUTED))
                                            .child(format!(
                                                "\u{2026} {hidden_fields} more fields not shown"
                                            )),
                                    )
                                }),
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

    pub(super) fn render_footer(&self) -> AnyElement {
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

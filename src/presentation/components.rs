use gpui::{
    AnyElement, App, ClickEvent, InteractiveElement, IntoElement, ParentElement, RenderOnce,
    SharedString, StatefulInteractiveElement, Styled, Window, div, px, rgb,
};

use crate::domain::LogLevel;

/// Catppuccin Mocha inspired palette for crisp dark-mode log inspection.
pub mod theme {
    pub const BG_BASE: u32 = 0x1e1e2e;
    pub const BG_MANTLE: u32 = 0x181825;
    pub const BG_SURFACE0: u32 = 0x313244;
    pub const BG_SURFACE1: u32 = 0x45475a;
    pub const BG_SELECTED: u32 = 0x2a2d43;
    pub const BORDER: u32 = 0x3b3d52;
    pub const TEXT_PRIMARY: u32 = 0xcdd6f4;
    pub const TEXT_SUBTEXT: u32 = 0xa6adc8;
    pub const TEXT_MUTED: u32 = 0x6c7086;

    pub const RED: u32 = 0xf38ba8;
    pub const RED_BG: u32 = 0x3a202c;
    pub const YELLOW: u32 = 0xf9e2af;
    pub const YELLOW_BG: u32 = 0x383224;
    pub const BLUE: u32 = 0x89b4fa;
    pub const BLUE_BG: u32 = 0x212c42;
    pub const TEAL: u32 = 0x94e2d5;
    pub const TEAL_BG: u32 = 0x1f3536;
    pub const MAUVE: u32 = 0xcba6f7;
    pub const MAUVE_BG: u32 = 0x302642;
    pub const GREEN: u32 = 0xa6e3a1;
}

pub fn level_colors(level: LogLevel) -> (u32, u32) {
    match level {
        LogLevel::Error => (theme::RED, theme::RED_BG),
        LogLevel::Warn => (theme::YELLOW, theme::YELLOW_BG),
        LogLevel::Info => (theme::BLUE, theme::BLUE_BG),
        LogLevel::Debug => (theme::TEAL, theme::TEAL_BG),
        LogLevel::Trace => (theme::TEXT_SUBTEXT, theme::BG_SURFACE0),
        LogLevel::Unknown => (theme::MAUVE, theme::MAUVE_BG),
    }
}

#[derive(IntoElement)]
pub struct LevelBadge {
    level: LogLevel,
}

impl LevelBadge {
    pub fn new(level: LogLevel) -> Self {
        Self { level }
    }
}

impl RenderOnce for LevelBadge {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let (fg, bg) = level_colors(self.level);
        div()
            .w(px(52.))
            .flex_shrink_0()
            .flex()
            .justify_center()
            .items_center()
            .px_1p5()
            .py_0p5()
            .rounded_sm()
            .bg(rgb(bg))
            .text_color(rgb(fg))
            .text_xs()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(self.level.label())
    }
}

#[derive(IntoElement)]
pub struct StatusTag {
    label: SharedString,
    fg: u32,
    bg: u32,
}

impl StatusTag {
    pub fn new(label: impl Into<SharedString>, fg: u32, bg: u32) -> Self {
        Self {
            label: label.into(),
            fg,
            bg,
        }
    }
}

impl RenderOnce for StatusTag {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .px_1p5()
            .py_0p5()
            .rounded_sm()
            .bg(rgb(self.bg))
            .text_xs()
            .text_color(rgb(self.fg))
            .child(self.label)
    }
}

pub fn action_button(
    id: &'static str,
    label: impl Into<SharedString>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .px_2p5()
        .py_1()
        .rounded_md()
        .bg(rgb(theme::BG_SURFACE0))
        .hover(|s| s.bg(rgb(theme::BG_SURFACE1)))
        .cursor_pointer()
        .text_xs()
        .text_color(rgb(theme::TEXT_PRIMARY))
        .on_click(on_click)
        .child(label.into())
        .into_any_element()
}

#[derive(IntoElement)]
pub struct KeyHint {
    key: SharedString,
    label: SharedString,
}

impl KeyHint {
    pub fn new(key: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
        }
    }
}

impl RenderOnce for KeyHint {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(theme::BG_SURFACE0))
                    .text_color(rgb(theme::TEXT_PRIMARY))
                    .text_xs()
                    .child(self.key),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(self.label),
            )
    }
}

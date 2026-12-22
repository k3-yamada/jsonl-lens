use std::path::PathBuf;

use gpui::{
    App, AppContext, Bounds, Focusable, QuitMode, TaskExt, WindowBounds, WindowOptions, px, size,
};
use gpui_platform::application;
use jsonl_lens::app::{LogInspectorView, register_keybindings};

fn main() {
    let source_path = std::env::args_os().nth(1).map(PathBuf::from);

    application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            register_keybindings(cx);

            let bounds = Bounds::centered(None, size(px(1180.0), px(740.0)), cx);
            let path = source_path.clone();
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                move |window, cx| {
                    let view = cx.new(|cx| LogInspectorView::new(path, cx));
                    view.focus_handle(cx).focus(window, cx);
                    view
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}

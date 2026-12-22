use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, AppContext, Bounds, Focusable, QuitMode, TaskExt, WindowBounds, WindowOptions, px, size,
};
use gpui_platform::application;
use jsonl_lens::infra::file_source::FileLogSource;
use jsonl_lens::infra::sample_source::SampleLogSource;
use jsonl_lens::infra::stdin_source::StdinLogSource;
use jsonl_lens::presentation::inspector_view::{LogInspectorView, register_keybindings};
use jsonl_lens::usecase::port::LogSource;

fn resolve_log_source() -> Arc<dyn LogSource> {
    if let Some(arg) = std::env::args_os().nth(1) {
        if arg == "-" {
            match StdinLogSource::read_from_stdin() {
                Ok(src) => return Arc::new(src),
                Err(err) => {
                    eprintln!("{err}");
                    return Arc::new(SampleLogSource);
                }
            }
        }
        return Arc::new(FileLogSource::new(PathBuf::from(arg)));
    }

    if !std::io::stdin().is_terminal()
        && let Ok(src) = StdinLogSource::read_from_stdin()
    {
        return Arc::new(src);
    }

    Arc::new(SampleLogSource)
}

fn main() {
    let source = resolve_log_source();

    application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            register_keybindings(cx);

            let bounds = Bounds::centered(None, size(px(1180.0), px(740.0)), cx);
            let source = Arc::clone(&source);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                move |window, cx| {
                    let view = cx.new(|cx| LogInspectorView::new(Arc::clone(&source), cx));
                    view.focus_handle(cx).focus(window, cx);
                    view
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}

use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, AppContext, Bounds, Focusable, QuitMode, TaskExt, WindowBounds, WindowOptions, px, size,
};
use gpui_platform::application;
use jsonl_lens::infra::file_exporter::FileLogExporter;
use jsonl_lens::infra::file_source::FileLogSource;
use jsonl_lens::infra::sample_source::SampleLogSource;
use jsonl_lens::infra::stdin_source::StreamingStdinSource;
use jsonl_lens::presentation::inspector_view::{LogInspectorView, register_keybindings};
use jsonl_lens::usecase::port::{LogExporter, LogSource};

fn resolve_log_source() -> Arc<dyn LogSource> {
    if let Some(arg) = std::env::args_os().nth(1) {
        if arg == "--sample" {
            return Arc::new(SampleLogSource);
        }
        if arg == "-" {
            return Arc::new(StreamingStdinSource::spawn_stdin());
        }
        return Arc::new(FileLogSource::new(PathBuf::from(arg)));
    }

    if !std::io::stdin().is_terminal() {
        return Arc::new(StreamingStdinSource::spawn_stdin());
    }

    Arc::new(SampleLogSource)
}

fn main() {
    let source = resolve_log_source();
    let exporter: Arc<dyn LogExporter> = Arc::new(FileLogExporter::default());

    application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            register_keybindings(cx);

            let bounds = Bounds::centered(None, size(px(1180.0), px(740.0)), cx);
            let source = Arc::clone(&source);
            let exporter = Arc::clone(&exporter);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                move |window, cx| {
                    let view = cx.new(|cx| {
                        LogInspectorView::new(Arc::clone(&source), cx)
                            .with_exporter(Arc::clone(&exporter))
                    });
                    view.focus_handle(cx).focus(window, cx);
                    view
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}

use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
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

const VERSION_STR: &str = concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION"));

const HELP_TEXT: &str = "\
JSONL Lens — Fast native GPU-accelerated JSONL/NDJSON structured log inspector

USAGE:
    jsonl-lens [OPTIONS] [FILE]

ARGS:
    [FILE]       Path to a .jsonl / .ndjson file, or `-` to stream from stdin.
                 If omitted, streams from stdin when piped, or opens built-in sample logs.

OPTIONS:
    --sample     Open the built-in sample logs
    -h, --help   Print this help message and exit
    -V, --version
                 Print version information and exit

EXAMPLES:
    jsonl-lens app.jsonl
    tail -f app.jsonl | jsonl-lens
    cat app.jsonl | jsonl-lens -
    jsonl-lens --sample
";

#[derive(Debug, Clone, PartialEq, Eq)]
enum SourceSpec {
    Sample,
    Stdin,
    File(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliAction {
    ShowHelp,
    ShowVersion,
    Run {
        source: SourceSpec,
        warnings: Vec<String>,
    },
}

fn parse_cli_args<I, S>(args: I, stdin_is_terminal: bool) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut source: Option<SourceSpec> = None;
    let mut warnings = Vec::new();
    let mut end_of_options = false;

    for raw in args {
        let arg: OsString = raw.into();
        if !end_of_options {
            if arg == "--" {
                end_of_options = true;
                continue;
            }
            if arg == "-h" || arg == "--help" {
                return Ok(CliAction::ShowHelp);
            }
            if arg == "-V" || arg == "--version" {
                return Ok(CliAction::ShowVersion);
            }
            if arg == "--sample" {
                if source.is_none() {
                    source = Some(SourceSpec::Sample);
                } else {
                    warnings.push(
                        "Warning: ignoring extra argument `--sample` (a source was already specified)"
                            .to_string(),
                    );
                }
                continue;
            }
            if arg == "-" {
                if source.is_none() {
                    source = Some(SourceSpec::Stdin);
                } else {
                    warnings.push(
                        "Warning: ignoring extra argument `-` (a source was already specified)"
                            .to_string(),
                    );
                }
                continue;
            }
            if let Some(s) = arg.to_str()
                && s.starts_with('-')
            {
                return Err(format!(
                    "Error: unknown option `{s}`\nRun `jsonl-lens --help` for usage."
                ));
            }
        }

        if source.is_none() {
            source = Some(SourceSpec::File(PathBuf::from(arg)));
        } else {
            warnings.push(format!(
                "Warning: ignoring extra argument `{}` (only one log source can be opened at a time)",
                arg.to_string_lossy()
            ));
        }
    }

    let resolved = source.unwrap_or(if stdin_is_terminal {
        SourceSpec::Sample
    } else {
        SourceSpec::Stdin
    });

    Ok(CliAction::Run {
        source: resolved,
        warnings,
    })
}

fn build_log_source(spec: SourceSpec) -> Arc<dyn LogSource> {
    match spec {
        SourceSpec::Sample => Arc::new(SampleLogSource),
        SourceSpec::Stdin => Arc::new(StreamingStdinSource::spawn_stdin()),
        SourceSpec::File(path) => Arc::new(FileLogSource::new(path)),
    }
}

fn main() -> ExitCode {
    let action = match parse_cli_args(std::env::args_os().skip(1), std::io::stdin().is_terminal()) {
        Ok(action) => action,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(2);
        }
    };

    let source_spec = match action {
        CliAction::ShowHelp => {
            print!("{HELP_TEXT}");
            return ExitCode::SUCCESS;
        }
        CliAction::ShowVersion => {
            println!("{VERSION_STR}");
            return ExitCode::SUCCESS;
        }
        CliAction::Run { source, warnings } => {
            for warning in warnings {
                eprintln!("{warning}");
            }
            source
        }
    };

    let source = build_log_source(source_spec);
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

    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{CliAction, SourceSpec, parse_cli_args};

    #[test]
    fn parses_help_and_version_flags() {
        assert_eq!(parse_cli_args(["--help"], true), Ok(CliAction::ShowHelp));
        assert_eq!(parse_cli_args(["-h"], true), Ok(CliAction::ShowHelp));
        assert_eq!(
            parse_cli_args(["--version"], true),
            Ok(CliAction::ShowVersion)
        );
        assert_eq!(parse_cli_args(["-V"], true), Ok(CliAction::ShowVersion));
    }

    #[test]
    fn parses_sources_and_defaults() {
        assert_eq!(
            parse_cli_args(Vec::<&str>::new(), true),
            Ok(CliAction::Run {
                source: SourceSpec::Sample,
                warnings: vec![],
            })
        );
        assert_eq!(
            parse_cli_args(Vec::<&str>::new(), false),
            Ok(CliAction::Run {
                source: SourceSpec::Stdin,
                warnings: vec![],
            })
        );
        assert_eq!(
            parse_cli_args(["--sample"], false),
            Ok(CliAction::Run {
                source: SourceSpec::Sample,
                warnings: vec![],
            })
        );
        assert_eq!(
            parse_cli_args(["-"], true),
            Ok(CliAction::Run {
                source: SourceSpec::Stdin,
                warnings: vec![],
            })
        );
        assert_eq!(
            parse_cli_args(["logs/app.jsonl"], true),
            Ok(CliAction::Run {
                source: SourceSpec::File(PathBuf::from("logs/app.jsonl")),
                warnings: vec![],
            })
        );
        // `--` allows opening a file whose name starts with `-`
        assert_eq!(
            parse_cli_args(["--", "-weird.jsonl"], true),
            Ok(CliAction::Run {
                source: SourceSpec::File(PathBuf::from("-weird.jsonl")),
                warnings: vec![],
            })
        );
    }

    #[test]
    fn rejects_unknown_options_and_warns_on_extra_arguments() {
        let err = parse_cli_args(["--unknown"], true).unwrap_err();
        assert!(err.contains("unknown option `--unknown`"));

        let err_short = parse_cli_args(["-x"], true).unwrap_err();
        assert!(err_short.contains("unknown option `-x`"));

        let result = parse_cli_args(["first.jsonl", "second.jsonl"], true).unwrap();
        assert_eq!(
            result,
            CliAction::Run {
                source: SourceSpec::File(PathBuf::from("first.jsonl")),
                warnings: vec![
                    "Warning: ignoring extra argument `second.jsonl` (only one log source can be opened at a time)"
                        .to_string(),
                ],
            }
        );
    }
}

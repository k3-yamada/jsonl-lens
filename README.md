# JSONL Lens

A fast, lightweight, native GPU-accelerated JSONL / NDJSON structured log inspector built with **Rust** and **GPUI** (`gpui` + `gpui_platform`).

## Why JSONL Lens?

Modern backend services (`tracing`, `pino`, `zap`, `slog`), containers, and AI coding agents emit massive `.jsonl` / `.ndjson` files. Opening them in editors is slow and unreadable; pure CLI tools lack interactive master-detail browsing and visual level toggling.

**JSONL Lens** solves this with:
- **120 FPS virtualized scrolling** via GPUI's `uniform_list`
- **Asynchronous loading** on GPUI's background executor (`cx.background_spawn`)
- **Multiple input sources**: local file path, piped `stdin` (`docker logs app | jsonl-lens`), or built-in sample logs
- **Automatic schema normalization** across common timestamp, level (including `pino` numeric levels `10`–`50`), service/target, and message fields
- **Malformed JSON isolation** so raw `stderr` lines aren't lost and can be filtered with one key (`5`)
- **Structured & negation search** supporting multi-term AND queries, `key:value` / `key=value` (e.g. `url=http://x/y`), double-quoted/escaped values and keys (`reason:"out of stock"`, `"k8s:app":web`, `"order created"`), and `-exclude` syntax (e.g. `service:checkout -reason:"out of stock"`), plus click-to-filter on structured fields in the detail pane
  - Bare `key:` / `key=` without a value is ignored as an incomplete filter while typing; wrap literal text containing `:` or `=` in double quotes (e.g. `"error:"` to match `Error: failed`), and use `key:""` to match explicitly empty values
- **Keyboard-first workflow** (`j`/`k` navigation, `g`/`G` top/bottom, `1`–`5` filter toggles, `/` search, `0` reset, `c` copy formatted JSON, `r` reload)

## Architecture (Clean Architecture)

Dependencies strictly point inward (`presentation` / `infra` → `usecase` → `domain`):

```text
src/
├── domain/        # Pure entities, value objects, and JSONL parser (no I/O, no GPUI)
├── usecase/       # LogSource outbound port trait and UI-independent LogSession state machine
├── infra/         # LogSource adapters: FileLogSource, StdinLogSource, SampleLogSource
├── presentation/  # GPUI view, RenderOnce components, theme, and keybindings
└── main.rs        # Composition root (CLI / stdin detection and dependency injection)
```

## Usage

```bash
# Launch with built-in sample logs (interactive terminal with no args, or explicit --sample)
cargo run
cargo run -- --sample

# Inspect a local .jsonl / .ndjson file
cargo run -- /path/to/app.jsonl

# Pipe logs from stdin (explicit "-" also reads stdin)
cat /path/to/app.jsonl | cargo run
cat /path/to/app.jsonl | cargo run -- -
```

If reading from `stdin` fails, the error is shown in the UI rather than falling back to sample logs.

## Testing

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

## License

Licensed under either of:

- [MIT License](LICENSE-MIT)
- [Apache License, Version 2.0](LICENSE-APACHE)

at your option.

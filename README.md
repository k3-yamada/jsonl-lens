# JSONL Lens

A fast, lightweight, native GPU-accelerated JSONL / NDJSON structured log inspector built with **Rust** and **GPUI** (`gpui` + `gpui_platform`).

## Why JSONL Lens?

Modern backend services (`tracing`, `pino`, `zap`, `slog`), containers, and AI coding agents emit massive `.jsonl` / `.ndjson` files. Opening them in editors is slow and unreadable; pure CLI tools lack interactive master-detail browsing and visual level toggling.

**JSONL Lens** solves this with:
- **120 FPS virtualized scrolling** via GPUI's `uniform_list`
- **Asynchronous file parsing** on GPUI's background executor (`cx.background_spawn`)
- **Automatic schema normalization** across common timestamp, level (including `pino` numeric levels `10`–`50`), service/target, and message fields
- **Malformed JSON isolation** so raw `stderr` lines aren't lost and can be filtered with one key (`5`)
- **Structured field search** supporting multi-term AND queries and `key:value` / `key=value` syntax (e.g. `service:checkout status:504`)
- **Keyboard-first workflow** (`j`/`k` navigation, `1`–`5` filter toggles, `/` search, `0` reset, `c` copy formatted JSON, `r` reload)

## Usage

```bash
# Launch with built-in sample logs
cargo run

# Inspect a local .jsonl / .ndjson file
cargo run -- /path/to/app.jsonl
```

## Testing

```bash
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
```

## License

Licensed under either of:

- [MIT License](LICENSE-MIT)
- [Apache License, Version 2.0](LICENSE-APACHE)

at your option.

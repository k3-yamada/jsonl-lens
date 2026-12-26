# JSONL Lens

A fast, lightweight, native GPU-accelerated JSONL / NDJSON structured log inspector built with **Rust** and **GPUI** (`gpui` + `gpui_platform`).

## Why JSONL Lens?

Modern backend services (`tracing`, `pino`, `zap`, `slog`), containers, and AI coding agents emit massive `.jsonl` / `.ndjson` files. Opening them in editors is slow and unreadable; pure CLI tools lack interactive master-detail browsing and visual level toggling.

**JSONL Lens** solves this with:
- **120 FPS virtualized scrolling** via GPUI's `uniform_list`
- **Asynchronous loading & background search** with automatic cancellation of stale queries
- **Streaming `stdin` & live file tailing (`Follow` mode)**: open piped streams (`tail -f app.jsonl | jsonl-lens`) immediately without waiting for EOF, or toggle live file following (`f`) with rotation/truncation detection
- **Automatic schema normalization** across common timestamp, level (including `pino` numeric levels `10`–`50`, `slog` offset levels, and GCP `ALERT`/`EMERGENCY`), service/target, and message fields
- **Complete level filtering**: independent toggles for `ERROR` (`1`), `WARN` (`2`), `INFO` (`3`), `DEBUG` (`4`), `TRACE` (`5`), `OTHER` (`6`), and `INVALID JSON` (`7`), plus `Alt+Click` solo mode
- **Structured & negation search** with full IME, clipboard paste (`Cmd`/`Ctrl+V`), cursor editing, multi-term AND queries, `key:value` / `key=value` (e.g. `url=http://x/y`), double-quoted/escaped values and keys (`reason:"out of stock"`, `"k8s:app":web`, `"order created"`), and `-exclude` syntax; text such as `core::fmt`, `10:30`, or `http://x/y` is searched as written (a `:` followed by `:` or `//`, or after digits only, is not a field filter), and unquoted `key:value` terms such as `localhost:8080` fall back to full-text search on lines without that field key (use `key=value` or quotes for strict field-only matching), plus click-to-filter and `Alt+Click` value copy on structured fields
- **Verbatim raw copy & JSONL export**: copy formatted JSON (`c`), copy verbatim original JSONL line (`C` / `Shift+C`), export filtered raw lines to `.jsonl` (`e`), or copy all filtered raw lines to clipboard (`E` / `Shift+E`)

## Requirements

- **Rust**: `1.100` or newer (`rust-version = "1.100"`, required by `gpui` 0.3 / `gpui-macros` 0.3)
- **macOS**: Xcode Command Line Tools (`xcode-select --install`)
- **Linux (Ubuntu / Debian)**: install the GPUI system libraries before building:

```bash
sudo apt-get update
sudo apt-get install -y \
  libvulkan-dev \
  libxkbcommon-dev \
  libxkbcommon-x11-dev \
  libwayland-dev \
  libxcb1-dev \
  libfontconfig1-dev \
  pkg-config
```

## Installation

### From source via Cargo

```bash
cargo install --git https://github.com/k3-yamada/jsonl-lens
```

### Prebuilt binaries

Prebuilt archives for Linux (`x86_64-unknown-linux-gnu`) and macOS (`aarch64-apple-darwin`) are published on [GitHub Releases](https://github.com/k3-yamada/jsonl-lens/releases) for every `v*` tag.

## Usage

```bash
# Show CLI usage or version (exits without opening a window)
jsonl-lens --help
jsonl-lens --version

# Inspect a local .jsonl / .ndjson file
jsonl-lens /path/to/app.jsonl

# Stream live logs from stdin (opens immediately without waiting for EOF)
tail -f /path/to/app.jsonl | jsonl-lens
cat /path/to/app.jsonl | jsonl-lens -

# Launch with built-in sample logs
jsonl-lens
jsonl-lens --sample
```

If reading from `stdin` fails, the error is shown in the UI rather than falling back to sample logs.

## Memory, Retention & Log Rotation

- **Local file loads** read **all lines** with no line cap so log investigations never silently miss older entries.
- **Streaming `stdin` and live `Follow` mode** enforce a retention cap of **1,000,000 lines** (or `max(loaded_lines, 1,000,000)` when enabling `Follow` on a file that already exceeds 1,000,000 lines) to bound memory during long-running sessions. Whenever older lines are evicted, the header continuously displays `<N> older lines dropped`.
- **Memory usage estimate**: 500,000 lines (~94 MB JSONL) use roughly **404 MB** of memory; scaling linearly, 3,000,000 lines are estimated to use roughly **2.4 GB**.
- **Scrolling while following**: scrolling the list up pauses auto-scroll so incoming lines do not pull the view back to the end; the header shows `Follow: PAUSED` meanwhile; scroll back to the end (or press `Shift+G`) to resume. When the retention cap evicts old lines, the rows on screen stay in place.
- **Large values**: the detail pane draws at most 20,000 characters of a message or formatted payload (2,000 per field value, 500 fields) and marks what was cut; `Copy Raw` / `Copy JSON` always copy the complete line. Formatted JSON keeps the original number spelling, key order, and duplicate keys, and shows `\uXXXX`-escaped text as readable characters.
- **Log rotation (`Follow` mode)**: When file truncation or `rename`-based rotation (inode/device change on Unix) is detected, old lines are cleared and the new file is reloaded from line 1 (shown in the status bar). Note: in-place `copytruncate` rotation where the new file grows past the previous read offset within a single 250ms poll interval is not automatically detected; press `r` to reload manually.

## Keyboard Shortcuts

| Key | Action |
| --- | --- |
| `j` / `k` or `Down` / `Up` | Move selection down / up |
| `g` / `Shift+G` | Jump to first / last row |
| `1` – `6` | Toggle `ERROR` / `WARN` / `INFO` / `DEBUG` / `TRACE` / `OTHER` |
| `7` | Toggle `INVALID JSON` only |
| `Alt+Click` (level pill) | Solo that log level (click again to restore all) |
| `/` | Focus search input (`Esc`/`Enter` to exit, `Cmd/Ctrl+V` paste, `Cmd/Ctrl+A` select all, `Ctrl+U` / `Cmd+Backspace` clear) |
| `0` | Reset all filters |
| `c` / `Shift+C` | Copy formatted JSON / copy verbatim raw JSONL line |
| `e` / `Shift+E` | Export filtered lines to `.jsonl` / copy filtered lines to clipboard |
| `f` | Toggle live `Follow` mode (file tailing / stream auto-scroll) |
| `r` | Reload file |

## Architecture (Clean Architecture)

Dependencies strictly point inward (`presentation` / `infra` → `usecase` → `domain`):

```text
src/
├── domain/        # Pure entities, value objects, query parser, and JSONL parser (no I/O, no GPUI)
├── usecase/       # LogSource / LogExporter outbound ports and UI-independent LogSession state machine
├── infra/         # Adapters: FileLogSource, StreamingStdinSource, StdinLogSource, SampleLogSource, FileLogExporter
├── presentation/  # GPUI view, SearchInputBuffer (IME), RenderOnce components, theme, and keybindings
└── main.rs        # Composition root (CLI parsing, stdin detection, and dependency injection)
```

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

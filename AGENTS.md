# Repository Guidelines

## Git & Pull Request Workflow

- Never commit or push changes directly to `main`.
- Always create a descriptive topic branch from `main` (e.g., `feat/...`, `fix/...`, `refactor/...`, `docs/...`).
- Open a Pull Request targeting `main` and ensure CI (`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --all-targets`) passes before merging.

## Architecture

Maintain Clean Architecture dependency direction (`presentation` / `infra` -> `usecase` -> `domain`):

- `src/domain/`: Pure domain entities, value objects, and parsers. No I/O or GPUI dependencies.
- `src/usecase/`: Outbound port traits (`LogSource`, `LogExporter`), chunked storage/snapshots (`storage.rs` — `ChunkedEntries`, `PreparedEntries`, `filter_snapshot`), and UI-independent application state (`LogSession`).
- `src/infra/`: Concrete adapters (`FileLogSource`, `StreamingStdinSource`, `StdinLogSource`, `SampleLogSource`, `FileLogExporter`).
- `src/presentation/`: GPUI views (`inspector_view/` — actions, input handler, render panes, tests), `display_text.rs`, `SearchInputBuffer` (IME), `RenderOnce` components, theme, and keybindings.
- `src/main.rs`: Composition root for CLI parsing and dependency injection.

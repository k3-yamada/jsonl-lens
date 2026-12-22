# Repository Guidelines

## Git & Pull Request Workflow

- Never commit or push changes directly to `main`.
- Always create a descriptive topic branch from `main` (e.g., `feat/...`, `fix/...`, `refactor/...`, `docs/...`).
- Open a Pull Request targeting `main` and ensure CI (`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --all-targets`) passes before merging.

## Architecture

Maintain Clean Architecture dependency direction (`presentation` / `infra` -> `usecase` -> `domain`):

- `src/domain/`: Pure domain entities, value objects, and parsers. No I/O or GPUI dependencies.
- `src/usecase/`: Outbound port traits (`LogSource`) and UI-independent application state (`LogSession`).
- `src/infra/`: Concrete `LogSource` adapters (`FileLogSource`, `StdinLogSource`, `SampleLogSource`).
- `src/presentation/`: GPUI views, `RenderOnce` components, theme, and keybindings.
- `src/main.rs`: Composition root for dependency injection.

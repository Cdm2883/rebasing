# Rebasing — contributor guide

Lean Git client built on OpenIDEA (Rust + Tauri 2). See README.md for scope.

## Layout

- `crates/ide-*` — backend crates; one domain each. Depend on `ide-core` for shared types.
- `src-tauri/` — Tauri desktop shell (commands, state, windows, menus, events).
- `src/` — React frontend. `src/features/<name>/` — one feature each, registered in `src/features/index.ts`.
- `languages/<id>.toml` — basic language definitions for syntax highlighting only.

## Rules

- IPC coordinates: 0-based lines, UTF-16 columns/offsets (`ide-core::text`).
- Commands return `IdeResult<T>`; declare once on the implementation in `ide-host::ops` with `#[command(trust = …)]` and register in `ops/mod.rs`; desktop-only commands use `#[desktop_command(trust = …)]`.
- Frontend features never import each other; communicate via actions, contributions and services.
- Styling: CSS Modules + tokens (`src/styles/tokens.css`), no hex literals in components; inline SVG icons from `src/ui/icons.tsx`.
- User-visible text goes through `src/platform/locales/text/en.json` and `zh.json`.

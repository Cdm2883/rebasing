# Rebasing

A lean Git client built on OpenIDEA (Rust + Tauri 2), inspired by Rebased.

## Scope

- Git only: log graph, diffs, branches, commit, stash, merge/rebase/cherry-pick, remotes, blame
- Plain file viewing with basic syntax highlighting (no LSP, DAP, debugger, database, HTTP client, notebooks, agents, MCP, plugins)
- GitHub integration via the `gh` CLI
- Desktop app shell for macOS, Windows and Linux

## Development

```bash
pnpm install
pnpm tauri dev
```

No test, smoke, eval or performance suites are kept in this fork.

# CLAUDE.md — strate

Design: the v2 company spec (`docs/apps/strate/specs/2026-10-30-strate-v2-company.md`, private docs repo; it supersedes parts of the v1 design). Stack and rationale: ADR-0001 (`docs/apps/strate/specs/2026-10-08-adr-0001-stack.md`). Apps-domain rules in `~/code/apps/CLAUDE.md` apply.

## Gates

`bun run typecheck`, `bun run lint`, `bun run test` (100% coverage), `bun run build`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `bun run tauri build --debug --no-bundle`. Run `bun run build` before cargo (`generate_context!` needs `dist/`).

Every `strate-core` wave is also checked against the real `~/.claude` with a probe: a throwaway crate in the session scratchpad with a path dependency on the worktree's `strate-core`. It prints counts only and is never committed. Fixtures encode assumptions, and the probe has confirmed or corrected the design in every wave.

## Rules

- Package manager and runtime is Bun (1.4.2, pinned in `packageManager`). Never npm, yarn or pnpm. `bunfig.toml` sets `[run] bun = true`, so every script and bin runs on the Bun runtime; no Node needed.
- TypeScript is pinned `~6.0.3` because typescript-eslint's peer range is `<6.1.0`. Don't bump it until typescript-eslint widens.
- Only the dark theme exists (`class="dark"` on `index.html`).
- Strate only reads. No feature edits Claude Code settings, hooks, skills or agents, or responds to, stops or launches an agent (Epic I, #105). The gear, Harness and Terminal panels were cut in #106; don't bring them back.

## Traps

- This repo is PUBLIC. Transcript fixtures are scrubbed or synthetic, never raw `~/.claude` content. `crates/strate-core/tests/fixtures/` is synthetic: real field names, placeholder values only (lorem text, `/work/...` cwds), and no real paths, prompts, emails or keys. Change it by editing `generate.sh` and re-running it, not by pasting real transcripts.
- The agent registry is `claude agents --json`, never `sessions/<pid>.json`.
- The ingest engine lives in `strate-core` (`engine`), which outside hosts such as edge-deck take as a git dependency, so it never depends on Tauri. Host API: `Config::new(root, db)`, then set `registry`, `poll.every` and the other public fields (optionally `cloud`, a `cloud::Options`, and `history_since`, which bounds the sessions read, all by default); `Engine::start(config, on_change)` / `stop()` (`start` returns before an upgrade's re-read, model rebuild and rollups, which the engine thread does while `Indexing`; `Store::open` finishes them first); `Progress::health()` for what can't be read or written right now; live reads on a `Store::open_reader` connection through `store::views::{tabs, live_graph, needs_you, spend_today}` (`live_graph_with_done` keeps finished workers; `search` finds past agents). `src-tauri` keeps only the host: env settings, `resolve_db`, commands and the `store-changed` emit.
- Layout is the user's call: canvas centre, console right (opens on node select), Audit the only full-screen view. Don't assume otherwise; ask.
- UI comes from `@crawfordyoung/ui`; new pieces land in the library first.
- happy-dom has no layout, so the real resizable group never reports a layout or applies `resize`/`collapse`. App tests swap in `tests/resizable-mock.tsx`, and graph tests swap in `tests/xyflow-mock.tsx` for React Flow (which never measures nodes) plus in-process `elk.bundled.js` for `./elk`; check real panel and graph behaviour in `bun run tauri dev`.
- Dev server port 1420 is strict (`vite.config.ts` and Tauri `devUrl`); don't let it fall back.

# CLAUDE.md

Tyrian is the raster editor of Hadal. Read `CLAUDE.md` in `AbyssinianSystems/hadal` first: its hard rules (Rust, ports, typed commands, recipes, tokens, licence, REUSE) apply here too.

## What goes where

- This repo will hold one library crate, `abyss-hadal-tyrian`, and its tests. It never ships a binary: hadal links it into the suite (hadal ADR-003).
- Engine ports and adapters live in hadal, also the ones only Tyrian uses (hadal ADR-001).
- hadal crates are pinned by git `rev`, with the URL spelled exactly `https://github.com/AbyssinianSystems/hadal`.
- `spikes/` is throwaway code with its own workspace. Its results are in `docs/`.
- Decisions go in `adr/ADR-XXX-short-title.md`, same rules as hadal's `adr/README.md`. A decision about a port or an adapter goes in hadal.

## Working here

- Branch and open a pull request against `main`. Conventional commits and branch names.
- Before pushing: `reuse lint`, and `cargo fmt --check`, `cargo clippy` and the tests for what you changed.
- GPL-3.0-or-later for code, CC-BY-SA-4.0 for docs. No GPL-3.0-only part ships, C and C++ engines included (hadal ADR-042).

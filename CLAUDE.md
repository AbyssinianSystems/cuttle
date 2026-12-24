# CLAUDE.md

Tyrian is the raster editor of Hadal. Read `CLAUDE.md` in `AbyssinianSystems/hadal` first: its hard rules (Rust, ports, typed commands, recipes, tokens, licence, REUSE) apply here too.

## What goes where

- This repo will hold one library crate, `abyss-hadal-tyrian`, and its tests. It never ships a binary: hadal links it into the suite (hadal ADR-003).
- Engine ports and adapters live in hadal, also the ones only Tyrian uses (hadal ADR-001).
- hadal crates are pinned by git `rev`, with the URL spelled exactly `https://github.com/AbyssinianSystems/hadal`.
- `spikes/` is throwaway code with its own workspace. Its results are in `docs/`.
- Decisions go in `adr/ADR-XXX-short-title.md`, same rules as hadal's `adr/README.md`. A decision about a port or an adapter goes in hadal.

## Working here

Tyrian follows the shared project playbook. It ships no releases, so it has no release branch, release app or release workflow (playbook rule P9). Pull requests go to `main` and squash.

- Branch from `main` and open the pull request against it. Use a new branch for every work pull request, and don't reuse a name after its pull request merges. If your session was assigned one branch, create another `claude/` branch for the next pull request.
- The pull request title is a conventional commit and the branch a conventional branch (`feature/`, `bugfix/`, `hotfix/`, `chore/`, or an agent prefix such as `claude/`). `scripts/check-conventions` checks both in CI. Pull requests are squash merged: the title becomes the commit, so write it for users and mark a breaking change with `!`.
- Before pushing: `reuse lint`, and `cargo fmt --check`, `cargo clippy` and the tests for what you changed. CI runs the full suite, so don't repeat it locally.
- Turn on auto-merge when the pull request opens. From a cloud session: `gh api -X PUT repos/AbyssinianSystems/tyrian/pulls/N/ccr/auto_merge -f merge_method=squash`. Leave it off on a draft. The thread that owns a pull request marks it ready and switches its auto-merge.
- A pull request that adds or supersedes an ADR opens as a draft and waits for Rihoj, unless Rihoj already made that choice in chat or on a card.
- Never force-push. A work branch does not have to be up to date. To resolve a conflict, merge `main` into it.
- After the merge, check CI on `main` for your commit. If it is red, fix or revert it and tell the coordinator. Do not stack pull requests.
- Put "Part of #N" in the pull request text. Questions and read-only checks need no issue.
- Repo settings, rulesets, tags and anything that publishes need Rihoj's word. Report a problem with this process to the GitHub strategy project; keep the current rule until Rihoj approves a fix.
- GPL-3.0-or-later for code, CC-BY-SA-4.0 for docs. No GPL-3.0-only part ships, C and C++ engines included (hadal ADR-042).

# Task 2: implement the approved part of the OK Player UI/UX plan

**Only after the owner has approved items of the audit plan.** If the section "What is approved" below still contains `<…>` placeholders, stop: nothing is approved yet.

## What is approved

The audit is `docs/ui-audit/2026-12-ui-ux-audit.md` on branch `<AUDIT_BRANCH>` at commit `<AUDIT_SHA>`; read it from there. The owner approved exactly these plan items, with these finding IDs and these files (nothing else):

<APPROVED ITEMS: for each item, its name, finding IDs, the list of files it may change (including tests), and "behaviour change approved: yes/no">

Owner answers to the audit's open questions:

<ANSWERS>

## Branches and pull requests

- Base: branch **`codex/ui-ux-base`** (it carries this task folder).
- **Do not branch from the audit branch.** Each independent item gets its own branch from `codex/ui-ux-base` and a pull request against `codex/ui-ux-base`. An item that truly depends on another branches from that item's branch and targets that item's branch; say so in its body.
- Before opening each PR, check its full diff against its actual base: only that item's files may appear.

## Rules

- Re-read `docs/codex-tasks/ui-ux-audit/BRIEF.md`: brand (section 2), fixed interaction decisions (section 3), the **do-not-modify lists (section 6)**, the Linux capture recipe (section 7) and repository rules (section 8). Section 6 wins over the plan: if an item turns out to need a protected file, or a reproducible regression test is impossible, skip the whole item and say why.
- **Look and polish, not new behaviour.** Do not change what a control does, what the core decides, or what a setting means, unless the item says "behaviour change approved: yes". No new portable logic in a shell; `rust/crates/okp-core` and `okp-session` are out of scope.
- **Do not slow the app.** Nothing new on startup or before the first video frame; no new synchronous I/O on the main thread; no new dependency without a line in the PR explaining why.
- Keep macOS and Linux consistent: when you change one platform's surface, check the other's equivalent and either change it in a sibling PR (if approved) or note the gap.
- **Tests** (repo `AGENTS.md`, Definition of done): for a bug fix, a regression test that fails without the fix, with the fail → pass shown in the body. For visual changes, update existing GTK stylesheet pins in `css.rs` where needed and keep them as value assertions; new checks assert runtime results or geometry (`OKP_DEBUG_INTERACTIONS`), never source text. For any Rust change run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` in `rust/`. For every PR run both gate scripts as in `BRIEF.md` section 8.
- Swift cannot build here: keep Swift changes small and mechanical, mirror existing patterns, and rely on the PR's GitHub macOS check. Its snapshot artifact shows only six fixed scenes; for any other macOS surface write "visual verification pending on macOS".
- **Before/after**: rerun `docs/codex-tasks/ui-ux-audit/capture.sh` (take the audit branch's version if it was extended) and commit at most 6 affected Linux images per PR (≤ 2 MB total) under `docs/visuals/ui-audit-2026-12/after/<item-slug>/`, named like the matching `before/` files.

## Each pull request

Title in plain English (no `WIP`/`Draft`). Body per `.github/pull_request_template.md`: finding IDs, what changed for the user, before/after images, tests run with results, **what was not done and why**, open questions for the owner. Use an `Operator acceptance` block only if a hand check on a real Mac is genuinely required before merge. No mention of AI tools, no hostnames, machine paths or secrets. Do not merge.

At the end, list every PR with its finding IDs, base branch, CI state as far as you can see it, and anything left undone.

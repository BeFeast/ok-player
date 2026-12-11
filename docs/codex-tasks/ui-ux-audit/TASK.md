# Task: UI/UX audit and plan for OK Player (macOS and Linux)

You are auditing the UI/UX of OK Player, an open-source native media player (macOS in Swift/AppKit, Linux in Rust/GTK4, both over libmpv and a shared Rust core). Its owner wants it to become more modern, elegant and useful, staying inside its current brand. This task is the **audit and plan only**: no product code changes. A second task (`TASK-2-after-approval.md`, next to this file) implements the plan **only after the owner approves it**; do not start it.

Everything you need is in this folder, `docs/codex-tasks/ui-ux-audit/`:

| File | What it is |
|---|---|
| `BRIEF.md` | Brand decisions, the owner's complaints, the files other developers are editing this week (do not modify them), how to run the Linux app headless. Read it fully before step 1. It overrides older docs in the repo where they disagree (for example the teal accent and the Windows-only typography in `docs/`). |
| `screens/*.jpg` | Current screenshots of the app on macOS and Linux. `BRIEF.md` section 5 says what to notice in each. |
| `setup.sh` | Installs packages and Rust, fetches crates, builds the Linux shell. |
| `capture.sh` | Captures Linux windows headless. `bash capture.sh --list` prints the scenes. |

Also read the repository's `AGENTS.md` (Definition of done, public-repo hygiene), `docs/OK-Player-PRD.md` (product spec; its visual rules are Windows-phrased), `brand/`, `macos/Sources/OKPlayerShell/` and `rust/crates/okp-linux-gtk/src/`.

## Step 0. Environment

Work from branch `codex/ui-ux-base` (this file is on it). If `cargo` or `pkg-config gtk4` is missing, run `bash docs/codex-tasks/ui-ux-audit/setup.sh`. If it cannot reach the network, do not try workarounds: write the audit from code and the supplied screenshots, and say in the PR that the environment needs that one line as its setup script.

## Step 1. Current-state screenshots (Linux)

Run `bash docs/codex-tasks/ui-ux-audit/capture.sh /tmp/ui-before` (all scenes, light and dark). If a scene fails, record the error and go on; do not spend more than a quarter of the task on capture problems. You may add scenes to `capture.sh` (for example via the startup hooks listed in `BRIEF.md` section 7).

Commit a **curated set of at most 20 images, 4 MB in total**, optimised, under `docs/visuals/ui-audit-2026-12/before/linux/` with the scene names (`settings-appearance-dark.png`). List the remaining captures in the audit by name without committing them. macOS cannot run in this container: use `screens/` and the code.

## Step 2. The audit: `docs/ui-audit/2026-12-ui-ux-audit.md`

A design review (not a QA record), screen by screen, macOS first, covering at least: Welcome / Continue watching, player window and title overlay, OSC and seek bar (chapter ticks, seek preview), Chapters / Up Next panel, subtitle and audio switchers, loading / buffering / error / toast states, Open URL, History, Settings (each page) and About, Media Information, Updates, compact and audio/karaoke views, menus and the command popover.

For each finding, one table row or short block:
- **ID** (`MAC-WEL-01`, `LNX-SET-04`, `X-OSC-02` for cross-platform),
- **What is wrong**, pointing to a screenshot and/or `file:line`,
- **Why it matters**: which pillar, which user task, which complaint from `BRIEF.md` section 4,
- **Proposal**: concrete sizes, roles from `brand/palette.json`, copy text, behaviour,
- **Priority** P1 (hurts daily use or the brand), P2 (clear improvement), P3 (polish),
- **Effort** S (< 1 h), M (half day), L (day or more),
- **Touches**: files, flagged **BLOCKED** when a file is on the do-not-modify lists in `BRIEF.md` section 6 (those findings become recommendations for that file's owner),
- **Changes behaviour?** yes/no. Any "yes" needs the owner's approval before implementation.

Usefulness counts as much as looks: clarity of loading and error states and their copy, readability and contrast (WCAG AA for text), keyboard reachability and focus order, hit targets (at least 28 pt on macOS and 32 px on Linux; say where they are smaller), narrow windows down to the minimum size, light and dark parity, Reduce Motion and high contrast, VoiceOver / accessible names, and macOS↔Linux consistency where Linux is the reference.

Also include:
- **Design tokens**: today only colour is a token (`brand/palette.json` stays the source of colour roles). Propose, separately for macOS and Linux, a type scale, spacing scale, radius set, motion durations and a hit-target minimum, and where they would live. Show the scattered values they would replace, with counts.
- **Brand consistency**: where the old teal identity still leaks (`BRIEF.md` section 2) and what to do. Linux fonts and icons are already handled by #1138.
- **Video details (#1128)**: a design proposal only (where it lives; title, channel, description, clickable source link, date, duration), with an ASCII wireframe or a precise description. Do not implement it.
- **Implementation plan**: findings grouped into small independent pull requests (1–3 related findings each, one platform or one shared token change, ideally under ~400 changed lines), in priority order, each with its finding IDs, the **exact list of files it will change, including tests**, test approach and how its "after" screenshots are produced. Mark the ones that need owner approval (behaviour changes) or are blocked by other people's work.
- **Open questions for the owner**, each with options and your recommendation.

## Step 3. One pull request

- Branch from `codex/ui-ux-base`; pull request **base `codex/ui-ux-base`**.
- Contents: the audit, the curated `before/` images, and your changes to `capture.sh` if any. Nothing else.
- Title in plain English without `WIP`/`Draft`, e.g. "UI/UX audit and plan for macOS and Linux". Body following `.github/pull_request_template.md`: what it adds, how the images were produced, what could not be captured and why, the open questions. Run both gate scripts as described in `BRIEF.md` section 8 first. Do not mention AI tools anywhere.

## Hard limits

- Change files only under `docs/ui-audit/`, `docs/visuals/ui-audit-2026-12/` and `docs/codex-tasks/ui-ux-audit/capture.sh`.
- No hostnames, machine paths, personal data or secrets in anything you commit.
- Do not open issues and do not merge.

End your summary with: the number of findings by priority and platform, the planned PRs in order, what you could not capture, and the open questions.

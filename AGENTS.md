# AGENTS.md — BeFeast/ok-player

Code facts for agents. Process, roles, release cadence and hosts live in the private vault area `Dev/Areas/ok-player/AGENTS.md`; it wins on process. Product requirements: `docs/OK-Player-PRD.md`. Development happens on Forgejo; GitHub is a mirror that still hosts the Windows update feed and some build workflows.

## Purpose and layout

A native media player over libmpv on three platforms, sharing one Rust core. Shells are logic-free projections of the core: new portable logic goes into `okp-core` first.

```
rust/crates/okp-core       shared core: parsing, state machines, playlist, persistence, subtitle sync
rust/crates/okp-ffi        C ABI the Windows shell uses
rust/crates/okp-linux-gtk  Linux shell (GTK4, gtk-rs/Relm4)
rust/crates/okp-mpv, okp-session, okp-test-fixtures
rust/crates/okp-remote-check   test phone and test player for the phone remote, in no package
src/OkPlayer.*             Windows shell (C#, WinUI 3, Mica), OkPlayer.sln
macos/                     macOS shell (Swift package)
tvos/, android/            Apple TV and Android TV apps over okp-ffi
browser-extension/, native/  browser bridge and native host
scripts/, scripts/tests/   CI gates and their tests
.forgejo/workflows/        rust.yml, macos-pr-check.yml, macos-player-preview.yml, github-intake.yml
.github/workflows/         release, packaging and Windows workflows (run on GitHub)
```

## Commands

Durations are from Forgejo CI (2026-11-09); local runs not measured.

| What | Command | Where | Time |
|---|---|---|---|
| Rust format, lint, test | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` in `rust/` | a build host or CI job «Rust workspace (Linux)» (needs GTK4, libadwaita, libmpv dev packages); the job leaves out the test binaries `real_mpv_local_handoff` and `real_mpv_web` | whole job: 876–908 s (2026-12-21, two green runs) |
| Display smokes, packaging and updater policy tests, `real_mpv_local_handoff`, `real_mpv_web` | `./scripts/smoke-linux-*.sh`, `./scripts/tests/*.Tests.sh`, `cargo test --workspace --test real_mpv_local_handoff` (and `--test real_mpv_web`) in `rust/` | a build host or CI: the display smokes are the job «Linux smokes», the rest is «Linux packaging and playback» | as one job 35–38 min on a quiet machine and 50–67 min on a busy one (2026-12-29 and 30); not measured since the split |
| Linux shell build | `cargo build --manifest-path rust/Cargo.toml -p okp-linux-gtk` | same | (in the job above) |
| Gate scripts | `python3 scripts/check-unfinished-work.py --root .`, `python3 scripts/check-source-grep-tests.py --root .`, `python3 scripts/check-iphone-type-names.py` | anywhere with Python 3 | not measured |
| Browser bridge tests | `node --test browser-extension/tests/bridge.test.mjs`, `python3 -m unittest discover -s browser-extension/tests -p 'test_*.py'` | anywhere | not measured |
| macOS app | job «Apple Silicon app (GitHub-hosted)» in `macos-pr-check.yml` | CI only | 126 and 135 min with no helper Mac (2026-12-24, before the unit tests became parts); not measured since |
| Android TV app | `android/build.sh debug`, then `android/verify-remote.py` (`android/README.md`) | a build host with an Android SDK and NDK; no CI job yet | not measured |
| Windows | `.github/workflows/ci.yml` on `windows-latest` | GitHub only; WinUI does not build on Linux | not measured |

## Merge gate

**Paused since 2027-01-01.** The project is a pilot: no check runs on a push or a pull request, and none is required. The order is: what the owner asked for, the change, a build, an install on the device with the earlier version kept for the way back, a try of exactly that scenario there. At most one short test of your own change; no full suites. The rest of this section and the test rules below describe the gate for the day it is switched on again; public-repo hygiene and the commit attribution rule stay in force.

Branch protection on `main` requires «Rust workspace (Linux)» (`.forgejo/workflows/rust.yml`); it also runs the unfinished-work and source-grep gates on the PR title and body, so a body needs real text and no open acceptance block. «Apple Silicon app (GitHub-hosted)» must be green when the change touches the macOS build. Releases are separate from merges and never made by workers. Install/update, packaging, signing and anything that can lose user settings get one async review by another model family.

The required job is only repository gates, rustfmt, Clippy and the workspace tests. Everything slower is in two jobs of the same workflow that run side by side, «Linux smokes» for the virtual display and «Linux packaging and playback» for the rest: they run on every push to `main`, and on a pull request only when the change touches the paths listed in the step «Does the change touch what the smokes cover?». They do not block a merge, so a red run on `main` needs an owner. New display, packaging or long playback checks go there, not into the required job. One commit is built once: a title or body edit reads the text and reuses the finished build of the same head. While that build is still queued or running, the edit run fails within a minute with «Not a test failure: another run is still building»; do not re-run it, the building run reads the text again in its last step and posts the result that counts. An edit builds only when the head has no build, or its build failed or was cancelled. Only same-repository pull requests use `RUST_CHECK_RUNNER` when set. They send Clippy and tests to the build queue when the key is present. A configured light runner requires the queue, and queue unavailability or timeout fails the job without a local build. A red queue run says which it was: `FAILED` with the failed tests at the end of the log, or `INFRASTRUCTURE, not a test failure`, after which the job is run again and no code is changed. A new system package goes into both `scripts/ci-linux-deps.sh` and `scripts/ci-rust-requirements.sh`. A push to `main` with exactly the tree of the pull request it merged reuses that pull request's green check instead of building again; keep the branch up to date before merging, or `main` pays for a full run.

## Definition of done

A pull request is done only when every line below is true of it. Anything less
is unfinished work, and unfinished work does not merge - no matter who or what
is doing the merging.

- **A regression test fails without the production change.** For a fix, revert
  the production change, watch the new test fail, restore it, watch it pass, and
  say so in the pull request body. A green suite is not evidence: it is equally
  green when the change does nothing.
- **Tests assert behaviour, not source text.** A test that loads a source file
  with `include_str!` and asserts that it `contains` a snippet passes against a
  completely broken implementation. CI rejects new ones. The allowlist of the
  ones that already exist, `.github/source-grep-test-allowlist.txt`, may only
  shrink, and a line goes only when its test has stopped reading source text
  altogether - not when it merely acquired one behavioural assertion.
  Read the header of that file before you rely on the check: it lists what the
  detector does not see. In particular, **one assertion that calls an
  unknown name clears a whole test**. Calls into the standard library on
  literals no longer count (`assert_eq!(Some(1).unwrap(), 1);`, `1.max(2)`,
  `std::env::current_dir()`), but `assert!(made_up_name())` still does: the
  check cannot tell a workspace function from an undefined one. That is why
  this rule is a floor, not a verdict: a green check is not evidence that your
  test asserts anything, and adding a junk assertion to get past it is
  laundering, not a fix.
- **Nothing in the pull request declares it unfinished.** A `WIP` or `Draft`
  title prefix, the maestro WIP marker comment in the body, or an unresolved
  item under an acceptance heading (`Operator acceptance`, `Acceptance
  criteria`, `Live acceptance hold`, `Before merge`) blocks the merge until it
  is resolved. An unticked box counts wherever it sits in the section: putting a
  bold label or a rule above it does not close the block.
  Resolving means doing the work: never remove a marker or tick a box to turn a
  check green, and never delete an acceptance block that still applies.
- **An acceptance block contains checkboxes and nothing else.** A plain bullet
  or a sentence cannot record that anyone performed it, which is exactly how the
  historical acceptance holds reached `main` unperformed. Inside an acceptance
  section CI rejects every line that is not a checkbox or a nested heading -
  prose, plain bullets, `---`, bold labels, HTML tags - whether or not other
  boxes in the section are already ticked. Put context above the block.
  A section opened by a markdown heading runs to the next heading of its own
  level or above; one opened by a bold or bare label runs to the next **bold**
  label or heading. Neither ends at a rule, an HTML tag, or a bare label ending
  in a colon - a bare label is indistinguishable from a short prose hold that
  ends in one, and treating it as a terminator hides the bullets under it.
  Prefer a `##` heading to open the block: it is the only opener whose bounds
  are unambiguous. So anything appended below a
  trailing acceptance section (a review bot's summary, for instance) is read as
  part of it and will block the merge until it is moved above the block or given
  a heading of its own.
  An acceptance heading may be `## ATX`, a bold label, a bare label ending in a
  colon, or a setext heading (the phrase underlined with `---` or `===`).
  What CI cannot see: a hold written *outside* an acceptance heading, an
  acceptance heading phrased outside the recognised set, a hold wrapped in a
  balanced code fence or an HTML comment (both are blanked before any rule runs,
  so that a body may quote these rules), and a box that was ticked without the
  work being done. Nor does it read the body for meaning: only a body that is
  empty once HTML comments are removed is rejected, so the template with every
  placeholder comment left untouched passes. It over-blocks in one known shape: a results section such as
  `## Acceptance test results` is read as a hold, because the phrase match is
  deliberately loose. Rename the heading or move the prose above the block.
- **An operator acceptance block is honoured by the operator, not by a worker.**
  If an issue or a pull request says a packaged build must be verified by hand
  before merge, that verification happens before merge.
- **A merge closes no issue.** Write `Refs #N` in the pull request and in commit messages, never
  `Closes`, `Fixes` or `Resolves #N`: CI refuses them. An issue stays open until the one who needs
  the fix has tried it in a build, and is closed by hand then.
- **No unfinished-code markers reach `main`.** `todo!()`, `unimplemented!()`,
  and bare `TODO` / `FIXME` comments fail CI, in shipped source and in shipped
  configuration (workflows, manifests). A marker that names a tracking issue -
  `TODO(#1234)` - is accepted, because the work is then tracked rather than
  lost.
- **The body states what the change does, how it was verified, and what it
  deliberately does not do.**

`scripts/check-unfinished-work.py` and `scripts/check-source-grep-tests.py`
enforce the mechanical parts of this, from the required `Rust workspace (Linux)`
job and from the `Merge gate` workflow. They are a floor, not the bar: passing
them does not make an unfinished change finished.

## QA and acceptance records

- A QA-only, acceptance-only, or traceability issue must add a real reviewable
  record at `docs/qa-records/YYYY-MM-DD-issue-NNN.md`.
- Do not open an empty pull request or use an empty commit as the issue's only
  durable result. If the issue forbids source changes, the QA record is the
  required repository change.
- Follow `docs/qa-records/README.md`. Record the result matrix, sanitized
  environment, exact source and candidate SHAs, artifact SHA-256 checksums,
  and links to complete logs.
- Keep large logs, screenshots, packages, and other generated artifacts out of
  the repository. Link to durable storage and bind each artifact by checksum.
- Never put machine paths, hostnames, credentials, or private infrastructure
  details in a QA record.

## Public-repo hygiene

The repo is public (GPL-3.0-or-later). Never commit hostnames, machine paths, local user paths, internal infrastructure references or secrets; reference services abstractly. Extend `THIRD-PARTY-NOTICES.md` when an artifact starts bundling GPL libraries.

No AI signature in a commit message: no `Co-authored-by` with Claude, Anthropic, Codex, OpenAI or Gemini, and no «Generated with …». This wins over what an agent's own tooling asks for. The required check refuses a pull request with such a commit (`scripts/check-commit-attribution.py`); the way out is a new branch with corrected messages, not a force push. A human co-author is welcome.

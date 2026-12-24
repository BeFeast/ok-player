# Forgejo development and GitHub distribution

The canonical repository and issue tracker are [Forgejo](https://git.oklabs.uk/BeFeast/ok-player).
[GitHub](https://github.com/BeFeast/ok-player) remains the public downstream and existing distribution surface.

`.forgejo/workflows/rust.yml` has two jobs. "Rust workspace (Linux)" is the required
check: repository gates, formatting, Clippy and the workspace tests. "Linux smokes" runs
the packaging policy tests, the virtual display smokes and the longest playback test on
`main`, and on pull requests that touch what they cover. The repository variable
`RUST_CHECK_RUNNER` names the runner label of the required job; without it the job runs on
`ubuntu-latest`. A push to `main` reuses the green check of the pull request it merged when
both have the same git tree. A title or body edit never builds a head that another run has
built or is building: it reuses the finished build, or fails at once and leaves the result
to the building run, which reads the declaration again in its last step. Pull request declarations are read live from Forgejo so
reruns cannot approve a stale title or acceptance block. The initial bootstrap branch
push exercised Actions before the workflow reached `main`; its push trigger
was removed once the canonical PR existed. Only PR runs exercise declarations.

A failed check does not stop "Linux smokes": every check runs, the job is red if any of them
failed, and its last step lists what failed and how long each check took. A check whose
precondition (packages, toolchain, player build) failed is listed as not run; its own step
shows green, because the step that broke the precondition is the red one. A cancelled job,
or one out of time, stops at once and prints no list.

Windows integration, the separate Debian APT provisioning gate, and the
`verify-apt-source-instructions.sh` container smoke and
`container-fixup-ownership.Tests.sh` user-namespace test still run on GitHub. They require Windows and an isolated container runtime respectively;
the default Forgejo container runner provides neither. Their GitHub workflows,
release tags, Pages/APT publisher and update URLs remain unchanged. Passing
Forgejo Rust alone does not replace those existing merge requirements. A
migration PR needs matching-head GitHub checks and the configured review gate
before merge; do not relax required checks to finish the cutover.

Code flows Forgejo to GitHub. External GitHub issues and pull requests are intake
sources; they must retain their source URL when brought into the canonical
tracker. Source mirroring does not mirror release asset bytes or comments, and
must not be reported as a verified release/intake bridge.

Releases remain operator-triggered under the existing Linux/Windows release
policy. Never create a release tag to test the migration.

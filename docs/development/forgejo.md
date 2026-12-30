# Forgejo development and GitHub distribution

The canonical repository and issue tracker are [Forgejo](https://git.oklabs.uk/BeFeast/ok-player).
[GitHub](https://github.com/BeFeast/ok-player) remains the public downstream and existing distribution surface.

`.forgejo/workflows/rust.yml` has three jobs. "Rust workspace (Linux)" is the required
check: repository gates, formatting, Clippy and the workspace tests. "Linux smokes" runs
the virtual display smokes, and "Linux packaging and playback" the policy tests of scripts
and packages, the signed updater and the longest playback test. Both run side by side on
`main`, and on pull requests that touch what they cover. The repository variable
`RUST_CHECK_RUNNER` names the runner label of the required job for same-repository pull
requests (40-minute job timeout, with a 32-minute build-queue client deadline so the client
withdraws tasks and reports `INFRASTRUCTURE` before the runner cuts the job off); without it,
and for pushes to `main` or pull requests from forks, the job runs on `ubuntu-latest` with
a 90-minute timeout. The job always stays in its
container, but Clippy and the tests of a same-repository pull request go to the build queue,
which runs them side by side. That needs four repository secrets: `OKP_QUEUE_KEY`,
`OKP_QUEUE_KNOWN_HOSTS`, `OKP_QUEUE_HOST` and `OKP_QUEUE_USER`. Only the step "Build queue
client" gets them. The key can fetch the client and submit a task of this project to a
machine that is deleted afterwards; the queue enforces that, not the workflow, because a pull
request can change its workflow file. Forks get no secrets and pushes to `main` write the
Cargo cache, so both stay in the container. When the build queue is enabled or
`RUST_CHECK_RUNNER` is set, queue unavailability or a five-minute wait without a machine
fails closed with exit 75 (`INFRASTRUCTURE, not a test failure`) instead of falling back to
a local container build. Removing both `RUST_CHECK_RUNNER` and `OKP_QUEUE_KEY` is the rollback.
The tasks are sent before the job's own short checks and
awaited after them. The queue's machine installs what `scripts/ci-rust-requirements.sh workspace` lists. A task
that finds itself on another machine installs nothing, stops and names what is missing. This
log is public, so the queue's own lines are cut down to numbers. A push to `main` reuses the green check of the pull request it merged when
both have the same git tree. A title or body edit never builds a head that another run has
built or is building: it reuses the finished build, or fails at once and leaves the result
to the building run, which reads the declaration again in its last step. Pull request declarations are read live from Forgejo so
reruns cannot approve a stale title or acceptance block. The initial bootstrap branch
push exercised Actions before the workflow reached `main`; its push trigger
was removed once the canonical PR existed. Only PR runs exercise declarations.

A failed check does not stop either smoke job: every check runs, the job is red if any of them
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

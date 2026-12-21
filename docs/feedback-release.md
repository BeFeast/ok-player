# Check a release before updating My Feedback

Run `python3 -B scripts/feedback-release.py < reviewed.json` from a trusted, full OK Player checkout with a current `origin/main`, Git, GPG and gpgv. The checker uses the public update feed and the repository's release key. It downloads the package to verify it. It never installs it or contacts a tracker or feedback service.

Supply a single JSON object with these three records. The example uses synthetic revisions.

```json
{
  "report": {
    "app": "ok-player", "issue_number": 87, "os": "macOS", "arch": "aarch64",
    "channel": "beta", "build": "10.9",
    "source": "1111111111111111111111111111111111111111"
  },
  "fix": {
    "issue_number": 87, "revision": 1,
    "source": "2222222222222222222222222222222222222222",
    "release": "3333333333333333333333333333333333333333"
  },
  "status": {"issue_number": 87, "revision": 1, "state": "in-progress"}
}
```

- Use the original report's target and full source revision. Never supply report text, a private ticket, an installation ID or a report ID. Supported targets are macOS arm64 Beta and managed x86_64 Linux AppImages with explicit `beta` or `stable` channel and build `0.11.0-beta.0.N`. For the latter use `os=linux` and `arch=x86_64`. Legacy Linux labels and short source revisions lack enough information. Leave those reports unchanged.
- The release owner must establish that the fix addresses this issue and remains present in the exact approved release. Record the first-parent fix commit, the approved release source and the revision at owner pickup. Git ancestry alone cannot identify a fix or detect a later revert. Never build this association from issue text or pass arbitrary input from a pull request.
- Obtain fresh status for the same issue using the authenticated OK Player progress endpoint. A returned issue needs a new pickup and a newly reviewed fix. Never advance the stored revision on a stale mapping to make it pass.

Success prints one JSON object containing release evidence and a proposed `request` for the authenticated operator. Only its `request` field belongs in a progress mutation. Keep the evidence with the release record. A changed channel, missing file, invalid signature or stale revision must stop publication. Discard stale output and recheck if the channel moved. A server conflict requires fresh status and a new review of the association.

The result establishes availability on the checked feed at verification time. Installation and tester confirmation are separate events.

## Publish a verified milestone

After the owner has picked up the report and approved the mapping, the authenticated release operator can run the separate publisher from a trusted checkout. Only use it when the feedback service supports admin status with the original report. There is no automatic trigger on merge, tag or CI completion.

Supply the reviewed mapping on standard input. The platform must be `macos-arm64` or `linux-appimage`. The channel must match the intended publication and the original report. For example, a synthetic macOS mapping looks like this.

```json
{
  "platform": "macos-arm64",
  "channel": "beta",
  "fix": {
    "issue_number": 87, "revision": 1,
    "source": "2222222222222222222222222222222222222222",
    "release": "3333333333333333333333333333333333333333"
  }
}
```

The trusted runner supplies the raw feedback admin credential on file descriptor 3. Keep credentials out of arguments, job JSON, environment variables and logs. Never give the credential to PR jobs. The publisher closes the descriptor before running Git or GPG.

```sh
python3 -IB scripts/publish-feedback-release.py --apply < reviewed-fix.json
```

The publisher obtains the current status directly from the service. It requires an in-progress report with the exact issue and pickup revision, extracts its original build and performs the signed feed checks above. Only then can it send one `available` request. It checks the stored target, issue, revision, version and state again before printing evidence with `available_revision`. A lost response triggers a read, never a second mutation.

On failure inspect current status first. A write may have succeeded even if the response or readback failed. An already available, returned or verified report will not be advanced by replaying the mapping. Check the release and obtain a new reviewed mapping for a new attempt. The publisher cannot close issues, answer on a tester's behalf or install updates.

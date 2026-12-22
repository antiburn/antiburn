# Measure Desktop with synthetic sessions

Use a clean checkout for each build. Record `git rev-parse HEAD`, `rustc -Vv`,
the OS version, the power settings and the fixture size. Use the same machine
and close other builds before you collect timings.

## Prepare the builds

Install the locked dependencies and build the web assets in each checkout.
Run these commands from the repository root with Mise active.

For a baseline that predates `synthetic_desktop_scan`, create a separate
checkout. Set `harness` to the commit that adds the benchmarks before any
scanner changes. Apply only the test modules, counters and report scripts:

```bash
baseline=25408620d
harness=test/desktop-performance
git worktree add --detach ../scan-baseline "$baseline"
git diff "$baseline" "$harness" -- \
  apps/desktop/src-tauri/src/{lib.rs,benchmark_usage.rs,scan/tests_owner.rs} \
  apps/desktop/src-tauri/src/scan/tests/scan_benchmark_integration_tests.rs \
  scripts/desktop-scan-report{,.test}.mjs | git -C ../scan-baseline apply
git -C ../scan-baseline diff
```

Check that the tracked Rust changes only register test modules. Leave the
scanner unchanged. Run the build and scan commands in each checkout with
separate Cargo target directories.

```bash
pnpm install --frozen-lockfile
pnpm --dir apps/desktop build
cargo build --release --locked -p antiburn -p antiburn-cli
```

Keep the sync binaries separate. Use an isolated account with a disposable
keychain, profile, database and spool. Block external network access. Never
reuse a signed-in profile. For the example below, run the test API on the
IPv4 loopback address at port 8787.

```bash
ANTIBURN_CLOUD_ISSUER=http://127.0.0.1:8787 \
ANTIBURN_CLOUD_RESOURCE=http://127.0.0.1:8787 \
CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true \
cargo build --release --locked --target-dir target/loopback \
  -p antiburn -p antiburn-cli --features cloud
```

Verify the device authorization URL points to the test API before sign-in.
Stop if either endpoint differs. A production build can use remote endpoints.
Keep the fixture repository, mock pricing data and write schedule fixed.

## Check completion

Run the receipt and publication workloads separately. Both use temporary
SQLite stores. The receipt test restores 5,230 sources in 654 pages and checks
that they require no new uploads. The publication test measures contention
while a session grows to 310,907 turns.

```bash
CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true cargo nextest run --release \
  --locked --target-dir target/loopback -p antiburn-cloud-sync --features cloud \
  --lib --run-ignored only --no-capture restore_5230_sessions
cargo nextest run --release --locked -p antiburn --lib --run-ignored only \
  --no-capture large_resumed_publication_reports_contention
```

Run the index benchmark with 100, 1000, 5000 and 10000 sessions. For each
size, run once with no history and once with 100000 older rows.

```bash
ANTIBURN_BENCH_SESSIONS=1000 ANTIBURN_BENCH_HISTORY=0 \
cargo nextest run --release --locked -p antiburn --lib --run-ignored only \
  --no-capture scan_benchmark::synthetic_desktop_scan
```

Require one passing test per command. Reject any sample with `complete: false`.
The scan starts after discovery hands off synthetic Claude files. It excludes
evidence analysis. The first pass imports the full set. Later passes change
no files, one percent, all files, or one family.
The partial pass submits half the set. Restart submits all files again and
expects only the remaining half to change. Peak resident memory includes
setup and all earlier phases in that process.

Save each successful run's output in a separate file. Compare one fixture
size and history at a time.

```bash
node scripts/desktop-scan-report.mjs base1 new1 base2 new2 base3 new3
```

The report shows raw medians and candidate-to-baseline ratios for each phase.
Only macOS records CPU time and peak resident memory. On other platforms
these fields are `null`. A successful report can compare elapsed time alone.
For CPU per 1,000 submitted sessions, multiply the phase's median `cpuUs`
by 1,000 and divide by `eligible` in the capture. For CPU per changed session,
divide the median `cpuUs` by `changed`. Skip this calculation when `changed`
is zero.

Alternate the builds for at least three pairs. Time each test after compilation.
Run short pairs first. Limit each Desktop soak to 30 minutes including drain.
Stop new work early enough to drain. At the deadline, stop the run and report
any unfinished work. Exclude incomplete runs from CPU comparisons.
Report failed and incomplete runs, retries, CPU time, elapsed time and peak
resident memory. Compare the same number of completed sessions and turns.
Measure interactive behavior separately with the
[main-window runbook](main-window.md#opening-measurements).

## Replay saved sessions offline

Use an isolated directory that contains only session data. Keep it outside
the checkout. Stop all writers. Block network access and leave agent CLIs
closed. Do not copy credentials or use a signed-in profile. Keep the original
Pi paths because the reader compares the recorded `sessionFile` exactly.

Set these variables only for the tests that need them:

- `AB_CLAUDE_FILES` and `AB_CODEX_FILES`: absolute JSONL paths separated by
  the platform path separator. `AB_CURSOR_FILE` must name one CLI transcript.
- `ANTIBURN_RECORDED_OPENCODE_DB`: an isolated OpenCode V2 session database.
- `ANTIBURN_PI_REPLAY_SESSIONS`: an isolated `.pi/agent/sessions` directory.
  The capture test creates a temporary spool under the isolated home.

```bash
cargo nextest run --offline -p antiburn-local --test recorded_files \
  --test recorded_opencode_integration_tests --run-ignored only --no-capture
cargo nextest run --offline -p antiburn-local --lib --run-ignored only \
  --no-capture replay_saved_pi_rosters_offline
cargo nextest run --offline -p antiburn-cloud-capture --features cloud \
  --test pi_capture --run-ignored only --no-capture replay_saved_pi_children_offline
```

Compare the worker counts from discovery and capture. A passing file replay
can still report partial evidence. Record missing usage and unknown records
separately. Local capture does not verify upload, publication or server links.

## Replay synthetic families against a loopback API

Build the helper from the repository root. The build prints the absolute
`ANTIBURN_FAMILY_REPLAY_BIN` path. Rebuild after changing Desktop or its fixtures.

```bash
scripts/build-desktop-family-replay.sh
cargo nextest run --locked --offline -p antiburn --lib --features cloud \
  --run-ignored only family_launcher_protocol
```

The launcher takes no arguments. Write one JSON object to stdin and close it.
Supply `api_url` (`http://127.0.0.1:PORT`), `access_token`, `user_id`, and
`workspace_id` for a disposable test account. Never supply a personal token.
The helper uses an isolated home, synthetic files, Desktop folder approval,
and the upload queue. It replaces the sign-in step with the supplied token.

On success, stdout contains a `sessions` array with `provider`, `native_id`,
`parent_native_id`, `source_id`, `capture_id`, and `marker` for each accepted
capture. Claude children use agent IDs. Cursor CLI has a verified synthetic
child. Cursor IDE has one standalone composer with no claimed parent. Check
publication and parent links separately on the service.

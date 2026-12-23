# CI and release efficiency

[Validate](../.github/workflows/ci.yml) runs the affected checks for each pull
request and push to `main`. Drafts and pull requests that target another branch
use the same rules. **Finalise validation** (`ci-required`) requires the
classifier, repository checks and every selected job to pass.

## Select checks

For a pull request, Validate compares the target branch SHA from the event with
the checked-out merge commit. For `main`, it looks for the newest successful
Validate push in the current commit's ancestry. A canceled or failed push cannot
be the base. Each main SHA has its own concurrency group. A new pull request
run replaces the previous run for that pull request.

An edit to the title, description or target branch does not start or cancel
checks. After you change the target branch, close and reopen the pull request to
validate it against the new target.

The [classifier](../scripts/classify-ci-changes.mjs) reads both paths of a
move. It runs all checks when it cannot find a base, read the diff or identify
an owner. Changes to workflows, the Rust toolchain or workspace dependency
resolution also run all checks. For a full run, select **Run workflow** in
Validate and choose the branch. The daily run at 03:17 UTC uses the same checks.

To inspect the selected jobs locally, use a checkout of the code to test and
supply the comparison commit and `HEAD`:

```sh
node scripts/classify-ci-changes.mjs origin/main HEAD
```

Use the actual target branch for a stacked change. Omit both arguments to see
full coverage. The `rust_platforms` output lists the Cargo arguments per host.

## Package and job ownership

- Repository validation checks sign-offs on pull requests, release credentials
  on main pushes, secrets, code quality, design drift and the classifier. It
  also runs selected script tests, Burn Check validation and version checks.
  Reset, release and tooling tests have separate inputs. The native reset
  tests share the macOS backend runner when selected together. Otherwise
  a reset change uses a macOS runner without installing Rust.
  Most documentation and issue templates need only repository validation.
- Cargo metadata supplies the 14 product members and their path dependencies.
  The closest member owns a changed file. A local test selects that package.
  Shared source, fixtures and build scripts also select consumers, including
  optional, development, build and platform dependencies. Update
  `CROSS_WORKSPACE_INPUTS` when Rust reads a file outside this graph.
  Changes to `scripts/desktop-family-replay.sh` select `antiburn` because
  the Desktop folder sync tests read that script.
- Backend validation runs Clippy, Nextest and doctests for the selected
  packages. Linux checks formatting. Native checks use Windows and macOS for
  shared code and platform inputs. Full runs also include Linux ARM64.
  Validate uses Windows x64 only, including installer checks, version bumps,
  scheduled runs and manual runs.
- Desktop frontend validation runs formatting, lint, type checks, Knip, Vitest
  and the build once on Linux. [Plugin validation](../.github/workflows/plugin.yml)
  checks release and development packages. It starts Chromium for usage layout
  inputs and full runs. The plugin catalog also selects its Rust readers.
- Installer and dependency workflows run for their own inputs and full runs.
  [Installer tests](../.github/workflows/installer-tests.yml) check the POSIX
  script on Linux and the PowerShell installer and signing tools on Windows.
- Keep each version bump to the product's version fields and changelog. Other
  changes use the normal selection rules. An app bump selects Desktop and the
  CLI on Linux, macOS and Windows x64. The app check fetches locked dependencies
  before it compares the engine with its tag offline. An engine bump selects
  the engine and its consumers, the SQLite checks and WSL acceptance. Update
  the engine version in both the root and standalone SQLite consumer lockfiles.

## Run backend checks locally

Follow [the contributor setup](../CONTRIBUTING.md#development-checks) for the
Rust toolchain and [Desktop setup](../apps/desktop/README.md) for system
libraries. Use the same package and feature options for Clippy, Nextest and
`cargo test --doc`. Validate selects `cloud` for each selected package that
declares it and `analytics` for Desktop. It sets `ANTIBURN_ANALYTICS_URL` to
`http://127.0.0.1:8787` and `ANTIBURN_ANALYTICS_OPERATOR` to `Local development`.
See [the CLI guide](../apps/cli/AGENTS.md) for the local-only contract.

The Windows broker test needs the Cloud CLI. When Nextest selects the CLI
integration tests, Cargo builds the executable in the same build. For a
Desktop-only run in PowerShell:

```powershell
cargo build --locked -p antiburn-cli --features antiburn-cli/cloud --bin antiburn-cli
$env:ANTIBURN_TEST_CLI = (Resolve-Path target/debug/antiburn-cli.exe).Path
cargo nextest run --locked -p antiburn --features antiburn/cloud,antiburn/analytics
```

Use the debug directory under `CARGO_TARGET_DIR` if you set it. The installed
command remains `antiburn`. Windows validation fails if the fixture is missing.
The [WSL acceptance test](runbooks/opencode-wsl-acceptance.md) uses Windows x64.

The patched SQLite and tray libraries and the SQLx consumer are outside the
workspace. SQLite changes select all users, the WAL regression and the
[standalone consumer](../crates/antiburn-local/tests/sqlite-compat/Cargo.toml).
Tray changes select Desktop and the fork. Its AppKit test needs a macOS host
and a separate test runner. From `apps/desktop/src-tauri/vendor/tray-icon`, run:

```sh
TRAY_ICON_RUN_NATIVE_TEST=1 cargo test --locked --test macos_highlight_override
```

## Caches and releases

Only full workspace runs on `main` save the Cargo dependency cache. Each
platform has its own key, which includes the root manifest. Pull requests
can restore it. Validate skips debug information for development and test
builds. Debug assertions and overflow checks stay enabled. The root manifest
optimizes the vendored SQLite library in these builds, because Desktop tests
spend most of their time in SQLite. The Cargo cache does not keep this library,
so each backend job that uses SQLite compiles it. Windows validation also builds
SQLite with `SQLITE_NO_SYNC`, because disk flushes are slow on the Windows
runners and tests do not need data to survive a power failure. Linux and macOS
validation keep the flushes. A release build must keep them to protect user data.
The classifier tests reject this flag in all other tracked files, except the
vendored SQLite source, Markdown and the test itself.
If a cache is corrupt, delete the affected key and rerun the job.

[Application Release](../.github/workflows/release-app.yml) calls
[Build](../.github/workflows/build.yml) after it verifies the release inputs.
It does not wait for Validate. Both tag and manual release builds sign all six
targets: macOS, Linux and Windows on x64 and ARM64. Release also enables
`windows_arm64` in Installer tests to check both Windows architectures.
Only a published stable desktop release updates the [Homebrew tap](runbooks/release.md#homebrew-publication).

Only [engine releases](../.github/workflows/release-engine.yml) require a successful Validate push
for the exact `main` SHA. If that run fails for a temporary reason, rerun it
before retrying the engine release. Retry a temporary build failure at the
same commit. For a code defect, fix it on `main` and cut a new version. Never
move a tag. Review the draft and verify its artifacts before publication as
described in the [release runbook](runbooks/release.md).

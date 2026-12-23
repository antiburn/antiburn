# Desktop CLI runtime

Open Antiburn once to install the bundled open-source CLI for your user
account. The desktop app installs `antiburn-cli` in the background from
the package. It needs no separate download, compiler, Node installation,
or administrator access.

On macOS or Linux, open a new terminal and run:

```sh
command -v antiburn
antiburn capabilities --json
antiburn search "example migration" --source local --limit 10
```

If the command is missing, open **Settings > Agents > CLI** and select **Repair**.
Check the [terminal link and PATH](#paths-and-ownership) if another command
has the same name.

On Windows, find the executable in **Settings > Agents > CLI > Technical details**.
Antiburn does not add a terminal link on Windows. Open PowerShell in the
directory that contains `antiburn-cli.exe` and run:

```powershell
.\antiburn-cli.exe capabilities --json
.\antiburn-cli.exe search "example migration" --source local --limit 10
```

Local queries work offline without an account. For optional personal or
team cloud workspace reads, sign in with GitHub in **Settings > Sessions**,
approve the device in your browser, and keep Antiburn open. Uploads require
separate [folder approval](cloud/onboarding.md) on macOS, Windows, and Linux.

`antiburn capabilities --json` returns the CLI package version and
`delivery_protocols: ["delivery-v1"]`. It reads no config or database, starts no
file logging, and creates no profile files. `checks <session_id>` and the existing
`--delivery-v1 --consumer ... --ack ...` arguments retain their existing behavior.
The CLI package version is independent of the desktop version; the payload digest
identifies its exact build. Session/check evidence coverage does not change.

## Paths and ownership

The app data root is Tauri's identifier-scoped per-user data directory. The runtime
lives in `cli/versions/<sha256>/antiburn-cli` (`.exe` on Windows). The stable absolute
native entry point is `cli/bin/antiburn-cli` (`.exe`). POSIX uses a symlink to the
immutable payload. Windows uses a native executable copy, with no `.cmd` shim or
shell invocation. A missing bundle, DMG unmount, App Translocation, app relocation,
or AppImage remount cannot invalidate an already staged runtime.

On macOS and Linux, Desktop links `~/.local/bin/antiburn` to the stable runtime.
The debug profile uses `~/.local/bin/antiburn-dev`. Windows has no terminal link.
An existing file, directory, or link to another destination stays in place. The
private runtime remains available when a terminal link cannot be created.

Desktop reads simple PATH assignments for Zsh, Bash, and Fish in startup order.
It starts with a clean PATH and checks which executable comes first without
running startup scripts. For standard macOS Zsh and Bash login profiles, Desktop
includes the PATH order from Apple's `path_helper`. If Desktop cannot verify a
profile, Settings → Agents → CLI shows how to check the command in a new terminal.
An unverified PATH does not change successful CLI or skill installation status.

When Desktop first creates the link or you select **Repair**, it appends
`~/.local/bin` only if the command will resolve to the installed CLI. Existing
commands keep their priority. Desktop leaves redirected files, Windows-style
line endings, and scripts it cannot verify untouched.
To check a new terminal, run `command -v antiburn` or `command -v antiburn-dev`
and check that it shows the link in `~/.local/bin`.

`antiburn-dev` uses the data directory that owns its installed CLI. It reads the
debug database and, when built with Cloud, uses the debug Cloud broker. This
works with a custom Desktop data directory and needs no OpenCode setup. The CLI
saves its terminal state and log in that profile's `cli` directory. Pass
`--config PATH` to select a different profile. Without an installed debug
runtime, the command asks for CLI Repair or an explicit config. It never falls
back to the release profile.

The shared `antiburn-cli-runtime` crate owns private-runtime filesystem policy.
The desktop adapter calls it without a Tauri or product-database dependency in
the shared library. The standalone CLI does not provide installation controls.

Reconciliation retires legacy `antiburn-cli` exports only when a receipt from an earlier implementation records prior
ownership. On macOS/Linux the legacy path is `~/.local/bin/antiburn-cli`; on
Windows it is `%LOCALAPPDATA%\antiburn\bin\antiburn-cli.exe`. Source/debug
profiles use the identifier-scoped `cli/terminal` directory. A POSIX link must
target the stable internal entry; Windows bytes must match the recorded export
digest. Changed or unrelated entries remain untouched. Desktop does not re-create
these old links or copies. Failed cleanup remains retryable on the next launch
or Repair.

An advisory OS file lock serializes startup, Repair, Test, and resolver reads
across Antiburn processes. Startup reconciliation retries only lock contention
for up to five seconds, at 50 ms intervals on a background worker, so concurrent
integration readiness reads do not cancel automatic installation. Ownership,
payload and other errors are not retried. Interactive operations and resolver
reads still return immediately with a retryable busy diagnostic. The lock file
remains on disk; its lifetime is the OS handle, so a crashed process cannot leave
a stale held lock.

A schema-checked receipt records the fixed product identity, active and pending
manifests, previous manifest, compatibility export ownership and state. Paths derive
from trusted roots and validated digest components, never receipt-supplied paths.
Readers reject symlinked metadata files, oversized inputs, unknown manifest fields,
wrong targets, invalid digests, unsupported protocols, and changed payload bytes.
No private installation writes occur before the installation directory passes its
ownership and policy checks.

Create an absent destination. Replace only an entry matching the existing receipt.
Preserve unrelated or modified runtime destinations and report a collision.
Preserve changed legacy terminal destinations without claiming them again. Runtime updates use private app-owned
directories, synced temporary files and atomic replacement; a pending receipt
precedes publication. A failed replacement preserves the existing runtime. The
previous immutable artifact is retained for recovery. A superseded, unchanged
previous artifact is removed by exact digest path. Modified, locked, or orphaned
artifacts from an interrupted publication are preserved for review; the installer
never recursively deletes unknown directory contents.

These checks protect against ordinary collisions and differently owned paths;
they are not an isolation boundary against another process with the same user's
full filesystem authority. An external same-user writer can race ownership checks
and replacement/removal. Only Antiburn writers participate in the advisory lock.

On POSIX, redirected ancestors, other-user ownership, and group/other write access
are rejected (root-owned platform ancestors and sticky temporary roots are allowed).
The desktop creates new app-data directories with mode `0700`, including under a
group-writable umask such as `002`. Existing directory permissions are preserved;
an existing insecure ancestor still requires the user to correct its policy.
Healthy reconciliation verifies the runtime without rewriting an unchanged receipt.
macOS inspects ancestor ACLs for mutation grants to unrelated principals and preserves safe deny-only/read grants. It rejects extended ACLs on managed destinations; Linux rejects extended POSIX
ACLs. Existing policy is preserved rather than relaxed. On Windows, reparse points,
other-user ownership, readonly files, protected/unsupported ACLs and unrelated write
ACEs are rejected on managed destinations. Ancestors permit platform-owned roots,
but reject unrelated ownership or permission to alter existing children. The check
runs again after directory creation. Replacement uses `ReplaceFileW` with policy
merge errors intact.
Locked Windows executables defer replacement; retry on a later launch or Repair.
No chmod/chown broadening or ACL removal occurs in production code.

macOS copies extended attributes onto the staged inode before publication,
including direct quarantine. If the embedded file lacks its own quarantine, the
bounded enclosing `.app` lookup carries its bundle quarantine to the new inode.
The app never strips quarantine. A signature remains embedded in the copied bytes.
Actual Gatekeeper behavior still requires downloaded-build acceptance below.

The desktop `dev` command and the macOS `dev:bundle` command build and
resource-map the host CLI payload. Their `:cli` aliases do the same work. Each
launcher uses a separate payload directory. The CLI inherits the Desktop build's
`cloud` feature and its debug or release build mode. Cargo profiles with custom
names cannot bundle the CLI.
Cross-target development requests are rejected. Debug startup stages the runtime
automatically only when the app identifier is `ai.antiburn.desktop.debug`.
Other source builds still require explicit Repair. The debug profile does not
change the release runtime or terminal command.
An unbundled development app reads its build's validated payload directory while
the launcher runs. It does not use the copy in the shared Cargo target directory.
A bundled app reads its packaged resources.
Neither the status check nor Test needs the original payload.

### Debug CLI and skill

On macOS, the debug profile installs the same `antiburn-debug` skill in
`~/.agents/skills/antiburn-debug/SKILL.md` and
`~/.claude/skills/antiburn-debug/SKILL.md`. An older
`antiburn-debug` in an OpenCode profile can take precedence; move that copy
outside the agent's skills directory to use the shared one.

The generated skill uses the canonical
[`apps/cli/skills/antiburn/SKILL.md`](../apps/cli/skills/antiburn/SKILL.md) body.
Use it to find and cite evidence from local or Cloud sessions.
The examples use `antiburn-dev` on PATH. If the shell cannot find it, the
skill lists the private debug CLI with `--config <debug-data>/cli/tools/config.json`
once under **Find the CLI**. This config binds
`ai.antiburn.desktop.debug` and `antiburn-debug.sqlite3` under the debug data
directory's parent. Fallback state and logs stay in `cli/tools`; prices use the debug
profile's `model-pricing.json`. Skill setup does not change global CLI config,
shell startup files, the release skill, or vendor hooks. The terminal command
`antiburn-dev` works without this skill and keeps its own state and log.

Setup runs after CLI startup and explicit CLI Repair. It first tests the validated
runtime with an empty PATH. A private write-ahead receipt in `cli/tools` owns the
exact config and generated skill bytes. Healthy startup does not rewrite them.
Interrupted writes can resume from recorded bytes. After a reset removes the
receipt, Desktop reinstalls missing files and keeps a matching generated
skill in place. It reports a conflict if another file already uses that path.

Unrelated files and symlinks block recovery. With a receipt in place, setup
also preserves edited and removed files.
Review conflicting files before you use **Repair** or relaunch. Do not delete
ownership receipts to force installation. Publication that preserves file
metadata is currently supported only on macOS.

Installed files do not prove that an agent selected or loaded the skill. Skill
discovery, permissions, conflicting project skill IDs, and a real session call
need separate host verification. This setup does not register callbacks or
enable the closed native integration gates. The local `local_tools_setup`
diagnostic contains only state, booleans, and fixed failure classes.

Before publication, setup validates every directory ancestor's owner, write
permissions, and macOS ACL mutation grants. Root-owned OS directories and
root-owned sticky temporary directories remain allowed. Deny-only and read-only
ancestor ACLs, including the usual home-directory deny-delete entry, remain
unchanged. Unrelated mutation grants block setup; it never fixes permissions or
removes an ACL.

### Release skill on macOS

The macOS release app installs the
[canonical skill](../apps/cli/skills/antiburn/SKILL.md) as
`~/.agents/skills/antiburn/SKILL.md` and `~/.claude/skills/antiburn/SKILL.md`.
It copies the skill unchanged after staging at launch or after CLI Repair.
Agents use `antiburn` on their own PATH. If the shell cannot find it, the
skill lists the Desktop executable for macOS, Linux and Windows in one section.
You do not need to open Claude Code, run
a setup command, or change PATH. The app creates missing directories for both
skill paths. It does not edit Claude settings, install hooks, or write
to a custom Claude configuration directory.

The app keeps a separate ownership receipt for each copy in its data directory.
If one copy conflicts with an existing file, the app still tries the other.
On upgrade, it replaces only the bytes recorded in each receipt. It leaves
existing unmanaged skills, local edits, removed managed files, and symbolic links untouched. If
the first install stops after the receipt records a staged file, the app
can finish only from that exact stage or the exact file already published.
An unsafe staged file, including a file with an extended ACL, is not published. If
installation cannot finish, resolve any unwanted path conflict and use CLI Repair
or relaunch. Do not delete the receipt to force an install.

Installing the file does not prove that an agent loaded it or can invoke
the CLI in a real session.

## Onboarding status

Onboarding can read `get_local_tools_status` in release and debug builds,
including when setup finished before the window opened. The open window gets
updates from startup, Test, and Repair through `local-tools:changed`. The read and
the event report `revision`, `phase`, `cliInstalled`, `cliTested`,
`skillInstalled`, `terminal`, and `reason`.
Clients keep the latest revision for the current app process. A status read
does not install, repair, or run the CLI.

`installed` means Desktop verified its CLI against the installation receipt.
`ready` also requires a successful CLI capability test and verified skill files.
The other phases are `pending`, `unavailable`, and `failed`. A skill conflict
or a problem with the terminal command does not remove a verified installation.
Debug setup stays pending until its last queued attempt finishes. A read checks
the tested runtime digest and terminal command again. For a ready debug setup,
it also checks the skill files. `terminal` contains `{command, availability}`
when the debug setup can report the command. Release onboarding can report
**CLI installed** without a skill or test result.

If a read fails or another process holds the installation lock, onboarding
keeps the last confirmed result. Without one, it shows a green **Ready to
continue**. You can choose **Done** in every CLI state.
Onboarding shows **CLI needs repair** when Desktop confirms
that the managed executable is missing, the binary identified by its receipt
has changed, or it lost its execute permission. A completed CLI test can also
fail, for example if the CLI returns the wrong version. In that case **CLI
installed** stays green. Open **Settings > Agents > CLI > Technical details** to select
**Repair**, then **Test** to check the CLI again.
See [Cloud onboarding status](cloud/desktop-contract.md#local-tools-status).

## Resolver and Settings contract

`cli_install::resolve_cli(&tauri::AppHandle) -> Result<CliRuntime, String>` resolves
only the receipt-validated stable absolute native entry. It never searches PATH or
uses the desktop executable as a fallback. It can return unavailable or busy while
background installation is pending. Call it off the UI thread. `CliRuntime` has:

- `executable: PathBuf`
- `version: String`
- `sha256: String`
- `delivery_protocols: Vec<String>`

JSON uses camelCase (`deliveryProtocols`). Only the Settings window has these IPC
permissions: `get_cli_install_state`, `test_cli_installation`, and
`repair_cli_installation`. State contains `runtime`, its local `diagnostic`, and
the independent `terminal` status. The terminal status is null when the profile
has no managed command or the runtime is unavailable. There is no separate
terminal installation or removal IPC.
Startup emits `cli-install:state` to Settings after reconciliation.

The CLI card in Settings → Agents shows **Installed** beside the verified runtime. The managed
terminal command has its own status. Settings reads the debug skill status
only in the supported macOS debug profile. An unverified PATH, conflicting
terminal command, or skill problem does not remove
the **Installed** badge. **Technical details** contains **Test**, **Repair**, the copyable
location, and runtime diagnostics. Test results appear separately from the
installation badge. If runtime repair fails, **Technical details** opens to show
the diagnostic.

Test CLI runs only the receipt-validated absolute executable with
`capabilities --json`, null stdin and an empty PATH. It holds the installation
lock during the probe, enforces a three-second deadline and an 8 KiB bound per
output stream, kills failed or timed-out probes, and validates exit status, empty
stderr, JSON shape, version and protocols. A passed result applies only to that
runtime digest; it does not prove shell PATH or vendor integration delivery.
The probe does not read sessions or config, write profile files, repair the
installation, or contact vendors. Copy path uses the Settings-only clipboard
write capability. No path, output, or diagnostic enters product analytics.

Repair restores a missing owned runtime, restores a missing terminal link, checks
shell PATH, and retires receipt-owned legacy terminal commands. It preserves
unrelated or changed destinations. Broken owned POSIX links are repairable.
If Repair cannot find the bundled payload after you moved the running app, quit
and reopen Desktop. Reinstall it only if the problem continues.

Vendor integration installation, trust, reload, native-context delivery and
onboarding are separate features. Out-of-process JavaScript adapters cannot call
the Rust resolver directly. The separate integration feature must inject the receipt-validated absolute path as
`ANTIBURN_EXECUTABLE` through each generated hook or wrapper and prove delivery for
Claude, Codex, Cursor, Pi and OpenCode with empty PATH. This installer does not
use a PATH fallback internally. The adapters currently search for `antiburn`
on PATH when no override is supplied. Managed integrations bind the explicit
runtime path so they can work with an empty PATH. This runtime contract
does not bypass any vendor trust or policy gate.

## Packaging

To match the official features, build the CLI first with the same target as Desktop:

```sh
node scripts/build-cli-sidecar.mjs --cloud --target aarch64-apple-darwin
pnpm --filter @antiburn/desktop exec tauri build --features distribution,analytics,cloud \
  --target aarch64-apple-darwin --config src-tauri/tauri.sidecar.conf.json
```

The script supports macOS, Windows MSVC and Linux GNU on x64/ARM64. By default, it passes
`cargo build --locked --release --target <triple> --bin antiburn-cli`, validates
Mach-O/PE/ELF architecture, and records native dependencies. macOS uses `otool`,
Linux `readelf`, and Windows the installed Visual Studio `dumpbin`. Non-system
unbundled dependencies fail packaging. Windows links the CRT statically so the
runtime does not depend on an unshipped VC runtime DLL.

For a manual macOS bundle with Cloud, run:

```sh
pnpm --filter @antiburn/desktop tauri build --with-cli --features cloud,distribution
```

Desktop builds the CLI with `cloud` for this bundle. If you prepare the CLI
manually, pass `--cloud` to `build-cli-sidecar.mjs` and `--features cloud` to the
Desktop build. Desktop checks the target, Cargo build mode, Cloud setting, and
binary digest of the mapped payload. Startup and Repair use that same digest,
so an older running development build cannot stage a newer build's CLI.
For a local-only build, omit `--cloud` and remove `cloud` from Desktop's features.

On Windows and Linux, `tauri build --with-cli` requires `--no-bundle`. Use `dev`
to run Desktop locally. Use the release workflow for installers and AppImages.
Manual installers can change the CLI bytes after Desktop seals the digest.
The release workflow signs the CLI on macOS and Windows and adjusts its runtime
library path before Linux AppImage packaging. It then runs
`--finalize --cloud --target <triple>` to check the audit, run `workspaces --help`
on the prepared CLI and seal its digest before it bundles Desktop.
The workflow saves this manifest outside the build directory. It checks the
installed Windows CLI and the copies in the macOS disk image and updater,
Linux AppImage and Debian package. Each manifest must match the saved copy.
Each CLI must match the sealed digest and accept `workspaces --help`.
This checks command availability, not account access.
Installers and updater artifacts include the payload and manifest. Release
signatures, checksums, and attestations cover both. CLI dependencies participate in cargo-deny,
third-party notices, and a separate CycloneDX inventory. Generated payloads are
ignored. Development builds need no generated payload to compile.

## Repeatable acceptance runsheet

Record results in a local audit under `.agent-artifacts/reviews/`. Record exact
app, CLI and installer hashes; app/CLI versions; toolchain/Node versions; OS/arch;
profile root, per-user scope and route; signing/quarantine state; expected and
observed result for each case. Use synthetic fixtures and disposable user profiles.
Do not copy private session data or captured machine paths into public docs.

1. Run CLI formatter/Clippy/nextest, backend formatter/Clippy/nextest, frontend
   lint/type/tests/build, script tests, notices/deny, slop and secrets checks.
2. Build all six targets in CI. Inspect the bundled resource's hash against the
   sealed manifest and the artifact's detached/platform signatures. Verify CLI
   signing precedes app signing/notarization. Verify the Linux glibc floor and
   Windows native dependencies on the actual build hosts.
3. Install offline with minimal GUI PATH in a disposable nonadmin account.
   Confirm stable native `capabilities --json` works with an empty PATH. On macOS
   and Linux, confirm the terminal command works from a new shell. Restart twice.
   Check for duplicate files, changes outside the documented paths, vendor hook
   installs, and prompts.
4. Exercise collisions at each destination, missing/broken owned links, changed
   receipts/files, oversized/corrupt payloads, concurrent locks, interrupted
   publication, denied/other-owner/ACL/locked directories, and rollback artifacts.
   Seed receipt-owned legacy exports, missing exports and changed/unrelated entries.
   Verify reconciliation retires only owned legacy exports and preserves
   replacements. Existing `antiburn` launchers remain unchanged.
5. macOS: test the **actual downloaded quarantined signed build** without clearing
   quarantine: launch from DMG, install in Applications, relocate, unmount, and test
   the durable CLI. Record Gatekeeper behavior for both app and internal CLI.
   Confirm no sudo/admin/chown/chmod broadening, Full Disk Access or Accessibility
   request is required by installation. Denials must be actionable and bounded.
   In the disposable profile, confirm first launch installs the Claude
   Code skill without opening Claude Code. Check `antiburn` on PATH, then
   use the documented fallback with an empty PATH. Upgrade from a build that installed
   the skill and verify that only receipt-owned bytes change. Repeat with an
   unmanaged skill, an edited skill, and a symbolic link. Verify they stay intact.
6. Linux: stage from an AppImage, unmount/remount or replace it, and execute the
   durable CLI. Windows: hold the old executable open while updating; the old
   runtime must continue to resolve, then retry after releasing the lock. Exercise
   protected ACLs, other-user paths and ordinary nonadmin startup on native hosts.
7. After the separate integration PR is available, assess a synthetic finding in
   the real app → CLI → native vendor context → visible response. Exercise
   dedup/clear/invalidation/lost acknowledgement/malformed input/timeouts/missing
   Node or runtime. Distinguish installation from vendor trust/reload. Verify the
   RELEASE Claude usage mod's payload hash, immutable pin and app/CLI independence.
   Run every vendor route with empty PATH and an injected `ANTIBURN_EXECUTABLE`.

After staging the native CLI payload, run the macOS skill test:

```sh
cargo nextest run --manifest-path apps/desktop/src-tauri/Cargo.toml --lib --run-ignored only -E 'test(packaged_debug_skill)'
```

The test stages the packaged runtime and installs the debug skill in a temporary
OpenCode profile. It removes only the temporary Desktop data and repeats startup
setup, with the skill and terminal link still present. It checks that the CLI
runs, the skill file stays in place, and the skill's local search and get
examples work with an empty PATH. Both commands use a synthetic session.

To check release onboarding on macOS, stage a release CLI in
`apps/desktop/src-tauri/cli-payload`. From `apps/desktop/src-tauri`, run:

```sh
TAURI_CONFIG="$(cat tauri.sidecar.conf.json)" cargo nextest run --locked --release \
  --features distribution --lib --run-ignored only -E 'test(packaged_release_cli_status)'
```

Add `cloud` to the feature list if the staged payload includes it. The test
uses a temporary home. It preserves a conflicting skill and checks that
the installed CLI stays available during lock contention and after a failed
upgrade. It then removes the managed entry and verifies that onboarding
reports **CLI needs repair**.

To test a POSIX terminal upgrade, stage a different native CLI payload in a
second directory with `node scripts/build-cli-sidecar.mjs --target <triple> --output
<directory>`. Set `ANTIBURN_TEST_PREVIOUS_CLI_PAYLOAD` to that directory, then run:

```sh
cargo nextest run --manifest-path apps/desktop/src-tauri/Cargo.toml --lib --run-ignored only -E 'test(new_terminal_uses_the_installed_command)'
```

The test installs the previous payload, upgrades it to the current payload,
and repeats Repair. At each step a new Bash shell compares the installed command
with the staged executable before running it. This detects stale binaries even
when both payloads have the same CLI version. The test checks the release and
debug command names in separate temporary homes.

The ignored runtime test
`native_payload_installs_repairs_and_runs_after_bundle_removal` can run
locally after generating a native payload. It copies into a temporary root,
removes its synthetic bundle, and invokes only capabilities with an empty PATH.
It is not signed-download, GUI, Gatekeeper, Windows, Linux or vendor-context proof.
Installation has local diagnostic tracing and the privacy-safe
`antiburn.cli_operation_completed` event for startup, Test and Repair outcomes.
It carries only closed operation/result labels. Settings visibility, payload
presence and startup/Test success do not prove successful vendor execution.

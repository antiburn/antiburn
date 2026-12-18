# Antiburn desktop

Open a coding session to see which models and tools used tokens and what
that usage would cost at API rates. These [estimates](../../docs/pricing.md)
are separate from your provider's bill.

The desktop app and [bundled CLI](../cli/README.md) are open source.
Local analysis needs no account. Antiburn offers personal and team cloud
workspaces as an optional commercial service.

## Start on this computer

1. [Install Antiburn](../../README.md#install) on macOS, Windows, or Linux.
   The introduction uses example sessions. Choose **Use locally for now**
   when the app offers sync.
2. Open **Sessions** and select a session to review your own activity.
   If a session is missing, check [which sources Antiburn can read](../../docs/session-coverage.md).
3. Open **Checks** to review available Burn Checks. To see your provider's
   remaining allowance, set up live usage in **Settings > Usage**.

Click the menu bar or system tray icon for a quick view. Closing the main
window usually leaves Antiburn running. Choose **Quit** to stop it.

For development, see [prerequisites](#prerequisites), [commands](#commands),
and [debugging](#debugging).

## Use a cloud workspace

To [read workspace sessions with the CLI](../cli/README.md#list-search-and-read-cloud-sessions),
sign in with GitHub in **Settings > Sessions**, approve the device in your
browser, and keep Antiburn open. Installing, upgrading, signing in, or
joining a workspace does not approve uploads.

**Folder approval selects whole sessions.** A matching session can contain
prompts, private thinking, tool results, secrets, and file text from outside
the folder. If it matches approvals for two workspaces, both can receive
the full session.

To upload your sessions, choose **Set up Sync** during the introduction or
open **Settings > Sessions** later. After sign-in, select **Continue to folders**
during setup. Add a folder, choose **Personal** or a team workspace, and
review its subfolders before you select **Start syncing**. In Settings,
review all identified subfolders before you select **Add and sync**. If
uploads are paused, **Add folder** saves your choices and leaves them paused.

Each approval includes matching sessions active in the previous 30 days
and new activity after approval. An older session active yesterday can
upload in full. The folder count uses a rolling 30 days, so it can differ
from the upload total. Check [which worktrees and checkouts qualify](../../docs/cloud/onboarding.md#check-the-history-and-worktrees-included).

Select **Done** without waiting for uploads. Sync continues while the app
runs. In **Settings > Sessions**, use **Sync now** to check for changes or
**Upload sessions** to pause or resume uploads on this device. Local
scanning and model-based checks have separate controls.

## Data and network requests

Workspace sync and model requests use separate settings. Even if you keep
sessions local, a hosted model can receive selected content when you enable
[model-based checks](#what-keeps-the-app-local). Tool results can include
file text. The provider can charge for requests, including connection tests.

### Local storage and session sources

- **SSH sessions:** Antiburn no longer collects sessions over SSH. Upgrade
  cleanup removes saved SSH sessions and local copies. It leaves local and
  WSL sessions and remote originals intact. See [remote sessions](../../docs/remote-sessions.md).
- **Local database storage:** Cleanup removes expired data and superseded analysis
  rows. SQLite can reuse the space, and the database file may retain its size.
- **OpenCode V2 sessions:** Native stored analysis reads a bounded, read-only SQLite
  snapshot. Live YAML Checks can observe the existing registered local service
  over authenticated HTTP after Antiburn proves that its process has the selected
  database open. Credentials stay in memory. Antiburn does not start the service,
  install a plugin, or change its database. A feed disconnect creates an evidence
  gap; later safe results can resume from a new boundary without replaying missed
  work. Request history before attachment stays partial. Bounded WSL stored reads
  require existing Linux curl and an already-running default registered OpenCode 2
  service. They use a separate transfer format without native live-check
  eligibility. See [source coverage](../../docs/session-coverage.md) for limits.
  OpenCode 2 releases are admitted by default. Required data shapes and source
  identity checks, not an exact release allowlist, control reader eligibility.

### Model-based checks

Checks stay off on a fresh setup without a connection. **Settings > Checks**
remains available even if Antiburn has found no check definitions. The app
shows cards and navigation only for definitions it finds.

- **Connections:** Choose Jev, an Ollama endpoint that supports System One,
  Cloudflare, or Custom. Open the connection's menu to edit or remove it.
  **Use** selects a saved connection. Saving an inactive connection does not select it.
  Removing the selected connection turns checks off and clears selection, even
  when other connections remain. Saved results and usage remain available. The app
  manages supported model limits; unknown Custom limits block execution.
  Custom accepts direct System One responses or a Cloudflare envelope.
  Antiburn keeps credentials in the system credential store or in memory.
- **Request content:** Model requests contain the definition's selected
  public messages, tool calls/results, response-cycle or session facts, current
  instruction text, and declared skill descriptions, not automatic full
  transcripts. Local status checks send no model request. They still require
  **Run checks** to be on and a configured connection to be selected. The
  connection's credential and authentication rules, and the source and runtime
  requirements, still apply. Skill inventory inputs contain declared
  metadata, not full bodies; selected tool results can still contain file text. Current-file inputs
  remain frozen for delayed decisions and retries. Partial fields, truncated
  text, and source gaps are identified for the model; missing images are not analyzed.
- **Jev:** Antiburn uses the saved TypeSafe credential with `jev-latest` and long
  context enabled. New Jev releases do not require profile migrations. Requests
  retain the alias; observed served models and known prices are per attempt.
- **Usage and files:** Check files shows only enabled folders with
  confirmed files and reloads when you revisit Checks settings. Model usage shows
  recorded values and omits absent estimates and unknown counts. The app retains
  the full local accounting records.
- **Paused checks:** With **Run checks** off, the app still reads and parses bounded local YAML
  definitions and watches their directories, including at cold startup. This
  supplies names, diagnostics, paused cards, and file counts. It does not restore
  provider configuration, discover model capabilities, catch up session sources,
  or run assessments.

### Prices, updates, and analytics

- **Model prices:** The app downloads public prices from models.dev at startup
  and once an hour while it runs. The request contains no session data or
  credentials.
- **Updates:** Release builds register an updater that checks for a newer
  version. Development builds do not register it.
- **Analytics:** Official release builds send closed product events through the
  [analytics channel](src-tauri/src/analytics). Events contain no session or
  instruction content. Cloud sign-in requires linked analytics. Only separate
  [account links](../../docs/analytics.md#account-links) can send profile details.
  Settings → Privacy stops new signed-out collection, not pending linked delivery.
  Default source and development builds exclude
  the analytics client.

## Sessions navigation and optional Cloud builds

The main window opens Sessions. Legacy Overview requests also open Sessions.
The introduction runs in a separate window and resumes at the last saved
screen until you finish. Checks, search, Settings, discovery, CLI installation,
and integration startup run independently. Supported HUDs appear after
completion unless an existing preference disables them.

The introduction uses isolated example data to demonstrate Sessions, provider
limits, the HUD, notifications, and Checks. After Checks, official releases
offer workspace sync. Select **Use locally for now** to finish without signing in.
Builds without sync show an information screen. Select **Learn more** to
read about workspaces or **Done** to open Sessions.

Official Desktop and CLI builds select the non-default Rust feature `cloud`.
The desktop `dev` and `dev:bundle` launchers select it for debug development.
Environment values cannot enable the feature. Builds without `cloud` omit Cloud
account commands, account permissions, account controls, the callback scheme, and
the Cloud Dev menu.
When both build-time origins are absent, debug Cloud builds use
`http://localhost:3000` for both issuer and resource. Cloud builds without
debug assertions require HTTPS. The build feature enables the Cloud teaching
and setup screens even when the service is unavailable.
Setup can finish locally without choosing projects or enabling uploads.
See the
[Cloud desktop contract](../../docs/cloud/desktop-contract.md).

Cloud capture is separate from local analysis. `antiburn-local` supplies the
parsed evidence and metrics for local session views, API-equivalent cost
estimates, and Burn Checks. The optional `antiburn-cloud-capture` library packages
native source and capture metadata, not these local results.

### Introduction demo

Run `pnpm build:demo` in `apps/desktop` to build the demo bundle.
Build aliases replace native services with synthetic adapters. The introduction
loads one sandboxed iframe on demand, pauses it when hidden, and destroys it
when the native window closes. Shared product components do not need demo props.
The demo controller and styles preserve the approved presentation; component
updates still require visual and motion comparisons against that reference.

`src/onboarding/demo/csp.txt` defines the demo policy for both its HTML and native
asset response. Explicit bundled asset URLs support opaque-origin frames on
WKWebView without enabling same-origin access or network connections.

### Folder matching and upload progress

Official builds support folder sync and CLI workspace reads on macOS,
Windows, and Linux. Settings uses the same [folder editor](../../docs/cloud/onboarding.md#choose-folders)
as onboarding and saves each confirmed change. Add and approve earlier
prerelease folder selections again to sync them.

The cutoff stays fixed at 30 days before approval, inclusive.
Desktop can sync advertised formats for
Claude Code, Codex, OpenCode V2, Pi, and Cursor from exact approved provider
source scopes. A working directory must belong to the source. Pi can also
match an approved repository through [pinned Pi routing
evidence](../../docs/cloud/capture.md#pinned-pi-routing). Capture excludes
external attachment files and URL downloads.
The advertised expanded byte limit applies to the whole capture, including
metadata and any companion. See the [capture limits](../../docs/cloud/desktop-contract.md#capture-limits).

The standalone worker runs even when you close onboarding and Settings. It reports
remaining sessions, uploads, and compressed bytes to transfer from its queue.
It shows **Up to date** only when discovery is complete and no delivery is owed.
The worker keeps saved bytes until it can verify integrity acceptance or
confirm cancellation.

The Desktop backend loopback test verifies eight synthetic receipts after
saving a reviewed folder. The worker test alone does not verify Desktop uploads. See the
[worker receipt cases](../../docs/cloud/capture.md#standalone-sync-worker).

## Layout

```text
design.md       The design contract: tokens, type scale, motion, platform rules
src/            React 19 + TypeScript frontend (Vite, Tailwind v4)
  components/
    ui/         Shared presentation primitives (no app state, no IPC)
  lib/          Route selection, the typed IPC surface, presentation helpers
  styles/       The design foundation, imported by src/styles.css
  views/        One component per window, plus its panes
tests/          Checks that must not live inside the tree they check
scripts/        Icon generator (see src-tauri/icons/README.md)
src-tauri/      The Tauri 2 shell: windows, tray, store, scan, commands
  src/agent_config/ Safe agent config resolution and exact file edits
  src/remediation/ Burn Check targets, watches, recovery, and vendor policy
  capabilities/ Webview permission grants
  icons/        Generated app and tray artwork
```

Read [`design.md`](design.md) before any styling work. Component code uses the
semantic Tailwind utilities it defines (`bg-surface`, `text-label`,
`type-body`, …) rather than raw values.

Interface size is configured in Settings → Appearance or through View → Zoom In,
Zoom Out, and Actual Size. It applies across app windows independently of OS display
scaling. The preset contract lives in `interface-scale.json`; native window owners
apply it before reveal. See the [scaling QA runbook](../../docs/runbooks/interface-scale-qa.md)
for the browser matrix, boundary checks, and required native-platform validation.

`src-tauri` belongs to the root Cargo workspace. Build the shell with
`cargo build --locked -p antiburn --features cloud` from the repository root.
Keep Tauri dependencies in the shell. The engine must build on its own.

The desktop build also assembles the existing session-check adapters as a
separate verified runtime payload. Automatic user-profile registration remains
behind exact native compatibility gates. See [agent integrations](../../docs/agent-integrations.md)
for ownership, recovery, runtime requirements, and the native acceptance ledger.

## Prerequisites

- Rust, per [`rust-toolchain.toml`](../../rust-toolchain.toml)
- Node 22+ and pnpm (via Corepack: `corepack enable`)
- Platform dependencies for Tauri 2 — on Debian/Ubuntu:
  `libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev`

Windows ARM64 builds use the `aarch64-pc-windows-msvc` Rust target. Install the
Visual Studio C++ ARM64 build tools and LLVM, and make `clang` available on
`PATH`; the `ring` dependency needs Clang for this target. Validate uses only
Windows x64. [Application Release](../../docs/runbooks/release.md) also builds,
signs and checks the ARM64 installer on `windows-11-arm`, which includes LLVM.

## Commands

Run from the repository root:

```bash
pnpm install
pnpm --filter @antiburn/desktop dev          # Tauri debug app with workspace support
pnpm --filter @antiburn/desktop dev:web      # frontend only, in a browser
pnpm --filter @antiburn/desktop dev:bundle   # macOS debug .app with workspace support
pnpm --filter @antiburn/desktop lint
pnpm --filter @antiburn/desktop type-check
pnpm --filter @antiburn/desktop test
pnpm --filter @antiburn/desktop build        # frontend bundle only
pnpm --filter @antiburn/desktop icons        # regenerate app and tray icons
```

Vitest runs the suites in `nodeTests` in `vite.config.ts` under Node.js.
The other suites use jsdom and React cleanup. Both projects use UTC and
isolate test files.

Run `pnpm --filter @antiburn/desktop test:visual interface-scale.spec.ts`
to check layout and keyboard navigation in Chromium. Playwright saves
screenshots and traces on failure. Set `ANTIBURN_SCALE_SCREENSHOTS=1` to
save the full set of scale screenshots under `apps/desktop/test-results/visual`.

On Linux, check the bundled onboarding demo in WebKitGTK with the shipping
content security policy. On Debian or Ubuntu, install `gjs`, `gir1.2-gtk-3.0`,
`gir1.2-soup-3.0`, and `gir1.2-webkit2-4.1`. Run from the repository root:

```sh
pnpm --filter @antiburn/desktop build
gjs -m apps/desktop/scripts/check-onboarding-webkitgtk.mjs
```

For a headless run, install `xvfb` and `xauth` and prefix the GJS command with
`xvfb-run -a`. Expect one `PASS` with the popover window first and one with the
onboarding window first.

The check uses stub windows. It checks that the Limits demo loads, hides, and
resumes, and that its iframe cannot read the parent document. It does not check
Tauri's native bridge.

The `dev`, `dev:bundle`, and `tauri` scripts load `apps/desktop/.env` when it
exists. The shell environment takes precedence. `.env.example` lists the Google
installed-app variables used only for Antigravity 2.0, its IDE, and `agy`.

The debug `dev` and `dev:bundle` commands, including their `:cli` variants, pass
`--features cloud` to Tauri. They do not start a Cloud service. Start an approved
local service at `http://localhost:3000` before testing a real connection. If it is
not running, local sessions still work and Cloud requests report offline.
The Cloud Dev menu offers separate simulated previews without a service.
Choose **View → Cloud Dev → Sidebar sign-in** on macOS or **Cloud Dev → Sidebar
sign-in** from the debug tray menu. Selecting a state updates the preview
immediately. To replay an outcome, choose **Test from start**, then **Sign in**
beside Settings. **Sign-in progress** highlights the current step while the
selected scenario stays fixed. **Reset** returns to **Sign in required**. The preview uses a
sample account and keeps the app's real account, appearance and uploads unchanged.

These launchers use the debug app identifier and its own data directory.
Debug settings, current folder choices, and Cloud state stay separate
from the release app.

To override the local service, set both `ANTIBURN_CLOUD_ISSUER` and
`ANTIBURN_CLOUD_RESOURCE` before rebuilding. Each value must be the service's exact
canonical origin without credentials, a path, query, fragment, or trailing slash.
Partial or invalid configuration disables authentication instead of using the
local default. HTTP is allowed only for debug builds and literal `localhost`,
`127.0.0.1`, or `[::1]` hosts. Remote services always require HTTPS.
Rust's `debug_assertions` setting controls the local defaults and HTTP exception.
Custom release builds that enable debug assertions also get this debug behavior.

Saved connections stay bound to their original issuer and resource. To sign out
of a connection from another service, rebuild with its original origins first.
Changing defaults does not move or rebind stored credentials.

For example, start the debug app against an approved remote development API:

```sh
ANTIBURN_CLOUD_ISSUER=https://api.example.test \
ANTIBURN_CLOUD_RESOURCE=https://api.example.test \
pnpm --filter @antiburn/desktop dev
```

Use the API origin, not the dashboard URL. Stop and restart the launcher to
change it.

Cargo defaults omit Cloud. Local `tauri build`,
`tauri dev --release`, and custom Cargo profiles do not receive the launcher's
debug feature selection. If you enable `cloud` in a build without debug
assertions, both origins default to `https://api.antiburn.com`. Set both
build-time origins to use a different HTTPS service.

### Rust shell checks

Run the full Rust checks from the repository root. These commands enable
Cloud and desktop analytics as in CI:

```bash
features=antiburn-cli/cloud,antiburn-cloud-capture/cloud,antiburn-cloud-sync/cloud,antiburn/analytics,antiburn/cloud
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --features "$features" -- -D warnings
cargo nextest run --locked --workspace --features "$features"
cargo test --locked --workspace --doc --features "$features"
```

To inspect analytics requests locally, start the print-only loopback collector
in [`docs/analytics.md`](../../docs/analytics.md#verifying-this-yourself), then
run:

```bash
ANTIBURN_ANALYTICS_URL=http://127.0.0.1:8787 \
ANTIBURN_ANALYTICS_OPERATOR="Local development" \
pnpm --filter @antiburn/desktop tauri dev \
  --features analytics --config src-tauri/tauri.debug.conf.json
```

Debug builds load the frontend from the Vite dev server, so `cargo` checks do
not need a built bundle. Release packaging embeds `apps/desktop/dist`.

The macOS-only [memory reporting runbook](../../docs/runbooks/memory-reporting.md)
documents the probe-enabled release measurement, Steve setup, and result
interpretation.

The [main-window validation runbook](../../docs/runbooks/main-window.md) covers
native lifecycle checks, opening latency, and hidden-window resource use.
The workspace checks include both `src-tauri/crates/main-window` and
`src-tauri/crates/anchored-window`.

`rusqlite` is compiled from bundled sources, so neither CI nor a checkout needs
a system SQLite.

## Debugging

### Provider and Burn Check diagnostics

The [Rust eval guide](src-tauri/eval/README.md) covers shared provider protocol
validation and isolated YAML replay. Use exact cases and a positive request
limit for authorized live replay. Captures retain synthetic inputs, answers,
errors, usage, and latency. Protocol success does not prove model quality or
native source support. Do not select every ignored test.

Use the [operator acceptance guide](../../docs/runbooks/burn-check-live-acceptance.md)
for bounded provider checks and native event probes. These manual checks are
separate from automated validation.

```sh
cargo nextest run --locked --offline -p antiburn --features cloud --test provider_validation
```

See [`docs/debugging.md`](../../docs/debugging.md) for development modes,
debug-profile isolation, developer tools, logs, fresh-install tests, sample
notifications, and the updater simulator.

## What keeps the app local

The Tauri content security policy limits renderer connections to the local app
and IPC. The Rust analytics module tests consent, endpoint injection, and the
payload schema. `cargo-deny` rejects known telemetry dependencies in the local
engine. Release and dependency checks run through the required CI gate.

YAML Burn Checks use the active System One connection, separate from analytics.
Hosted requests can incur charges. In **Settings → Checks → Model-based checks**,
turn **Run checks** off while configuring the connection. Choose **Add
connection**, enter its fields, and select **Add connection** in the dialog.
The first connection becomes selected without enabling checks. For another saved
connection, select **Use**, then enable **Run checks** when ready. **Edit** and
**Save** change its configuration without selecting another connection. Saving a
change to the selected connection updates that connection; turn checks off first
to avoid starting work with the saved change. A test sends synthetic input and
can incur charges. **Remove** deletes a saved connection, not its past results.
**Check files** and **Model usage** are accordions inside the card. **Check files** lists
actual container folders with file counts and a native open action. **Model
usage** shows recorded device-wide requests and estimated cost. See
[decision connections](../../docs/burn-check/authoring.md#decision-connections)
for required fields and capability limits.

If a connection operation needs recovery, use its explicit retry action. That
action remains available even when removal has already deleted the connection
row. Reading settings does not finish a pending operation. Keep typed changes
until recovery confirms completion or you choose to discard them.

Settings owns decision routing. A YAML decision `model` field is rejected as
unknown; the app does not rewrite the definition. Observed coding-agent model
fields remain source facts. A valid definition can wait for a compatible
connection without losing its source progress or accepted status.

Message windows can select admitted user text, completed public assistant text,
explicit tool calls, and terminal tool results. Source-specific proof controls
availability; a call and its result have separate identities. Complete response
cycles are available only from characterized Codex intervals and continuous
OpenCode V2 execution periods. Session events record an observation attachment or
120 seconds without observed source activity, not agent creation or measured work
time. New activity cancels unfinished idle work.

Cursor Desktop has a separate ordered snapshot tool-result route. Only its
characterized native inline main-session source with recorded header order,
exact bubble/call identities, and current ready cached evidence qualifies. It
does not supply separate public message/call, cycle, or session-observation
events. Cursor CLI and generic stores do not inherit the route. See the
[Cursor source contract](../../docs/session-coverage.md#cursor-desktop-yaml-tool-evidence).

Safe identity and order can allow partial optional fields or retained history.
Quality fields preserve those limits. A missing required expression value can
make one candidate not assessable without blocking later events. User-slot text can include extension/API input;
it is not proof of human approval. OpenCode synthetic parts are excluded, mixed
messages retain real user text, and generated-only replacements leave request
history partial. Unknown delivery does not
permit an automatic resend. Explicit success covers assessed work, not a repaired
or clean whole session. See the [Burn Checks guide](../../docs/burn-check/README.md).

The source and result limits are in
[`session-coverage.md`](../../docs/session-coverage.md) and
[`check-coverage.md`](../../docs/check-coverage.md).

Burn Check remediation stays local. After a separate review and confirmation,
each Auto Fix changes one winning control. It uses the global or user control
for inherited values and a project control only for an exact explicit project
setting or resource. It never creates project config or batches scalar layers.
The approved missing-file exception creates global Claude Code settings only
for an eligible optional built-in tool. Findings that share one global target
across projects are grouped, and every project context is revalidated. Model and
reasoning targets remain pinned to publication attribution. Claude fast mode
writes `false`. Before replacing an existing config file, Auto Fix leaves its
exact prior content in a sibling `.bak` file. Each explicit Copy prepares fresh
text from current data, including retries after clipboard failure. It provides
a bounded inspection fallback for incomplete selections or oversized combined
text. Existing watches and
full watch capacity do not block valid text; Copy does not rearm attempts or
prove verification or savings. See the
[remediation guide](../../docs/remediation.md) for supported agents, safety
checks, recovery, bounds, and privacy.

## Shell behavior

See [Desktop window renderer lifecycle](../../docs/window-renderer-lifecycle.md)
for the shared readiness handshake, startup prewarm, popover eviction,
Settings teardown, and the memory rules behind those policies.

- **Main window.** After you finish the introduction, opening Antiburn
  brings up the main window.
  It uses native window controls and participates in application switching.
  Closing hides it while monitoring continues, except on Windows and Linux
  when the system-tray icon is hidden; closing then exits. Opening it again
  reuses the renderer. On macOS, switching away and Command-Tabbing back restores a main
  window that was closed or minimized earlier. Restoration uses the native
  unminimize operation. Tray interactions and login startup stay quiet.
  The initial content size is
  1100×600 logical pixels with a normal minimum of 1000×560. The initial outer
  frame is capped at 85% of each usable display dimension. Saved user sizes
  retain their dimensions within the available work area. The navigation shell
  uses a persistent 220px sidebar with dense desktop rows. Sessions opens by
  default and shows the session list and selected detail. The
  sidebar Settings action opens the existing Settings window. Command+,
  (Control+, on Windows and Linux) opens it from the main window and popover;
  see the [main-window validation runbook](../../docs/runbooks/main-window.md).
- **Tray item.** Primary click toggles the popover. Secondary click opens a
  menu with Open antiburn, Pin Window, Settings, and Quit. Native application
  menus also provide Quit. On macOS, the antiburn application menu provides
  Settings... with Command+,. Explicit Quit stops the application. Closing the
  main window does not exit unless the system-tray icon is hidden on Windows
  or Linux. On macOS the
  item stays highlighted for as long as the popover is open: the system's own
  highlight is momentary and lets go on mouse-up, so the shell drives it, and
  clears it again on every path that puts the popover away.
  The dot mark also shows the lowest remaining displayable provider allowance:
  bright dots remain and depleted dots stay dim. It starts full on launch,
  then moves to the cached reading without opening a provider connection.
  Unknown or disabled live usage keeps the ordinary full mark. General settings
  can hide this item immediately. Hiding it also unpins and closes its popover.
- **Popover.** 380pt wide, frameless, always on top, hidden from the taskbar.
  It is created on demand and anchored under its menu-bar item on each
  open, flipping above the item and clamping to the display when there is no
  room below. On macOS it follows the reader to every Space, including a
  full-screen Space. Hover previews use a passive companion panel with the same
  Space behavior. Their native `NSPanel` and `WKWebView` are created directly,
  without Wry or window-class conversion. Preview creation and presentation
  preserve the active application and keyboard recipient. The popover hides
  when it loses focus, when Escape is pressed, on a second click of the menu-bar
  item, and — on macOS —
  on a click anywhere outside the app, which catches the Finder desktop:
  clicking it makes no window key, so no focus change is reported at all.
- **Pin.** The tray menu's first item suspends all four of those dismissals,
  and reads Unpin Window while it does. The state is in memory only: a pin
  means "keep this on screen while I work", and a relaunch ends that work.
  Pinning also re-shows the popover, because opening the tray menu is what
  took focus away from it in the first place.
- **Startup.** Opening Antiburn shows the introduction until you finish it.
  Later launches open Sessions. Login launch runs in the background.
  Start at login defaults on in packaged builds; saved opt-outs remain respected,
  and development builds never register a login item. Provider usage still requires
  an explicit action in Settings → Usage.
- **Settings.** An ordinary decorated window, created on demand and destroyed
  on close. A source list on the left, one pane on the right; ordinary preference
  controls write through immediately. Decision-provider drafts save explicitly;
  **Use** selects a saved connection. Saving an inactive connection preserves
  selection. Testing does not save or select a draft.
  General → Application controls the menu-bar or system-tray icon. macOS also
  controls Dock visibility and always keeps at least one entry point visible.
  Windows and Linux keep the ordinary application launcher as their recovery
  route when the system-tray icon is hidden. Closing the main window then exits
  the app instead of leaving an invisible resident process.
- **Popover lifetime.** Normal startup prewarms one hidden renderer.
  After it becomes ready, the handoff renderer stays warm for up to 60
  seconds. The first reveal consumes that lease; later dismissals hide the
  resident renderer without scheduling destruction.
- **Local store.** One SQLite database under the app data directory
  (`ai.antiburn.desktop`, or `ai.antiburn.desktop.debug` for a development
  build — see above) holds preferences, scan roots, and the local session data
  needed for visibility and analysis. That data may include content copied
  from a transcript, but remains on the device; the agent's source transcript
  is never modified or deleted. Migrations are embedded and versioned by the
  `user_version` pragma.
- **Scanning.** A single background task refreshes what the app knows: once at
  launch, unless discovery is paused, shortly after a watched transcript
  changes, every five minutes as a reconciliation fallback, and on demand. A metadata poll
  checks active native file sessions every five seconds and waits fifteen
  seconds when none are active. It detects writes that produce no watcher event.
  Watcher and metadata-poll refreshes
  target the affected sessions or agents. A full pass over unchanged sources
  costs stat calls, not transcript reads. Passes never overlap and are bounded.
  CPU, memory, and disk I/O are product constraints: background work must be no
  more frequent or intensive than the visible feature requires. See the policy
  at the top of `src-tauri/src/scan/mod.rs`.
- **Notifications.** Five kinds, all posted by the shell and never by the webview
  (which is granted no notification permission): an automatic update, a failed
  scan, low disk space, a crossed usage milestone, and the settings pane's own
  test. The test bypasses the master switch because it follows a direct action. Other
  kinds use the master preference and their own gate, and nothing repeats. See
  the policy at the top of
  `src-tauri/src/notifications.rs`. Delivery is Antiburn's own always-on-top
  window rather than the platform's notification centre: the `antiburn-nudge`
  crate under `src-tauri/crates/nudge/`, applied at the seam in
  `src-tauri/src/nudges.rs`. Nothing about a notification leaves the machine.
  Usage milestones default to every 10% and compare limit consumed with the
  share of the current limit window that has elapsed. Settings offers every 5%
  step when a reader wants different milestones. Every successful live reading
  checks for a crossing, and the hidden background monitor checks at most every
  five minutes. A notification names the crossed milestone separately from the
  provider's current percentage when usage moves past it between readings.
- **Attention.** The popover shows a banner above the activity list when a
  repository cannot be read (which opens Settings at Sources) or when the local
  database rejects a write (which retries with a scan). Both are derived from
  shell-reported signals in `src/lib/attention.ts`; there is no speculative
  banner kind.
- **Theme.** Follows the operating system through `color-scheme` and Tailwind's
  `prefers-color-scheme` dark variant.
- **macOS.** The app starts with regular activation and a Dock icon. General
  settings can hide the Dock immediately when the menu-bar icon remains
  visible. A delayed state-aware retry covers macOS transitions that happen
  within one second of showing the Dock icon.

Settings and native macOS hover previews have dedicated HTML and
TypeScript entries. The resident shell uses URL fragments for the nudge and overlay, with the popover
as its default. Each window owns one surface until the shell releases it.

## CLI runtime

The `dev` command and the macOS `dev:bundle` command build the host CLI payload.
Their `:cli` aliases do the same work. The debug app stages it automatically.
On macOS, it also installs `antiburn-debug` in `~/.agents/skills` and
`~/.claude/skills`. The macOS release app installs `antiburn` in both locations.
Settings → CLI → Technical details → Repair retries setup.

Distribution builds package and automatically stage a durable per-user `antiburn-cli`.
Settings → CLI reports runtime status and offers Test, Repair, and a copyable
location under Technical details. On macOS and Linux, Desktop installs `antiburn`
for distribution builds and `antiburn-dev` for debug builds. It appends
`~/.local/bin` to supported shell profiles when needed. See the
[CLI ownership and acceptance contract](../../docs/cli-installation.md).

## Known gaps

These build-level limits affect desktop development:

- On macOS, Wry 0.55.1 activates the application during webview creation even
  when the window requests `focused(false)`. Other Tauri-created surfaces,
  including a cold popover, retain this upstream limitation. macOS hover
  previews bypass Wry and create their nonactivating panel and WebKit view
  directly. Wry remains an official crates.io transitive dependency.
- The popover is opaque and square-cornered. Rounded, translucent chrome needs
  `macOSPrivateApi` plus transparent-window support, and arrives with the
  design system.
- The updater plugin is registered in release builds only, so development
  performs no update checks or downloads.
- `bundle.createUpdaterArtifacts` is `true`, which means a **bundle** build
  signs its updater artifact and therefore needs `TAURI_SIGNING_PRIVATE_KEY` in
  the environment. Nothing in CI or the everyday `cargo`/`pnpm` checks bundles,
  so this only affects running `tauri build` by hand; `dev:bundle` already turns
  the artifact off through the debug config, and a release-profile bundle
  without a key needs `--config '{"bundle":{"createUpdaterArtifacts":false}}'`.
- Launch at login is applied only by builds carrying the Cargo `distribution`
  feature, which CI sets for packaged releases. macOS 13+ uses the system's
  main-app service, Windows uses the per-user Run key, and Linux writes an
  escaped Desktop Entry. New installs default it on without asking; General
  reflects the same preference, and development runs — including
  `cargo run --locked --release -p antiburn --features cloud` — never change the machine's login items.
- Agent icons use three tiers, in `src/lib/agentIcon.tsx`: a brand mark for
  agents with a recorded vendor logo, a letter tile for known agents without
  one, and a neutral surface glyph only for `generic-agent`. Original
  per-agent artwork beyond vendor marks is a later stream.

### Main window feature boundary

`MainWindowView` registers sections with a renderer that receives an `active` flag. Unvisited
sections do not mount; visited sections stay mounted while hidden. Future feature adapters
must combine this flag with window visibility before doing presentation work.

`MainWindowLayout` supplies the persistent sidebar and workspace. `CollectionDetailPane`
supplies independent collection/detail viewports and selection by stable item ID. Features
provide `items` and `renderDetail`; an optional `renderCollection` slot receives `selectedId`,
`select`, and `openDetail` and owns its viewport. The default list supports keyboard selection
and Enter-to-detail-region focus. Controlled `selection` and `onSelectionChange` let a feature
own navigation history. `detailOwnsViewport` embeds a view with an existing scroll container.

Sessions uses `MainActivitySession`, an independent external store. Its list subscription loads
the shared session index while the main window is visible. Sessions and the Agents page
consume one bounded list and one refresh lifecycle. It coalesces shell events
and rejects stale responses. The detail subscription loads cached usage for the visible Sessions
surface and loads quota and analysis only for the selected subject. Native `main:visibility-changed` events and the initial
`get_main_window_visible` snapshot suspend list and detail work on hide or minimize; blur does
not suspend it. Section inactivity suspends detail work while the visible main-window list
continues to refresh. Resume reconciles the list and any active detail data. This adds no
scanner or provider polling.

`SessionList` accepts opt-in `selectedKey`, `onSelect`, `onOpenDetail`, and `active` props.
`SessionPane` accepts `embedded` and `active`; embedded confirmation does not hold the popover.
Shared subject identity and analysis loading live in `lib/sessionSubject.ts`. Existing
menu-bar callers retain their defaults. Session removal reports a typed lifecycle
observation; the projection bridge emits `session:index-changed` with cause
`removed` so both windows refresh their local views. See the
[session lifecycle contract](../../docs/session-lifecycle-events.md).

Burn checks uses `BurnChecksSession`, a second independent external store. It owns a distinct
Checks report consumer, combines section activity with main-window visibility, and loads target
details only for opened checks. It coalesces refreshes, rejects stale results, and keeps prior data
after a refresh error. Its snapshot subscription reports bounded visible-state and outcome
analytics. Actions report only reviewed closed outcomes. They never report work data, target values,
paths, identifiers, exact tokens, or exact costs.

## Bundled promotions

See the [promotion authoring guide](docs/promotions.md) for the YAML schema,
actions, media rules, display lifecycle, analytics, and verification workflow.

Promotions appear automatically. An optional YAML `sidebar` block supplies a
mini panel above the usage controls. The generic launcher shows one audience-matching,
non-development promotion: highest priority first, then ascending promotion ID.
Card copy, optional badge/link label, icon, priority, and audience come from YAML.
The optional `icon` string accepts `megaphone` (the default), `team` (the team
workspace icon), `team-avatars` (two bundled portraits), or an existing agent slug.
Artwork and audience are independent. Audiences support everyone or any specified
detected agent. Clicking opens the enclosing promotion by ID.
Definitions without `sidebar` create no card. A future eligible promo with higher
priority replaces the current card without React changes. Sidebar selection does
not change automatic announcement selection or timing.

The antiburn for teams card appears in local-only builds and uses the team
workspace icon. Cloud-enabled builds, including official releases, exclude
both the card and the automatic announcement.
Claude Mod stays available for future updates as a development-only definition.

Pointer opening grows the panel from its bottom-left corner over 180ms; keyboard
opening is immediate. Reduced motion uses a 100ms fade.
A configured badge remains visible for as long as the promo card is available. Activation history is still saved separately under
`antiburn.promotions.launcher-opened.v1`; it does not control the badge.
The launcher stays available after activation and does not wait for setup. The X
on the sidebar card hides the campaign and its future revisions for that profile.
**What’s new** is reserved for a future recent-changes panel. Add each promotion in `src/promotions/<id>/promo.yaml` with relative assets in that
folder. The Vite catalog validates the YAML and imports media as hashed assets.
The Teams definition shows local-only targeting. The archived Claude Mod definition provides a setup example.

Definitions support plain-text content, gauge, clock, file-search, folder-check, and cloud-check feature icons, image media,
copyable commands, screen navigation, HTTPS links, and the Settings Usage destination.
WebP and GIF sources require still posters. Posters must be still PNG, JPEG, GIF,
or WebP files; they appear for reduced motion or an image load failure. Animated
images keep their playback state across window focus changes. The optional `media.light` object
overrides `kind`, `src`, and `poster` in light mode; the base media remains the
dark-mode and legacy fallback. Each WebP or GIF variant requires its own poster.
Theme changes select the source and poster together and reset media failure state.
Both Teams themes use a looping 640 × 300 WebP and a matching still poster of the answer.
Both Claude Mod themes use label-free animated WebPs at 800 × 416 with matching
PNG posters. No command executes.

Automatic display requires foreground visibility and the promotion's own eligibility.
There is no setup completion delay. Seen history
is local and keyed by ID and revision; increment the revision only when the
promotion should announce again. An ignored, generated dummy exercises different
content, a static image, and an app action. Its YAML and assets are never committed and are excluded from
production builds. Tests generate the local fixture from a synthetic factory. The component tests exercise its manual catalog and app action; the visual tests exercise automatic display.

Run the focused browser checks from `apps/desktop` with
`node node_modules/@playwright/test/cli.js test --config tests/visual/promotions.config.ts`.

To repeat automatic display, use a fresh synthetic browser fixture or an
isolated desktop profile. App updates preserve history. Increment `revision`
in the YAML to make a new announcement eligible for users who have seen an
earlier revision and still receive the campaign.

### Promotion analytics

The Teams definition opts into a registered campaign.

```yaml
analytics:
  campaign: antiburn_cloud
```

Omit `analytics` to disable promotion events. `campaign` accepts only
`antiburn_cloud` and `claude_mod` in schema version 1. The validator rejects unknown campaigns,
event names, and tracking properties. Development-only fixtures emit nothing,
even when they include an analytics block. The generated dummy YAML and media
live under the ignored `.agent-artifacts/promotions/` directory; they are not
product definitions and are not committed or imported by production builds.

The shared renderer owns interaction timing. The closed event is
`antiburn.promotion_interaction`. Its existing `detail` field identifies the
registered campaign; `label` contains one of:

| Label                  | Trigger                                      |
| ---------------------- | -------------------------------------------- |
| `announcement_viewed`  | The announcement is actually presented.      |
| `setup_viewed`         | The setup screen is actually presented.      |
| `primary_activated`    | The primary action completes successfully.   |
| `learn_more_activated` | The secondary action completes successfully. |
| `command_copied`       | The clipboard write succeeds.                |
| `dismissed`            | The reader closes the panel.                 |
| `launcher_dismissed`   | The profile saves a new sidebar dismissal.   |

Each screen view is counted at most once per opening. Each action label is counted at most once per opening after a successful
activation. `origin` preserves how the opening began:
`automatic` or `user`, including after navigation to setup. Hidden or blocked
screens do not report views. Failed clipboard/link actions do not report
success. Async actions retain their original campaign and opening origin.
Copying an install command does not prove installation or activation.
Sidebar dismissal has `user` origin and counts once per saved campaign retirement.

For Teams, `primary_activated` means the browser accepted **Start for free**.
`learn_more_activated` records the same outcome for **How it works**. The
[signup URL](docs/promotions.md#actions) includes fixed attribution parameters.
Only the signup service can confirm registration.

All events pass through the existing consent/configuration gate. YAML content,
promotion IDs, revisions, URLs, command text, asset paths, and work data are not
sent. Rust accepts only the registered campaign, listed actions, and origins.
The complete payload and measurement contract lives in
[analytics](../../docs/analytics.md) and
[analytics measurement](../../docs/analytics-measurement.md).

To register another campaign, update the shared YAML and IPC campaign type,
validator, Rust campaign enum and fixed wire mapping, tests, and measurement
documentation together. Do not add arbitrary YAML event names or free-form
tracking properties. The shared link validator and native opener permit the
Antiburn GitHub repository, `https://antiburn.com/for/teams/` and the exact Teams signup link.
Update both when a destination changes.

### Cloud Dev previews

Debug builds also include **Reset onboarding** in the menu-bar icon's context menu. It restarts the full desktop onboarding flow at Welcome, replacing an open onboarding window. Sessions, preferences, and Cloud account state are preserved.

Builds with the explicit `cloud` feature and debug assertions include **Cloud Dev** in the menu-bar icon's context menu and macOS **View → Cloud Dev**. The standard desktop dev launchers select this feature. Builds without `cloud` or debug assertions omit the menu. **Full Walkthrough** opens a separate preview window with an example account and folders. Connecting simulates a callback after a short wait. Select **Continue to folders** after sign-in. The preview does not connect to a service or upload native content. **Done** closes it. Back from sign-in restarts the walkthrough.

**Choose Folders** opens a picker with an example Personal workspace. The other entries open auth recovery, folder and agent-readiness states directly. Dedicated sync progress and recovery screens are not part of onboarding. Completion entries show local completion with each agent-readiness state. Reopening any menu entry resets that preview.

The window is titled **Cloud Dev — Simulated**. It never opens GitHub, reads credentials, scans folders, uploads sessions, saves onboarding progress or emits Cloud analytics. Learn more is also simulated in this window. Use the information screen in a local-only build to test the Cloud page link. Official releases do not include the submenu.

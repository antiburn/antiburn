# Changelog

These notes cover Antiburn Desktop and its bundled CLI. The
[local engine](crates/antiburn-local/CHANGELOG.md) has its own releases.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and
versions follow [semantic versioning](https://semver.org/spec/v2.0.0.html).

The [release workflow](docs/runbooks/release.md) uses each version's notes
in the app's update prompt. Each `antiburn-v*` tag needs a matching section.

## [Unreleased]

### Added

- Desktop now supports a link that opens its sign-in screen. The web
  dashboard can use it to show you where to sign in. The link never signs
  you in or uploads your sessions on its own.

## [0.15.0] - 2026-12-22

### Added

- You can now find saved Pi and Cursor CLI subagent sessions in Desktop.
  When you sync an approved folder, Antiburn links each subagent to the
  session that started it when it can verify the connection.
- Desktop now supports a link that opens its sign-in screen. The web
  dashboard can use it to show you where to sign in. The link never signs
  you in or uploads anything on its own.

### Changed

- Desktop uses less CPU when checking your session history for changes.
- During a scan, Desktop distinguishes sessions it keeps from files it skips.
- Sync reuses connections when checking Team access. Settings shows how many
  sessions have uploaded, how many are left and how much data remains.
- Recent activity now reflects work that Claude Code subagents do after
  the main session goes quiet.
- Settings is shorter and easier to scan. Theme and interface size are now
  in **General**, the CLI is in **Agents**, and all local data controls are
  in **Privacy**. **Agents** lists the agents Antiburn finds, plus any that
  are off or need action.

### Fixed

- Signing in with GitHub no longer fails when your browser opens a spare
  connection to Desktop. The page you return to now says whether sign-in
  was approved, canceled or needs another try.
- Sync now checks beyond the first 512 session stores. If Desktop cannot
  verify access to a store, it shows that the check is incomplete.
- Burn checks show the last result while a session changes. They now
  recognize Codex reasoning updates and more OpenCode tool calls.
- Desktop shows titles for Claude Code commands and Antigravity requests
  that previously showed only a session ID.
- Fixed activity dates for large Claude Code sessions. Antigravity tool
  results now keep other pending calls separate.
- Fixed a bug that could cause Desktop to miss edits after an interrupted
  session scan.
- If an upload gets stuck, **Sync now** can retry checking its status or
  canceling it. Your sync settings stay the same.
- If you sign in to Antiburn Cloud, you should be asked to sign in again
  less often. When your computer sleeps or your internet drops, Desktop
  now reconnects on its own. If you switch to an older version while it
  is still reconnecting, you can't sign in there. Return to this version
  and let it reconnect first.

### Removed

- On macOS, Desktop no longer checks free disk space, shows it in the menu
  bar, or sends low disk space warnings. Desktop still reports failed saves.
- Settings no longer has **Sound** or **Show every skill and MCP**. Sound
  only played with the test notification, and the other had no effect.

## [0.14.0] - 2026-12-15

Desktop now keeps saved sessions and analysis locally for **30 days after
their last activity**. Your agents' original transcripts stay on disk.

### Added

- Search sessions across your computers in a personal cloud workspace. Share
  project sessions in a team workspace so teammates can see which fixes you tried.
- On Windows, macOS, and Linux, sign in with GitHub in **Settings > Sessions**
  and choose a workspace for each folder. Desktop uploads full sessions only
  after you approve a folder. Sync includes eligible sessions active in the
  past 30 days and new activity. Other checkouts with the same verified Git
  origin can also match. You can still work locally without an account.
- Search conversation text with the bundled CLI. Keep Desktop running and
  signed in, then try `antiburn search "invoice retry" --source cloud`.
  On Windows, find the CLI in **Settings > CLI > Technical details**. Open
  PowerShell in that folder and use `.\antiburn-cli.exe` instead of `antiburn`.
- Find Kiro Crew sessions alongside Kiro IDE and CLI sessions.

### Changed

- Session cost estimates now use the rates for your model's speed tier and
  request length. Desktop and the CLI include offline prices. Desktop updates
  prices automatically.
- Burn Checks now explain which session details are missing when a check
  cannot run.

### Fixed

- Desktop uses less CPU when scanning Claude transcripts and recovering
  missing Claude Desktop sessions. It stays responsive during scans and updates.
- Select **Done** to open Sessions without waiting for a scan to finish.
  If a scan blocks folder approval during setup, Desktop retries automatically.
- Desktop keeps the last OpenCode V2 analysis visible during a refresh.
- Reopening an OpenCode V2 session now shows saved session and subagent
  costs, including fractional amounts.

## [0.13.0] - 2026-12-02

### Added

- Manage where Antiburn looks for sessions in **Session folders**. Add folders and
  turn scanning on or off for individual folders, including linked Git worktrees.

### Fixed

- Reduce background CPU use when scanning Claude transcripts and recovering
  missing Claude Desktop sessions.
- Keep the app responsive during background scans and while installing updates.

## [0.12.1] - 2026-11-27

### Added

- Search locally indexed sessions from the command line with `antiburn search`.
- Read supported local session transcripts with `antiburn get`. Use `--json`
  for structured output.
- On macOS, Antiburn installs its Claude Code skill alongside the bundled CLI.
- Right-click the HUD to reveal the **Hide HUD** button.

### Changed

- Browse older sessions by scrolling. The Sessions view loads more entries
  as you reach the end of the list.
- Onboarding now shows a Cloud step after Checks. In the standard desktop app,
  **Learn more** opens the Cloud waitlist and **Done** opens Sessions.

### Fixed

- Reduce CPU spikes during the first session scan and keep Sessions responsive
  while background work updates the local database.
- Retry interrupted Insights evidence work so session details can recover
  when evidence becomes available.
- Linux AppImages preserve the integrity of the bundled CLI so Antiburn can
  install it on first launch.
- On macOS and Linux, CLI Repair restores Antiburn-managed links and preserves
  unrelated entries.

### Removed

- Removed SSH remote host syncing, host settings, and Source filters. Upgrade
  cleanup removes previously synced SSH sessions and their local cached copies.
  Local and WSL sessions, preferences, and remote originals are unchanged.

### Security

- Update the URL dependency to address an unbounded recursion vulnerability.

## [0.12.0] - 2026-11-27

### Added

- Search locally indexed sessions from the command line with `antiburn search`.
- On macOS, Antiburn installs its Claude Code skill alongside the bundled CLI.
- Right-click the HUD to reveal the **Hide HUD** button.

### Changed

- Browse older sessions by scrolling. The Sessions view loads more entries
  as you reach the end of the list.

### Fixed

- Reduce CPU spikes during the first session scan and keep Sessions responsive
  while background work updates the local database.
- Retry interrupted Insights evidence work so session details can recover
  when evidence becomes available.

### Removed

- Removed SSH remote host syncing, host settings, and Source filters. Upgrade
  cleanup removes previously synced SSH sessions and their local cached copies.
  Local and WSL sessions, preferences, and remote originals are unchanged.

## [0.11.2] - 2026-11-19

### Changed

- Analytics installation IDs no longer change every 30 days. Your current ID
  and queued events are kept on upgrade, so analytics can group activity from
  one installation over longer periods. Turning analytics off still deletes
  the local ID and unsent events; turning it back on starts a new ID.

### Fixed

- On Linux, onboarding examples load instead of showing “The example could not
  load. You can continue.”
- Reclaim unused local database space and keep its write-ahead log from
  growing indefinitely.
- Decode numeric model answers and saved savings correctly when precise JSON
  number handling is enabled.

## [0.11.1] - 2026-11-16

### Changed

- Antiburn opens to Sessions by default. First-run setup helps you find and
  scan local sessions. You can skip Cloud setup when it’s offered.
- On macOS, available transcripts can appear in Sessions while you decide
  whether to grant access to a protected project folder. Grant access to see
  its Git and project details.

### Added

- See live usage for supported accounts and pin the plan limits you want to
  keep visible in the sidebar.
- The desktop app sets up the bundled Antiburn CLI automatically. In Settings,
  you can test or repair the CLI and manage integrations for supported coding
  agents.
- Write your own Burn Checks in YAML. Configure a supported connection and
  enable **Run checks**. A check can apply local rules or ask a model a
  question. The YAML format is experimental (`v1-alpha`) and may change.
- Browse stored sessions from OpenCode 2.0.32. Live Burn Checks require a
  registered local OpenCode service with the session database open.

### Removed

- YAML Burn Checks replace the fixed Ignored Instructions, Over-exploring,
  Scope Creep, and Skill Opportunities checks. Add YAML definitions to run
  replacements. Past results for those four checks are cleared on upgrade.

### Fixed

- When Codex leaves duplicate copies of a transcript, Antiburn analyzes the
  copy it found when it indexed the session.

## [0.10.0] - 2026-10-14

### Added

- Native Windows 11 ARM64 builds. The PowerShell installer selects the ARM64
  package, including when PowerShell runs under emulation, and the app receives
  native ARM64 updates.
- A Memories view for Claude Code auto-memory. Review memory files by project,
  see their recent use, archive or restore them, and open a memory from the
  session that used it.
- Claude Desktop Cowork transcripts are discovered as sessions.
- Burn Checks assess ignored instructions, scope creep, over-exploration, and
  skill opportunities against session context. Choose Jev, Ollama, Cloudflare,
  or a custom provider, and enable or disable each check.
- Session details show recorded tool calls. OMP startup skill listings and
  recorded skill reads now contribute to skill context and use.
- The Overview is the first-run experience. It finds your coding agents,
  reads the last 30 days of sessions, and runs Burn Checks, with real
  progress at each step, then shows the fixes it found. The separate setup
  window is gone.
- After the first run, antiburn reads your older sessions in the
  background, as far back as Keep session data allows. The Sessions count
  on the Overview climbs as it reads them.

### Changed

- Settings for agents, sessions, and Burn Checks now live in the Overview's
  progress steps: open Agents, Sessions, or Checks to change them. Settings
  no longer has Sources or Checks panes, and Settings search still finds
  every moved control.
- The Agents list shows how many places antiburn looked for each agent's
  sessions, and lists them on demand.
- Claude usage recognizes Claude Desktop installations from Windows MSIX and
  Linux packages, and explains when only Claude Desktop is installed.
- Scanning is split into Recent sessions (the last 30 days, checked every
  5 minutes) and Older sessions (read once after setup), each with its own
  status.

### Fixed

- Sessions no longer disappear when Git cannot run. On macOS, `git` stops
  working after an Xcode update until you accept the new Xcode license, and
  antiburn used to treat every session as outside a repository and remove it
  from the list. antiburn now keeps the sessions it already has, waits for Git
  to work again, and records the Git error in its log.
- The Agents list shows "Not found" instead of a switch for an agent antiburn
  has not detected. Every agent is on by default. Agents that an older setup
  switched off because they had no sessions, and that still have none, are on
  again.
- Clear local index no longer corrupts sessions that were being checked when
  you cleared it. A check that started before the clear could count a
  session's turns twice, or leave it with no turns at all.
- Codex sessions on retired models, such as `gpt-5-codex` and
  `gpt-5.1-codex-max`, now show a cost. The price catalog no longer lists them
  under OpenAI, so antiburn uses the price that most resellers agree on. Those
  sessions also count toward learning your plan limits.

## [0.9.0] - 2026-09-29

This release also contains the changes from 0.8.0 and 0.8.1, which were tagged
but not published.

### Added

- Settings → Sources and onboarding have an "Include folders without git"
  switch. Turn it on to keep sessions started in a folder that isn't a
  repository. It is off by default. A session started in a folder that holds
  several repos is now filed under the repo it worked in, instead of being
  dropped.
- Remote sessions: add up to eight Linux computers over SSH in Settings →
  Sources, and their Claude Code and Codex sessions appear next to your local
  ones. Sync by hand or on a schedule, and pick hosts with the Source filter.
  Copied sessions stay available offline. Turning a host off stops syncing but
  keeps the sessions it already copied. Rows and details show which host a
  session came from.
- Sessions filters now combine. Pick several agents, then narrow by check
  result (Failed or Passed) and spend (High cost, or $1 or more). The menu
  stays open while you choose.
- Oh My Pi (`omp`) sessions under `~/.omp/agent/sessions` are discovered as
  their own agent. Depth, thinking, and old-model findings can appear; other
  journal types fail closed, and this version cannot report a clean Burn Check
  result.

### Fixed

- The "No repositories found" message in Settings → Sources is centered in its
  card instead of being cut off at the top.
- Claude usage no longer says you are signed out while Claude Code is still
  signed in. When antiburn is opened from Finder it now finds the `claude`
  command in the usual install places to refresh an expired sign-in.
- The popover and main window now show the same message when a Claude usage
  check fails: "Couldn't update Claude usage", with the time of the last good
  reading.
- Session contributions to a limit no longer add up to more than the
  provider's reading. Spend is matched to the time each turn happened, the
  session card and Limits chart use the same period edges, and the session
  card drops its confidence column.
- Sessions no longer stay marked active for hours after the computer sleeps.
- Cache warnings now need a real cache miss after an idle break, so short
  misses that recover on their own no longer raise one. Aborted Pi attempts
  no longer count as too much thinking. Copied fix prompts keep their full
  layout, and you can copy the same prompt again.
- The menu bar icon keeps at least one column lit while any allowance
  remains, and goes fully dim only at 100% used.
- The Windows install command no longer fails when many installs share one
  network address. It finds the latest release through the GitHub release page,
  as the macOS and Linux installer does, instead of the rate-limited GitHub API.

## [0.7.3] - 2026-09-23

### Added

- Limits has a dedicated workspace for provider and account lanes, five-hour
  and weekly windows, model-scoped limits, burn-up charts, and estimated
  session contributions to a limit. An account, lane, and range jump bar
  selects the view, the chart opens on the last three windows and colors
  sessions by spend, and a range that predates a lane's first reading is
  shown as disabled instead of empty.
- The main window has its own toolbar with Back, Forward, and Search on
  macOS, Windows, and Linux. Back and Forward (Cmd+[ and Cmd+] on macOS,
  Alt+Left and Alt+Right elsewhere) step through view, session, and check
  history. Search (Cmd+K or Ctrl+K) finds views, agent session filters,
  Settings controls, and checks by name, and opens a Settings result focused
  on its control without changing its value.
- Settings → Appearance has an "Interface size" control (90% to 200%, 100%
  by default) that scales text and controls across the main window,
  Settings, onboarding, popover, HUD, and notifications, and is remembered
  across launches. Zoom In, Zoom Out, and Actual Size (Cmd or Ctrl with
  plus, minus, and 0) work throughout the app.
- Overview shows usage in one unit at a time: Cost, or Subscription, which
  reports each provider account's average subscription utilization, time
  lost to limit hits, and a 30-day utilization chart that marks days with a
  refusal. Each figure explains how it is made in a tooltip. Live provider
  meters float in a card at the top right of the main window, visible from
  every view.
- Settings → Usage has a "Your working week" control (5, 6, or 7 days). It
  shapes the pace marker, runway, and milestone tone for weekly limit
  windows on the popover bar, Usage view, and HUD.
- On macOS, the HUD can dock to a display edge. On a Mac with a notch, it can
  sit in the notch and expand on hover or wake. Its live token map shows
  active sessions, work modes, spend rate, and reset timing; it is off by
  default and turns on with "Show what live sessions are doing" in
  Settings → Usage.
- Session analysis now covers more local agent sources and formats,
  including AMP thread exports, Devin Local sessions, older Pi session
  headers, and fuller Cursor, OpenCode, and Antigravity records, with partial
  check results shown when a source cannot prove a clean result.
- Burn Checks show whether a check is failing, passed, or awaiting
  verification, and label an estimated burn figure as an estimate. Fix
  prompts can now be copied for Cursor, Copilot, Cline, Kiro, Amp, and
  Windsurf sessions, grouped across several targets at once.

### Changed

- Provider meters share readings across sessions, while model-scoped
  activity follows the recorded provider route.
- Live meter sweeps, HUD animation, and session activity refreshes follow the
  same lifecycle state across the main window, popover, floating HUD, docked
  HUD, and Mac notch island.
- Overview, the sidebar filters, and Sessions share one live session list,
  so Overview shows current session counts without a visit to Sessions.
- Snoozed Burn Checks are excluded from totals, filters, prompts, and
  savings, and savings count only the current fix cycle.
- Overview and Limits charts use the same blue as the session Cost chart,
  and the large headline figures use a neutral charcoal in the light theme
  and soft white in the dark theme.

### Fixed

- On Linux Wayland sessions whose environment carries `GDK_BACKEND=wayland`
  (or a wayland-first list such as `wayland,x11`), the popover opened in the
  middle of the screen instead of under the tray icon. antiburn now runs
  through XWayland there and anchors correctly; set
  `ANTIBURN_GDK_BACKEND=wayland` to keep a native Wayland run instead.
- On a native Wayland run (`ANTIBURN_GDK_BACKEND=wayland`, or a session
  without an X server), the title-bar Close and Minimize buttons of the main,
  Settings, and setup windows did nothing. They work now.
- HUD placement and dragging stay correct across display changes, refreshes,
  and main-window interactions.
- Check states and resource details stay clear across the main window,
  popover, and HUD, including incomplete, snoozed, and awaiting-verification
  checks.
- The first click of "Copy fix prompt" works on checks with many targets,
  such as Unused Skills, instead of needing a second click.
- Overview session titles and model names stay on one line, and the
  active-session shimmer and fork indicator no longer disappear.
- Overview loads and stays responsive while sessions are analyzed after
  launch. Its charts no longer wait behind that work, and redraws are held
  and batched instead of firing as each session finishes.
- Overview no longer flashes the wrong usage unit while its data loads, and
  a live update can no longer be overwritten by an older read that finishes
  after it.
- The Limits chart aligns with the surrounding content, and every session
  above the share threshold is listed instead of stopping at forty.
- Long-running sessions whose file changes the file watcher misses are
  picked up by a periodic check, so they stay current.

## [0.6.2] - 2026-09-17

### Added

- The session detail Cost tab shows how the estimated cost grew over the
  session, split by input, output, cache read, and cache write, with
  compaction and cache rehydration marks.
- The Cost tab now groups unused skills, MCP servers, and built-in tools in a
  collapsed card, with replay cost and share details for each resource.
- Burn Check remediation status persists across launches and clearly shows
  when a fix is awaiting verification, verified, or unverifiable.
- Overview is now the default main-window view, bringing local spend totals,
  a 30-day spend chart, provider limits, Burn Checks, and recent sessions
  together.
- Sessions now has Notable, Material, per-agent, Failing, Passing, and All
  filters with counts. The selected filter persists between launches.
- Burn Checks can review and apply supported configuration fixes, verify the
  result, and copy focused prompts for fixes that need to be made elsewhere.
- Burn Checks can be snoozed for one week, one month, or forever. Snoozed
  checks show when they return and can be restored with Unsnooze.
- Copilot CLI, Cline CLI, and Kiro CLI sessions now have dedicated readers
  with strict handling for incomplete or unsupported source data.
- Session project folders can be opened or copied directly from session
  details.
- Unsupported sessions with partial evidence can still prevent incorrect
  unused-resource advisories while remaining clearly excluded from historical findings.

### Changed

- The main window now uses Overview, Checks, and Sessions as its primary
  workspaces; the separate Insights pane has been removed from Settings.
- Usage dials show whether each provider limit is ahead of, behind, or on pace,
  with details available on hover or keyboard focus. The menu-bar tooltip shows
  the remaining allowance represented by the tray indicator.
- Burn Checks now show priced cache-read waste for unused tools, MCP servers,
  and skills when the evidence supports an estimate.
- Provider usage and learned limit history now follow the configured data
  retention period, including forever retention, and power pace and runway
  forecasts.

### Fixed

- Claude Code cache writes now price at the one-hour rate (2x input) instead
  of the default five-minute rate, since Claude Code has run with one-hour
  caching configured throughout. A transcript that carries the explicit
  five-minute/one-hour split uses it instead. Previously analyzed sessions
  are reprocessed. Insights savings estimates, old-model remediation savings,
  and provider-limit factor learning now use the same one-hour rate.
- Provider usage keeps the last valid reading visible when a refresh fails and
  gives clearer sign-in detection details.
- Codex quota and provider-capacity errors are retained as distinct evidence,
  while Claude provider errors receive equivalent treatment.
- Codex usage records no longer double count matching usage, and sub-agent
  launches are counted correctly.
- On Windows, Settings, the main window, and the menu-bar popover can open
  reliably after an interaction, including repeated attempts after a stalled
  window load.

## [0.5.2] - 2026-09-10

### Changed

- Session Details has a simpler layout and clearer Burn Check cards that adapt
  to the window width.
- Burn Checks now use stronger evidence contracts for supported Claude Code,
  Codex, OpenCode, Pi, and Antigravity sessions. Findings keep exact provider
  routes and supported checks decline clean results when required evidence is
  incomplete.

### Fixed

- Long sessions retain complete thread evidence up to 16,384 identities, so
  crossing 512 identities no longer prevents otherwise eligible clean Burn Check
  results. Previously analyzed sessions are reprocessed.
- Efficiency guidance no longer gives Claude or Codex threshold recommendations
  for agents without a dedicated guidance profile.
- Session-detail metric pickers keep a consistent width, percentage labels have
  clear spacing, and the status bar keeps a consistent height.
- Expanded sub-agent rows stay aligned with the cost table columns.
- Expired Pi credentials can refresh through Pi before antiburn retries live
  usage, including installations managed by nvm.
- Cache churn now uses the correct Claude or OpenAI accounting policy in mixed
  model sessions. Token-burn estimates stay unknown when prices or total-token
  evidence is unavailable.
- Session changes are detected more reliably for bounded inline sources and
  OpenCode databases, including edits that do not change row counts or saved
  timestamps.

## [0.5.0] - 2026-09-09

### Added

- A persistent main window now provides an Activity sidebar and a Sessions
  workspace. Sessions can be browsed beside their details, opened from the tray
  popover, navigated by keyboard, and followed through related-session links.

### Changed

- Session limit badges now use learned estimates for each provider account and
  limit window. Estimates cover sessions from before installation and while
  antiburn was closed, retain cumulative use across provider resets, and
  distinguish an unknown share from a provider without that limit.
- Session Details in the main window uses a responsive desktop layout with a
  fixed toolbar, more room for Context, Cost, and Tools, and clearer cost
  breakdowns.
- Settings diagnostics exports now include coarse learned provider-limit
  details without account keys to help investigate session estimates.

### Fixed

- Session rows now show `0%` when valid provider usage remains flat during a
  percentage plateau instead of treating the allocation as missing.
- Expired Codex and Claude credentials now refresh through their owning CLI
  before antiburn retries live usage.
- The Windows install command `irm https://antiburn.ai/install.ps1 | iex`
  now runs instead of failing with a parameter validation error, and the
  installation instructions use HTTPS.

## [0.4.0] - 2026-09-07

### Added

- Insights now estimates the share of token use associated with each failed
  check and shows one combined estimate without counting overlapping causes
  several times.
- Claude sessions can identify built-in tools that were loaded into context but
  never called. Deferred and situational tools do not produce findings.
- The tray icon now reflects the lowest remaining provider allowance, so usage
  pressure stays visible while the popover is closed.

### Changed

- Session Detail now uses Context, Cost, and Tools tabs with a larger context
  chart, clearer cost guidance, and simpler check verdicts. The view remembers
  whether Skills & MCPs is expanded.
- The floating usage HUD now shows how far each limit window has elapsed, uses
  Claude's brand colour, gains a readable hover surface, and stays above
  full-screen spaces on macOS.
- Activity rows use shorter check summaries, keep their time display current,
  and show a clear “no limit” state when the selected five-hour or weekly
  allocation is unavailable.
- Claude and Codex usage can start from the coding agent's saved local reading,
  keeping recent limits visible while a live refresh is pending or briefly
  unavailable.
- GPT-6 Astra Fast turns now use the observed Fast rate throughout session
  costs, provider totals, allocation, and savings estimates. Missing or
  ambiguous Fast pricing leaves the affected total unavailable instead of
  silently applying the standard rate.

### Fixed

- The session-list metric picker for cost, weekly usage, and five-hour usage
  displays as a segmented control again instead of loose header text.
- Claude resume-as-fork sessions no longer count inherited or replayed records
  as new work. Parent links, sub-agent attribution, compaction, cache, and token
  totals remain consistent across resumed transcripts.
- Codex `token_usage` records now contribute usage without double counting the
  matching event. Agent tool calls count as sub-agent launches, and zero-usage
  synthetic turns no longer receive attributed work.
- Claude context charts remain available for unknown model identifiers and use
  the correct limits for tagged one-million-token models and Opus 5.
- Session-limit estimates now allocate usage correctly when provider readings
  stay on the same rounded percentage, and usage milestone notifications use
  fresh readings.
- Anchored usage and Checks previews stay open during refreshes and allow brief
  pointer movement without closing. Their controls no longer shift when the
  limits section expands.
- The Source column keeps the origin of an invoked Claude skill, including a
  user skill from a worktree that was later removed.
- Claude live usage now skips expired credential tombstones and tries the next
  local credential source. Pi Codex credentials can supply read-only live usage,
  and views with multiple accounts identify each one by plan and email.
- Codex session titles refresh when its local title store changes, and Copilot
  discovery no longer treats unrelated JSONL files as sessions.

## [0.3.3] - 2026-09-03

### Added

- Usage now summarizes total tokens and estimated cost for today, the last
  seven days, and the last 30 days.
- Activity rows can show each session's estimated share of the current weekly
  or 5-hour provider limit, with the matching usage detail available from
  the row.

### Changed

- The popover now presents usage totals as a compact header with separate cost
  and token figures, while the provider-limit header stays in place when its
  meters expand.
- Session activity, open details, and the HUD now update as transcript files
  change. Analysis of growing Claude, Codex, and Pi transcripts resumes from
  prior work instead of rereading the full file.
- Context charts now distinguish provider cache misses from cache rehydration
  after meaningful user inactivity, using provider-specific timing.

### Fixed

- Linux AppImages now use the host Wayland client library, preventing WebKit
  renderer startup failures on newer graphics stacks.
- Claude session details now apply the Claude inactivity threshold when they
  rebuild metrics from stored rows, and name provider cache misses consistently.
- Session hygiene scores now count only assessed checks in their denominator;
  checks without enough evidence remain identified separately.
- When a live usage check fails, its last successful reading remains visible
  for up to ten minutes and shows its age instead of disappearing immediately.

### Removed

- "Export session analysis" is gone. The session drilldown no longer offers a
  way to write a session's derived analysis to a JSON file.

## [0.3.2] - 2026-09-02

### Added

- Hovering or focusing a provider limit in the tray popover now opens its
  detailed usage view beside the originating row.
- Native Antigravity IDE and `agy` sessions now receive local analysis with
  token, model, cache, retry, timing, and Insights evidence.
- Settings now exports a bounded diagnostic report that omits transcript
  content, titles, paths, repository names, and account identifiers.
- The terminal installer now opens with an animated antiburn wordmark on
  supported terminals while the release downloads.

### Changed

- Provider usage is now grouped by account for Antigravity, OpenCode, and Pi.
  Antigravity can also show Google plan limits from the current IDE or CLI login.
- Model pricing now refreshes from models.dev at startup and hourly, so new
  models can receive cost estimates without an application update. The last
  valid catalog remains available when the service cannot be reached.
- Background scans now continue while the popover is hidden, avoid rereading
  unchanged session sources, and show the current session list immediately when
  the popover opens.

### Fixed

- Clicking the tray icon now dismisses the current notification nudge before
  opening or closing the popover.
- Long model and thinking-mode lists no longer extend beyond session cards.
- The macOS terminal installer no longer requests administrator access when the
  destination is already writable.

## [0.3.1] - 2026-09-01

### Fixed

- macOS disk images now open with the designed Finder background, window
  layout, and application shortcut.
- Hovering a notification nudge no longer closes the open popover or restores
  focus after the reader changes applications or opens notification settings.

## [0.3.0] - 2026-09-01

### Added

- Settings now offers configurable session-data retention and removes expired
  local transcript-derived data automatically.
- The usage HUD remembers its position on each display.
- Session detail now expands Efficiency and Hygiene into evidence breakdowns,
  and its context chart identifies context rewrites.
- Onboarding now shows agent discovery and analysis progress, previews session
  hygiene, and explains notification and Do Not Disturb behavior before setup
  completes.
- Onboarding repository selection now includes one All repos switch for quickly
  enabling or disabling every discovered repository.
- On macOS, source discovery now includes repositories under `~/Developer`.

### Changed

- Long activity lists now retain less memory while preserving keyboard
  navigation, grouping, pinned headings, and session tooltips.
- The app opens its popover without taking focus from the frontmost application.
- The main popover now stays ready after its first use, so reopening it reuses
  the hidden renderer instead of rebuilding the window after 15 seconds.
- Signed application updates now download, install, and restart antiburn
  automatically. The automatic-update setting remains available as an opt-out.
- Session analysis now persists bounded turn rows and serves the last completed
  result while a newer pass runs. Drilldowns stay available during refreshes
  and use less repeated transcript parsing.
- Insights now recognizes more Claude, Codex, OpenCode, and Pi thread and
  sub-agent relationships. Model, speed, cache, compaction, and repeated-context
  findings use the expanded evidence and fail closed when required facts are
  missing.
- Codex cache-write usage and service tiers now contribute to the correct
  efficiency and model-policy results.

## [0.3.0-rc.1] - 2026-09-01

This is a release-candidate rehearsal build for user acceptance testing.

### Added

- Settings now offers configurable session-data retention and removes expired
  local transcript-derived data automatically.
- The usage HUD remembers its position on each display.
- Session detail now expands Efficiency and Hygiene into evidence breakdowns,
  and its context chart identifies context rewrites.
- On macOS, source discovery now includes repositories under `~/Developer`.

### Changed

- Signed application updates now download, install, and restart antiburn
  automatically. The automatic-update setting remains available as an opt-out.
- Session analysis now persists bounded turn rows and serves the last completed
  result while a newer pass runs. Drilldowns stay available during refreshes
  and use less repeated transcript parsing.
- Insights now recognizes more Claude, Codex, OpenCode, and Pi thread and
  sub-agent relationships. Model, speed, cache, compaction, and repeated-context
  findings use the expanded evidence and fail closed when required facts are
  missing.
- Codex cache-write usage and service tiers now contribute to the correct
  efficiency and model-policy results.

## [0.2.0] - 2026-08-28

### Added

- OpenCode sessions now receive dedicated local analysis and Insights without
  rendering the provider database into an in-memory transcript.
- Pi sessions now receive dedicated local analysis and Insights on supported
  macOS and Linux installations.

### Changed

- **Sessions containing record types antiburn does not recognise are now assessed again.** A new housekeeping record from a coding agent used to make a whole session's evidence incomplete, which held back results and session badges. antiburn now proves a skipped record carries no usage data before assessing the session, names unrecognised types in Insights coverage, and still declines when a skipped record could carry usage data or exceeds a bounded type limit. Insights results and badges refresh as sessions are re-read.
- **An anonymised event now reports when Insights encounters unknown record formats.** When analytics are on, opening Settings → Insights can send `antiburn.unrecognized_records_observed` with a rounded session-count bucket and one of three fixed outcome labels. Unknown type names never leave the device. `docs/analytics.md` contains the full catalog entry.
- Analysing a very large session now uses far less memory. Long charts group
  nearby activity, while crowded detail tables prioritize useful entries and
  summarize overflow.
- Codex session analysis now refreshes when a sub-agent transcript changes,
  even when the parent transcript stays unchanged.
- Delegated and sidechain turns recorded inside a session transcript now count
  as sub-agent tokens instead of main-thread tokens. This can correct the
  reported context-window tier for affected sessions.

## [0.1.0] - 2026-08-27

The first supported public release. The macOS app is Developer ID signed and
notarized. The Windows installer is unsigned, so Windows can show a SmartScreen
warning.

### Added

- Local-first discovery and analysis for supported AI coding-agent sessions,
  with session content kept on the device.
- Provider usage, activity, session insights, and API-equivalent cost estimates
  in a desktop menu-bar or tray application.
- Signed in-app updates and checksum-verified installers for macOS, Linux, and
  Windows.

### Changed

- The source repository and release line are now public under the MIT License.

## [0.1.0-rc.10] - 2026-08-27

A release-candidate rehearsal build, not a supported release. The macOS app is
Developer ID signed and notarized. The Windows installer is **unsigned**, so
Windows can show a SmartScreen warning.

### Added

- **Updates can now be installed from Settings.** Settings → About shows
  download progress, verifies the signed update, and offers a restart when the
  new version is ready. Failed or interrupted updates stay visible and can be
  retried safely.

- **One-command installers are available for macOS, Linux, and Windows.** The
  release includes `install.sh` and `install.ps1`; each selects the correct
  package, verifies its SHA-256 checksum, and upgrades the existing
  installation without leaving a partial replacement on failure.

- **Session detail shows the cost of skills, MCP servers, built-in tools, and
  sub-agents.** The Skills, MCPs and tools table identifies loaded, used,
  unused, and deferred context sources. Expand the sub-agent cost row to see
  each agent's model, tokens, cost, timing, and share of the session total.

- Automated notifications now respect Focus and Do Not Disturb where the
  operating system exposes that state. Suppressed notifications are dropped
  instead of appearing later as a stale backlog.

### Changed

- Provider usage headings now show the detected subscription plan, such as
  Claude Max 5x or Codex Pro.

- Session-analysis cards explain their context, cost, and efficiency measures
  more clearly. Cache misses during a fast tool burst no longer appear as
  avoidable cache rehydration.

### Fixed

- The Context chart appears fully drawn when it first opens while retaining
  transitions for later live updates.

- Collapsed provider-limit rings show their percentage again, or an em dash
  when the provider reports no percentage.

## [0.1.0-rc.9] - 2026-08-27

A release-candidate rehearsal build, not a supported release. The macOS app is
Developer ID signed and notarized. The Windows installer is **unsigned**, so
Windows can show a SmartScreen warning.

### Added

- **Updates can now be installed from Settings.** Settings → About shows
  download progress, verifies the signed update, and offers a restart when the
  new version is ready. Failed or interrupted updates stay visible and can be
  retried safely.

- **One-command installers are available for macOS, Linux, and Windows.** The
  release includes `install.sh` and `install.ps1`; each selects the correct
  package, verifies its SHA-256 checksum, and upgrades the existing
  installation without leaving a partial replacement on failure.

- **Session detail shows the cost of skills, MCP servers, built-in tools, and
  sub-agents.** The Skills, MCPs and tools table identifies loaded, used,
  unused, and deferred context sources. Expand the sub-agent cost row to see
  each agent's model, tokens, cost, timing, and share of the session total.

- Automated notifications now respect Focus and Do Not Disturb where the
  operating system exposes that state. Suppressed notifications are dropped
  instead of appearing later as a stale backlog.

### Changed

- Provider usage headings now show the detected subscription plan, such as
  Claude Max 5x or Codex Pro.

- Session-analysis cards explain their context, cost, and efficiency measures
  more clearly. Cache misses during a fast tool burst no longer appear as
  avoidable cache rehydration.

### Fixed

- The Context chart appears fully drawn when it first opens while retaining
  transitions for later live updates.

- Collapsed provider-limit rings show their percentage again, or an em dash
  when the provider reports no percentage.

## [0.1.0-rc.8] - 2026-08-25

A release-candidate rehearsal build, not a supported release. The macOS and
Windows binaries are **unsigned** — your operating system will warn you, and it
is right to. Install it only if you are testing the release pipeline itself.

On macOS, open the app for the first time with right-click → Open rather than a
double-click. The build is sealed but has no Developer ID signature, so macOS
shows its unidentified-developer warning.

### Added

- **A floating usage HUD keeps provider limits on screen on macOS.** Turn it on
  from Settings → Usage, drag it to an edge, and hover for the detailed limit
  windows. The HUD sizes itself to visible content, stays out of the way of
  desktop clicks, and keeps its Settings control in sync when closed directly.

- **Session detail explains how the work used context and money.** The Context
  chart now combines token flow with cache activity, compactions, sub-agent
  work, model and effort changes, and meaningful labels for gaps between model
  calls. Cost rows show token and spend shares, while the new Efficiency card
  separates spend on new work from cached carry and rewritten input.

- **First-run setup can be run again.** Settings → General now restarts setup
  without deleting indexed sessions, repositories, permissions, or preferences.

### Changed

- **Provider limits take less space in the popover.** Each provider gets a
  compact ring for its fullest live window; expand the bar for every reported
  window, its elapsed-time marker, and its reset time.

- **Recent Activity carries more useful session context.** Rows lead with the
  repository and title, show the models used, and include the current prototype
  hygiene indicators. The detail pane stays current while an active session is
  open instead of requiring a close and reopen.

- **Desktop windows open ready instead of flashing unfinished content.**
  Settings is prepared after setup, and the popover is created on demand behind
  a renderer-readiness gate. The popover footer now shows the running version
  and links the antiburn name to the project.

- Browser-only context menus and navigation shortcuts no longer appear inside
  release webviews. Normal keyboard focus traversal remains available.

### Fixed

- **Codex forks now show their relationship in Recent Activity.** antiburn
  reads Codex's declared parent session during discovery, so both the fork and
  its parent show the correct relationship without an extra navigation step.

- **Codex sessions show their short task names again.** Recent Activity now
  prefers Codex's generated title instead of displaying the full opening
  request when both are present.

- **Provider readings survive temporary failures and stay fresh in the
  background.** A provider that fails on cold start remains visible with a
  useful status, the last good reading remains available during later failures,
  and HUD and popover data no longer wait for the popover to open before they
  refresh. A reported Claude value of 1% is no longer rounded away.

- **Session totals and labels stay consistent after analysis.** Sub-agent spend
  and token series roll into the parent where appropriate, model labels refresh
  after analysis, and Codex resume records no longer count the same usage twice.

- Settings no longer opens as a blank window, recent-session scroll position is
  restored after returning from detail, and the running-session indicator is
  visible in dark mode.

- Notification windows, the macOS popover, and the floating HUD now keep the
  correct shape, position, and visibility across repeated opens and closes.

## [0.1.0-rc.7] - 2026-08-21

A release-candidate rehearsal build, not a supported release. The macOS and
Windows binaries are **unsigned** — your operating system will warn you, and it
is right to. Install it only if you are testing the release pipeline itself.

On macOS, open the app for the first time with right-click → Open rather than a
double-click. The build is sealed but has no Developer ID signature, so macOS
shows its unidentified-developer warning.

### Changed

- **The main popover stays ready after its first use.** Opening antiburn again
  reuses the existing hidden popover instead of rebuilding its webview, so the
  main surface returns immediately.

- **Recent Activity is simpler to scan.** Session rows now focus on the agent,
  repository, recency, and estimated cost, with less visual separation and no
  duplicate duration measure.

- **The macOS installer now has a branded, readable layout.** The disk image
  shows the antiburn app and Applications folder on a light background with
  clear labels.

### Fixed

- **Plan limits no longer hold up the useful part of the popover.** antiburn
  shows its last successful provider reading while it refreshes that reading in
  the background. The activity list and saved limits now appear together,
  without a blank route or a second layout change before the limits arrive.

- **Linux tray interactions now open in the right place.** The tray menu opens
  the popover at the panel instead of the pointer, and notification cards size
  themselves to their content.

## [0.1.0-rc.6] - 2026-08-20

This release candidate supersedes rc.5, which was not published after its
embedded engine source was found not to have a matching component release tag.
It contains the same tested application behavior with the engine correctly
identified as the separately released `antiburn-local` 0.1.3.

A release-candidate rehearsal build, not a supported release. The macOS and
Windows binaries are **unsigned** — your operating system will warn you, and it
is right to. Install it only if you are testing the release pipeline itself.

On macOS, open the app for the first time with right-click → Open rather than a
double-click. The build is sealed but has no Developer ID signature, so macOS
shows its unidentified-developer warning.

### Added

- **Launch antiburn when you sign in.** New installs opt in by default from the
  final setup step so the menu-bar or tray utility is available without being
  opened by hand. The same switch is available later in Settings → General,
  and can be turned off before setup finishes.

- **What "local" means, spelled out.** antiburn needs no antiburn account,
  server, or backend — everything runs on your machine, as you. The
  connections it makes are yours: reading your provider's own current usage
  figures with your own credentials, traffic between this machine and a
  provider you already use. Its one call to a service of ours — checking
  whether a newer version exists — is a convenience it never depends on, and
  it hands your data to no one who doesn't already have it.

### Changed

- **Plan limits now live at the top of the main popover.** Expand the Limits
  section for each provider's windows and reset times, or collapse it to a row
  of compact percentage chips. Each chip's ring follows that provider's
  fullest reported limit, so the most urgent allowance stays visible.

- **A per-model weekly limit stays out of the way until you use that
  model.** Your provider can report a supplemental weekly allowance scoped to
  one model alongside your account-wide limits. Most readers never touch that
  model, so its row used to sit at the bottom of the Usage screen reading 0%
  forever. It is now hidden until you actually use the model it tracks, and
  once it shows real usage it stays on screen for the rest of that week —
  even past a reading that comes back without a percentage — so a limit you
  are genuinely drawing on never looks like it disappeared.

- **Plan limits are now fetched directly, not read from a file your agent
  happened to cache — and that runs by default.** Settings → Usage's switch
  asks each provider's own usage endpoint directly, with the credential your
  coding tool already keeps on this machine — on macOS, that is usually the
  same Keychain item the Claude CLI itself reads and writes, with its
  credentials file as a fallback — instead of running your coding agent in the
  background and reading the file it wrote. If Codex's endpoint can't be
  reached directly, antiburn falls back to asking the local `codex app-server`
  process the same question over its own protocol, rather than showing
  nothing. This is your own connection, made as you, to a provider you already
  use, with a credential you already hold — ordinary traffic, not something
  antiburn asks permission for — so the switch is on by default once first-run
  setup is complete, and no source runs a moment before that. One switch in
  Settings → Usage turns all of it off, for anyone who wants no background
  traffic at all; with it off, antiburn has no plan limits to show, since there
  is no longer a cached file it reads on its own.

- **Hidden utility windows no longer remain resident indefinitely.** The
  popover, Settings, setup, and notification views are released when they are
  no longer needed and recreated on demand, substantially reducing the app's
  idle memory footprint.

### Fixed

- **Recent Activity follows real transcript activity.** Background file
  touches, title changes, permission changes, and other agent housekeeping no
  longer make an idle session look newly active. Subagent work still counts
  toward its parent session.

- **Native and WSL session analytics stay separate.** Sessions with the same
  agent identifier can no longer reuse one another's cached analysis across
  those environments.

- Settings panes return to the top when you move between them, instead of
  keeping the previous pane's scroll position.

- **Session names in recent activity.** antiburn now reads authoritative names
  from each agent's indexed session store when available, while keeping mounted
  WSL sessions isolated from native stores. Renames appear on the next scan,
  and a missing title can no longer leave mismatched title provenance behind.

## [0.1.0-rc.5] - 2026-08-20

A release-candidate rehearsal build, not a supported release. The macOS and
Windows binaries are **unsigned** — your operating system will warn you, and it
is right to. Install it only if you are testing the release pipeline itself.

On macOS, open the app for the first time with right-click → Open rather than a
double-click. The build is sealed but has no Developer ID signature, so macOS
shows its unidentified-developer warning.

### Added

- Anonymised usage analytics about the application itself, on by default with
  the control in Settings → Privacy, and can be turned off for one launch with
  `ANTIBURN_ANALYTICS_ENABLED=false`. Events start from the first launch, so
  first-run setup itself is counted, one event per step. They carry thirteen
  fields — platform, a per-message id, a rotating installation
  identifier, an in-memory identifier for one run of the app, the event name,
  capture and delivery timestamps, architecture, a bucketed count, a
  closed-vocabulary label, a second such label where an event has two things
  worth telling apart, app version, and operating system — and never
  sessions, prompts, titles, file paths, repository names, token counts, costs,
  or credentials. Settings → Privacy enumerates all of them, and
  `docs/analytics.md` carries the full catalog plus the commands to check any of
  it yourself. The automatic default is the same in every locale, and a build
  with no endpoint injected sends nothing at all.
- **Launch antiburn when you sign in.** New installs opt in by default from the
  final setup step so the menu-bar or tray utility is available without being
  opened by hand. The same switch is available later in Settings → General,
  and can be turned off before setup finishes.

- **What "local" means, spelled out.** antiburn needs no antiburn account,
  server, or backend — everything runs on your machine, as you. The
  connections it makes are yours: reading your provider's own current usage
  figures with your own credentials, traffic between this machine and a
  provider you already use. Its one call to a service of ours — checking
  whether a newer version exists — is a convenience it never depends on, and
  it hands your data to no one who doesn't already have it.

### Changed

- **Plan limits now live at the top of the main popover.** Expand the Limits
  section for each provider's windows and reset times, or collapse it to a row
  of compact percentage chips. Each chip's ring follows that provider's
  fullest reported limit, so the most urgent allowance stays visible.

- **A per-model weekly limit stays out of the way until you use that
  model.** Your provider can report a supplemental weekly allowance scoped to
  one model alongside your account-wide limits. Most readers never touch that
  model, so its row used to sit at the bottom of the Usage screen reading 0%
  forever. It is now hidden until you actually use the model it tracks, and
  once it shows real usage it stays on screen for the rest of that week —
  even past a reading that comes back without a percentage — so a limit you
  are genuinely drawing on never looks like it disappeared.

- **Plan limits are now fetched directly, not read from a file your agent
  happened to cache — and that runs by default.** Settings → Usage's switch
  asks each provider's own usage endpoint directly, with the credential your
  coding tool already keeps on this machine — on macOS, that is usually the
  same Keychain item the Claude CLI itself reads and writes, with its
  credentials file as a fallback — instead of running your coding agent in the
  background and reading the file it wrote. If Codex's endpoint can't be
  reached directly, antiburn falls back to asking the local `codex app-server`
  process the same question over its own protocol, rather than showing
  nothing. This is your own connection, made as you, to a provider you already
  use, with a credential you already hold — ordinary traffic, not something
  antiburn asks permission for — so the switch is on by default once first-run
  setup is complete, and no source runs a moment before that. One switch in
  Settings → Usage turns all of it off, for anyone who wants no background
  traffic at all; with it off, antiburn has no plan limits to show, since there
  is no longer a cached file it reads on its own.

- **Hidden utility windows no longer remain resident indefinitely.** The
  popover, Settings, setup, and notification views are released when they are
  no longer needed and recreated on demand, substantially reducing the app's
  idle memory footprint.

### Fixed

- **Recent Activity follows real transcript activity.** Background file
  touches, title changes, permission changes, and other agent housekeeping no
  longer make an idle session look newly active. Subagent work still counts
  toward its parent session.

- **Native and WSL session analytics stay separate.** Sessions with the same
  agent identifier can no longer reuse one another's cached analysis across
  those environments.

- Settings panes return to the top when you move between them, instead of
  keeping the previous pane's scroll position.

- **Session names in recent activity.** antiburn now reads authoritative names
  from each agent's indexed session store when available, while keeping mounted
  WSL sessions isolated from native stores. Renames appear on the next scan,
  and a missing title can no longer leave mismatched title provenance behind.

## [0.1.0-rc.4] - 2026-08-17

A release-candidate rehearsal build, not a supported release. The macOS and
Windows binaries are **unsigned** — your operating system will warn you, and it
is right to. Install it only if you are testing the release pipeline itself.

On macOS, open the app for the first time with right-click → Open rather than a
double-click. The build is sealed but has no Developer ID signature, so macOS
shows its unidentified-developer warning.

### Added

- **Your plan's limits, on the Usage screen.** When one of your agents has
  already fetched its own usage, antiburn now reads that and shows what your
  provider actually said: how much of your 5-hour and weekly allowances is
  gone, any per-model weekly limit, and when each one resets. A second mark on
  each bar shows how far through the period the clock has travelled, so 60%
  used with most of the window left reads differently from 60% used with an
  hour to go.

  antiburn still fetches nothing. These are numbers your agent collected while
  it was online and left on this machine, so each one is shown with the moment
  your provider stated it, and a reading more than an hour old says so rather
  than ageing quietly on screen. A figure your provider did not give is shown
  as unknown, never as zero.

  Your local spend estimates are unchanged and sit directly below, as before.
  If no agent has cached a reading, the limits section is simply not there.

- **How fast, and whether it will last.** Once antiburn has seen a limit move
  more than once, it says what that movement implies: the rate you are
  consuming at, whether the last half hour is faster or slower than the last
  two hours, when the allowance runs out if you carry on, and how much of a
  weekly limit went today.

  These need a series, and the readings only move when your agent refetches
  them — so most of the time antiburn will say "not enough history", and it
  says exactly that rather than showing a confident zero. A window that has
  just reset says so too, because its numbers are fine and simply too new to
  extrapolate from.

- **A ring in the popover footer.** Each provider's chip now carries a ring
  showing your account-wide limit — the weekly one, not the shortest window and
  not whichever happens to be fullest. A per-model limit can be closer to its
  ceiling without describing how you are doing overall, so it keeps its own
  named row instead. Hovering a chip shows that provider's limits and pace
  without leaving the list; clicking pins the panel open.

- **Settings → Usage, with one switch.** Off by default. On, antiburn runs
  your coding agent in the background about every ten minutes so the agent
  refreshes its own usage reading, and then reads the file the agent writes.
  Your agent goes online to do that, exactly as it does when you use it
  yourself — antiburn still opens no connection of its own, and nothing your
  agent prints is read.

  The pane also lists what antiburn can currently see, and turns a failed
  reading into something you can act on rather than a blank.

  Turning the switch on is also what lets usage milestone notifications fire,
  because a milestone is a threshold being _crossed_ and that needs readings
  that keep moving. With it off you still see your limits; antiburn just never
  interrupts you about them. The switch says both of these things.

- **Folder access asks before macOS does.** If sessions point into Documents,
  Desktop, or Downloads, antiburn explains why it needs that folder and waits
  for you to choose before it attempts a read. You can review deferred folders
  and grant them later from Settings → Sources. If access is revoked outside
  antiburn, the stale grant is noticed and the folder returns to the consent
  flow instead of being treated as readable.

- **Recognisable agent marks.** Codex and OpenAI now use their own marks, and
  the agent palette has stronger, more consistent colours wherever agents are
  identified.

- **A popover that can stay put.** The tray menu can pin the popover open while
  you work elsewhere, then unpin it to restore the usual click-away behaviour.

- **A dedicated first-run window.** Setup now opens in a regular window rather
  than borrowing the menu-bar popover. It explains that antiburn lives in the
  menu bar after setup, and clicking the menu-bar item brings setup back while
  it is unfinished.

### Changed

- The menu-bar item remains highlighted for as long as the popover is visible,
  including while it is pinned, so its open state is clear.

- The legal documents in Settings → About now open as their own pages, with a
  back arrow, instead of expanding in place and burying the rest of the pane.
  Each one is reached by an "Open" button on its row, and the attributions for
  bundled third-party material have moved out of "Legal notices" onto a row of
  their own.

### Fixed

- Pinning is unavailable until first-run setup is complete, so setup cannot be
  hidden behind an empty popover and always remains reachable from the menu
  bar.

## [0.1.0-rc.3] - 2026-08-15

A release-candidate rehearsal build, not a supported release. The macOS and
Windows binaries are **unsigned** — your operating system will warn you, and it
is right to. Install it only if you are testing the release pipeline itself.

On macOS, opening it the first time takes a right-click → Open rather than a
double-click: the build is sealed but carries no Developer ID, so the warning
is the system doing its job. If you installed rc.2 and were told the app was
damaged, this is the release that fixes it — remove the old copy first, or
clear its quarantine with
`xattr -dr com.apple.quarantine /Applications/antiburn.app`.

### Fixed

- The macOS app opens after download. Unsigned rehearsal builds are now sealed
  with an ad-hoc signature, so instead of "antiburn is damaged and can't be
  opened", macOS shows the standard unidentified-developer warning and
  right-click → Open works.

### Changed

- Installing no longer shows a licence-agreement screen on the mounted macOS
  disk image or in the Windows installer. The full licence text is readable
  inside the app.

### Added

- Settings → About gains "Legal notices" and "Licence text": the notice and
  attributions, and the complete licence, readable in place.

## [0.1.0-rc.2] - 2026-08-14

A release-candidate rehearsal build, not a supported release. The macOS and
Windows binaries are **unsigned** — your operating system will warn you, and it
is right to. Install it only if you are testing the release pipeline itself.

### Added

- First packaged build of the antiburn desktop application: the menu-bar/tray
  shell over the antiburn-local engine, discovering and analyzing the coding
  agent sessions already on your machine. Everything runs on the device;
  nothing is uploaded.
- Auto-update wiring: this build carries the updater public key and can verify
  and install future signed releases.

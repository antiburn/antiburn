# Antiburn support

The open-source Antiburn desktop app and [CLI](cli-installation.md) let you
search and analyze coding-agent sessions on your computer without an account.
Antiburn also operates optional personal and team cloud workspaces as a
commercial service.

Check [platform support](#platforms), [agent support](#agents), and
[known check limits](#why-a-burn-check-has-no-result). See
[local storage](#what-antiburn-stores) and [network activity](#network)
for what Antiburn keeps and sends. To report a problem, see
[Support](../SUPPORT.md).

## Workspace sync

On macOS, Windows, or Linux, open **Settings > Sessions** and sign in with GitHub.
Approve the device in your browser. To upload sessions, choose **Personal**
or a team workspace for each folder, review its subfolders, and confirm
your choices. Installing, upgrading, signing in, and joining a team do not
approve folders.

**Approval uploads full matching sessions.** This includes sessions active
in the 30 days before approval and sessions with new activity after approval.
An upload can include older messages, private thinking, secrets, and file
text from outside the folder. Linked worktrees and other checkouts with
the same verified Git fetch origin can match. Two workspaces can receive
the same session. See [folder selection and sync scope](cloud/onboarding.md#choose-folders).

Pause uploads or change approvals in **Settings > Sessions**. Changing a
destination does not move or delete earlier uploads.

Keep the desktop app open to [search a workspace with the CLI](../apps/cli/README.md#list-search-and-read-cloud-sessions).
You can read sessions you have access to without uploading your own.

## Platforms

| Desktop platform | Local analysis | Sign-in | Folder sync and CLI workspace reads |
| --- | --- | --- | --- |
| macOS 13 or later, Apple silicon and Intel | Yes | Yes | Yes |
| Windows 11, x86-64 and ARM64 | Yes | Yes | Yes |
| Linux, x86-64 and ARM64 with a system tray or AppIndicator host | Yes | Yes | Yes |

Antiburn does not support macOS 12 or earlier, Linux without a tray host,
or mobile devices. We have not tested Windows 10.

On Linux, Antiburn uses X11 or XWayland to position the popover and
notifications. It overrides `GDK_BACKEND` for Antiburn alone when the
value is `wayland` or a Wayland-first list that includes `x11`. Use
`ANTIBURN_GDK_BACKEND` to select a backend. Without an X server, the
compositor positions the windows.

## Installation and updates

On macOS 13 or later, install the native Apple silicon or Intel package with
the Antiburn Homebrew tap:

```sh
brew install --cask antiburn/tap/antiburn
```

If a manual or curl installation already exists, quit Antiburn and move only
`/Applications/antiburn.app` to the Trash first. Keep the local data folder.
Homebrew then installs the same app identity and uses the existing settings
and history. Use Homebrew or the in-app updater for that installation; do not
overwrite it with the curl installer.

The macOS/Linux shell installer and Windows PowerShell installer remain
available in the [README](../README.md#install). Manual packages are available
from the [desktop releases](https://github.com/antiburn/antiburn/releases).

Antiburn can update itself. The cask declares `auto_updates true`. Homebrew's
upgrade behavior can depend on its version and settings. Request a Homebrew
update explicitly:

```sh
brew update
brew upgrade --cask antiburn/tap/antiburn
```

An in-app update changes the installed app but can leave Homebrew's version
receipt behind. `brew info` can then show the previous Homebrew installation.
Native Apple silicon and Intel tests with Homebrew 6.0.22 and 6.0.18 verified
the 0.7.3-to-0.9.0 transition. While the tap still described 0.7.3, normal
bulk, explicit, and `--greedy` cask upgrades all preserved the newer 0.9.0 app.
Explicit and greedy upgrades reported that the latest version was already
installed. After the tap advanced to 0.9.0, an explicit cask upgrade
reconciled Homebrew's receipt to 0.9.0. This result is limited to that tested
transition and those Homebrew versions.

Normal Homebrew removal preserves settings and history:

```sh
brew uninstall --cask antiburn/tap/antiburn
```

To remove the app and its local data, settings, logs, cache, and webview state:

```sh
brew uninstall --cask --zap antiburn/tap/antiburn
```

Zap targets `~/Library/Application Support/ai.antiburn.desktop`,
`~/Library/Caches/ai.antiburn.desktop`, `~/Library/Logs/antiburn`, and
`~/Library/WebKit/ai.antiburn.desktop`. It preserves coding-agent transcripts,
provider credentials, projects, and agent configuration changes. macOS can
retain its own permission and historical login-item records after removal.

## Agents

Antiburn reads existing session data from supported local stores and registered
OpenCode services.
Antiburn can ask a provider for plan limits separately as
described in [Network](#network).

| Agent          | Discovery                | Detailed session analysis             | Burn Check               | WSL           | Notes                                                                                                                                                                                                                                                       |
| -------------- | ------------------------ | ------------------------------------- | ------------------------ | ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code    | Supported                | Supported                             | Supported                | Supported     |                                                                                                                                                                                                                                                             |
| Codex          | Supported                | Supported                             | Supported                | Supported     |                                                                                                                                                                                                                                                             |
| OpenCode       | Supported                | Supported                             | Supported                | Supported     | WSL V1 uses the existing CLI export bridge. Bounded V2 stored reads require Linux curl and the default running `2.0.32` service. They have no native live-check eligibility; see [source limits](session-coverage.md). Real WSL runtime remains unverified. |
| Cursor         | Supported                | Supported on characterized surfaces   | Finding-only O support   | Not supported | Other surfaces fail closed.                                                                                                                                                                                                                                 |
| GitHub Copilot | Supported                | Supported for accepted CLI v1 bundles | Supported for S/O        | Not supported | Requires the strict event and schema-v7 request-store bundle. D is unavailable because request depth is not retained. IDE chat remains fail closed. Prompts, content, and tool arguments are not read.                                                      |
| Cline          | Supported                | Partial                               | Finding-only S/O         | Not supported | Terminal messages-contract-v1 bundles support model and child findings; legacy sources fail closed.                                                                                                                                                         |
| Kiro           | Supported                | Safe V2 CLI facts only                | Unavailable              | Not supported | V2 requires exact local `.json` and `.jsonl` siblings. V3, IDE stores, and manual `/chat save` exports fail closed.                                                                                                                                         |
| Amp            | Supported                | Partial                               | Finding-only D/O         | Not supported | Thread JSON supports bounded depth and model findings; file-change records fail closed.                                                                                                                                                                     |
| Pi             | macOS and Linux only     | Supported for Pi V1-V3 CLI sessions   | Supported                | Not supported | Includes `PI_AGENT_DIR`; documented V1/V2 migrations are normalized into the V3 reader; excluded on native Windows and WSL.                                                                                                                                 |
| Oh My Pi       | macOS and Linux only     | Supported for the OMP v3 CLI core     | Finding-only D/T/O       | Not supported | Discovers `~/.omp/agent/sessions`, and `PI_CONFIG_DIR` or `PI_CODING_AGENT_DIR` when they resolve to an OMP tree. Named profiles and XDG redirects are not discovered. Extra journal types fail closed, so there is no clean result.                        |
| Antigravity    | Supported, **disk-only** | Supported on characterized surfaces   | Finding-only D/O support | Not supported | Native `agy`/IDE SQLite usage plus brain JSONL and saved cascade analysis.                                                                                                                                                                                  |
| Devin          | Supported, **disk-only** | Finding-only S                        | Finding-only S           | Not supported | Uses Devin Local migration-17 SQLite; legacy Windsurf roots keep the stable `windsurf` identity. Desktop ACP is child-only and optional.                                                                                                                    |

**Disk-only** means sessions come from the agent's own documented local files; the
live language-server APIs those two editors expose aren't read, so a session that
exists only in memory will not appear.

### OpenCode V2 live connection

Stored sessions do not need a running OpenCode service. Live YAML checks need the
supported registered local service and proof that its process has the selected
database open. Antiburn does not start or replace that service.

Burn checks shows a local diagnostic when the service is unavailable, rejects its
credential, uses a different source, has an unsupported version, or exceeds a
capture limit. These states do not count as a passed check. A capture gap records
unobserved history; it does not prove that an event was lost. After reconnect,
safe future results can run without an alert about the older gap. Missed results
do not replay. Earlier assessments keep the input they actually checked.

Connection diagnostics contain closed error codes and safe action text. They do
not include credentials, raw event bodies, or database paths. Connection outcomes
stay local; shared OpenCode surface events do not measure V2 connection success.

### YAML source limits

The five native live routes supply only the public events their source contracts
can prove. Claude's characterized CLI 2.1.278/2.1.309 lineage does not supply
public assistant completion or response cycles. Pi's inert Antiburn advisory can
preserve native continuity but does not become a user request or native activity.

Cursor Desktop has a separate ordered snapshot tool-result route for its
characterized native inline main-session source. Recorded header order, exact
bubble/call identities, and current ready cached evidence are required. Cursor
CLI and generic stores do not inherit it. It does not supply separate public
message/call, cycle, or host-session events. See
[source coverage](session-coverage.md#cursor-desktop-yaml-tool-evidence).

YAML status checks do not grant the native remediation features below. Burn
Checks use the experimental `v1-alpha` draft, without backward compatibility.
Missing features are unassigned future work; beta and stable scope are not set.

## Burn Check remediation

The main Burn checks workspace shows supported findings only for the agents and
checks listed below. The first-tier grouping is product documentation only; it
does not change parsing, findings, prompts, Auto Fix, or verification. Those
behaviors depend on the evidence and capabilities of each agent. `Finding-only`
means it cannot report a clean result. Check codes are defined in
[Burn Check Source Coverage](check-coverage.md#checks). The Auto Fix column below
lists every reachable operation by check code; the
[automatic editor matrix](check-coverage.md#automatic-editor-support) gives the
exact binding limits. The same document has the exhaustive prompt matrix.

### First-tier product coverage

| Agent       | Burn Check result | Auto Fix on macOS and Linux | Other current support                                       |
| ----------- | ----------------- | --------------------------- | ----------------------------------------------------------- |
| Claude Code | Supported         | D/T/S/M/B/K/O/F             | Prompts for all nine checks                                 |
| Codex       | Supported         | D/T/S/M/K/O/F               | Prompts for all nine checks                                 |
| OpenCode    | Supported         | D/S/M/K/O                   | Prompts for D, S, M, B, K, O, and C                         |
| Cursor      | Finding-only O    | None                        | Current M/K inventory; prompts for characterized O findings |
| Pi          | Supported         | D/T/O                       | Prompts for D, T, S, M, K, O, and C; B unavailable          |
| Antigravity | Finding-only D/O  | None                        | Current M/K inventory; prompts for D and O                  |

### Second-tier product coverage

| Agent          | Burn Check result              | Auto Fix on macOS and Linux | Other current support                                                       |
| -------------- | ------------------------------ | --------------------------- | --------------------------------------------------------------------------- |
| GitHub Copilot | S/O on accepted CLI v1 bundles | None                        | Current M/K inventory; no remediation prompt                                |
| Cline          | Finding-only S/O               | None                        | Current M/K inventory; no remediation prompt                                |
| Kiro           | Unavailable                    | None                        | Current M/K inventory; no remediation prompt                                |
| Amp            | Finding-only D/O               | None                        | Current M/K inventory; no remediation prompt                                |
| Devin          | Finding-only S                 | None                        | Current M/K inventory; no remediation prompt                                |
| Oh My Pi       | Finding-only D/T/O             | None                        | No inventory; Auto Fix and Fix Prompts are a planned follow-up, not shipped |

Each Auto Fix changes one winning control after a separate review and
confirmation. It changes a global or user control when projects inherit it, and
changes a project control only for that exact explicit project setting or
resource. It does not batch scalar controls or create project config files.
Findings across projects share one action when they resolve to the same global
control, and every project context is checked again before the write. The only
approved missing-global creation is Claude Code settings for an eligible
optional built-in tool. Claude project scope requires the exact bare tool name
in `permissions.allow`. Model and reasoning edits remain pinned to their saved
attribution, and Claude fast mode writes `false`. A controller-reported runtime
or managed override can prevent an immediate behavior change; the review shows
this warning. Each explicit Copy prepares fresh prompt text, including retries
after clipboard failure. Check-level Copy queries current targets. Incomplete
queries and missing selected identities can
receive bounded inspection text without a current finding claim. Matched
unsupported targets remain unavailable. Existing watch
state and full watch capacity do not block valid prompt text. Copy preserves
existing attempts and adds references only for selected waiting attempts. It does
not prove verification or savings. Native Windows can read supported setting
attribution but cannot apply a change. Pi and Oh My Pi session discovery remains
unavailable on native Windows. WSL is separate and cannot edit native host config.
See the
[implementation guide](remediation.md) for precedence, verification, savings,
privacy, and exact unavailable cases.

**Session analysis** — the timeline, activity segments, context, token, and cost views — need a
transcript format Antiburn understands in detail. Where it has only a generic parse,
the session is still listed and the analysis view says so rather than showing an
empty chart that looks like an idle session.

## Cost estimates

Antiburn calculates **API-equivalent estimates** on this device. See the
[rates and calculation examples](pricing.md). These estimates are not a bill:

- prices refresh at startup and hourly while the app runs; the snapshot date is
  shown in Settings → About;
- a model uses its creator's price; when the creator no longer lists it, as with a
  retired model, it uses the price its resellers agree on: all of them, or more
  than half and at least three, where prices within 5% count as the same;
- session estimates use bundled rates offline and a comparison rate for unknown
  model names. Provider totals exclude unknown prices and show a floor;
- local estimates cover sessions indexed on this computer. Use the
  [CLI cost report](../apps/cli/README.md#report-cloud-costs) for a workspace.

Provider Usage estimates spend on this computer. A transcript alone cannot
show how much of your plan remains. Antiburn asks the provider for the
percentage of your five-hour or weekly allowance used and its reset time.

- When the popover opens, Antiburn shows its last successful reading immediately
  and asks for a current reading in the background;
- the current response replaces the saved reading. If Antiburn has no saved reading,
  the limits section stays absent until the first response arrives;
- every reading shows when Antiburn received it. A reading older than an hour is
  marked as stale rather than ageing quietly on screen;
- a figure the provider did not state is shown as unknown, never as zero;
- the limits appear above the spend estimates and never replace them. See
  [Network](#network) for the connections and the switch that controls them.

Session cards can also show an estimated cumulative share of a provider allowance
across recorded five-hour or weekly periods. Antiburn distributes each provider
percentage over matching local session work, so this is an estimate and can exceed
100%. A partial coverage label means the estimate can omit usage or use incomplete
account or provider-history evidence. This session estimate remains after a provider
reset. The provider meter still shows only the current allowance period.

For Codex, Antiburn can also read the rate-limit metadata already recorded in the
rollout files of indexed sessions. A directly or singly attributed account can
therefore have meter history from before this app was installed. This
bounded, resumable local read looks only at each rollout file's `token_count` rate-
limit events; it does not read or retain transcript message content. A rollout
reading older than the provider usage retention period is never imported. An account
that resolves to more than one Codex login on this machine is skipped, the same as
for a live reading.

## What Antiburn stores

Open **Settings > About** to find the local data folder. Antiburn can store:

- Session identifiers, locations, links between sessions, messages, tool
  activity, and file content recorded in transcripts.
- Counts, durations, token totals, activity distributions, cost estimates,
  and skill details.
- A limited set of facts about models, tools, skills, MCP servers, and limits
  a session reached. These facts exclude transcript text.
- The last successful plan-limit reading and timestamped provider usage
  readings under an opaque account key.

**Provider usage has a separate retention period.** New installations keep
readings indefinitely. Upgrades preserve the period based on your previous
session retention setting. Clearing local data removes the readings.
Antiburn keeps compact allowance estimates with each session even after
the raw readings expire. It never uploads these per-session estimates.

The coding agents' source transcripts remain their files. Antiburn may copy data from
them into its own local store, but it never modifies or deletes the source files.

**Desktop keeps 30 days of sessions.** On launch and once a day while it runs,
Antiburn removes its saved sessions and analysis more than 30 days past their
last activity. This starts on the first launch after updating. If the original
transcript is already gone, this can remove the only saved history of a session.
**Settings > Sessions** explains the local limit. Changing a folder's
workspace does not move or delete sessions you already uploaded.

**The local store gives unused space back.** Removed data leaves free space inside the
database file. About 10 minutes after launch, and then once a day, Antiburn compacts
the file when at least 256 MB and a quarter of it is free. It also tries to empty the
database's write log; if an open read blocks this, the next run tries again. A large
write or a long read can make the write log grow for a time; after each reset, SQLite
trims it back to 64 MB or less. Compaction pauses local writes for a few seconds on a
large store.

**Discovery and the checks report cover the same 30 days.** Each scan reads
as many sessions as the report checks. This applies at launch, on a schedule,
after file or settings changes, and when you rescan. **Settings > Sessions >
Show the last** shortens the display period without changing the index.

**Deletion.** Clearing the local index leaves the coding agent's original
transcripts intact. Use the agent's own interface to delete a conversation.

**Folder permissions on macOS.** Antiburn skips repositories in Documents,
Desktop, or Downloads until you allow access. To let Antiburn read repository
names and locations, open **Settings > Sessions** and resolve folder access.
You can revoke access in System Settings. Allowing filesystem access does
not approve uploads.

## Why a Burn Check has no result

Built-in checks use the evidence saved for each session. Open a session to
see which checks ran. Incomplete records can support a finding without
proving a pass. Check the reason shown for each unassessed check.

While a session changes, its card keeps the counts from the last completed
Burn checks. Hover over the counts to see which checks ran. A previous pass
does not put the session in the **Passing** filter. Before the first result,
the card can show **Waiting for burn checks**.

If a Claude session contains only commands, the card can show **No assistant
replies**. These checks need at least one assistant reply to give a verdict.

Installed checks use new activity after activation. Loading a definition
does not run it against older sessions. Check **Settings → Checks →
Model-based checks** for the selected connection and **Run checks**.
Open the installed check to see whether it needs more activity.
`antiburn checks SESSION_ID` reads one session. It does not start a check
or scan your history.

## Network

### Workspace uploads and searches

[Workspace sync](#workspace-sync) requires folder approval. When the desktop
app connects to a workspace, CLI searches can send your query to Antiburn
even without upload approval. Use `antiburn search "example migration" --source local`
to keep the query on this computer.

### Model-based checks

Each YAML check selects what it sends to your System One connection. Requests
can include public messages, tool arguments and results, response-cycle or
session facts, current instruction text, and skill descriptions. Selected
text can include private data. Requests exclude private thinking. Provider
charges can apply.

1. In **Settings > Checks > Model-based checks**, turn **Run checks** off
   during setup.
2. Choose **Add connection**, then Jev, Ollama, Cloudflare, or Custom.
   Fill in the fields and select **Add connection** in the dialog.
3. Antiburn selects the first saved connection without enabling checks.
   Choose **Use** to switch connections. Turn on **Run checks** when ready.

**Edit** and **Save** update a connection without changing your selection.
You can **Remove** any connection. Removing the selected connection turns
checks off and clears the selection. Saved results and usage remain.
**Test connection** is optional. It sends synthetic input and can incur charges.

Ollama requires an endpoint that supports System One. A chat endpoint alone
does not guarantee compatible models and output capabilities.
Custom supports direct System One and
Cloudflare-envelope responses, but unknown limits block execution.
The app manages supported limits without manual overrides. See
[decision connections](burn-check/authoring.md#decision-connections) for the
provider-specific fields and limits. Antiburn uses the connection you select
in Settings. It rejects `model` as an unknown field in a YAML decision.

Local status checks send no model request. They still require **Run checks** to
be on and a configured connection to be selected. The connection's credential
and authentication rules, and the source and runtime requirements, still apply.

With **Run checks** off, the app still reads and parses bounded local YAML
definitions and watches their directories, including at cold startup. This
supplies names, diagnostics, paused cards, and file counts. It does not restore provider
configuration, discover model capabilities, catch up session sources, or run
assessments.
Partial history and fields are identified; missing images are not analyzed.
See [Burn Checks](burn-check/README.md) and the [privacy policy](privacy-policy.md#model-based-checks).

### Prices and updates

Antiburn downloads a public model-price catalog
from models.dev at startup and hourly while it runs. That request sends no session
data or credentials. The app uses bundled prices when no saved catalog is available.

The updater asks GitHub Releases whether a newer version exists.

- The check sends nothing about you, your machine, or your sessions.
- It runs on a schedule only while "Install updates automatically" is on, and can
  always be run by hand from Settings → About.
- An automatic update downloads, verifies, and installs the new version. Antiburn
  restarts as soon as installation succeeds.
- An install verifies the downloaded bundle against the public key in the app before
  it changes the installed application.
- Development builds carry no updater at all.
- Linux AppImage releases update in the app. Debian packages remain install-only
  and require the next package to be installed manually.

### Product analytics

Official releases start with analytics on, including during setup. Analytics
and workspace sync have separate controls. Default source and development
builds exclude the analytics client. Antiburn uses only first-party analytics
and no third-party analytics, telemetry, or crash-reporting SDK.

Cloud sign-in requires analytics. It links the installation's history to your
Cloud user ID. A separate [account link](analytics.md#account-links) can send
profile details, including your name and email, even on existing connections
after upgrade. Sign out and turn analytics off in **Settings > Privacy** to
remove the current installation ID and pending unlinked events. Linked events
and ID-only links can still arrive later. This does not delete data already received.
The analytics endpoint stores the request IP address and user-agent with
each raw event until the operator deletes it. See the [privacy policy](privacy-policy.md#retention)
for deletion requests.

The [event schema](analytics.md#exactly-what-the-event-schema-can-carry) has
thirty-three fields for unlinked events and thirty-four fields including the
Cloud user ID for linked events. Events describe feature use, failures, session categories,
provider limits, and resource use. They can include up to 16 sanitized names
of unknown transcript record types. They exclude session content, transcripts,
prompts, titles, file paths, repository and branch names, token counts, costs,
and credentials.

Timestamps and a persistent random installation identifier can link activity
over months or years. Resource ranges can reveal roughly how much work the
app does and how much local data it holds. See [analytics details](privacy-policy.md#analytics-we-collect)
for identifier lifetimes and [the event catalog](analytics.md#the-event-catalog)
for what each event records.

### Provider usage

After setup, Antiburn checks plan usage every five
minutes by default and more often while you view usage. It uses a recent
reading from Claude Code's config or a Codex session log when available.
Otherwise, Antiburn contacts the provider directly with your coding tool's
saved credential. The request and response do not pass through Antiburn's
servers. If the provider is unreachable, Antiburn can ask the local coding
tool or show its last saved reading.

Turn off provider usage in **Settings > Usage** to stop these requests and
hide plan limits. This stops credential and saved reading lookups for plan
limits. It does not pause workspace sync or change analytics settings.

### Notifications

**Notifications are local.** Antiburn shows them in its own small notification
window. It notifies you before an automatic update and when usage reaches a
milestone. In **Settings > Notifications**, you can choose usage milestones
and send a test notification.
Milestones need live readings, so they fire only while Settings → Usage is
set to refresh. By default, they fire at every 10% of a limit and compare
limit used with time elapsed in that limit's window. Settings → Notifications
offers every 5% step, plus select-all and clear-all controls. Every successful
live reading checks for a crossing, and the hidden background monitor checks
at most every five minutes.
When usage jumps between readings, the notification names both the crossed
milestone and the provider's current percentage. Antiburn constructs each
notification on this machine, and nothing about it leaves the machine. The test
notification ignores the master switch because it follows a direct action.

**Notifications respect Focus and Do Not Disturb.** Immediately before an
automated notification appears, Antiburn asks your operating system whether
interruptions are welcome — Focus and Do Not Disturb on macOS, fullscreen and
presentation states on Windows, Do Not Disturb on GNOME and KDE Plasma. A
suppressed notification is dropped, not saved: turning Focus off never releases
a backlog of stale alerts. The test button still works during Focus, because
you pressed it. On macOS this needs your permission once. Antiburn asks after
setup, reads only whether Focus is on, and nothing about it leaves this Mac; if
you decline, notifications simply stop yielding to Focus. If Antiburn is in a
Focus's Allowed Apps list, macOS lets its notifications through, and Antiburn
follows that answer. When the system cannot say either way, Antiburn delivers
rather than staying silent.

## Reporting a gap

If Antiburn cannot find a supported agent on a supported platform,
[report a bug](../SUPPORT.md). Include the agent, its version, your platform,
and a made-up path that shows the session folder layout. Do not share real
paths, transcripts, or credentials. If you are unsure whether it is a bug,
ask in [Antiburn Slack](https://antiburn.com/slack).

[Report security problems privately](../SECURITY.md). Do not post them in
Slack or public issues.

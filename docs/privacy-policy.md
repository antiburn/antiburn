# Privacy policy

Effective: 19 November 2026

Cadence AI (Vic) Pty Ltd operates Antiburn. This policy explains what the
desktop app and CLI keep locally, what they send when you use a cloud
workspace or a model provider, and what we collect through product analytics.
Send privacy questions and requests to [support@teamcadence.ai](mailto:support@teamcadence.ai).

Official releases start with [product analytics](#analytics-we-collect) on,
even if you use Antiburn locally. Cloud sign-in requires analytics linked to
your account. While signed out, you can [turn off new collection](#your-choices-and-rights)
in **Settings > Privacy**. [Workspace uploads](#optional-cloud-workspaces)
and [model-based checks](#model-based-checks) have separate controls.

## What stays on your computer

The open-source desktop app and CLI work without an account. Antiburn reads
coding-agent session files on your computer and stores its index locally.
Local analysis does not upload sessions,
transcripts, prompts, messages, titles, source code, filenames, paths,
repository or branch names, working directories, token counts, or costs.

## Optional cloud workspaces

We operate personal and team cloud workspaces as a commercial service.
Installing or upgrading Antiburn, signing in, and joining a team do not
approve any folders for upload. To sync sessions, choose a workspace for
each folder, review its subfolders, and confirm your choices.

Antiburn uploads the **full matching session** if it was active in the 30
days before approval or has new activity after approval. The upload includes
older messages too. Messages, private thinking, tool calls, tool results, and session
metadata can contain secrets or file content from outside the folder.
An approval can also cover linked worktrees and other checkouts with the
same verified Git fetch origin. If a session matches two workspaces, both
can receive the full session. Team members with access to it can read it.

Use **Settings > Sessions** to pause uploads or change folder approvals.
Changing the destination does not move or delete earlier uploads. See
[folder selection and sync scope](cloud/onboarding.md#choose-folders).

When the CLI connects to a workspace through the desktop app, a search
can send your query to Antiburn even if you have not approved any uploads.
Use `antiburn search "example migration" --source local` to search only
on this computer. See [CLI search and access](../apps/cli/README.md#list-search-and-read-cloud-sessions).

## Model-based checks

Turn on **Run checks** in **Settings > Checks > Model-based checks** to let
YAML checks review new local session activity. You choose where requests go:
Jev through TypeSafe, an Ollama endpoint that supports System One, Cloudflare,
or a Custom System One endpoint. Custom supports direct System One and
Cloudflare-envelope responses.

Each YAML definition selects what the app sends to that connection. It can
select public messages, tool arguments and results, response-cycle or session
facts, current instruction text, and declared skill descriptions. The source
determines which event types are available. The app does not automatically
send the full transcript.

Skill inventory inputs contain declared metadata, not full skill bodies. Selected
tool results can still contain file text, including skill bodies. These fields
can contain private work content, source code, paths, or credentials.
Model requests exclude private thinking. Text in a user message can come from
an API or extension. It does not prove human approval. Antiburn does not treat
explicitly synthetic OpenCode text or Pi's inert Antiburn advisory as user
requests. It flags partial history, truncated text, and missing fields as
limits on the assessment. It cannot analyze missing images.
See the [supported subset](burn-check/authoring.md#supported-subset)
and [session coverage](session-coverage.md#burn-check-source-facts).

The selected provider processes these requests under its own terms, and usage
charges can apply. An Ollama or Custom connection can use a local or remote
endpoint; its address determines where the request goes. Provider requests and
authentication credentials are separate from first-party analytics. Antiburn
keeps credentials in the operating system's credential store or in memory,
not in the session database.

### Manage connections and checks

Turning off **Run checks** stops checks but keeps saved connections and local
results. The app can still read and parse bounded local YAML definitions
and watch their directories, including at cold
startup, to show names, invalid-file diagnostics, paused check cards, and file
counts. These reads do not restore provider configuration, discover model
capabilities, catch up session sources, or run assessments.

Removing a saved connection does not erase local results or usage.
Removing the selected connection turns checks off and leaves no connection
selected. Shared credentials can remain after you remove a connection. You
must forget a saved credential separately. You cannot withdraw past requests
from their recipient.

Antiburn selects the first connection you save without enabling checks.
Choose **Use** to switch connections. Editing or saving an inactive connection
does not select it. Saving changes to the selected connection updates the
settings that checks use. The optional **Test connection** sends synthetic input and can
incur charges. It does not save or select a connection. Developer replay is an
explicit, isolated diagnostic; the app does not automatically assess historical
YAML activity.

### Recovery and retries

Antiburn recovers unfinished connection changes only at startup or
when you explicitly retry them. Opening or refreshing Settings does not complete
a pending connection change. Recovery keeps **Run checks** off if that is the
saved setting. It does not permit a resend when request delivery is unknown.
Its local journal stores connection metadata and credential references, not
credential values. Operation tokens and Save request tags do not enter analytics.

For recovery, Antiburn saves assessment progress, a snapshot of the selected
input, answers, and the source of each status on your computer. It can reuse
compatible accepted answers without another provider call. Changes to a
definition or selected evidence can require another paid request.

If a request times out or you cancel it after sending, Antiburn may not know
whether the provider received it or charged you. Antiburn does not automatically
resend a request when delivery is unknown. Local request limits do not cap
the total cost of a long session or repeated revisions.
Settings shows estimated usage, not a spending cap or provider invoice.

Local status checks use no model decisions. They send no model request and create
no provider attempt or usage record. They still require **Run checks** to be on
and a configured connection to be selected. The connection's credential and
authentication rules, and the source and runtime requirements, still apply.
**Test connection** is a separate operation.

Each model assessment uses one captured connection. Saved model preparation
retains the actual provider/model and an endpoint digest, not the raw endpoint
or credential.
Changing or removing the selected connection, or choosing another connection,
cancels unfinished assessments while keeping accepted results and source progress.
Inactive connection edits and removals leave active work unchanged. Switching
back does not revive cancelled work or
authorize a resend. Available reported usage can still be recorded for an
earlier attempt even when its answer cannot be published. These local routing
facts do not enter analytics.

Explicit success covers the assessed work, not a repaired or clean whole session.
Current instruction files do not prove historical activation, and current skill
inventory does not prove historical availability or whole-session non-use.
Selected inventories describe files observed when the candidate is created, not
when the earlier agent work occurred. Antiburn saves the selected snapshot with
the assessment and does not reread files for a provider retry.

### Usage and cost estimates

Antiburn keeps bounded local totals for available reported provider token usage,
calls, cache reuse, and unknown request outcomes. The totals include the actual
provider, model, and price version used to estimate cost. Unpriced usage remains
unpriced; a model name alone does not establish a provider price. They do not
include session identifiers, request text, response text, credentials, or paths.
The estimated cost is not a provider invoice. Deleting one session does not
change these totals because the usage has already occurred.
**Clear index…** in **Settings > Privacy** removes the totals and
rolling usage records.

## Local changes and cleanup

If you confirm an Auto Fix, Antiburn can change one existing supported coding
agent setting on your computer. It shows the setting, scope, current value, and
new value before the change. It does not modify a source transcript. Burn Check
attempts, safe display facts, and verified savings stay in the local database.

SSH collection has been retired. Upgrade cleanup removes previously synced SSH
sessions and their cached transcripts, analysis, and evidence from this computer.
If a cached file cannot be removed, Antiburn logs the error and retries cleanup
on the next launch. Cached files can remain on this computer until removal
succeeds. Local and WSL sessions, preferences, and remote originals are unchanged.
Cleanup does not connect to remote hosts or upload saved copies.
SSH aliases, host names, remote paths, and
connection diagnostics are not analytics data.

## Analytics we collect

Antiburn does not use a third-party analytics, telemetry, crash-reporting,
or session-replay SDK. Analytics and workspace sync have separate controls.
Official releases send us events about app behavior and feature use, including
launch and progress through setup. We also receive hourly ranges for the app's
resource use. Analytics exclude transcripts, prompts, titles, file paths,
repository and branch names, token counts, costs, and credentials.

Signing in links your installation ID to your Cloud user ID. This can link
earlier events, including activity from multiple accounts on an upgraded
installation. Signed-in events carry your user ID from the first event.

When Antiburn verifies a sign-in, restores a connection or verifies a profile
change, it can also send a separate account link. This includes the desktop
platform and your installation, analytics-session and Cloud user IDs. It can
include your display name, primary or pending primary email address (even if
unverified), email verification status and time, GitHub username, account time
zone and whether you previously approved Desktop. Existing connections use
this information after upgrade without asking you to approve again.

Desktop analytics keeps profile details in memory and adds them only when
sending an account link for the current verified sign-in. It does not put
them in usage events, logs or the local analytics queue. Sign-out or account
changes prevent new requests from including the previous account's details.
A request already handed to the network client can still send those details
after sign-out, even if it was waiting for a connection.

Unlinked usage events can use up to thirty-three fields. The complete schema
has thirty-four fields:

- your Cloud user ID for linked events;

- the constant product surface `desktop`;
- random message, installation, and analytics-session identifiers;
- the event name and capture and delivery times;
- the processor architecture, operating-system family, and app version;
- an optional count rounded to a range;
- coarse session context for a popover session click or a main-window detail view
  or action, covering agent, environment, activity, session kind, entry route,
  recency range, and a combined check badge category;
- a random identifier shared by events from one visible session detail visit,
  which can also link the popover click that opens it;
- optional labels selected from fixed lists in the application;
- whether a visible state followed a user or automatic exposure, or whether a
  Burn Check watch started passively or from an action;
- a range for Claude's current five-hour usage;
- whether Claude returned reset data, null, or a malformed value;
- Claude's reset eligibility and experiment-membership states;
- an allowlisted reason when Claude reports ineligibility;
- Claude's reset experiment arm and availability state;
- the weekly reset count rounded to zero, one, or two-plus;
- whether Claude supplied a next-reset date, never the date itself;
- a learned session-limit factor's plan, mapped to a fixed list, never the
  provider's own plan string;
- that factor's dollars-per-percent value, reduced to a coarse band;
- how far the factor's estimate and the provider's own meter disagree,
  reduced to a coarse band;
- for one finished usage window, whether a dollars-only estimate landed above
  or below the provider's own meter and by how much, how much of the meter's
  rise no local session could explain, and whether a reading covered the
  window's end, each reduced to a coarse band;
- a nested hourly summary containing fixed bands for antiburn's own shell CPU,
  memory, process read and write I/O, local database size, and database log
  size, plus `none`, `partial`, or `full` coverage for each measurement; and
- up to 16 sanitized unknown transcript record type names, each checked
  against a fixed character set and length before it is sent, with a
  rejected name replaced by a fixed placeholder rather than sent verbatim.

Resource summaries can reveal coarse application work intensity and local data
volume. They contain no work content, paths, credentials, renderer-process
counts, whole-machine measurements, exact byte counts, or exact percentages.
CPU and memory describe the antiburn shell process, not renderer processes or
whole-app totals. Memory means physical footprint on macOS, resident set size on
Linux, and working set size on Windows. Linux I/O can include I/O inherited from
child processes after the shell waits for them. Windows I/O covers all shell-process
I/O transfer bytes, not physical disk traffic. An unavailable measurement is not
reported as zero, and the highest memory band is a sampled maximum rather than a
true peak.

Model-based check events report whether **Run checks** is on and whether
provider setup or testing succeeded. Provider labels are only `jev`, `ollama`,
`cloudflare`, or `custom`.
Generic fix-prompt events report preparation or clipboard outcomes without a
check label. Authored YAML identities, native retired-check findings, assessment
outcomes, and historical runs are not classified by these events. They contain
no endpoint, model, instruction text, session excerpt, finding details, prompt,
API key, path, or session identifier.
The separate provider assessment request is not a first-party analytics event.

The installation identifier is random and persists across restarts and upgrades
without scheduled replacement. This lets us group events from one installation
over months or years. Signing out or switching accounts starts new installation
and analytics-session IDs for future events. Upgrading preserves the current
installation ID and pending events.

Antiburn creates the analytics-session identifier in memory. It changes when the app
restarts, when a new installation identifier is created, or after 30 minutes without
a user-oriented analytics event. Each queued event contains the identifier, so that
serialized value remains in the local analytics queue on disk until the event
is sent or removed. Background events do not extend the inactivity timeout.
A session containing only background events has no inactivity timeout. Its ID
changes with the first user-oriented event or another reset. One app run can
contain several analytics sessions. An analytics session does not measure a
visit or time spent. Neither identifier comes from your hardware, account, name, or email
address.

The complete field list, event catalog, and verification steps are in
[Product analytics](analytics.md).

## First-party analytics network information

The analytics endpoint also stores the IP address and user-agent attached to
the request. These values can reveal your approximate location, network, device
type, and app runtime. We store them with the raw event.

## Why we use analytics

We use these events to understand whether first-run setup works, which product
features are useful, which operations fail, whether fix-prompt actions work,
when Claude makes its session-limit reset available, whether antiburn can keep
reading your Claude login, and whether antiburn has resource regressions.
Account links let us associate app use with a Cloud account. We do not use
analytics for advertising or decisions about a person.

We process this data for our legitimate interest in maintaining and improving
Antiburn. See [your choices and rights](#your-choices-and-rights) to object.

## When analytics starts

Official releases start analytics automatically. Antiburn can record launch
and setup events before you finish setup. Your signed-out preference persists
across restarts.

Default source and development builds exclude the analytics client. A builder
must select the `analytics` Cargo feature and provide an endpoint and operator
name to include it.

## Retention

Raw events, including their request IP address and user-agent, have no automatic
deletion schedule. We retain them until we delete them.

Signing out or turning analytics off does not delete data we received. Contact
[support@teamcadence.ai](mailto:support@teamcadence.ai) to request deletion
of data we received. We may not be able to identify unlinked events because
the installation identifier is random.

## Who receives the data

Cadence AI (Vic) Pty Ltd operates the first-party analytics endpoint. Service
providers that host or maintain our infrastructure can process the data for us
under their service terms. We do not sell analytics data.

Data can be processed outside your country. Local privacy protections can differ
from those in your country. Contact us for current information about the service
providers and processing locations used for this endpoint.

## Your choices and rights

While signed out, turn analytics off in **Settings > Privacy**. Antiburn can
send a final opt-out signal, then removes the current installation ID and
pending unlinked events. Re-enabling creates a fresh ID. You can also set
`ANTIBURN_ANALYTICS_ENABLED=false` to stop new signed-out collection for that
launch. Neither setting stops required signed-in analytics. Both apply again
after sign-out.

Pending linked events and account links can still arrive after sign-out or
opt-out, with their original IDs. Links started after sign-out carry no
profile details from the previous sign-in.

Depending on your location, you can ask us to access, correct, delete, or
restrict personal information, or object to its processing. You can also
complain to your local privacy regulator. Send requests to
[support@teamcadence.ai](mailto:support@teamcadence.ai).

## Changes

We will update this page when the analytics data or its use changes. A change
that adds data requires a matching update to the closed event schema and public
event catalog before release.

### Private CLI operation outcomes

Product analytics may record completion of automatic CLI startup reconciliation
and explicit Test or Repair. The event adds only the fixed operation
(`startup`, `test`, `repair`) and outcome (`succeeded`, `failed`). It adds no
CLI paths, CLI versions, payload digests, command output or diagnostic messages.
Standard analytics envelope fields still apply, including the app version and
random installation and analytics-session identifiers. Existing analytics opt-out
and build configuration gates apply.

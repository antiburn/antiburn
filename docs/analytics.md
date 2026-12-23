# Product analytics

Antiburn sends product events — which features get used, what
breaks, a coarse diagnostic of Claude's session-limit reset, how close a
connected provider's own usage windows run to their limit, and coarse hourly
ranges for antiburn's own resource use. This document is
the complete account of that: every field, every event, what is deliberately
excluded, what antiburn cannot promise, and how to verify all of it yourself
without trusting this page.

Official release builds start with analytics on. This includes launch and
onboarding events. **Cloud sign-in requires account-linked analytics.**
While signed out, turn off new collection in **Settings → Privacy** or set
`ANTIBURN_ANALYTICS_ENABLED=false` for that launch. These choices apply again
after sign-out. They do not stop delivery of previously linked events or
account links.

## The short version

- No work content is sent through analytics — no transcript, prompt, title, file path,
  repository or branch name, token count, cost, or credential. Resource ranges
  can reveal coarse app work intensity and local data volume.
- Model-based YAML Checks use the selected System One connection to review
  selected public messages, tool data, response-cycle or session facts, and current
  instruction and skill inventories. Source evidence limits the available inputs.
  Partial fields and source gaps are identified; missing images are not analyzed.
  Selected text can leave the device. The app does not automatically upload full
  transcripts. Provider requests are not analytics. See
  [Burn Checks](burn-check/README.md).
- Official builds can record launch events from startup.
- The installation identifier is random and is not derived from anything about
  your machine. It persists across restarts and upgrades without scheduled
  replacement, so events from one installation can be grouped over time.
- Signing in links this installation's history to your Cloud user ID. A separate
  [account link](#account-links) can also send profile details.
- Turning the switch off while signed out removes the current installation ID
  and pending unlinked events, not records already linked to an account.
- A build with no endpoint configured sends nothing at all. That includes every
  development build and **every build made from a clean checkout of this
  repository** — the endpoint is injected at build time and is not in the tree.

## Exactly what the event schema can carry

Unlinked events can use up to thirty-three fields. Account-linked events add
`userId`, bringing the full schema to thirty-four fields. Fifteen are envelope
and general properties including `userId`. The other nineteen are event-specific. The nine Claude reset fields are optional
and appear only on `antiburn.claude_limit_reset_observed`. The three limit-factor
fields are optional and appear only on `antiburn.limit_factor_observed`. The
three quota-window fields are optional and appear only on
`antiburn.quota_window_closed`. One nested resource summary appears only on
`antiburn.resource_usage_observed`. One sanitized list of record type names is
optional and appears only on `antiburn.unrecognized_records_observed`. Two
optional properties describe a session detail visit. The payload is a closed
Rust struct ([`analytics/event.rs`](../apps/desktop/src-tauri/src/analytics/event.rs)).
Session context uses fixed categories and the visit identifier is a random UUID.

| Field                           | What it is                                                                                                                                                                                                                                                                                                                                                                                                                                                        | Example                                 |
| ------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------- |
| `platform`                      | Constant. The surface class the collector partitions on.                                                                                                                                                                                                                                                                                                                                                                                                          | `desktop`                               |
| `messageId`                     | Random per-event id, so a redelivered event is not counted twice.                                                                                                                                                                                                                                                                                                                                                                                                 | `9f2c…`                                 |
| `userId`                        | Cloud user ID on account-linked events. | `a42b…` |
| `anonymousId`                   | The persistent installation identifier.                                                                                                                                                                                                                                                                                                                                                                                                                           | `4b81…`                                 |
| `sessionId`                     | Groups a window of captured analytics events. Its generator is held in memory, but the value is written into each event queued on disk. Replaced after 30 minutes without a user-oriented event; background telemetry does not refresh the timeout. Also replaced whenever antiburn restarts or a new installation identifier is created.                                                                                                                         | `7d10…`                                 |
| `event`                         | The event name, from the closed catalog below.                                                                                                                                                                                                                                                                                                                                                                                                                    | `antiburn.scan_completed`               |
| `originalTimestamp`             | When it happened, UTC.                                                                                                                                                                                                                                                                                                                                                                                                                                            | `2026-08-19T09:14:02Z`                  |
| `sentAt`                        | When it was delivered. Added at send, not at capture.                                                                                                                                                                                                                                                                                                                                                                                                             | `2026-08-19T09:15:02Z`                  |
| `properties.arch`               | CPU architecture.                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `aarch64`                               |
| `properties.bucket`             | A count rounded into a range. Never exact.                                                                                                                                                                                                                                                                                                                                                                                                                        | `10-49`                                 |
| `properties.label`              | A key from a closed vocabulary: surface, Settings pane, provider, setting, deterministic check, agent category, or failure category. Never work content or a user-selected value.                                                                                                                                                                                                                                                                                 | `activity`                              |
| `properties.detail`             | A second value from a closed vocabulary, such as a visible state, action result, `user` or `automatic` origin, `native` versus `wsl`, or a usage window's `short` or `long` role.                                                                                                                                                                                                                                                                                 | `ready`                                 |
| `properties.origin`             | Whether a state or promotion interaction belongs to a `user` or `automatic` exposure, or whether a Burn Check watch started as `passive` or `action`. Optional and present only on `antiburn.surface_state_observed`, `antiburn.burn_check_outcome_observed`, `antiburn.promotion_interaction`, and `antiburn.session_detail_viewed`.                                                                                                                             | `user`                                  |
| `properties.sessionContext`     | Fixed categories for a popover session click, main-window session view, pill switch, or detail action. Includes agent when recognized, environment, activity, session kind, entry route, recency, and check badge.                                                                                                                                                                                                                                                | `{"agent":"codex", …}`                  |
| `properties.sessionVisitId`     | Random ID for one visible main-window session detail visit. A popover click can carry the same ID as its resulting view. Detail actions, pill switches, and visible readiness observations can also carry it.                                                                                                                                                                                                                                                     | `44444444-4444-4444-8444-444444444444`  |
| `properties.usageBand`          | How close a usage window runs to its limit: `below_80`, `80_to_under_100`, `at_limit`, or `unknown`. On the Claude reset event, Claude's five-hour usage from the same reset-check response; on `antiburn.usage_observed`, the window named by `detail`.                                                                                                                                                                                                          | `80_to_under_100`                       |
| `properties.responseShape`      | Whether `juniper_tide` was an `object`, `missing`, `null`, or `malformed`; also `invalid_json`, `malformed_envelope`, `not_received`, `unreadable`, or `not_requested` for request and envelope outcomes.                                                                                                                                                                                                                                                         | `object`                                |
| `properties.eligibility`        | Claude's `eligible` boolean as `eligible` or `ineligible`, or `missing`, `null`, or `malformed`.                                                                                                                                                                                                                                                                                                                                                                  | `eligible`                              |
| `properties.ineligibleReason`   | An allowlisted Claude reason: `tier`, `tenure`, `surface`, `mobile`, `cli_version`, `not_at_wall`, `weekly_limit`, `no_weekly_limit`, `other_experiment`, `extra_usage`, `unavailable`, `unknown`, or `other`; also `missing`, `null`, or `malformed`.                                                                                                                                                                                                            | `not_at_wall`                           |
| `properties.experiment`         | Claude's `in_experiment` boolean as `in_experiment` or `not_in_experiment`, or `missing`, `null`, or `malformed`.                                                                                                                                                                                                                                                                                                                                                 | `in_experiment`                         |
| `properties.resetArm`           | Claude's experiment arm as `reset`, `control`, or `other`, or `missing`, `null`, or `malformed`.                                                                                                                                                                                                                                                                                                                                                                  | `reset`                                 |
| `properties.resetAvailability`  | Claude's `available` boolean as `available` or `unavailable`, or `missing`, `null`, or `malformed`.                                                                                                                                                                                                                                                                                                                                                               | `available`                             |
| `properties.resetsPerWeek`      | Claude's reset count as `0`, `1`, or `2_plus`, or `missing`, `null`, or `malformed`.                                                                                                                                                                                                                                                                                                                                                                              | `1`                                     |
| `properties.nextResetAvailable` | Whether `next_available_at` was `present`, `missing`, `null`, or `malformed`. The timestamp itself is never sent.                                                                                                                                                                                                                                                                                                                                                 | `present`                               |
| `properties.plan`               | A learned limit factor's plan, mapped to `free`, `pro`, `max`, `max_5x`, `max_20x`, `team`, `enterprise`, `plus`, `prolite`, `business`, `edu`, `unknown` (none reported), or `other` (anything else). `max_5x` and `max_20x` apply only to Claude's reviewed Max tiers; `prolite` applies only to OpenAI. Never the provider's raw plan string. Optional and present only on `antiburn.limit_factor_observed`.                                                   | `max_5x`                                |
| `properties.factorBand`         | A learned limit factor's dollars-per-percent value, banded by powers of two: `under_1`, `1_to_under_2`, `2_to_under_4`, `4_to_under_8`, `8_to_under_16`, `16_to_under_32`, `32_to_under_64`, `64_to_under_128`, or `128_and_over`. Optional and present only on `antiburn.limit_factor_observed`.                                                                                                                                                                 | `4_to_under_8`                          |
| `properties.residualBand`       | How far the meter and the factor's own estimate for the current period disagree: `within_5`, `within_20`, `over_20`, or `unknown` (no residual yet). Optional and present only on `antiburn.limit_factor_observed`.                                                                                                                                                                                                                                               | `within_5`                              |
| `properties.estimateBias`       | A closed quota window's dollars-only estimate against its last reading, signed and banded by powers of five and twenty: `low_over_20`, `low_5_to_20`, `within_5`, `high_5_to_20`, `high_over_20` (`low` means the estimate landed below the meter), or `unknown` (no reading, or no factor point). Optional and present only on `antiburn.quota_window_closed`.                                                                                                   | `within_5`                              |
| `properties.unexplainedBand`    | A closed quota window's unexplained meter rise as a share of its last reading: `none`, `under_10`, `10_to_under_30`, `30_and_over`, or `unknown` (no reading). Optional and present only on `antiburn.quota_window_closed`.                                                                                                                                                                                                                                       | `none`                                  |
| `properties.readingCoverage`    | Whether a closed quota window's last reading covered its own end: `covered` (within an hour), `stale` (an older reading exists), or `none` (no reading at all). Optional and present only on `antiburn.quota_window_closed`.                                                                                                                                                                                                                                      | `covered`                               |
| `properties.resourceUsage`      | A closed hourly summary of antiburn's own process CPU, memory, read/write I/O, and logical database and WAL file sizes. Every measurement is a fixed band; coverage is `none`, `partial`, or `full`. The complete nested shape and bands are below.                                                                                                                                                                                                               | `{ "cpuAverage": "under1_percent", … }` |
| `properties.unrecognizedTypes`  | Up to 16 unknown transcript record type names, sanitized and sent verbatim: each is non-empty, ASCII, at most 64 bytes, and matches `[A-Za-z0-9_.:/-]`; a name that fails any of those checks is replaced by the fixed sentinel `<rejected>` (sent at most once, however many names failed). Sorted and deduplicated. Optional and present only on `antiburn.unrecognized_records_observed`. See the `inert_capped` paragraph below for the app-version boundary. | `["custom_tool_call", "<rejected>"]`    |
| `context.appVersion`            | The application version.                                                                                                                                                                                                                                                                                                                                                                                                                                          | `antiburn:0.1.0`                        |
| `context.os`                    | Operating-system family.                                                                                                                                                                                                                                                                                                                                                                                                                                          | `macos`                                 |

### What the two timestamps make possible

Each event is timestamped and the installation identifier persists until local
analytics state is removed, so these events show roughly **when events were
captured** and can group an installation's activity over months or years.
The `sessionId` groups captured events separated by less than 30 minutes of
user-oriented-event inactivity. User-origin UI events refresh that timeout;
automatic and background telemetry do not. A background-only session has no
inactivity timeout. Its ID changes with the first user-oriented event or another
reset. A quiet app process can receive more
than one ID, so it does not define a user visit or time spent. None of these
fields can show the content or identity of what antiburn was used _on_. Resource
ranges can indicate coarse work intensity and data volume. This is stated
because an enumeration that lists fields without saying what they enable is
not really an enumeration.

### Installation and session identifiers

`anonymousId` is stored on disk and has no scheduled expiry. Turning
analytics off while signed out removes it; enabling analytics again starts with a fresh ID.
Removing the app's local analytics state also removes the ID. The live
`sessionId` generator exists only in memory. Each serialized event also contains
its `sessionId`, so a queued event keeps that value on disk until it is sent or
removed. Restarting antiburn or creating a new installation identifier creates
a new session value for newly captured events. Events already in the queue keep
their original values. Upgrading preserves the existing installation ID and queue.

### Account links

Sign-in associates the current installation ID with the Cloud user ID. This
can link earlier activity, including activity from multiple accounts on an
upgraded installation. Pending unlinked usage events for that installation
get `userId`. Signed-in events include it from the first event, without waiting
for delivery of the account link. Sign-out or account switching starts fresh
installation and session IDs for future events, not for pending linked records.

On verified sign-in, restoration or verified profile changes, Desktop can send
`/v1/identify` with `platform` (`desktop`), `anonymousId`, `sessionId` and
`userId`. This applies to existing connections after upgrade without another
approval. The [current grant](cloud/desktop-contract.md) supplies optional
`traits`:

- `name`: the supplied display name, not a generated label.
- `email`, `email_verified`, `email_verified_at`: primary or pending primary
  address, verification status and RFC 3339 verification time. An unverified
  address sends `false` and `null`; an explicit absence sends `null`, `false`,
  `null` to clear the address and verification. Missing data does not clear it.
- `identity_github`: GitHub username.
- `timezone`: the account time zone only when `time_zone_unset` is `false`.
  A missing or null flag leaves a previously verified pending time zone unchanged.
  Only an explicit `true` removes it from the pending request.
- `desktop_approved`: whether the account previously approved Desktop.

Desktop omits blanks and unknowns and preserves `false`. Older responses can
still supply a name. A verified refresh preserves pending values for omitted
fields from the same sign-in. When an address changes, Desktop does not copy
pending verification details from the previous address into the new request.
If verification is unknown, Desktop omits it rather than reporting `false`.

Desktop analytics keeps profile details in memory only. It stores only IDs
for the account link and adds traits at dispatch only for the matching verified
sign-in. Traits never appear in track or page events, logs or stored analytics
records.

If delivery exhausts its retries, Desktop can try again on the next verified
profile refresh during the same sign-in, even if the details have not changed.
Sign-out or account changes invalidate stale results and retries with traits.
A request already handed to the HTTP client can still transmit profile details
after sign-out, even if the connection was not yet established.
Pending links can still arrive with IDs alone, even after restart or opt-out.

Turning the switch off can send one final opt-out signal. If local cleanup
fails, startup retries cleanup without repeating that signal. Cleanup removes
the withdrawn installation ID and unlinked events, not linked records.

### Agent and provider categories

Session analytics use the fixed agent vocabulary, for example `claude-code`,
`codex`, and `cursor`. Session titles, repository names, paths, native session
identifiers, and WSL distribution names stay on the device.
`antiburn.session_filters_changed` carries the same fixed agent list only when
you add or remove an agent in the Sessions filters. Unknown agent slugs stay
local. Earlier releases emit `antiburn.session_filter_selected` when you select
a harness filter in the Sessions sidebar; the contextual controls do not emit
that legacy event.

`antiburn.live_usage_state_observed`, `antiburn.usage_observed`,
`antiburn.limit_factor_observed`, and `antiburn.quota_window_closed` each
carry one of three provider categories: `anthropic`, `openai`, or `google`.
The Claude reset event reveals that Claude is enabled; `usage_observed`,
`limit_factor_observed`, and `quota_window_closed` reveal more broadly which
of the three providers are enabled and visible, since each fires for
whichever ones an ordinary pass produces a reading for. These, plus the
agent-carrying events above, identify agent or live-usage provider categories.
Decision-provider setup/test events separately identify the fixed route category
`jev`, `cloudflare`, `ollama`, or `custom`, without endpoints or model names.
To stop collecting new analytics, sign out and turn the switch off.

### Why counts are bucketed

An exact count, reported repeatedly over weeks, identifies a machine on its own
even without an identifier attached. Buckets are `0`, `1-9`, `10-49`, `50-199`,
`200-999`, `1000+`.

### Resource summary shape and platform meaning

`properties.resourceUsage` has exactly thirteen nested fields:

| Nested field                        | Meaning                                                                                                                                                      |
| ----------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `memoryMean`, `memoryMax`           | Mean and highest sampled memory band in the reporting window. The maximum is a sampled maximum, not the process's true peak between samples.                 |
| `memoryCoverage`                    | Coverage of the memory samples.                                                                                                                              |
| `cpuAverage`, `cpuCoverage`         | Elapsed-time-weighted CPU average across valid sampled intervals and its coverage. One core is 100%, so the value can exceed 100%.                           |
| `readRateAverage`, `readCoverage`   | Elapsed-time-weighted process-read rate across independently valid intervals and its coverage.                                                               |
| `writeRateAverage`, `writeCoverage` | Elapsed-time-weighted process-write rate across independently valid intervals and its coverage.                                                              |
| `databaseSize`, `databaseCoverage`  | Latest successful logical size band for antiburn's own SQLite database in the window and its coverage.                                                       |
| `walSize`, `walCoverage`            | Latest successful logical size band for that database's write-ahead log in the window and its coverage. An absent WAL is a successful zero-size observation. |

Memory and file-size bands are `unavailable`, `under50_mib`,
`from50_to_under100_mib`, `from100_to_under250_mib`,
`from250_to_under500_mib`, `from500_to_under1024_mib`,
`from1_to_under2_gib`, `from2_to_under4_gib`, or `at_least4_gib`. CPU bands
are `unavailable`, `under1_percent`, `from1_to_under5_percent`,
`from5_to_under10_percent`, `from10_to_under25_percent`,
`from25_to_under50_percent`, `from50_to_under100_percent`,
`from100_to_under200_percent`, or `at_least200_percent`. Read and write rate
bands are `unavailable`, `zero`, `under1_kib_per_second`,
`from1_to_under10_kib_per_second`, `from10_to_under100_kib_per_second`,
`from100_to_under1024_kib_per_second`, `from1_to_under10_mib_per_second`, or
`at_least10_mib_per_second`.

On macOS, memory means physical footprint. On Linux, it means resident set size.
On Windows, it means working set size. CPU and memory describe the antiburn shell
process, not renderer processes or whole-app totals. CPU is the shell process's
user plus system CPU time on all three systems. macOS I/O counters cover physical
storage bytes attributed to the shell process. Linux `/proc/self/io` counters
cover physical storage bytes attributed to the shell and can also include I/O
inherited from child processes after the shell waits for them. The Linux kernel
implements the proc value in
[`fs/proc/base.c`](https://github.com/torvalds/linux/blob/master/fs/proc/base.c)
and adds a waited-for child's accounting in
[`kernel/exit.c`](https://github.com/torvalds/linux/blob/master/kernel/exit.c).
Windows counters cover all shell-process I/O transfer bytes, which can include
non-disk I/O; they do not measure physical disk traffic. None of these are
whole-machine measurements. The event does not enumerate renderer processes or
report a renderer count.

`unavailable` and coverage `none` mean that the measurement was not available;
they do not mean zero. Coverage `partial` means that only some sampling
opportunities produced a usable measurement. Coverage `full` means all attempted
samples or intervals succeeded, not that every instant was measured or that no
scheduled tick was missed. A first counter sample establishes a baseline only. Counter resets, zero or
greater-than-ten-minute intervals, and unavailable counters do not create zero
readings. Surviving intervals and opted-in installations can differ
systematically from missing intervals and people who turn analytics off, so
the summaries are not an unbiased picture of every antiburn installation.

The runtime bounds measurement overhead structurally: one awaited blocking
worker collects process counters and two file sizes, runs do not overlap, and
missed five-minute ticks are skipped. Timing, cancellation fencing, and
database/WAL file behavior have automated tests. Two ignored local timing tests
measure native counters alone and counters with synthetic database/WAL metadata
reads. One debug-test run on a developer Mac measured 1,000 full observations in
3.625 ms total, or about 3.625 microseconds each. This repeated local-file test
excludes blocking-worker scheduling, aggregation, queueing, and normal app
contention. It is not a CI performance budget or a percentage-overhead guarantee
for other hardware, filesystems, or operating systems. The cadence and
single-flight rules are the cross-platform operational bound.

## What analytics never sends

Session content, transcripts, prompts, messages, tool activity, session titles, file
paths, repository or branch names, working directories, agent identities, token
counts, cost figures, credentials or tokens of any kind, your locale, and your
computer's hostname or local username.

There is also **no third-party analytics, telemetry, or crash-reporting SDK** in
antiburn — no crash reporter, no session replay, no product-metrics vendor. The
channel described here is first-party and is the only one. Dependency policy,
the Tauri content security policy, and analytics behavior tests protect this
design.

## The event catalog

Event names are namespaced `antiburn.*`.

### Model-based check enablement and provider operations

`antiburn.ignored_instruction_lifecycle` keeps its historical wire name for
current master enablement and decision-provider setup/test operations. Native
`ModelCheckLifecycle` and `DecisionProvider` types enforce the closed values.
The renderer cannot submit this native lifecycle event as an `Interaction`.
The name does not imply that an Ignored Instructions detector runs.

| Event                                    | Closed properties                                                                                                                                                                     | Completed boundary                                                                                                         |
| ---------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| `antiburn.ignored_instruction_lifecycle` | `label`: `enablement`; `detail`: `enabled` or `disabled`.                                                                                                                             | The Run checks master setting changes and is saved successfully.                                                           |
| `antiburn.ignored_instruction_lifecycle` | `label`: `jev`, `cloudflare`, `ollama`, or `custom`; `detail`: `provider_saved`, `provider_switched`, `connection_removed`, `credential_removed`, `test_succeeded`, or `test_failed`. | A connection save, selection, connection removal, or credential removal succeeds, or one explicit connection test settles. |

Provider operations belong to native Settings commands in
`apps/desktop/src-tauri/src/jev/settings.rs`. Failed saves, no-op switches,
startup restoration, migration, and Settings refresh emit no saved transition.
Saving an inactive connection does not select it. Creating the first connection
selects it without a separate switch or enablement event. Removing the selected
connection emits removal after durable success and disablement only if the master
setting changed. It does not choose a replacement. Canceled or failed removal
emits no removal success. Connection removal does not claim key revocation;
shared credentials can remain. Explicit key removal has its separate outcome.
Read-only model lookup and metadata refresh emit no provider lifecycle event.
One explicit settled test emits one outcome, including validation or credential
failure after the command starts. Internal retries do not create extra tests.
Cancellation or process exit can leave an outcome unobserved. Analytics never
causes a provider request.

The provider controls under **Model-based checks** select Jev, Ollama, Cloudflare, or Custom, subject to each
route's verified capabilities. Editing or testing a draft does not select it;
saving and selecting are explicit operations. `custom` reports only a route
category, not an endpoint or response protocol. The two Custom response modes
share that category. Provider operations are not engagement or assessment counts.

The four retired native check labels, finding/evidence observations, terminal
assessment outcomes, and history-window/run events have no current producer or
accepted runtime form. Earlier releases emitted these events; historical reports
must retain their app-version boundary. Do not reclassify them as YAML events.
Generic prompt preparation/copy events have no check label and cannot identify
an authored definition. Individual deterministic check preferences use
`antiburn.check_enablement_saved` separately from the master switch.

Only the closed `label` and `detail` values above are added to the event
envelope. These properties include no selected text,
instruction, finding, evidence, prompt, approval, path, URL, endpoint, model name,
account, credential reference, key, private error, work identifier, exact count,
cost, response, or token value is included. Existing analytics consent and
delivery gates apply.

### YAML input fitting and definition opens

These two native events use only the existing `properties.detail` field. They
add no wire properties and carry no check or decision name, input name, fit path,
source reference, file path, YAML value, diagnostic code, provider, model, token
count, size, omission count, request, or private error. The renderer cannot
submit either event through the interaction API.

| Event                                   | When it fires                                                                                                                                                         | `detail` values                                                                                                                           |
| --------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| `antiburn.burn_check_input_prepared`    | A new installed-check candidate's preparation record commits under its current claim, before dispatch or local rejection settlement. A false condition emits nothing. | `unchanged`, `shortened`, `input_too_large`, `invalid_fit`, `input_unavailable`, `resource_limit`, `invalid_input`, or `invalid_request`. |
| `antiburn.burn_check_definition_opened` | One explicit request to open a discovered check definition finishes at the native command boundary.                                                                   | `succeeded`, `missing`, `unavailable`, or `open_failed`.                                                                                  |

Preparation is background reliability data. It does not refresh the analytics
session timeout or establish engagement, visible diagnostics, a finding, a clean
result, or a provider request. `unchanged` and `shortened` mean local preparation
produced the complete prepared request set, without or with omissions. A ready
set is `shortened` when any decision has an omission; otherwise it is `unchanged`.
The event counts candidates, not individual decisions or questions.
`input_too_large` means the
local request budget could not be met by the permitted reductions; it is not a
provider context rejection. `resource_limit` means local preparation stopped at
a work or admission bound, without proving that the request cannot fit.
`invalid_fit`, `invalid_input`, and `invalid_request` preserve those separate typed
local failure categories. `input_unavailable` groups missing required input and
unavailable request preparation, including provider/profile unavailability.
Recovery-only profile rejection does not create a new preparation event.

Decision-free local checks do not emit this model-input preparation event. They
create no provider request, attempt, or usage record. Existing visible workspace
events measure local result reach without identifying authored checks. Analytics
does not count individual local starts or local execution failures.

At most one preparation event is captured for each newly saved, non-skipped
candidate. Failed preparation writes, stale claims, saved-request retries,
recovery, report refreshes, and polling emit no preparation event. If a later
dispatch-intent or rejection-settlement write fails, reuse of that saved
preparation emits no second event. Later cancellation does not undo an already
committed preparation. A crash after commit and before capture can lose the
event; there is no analytics backfill. Candidate bursts can exceed queue capacity;
the existing newest-500-row queue and delivery limits still apply.

Definition opens are deliberate actions and refresh the analytics session
timeout. `succeeded` means the OS opener accepted the request, not that an editor
became visible or the file was repaired. `missing` covers an expired or unknown
reference and a file that no longer exists. `unavailable` covers local-file,
permission, path, and folder-settings rejection. `open_failed` covers native
opener or blocking-worker failure. Every settled command reports exactly one
completion, including failures before the opener runs. The UI suppresses concurrent
presses; each later explicit retry is another request. Mounts, hidden refreshes,
and automatic discovery never request an open. A started request can complete
after its window hides; process exit before completion can leave it unobserved.
Analytics does not add an operation ID or transmit the open arguments.

Existing consent, environment-disablement, endpoint, queue, and retry gates apply
to both events. Reports start at the first shipping app version with these native
producers. Earlier fixed-check, prompt-preparation, and visible-outcome events
retain their separate meanings.

#### Check folder opens

`antiburn.burn_check_directory_opened` records one completed explicit request to
open a discovered check folder. It uses only `detail`: `succeeded`, `missing`,
`unavailable`, or `open_failed`. It carries no folder name, path, source reference,
check count, model, cost, or error text. The renderer cannot submit this event.

The native directory command records the completed request's outcome, including
failures in reference, current-folder, access, or native-opener checks. Success
means that the OS accepted the open request, not that Finder became visible or
that the reader changed a file.
Missing covers expired references and removed folders. Unavailable covers
rejected location, access, or directory-binding checks. Open failed covers the
native opener and blocking worker.

The UI suppresses concurrent presses for the same folder. Each later explicit
retry can produce one new completion. Inventory reads, Settings search,
disclosure changes, and automatic refresh do not emit it or open a folder.
Window hiding does not undo a started request; process exit before completion
can leave it unobserved. This deliberate action refreshes the analytics session
timeout. Existing consent and delivery gates apply. Keep it separate from
definition opens and project-folder opens; none proves repair or check success.

### Private CLI operations

| Event                              | When it fires                                                                                                                                                                  | Carries                                                                                                                                                                                                                          |
| ---------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `antiburn.cli_operation_completed` | A distribution startup reconciliation, explicit Test, or explicit Repair completes, including failure. Startup lock retries emit one final outcome; status reads emit nothing. | `label`: `startup`, `test`, or `repair`; `detail`: `succeeded` or `failed`. No CLI paths, CLI versions, payload digests, command output, or diagnostics are added by this event. Standard analytics envelope fields still apply. |

Success means reconciliation/Repair returned a runtime without an installation
diagnostic, or Test validated the installed executable's capabilities. It does
not prove native vendor integration success. Test and Repair are deliberate
activity; startup does not refresh the analytics activity timeout. Existing
consent, endpoint and build gates apply. No wire property is added.

### Event catalogue

SSH connection, configuration, and sync outcome events are retired. Historical
reports remain separate. Startup cleanup removes saved SSH sessions; it does not
emit session-opened events for them. Historical events can retain the `remote`
environment.

| Event                                    | When it fires                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | Carries                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| ---------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `antiburn.app_launched`                  | The application starts.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | —                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `antiburn.onboarding_started`            | Retired: earlier app versions still send it; the version that replaced the setup window with the first-run Overview and later versions do not. A new, restarted, or resumed incomplete setup flow first became visible in an app process. The first-run Overview's steps now report `antiburn.first_run_step_reached` instead.                                                                                                                                                                                                                                                                                               | `label` — `new` or `restart`, preserved when an incomplete flow resumes.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `antiburn.onboarding_finished`           | Retired: earlier app versions still send it; the version that replaced the setup window with the first-run Overview and later versions do not. A pending setup flow committed its settings and completed, reported once per pending-to-complete transition. The first-run Overview's result reaching the screen is now `antiburn.first_run_finished`.                                                                                                                                                                                                                                                                        | `label` — `new` or `restart`. Earlier app versions sent no label; a missing label must not be treated as `new`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `antiburn.onboarding_step_viewed`        | Retired: earlier app versions still send it; the version that replaced the setup window with the first-run Overview and later versions do not. A fixed setup step became visible, recorded at most once per onboarding flow. The first-run Overview's funnel steps are now `antiburn.first_run_step_reached`.                                                                                                                                                                                                                                                                                                                | `label` — one of `welcome`, `agents_detected`, `sources_and_repos`, `ready`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `antiburn.scan_completed`                | A full discovery pass finishes and its session-count bucket differs from the previous reported outcome. The first full pass in a run is reported. Automatic full reconciliation runs at startup and about every five minutes; file watchers usually cause scoped passes, which emit no scan analytics.                                                                                                                                                                                                                                                                                                                       | `bucket` — how many sessions                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `antiburn.setting_toggled`               | A preference changes.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | `label` — one of `live_usage`, `notifications`, `launch_at_login`, `tray_icon`, `dock_icon`, `discovery_paused`, `include_non_repo_folders`. The key only; never the value.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `antiburn.session_opened`                | You open a session from the popover activity list.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | `label` is the known agent, `detail` is `native`, `wsl`, or `remote`. Coarse context and a random visit ID can also appear.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `antiburn.analytics_opted_out`           | You turn analytics off.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | No event-specific properties. It is emitted only when analytics was configured and enabled; an environment opt-out, unavailable configuration, or missing identity emits nothing.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `antiburn.surface_viewed`                | A native product surface becomes visible after a successful show or navigation transition. Prewarming, refreshes, remounts, resizes, and repeated show requests emit nothing.                                                                                                                                                                                                                                                                                                                                                                                                                                                | `label` — `activity`, `session_detail`, `provider_preview`, `checks_preview`, `burn_checks`, `hud`, `hud_detail`, `settings`, `quota`, `memories`, or `agents`. `detail` — `user` or `automatic`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `antiburn.settings_pane_viewed`          | A Settings pane is selected and visible. Repeating the current pane emits nothing. A direct pane link reports only the resulting pane. The Sources pane is retired; its rows are in the Agents and Sessions panes. The Appearance pane is retired; its rows are in the General pane. The progress rows in the main-window sidebar open the Agents, Sessions, and Checks panes after the first run.                                                                                                                                                                                                                                                                                             | `label` — `general`, `agents`, `sessions`, `checks`, `privacy`, `notifications`, `usage`, or `about`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `antiburn.cloud_waitlist_opened` | The system browser opens the workspace information page from Sessions settings. | None beyond the standard envelope. |
| `antiburn.surface_state_observed`        | A `ready`, `empty`, `error`, or ten-second visible `loading_timeout` state is presented on a visible surface. Each distinct state is reported at most once per exposure; a later `ready` state can follow a timeout.                                                                                                                                                                                                                                                                                                                                                                                                         | `label` — the `surface_viewed` surface list. `detail` — `ready`, `empty`, `error`, or `loading_timeout`. `origin` — `user` or `automatic`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `antiburn.live_usage_state_observed`     | A provider state is presented on Activity, in a provider preview, or in a user-opened HUD. Automatic HUD restoration emits nothing.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | `label` — `anthropic`, `openai`, or `google`. `detail` — `fresh`, `stale`, `authentication`, `login_recovering`, `rate_limited`, `unavailable`, `no_credentials`, `sign_in_required`, or `not_signed_in`. `login_recovering` means the login expired but can recover without a new sign-in. `no_credentials` means Claude Desktop is installed but no Claude Code or Pi login exists. `sign_in_required` means a login exists but only a new sign-in can make it usable. `not_signed_in` means the tool is installed with no login.                                                                                                                                                                                                                                                    |
| `antiburn.error_occurred`                | A full discovery pass fails, and the previous full pass had not already reported the same failure.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | `label` — a category, currently `scan_failed`. No message, no path, no backtrace.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `antiburn.unrecognized_records_observed` | Settings → Insights returns a cohort containing unknown record vocabulary, and its outcome differs from the last one reported during this run.                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | `bucket` — sessions containing unknown types. `label` — `inert_only`, `inert_capped`, or `evidence_bearing`. `unrecognizedTypes` — up to 16 sanitized record type names, from the next release after 0.5.0. No payload, session identifier, or second dimension.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `antiburn.claude_limit_reset_observed`   | After an ordinary Claude usage refresh, when analytics and Claude live usage are both enabled and the observation differs from the last one queued during this run. The probe uses a separate five-minute cooldown.                                                                                                                                                                                                                                                                                                                                                                                                          | `label` — `success`, `authentication`, `rateLimited`, `unavailable`, `credential_absent`, `credential_expired`, or `credential_unavailable`. The nine reset fields listed above. No response body, credential, account identifier, exact usage percentage, or date.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `antiburn.claude_login_observed`         | A Claude live-usage check produces a refresh outcome, refresh-eligibility decision, or selected Keychain-read failure that differs from the last one queued during this run. Background and visible checks both report. Ordinary successful login reads emit nothing.                                                                                                                                                                                                                                                                                                                                                        | `label` — `refreshed`, `unchanged`, `sign_in_required`, `cli_missing`, `gated`, `keychain_metadata_failed`, or `keychain_secret_missing`. `detail` — for a login decision, its reason: `expired`, `pre_expiry`, or `cannot_refresh` (no usable refresh token; the owner is not launched); absent for the two Keychain outcomes. No token, refresh token, Keychain value, path, account identifier, or CLI output.                                                                                                                                                                                                                                                                                                                                                                      |
| `antiburn.usage_observed`                | An ordinary live-usage refresh — a background tick or a visible one — publishes a usage window for a provider that is online and not hidden. Reports the first observation for each `(provider, window role)` pair in a run, then only when that pair's band changes. A provider that fails this pass has no window to report and its last reported band is left alone. Reveals which providers are enabled, at worst a handful of times per install per day.                                                                                                                                                                | `label` — `anthropic`, `openai`, or `google`, the same vocabulary `live_usage_state_observed` uses. `detail` — `short` or `long`, the window's role. `usageBand` — `below_80`, `80_to_under_100`, `at_limit`, or `unknown`. A window without an authoritative figure still reports; the band is coarse enough to stay useful either way. No percentage, timestamp, window id, scope, account, or model name.                                                                                                                                                                                                                                                                                                                                                                           |
| `antiburn.limit_factor_observed`         | A background factor-learning pass produces a learned dollars-per-percent factor for a `(provider, lane)` pair. Reports the first observation for each pair in this run, then only when its `(plan, factor band, residual band)` tuple changes, and never more than once every 24 hours for the same pair even across a genuine change. Reveals a coarse sense of plan mix and estimate accuracy per provider and lane, at worst a handful of times per install per day.                                                                                                                                                      | `label` — `anthropic`, `openai`, or `google`. `detail` — `short` or `long`, the lane, or `model` for a supplemental weekly window scoped to one model, such as Claude's "Fable" limit. `plan` — the mapped plan vocabulary, including Claude's `max_5x` and `max_20x` and OpenAI's `prolite` where the provider reports those reviewed values. `factorBand` — the log-spaced dollars-per-percent band. `residualBand` — how far the meter and the estimate disagree. No dollar amount, percentage, account, model name, or timestamp.                                                                                                                                                                                                                                                  |
| `antiburn.quota_window_closed`           | A background learning pass or scheduled usage check finds an unreported quota window with an observed `period_id` that closed within the last 14 days. A durable marker limits each window to one event. This measures the accuracy of the dollars-only estimate and shared-meter model by provider, lane, and plan. | `label` — `anthropic`, `openai`, or `google`. `detail` — `short` or `long`, the lane, or `model` for a supplemental weekly window scoped to one model. `plan` — the same mapped plan vocabulary `limit_factor_observed` uses, from the window's own last observation. `usageBand` — the window's meter peak, `below_80`, `80_to_under_100`, `at_limit`, or `unknown`. `bucket` — the window's count of meter regressions, bucketed. `estimateBias` — the dollars-only estimate against the window's last reading, signed and banded. `unexplainedBand` — the shared-meter model's unexplained rise as a share of the last reading. `readingCoverage` — whether a reading covered the window's own end. No dollar amount, exact percentage, account, model name, session, or timestamp. |
| `antiburn.resource_usage_observed`       | The first sample occurs when resource analytics starts, followed by a five-minute cadence. Missed ticks are skipped, and reads never overlap or catch up. A delayed read can be followed soon by the next scheduled tick. The first sample at or after one monotonic hour closes the reporting window, which can be longer after suspension or a delayed tick. At most 24 summaries occur in 24 continuously running hours. Disabling analytics immediately resets the window and baseline, and late work cannot report. There is no exit flush. This background health event does not establish a user visit or engagement. | `resourceUsage` — the closed thirteen-field summary above. No renderer count, whole-machine information, work content, path, credential, exact byte count, or exact percentage. The summary enters the existing bounded analytics queue; it creates no separate request path.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `antiburn.burn_check_auto_fix_reviewed`  | A deliberate Fix request reaches a typed preparation result. A successful result means the bounded review is visible.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | `detail` — `ready`, `stale`, `expired`, `conflict`, `unavailable`, or `failed`. No setting, current or proposed value, model, path, action ID, or private error.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `antiburn.burn_check_auto_fix_confirmed` | The reader selects Apply change in the visible Auto Fix review.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | No event-specific properties.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `antiburn.burn_check_auto_fix_completed` | The confirmed Auto Fix command reaches a typed result.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | `detail` — `applied_awaiting_verification`, `applied_verification_unavailable`, `recovery_needed`, `stale`, `expired`, `conflict`, `unavailable`, or `failed`. No prepared-operation ID, watch ID, setting, model, path, or private error.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `antiburn.burn_check_prompt_prepared`    | Each accepted explicit Copy fix prompt click prepares fresh text and reports one terminal typed preparation result. An internal stale-data retry remains part of that click. Eligible deterministic checks can enroll or reuse action attempts. Copy alone starts no verification and claims no savings.                                                                                                                                                                                                                                                                                                                     | `detail`: `ready`, `stale`, `expired`, `unavailable`, or `failed`. No check label, prompt, resource or model string, path, action, watch, or reference ID.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `antiburn.burn_check_prompt_copied`      | The native clipboard write succeeds for an accepted explicit Copy click. At most one copy event fires for that click. A clipboard failure emits no success; a later click prepares fresh text and can emit a new preparation/copy pair.                                                                                                                                                                                                                                                                                                                                                                                      | No event-specific properties. No check label, prompt, path, work content, or identifier.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `antiburn.burn_check_outcome_observed`   | `verified` fires only from an active win returned by the backend when its detector is visibly Passing and unsnoozed. Backend wins are exact current fixed cycles with a fixed verification result and verified evidence boundary. `recurred` fires only when a deliberately expanded, unsnoozed target visibly has recurrence, after that check's targets were deliberately loaded; recurrence does not require the category to remain Passed. Background verification, hidden rows, and snoozed checks emit nothing.                                                                                                        | `detail` — `verified` means the visible Passed transition; `recurred` means a visible regression. `origin` — `passive` or `action`, which describes how the independent watch started and does not claim causation. No finding, action, watch, cycle, reference, sample, or evidence revision; no exact tokens or costs.                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `antiburn.session_filter_selected`       | Legacy releases: the Sessions sidebar filter changes to a different selection. Fires only on an actual change; restoring the persisted filter when the window opens emits nothing.                                                                                                                                                                                                                                                                                                                                                                                                                                           | `label` — `notable`, `material`, `agent`, `failing`, `passing`, or `all`. `detail` — the selected harness slug, only when `label` is `agent` and the harness is one antiburn's fixed agent list recognizes; a harness this build does not recognize sends `label` `agent` with no `detail`. No session, title, repository, or count.                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `antiburn.session_filters_changed`       | A deliberate change in the contextual Sessions filters. One event per changed gesture, including Clear all and All agents; none for restores, refreshes, or no-ops. Records intent, not persistence success.                                                                                                                                                                                                                                                                                                                                                                                                                 | `label` — `agent_added`, `agent_removed`, `agents_all`, `result_failing`, `result_passing`, `result_all`, `spend_notable`, `spend_material`, `spend_all`, `cloud_sync_all`, `cloud_sync_local`, `cloud_sync_synced`, or `cleared_all`. Optional `detail` — a known agent slug, only for agent add/remove. No raw filter string, selected-agent array, session identity, count, cost, or threshold.                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `antiburn.quota_incidents_observed`      | Settings → Insights returns an assessed quota-pressure section, once per limit kind whose bucketed hit count differs from the last one reported for that kind during this run.                                                                                                                                                                                                                                                                                                                                                                                                                                               | `label` — `rolling_window`, `weekly`, `model_specific`, `weighted_usage`, `rate_limit`, or `usage_limit`. `bucket` — deduplicated hits for that limit kind. No model name, session identifier, or message text.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `antiburn.provider_incidents_observed`   | Settings → Insights returns an assessed provider-incidents section, once per incident kind whose bucketed hit count differs from the last one reported for that kind during this run.                                                                                                                                                                                                                                                                                                                                                                                                                                        | `label` — `capacity`, `server_error`, or `connection`. `bucket` — deduplicated hits for that incident kind. No model name, session identifier, or message text.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `antiburn.provider_incidents_ingested`   | The background evidence worker publishes a session whose transcript gained an incident in the last two hours that its previously published evidence did not carry. One event per incident kind per publish. A re-parse of unchanged evidence, an incident older than two hours, and a session opened in the UI all emit nothing.                                                                                                                                                                                                                                                                                             | `label` — the agent that recorded the session, the same fixed list `session_opened` uses. `detail` — `capacity`, `server_error`, `connection`, `rate_limit`, or `usage_limit`. `bucket` — bucketed count of new incidents. No model name, session identifier, timestamp, path, or message text.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `antiburn.navigation_history_moved`      | Back or Forward successfully restores a main-window destination. Disabled controls and history boundaries emit nothing.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | `label` — `back` or `forward`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `antiburn.app_search_opened`             | The reader opens the main-window command palette. Duplicate opens and rerenders emit nothing.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | No properties.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `antiburn.app_search_result_opened`      | A selected catalog result completes navigation or a Settings open request succeeds. This does not imply that data loaded or a setting changed.                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | `label` — `view`, `setting`, or `check`. Agents, Sessions, and Checks controls report `setting`. No query, result identity, title, or path.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `antiburn.promotion_interaction`         | A registered production promotion appears or a reader completes an action. Count each visible screen and each successful action label once per panel opening. Record an explicit sidebar dismissal once after the local profile saves it. For Teams, `primary_activated` records a successful handoff of Start for free to the browser. It cannot confirm a signup.                                                                                                                                                                                                                                                          | `label` — `announcement_viewed`, `setup_viewed`, `primary_activated`, `learn_more_activated`, `command_copied`, `dismissed`, or `launcher_dismissed`. `origin` — `automatic` or `user` for the opening, always `user` for sidebar dismissal. `detail` — `antiburn_cloud` (Teams) or `claude_mod`. No promotion ID, revision, YAML content, URL, command, or asset path. Copying a command does not prove installation.                                                                                                                                                                                                                                                                                                                                                                 |
| `antiburn.usage_limits_interaction`      | A reader opens or closes the sidebar Usage limits modal, pins or unpins an item, changes its display, refreshes limits, enables live usage, or opens Usage settings. Async actions report success or failure after they settle. Automatic default pins and render updates emit nothing.                                                                                                                                                                                                                                                                                                                                      | `label` — `opened`, `closed`, `pin_added`, `pin_removed`, `appearance_dials`, `appearance_bars`, `refresh_succeeded`, `refresh_failed`, `enable_succeeded`, `enable_failed`, `settings_opened`, or `settings_open_failed`. No provider, account, display name, window, percentage, path, or error text.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `antiburn.interface_scale_changed`       | A different application interface size preset is saved. Initial load, automatic restoration, a repeated edge shortcut, and a generic Settings save emit nothing.                                                                                                                                                                                                                                                                                                                                                                                                                                                             | `label` — `90`, `100`, `110`, `125`, `150`, `175`, or `200`. `detail` — `settings`, `shortcut`, or `menu`, the closed route that requested the saved change. No window dimensions, display details, DPI, content, or identifier.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `antiburn.ignored_instruction_lifecycle` | A changed master enablement value is saved, a provider save, switch, connection removal, or credential removal succeeds, or an explicit connection test settles. No assessment or history events.                                                                                                                                                                                                                                                                                                                                                                                                                            | `label`: `enablement` with `detail`: `enabled`/`disabled`, or a closed decision-provider tuple from the model-based check table above. No key, endpoint, model, session, text, or private error.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `antiburn.first_run_step_reached`        | A new install's first-run Overview reaches a fixed funnel step. Each step is reported at most once per first run.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | `label` — `started`, `found`, `read`, `checked`, or `result`. `bucket` — the discovery pass's session count, present only when `label` is `found`. `detail` — `empty`, `checks_disabled`, `not_assessed`, `clean`, or `fixes_found`, present only when `label` is `result`. Clean requires a confirmed pass and no findings; it covers assessed work only. No folder path, session identity, or finding detail.                                                                                                                                                                                                                                                                                                                                                                        |
| `antiburn.first_run_action`              | A deliberate action in the first-run Overview completes.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | `label` — `folder_access_requested`, `folder_access_granted`, `live_usage_started`, or `live_usage_skipped`. `enhance_opened` and `include_non_repo_folders` remain accepted for compatibility but are no longer emitted here. No folder path or account identity.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `antiburn.first_run_finished`            | The shell saved `onboardingCompleted` as true after the first-run Overview's result first showed. Reported once per first run, only on a successful save.                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | No event-specific properties.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `antiburn.step_settings_viewed`          | A progress step's settings become visible in the first-run takeover's "Show settings" disclosure. One event per exposure, not per re-render. `limits` only ever reports `first_run`: after the first run its settings live in Settings → Usage, which reports its own `settings_pane_viewed` instead.                                                                                                                                                                                                                                                                                                                        | `label` — `agents`, `limits`, `sessions`, or `checks`. `detail` — `first_run`. No control identity or value.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `antiburn.check_enablement_saved`        | One deterministic check's enabled preference changes and is saved successfully. No-op requests, failed saves, startup restoration, migration, and UI remounts emit nothing.                                                                                                                                                                                                                                                                                                                                                                                                                                                  | `label`: `sessions_over_depth`, `model_overthinking`, `overpowered_subagents`, `unused_mcp_servers`, `unused_built_in_tools`, `unused_skills`, `old_model_usage`, `overuse_of_fast_mode`, or `cache_churn`. `detail`: `enabled` or `disabled`. No finding, session, project, path, API key, provider state, or work content.                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `antiburn.memory_action`                 | A memory action in the Memories view settles: reveal, delete (archive), undo (restore), or removal of a dangling index line.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `label` — `reveal`, `archive`, `restore`, `remove_index_line`, or `open_from_session`. `detail` — `succeeded`, `failed`, `changed_on_disk`, or `unsupported`. No path, memory name, content, project, or error text.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |

First-run results distinguish no sessions (`empty`), no enabled checks
(`checks_disabled`), and enabled checks with no confirmed pass or finding
(`not_assessed`). Waiting, errors, and assessments without a status write do not
become clean. A confirmed finding takes priority over passes. A mixed report
with confirmed passes and waiting, errored, or unassessed checks can report
`clean` when it has no findings; this describes the assessed subset, not complete
coverage. Segment this rule and `not_assessed` at the first app version that
ships them. Earlier `clean` events can include reports with no confirmed pass.

Several events are deliberately not sent once per occurrence. A full scan result
that repeats the last bucket is dropped, so a machine left running does not
report the same range after every reconciliation and a machine stuck failing
does not report the same failure after every full pass. What survives is the
first full pass of each run, every crossing of a bucket boundary, and every move
into or out of failure. Scoped watcher passes emit neither scan event and do not
change this comparison. The unrecognized-record event likewise reports only a
changed `(label, bucket, unrecognizedTypes)` outcome, so a newly observed type
name is a reportable change even when the label and bucket stay the same. A
clean cohort updates that in-memory comparison without sending an event, so a
later return to unknown vocabulary is visible.

Visible-use events start only after native visibility succeeds. A surface state
is reported at most once per distinct state in one exposure, and hidden or stale
asynchronous results emit nothing. The ten-second loading timeout runs only
while the surface is visible. The Settings → Checks pane establishes
deliberate core use: `settings_pane_viewed` with label `checks` is the signal.
Other Settings-only visits remain outside the return-use denominator.

The main Burn Checks workspace uses the same exposure rules. A report is
`ready` only when at least one check has a finding or a clean result; an all
unassessed report is `empty`. Hidden or inactive main-window sections do not
report exposure, state, or watch outcomes. Verified events come only from the
backend's active wins after the visible report confirms that the detector is
Passing and unsnoozed; target-row data cannot create a verified event. Each
`verified` or `recurred` plus `passive` or `action` tuple is reported at most once
per visible exposure, so multiple targets, cycles, and refreshes collapse to the
same coarse event. The workspace can emit at most one view, four distinct
surface states, four watch outcome tuples, and the events caused by deliberate
action attempts in one exposure. Refreshes and background verification are not
engagement.

Auto Fix preparation, confirmation, and command result remain separate because
each answers a different funnel step. The UI suppresses a second in-flight
request. A later retry is a new deliberate attempt. Every accepted explicit Copy
click prepares fresh text and emits one terminal `burn_check_prompt_prepared`,
including retries after clipboard failure and repeated copies after success.
An internal stale-data retry emits no extra event. Each click emits one
`burn_check_prompt_copied` only if its native clipboard write succeeds. Named
M/B/K target rows use these same bounded action events. The events do not add the
resource kind, resource name, estimate, scope, path, or session sample.

Prompt-count reports must segment at the first shipping app version with fresh
preparation per click. Earlier counts use different retry and repeat rules and
do not measure the same unit.

Generic prompt preparation/copy events carry no check label. Clipboard success
does not prove that a user ran the prompt, repaired a session, or reduced burn.

Provider states are reported only on Activity and for deliberate provider
previews and user-opened HUD exposures. The renderer suppresses duplicate
provider states in an exposure, and the shell suppresses the same provider and
state within a bounded 30-minute deliberate visit.
`no_credentials` is reported only for Claude when the shell proves the
Desktop-only state: Claude Desktop is installed, no Claude Code or Pi login
exists, and no `claude` command is on `PATH`. An empty provider result does
not report it.

`login_recovering` is reported when a login expired but can recover without
a new sign-in: the source reports `credentialExpired` or `refreshPending`.
The surface keeps the last reading dimmed, so the event comes with `stale`
when a reading exists. Before this value, the same state reported
`authentication`. Reports must segment `authentication` by app version.

The Claude login event answers one reliability question: does the Claude CLI
refresh keep Claude usage readable, and how often does a reader have to sign in
again? It reports changed refresh outcomes, refresh-eligibility decisions, and
selected Keychain-read failures. It does not report every successful login read.
The shell keeps at most sixteen pending outcomes between checks and drops the rest.
`keychain_metadata_failed` means the macOS Keychain attribute read failed within
its bounded retry budget; `keychain_secret_missing` means the attribute read found the
item but the secret read did not. `gated` means the refresh did not run; it does
not identify why. `sign_in_required` with `cannot_refresh` means no usable
refresh token exists, so the owner is not launched. A missing access token with
a usable refresh token can still recover through its owner. A refresh timeout
without verified credential evidence does not prove that a new sign-in is
required. Reports start at the first shipping app version with this event;
it is not an owner-launch counter.

The Claude limit-reset event reports the first observation in a run and then
only a changed observation. It calls the same provider usage endpoint through a
separate `at_wall=1&skip_spend=1` GET after the ordinary usage result has already
been published. It runs only when analytics is configured and enabled, live
usage is active, and Claude is visible. A 429 from either Claude usage request
defers the probe; the probe also honors a numeric `Retry-After` value. The app
does not invoke the reset operation. The diagnostic response can
therefore affect only this analytics event, never the displayed usage result,
notifications, or provider cache.

The event's usage band comes from the diagnostic response itself. That keeps an
80–99% or at-limit observation aligned with the reset fields it describes. The
event preserves missing, null, and malformed field states, and keeps eligibility,
experiment membership, arm, and availability separate so contradictory server
states remain visible. It sends only the presence of `next_available_at`, because
the exact date adds little diagnostic value and reveals more timing detail.

`antiburn.usage_observed` answers a narrower, provider-agnostic question the
Claude reset diagnostic cannot: how often installs run near or at a limit, per
provider and per window, across every provider antiburn can meter — not only
Claude. It fires wherever the Claude reset probe's own gates already fire —
analytics configured and enabled, live usage active, the provider not
hidden — but at the boundary every ordinary refresh publishes its snapshot
from, background ticks and popover-triggered refreshes alike. Only a
provider's short (five-hour or session) and long (weekly or billing-period)
windows are in scope; a supplemental or provider-specific window is not part
of this coarse picture. A provider with both windows reports both, once each,
the first time they are seen in a run and again only when a window's band
changes; a provider that fails a pass contributes nothing and does not clear
what was last reported for it, so a transient failure cannot be mistaken for a
drop back below the limit. Windows the provider marked non-authoritative —
derived rather than stated — still report, because a coarse band tolerates
that imprecision better than the exact percentage the Usage surface shows.

`antiburn.limit_factor_observed` reports on the background learning pass that
turns meter readings and priced turns into the dollars-per-percent factor the
session list's badge uses.
It fires once per `(provider, lane)` pair the pass touched, mapping the
provider's own plan and, for Claude, its reviewed tier through the closed
vocabulary above rather than sending either string verbatim, and reducing the
factor and its residual to bands. Every model-scoped weekly lane, such as
Claude's supplemental "Fable" window, reports `detail=model`; the model name
and its slug never travel with the event. A
provider account is never named: an install with more than one account on the
same provider and lane reports only whichever account the pass reaches first,
so the event answers "what plans and accuracy bands exist across installs",
never "which account". The 24-hour floor between events for the same pair
holds even across a genuine band change, so a factor bouncing between two
adjacent bands cannot report more than once a day.

The mapping change applies to the first release that contains it. Earlier
events that report `max` or `other` cannot be split into Max tiers or Pro Lite
after delivery. Reports must segment the new values by app version.

`antiburn.quota_window_closed` measures how well the factor and shared-meter
model explained a finished window. A learning pass checks the lanes it touched.
When no learning is due, the scheduled usage check also checks recent lanes.
This covers resets without a new reading. Both paths look back at most 14 days
for a window whose reset has already passed, that carries an observed
`period_id` — never a cadence-extrapolated or turn-gap-inferred one — and that
has not yet reported. A durable per-period marker, not an in-memory
comparison, enforces "at most once, ever": once a window's marker is written,
no later pass can report it again, even after the app restarts. The account
identity that selects which window to look at never reaches the event, the
same narrowing `limit_factor_observed` applies.

The `inert_capped` label covers either too many distinct unknown types or one
type name that exceeds the local string limit. From the next release after
0.5.0, `unrecognizedTypes` carries up to 16 of those names, sanitized rather
than reviewed against a closed vocabulary: each must be non-empty, ASCII, at
most 64 bytes, and drawn from `[A-Za-z0-9_.:/-]`, or it is replaced by the
fixed sentinel `<rejected>` before it leaves this machine. This is a
deliberate, narrow exception to the closed-vocabulary rule the rest of this
file describes — the names are runtime schema vocabulary the local engine
already reports in the Insights coverage note and diagnostics, not text a
reader typed, so sending the sanitized name itself is how a maintainer learns
which new record type an agent has started writing. Earlier app versions sent
no names at all; an event from one of those versions has no
`unrecognizedTypes` field, and its absence must not be read as "no unknown
types were observed" — it means the version predates this field.

This event is sampled only when a reader opens Settings → Insights. A request
can also join a report reduction already in flight. Its buckets are therefore
not a population rate and must not be interpreted as one.

That is the complete list of what this build sends. More events may be added
later, and the table is not a courtesy when they are: a test
(`the_documented_catalog_matches_the_code`) fails the build if an event exists
in the code and not in this table, so what you are reading is enforced rather
than maintained.

### Desktop promotions

The Teams announcement uses `antiburn.promotion_interaction` when Desktop
analytics is enabled. It records the panel view, successful link opens, and
explicit dismissals. The sidebar card appearing alone does not count as a view.

Selecting **Start for free** opens signup with `case=teams` and four fixed
campaign tags (`utm_source=desktop`, `utm_medium=in_app`,
`utm_campaign=antiburn_cloud`, and `utm_content=start_for_free`). Everyone
opens the same link, including people who disable Desktop analytics. The URL
contains no user, installation, or session identifier. The
[measurement contract](analytics-measurement.md#desktop-promotions) describes
what these events and tags can establish.

### Sidebar GitHub sign-in

Each event sets `label` to `sidebar`. The Cloud Dev simulator emits none of these events.

- `antiburn.reauth_prompt_viewed` records the first visible **Sign in** button during a sign-in requirement. It has no `detail`. Hiding the window, closing the drawer, or cancelling and retrying does not repeat the view.
- `antiburn.reauth_action_taken` records each accepted `sign_in` or `cancel` action in `detail`. A failed attempt also records `open_recovery` when Desktop requests **Settings → Sessions**. This request does not confirm the window opened.
- `antiburn.reauth_outcome` reports at most one `success`, `cancelled`, or `failure` in `detail` for each sidebar attempt. Independent account changes and automatic reconnects do not count as attempts.

Only deliberate sign-in and cancel actions extend the analytics session.
Beyond the standard envelope, these events carry no account, request, error,
or credential data.

### Desktop links

| Event                      | When it is captured                                                                                                                              | Event-specific properties                                                                                                   |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------- |
| `antiburn.app_link_opened` | An accepted `antiburn://` link opens its window. A link counts when that window is already open. An ignored link or a failed open emits nothing. | `label` is the fixed route, `sign_in`. `detail` is what the reader finds: `setup`, `waiting`, `signed_in`, or `signed_out`. |

The event does not carry the link, the website or app that sent it, or an
account detail beyond the standard envelope. The
[link measurement contract](analytics-measurement.md#desktop-links) defines the
reports and their limits.

### Desktop onboarding

| Event                               | When it is captured                                                                                                                                                                                                                    | Event-specific properties                                                                                                                                                                                                                                                                                                         |
| ----------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `antiburn.onboarding_screen_viewed` | An onboarding screen becomes visible. Returning to a screen or reopening a saved draft can produce another view.                                                                                                                       | `label` is `welcome`, `sessions`, `limits`, `hud`, `checks`, `cloud`, `cloud_unavailable` (legacy), `cloud_handoff`, `cloud_identity`, `cloud_folders`, `cloud_sync` (legacy), or `cloud_complete`.                                                                                                                               |
| `antiburn.onboarding_action_taken`  | The onboarding flow accepts an explicit navigation or Cloud/local choice, or the shell dismisses the window at the reader's request. Cloud folder selection reports start; background sync does not add a screen or recovery controls. | `label` is the action's screen or the last saved screen on dismissal. `detail` is `get_started`, `continue`, `back`, `dismissed`, `use_locally`, `set_up_cloud`, `learn_more`, `sign_in`, `cancel`, `retry`, `add_folder`, `select_folder`, `start_sync`, `check_status` (legacy), `cancel_sync` (legacy), `done`, or `sign_out`. |
| `antiburn.onboarding_cloud_outcome` | A Cloud operation reports a new status. Earlier versions also report reaching the unavailable screen.                                                                                                                                  | `detail` is `opening`, `waiting`, `returned`, `cancelled`, `expired`, `browser_failed`, `offline`, `credential_failed`, `signed_in`, `signed_out`, `unavailable`, `accepted`, `partial`, or `failed`.                                                                                                                             |
| `antiburn.onboarding_completed`     | The desktop shell saves the change from incomplete to complete after the reader finishes onboarding.                                                                                                                                   | No event-specific properties.                                                                                                                                                                                                                                                                                                     |

Onboarding events contain no session or folder information, identifiers beyond
the standard analytics envelope, account details, or credentials. The Cloud
outcome describes observed operation status. `returned` is a legacy marketing-return
value; current Learn more opens a plain external link and emits no return or waiting
outcome. `signed_in` requires native account verification. Authentication rejection
and invalid responses emit `failed`; this value does not establish a sync attempt.
Sync statuses `accepted` and `partial` are reserved until the separately gated sync
backend records native outcomes. Production sync outcome recording is not implemented.
Synthetic review fixtures do not report success outcomes.
Onboarding **Start syncing** emits `start_sync`. It measures an explicit action,
not saved consent, content capture, or upload acceptance. Settings capture
actions emit no dedicated outcome event. These events include no request IDs,
source IDs, roots, or content.
No callback URLs or authorization codes are collected. The
[onboarding measurement contract](analytics-measurement.md#desktop-onboarding)
defines how to count **Back** and **Use locally for now**.

## What the endpoint also records

The first-party endpoint stores the request IP address and user-agent with each
raw event. Raw events have no automatic deletion schedule and are retained until
the operator deletes them. See the [privacy policy](privacy-policy.md).

### Session controls

| Event                                      | When it fires                                                                                                     | Properties                                                                                           |
| ------------------------------------------ | ----------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------- |
| `antiburn.session_detail_viewed`           | A selected session detail is visible in the main window.                                                          | `sessionContext`, `sessionVisitId`, and `origin` of `user` or `automatic`.                           |
| `antiburn.session_detail_tab_selected`     | You switch detail pills in the main window.                                                                       | `label` is `context`, `cost`, or `tools`, with context and visit ID.                                 |
| `antiburn.session_detail_interaction`      | You activate a session detail control.                                                                            | The fixed action in [Session controls](#session-controls), with context and visit ID.                |
| `antiburn.session_filter_interaction`      | You activate a search or Sessions filter control.                                                                 | The fixed action in [Session controls](#session-controls).                                           |
| `antiburn.session_filter_results_observed` | A visible, deliberately filtered list has no matches yet, or no matches after the available results are resolved. | `label` is `results_pending` or `no_matches`.                                                        |
| `antiburn.session_metric_selected`         | You switch the metric displayed on session rows.                                                                  | `label` is `cost`, `weekly_percent`, or `five_hour_percent`. `detail` is `popover` or `main_window`. |
| `antiburn.burn_check_reminder_completed`   | An explicit Burn Check snooze or unsnooze attempt settles.                                                        | `label` is `week`, `month`, `forever`, or `unsnooze`. `detail` is `succeeded` or `failed`.           |

The visit ID is generated at a popover click or when main-window detail becomes
visible. An accepted popover open carries the click's ID into the resulting
visit. The ID changes when you switch sessions or reopen a concealed detail.
Turning analytics off ends the current visit. Turning it back on starts a new
visit if detail is visible.
The app keeps the active association in memory. Captured events follow the
same queue and retention rules as other analytics. Main-window detail readiness
can include this ID on `antiburn.surface_state_observed`.

Session context includes these categories:

- Environment is `native`, `wsl`, or `remote`.
- Activity is `active`, `inactive`, or `unknown`. Session kind is `session` or `subagent`.
- Entry route is `popover`, `session_list`, `filtered_list`, `adjacent`, `related`,
  `burn_check_sample`, `history`, `automatic`, or `return`.
- Recency is `up_to_3h`, `over_3h_to_24h`, `over_24h_to_7d`, `over_7d`, or `unknown`.
- The check badge category is `passing`, `failing`, `mixed`, or `unknown`. It
  reflects the available presentation after snoozes. Individual check results stay local.

Detail action labels are `fork_menu_opened`, `open_parent`, `open_child`,
`open_subagent`, `open_orchestrator`, `reveal_transcript`, `copy_path`,
`copy_discussion_prompt`, `request_removal`,
`open_project_folder`, `copy_project_path`, `open_quota`, `open_memory`,
`pin_cost_series`, and `limits_expanded`.

Search and filter labels are `search_field_clicked`, `search_dismissed`,
`search_dismissed_no_results`, `search_dismissed_results_unavailable`,
`search_dismissed_with_results`,
`search_retry_checks`, `search_sessions_attempted`, `search_agent_attempted`,
`search_settings_attempted`, `search_sessions_opened`, `search_agent_opened`,
`search_settings_opened`, `filter_menu_opened`, `filter_menu_dismissed`,
`all_agents`, `agent_option`, `result_all`, `result_passing`, `result_failing`,
`spend_all`, `spend_notable`, `spend_material`, `remove_agent_chip`,
`remove_result_chip`, `remove_spend_chip`, `cloud_sync_all`, `cloud_sync_local`,
`cloud_sync_synced`, `remove_cloud_sync_chip`, `clear_filters`,
`change_time_range`, `find_older_matches`, and `retry_list`.
These events carry no query, filter combinations, session context, or visit ID.
When an edited search is dismissed with an empty result list, the outcome is
`search_dismissed_results_unavailable` while check availability is loading
or unavailable. A settled, successful availability read permits
`search_dismissed_no_results`.

## Verifying this yourself

Everything above is checkable on your own machine.

**Confirm a default development build sends nothing.** Run `pnpm dev` from
`apps/desktop`. The analytics client is excluded from the build, so no analytics
UI appears and nothing is queued or sent.

**Watch what a configured build actually sends.** Use an isolated test profile
and synthetic data only. This local collector prints request bodies, which
can contain account IDs and profile details. Do not share its output.

```bash
node --input-type=module <<'JS'
import { createServer } from "node:http";
const server = createServer(async (request, response) => {
  if (request.method !== "POST") {
    response.writeHead(405).end();
    return;
  }
  request.setEncoding("utf8");
  let body = "";
  try {
    for await (const part of request) {
      body += part;
      if (body.length > 64 * 1024) {
        response.writeHead(413).end();
        return;
      }
    }
  } catch {
    response.destroy();
    return;
  }
  console.log(request.url, body);
  response.writeHead(200).end();
});
server.listen(8787, "127.0.0.1");
JS
```

Then build against it. Plain `http` is accepted only on loopback, which exists
for exactly this:

```bash
cd apps/desktop
ANTIBURN_ANALYTICS_URL=http://127.0.0.1:8787 \
ANTIBURN_ANALYTICS_OPERATOR="Local development" \
pnpm tauri dev --features analytics --config src-tauri/tauri.debug.conf.json
```

To verify session analytics, open a session from the popover, switch a detail
pill, and activate a detail control. Compare the POST bodies for the click,
view, readiness, and action. They share a visit ID. Reopen the detail and
confirm the new ID. Use search and filters and verify their events omit the
visit ID. Switch a list metric and exercise a Burn Check reminder. After
signing out and turning analytics off in the test profile, repeat these
actions and confirm that new usage events stop.

An empty queue makes no periodic network request. The first queued event starts
a one-minute delivery timer; later arrivals do not move it. Reaching 50 queued
events makes delivery due immediately. A pass sends at most 50 requests. If
rows remain after a successful pass, the next pass waits a protected minute.

A failed request stops the pass and retries after 1, 2, 4, 8, then at most 15
minutes. Five failed attempts discard a row. The queue keeps the newest 500
rows. Desktop checks delivery eligibility before each request. Linked events
and ID-only account links remain eligible after signed-out opt-out.

**Read the queue on disk.** Nothing is hidden from you; the events wait in the
app's own database:

```bash
sqlite3 ~/Library/Application\ Support/ai.antiburn.desktop/antiburn-debug.sqlite3 "SELECT id, name, attempts, payload FROM analytics_event; SELECT install_id, minted_at FROM analytics_identity;"
```

**Check opt-out.** While signed out, turn the control off in Settings → Privacy.
After cleanup, repeat the query. The current installation ID and unlinked rows
should be gone. Previously linked rows can remain with their original IDs.
Use synthetic accounts and a local test endpoint to check that only matching
identify requests carry traits and requests started after sign-out carry none.

## Where this lives in the code

| Concern                                                   | File                                                                       |
| --------------------------------------------------------- | -------------------------------------------------------------------------- |
| Opt-out gates, queue, delivery                            | [`analytics/mod.rs`](../apps/desktop/src-tauri/src/analytics/mod.rs)       |
| The payload, and the closed field set                     | [`analytics/event.rs`](../apps/desktop/src-tauri/src/analytics/event.rs)   |
| Endpoint configuration, and why a clean checkout is inert | [`analytics/config.rs`](../apps/desktop/src-tauri/src/analytics/config.rs) |
| The setting, and the upgrade rule for existing installs   | [`store/mod.rs`](../apps/desktop/src-tauri/src/store/mod.rs)               |
| The reader-facing guide                                   | [Desktop analytics](https://antiburn.com/docs/analytics/)                  |

### Memory actions

`antiburn.memory_action` records each Memories view action once, after its native
operation settles. `properties.label` is `reveal`, `archive`, `restore`,
`remove_index_line`, or `open_from_session` (emitted when a session detail row
opens the Memories view); `properties.detail` is `succeeded`, `failed`,
`changed_on_disk` (a precondition failed and nothing was touched), or
`unsupported` (the platform cannot edit memories). It contains no path, file
name, project slug, memory content, or error text. Hover and expanding a row
emit nothing. A failed or refused operation never reports `succeeded`.

### Project folder actions

`antiburn.project_folder_action` records each explicit open or copy attempt after
its native operation settles. `properties.label` is `open` or `copy`;
`properties.detail` is `succeeded` or `failed`. It contains no path, folder name,
session identifier, or error text. Hover and keyboard inspection emit nothing.
A successful open means the OS accepted the request, not that the user viewed
the folder. Failed requests remain retryable. This event measures action use and
failure rates among reporting installations, not folder-panel exposure.

### Agents summary exposure

The main-window Agents page uses the existing `surface_viewed` and
`surface_state_observed` events with the closed `agents` surface label. It reports
only while the page is selected and the main window is visible. A discovery row
with sessions is `ready`; completed discovery without sessions is `empty`.
Unsettled discovery can report `loading_timeout` after ten seconds. Leaving the
page ends the exposure. These events contain no agent names, counts, or paths and
do not establish that a session link was followed.

## Retired FTUE events

The FTUE removal stops emissions of `antiburn.first_run_step_reached`,
`antiburn.first_run_action`, `antiburn.first_run_finished`, and
`antiburn.step_settings_viewed`. Their catalog entries describe historical data;
they do not describe current product behavior. Existing event decoding remains
compatible with queued historical records. Desktop onboarding has its own
event series. The earlier settings migration preserved explicit analytics
choices and the legacy analytics-off fallback when it removed
`onboardingCompleted`.

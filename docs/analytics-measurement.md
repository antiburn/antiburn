# Product analytics measurement contract

This guide defines event meaning, reporting denominators, privacy limits, and
validation at product boundaries. [analytics.md](analytics.md) owns the public
event catalog. A source contract does not prove collector ingestion, delivery
volume, or a production report.

## Observation limits

Surface and Settings-pane events record visible exposure and outcomes, not
attention or time spent. `no_credentials` is reported only for the Claude
Desktop-only state, proved by a local presence check. The delivery queue uses
bounded depth-triggered draining, retry delays, and a request budget.

Claude's `max` plan
can report `max_5x` or `max_20x` from its reviewed tier, and OpenAI's
`prolite` plan has its own value. Existing coarse values remain the
fallback for absent or unrecognized inputs. Reports must segment this mapping
by the first app version that contains it; earlier `max` and `other` events
cannot be split retrospectively.

The opt-out withdrawal event belongs to the consent transition. Its
durable queue row records the fixed signal before the stored preference changes;
one bounded final drain may deliver it, then Desktop removes the current
installation ID and pending unlinked events. Signed-in analytics is required.
The preference and environment override apply again after sign-out, but pending
linked events and ID-only account links can still arrive.
An offline or failed drain is an accepted miss and never retries after disable.
Use `antiburn.analytics_opted_out` to count observed withdrawals among
configured installations that had analytics enabled, and exclude it from
engagement, activation, retention, visit, and time-spent denominators. Segment
reports at the app-version boundary where this event ships. Missing identity,
environment-disabled, unconfigured, and crashed-before-delivery cases remain
unobserved; the event carries no properties beyond the standard envelope.

### Workspace information from Sessions settings

The event name `antiburn.cloud_waitlist_opened` also covers earlier builds
that linked to a waitlist. Group results by app version. Compare
distinct reporting installations that emitted it with those that viewed the
Sessions Settings pane in the same period. Browser handoff does not establish
page load, sign-up, or upload consent. Failed opens emit nothing. The event adds
no URL, account, session, or error fields to the standard envelope.

### Sidebar Usage limits interactions

`antiburn.usage_limits_interaction` measures explicit use of the pinned Usage
limits sidebar and its modal. It records modal open/close, pin add/remove,
dials/bars selection, and success/failure for refresh, live-usage enablement,
and opening Usage settings. Automatic default pins, repeated appearance values,
rendering, hover, and provider state changes emit nothing. Each label is from a
fixed native enum. The properties carry no provider, account, display name,
usage reading, path, or error text. Async outcome events count completed operations;
they do not count actions interrupted before a result. Reports must segment at
the first app version that ships this event.

Application interface size changes are recorded at the native persistence
boundary. The product question is which supported sizes readers choose and
whether they find the Settings, keyboard, or native-menu route. Reports use
the distribution of `antiburn.interface_scale_changed` by preset and source
among reporting installations. This guides preset and control placement; it
does not measure current adoption because automatic restoration emits nothing.
The event fires only after an atomic saved transition to another allowlisted
preset. Its `label` is one of `90`, `100`, `110`, `125`, `150`, `175`, or
`200`; its `detail` is `settings`, `shortcut`, or `menu`. Edge shortcuts,
repeated selections, startup restoration, generic Settings saves, failed
requests, and renderer reconciliation emit nothing. Maximum volume is one
event per successful user-requested change. It excludes window bounds, display
details, DPI, content, and work identifiers. Reports segment at the first app
version that includes this event.

## Source and diagnostic coverage

### OpenCode source versions

V1 and V2 retain one `opencode` agent category. Existing session-open,
session-filter, and visible-surface events cover use of their shared product
surfaces. They do not distinguish source versions or measure live V2 connection
success. Source binding, authentication, continuity, and schema diagnostics stay
local. This is an intentional measurement gap: the event contract has no reviewed
V2 connection event, and arbitrary YAML check IDs must not enter native check
events. No session IDs, native IDs, source paths, endpoint URLs, registration
credentials, or event payloads enter analytics. A future connection metric needs
its own closed states, deduplication rule, and event review before instrumentation.

### Background and diagnostic signals

Use only app versions that emit each signal. The public catalog identifies
current and legacy events; these rows explain interpretation limits, not
which producers are enabled.

| Signal                                                    | Reporting limit                                                                                                         |
| --------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| `app_launched`                                            | Includes unattended startup; it does not prove a visit or a new installation.                                           |
| `scan_completed`                                          | Full-pass outcomes and count buckets show coarse discovery health. Scoped passes do not establish scan-attempt counts.  |
| `setting_toggled`                                         | A saved control key does not establish direction, current adoption, or successful OS integration.                       |
| `session_opened`                                          | Records navigation intent before analysis loads, not successful detail rendering.                                       |
| `error_occurred`                                          | Suppressed repeated full-scan failures do not supply a general operation failure rate.                                  |
| `unrecognized_records_observed`                           | Settings Insights observations describe reader-selected cohorts, not population parser failure rates.                   |
| `claude_limit_reset_observed`                             | A gated, changed reset diagnostic is not evidence of a viewed or used reset.                                            |
| `quota_incidents_observed`, `provider_incidents_observed` | Report-time observations do not count incidents when they were ingested.                                                |
| `provider_incidents_ingested`                             | Counts installations that ingested fresh new incident evidence, not provider requests. A closed laptop reports nothing. |

Use the [event schema](../apps/desktop/src-tauri/src/analytics/event.rs) and
[recording boundary](../apps/desktop/src-tauri/src/analytics/mod.rs) with the
public catalog for exact properties and delivery gates.

## Measurement definitions

Use reporting installations, not people. Installation IDs persist across restarts
and upgrades without scheduled replacement. They reset on sign-out, account
switch, signed-out opt-out/re-enable or removal of local analytics state.
Account-linked events carry `userId` in the envelope, not in feature properties.
[Profile traits](analytics.md#account-links) belong only on identify requests.
Do not use account details, IP, user-agent, or device information to join
different installation IDs for installation metrics.

Segment reports at the first shipping app version without ID rotation. Earlier
builds replace IDs after 30 days; an upgrade preserves the current ID but cannot
recover earlier identities. A downgrade to an older build can resume rotation.

| Question                                           | Definition                                                                                                                                                                                                                                       | Decision supported                                               |
| -------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------- |
| Are people deliberately returning?                 | Daily/weekly distinct `anonymousId` with a user-initiated core `surface_viewed` event or `settings_pane_viewed` for `checks`. Exclude setup, other Settings-only visits, automatic restores, nudges merely appearing, and all background events. | Whether the core utility earns repeat attention.                 |
| Does setup lead to visible value?                  | Among distinct IDs completing a new setup flow, fraction that see a core surface with `ready` data within 24 hours of completion. Also report empty, error, and timeout outcomes.                                                                | Whether to improve setup or the first data experience.           |
| Which features get used?                           | Distinct IDs viewing each core surface divided by engaged reporting IDs in the same interval and supporting versions/platforms. Separate ready-data reach from view reach.                                                                       | Which surfaces merit investment or improved discovery.           |
| Do users return after value?                       | Among IDs first reaching ready data after new setup, observed return on day 1 and day 7 using deliberate core views. Include only cohorts whose full observation window has elapsed.                                                             | Whether activation translates into observed repeat use.          |
| Where does the experience fail?                    | Per surface, fraction of reporting exposed IDs with empty, error, or loading-timeout states. For explicit operations, compare terminal outcomes with attempts separately.                                                                        | Which reliability issues block adoption.                         |
| Does passive monitoring remain enabled and useful? | Report HUD/meter enablement, successful automatic exposure, data availability, and deliberate detail use separately.                                                                                                                             | Whether passive display features are configured and functioning. |

Use capture time for behavior, deduplicate retries by `messageId`, and allow a
documented late-arrival window before finalizing cohorts. Segment by app version
and OS so older builds and unsupported features do not enter new-event
denominators. Rotation in older builds, identity resets, and missing delivery
bias retention downward; a first-seen ID is not necessarily a new install. Opted-out and
unconfigured builds are unobserved, so analytics cannot establish total users,
opt-out rates, uninstalls, or precise long-term retention.

For activation and return cohorts, require ready data on a user-initiated
exposure. Automatic HUD restoration can establish that the display works, but
does not establish that the user has reached value through deliberate use.

For visit frequency, group only deliberate interaction events by installation
with a 30-minute inactivity gap. Background events do not refresh the wire
`sessionId` timeout, but they can still appear inside an interaction session.
Ignore background events when constructing visits. Segment `sessionId`-based
reports at the first shipping app version with the user-oriented timeout;
earlier builds refresh the timeout on every captured event.
Do not infer attention duration from gaps.
Neither tray visibility nor a persistent HUD proves that someone looked at it.

## Event measurement contracts

All names below use the `antiburn.` prefix. Dimensions use closed vocabularies,
not arbitrary strings or permission to upload
payloads. Use event-specific Rust types even when serializing into existing
`label`, `detail`, and `bucket` fields. Update disclosures for new meanings even
when the wire field count stays unchanged.

<a id="claude-mod-promotion-implemented"></a>

### Desktop promotions

Can local-only users discover Teams and open signup? Use
`antiburn.promotion_interaction` with `detail=antiburn_cloud` from the first
release that ships this campaign. Split results by `origin`. An automatic
announcement uses `automatic`, and a sidebar opening uses `user`. The panel
keeps that origin for the opening, including asynchronous actions.

| Teams label            | Count when                                             |
| ---------------------- | ------------------------------------------------------ |
| `announcement_viewed`  | The announcement becomes visible.                      |
| `learn_more_activated` | The browser opener succeeds for **How it works**.      |
| `primary_activated`    | The browser opener succeeds for **Start for free**.    |
| `dismissed`            | The reader explicitly closes the panel.                |
| `launcher_dismissed`   | The profile saves a new dismissal of the sidebar card. |

For each campaign, release window, and origin, use distinct reporting
installations with `announcement_viewed` as the denominator. Among those
installations, measure the share that subsequently opened each link or closed
the panel. These actions can overlap. **How it works** is optional. Report
`launcher_dismissed` separately because it can happen without a panel view.
It always has `user` origin and counts once per saved promotion ID per profile.
There is no sidebar impression event.

The shared renderer counts each visible screen and each successful action
label at most once per opening. A new opening is a new exposure. Teams can
emit one view and three actions per opening. Failed opens, hidden panels,
back navigation, and development-only promotions produce no corresponding
success, view, or dismissal. The existing analytics setting applies. The event
omits promotion IDs, revisions, YAML content, URLs, commands, and asset paths.

**Start for free** opens signup with `case=teams` and fixed tags
`utm_source=desktop`, `utm_medium=in_app`, `utm_campaign=antiburn_cloud`, and
`utm_content=start_for_free`. The link carries no Desktop identifier. A
successful handoff cannot establish page load or registration. Measure
completed signups separately on the website if it retains these tags through
registration. Compare aggregate campaign results without joining identities.

For Claude Mod (`detail=claude_mod`), use the same denominator to assess
interest and setup reach. Its additional labels are `setup_viewed` for a
visible setup screen and `command_copied` after a successful clipboard write.
This allows up to two views and four actions per opening. A copy indicates
intent only. Installation and use are outside the event contract.

### Visible use and value

The `first_run_*` and `step_settings_viewed` entries describe the legacy
Overview flow. Current desktop onboarding uses its separate event family below.

| Event/change                                   | Trigger and safe dimensions                                                                                                                                                                                                                                                                  | Owner and volume rule                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| ---------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `surface_viewed`                               | Successful reveal or visible navigation. `label`: `activity`, `session_detail`, `provider_preview`, `checks_preview`, `hud`, `hud_detail`, `settings`, or `quota`. `detail`: `user` or `automatic`.                                                                                          | Shell visibility transition plus surface controllers. One per actual transition; no event for prewarm, repeated show requests, data refresh, or hidden navigation. Only deliberate transitions qualify as engagement.                                                                                                                                                                                                                                                                        |
| `settings_pane_viewed`                         | Requested pane is selected and visible. `label`: the eight Settings pane IDs.                                                                                                                                                                                                                 | `SettingsWindowSession`, including first opening and external pane requests. One per visible pane transition, with duplicate requests suppressed.                                                                                                                                                                                                                                                                                                                                            |
| `step_settings_viewed`                         | A progress step's settings become visible in the first-run takeover's "Show settings" disclosure. `label`: `agents`, `limits`, `sessions`, or `checks`; `detail`: `first_run`.                                                                                                               | `StepSettingsDisclosure`. One per exposure (one open), not per re-render. `limits` only ever reports `first_run`.                                                                                                                                                                                                                                                                                                                                                                            |
| `surface_state_observed`                       | Data state presented on a visible surface. Same surface vocabulary; `detail`: `ready`, `empty`, `error`, or `loading_timeout`. Ready means a usable payload, not merely a mounted component or successful IPC response.                                                                      | Surface controllers after both visibility and data readiness. At most once per distinct state per surface exposure; ignore stale asynchronous results. Use a documented 10-second visible initial-load timeout, canceled when hidden; later ready data can still emit `ready`.                                                                                                                                                                                                               |
| `live_usage_state_observed`                    | A provider state is presented on Activity, a provider preview, or a user-opened HUD. `label`: `anthropic`, `openai`, or `google`; `detail`: `fresh`, `stale`, `authentication`, `login_recovering`, `rate_limited`, `unavailable`, `no_credentials`, `sign_in_required`, or `not_signed_in`. | Map existing presentation states without an analytics-only provider request. Deduplicate each provider/state within a deliberate visit. `login_recovering` means refresh may recover without a new sign-in. `no_credentials` means Claude Desktop is installed but Claude Code and Pi have no login. `sign_in_required` means a login exists but needs `/login`; `not_signed_in` means Claude Code is installed with no login. Send no account, plan, balance, quota value, or raw response. |
| `first_run_step_reached`, `first_run_finished` | The first-run Overview reaches a fixed step (`started`, `found`, `read`, `checked`, or `result`), or its completion is saved. `found` carries a session-count bucket; `result` carries a closed result category. Completion has no properties.                                               | `overviewProgressStore` reports each step at most once per first run. The native `finish_first_run` command reports completion only after saving the incomplete-to-complete transition. Failed saves emit no finish. See the First-run Overview funnel contract below; retired onboarding events remain separate.                                                                                                                                                                            |

`surface_state_observed` also needs a closed `properties.origin` value of `user`
or `automatic`, inherited from its exposure. This optional wire field lets
reports separate deliberate value from passive display without guessing from
neighboring timestamps. It stays absent on unrelated events.

`unrecognized_records_observed` also carries `properties.unrecognizedTypes`,
from the next release after 0.5.0: up to 16 unknown transcript record type
names, sanitized (ASCII, bounded length, a fixed character set, a shared
`<rejected>` sentinel for anything that fails that check) rather than mapped
to a reviewed closed vocabulary. This is the one field on the closed catalog
that is not a reviewed enum value, because the product question it answers —
which new record type names an agent has started writing — cannot be answered
by a value chosen in advance. Change-only suppression compares the
sanitized type list alongside the label and bucket, so a newly observed name
is a reportable change even when both stay the same. It stays absent on every
other event, and on an event from an app version that predates it.

Analyze first-run progress by distinct reporting installation and ordered times,
using the First-run Overview funnel contract below. Keep retired onboarding
events separate. Historical `new`/`restart` classifications came from explicit
restart paths and saved onboarding state, not analytics identity. Unlabeled
historical `onboarding_finished` events do not establish a `new` flow.

Keep `session_opened` as the existing activity-card intent event. Pair it with
visible session detail and data state for the activation funnel. Record visible
detail navigation from related sessions and subagents without transmitting a
session ID or title. Cached ready data counts when actually shown; a background
cache refresh does not count as a view.

The existing seams are
[popover reveal/hide](../apps/desktop/src-tauri/src/popover.rs),
[popover data and navigation](../apps/desktop/src/views/popover/PopoverSession.ts),
[preview controller](../apps/desktop/src/views/popover/PopoverPeekController.ts),
[Settings navigation](../apps/desktop/src/views/settings/SettingsWindowSession.ts),
[native report controller](../apps/desktop/src-tauri/src/insights_ipc.rs), and
[HUD controller](../apps/desktop/src/views/overlay/OverlaySession.ts).
Carry an internal exposure generation through readiness and loading callbacks
to reject duplicates and stale results. It need not leave the process.

### Targeted diagnostics and measurement quality

#### Contextual Sessions filters

The product question is which filter facets reporting installations use and
remove. Measure distinct reporting installations with each action, divided by
reporting installations with a user-origin `activity` surface view in the same
interval and supporting app versions. Use action distributions to improve the
menu's organization and filter discoverability. This does not measure the
current saved configuration, the size of a result set, or combinations of
selected agents.

The activity controller emits `antiburn.session_filters_changed` once when a
deliberate gesture changes the canonical filter state. This records intent;
a settings write failure does not turn it into a persistence-success event.
The closed `label` values are `agent_added`, `agent_removed`, `agents_all`,
`result_failing`, `result_passing`, `result_all`, `spend_notable`,
`spend_material`, `spend_all`, `cloud_sync_all`, `cloud_sync_local`,
`cloud_sync_synced`, and `cleared_all`. Only agent add/remove may carry
`detail`, using the existing known AgentKind vocabulary. Unknown agent slugs
remain local and omit `detail`. The Rust boundary rejects unknown actions and
agent values, drops agent detail for non-agent actions, and rejects extra fields.

Clear all and All agents each emit at most one event for the gesture, regardless
of chip count. Chip removal uses its facet's reset action or `agent_removed`.
Explicit search navigation that changes the facets records one filter gesture.
The action compares the previous and destination facets; an unchanged agent
selection does not override a changed result, spend, or Cloud sync action. Multi-facet
navigation uses clear-all first, followed by agent, result, spend, and Cloud sync
changes in that order. Agent detail identifies a single added or removed agent, never an
unchanged selection.
No-op reselection, automatic restoration or migration, history navigation, remounts,
hidden-window updates, settings replies, and refreshes emit nothing. Settings
writes retain gesture order; queued saves and failures do not emit retries.
There is no background filter event. Existing consent, environment-disablement,
endpoint, queue, and retry gates apply. Opted-out, unconfigured, and undelivered
installations remain unobserved.

Use the first shipping app version of this event as its reporting boundary.
Keep legacy `antiburn.session_filter_selected` reports separate: they measure
exclusive sidebar choices and cannot establish multi-agent or combined-facet
use. No selected-agent arrays, raw serialized filters, session identifiers,
titles, repository paths, result counts, cost values, or thresholds are sent.
No new wire properties are added.

The SSH retirement version removes Source filtering and its `source_*` actions.
Keep historical source-action reports separate. Filter restoration and removal
of obsolete source selections emit no gesture event.

Validation covers the real controller mutations, canonical no-ops, legacy and
versioned restore, agent add/remove and resets, rapid saves, and save failure.
Rust tests cover every closed action, known/omitted agents, forbidden extra
fields, unknown values, and allowed event facts. Existing enabled analytics
tests cover consent and delivery gates.

#### Legacy Sessions sidebar filter

The following contract applies to earlier releases. The contextual controls
emit only `antiburn.session_filters_changed`.

The product question is which Sessions sidebar filters readers actually use,
and whether harness filters concentrate on one agent. The metric is the
distribution of `antiburn.session_filter_selected` by `label` (and, for the
`agent` label, by `detail`), using reporting installations as the denominator.
This supports deciding whether the fixed filter set earns its sidebar space and
whether a harness filter is worth the row it takes.

The owning boundary is the setter behind the sidebar selection (in the main
window's activity controller). It fires only when the persisted filter
actually changes — never when the window loads and restores the persisted
selection, and never twice for a click that reselects the current filter. The
closed `label` vocabulary is `notable`, `material`, `agent`, `failing`,
`passing`, `all`. `detail` carries the selected harness slug only when
`label=agent`, and only when the harness is one of antiburn's fixed agent
enum's values; an unrecognized harness — a slug newer than this build's
agent list — reports `label=agent` with no `detail` rather than widening the
vocabulary or dropping the event. No session id, title, repository, count, or
cost travels with it.

Validation: a test resolves the interaction for a known agent (`detail` set)
and for a non-agent filter and an unrecognized agent (both with no `detail`),
and a frontend test confirms the setter is a no-op — no persistence write, no
event — when the requested filter matches the current one, including the
initial load path that only restores the persisted value.

#### Limit-factor plan mapping

The product question is whether learned factor accuracy differs across the
provider plans that the Usage surface already identifies. The metric is the
distribution of `antiburn.limit_factor_observed` by provider, lane, and mapped
plan, using reporting installations as the denominator. This supports plan
mix and estimate-quality decisions without sending account or billing data.

The factor learner owns the trigger. It passes the plan and tier from the
latest learned point to the analytics boundary. The event carries only the
closed `plan` values `free`, `pro`, `max`, `max_5x`, `max_20x`, `team`,
`enterprise`, `plus`, `prolite`, `business`, `edu`, `unknown`, and `other`.
Claude's Max tier values and OpenAI's Pro Lite value require their matching
provider; unknown or absent input uses the existing coarse fallback.

The existing first-per-provider/lane rule and 24-hour minimum remain in force.
The deduplication tuple includes the mapped plan, so a tier change is eligible
under the existing changed-tuple rule. Background learning keeps its current
cadence and maximum volume. Historical coarse values cannot be reclassified;
reports segment the refined mapping at its first app-version boundary.

#### Model-scoped weekly lane detail

The factor learner tracks a lane for a provider's supplemental weekly
window scoped to one model, such as Claude's "Fable" limit, alongside the
existing five-hour and weekly account lanes. The product question is whether
this app's estimate accuracy for a model-scoped lane differs from the
account-wide ones, without ever naming the model itself.

`antiburn.limit_factor_observed`'s `detail` property gains one closed value,
`model`, reported for every `model:<slug>` lane the learning pass touches; the
model name and its slug never reach the event. The existing `short` and `long`
values are unchanged. The first-per-pair rule, the 24-hour minimum between
events for the same pair, and the plan and band mappings all apply to the
`(provider, "model")` pair itself: every model-scoped lane for one provider
maps to the single detail value `model`, so all of a provider's model lanes
share this one dedup slot, and the model name is never part of the key.
Reports segment `detail=model` from `short` and `long` at this app version's
boundary; no historical event can be reclassified.

#### Burn Checks integration

| Product question and decision                                                                                                                                                            | Metric and denominator                                                                                                                                                                                                   | Trigger and closed fields                                                                                                                                                                                                                                                                                                                                                                                                                                                       | Suppression and maximum volume                                                                                                                                                                                                                                                                                                                                              |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Does deliberate Burn Checks use reach usable results? Improve discovery or report reliability.                                                                                           | Distinct reporting installations with `burn_checks` `ready`, `empty`, `error`, or `loading_timeout`, divided by installations with a user-origin `burn_checks` `surface_viewed`, on app versions from 2026-09-10 onward. | The main-window section is both selected and natively visible. `surface_viewed` uses `label=burn_checks`, `detail=user`. `surface_state_observed` uses `label=burn_checks`, the four existing state values, and `origin=user`. Ready requires a finding or clean result; an all-unassessed report is empty.                                                                                                                                                                     | Hidden sections, stale results, remounts, and refreshes do not create exposures. Each state occurs once per exposure. Maximum: one view and four state events per exposure.                                                                                                                                                                                                 |
| Do readers proceed from Auto Fix review to confirmation, and what result follows? Improve review copy or operation reliability.                                                          | Confirmations divided by `burn_check_auto_fix_reviewed` with `detail=ready`; each typed completion outcome divided by confirmations. Allow in-flight and late-delivery time before finalizing.                           | A Fix request completes with review `detail`: `ready`, `stale`, `expired`, `conflict`, `unavailable`, or `failed`. Apply selection emits `burn_check_auto_fix_confirmed`. Completion `detail`: `applied_awaiting_verification`, `applied_verification_unavailable`, `recovery_needed`, `stale`, `expired`, `conflict`, `unavailable`, or `failed`.                                                                                                                              | Busy controls suppress duplicate concurrent requests. Each explicit retry is a new attempt. Maximum: one review event per Fix request, one confirmation and one completion per Apply request. No automatic retry emits another event.                                                                                                                                       |
| Does prompt preparation reach a usable clipboard result? Improve prompt preparation or clipboard handling.                                                                               | Successful `burn_check_prompt_copied` divided by `burn_check_prompt_prepared` with `detail=ready`. Report preparation failures separately.                                                                               | Each accepted explicit Copy fix prompt click prepares fresh text and emits one terminal preparation `detail`: `ready`, `stale`, `expired`, `unavailable`, or `failed`. Native clipboard write success emits `burn_check_prompt_copied` without properties. Neither event carries a check label.                                                                                                                                                                                 | Busy controls suppress concurrent requests. An internal stale-data retry remains one click and emits no extra preparation. Clipboard failure emits no copy event. Each later click prepares fresh text, even after failure or success. Maximum: one preparation and one successful copy per accepted explicit click.                                                        |
| Do later Passed transitions and recurrences become visible, and did their independent watch start passively or from an action? Improve verification coverage without claiming causation. | Distinct reporting installations with each `(detail, origin)` tuple among deliberate Burn Checks exposures. Use exposed installations as the denominator. Never use background transitions as visits.                    | `burn_check_outcome_observed`: `detail=verified` originates only from a backend active win for a visibly Passing, unsnoozed detector. The backend win is an exact current fixed cycle with a fixed result and verified boundary. `detail=recurred` records a visible regression from a deliberately expanded, unsnoozed target and does not require that detector to remain Passed. `origin=passive` or `action` describes how that watch started and does not claim causation. | Background evaluation, hidden sections, snoozed checks, unloaded target rows, and refresh callbacks emit nothing. Deduplicate the coarse `(detail, origin)` tuple per exposure, without sending target or remediation-cycle identifiers. Multiple active cycles with the same tuple collapse to one event. Maximum: four events per exposure, independent of finding count. |

These events use only the existing `detail` and `origin` wire fields. They never
include prompts, resource or model strings from work, paths, finding, action,
watch, reference, or sample IDs, exact token or cost values, private errors, or
evidence revisions. Product reports must segment at the 2026-09-10 app-version
boundary and show reporting installation counts.

Segment prompt counts at the first shipping app version with fresh preparation
per click. Earlier versions use different retry and repeat rules. Copy events
measure native clipboard success, not prompt use, verification, or savings.

The target-based M/B/K flow needs no new event or property. Existing surface,
Auto Fix, prompt, and outcome events measure the same user actions without
resource names, kinds, estimates, scopes, paths, definitions, or session IDs.

Add scoped scan, analysis, storage, or provider diagnostics only for a named
reliability question that visible-state events cannot answer. Use fixed error
categories and changed-state suppression. Do not add an unconditional heartbeat
or events per poll, transcript record, chart hover, scroll tick, or token update.
Give temporary diagnostics, including the Claude reset probe, an owner and
review date so experiments do not become permanent noise or provider traffic.

The first narrow background-summary exception is
`antiburn.resource_usage_observed`. It answers: "Does a supported app version
introduce an antiburn resource regression?" Compare each fixed resource band by
app version and operating system. Use observed installation-hours as the
denominator and show `none`, `partial`, and `full` coverage beside each
distribution. Report the number of observed installations and hours. Do not
substitute event count for either denominator. Exclude this event from
engagement, activation, retention, visit, and time-spent definitions.

The shell samples only its own process CPU, platform-specific memory, process
read/write counters, and logical SQLite database and WAL file sizes. It uses a
five-minute cadence, skips missed ticks, never overlaps reads, emits no per-sample
event, and takes no resource measurement while analytics is disabled. A delayed
read can be followed soon by the next scheduled tick. The event contains one typed,
thirteen-field closed summary after at least one enabled monotonic hour with a
sample. Suspension or a delayed tick can make the reporting window longer.
Missing measurements stay unavailable and carry coverage; they never become
zero. Full coverage means every attempted sample or interval succeeded, not
that every instant was measured or no tick was missed. Counter rates are elapsed-time weighted over independently valid
intervals. The sampled memory maximum is not a true peak. CPU and memory cover
the shell process, not renderers or whole-app totals. Linux I/O can include
accounting inherited from waited-for child processes. Windows I/O is all shell-process
I/O, not physical disk traffic. No metric measures the whole machine, and the event
does not enumerate renderers. There is no shutdown catch-up summary.

Interpret changes with survivor and consent bias: a process must remain running
long enough to contribute usable samples, and opted-out installations are
unobserved. A distribution shift supports regression investigation, not a claim
about all users or a causal conclusion. Resource bands can reveal coarse app
work intensity and data volume, so the public catalog, privacy policy, and
in-product disclosure name that consequence.

The second background exception is `antiburn.provider_incidents_ingested`. It
answers: "When a provider degrades, is a given user's failure part
of a wider outage?" The metric is distinct reporting installations per
`(agent, incident kind)` per hour, compared against installations that sent
any event that hour; the decision it supports is telling a reader in-app and
telling support, during a live incident, whether a capacity or server failure
is fleet-wide or local to them — something the report-time
`quota_incidents_observed` and `provider_incidents_observed` events cannot do,
because they fire only when a reader happens to open Settings → Insights,
possibly days later. The trigger and owning boundary is a background
completed outcome: the durable evidence worker publishes a session's evidence
(`insights_worker::apply_outcome`, the `PassOutcome::Published` arm) — never a
per-record, per-poll, per-scan, or UI-driven trigger. Its properties are
`label` (the agent that recorded the session, the same fixed list
`session_opened` uses), `detail` (the incident kind — `capacity`,
`server_error`, `connection`, `rate_limit`, or `usage_limit`), and `bucket`
(the bucketed count of newly reported incidents for that pair in this
publish); it carries no model name, session id, timestamp, path, or message
text. Two mandatory filters bound its dedup and volume: an incident is new
only when its `(ts_ms, kind)` pair is absent from the session's previously
published evidence (so a revision-bump re-ingest of unchanged evidence
reports nothing, and file growth reports only the appended incidents), and it
must fall within `INGESTED_INCIDENT_FRESHNESS_MS` (two hours) of the worker's
publish clock (bounding first-install backfill, a parser reclassification of
old records, and an unreadable previous evidence blob). There is no
in-memory suppression map — dedup is entirely by content — and the maximum
volume is five events per publish, one per kind present. The owner is Dave
Slutzkin; review date 2026-12-14, to confirm whether the signal is used in a
fleet status view or a support workflow, or should be removed. Validation
drives the real `apply_outcome` path against a store and asserts its computed
result, the same boundary `insights_worker::process_next_work` hands to
`analytics::record_provider_incidents_ingested` — this codebase has no
`tauri::AppHandle` test harness, so, like `record_quota_incidents` and
`record_provider_incidents` before it, the `allowed(app)` gate itself is
exercised by inspection rather than by an app-driven test.

This event counts installations that ingested a failure, not requests: a
closed laptop, or an installation that never re-scans the affected session,
reports nothing even during a real outage. The two-hour freshness window
means a late ingest can report up to two hours after the actual incident, and
opted-out installations are unobserved. Segment reports at the app version
this event ships in.

Delivery uses bounded queue-depth-triggered draining, protected retry backoff,
and a request budget. Before expanding volume, simulate normal repeated
visits, preview use, and an offline backlog against the 50-event drain and
500-row queue. Preserve the opt-out recheck before each request and silent
failure. Do not merely increase queue size or add a blocking exit flush. Monitor
delivery lag, duplicate message IDs, rejection counts, and event mix in the
collector separately from product engagement.

### Claude login refresh

Question: does delegating the Claude token refresh to the Claude CLI keep
Claude usage readable, and how often must a reader sign in again? Decision: keep,
change, or remove the background and pre-expiry refresh, and tune its
cooldowns. Metric: the share of reporting installations with a
`refreshed` outcome among those with any `antiburn.claude_login_observed`
event, split by `detail`; and the share with `sign_in_required` or
`cli_missing`. `keychain_metadata_failed` and `keychain_secret_missing` count
installations where the macOS Keychain read was not reliable.

The shell emits the event after a live-usage collection, from fixed refresh
outcomes, refresh-eligibility decisions, and selected Keychain-read failures the
Claude source keeps. Ordinary successful login reads emit nothing. Only a changed `(label, detail)` pair is
queued, so a stable state reports once per run. The values carry no token,
path, account identifier, or CLI output; the Rust boundary drops any value
outside the closed lists (`claude_login_observations_use_closed_vocabularies`).
`sign_in_required` with `cannot_refresh` means no usable refresh token exists,
so the owner is not launched. A missing access token with a usable refresh token
can still recover through its owner. A refresh timeout without verified
credential evidence does not prove that a new sign-in is required. Do not count
a no-launch decision as a failed owner attempt; this event is not an owner-launch
counter. Reports start at the first shipping app version with this event.

The existing `live_usage_state_observed` event also accepts the renderer
states `sign_in_required` and `not_signed_in`. Owner: the live-usage
maintainer. Review this diagnostic by 2027-01-31.

## Event review contract

### Sidebar GitHub sign-in

Can readers find the sign-in button and restore access? Use the
[sidebar events](analytics.md#sidebar-github-sign-in) with `label=sidebar`.
For discovery, divide distinct reporting installations that choose `sign_in`
by those that saw a prompt. For recovery, divide installations reporting
`success` by those that chose `sign_in`. Use the same reporting period,
platform and supporting versions for each cohort. Compare failures,
cancellations and recovery requests separately. A request to open Settings
is automatic and does not establish that the reader used Settings.

Count one impression per visible requirement in the main window. A retry
can add another attempt without a new impression. Deduplicate deliveries by
`messageId` and use capture time. No attempt identifier links these events.
Window disposal, interrupted sign-in, opt-out and delivery loss can leave
an attempt without an outcome. Do not combine these counts with general
Cloud status changes or treat them as evidence that uploads resumed.

### Desktop links

Do links bring readers to the sign-in screen, and do those readers then sign
in? This guides where to show the link and whether to improve the screen that
it opens. Use [`antiburn.app_link_opened`](analytics.md#desktop-links) with
`label=sign_in`, from the first app version that ships it.

- **Reach:** distinct reporting installations with the event, by `detail`.
- **Sign-in after a link:** among installations with `detail` of `signed_out` or
  `setup`, the share that later report `antiburn.onboarding_cloud_outcome` with
  `detail=signed_in` within 30 minutes. The outcome does not record how sign-in
  started, so this shows order, not cause.

`detail` is the state when the window opens. `setup` means onboarding is not
finished. `waiting` means a browser sign-in is in progress. `signed_in` means
an account is linked to this installation. `signed_out` covers every other
state, including a sign-in that expired.

The native link handler records one event for each accepted link after its
window opens. Two quick clicks count twice, so use distinct installations, not
event totals. The event refreshes the session timeout. Exclude it from
core-use, activation, and retention counts, because a website can send a link.

Ignored links stay in local logs, because any website could raise the count.
A link that reaches no app, or a version without link support, is not
observed. The link carries no identifier, so compare website clicks with opened
links only as totals. That difference is an estimate, not a failure rate.

### Desktop onboarding

| Product question and decision                                                         | Metric and denominator                                                                                                                                                                             | Capture boundary                                                                                                                                                                                                                                                                                                                      |
| ------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Where do readers stop or go back? Improve screen order and navigation.                | Distinct reporting installations reaching each screen as a fraction of those with any onboarding screen view. Report Back by screen and dismissal by saved screen.                                 | The renderer reports each visible screen entry and accepted navigation action. The shell reports dismissal on explicit native close using the saved draft screen.                                                                                                                                                                     |
| How often do readers choose Cloud setup? Prioritize whether to invest in Cloud setup. | Distinct reporting installations choosing Cloud or local use among installations that saw the Cloud introduction. A reader can choose both over time. Report unavailable outcomes separately.      | The onboarding window reports an accepted choice. Accepted Learn more and sign-in actions distinguish marketing and configured-auth cohorts. Native browser and auth transitions report outcomes. Sync outcomes will be recorded only after the separately gated backend is implemented; Learn more has no callback or waiting state. |
| Do readers finish onboarding? Improve local completion reliability.                   | Distinct reporting installations with a saved completion among those reaching onboarding. Compare subsequent visible Sessions states separately to measure whether the reader reached useful data. | The native command reports one completion after saving the transition from incomplete to complete.                                                                                                                                                                                                                                    |

Event names and their fixed screen and action values are in the
[public catalog](analytics.md#desktop-onboarding). The renderer sends one
screen view per visible entry, including a return to the screen or reopening
a saved draft. A re-render or animation emits nothing. Each accepted action
emits at most one action event. Returning to a saved Cloud screen emits a view. Do not replay stored successful
outcomes when reopening. Synthetic review fixtures do not emit successful outcomes. Dismissing
the window preserves the draft. Minimize, loss of focus, and closure after a
saved completion produce no dismissal. A failed completion save or a repeated
completion request emits no completion event.

Explicit actions refresh the analytics session timeout. Views and outcomes
leave the timeout alone. Exclude onboarding from core-use, activation, and
retention counts. Use the first supporting app version and segment by OS.
Deduplicate delivery by `messageId`, use capture time, and allow late arrival.
An installation can revisit onboarding across sessions. The persistent
installation ID is the reporting unit. Process exit, analytics gates, and
delivery loss can leave steps unobserved. These events contain no onboarding
flow identifier, work data, counts, paths, accounts, or credentials. The
legacy unavailable outcome measures the screen shown by earlier builds. Segment
by app version and operating system. Onboarding makes no analytics-only requests.
The native capture gate applies to every event.

Cloud handoff, identity, folders, and completion use distinct fixed screen
labels. A view is emitted only on visible entry, not per render or animation.
Disabled controls emit no actions. Native close reports the saved host screen,
not the nested Cloud screen. Minimize and browser focus changes are not returns.

Measure Learn more among installations viewing handoff, and verified sign-in
among those choosing sign-in. Separate these denominators: legacy marketing return is
not authentication. Group authentication failures only by the closed outcome categories.
Authentication rejection and invalid responses both emit `failed`; do not count this
outcome as a sync failure. Measure Start syncing among installations viewing folders
and Done among installations viewing completion. **Back** in Cloud setup emits
`back` on the current screen. Count **Use locally for now** as `use_locally`
on the Cloud introduction. Earlier versions could emit `use_locally` on
handoff, identity, or folders. After Start syncing, onboarding opens completion only
when Desktop confirms the selected folders for each workspace. If confirmation
fails, onboarding stays on the folders screen. Background uploads do not block Done.
There is no separate sync screen, Check status action, or Cancel sync action in
onboarding. Background status updates do not create another screen view. Production
sync outcomes are not recorded until the separately gated backend is implemented.
**Start syncing** emits `start_sync`. Count it as intent, not saved folder
consent or an upload outcome.
Settings preparation is an intentional measurement gap until a separate closed
outcome contract is reviewed. Keep request IDs, source scopes, roots, account
details, and content out of analytics.
Acceptance is not proof of completed uploads. Folder actions include no paths,
names, or counts.

Production authentication requires explicit backend verification and enablement.
Sync has a separate backend and consent gate; authentication never enables uploads.
Fixture success cannot establish production conversion. No attempt identifier is
collected, so these are installation-level participation measures, not exact
attempt conversion or latency. Callback URLs, authorization codes, credential
contents, and account identity must not enter analytics or service error fields.

### Model-based check enablement and provider operations

The native `ModelCheckLifecycle` contract keeps the existing
`antiburn.ignored_instruction_lifecycle` wire name for master enablement and
decision-provider operations. `DecisionProvider` accepts only `jev`,
`cloudflare`, `ollama`, and `custom`. It does not carry endpoint, model, account,
or credential identity. The renderer `Interaction` union does not accept this
native lifecycle event. See the [public catalog](analytics.md#model-based-check-enablement-and-provider-operations).

| Product question and decision                                                                      | Metric and denominator                                                                                                                                                                                              | Completed boundary and owner                                                                                                                                                       |
| -------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Do readers deliberately enable or pause model-based checks? Improve control placement.             | Reporting installations with saved master transitions, split by enabled/disabled. This measures transitions, not all current enabled installations.                                                                 | Native settings persistence emits `label=enablement`, `detail=enabled` or `disabled` after a changed value is saved.                                                               |
| Can readers save, select, remove, and test decision connections? Improve setup reliability.        | Reporting installations with each provider outcome. Test success fraction is successful settled explicit tests divided by all settled explicit tests, by provider. Saves are not tests or selections.               | Native `jev/settings.rs` commands emit a provider label and `provider_saved`, `provider_switched`, `connection_removed`, `credential_removed`, `test_succeeded`, or `test_failed`. |
| Do generic fix-prompt actions reach preparation and clipboard success? Improve action reliability. | Successful `burn_check_prompt_copied` relative to `burn_check_prompt_prepared` with `detail=ready`. Report other preparation outcomes separately and allow late delivery. No per-check classification is available. | Existing deliberate prompt handlers emit preparation once per accepted explicit click and clipboard success at most once for that click. Neither event carries a check label.      |

Emit saved transitions only after durable success and an actual change. Failed
saves, no-ops, startup restoration, migration, and Settings refresh emit no saved
transition. Read-only limit refresh emits no provider lifecycle event. Emit one
outcome per explicit settled test, including validation or
credential failure after the command starts. Internal transport retries are not
extra tests. Cancellation or process exit can leave an outcome unobserved.
No analytics-only request is allowed. The provider controls under **Model-based checks** select Jev, Ollama,
Cloudflare, or Custom, subject to each route's verified capabilities. Selecting
an unsaved draft and refreshing its limits are not saved transitions. Both
Custom response modes share the existing `custom` category. These events do not
measure capability admission or prove that a YAML assessment ran.

`provider_saved` records a durable connection create or edit. Editing an inactive
connection does not select it. `provider_switched` records an explicit saved
connection selection. Creating the first connection selects it without a separate
switch event or an enablement event. `connection_removed` records a durable
profile removal, not key revocation. Removing the selected connection also saves
master disablement and clears selection; emit its changed enablement outcome at
that durable boundary. Removing an inactive connection does not emit disablement.
Canceled confirmations, stale revisions, missing profiles, failed removals, and
readback requests emit no removal success. Shared credentials can remain after
profile removal. Only explicit credential removal uses `credential_removed`.
The event carries no connection ID, revision, profile count, or selected state.
Removal totals measure completed operations, not a removal success rate: canceled
and failed removals have no setup outcome. Segment releases with separate Save
and Use controls from earlier releases where Save and use also changed selection.
Do not infer connection selections from `provider_saved` in the current contract.

The four native-check labels, finding/evidence observations, assessment outcomes,
and history-window/run events are retired from the runtime contract. They are
not aliases for YAML definitions. Generic prompt events carry no `label`;
preparation retains `ready`, `stale`, `expired`, `unavailable`, and `failed`, while
copy has no event-specific properties. Each accepted explicit click prepares
fresh text and reports one terminal preparation result, including a click after
clipboard failure or copy success. Internal stale-data retries emit no extra
event. Native clipboard write success emits one copy event for that click. A
copy does not prove execution, repair, or savings.

Exclude provider setup/tests and saved enablement from engagement, visits, and
retention. They measure operations, not assessed sessions, model accuracy, or
finding prevalence. Show distinct reporting installation counts. Segment at the
first release that removes the native four-check contract; historical tuples
cannot be reclassified. Missing delivery and opted-out installations remain
unobserved. Only closed `label`/`detail` values are sent, without work content,
paths, URLs, model names, keys, private errors, or work identifiers.

Enabled-feature tests must cover the exact remaining serialized tuples, reject
retired forms and extra fields, and exercise saved transitions, failed saves,
no-op suppression, test validation/credential failures, and generic prompt retries
at their owning boundaries. Payload acceptance alone does not prove emission.

### YAML input fitting and definition opens

The existing Burn Checks surface view/state events measure workspace reach and
visible usable results. Generic prompt-preparation and decision-provider
lifecycle events describe different actions. They cannot establish whether an
authored YAML input fits a local request budget or whether opening its definition
works. The two native completion events below fill those gaps without classifying
arbitrary authored checks. There is no new diagnostic-exposure event: reading a
report or refreshing it does not prove that a diagnostic was visible.

| Product question and decision                                                                                                                              | Numerator and denominator                                                                                                                                                                                                                                                                                                                                                                  | Owner and completed-outcome boundary                                                                                                                                                                                                          |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Does input fitting let eligible candidates reach a ready request, and which local failures block it? Improve fitting guidance and preparation reliability. | Ready fraction: `unchanged` plus `shortened` events divided by all `burn_check_input_prepared` events. Shortened share: `shortened` divided by ready events. Report each failure category over the same all-outcome denominator and show distinct reporting installations.                                                                                                                 | The shared engine calls `DecisionEvaluator::preparation_recorded` only after a new preparation write returns current. The installed desktop evaluator maps the record to one closed outcome and records `antiburn.burn_check_input_prepared`. |
| Can readers open a check definition to address a diagnostic? Improve file-action discovery and native-open guidance.                                       | Accepted-open fraction: `succeeded` divided by all `burn_check_definition_opened` completions. Report each failure category separately. For action reach, use distinct reporting installations with a completion divided by deliberate Burn Checks viewers on supporting versions. A completion from a popover or an earlier exposure can fall outside that view cohort; keep it separate. | `installed_checks/opener.rs` owns `antiburn.burn_check_definition_opened` after the explicit command settles, including reference, access, and worker failures before native open.                                                            |

Both events serialize only `{ "detail": "<closed outcome>" }` in addition to
the standard envelope and architecture. `label`, `bucket`, `origin`, and every
other optional property are absent. The native outcome types accept no authored
name, arbitrary diagnostic code, source reference, path, input, token value,
omission count, YAML value, provider response, or private error. The renderer
interaction union rejects both event kinds.

Preparation outcomes are `unchanged`, `shortened`, `input_too_large`,
`invalid_fit`, `input_unavailable`, `resource_limit`, `invalid_input`, and
`invalid_request`. Ready records use `shortened` when any decision's omission
report is nonempty. The event describes the complete prepared set once per
candidate, not once per decision or question. Typed `NoFit` becomes
`input_too_large`; typed `PreparationResourceLimit`
becomes `resource_limit`. Neither is a provider context rejection. Invalid fitting,
input-expression, and deterministic request failures stay distinct. Required-input,
provider-preparation, and incompatible-profile unavailability map to
`input_unavailable`. A known false condition is skipped and emits nothing.
Recovery profile checks do not create new preparation records or events.

Decision-free local execution is outside this request-fit denominator. Its typed
local preparation maps to no input-prepared event, and the local engine path does
not call the model preparation observer. Existing visible workspace events can
show local result reach but cannot separate local starts or failures from model
assessments. Keep that measurement limit explicit; do not count local work as
unchanged provider input or create analytics-only provider work.

The maximum preparation volume is one event per newly committed non-skipped
candidate, independent of its decision count, question count, target count, or
reduction turns. This is background
reliability measurement even while the window is hidden. It never refreshes the
analytics session timeout or enters engagement, activation, visits, retention, or
time-spent counts. Discovery, polls, coalesced candidates that never prepare,
failed preparation writes, stale claims, saved-request retries, recovery, and
report refreshes add no event. A later dispatch-intent or local-settlement write
failure preserves the preparation and does not emit again on reuse. Later
cancellation can follow a valid committed preparation. A crash between preparation
commit and event capture is an accepted miss; opt-in does not backfill saved work.
There is no new hourly cap, persistent deduplication table, or analytics-only work.
The existing 500-row queue can drop earlier events during candidate bursts; this
can bias outcome distributions. Delivery retries deduplicate by `messageId`.

Definition-open outcomes are `succeeded`, `missing`, `unavailable`, and
`open_failed`. Missing covers an unknown/stale reference or a removed file.
Unavailable covers rejected local-file/path/access checks or unavailable folder
settings. Open failed covers the native opener and blocking-worker failures.
One settled command emits exactly one completion. The UI prevents duplicate
in-flight presses, and each explicit retry is a new attempt; there is no internal
retry event. Remounts, discovery, automatic restoration, and report refreshes do
not open files. Hiding the window does not cancel an already started request.
Process exit before settlement can leave it unobserved. These deliberate actions
refresh the session timeout but do not establish a deliberate core view by
themselves. OS acceptance does not prove editor visibility, file editing, repair,
or a subsequent successful assessment.

Rates use observed completed outcomes, not all candidates, distinct checks,
provider calls, true model-context failures, accuracy, or people. Reports use
capture time, deduplicate delivery by `messageId`, allow late arrivals, and segment
by app version and OS starting with the first release that ships these producers.
Older prompt-preparation and fixed-check events cannot be reclassified. Unconfigured,
environment-disabled, opted-out, crashed-before-capture, and undelivered cases
remain unobserved. There are no stable work identifiers to join preparation and
open events or attribute a later result to an open action.

Validation covers exact serialized properties for every outcome, typed failure
mapping with content-rich synthetic records, native-only IPC rejection, catalog
agreement, and user/background session classification. Real engine/SQLite tests
exercise failed preparation writes, later settlement/intent write failure,
recovery without duplicate observation, stale claims, and missing input before
the preparer runs. Native-open tests exercise issued-file resolution, missing and
unissued files, rejected cache/access states, opener success/failure, and one
completion per request. Shared capture-gate tests cover disabled consent,
unreadable consent, environment opt-out, and missing configuration. Queue cleanup
includes both event kinds. The Tauri `AppHandle` adapters are reviewed at
their call sites; tests inject the OS opener and event sink without launching an
application or making provider requests. The public catalog in
[analytics.md](analytics.md#yaml-input-fitting-and-definition-opens) names the same
boundaries, vocabularies, and limits.

### Check folder opens

Product question: can readers open a discovered check folder from Settings?
Use the result to improve folder-action discovery and native-open errors.

Measure `succeeded` divided by all `burn_check_directory_opened` completions,
with `missing`, `unavailable`, and `open_failed` reported separately. Show
distinct reporting installations and segment at the first supporting app version
and OS. The denominator is observed settled explicit requests, not all Settings
views, folders, files, or people. A completion does not prove a file edit, a
successful check, or visible Finder content.

The native installed-check directory command records one outcome after the
request finishes, including validation failures before the native opener runs.
Validation covers the issued reference, current repository membership, grants,
canonical directory binding, and remote-cache exclusion. The event serializes only
`{ "detail": "<closed outcome>" }` with the standard envelope. It contains no
path, reference, name, count, input, model, cost, or private error. Renderer
interaction input rejects it. It does not reuse the definition-open event.

Maximum volume is one completion per settled explicit request. The UI suppresses
same-folder concurrent presses; each later explicit retry is another request.
Reads, passive discovery, search, dialog opening, and disclosure expansion do not
emit it. There is no analytics-only filesystem or provider work. A hidden window
can finish a started open. A crash before completion, opt-out, absent endpoint,
and delivery loss remain unobserved. Existing capture, queue, and retry gates
apply. Delivery deduplicates by `messageId`; use capture time and allow late
arrivals. Do not join this event to check outcomes with invented identifiers.

The action refreshes the analytics session timeout but does not establish a
deliberate core view by itself. Native tests inject a folder opener and event
sink. Cover all fixed outcomes, one completion, exact property serialization,
native-only IPC, user-oriented classification, and consent/queue gates without
opening a file manager or making provider requests. See the
[public catalog](analytics.md#check-folder-opens).

### Legacy Ignored Instructions tuples

This section is historical measurement context only. The runtime no longer
accepts or emits these observation, assessment, or history tuples.

Earlier `ignored_instruction_observed` events used `finding`, `evidence`, or
`prompt` stage labels with visible/available/copied or failure outcomes. Later
releases classified finding/evidence observations by one of four native checks
and added a check label to generic prompt events. These events measured deliberate
reader actions, not unique findings or model accuracy. Background assessments
and history outcomes never established visits or automatic adoption.

Earlier `ignored_instruction_lifecycle` events also carried `history_window`,
`backfill`, and `execution` labels or check-specific `execution_`/`backfill_`
terminal outcomes. They measured published attempts, not provider requests or
whole-session correctness. Current master enablement and provider tuples retain
the same wire name but not these retired meanings. Keep each historical app-version
boundary. Never map older check labels or unlabeled prompts to authored YAML IDs.

### Per-check enablement

The product question is which checks people deliberately keep active, so the
team can improve individual checks and the placement of their controls. Report
distinct reporting installations with `antiburn.check_enablement_saved`, split
by the closed check `label` and `detail`. Use reporting installations on app
versions that contain per-check controls as the denominator. This measures
saved transitions, not current adoption: installations that keep their defaults
or never change a check produce no event.

The persistence command owns the event. It emits once only after one check's
stored preference changes successfully and any required transition work
completes. `label` is `sessions_over_depth`, `model_overthinking`,
`overpowered_subagents`, `unused_mcp_servers`, `unused_built_in_tools`,
`unused_skills`, `old_model_usage`, `overuse_of_fast_mode`, or `cache_churn`;
`detail` is `enabled` or `disabled`. A closed Rust enum
maps every supported detector to this allowlist. No-op requests, failed or
canceled saves, automatic migration and restoration, remounts, refreshes, and
provider or master-gate changes emit nothing. Maximum volume is one event per
successful persisted transition. No finding, session, project, path, key,
provider state, source evidence, or work content is sent.

Segment reporting at the first app version that ships this event. Do not merge
it with `ignored_instruction_lifecycle`: that event measures master enablement
and provider operations, not individual deterministic-check preferences.

Every added or changed event must document:

1. The product question, intended metric, denominator, and decision it supports.
2. The exact trigger and owning boundary, including whether it records intent,
   visibility, a completed outcome, or background health.
3. Every allowed property and value, serialization shape, and exclusion of
   user/work identifiers and content. Do not pass DTOs directly to analytics.
4. Duplicate suppression, cancellation, hidden-window behavior, retries,
   automatic restores, and expected maximum volume for the measured flow.
5. The public catalog/disclosure changes and the app-version boundary when
   semantics change. Do not silently reuse an event name for a new meaning.
6. Validation of the actual product path, not just a call to the tracker.

Feature work must answer this contract with existing coverage, added coverage,
or a concrete reason measurement is unnecessary. The goal is sufficient
coverage to make decisions, not a fixed event count per pull request.

Tests should prove that the user action produces the expected event, a failed
operation cannot emit success, and remounts, prewarm, refreshes, and duplicate
callbacks do not invent use. Exercise canceled and stale requests where the
flow has them. Validate exact allowed wire properties and rejected unknown
values at the Rust boundary. Verify opt-out, environment disablement, absent
configuration, and queue/retry bounds when those paths change. Keep tests in
the enabled-feature suite as well as relevant frontend tests.

Catalog and schema checks cannot establish that a view was truly visible;
behavior tests and review must check the owning boundary. Do not require an
analytics file change in every feature PR merely to satisfy a CI rule.

## Measurement validation

1. Verify configured release ingestion, retry deduplication, and delivery delay
   before using collector reports. Do not claim production behavior from source alone.
2. For affected instrumentation, use a loopback recording of setup, activity,
   preview, session detail, Settings, and a return visit. Exercise empty/error
   data, hidden prewarm, renderer recreation, automatic HUD restore, and opt-out.
   Assert the expected sequence and absence of duplicate use events.
3. Use the definitions above for engagement, activation, feature reach,
   observed day-1/day-7 return, and visible reliability reports. Show reporting
   installation counts and observation limits alongside percentages.
4. Give cohort observation windows time to complete. Assign each report and
   diagnostic a maintainer and review whether it still supports an actual decision.

### Project folder actions

Question: do readers use project folder open/copy, and which action fails?
The renderer reports each settled explicit action with closed `open`/`copy` and
`succeeded`/`failed` values. No hover event or path-derived property is collected.
Session details and Burn Check project rows share the same action reporting.
Concurrent presses are suppressed until an action settles; a later retry is a
new attempt. Full paths stay in local IPC and the clipboard or native opener.
The denominator is observed attempts per action, not all sessions or panel
views. Native opener acceptance does not prove file-manager visibility. The
existing consent and build gates apply; offline delivery and opt-out remain
unobserved. Tests cover clipboard and opener success/failure separately from
transcript actions and reject unknown analytics values and extra path fields.

### Quota screen

Question: do readers open the new Quota screen, and does it present usable
data? The main window's Quota section adds a `quota` value to the existing
`surface_viewed` and `surface_state_observed` label vocabularies, following
the same rules as every other main-window section: one `surface_viewed` per
deliberate show, and at most one `ready`/`empty`/`error`/`loading_timeout` per
distinct state per exposure. Selecting an account, lane, or range preset does
not start a new exposure; it stays the same visit. No provider, account,
lane, dollar figure, or session identity is collected. The existing consent
and build gates apply.

### Memories view

Question: do readers open the Memories audit, and does it find memories? The
main window's Memories section adds a `memories` value to the existing
`surface_viewed` and `surface_state_observed` label vocabularies, with the
same rules as every other main-window section: one `surface_viewed` per
deliberate show, and at most one `ready`/`empty`/`error`/`loading_timeout`
per distinct state per exposure. `ready` means at least one project is
listed, `empty` means none is, and `error` means the command failed. The
tracker owns `loading_timeout`. Expanding a row, collapsing a project, and
reloading on re-entry stay inside the same visit. No project path, memory
name, count, or content leaves the device. The existing consent and build
gates apply.

Question: do people act on what the audit shows them? One `memory_action`
event fires after each Reveal, Delete, Undo, or Remove line settles. The
denominator is installations with a `surface_viewed` for `memories` in the
period. Read the event by `label` and `detail`:

| `label`             | `detail` values                                         | Reading                                                                             |
| ------------------- | ------------------------------------------------------- | ----------------------------------------------------------------------------------- |
| `reveal`            | `succeeded`, `failed`                                   | How often people open a file to read it in full.                                    |
| `archive`           | `succeeded`, `failed`, `changed_on_disk`, `unsupported` | How often people delete a memory. `changed_on_disk` counts stale views, not errors. |
| `restore`           | `succeeded`, `failed`, `changed_on_disk`, `unsupported` | Undo use. A high restore-to-archive ratio means deletes are regretted.              |
| `remove_index_line` | `succeeded`, `failed`, `changed_on_disk`, `unsupported` | How often people clear a dangling index line.                                       |
| `open_from_session` | `succeeded`                                             | How often a session detail row opens a memory in the Memories view.                 |

Exclusions: `unsupported` installations (Windows) cannot act, so leave them
out of the archive, restore and remove_index_line rates. The event carries no count, path, name,
or content. Rates use action counts per viewing installation, not per memory.

### Quota window accuracy

Question: for each closed quota window, did the dollars-only estimate land
close to the provider's own meter, and how much of the meter's rise stayed
unexplained under the shared-meter model? The metric is the distribution of
`antiburn.quota_window_closed`'s `estimateBias` and `unexplainedBand` by
provider, lane, and mapped plan, using reporting installations as the
denominator. This supports decisions about factor-learning accuracy and the
shared-meter model without sending dollar amounts, exact percentages, or
provider account identifiers.

The background factor-learning pass checks each `(provider, account, lane)`
it touched. If no learning is due, the scheduled usage check in `usage_alerts.rs`
checks recent lanes for resets without a new reading. For each lane, the
event boundary looks for windows that closed within the last 14 days, carry
an observed `period_id` (never a cadence-extrapolated or turn-gap-inferred
one), and have no durable `quota_window_reported` marker yet. This records a
completed outcome for the window, not a live estimate: the badge and forecast
a user actually saw during the window are not reconstructed or corrected
after the fact.

The event carries the same closed `label`/`detail`/`plan`/`usageBand`
vocabulary as `antiburn.limit_factor_observed`, plus three fields scoped to
this event alone: `estimateBias` (the dollars-only estimate against the
window's last reading, signed and banded by powers of five and twenty, or
`unknown` with no reading or no factor point), `unexplainedBand` (the
shared-meter model's unexplained rise as a share of the last reading), and
`readingCoverage` (whether a reading covered the window's own end, within an
hour). `bucket` reports the window's count of
meter regressions. No dollar amount, exact percentage, account, model name,
session, or timestamp reaches the event; the pure `share_period` function
that derives the shared-vs-estimated split never receives an account key,
only readings, bucketed dollars, and factor points already scoped to one
lane.

A window reports at most once, ever: the store marks it reported before the
event is handed to the tracker, so a crash, a disabled build, or a later pass
over the same lane cannot report it twice, and a window whose facts could not
be computed is left unmarked for a later retry rather than reported blind. A
window that never closes, or closes outside the 14-day lookback, never
reports. There is no cancellation path — the pass either finds the window
already marked or does not, and consent is checked once per pass rather than
per window. Expected volume is bounded by the number of quota windows an
install closes, at most a handful per lane per week, well under the existing
factor-observed volume.

The [public catalog](analytics.md) and [privacy policy](privacy-policy.md)
list the event's properties. The wire-payload and catalog tests
(`the_documented_catalog_matches_the_code`,
`every_document_that_counts_the_fields_counts_the_same_number`,
`no_variant_escapes_the_catalog`) enforce that the code and the documented
catalog agree.

Tests prove: an open window reports nothing
(`an_open_window_reports_nothing`); a window closed outside the lookback
reports nothing (`a_window_closed_more_than_the_lookback_ago_reports_nothing`);
a disabled pass reports nothing and writes no marker
(`a_disabled_pass_reports_nothing_and_writes_no_marker`); a closed, eligible
window reports exactly once and leaves a marker row
(`a_closed_window_reports_once_and_the_marker_row_exists`); and a second pass
over the same window, with its marker already written, reports nothing
(`a_second_pass_over_the_same_closed_window_reports_nothing`). The three
banding functions (`estimate_bias`, `unexplained_band`, `reading_coverage`)
are unit tested directly in `event.rs` against their boundary values. The
marker table itself is proven durable and idempotent
(`marking_a_quota_window_reported_is_idempotent_and_durable`) and pruned with
its period, alongside the existing residual and learn-cursor rows
(`finite_retention_prunes_the_residual_and_learn_cursor_with_their_period`).
This validates the store-level path the real pass takes; there is no Tauri
`AppHandle` mock in this codebase, so the consent-gated wrapper itself is
exercised the same way every other analytics emitter's wrapper is — by
review, not by an automated test — following existing precedent.

## Main-window navigation and search

These three events use the existing opt-out and closed-property pipeline. Segment results
at the app version that introduces this catalog; older versions have no comparable signal.

| Question and decision                                                                     | Metric and denominator                                                                                              | Trigger, owner, and exclusions                                                                                                                                                                                                                                                                   |
| ----------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Does unified history help navigation? Improve its placement and keyboard discoverability. | Reporting installations with `navigation_history_moved` among main-window viewers.                                  | Navigation store after a successful Back/Forward move, `label=back/forward`. No boundary, disabled-control, ordinary destination, external target, or automatic restore event.                                                                                                                   |
| Is global search discoverable? Improve the trigger and shortcut.                          | Installations with `app_search_opened` among main-window viewers.                                                   | Main-window open handler, once per closed-to-open user transition, no properties. No remount, repeated shortcut while open, or background event.                                                                                                                                                 |
| Which destinations does search help readers reach? Improve catalog coverage.              | `app_search_result_opened` divided by `app_search_opened`, grouped by category; also report distinct installations. | Main-window result handler after navigation is accepted or Settings open resolves. `label=view/setting/check`. No query, identifier, title, path, or setting value. A failed Settings request emits no success. The palette suppresses concurrent activation; explicit retries are new attempts. |

Each interaction emits at most one event of its type. Closing or canceling search adds no event.
These events measure navigation, not execution, time spent, successful data loading, or changed
settings. Test user paths, rejected navigation, boundary no-ops, and strict Rust
property validation. Queries and session data never enter the analytics payload.

## Session visits and controls

| Product question                                          | Measurement                                                                                                                                                                                                                        |
| --------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Do popover clicks reach session detail?                   | Popover clicks with a matching visible detail visit divided by popover clicks with a visit ID. Match on the ID and deduplicate delivery by message ID.                                                                             |
| What do people inspect after opening a session?           | First explicit detail action and any-action rate per visible visit, grouped by entry route and context at view time. Include visits without an action. Use ready, empty, error, and timeout states to show the opportunity to act. |
| Where do Sessions searches or filters run out of results? | Edited dismissals with confirmed no results divided by edited dismissals with results or confirmed no results. Report unavailable search results, pending filters, and confirmed no-match filters separately.                     |
| Which usage figures do people look for?                   | Explicit badge metric switches grouped by surface, and visits with an explicit Limits expansion or quota drill-through among visible detail visits.                                                                                |
| Do reminders help people defer check work?                | Successful explicit snoozes and unsnoozes among settled reminder attempts, grouped by preset and outcome.                                                                                                                          |

Treat the first shipping version as the reporting boundary. The visit begins
when the selected main-window detail is visible and ends on concealment or
subject change. Refreshes and hydrated data share the current visit. A help
request, pill switch, or menu action identifies behavior that can support a
hypothesis about the reader's goal. An unclassified visit has no observed
explicit action. A subagent or orchestrator click belongs to the originating
visit. Reopening a selected session from the list starts a user visit with
the list route. Missing delivery or unavailable data can reduce observation.

Search open and accepted result events retain their original meaning. Record
Sessions result attempts before navigation and accepted results after success.
Record explicit no-op filter selections as control activations. The existing
filter-change event continues to require a canonical change. For a displayed
deliberate filter, a pending result may be followed by a confirmed no-match
result. Confirmed no matches requires exhausted pagination and resolved check
evidence. Automatic loading, restorations, and hover produce no interaction
event. Use the existing surface readiness event for detail. Its optional
visit ID identifies the visible visit without introducing another readiness
event. Retain at most one observation of each state per visit.

## Legacy first-run Overview funnel

This event family applies to releases with the main-window first-run Overview.
Its step, action, finish, and step-settings events are retired from the current
runtime. Do not interpret their absence as activation loss. Current
[desktop onboarding](#desktop-onboarding) uses a separate event family.
Keep the older `antiburn.onboarding_started`, `antiburn.onboarding_step_viewed`,
and `antiburn.onboarding_finished` series separate from the Overview funnel too.

Question: where does a new install's first run lose readers — never starting,
or dropping between Agents, Read, Check, and the result — and which result
(empty, checks disabled, not assessed, clean, fixes found) do readers who finish actually land on? Metric:
reporting installations reaching each `antiburn.first_run_step_reached` label,
as a funnel with `started` at the base, divided by reporting installations
overall in the same app-version cohort. This decides whether the steps block's
pacing or copy needs work before the result shows; it does not measure time
spent on any step, or distinguish a slow pass from a fast one.

Each step's own work waits for the reader's Next or Show/Skip press
before it starts (the backend first-run gate: discovery waits for the welcome
step's Next, reading waits for the live limits step that follows Agents, and
checks wait for Sessions' Next). The elapsed time between two `first_run_step_reached` events therefore
includes however long the reader spent reading that step's card, not only
the work's own running time. A funnel built from this event was always a
step-reached count, never a timing metric, so this does not change what the
metric answers — it only means a time-between-steps figure computed from
raw event timestamps is reading time plus work time, not work time alone.

`overviewProgressStore.ts` owns the trigger. One flag per step
(`started`/`found`/`read`/`checked`), set the first time that step's own
latched `done` flag turns true while the store is in `firstRun` mode;
`steady`-mode installations — a device that already finished a first run —
never enter this mode and never report any of it. `result` fires once when the
Fixes step first opens. Done or Enhance then commits `onboardingCompleted`
through `finish_first_run`; a failed command keeps the step open for a retry. The shell's `finish_first_run` records
`antiburn.first_run_finished` itself, only when its save turns
`onboardingCompleted` from false to true, so a failed save reports no
finish. A wipe
(`ftue:reset`) clears every flag, because it starts a genuinely new first run
that must report its own funnel.

Properties: `label` is `started`, `found`, `read`, `checked`, or `result` —
the step. `bucket` is the discovery pass's session count, bucketed, present
only with `found`. `detail` is `empty`, `checks_disabled`, `not_assessed`, `clean`,
or `fixes_found`, present only with `result`. `empty` means the window has no
sessions. `checks_disabled` means sessions exist but no checks are enabled.
A confirmed finding produces `fixes_found`, even with passes or other non-results.
Otherwise, `clean` requires at least one confirmed passing check with a positive
clean count. A passing lifecycle alone is insufficient. Waiting, errors, and
assessments without a status write alone produce `not_assessed`.
A mixed report with a confirmed pass and waiting, errored, or unassessed checks
can report `clean` when it has no findings. This means the assessed subset has
no findings; it does not establish complete check or session coverage.
Exclude `checks_disabled` and `not_assessed` from the Clean numerator. Keep all
result categories in the result-step denominator to expose missing assessment
reach. This reuses the result event and adds no event or wire property. It keeps
the one-result-per-first-run bound; later refreshes do not revise the event.
`antiburn.first_run_action` currently reports
four closed labels — `folder_access_requested`, `folder_access_granted`,
`live_usage_started`, and `live_usage_skipped` — only after the corresponding
action fires. The final completion card has one Get Started button. A successful
finish emits `first_run_finished`; a failed finish keeps the card open for retry.
The schema retains `enhance_opened` and `include_non_repo_folders` for
compatibility, but the current onboarding flow emits neither. The Sessions
setting still emits `setting_toggled`.
No folder path, session identity, finding
detail, or account identity reaches any of these three events. The Rust
boundary rejects an unlisted step, action, or result, and rejects any extra
field on any of the three shapes, the same way every other closed
`Interaction` variant does.

The catalog retains distinct names for this legacy event family and the
earlier onboarding events. Segment reports at the first app version with
the Overview funnel;
earlier versions have no `first_run_step_reached`/`first_run_action`/
`first_run_finished` events to compare against, and a `first_run` funnel
cannot be joined against the retired step-viewed event's four-step vocabulary,
which had no `found`/`checked` distinction and no result step at all.
Segment `checks_disabled` from the first app version that adds per-check
enablement; earlier versions cannot produce that detail.
Segment `not_assessed` and the confirmed-pass requirement at their first shipping
app version. Earlier `clean` results can include all-unassessed reports and cannot
be reclassified from the coarse event alone.

Each historical step carries only its own scoped properties. Completion
carries no event-specific properties. Missing or failed completion must not
be counted as success, and a later app version cannot fill gaps in a retired
event series.

## Legacy first-run step settings exposure

In the legacy Overview flow, the Sources and Checks pane rows belong to
the Agents, Sessions, and Checks steps. Each step's settings open in two
places: the first-run takeover's collapsed "Show settings" disclosure, and
the Agents, Sessions, and Checks Settings panes. After the first run, the
shortcut pills in the main-window sidebar open those Settings panes. Search
opens the Settings panes too.

Question: do readers who are not in the first run still open a step's own
settings, and does the first-run "Show settings" disclosure get used at all?
Metric: reporting installations with a user-initiated
`antiburn.settings_pane_viewed` event for `agents`, `sessions`, or `checks`,
and with `antiburn.step_settings_viewed` (`detail: "first_run"`), split by
`label`. The `checks` pane exposure also supplies the Checks share of "Are
people deliberately returning?" above.

`StepSettingsDisclosure` reports `detail: "first_run"` each time a reader
opens it (collapsed by default, so a mount alone reports nothing; closing it
and opening it again is a new deliberate exposure). Re-renders of an
already-open disclosure report nothing. `label` is the step (`agents`,
`limits`, `sessions`, or `checks`). The Settings panes report through
`SettingsWindowSession`, like every other pane. Search results for these
controls report `app_search_result_opened` with `setting`. No control
identity, setting value, or search query reaches either event. The Rust
boundary rejects an unlisted label or detail, and any extra field (`step_settings_viewed_uses_closed_vocabulary`).

## Agents summary exposure

The main-window Agents page uses the existing `surface_viewed` and
`surface_state_observed` events with the closed `agents` surface label. It reports
only while the page is selected and the main window is visible. A discovery row
with sessions is `ready`; completed discovery without sessions is `empty`.
Unsettled discovery can report `loading_timeout` after ten seconds. Leaving the
page ends the exposure. These events contain no agent names, counts, or paths and
do not establish that a session link was followed.

## Promotion campaign registration

A promotion opts in with `analytics: { campaign: antiburn_cloud }` in its YAML.
The registered values are `antiburn_cloud` for Teams and `claude_mod` for Claude Mod.
Omitting this block disables promotion events. The schema and Rust boundary
both reject unregistered campaigns. `detail` carries the fixed campaign value;
`label` and `origin` retain the closed action and opening-source contracts
above. Development-only test promotions never emit events. Extending the
registry requires reviewing the schema, closed backend enum, mapping, tests,
and this measurement contract together. YAML cannot define event names or
arbitrary payload properties.

## Private CLI operation measurement

- **Question and decision:** Do automatic runtime setup and explicit Test/Repair
  complete successfully? Use outcome rates to prioritize installation and
  troubleshooting fixes.
- **Metric and denominator:** Successful completions divided by all reported
  completions, grouped by `startup`, `test`, or `repair`, among consenting
  installations. This is not all attempts, unique installations, or vendor
  integration success. Canceled operations and process termination can leave no
  completion event. Debug/source builds do not run automatic startup staging.
- **Producer:** Native CLI-install commands own `antiburn.cli_operation_completed`.
  Emit once after the final result, including path resolution, lock, process and
  blocking-worker failures. A startup reconciliation's retries produce one
  outcome; repeated explicit actions each produce their own completion. Status
  reads produce no event. There is no additional client-side deduplication.
- **Closed dimensions:** Existing `label` is `startup`, `test`, or `repair`;
  existing `detail` is `succeeded` or `failed`. Reconciliation/Repair succeeds
  only with an available runtime and no runtime installation diagnostic.
  Skill and terminal status do not change the runtime result. Test succeeds
  only after capabilities validation. No arbitrary failure reasons or new wire
  properties enter the payload.
- **Privacy and rollout:** Existing consent, disabled-build, endpoint, identity,
  and delivery rules apply. This event adds no CLI paths, CLI versions,
  payload digests, command output or diagnostic strings. Standard analytics envelope
  fields still apply. Reports begin with the first shipping
  build containing this producer; earlier Settings views are not a baseline for
  installation success. Validate fixed payloads, completed success/failure paths,
  no-analytics builds, opt-out gates and the event catalog contract.

## Sidebar usage presentation

Sidebar pins and Dials/Bars are local presentation preferences. Live usage
starts by default, including for previously unstarted profiles; explicit master
and provider opt-outs remain intact. Existing usage observations can therefore
start without a deliberate activation click. Segment comparisons at the app
version that ships this default, and do not interpret background observations
as deliberate use. `antiburn.usage_limits_interaction` records explicit modal,
pin, display, refresh, enablement, and settings actions. Automatic default pins
and background observations emit no interaction event. Account identities,
window/model scopes, and pin labels remain in local settings.

# Antiburn CLI

Find a coding session, read its transcript, or check for new findings.
The Antiburn desktop app and CLI are open source. Local queries work offline
without an account. Personal and team cloud workspaces are an optional
commercial service.

## Find your first session

[Install Antiburn](../../README.md#install) and open the desktop app once.
It installs the CLI for your user account and indexes local sessions.
Check **Sessions** in the app to see which sessions it found.

Use `--source local` to keep a search on this computer. Without it, `search`
also queries a [cloud workspace](#list-search-and-read-cloud-sessions) when
the desktop app is connected. You can read workspace sessions without
approving any uploads.

On macOS or Linux, open a new terminal. Check the installation, then list
the five most recent local sessions:

```sh
antiburn capabilities --json
antiburn search --source local --limit 5
```

On Windows, find the executable in **Settings > CLI > Technical details**.
Open PowerShell in that directory and use `.\antiburn-cli.exe` in place of
`antiburn` throughout this guide:

```powershell
.\antiburn-cli.exe capabilities --json
.\antiburn-cli.exe search --source local --limit 5
```

If the command is missing, select **Repair** in **Settings > CLI** and
check the [installation paths](../../docs/cli-installation.md#paths-and-ownership).
`capabilities` checks the executable without reading your profile or database.

Replace `example-session-id` with an ID from the search results:

```sh
antiburn get example-session-id
antiburn checks example-session-id
```

`get` reads the local transcript by default. [Source support](#search-and-get-local-sessions)
varies by agent. `checks` reports only new or changed local findings. An
empty `checks` array does not mean the session has no problems.

For workspace data, see [search and access](#list-search-and-read-cloud-sessions)
and [cost reports](#report-cloud-costs). For development, see
[build and run](#build-and-run).

## Read local findings

`antiburn checks <session_id>` reads the desktop database in read-only mode.
It tracks changes in a separate [state file](#finding-state-and-output).
On success, it prints one JSON object without raw evidence:

```json
{
  "session_id": "example-session-id",
  "identity": {
    "environment_key": "native",
    "agent": "pi",
    "session_id": "example-session-id"
  },
  "freshness_evaluated": false,
  "checks": [
    {
      "source": "session_evidence_badge",
      "check_id": "sessions_over_depth",
      "status": "finding",
      "result": { "outcome": "finding" }
    }
  ]
}
```

`freshness_evaluated` is always `false`. The CLI reads stored evidence.
It does not verify that the evidence covers the latest activity. Even
`result_matches_input_revision` alone cannot establish that a result is current.

The CLI reports saved findings only for completed assessments. It uses clean
results to detect when a problem returns. Missing, incomplete, and unassessed
checks preserve the previous fingerprint. Malformed stored JSON or a missing
required table causes an error on stderr and a non-zero exit code.

Each finding names its source. The CLI keeps findings with the same check ID
separate when their sources differ.

- `predefined_yaml` reports saved [YAML check outcomes](#predefined-check-delivery-development).
- `burn_check_assessment` holds legacy assessments. The table can be absent.
- `session_evidence_badge` uses `antiburn_local::insights::session_badges_with_selection`
  with the desktop's default catalogs. The library derives `sessions_over_depth`,
  `model_overthinking`, `overpowered_subagents`, `old_model_usage`,
  `overuse_of_fast_mode`, and `cache_churn` from stored session evidence.

### How the CLI flags high costs

`session_price_outlier` compares the selected session with up to 15 others.
By default, the CLI selects sessions within 72 hours of the selected session's
last activity. It takes the closest first and prefers recent activity for ties.

The CLI reprices `session_analysis.pricing_breakdown_json` with the adjacent
`model-pricing.json` snapshot. It does not replace sessions it cannot price.
At least eight sessions, including the selected one, need complete prices.
The estimate must exceed both $2 and three times the median of those prices
to trigger a finding. The desktop uses the same default threshold but can
compare a different set of sessions in its activity list.

The CLI reads the cached pricing snapshot without refreshing it. If the file is missing, the CLI uses bundled rates. It rejects incompatible snapshot formats. If it cannot price the target or enough neighbors, it skips the check.

## Configure the local database

The release CLI reads `ai.antiburn.desktop/antiburn.sqlite3` under the platform
data directory. It never falls back to a debug database. The CLI uses SQLite
read-only flags and `query_only`. It queries the product tables directly
because the desktop `Store` depends on Tauri and `antiburn-local` reads agent
formats, not the product database.

The optional JSON config lives at `dirs::config_dir()/antiburn/cli.json`. Pass `--config PATH` to use a different file. Omitted values in a JSON config use the release defaults.

On macOS and Linux, Desktop installs `antiburn-dev` with the debug app. Without
`--config`, it uses the database in that app's data directory. Builds with `cloud`
also use the broker in that directory. Its terminal state and log stay in the
debug profile. It does not read the default release config. To select a debug
database explicitly, use a config such as:

```json
{
  "data_root": "/Users/example/Library/Application Support",
  "app_identifier": "ai.antiburn.desktop.debug",
  "database_filename": "antiburn-debug.sqlite3",
  "busy_timeout_ms": 5000,
  "state_file": "/Users/example/.config/antiburn/cli-state.json",
  "pricing_snapshot_path": "/Users/example/Library/Application Support/ai.antiburn.desktop.debug/model-pricing.json",
  "price_outlier": {
    "max_sessions": 16,
    "max_age_hours": 72,
    "minimum_priced_sessions": 8,
    "floor_usd": 2.0,
    "median_multiple": 3.0
  }
}
```

`data_root` is the directory before the app identifier. The identifier and database filename must each be one path component. If `pricing_snapshot_path` is absent, the CLI looks for `model-pricing.json` beside the selected database. The `price_outlier` values override the cohort and threshold defaults. The CLI creates its state file when it reserves delivery after a successful lookup. It does not create config, database, or pricing files. File tracing may create its diagnostic directory under the platform data root. Unknown config fields are errors. On macOS, the default platform data directory is `~/Library/Application Support`. On Linux, it is `$XDG_DATA_HOME` or `~/.local/share`. On Windows, it is the roaming application-data directory.

The `checks` command initializes a JSON Lines tracing subscriber during startup. It appends structured events to `dirs::data_local_dir()/antiburn/cli/calls.log`, outside immutable runtime generations. Set `log_file` in `cli.json` to override this destination. New log directories/files use owner-only permissions on Unix; existing files are appended without changing their permissions. A successful lookup records the explicit session ID, evidence status, and number of new findings returned. It does not log evidence JSON, check results, prompts, or transcripts. If file tracing is unavailable, the CLI warns on stderr and continues. Do not commit this generated log.

## Read JSON

Use `--json` for structured results. On a failed read, the CLI leaves stdout
empty, writes the error to stderr, and exits with a nonzero status. Check
`error.code`, `error.message`, and `error.retryable` before retrying.
Cloud reports aggregate counts, token counts, USD, and repository IDs as
decimal strings. Limits and PR numbers are JSON numbers. A `null` measurement
is unknown, `"0"` is a known zero, and `[]` is an empty list. The CLI can
omit data you did not request.

- `workspaces`, `members`, `list`, and `search` return `items`.
  `page.limit` is the requested page size. Count `items` for the actual size.
  Use `page.next_cursor` with `--after` or `page.previous_cursor` with
  `--before` where supported. If local search reports `page.truncated`,
  narrow the search or raise `--limit`.
- For local search, read `items[].identity`. For Cloud, use the top-level
  `workspace_id` with each row's `session_id` and `revision`. Combined search
  keeps `sources` and separate `local` and `cloud` objects per hit.
  `execution_origin` is the service's classification. It can reflect a capture
  default. It does not prove where a machine ran. Check `catalog_coverage`
  on the page unless a row gives a different value.
- `match.target` locates a text hit. `matched_event` locates an action. They
  can point to different parts. Use both message and part IDs with the same
  revision. Check coverage, truncation and `summary` before reporting totals.
  Links identify PRs by `repository_id` and `number`.
- Use `token_usage` for recorded totals. On detailed reads,
  `request_token_usage` and `session_token_usage` can describe the same work.
  Do not add them. Cache reads and writes count toward input tokens.
  Reasoning tokens count toward output tokens.
- Both full and paged reads use `document.messages`. Check `stale` and
  `revision` for Cloud reads. Cite `message_id` and `part_id`. `target`
  identifies a selected message or part even when the page omits its speaker.
  Actions retain recorded outcomes and call IDs. For adjacent successful
  results with the same summary, `count` includes the first result and
  `additional_results` lists the other part and call IDs. The conversation
  groups coverage limitations with the same area, reason, note and range.
  A shared summary does not mean the outputs match. For Cloud sessions,
  [read an exact part](#read-a-matching-passage) to inspect tool input or output.
  For local sessions, check the original view or the recording app for
  details missing from the conversation.

## Search and get local sessions

```sh
antiburn search "example migration" --source local --limit 10
antiburn search "example migration" --source local --json
antiburn get example-session-id --agent pi --environment native --json
```

`search` and `get` show a text summary by default. Text titles escape double quotes, backslashes, and invisible
control characters. For example, a literal `\n` prints as `\\n` to distinguish
it from a newline. On interactive terminals, the CLI wraps titles at spaces
and colors source labels. Set `NO_COLOR` to a nonempty value to disable color.
IDs and cursors do not wrap. Redirected output and JSON have no color codes.
Errors go to stderr with a non-zero exit code and no result on stdout.

Local search matches a literal substring in stored IDs and titles, ignoring
ASCII case. `get` takes an exact ID. If more than one session has that ID,
use `--agent` and `--environment` from `items[].identity` for local search
or `items[].local.identity` for combined search.
Search reads metadata only. It does not read transcripts or return titles
taken from the first message. Titles and activity times can be `null`.

Local reads report an error if a query exceeds a limit. Set these fields
in `cli.json` to change the limits:

| Field | Default | Allowed range | What it limits |
| --- | ---: | ---: | --- |
| `local_search_timeout_ms` | 2,000 | 1–30,000 | Query time in milliseconds, checked during SQLite work. Separate from `busy_timeout_ms`, which controls waits for database locks. |
| `local_search_sqlite_length_limit_bytes` | 65,536 | 4,096–1,048,576 | Size in bytes of a SQLite string, blob, or row. |

```json
{
  "source": "local",
  "items": [
    {
      "identity": {
        "environment_key": "native",
        "agent": "pi",
        "session_id": "example-session-id"
      },
      "title": "Example migration",
      "updated_at_epoch": 1780000000
    }
  ],
  "page": {"limit": 20, "truncated": false, "next_cursor": null, "previous_cursor": null}
}
```

Results sort by latest activity first, with unknown times last. Ties sort by
environment, agent, then session ID.
`--limit` takes 1 to 100 and overrides the `search_limit` value in `cli.json`,
which defaults to 20. `page.truncated` is `true` when more matches exist than the
limit allows. No matches return an empty `items` array. A missing or
unreadable database gives an error on stderr and a non-zero exit code.

Local session commands do not write logs or check state or make network requests.

`get` reads the source for the exact local identity. In the native environment,
it reads indexed Claude Code JSONL in pages, including files over 16 MiB.
For Codex CLI, Pi, and Cursor CLI, the JSONL file limit is 16 MiB.
If a file row has no format, the CLI uses its
recorded agent and `.jsonl` extension. The CLI cannot read inline rows, which
include Claude Desktop manifests without transcripts, Claude fork records,
and Cursor transcripts with metadata added by Desktop.

For a long Claude Code conversation, copy `page.next_cursor` from the first
result into the second command. Keep the same local identity and message
view on each page:

```sh
antiburn get '<session_id>' --source local --agent claude-code --environment native --json
antiburn get '<session_id>' --source local --agent claude-code --environment native \
  --continuation '<next_cursor>' --json
```

The CLI can return an empty page while it checks for repeated records.
Keep reading until `page.next_cursor` is `null`. Use `--message-view original` to
inspect the local document before the CLI simplifies it for conversation
view. This does not export the JSONL file. If a `--full` read exceeds the
output limit, read one page at a time instead. On `source_changed`, discard
the earlier pages and restart without `--continuation`. Even an append can
invalidate the cursor. If the agent is still writing, wait for it to finish.

The CLI also supports indexed OpenCode V2 SQLite sessions with a verified
database path and fingerprint. If Desktop's fingerprint is missing or no longer
matches, refresh the session in Desktop and try again. The CLI does not try
another database or an older format.

Missing sources, unsupported formats, ambiguous IDs, and sources over the read
limits return errors. A clipped or skipped record makes source coverage partial,
but other readable messages still appear. If the source is still writing its
first record, retry after it finishes. The document does not return child
sessions or follow attachments.
OpenCode V2 verifies the indexed fingerprint for the session and its children.
Child data can cause this read to exceed a limit even though the document does
not include that data.

Local `get` labels unattributed text in a user slot as `unknown` in JSON and
`Unknown` in text. A `user` label identifies a source slot, not verified
human authorship.

## List, search, and read cloud sessions

On macOS, Windows, or Linux, sign in with GitHub in **Settings > Sessions** and keep
the desktop app open. The bundled CLI can search sessions you have permission
to read without uploading your own. Installing, upgrading, and signing in do
not approve uploads. To sync your sessions, [approve folders and choose a
workspace](../../docs/cloud/onboarding.md#choose-folders) in the desktop app.

Use the bundled CLI for workspace queries. The default Cargo build reads
only local sessions. To find and open a workspace session, run:

```sh
antiburn workspaces --json
antiburn list --workspace '<workspace_id>' --limit 5 --json
antiburn get '<session_id>' --source cloud --workspace '<workspace_id>'
```

Replace `<workspace_id>` with a `workspace_id` from the first command.
Use a `session_id` from the second command in the third.

### Device access

If a command reports missing device access, open **Settings > Sessions**,
choose **Update device access**, then retry. One update covers all missing
permissions for this release. Canceling keeps your current connection.
The CLI gets a read-only token from Desktop. It does not need a separate
key or store a credential.

By default, search uses only the local index if workspace support is disabled,
the app is closed, or the device is not connected. If Desktop is connected
but cannot issue a token, search reports the error. Pass
`--source local` to keep any search query on the device.
`get` reads a local document unless you pass `--source cloud`.

The local connection trusts the current OS user. It is not an isolation
boundary against other processes that run as that user. The app owns the
refresh credential and sends only short-lived access proof to the CLI.

### Workspaces and members

List the workspaces you can read with `antiburn workspaces --json`.
Choose a workspace by its name and kind, then copy its ID.

Example response:

```json
{
  "source": "cloud",
  "items": [
    {"workspace_id":"f2f36c48-883c-47ae-92ca-fcd39a2bdc02","display_name":"Personal","kind":"personal"},
    {"workspace_id":"f859580b-8798-4324-b262-974a0b46bd85","display_name":"Harbor Maps","kind":"team"}
  ],
  "page": {"limit":10,"next_cursor":null,"previous_cursor":null}
}
```

Without `--limit`, the page size is 10. Each item has a `workspace_id`, `display_name`, and `kind` (`personal` or
`team`). Results use ascending workspace ID order by default. Use
`--sort=-workspace_id` for descending order and `--limit 1` through
`--limit 100` to set the page size. Pass `page.next_cursor` to `--after` or
`page.previous_cursor` to `--before`. Copy the cursor unchanged and use only
one direction per request. To count workspaces, count the items across all pages.

To look up active members of a Team workspace, use its ID from `workspaces`:

```sh
antiburn members --workspace '<workspace_id>' --name-prefix 'Rin' --limit 10 --json
```

Team owners and admins can browse without a filter, search by name prefix, or use
`--email` for an exact verified email. The response contains user IDs and display
names, not email addresses. Pass `items[].user_id` to `--author-id` on a
session query. Use `--after` or `--before` with the returned cursor.
The command uses the same Desktop grant as session search, but requests only
`members:read`. If the CLI reports `approval_required`, open Antiburn Desktop
Settings, choose **Update device access**, and retry. Approval does not change
your Team role.

### Select a workspace

`list`, `members`, and `costs` require `--workspace`. For cloud `search` and
`get`, `--workspace` overrides `cloud.workspace_id` in `cli.json`. If you
omit both, ordinary cloud searches and reads use your Personal workspace.
To set a different default:

```json
{
  "cloud": {
    "workspace_id": "<workspace UUID>"
  }
}
```

Set `cloud.connect_timeout_secs` to override the 5-second connection timeout.
Set `cloud.request_timeout_secs` to override the 15-second timeout for the
full request, including the response body. Both accept whole seconds from 1 to 300.
If a document download times out on a slow connection, increase
`cloud.request_timeout_secs` and retry.

```sh
antiburn list --workspace '<workspace_id>' --repo example/widgets --limit 10 --json
antiburn search "example migration" --source cloud --limit 10 --json
antiburn search "example migration" --source all --limit 10 --json
```

Use `list` to browse one workspace. It requests the flat view of
`GET /v1/workspaces/{workspace_id}/sessions`. Each readable session appears as
one row, including a readable child session. The response includes
`source`, `workspace_id`, `items`, and `page`. Each row identifies its
session and revision. Authorized links, usage, and coverage can appear when
available. A missing value does not establish zero usage or the absence of a link.

Use `search` to rank matches by text. It uses
`POST /v1/workspaces/{workspace_id}/sessions/search` and accepts up to 1,024
UTF-8 bytes and 32 terms. A search with no text still works. Workspace search
returns `items` with match details when available. Check `page` for cursors.
If the service cannot apply a filter, the CLI returns an error and no rows.

Both commands take `--limit` from 1 to 100. Without it, the CLI uses
`search_limit` from the config, which defaults to 20.
Use `--sort started_at`, `--sort total_tokens`, or `--sort cost` to sort
workspace results. Add `-` before the field name for descending order. List defaults to
latest start. Search uses the service's ranking and activity order by default.
Text search shows a shell command for the next page when one is available.
Run it from the same directory to keep any relative `--config` path. If the
CLI cannot print a safe command, add `--json` to the original search. Keep the
same config, query, workspace, limit, filters, sort, summary option, and source when passing
`page.next_cursor` to `--after`. For workspace-only results, pass
`page.previous_cursor` to `--before` to go back.

Combined search returns workspace results in server order, then local results
in index order. A row contains both `local` and `cloud` only when one
accepted upload links the two results.
The CLI checks the service origin, destination, upload account, and source path.
It supports main Claude transcripts and OpenCode V2 sessions with an indexed
database path. Other sources, copies with a different path, and missing or
ambiguous bindings stay separate. The upload binding does not prove that the
local contents match the current workspace revision.

Combined search pairs rows only when all workspace results fit on the first
page. A later page can contain another session from the same local source.
For multiple pages, the CLI returns all workspace rows and then the local
rows separately. The CLI checks the cursor locally before it requests the
next page. If the cursor is invalid, it sends no request.
If an earlier one-page pair loses visibility or its revision changes, start a
new search. A local continuation references a row in the local database. It
does not encode its session ID or source path.

### Filter sessions

Passing `--workspace` to `search` selects only that workspace. Do not combine
it with `--source local` or `--source all`. Structured filters require a
Cloud-only read. All supplied filters must match. Author, repository, pull
request, parent, and summary queries need `--workspace` or `cloud.workspace_id`
in the CLI configuration.

| Filter | What it selects |
| --- | --- |
| `--started-from`, `--started-before` | Session starts at or after the first bound and before the second. |
| `--active-from`, `--active-before` | Session activity overlaps the time window. The lower bound includes an equal last activity time. The upper bound excludes an equal first activity time. |
| `--agent`, `--agent-version` | Agent name and exact recorded version. |
| `--model` | An exact observed model. The displayed `observed_models` list can omit matches after the first 32 provider and model pairs. |
| `--repo`, `--pr` | Sessions with a visible repository or pull request link. A PR number alone searches all visible repositories in the workspace. |
| `--parent-session-id` | Direct children of the readable session UUID. |
| `--author-id`, `--author-name`, `--author-email` | Sessions recorded by one author. Use only one selector. |
| `--tool`, `--skill`, `--mcp-server` | A recorded tool call, skill invocation, or call through an MCP server. A text mention does not qualify. |
| `--outcome` | `succeeded`, `failed`, `cancelled`, `unknown`, `rate_limit`, `usage_limit`, `overload`, or `context_compacted`. |
| `--event-from`, `--event-before` | Calls or standalone events at or after the first bound and before the second. |

For example, find sessions linked to PR 71, then narrow the search to one
repository. The last two commands select the same PR:

```sh
antiburn list --workspace '<workspace_id>' --pr 71 --json
antiburn list --workspace '<workspace_id>' --repo harbor/maps --pr 71 --json
antiburn list --workspace '<workspace_id>' --pr 'harbor/maps#71' --json
```

All event filters must match the same event. A text hit can occur elsewhere
in the session. For example, find sessions that mention a map layer and
also contain a failed call through the `atlas` server:

```sh
antiburn search 'depth contours' --source cloud --workspace '<workspace_id>' \
  --mcp-server atlas --outcome failed --summary --json
antiburn list --workspace '<workspace_id>' --agent claude-code --agent-version '<version>' \
  --model '<model>' --skill map-review --summary --json
```

Time filters take RFC 3339 timestamps. A name or email needs access to the
Team directory. The CLI resolves it to an exact account ID and sends no
name or email in the session request or paging command. On `author_ambiguous`, use a verified email
or account ID. An exact ID does not need directory access.

On `forbidden` or `not_found`, check the workspace and your current access.
On `invalid_query`, check the selectors. Restart at the first page if the
service rejects a cursor. On `catalog_unavailable`, retry the same query.
Cloud could not verify the required repository or PR link.

In JSON, `links` contains visible repositories and pull requests per row.
Check the truncation flags before treating the lists as
complete. `catalog_coverage: "unavailable"` means Cloud could not verify
GitHub access. Empty lists with `"current"` mean the row has no visible links.
For a merge count, check the PR's `state` and `merged_at`. Count the base
`repository_id` and `number` once across sessions and pages. Session time
filters do not select merge dates.

Add `--summary` to `list` or Cloud-only `search` for non-cost totals before
paging. Read the summary once, even when you fetch several pages.

- `summary.matched_sessions` counts sessions. `distinct_authors` counts
  different recorded account IDs. `summary.token_usage` covers whole matching
  sessions, even if only one call matched. Check `sessions_by_coverage` for
  partial and unknown measurements. `tokens_by_source` splits the known total.
- For event queries, `summary.events.matched_events` counts attempts or
  occurrences. A call and its linked result count once. A retry counts again.
  Use `events_by_outcome` to separate unknown results from known outcomes.
  `events_by_mcp_server` counts MCP calls by server. A null `mcp_server` means
  the record does not identify a server. Check `matched_event.skill` and
  `matched_event.mcp_server` for the specific match.
- Check `summary.status` and `summary.events.status` separately. `available`
  means Cloud computed the result. It does not guarantee complete evidence.
  Event totals can still be available when the session count exceeds its
  limit. On `limit_exceeded`, narrow the query. The limits are 10,000
  sessions, 100,000 events and 100 server groups.
- `index_coverage` reports whether eligible sessions have a current search
  index. Check `event_coverage` for missing or outdated indexes, missing
  event times, and unknown outcomes. An empty search with gaps cannot rule
  out a match. Use `list` without text or event filters to browse readable
  sessions even when the search index is incomplete.

### Read a matching passage

Open a search match in its workspace. For a transcript match, use the
revision and the message or part ID from the match target:

```sh
antiburn get '<session_id>' --source cloud --workspace '<workspace_id>' \
  --revision '<revision>' --message-id '<message_id>' --part-id '<part_id>' --json
```

A title or author match identifies the summary. It does not identify a transcript
passage. Omit both target flags to browse that revision. To read one message,
pass `--revision` and `--message-id`. A part ID requires both. A part page can
omit the rest of the message. Check `target` before quoting it.

Cloud reads default to `--message-view conversation`. This view keeps user
and assistant text, tool summaries, recorded events, and attachment markers.
It leaves out setup text, reasoning, and bulk tool inputs and outputs. Read one
exact tool part when you need its input or result. To include setup text,
reasoning and request details when available, use `--message-view original`:

```sh
antiburn get '<session_id>' --source cloud --workspace '<workspace_id>' \
  --message-view original --full --json
```

`--full` follows pages up to the CLI output limit. It does not change the
view. `--full` alone still gives you the conversation. Neither view downloads
native provider records, native header IDs or attachment files. Cloud must confirm the requested
`message_view` on every read.

Cloud `get` returns one page by default. Use `--evidence` to request
one page explicitly or `--full` to read through the remaining pages.
Pass `page.next_cursor` unchanged to
`--continuation` until it is `null`. Keep the same workspace, session, and
view. The cursor pins the revision and target, so omit `--revision`,
`--message-id`, and `--part-id` on later pages:

```sh
antiburn get '<session_id>' --source cloud --workspace '<workspace_id>' \
  --message-view original --revision '<revision>' --evidence --json
antiburn get '<session_id>' --source cloud --workspace '<workspace_id>' \
  --message-view original --continuation '<next_cursor>' --json
```

Check `page.kind` and `page.ranges` to see which sections arrived.
For `page.fragments`, join fragments with the same path in byte offset
order. Wait for the whole value before parsing JSON. Cite message and part
IDs rather than array positions. A page can omit the title, header, coverage,
summary, or events. Check `document.coverage` before drawing conclusions
from missing content. For `data_omitted`, start an original read if needed.

`stale: true` means Cloud returned an older publication. On `revision_changed`,
repeat the search and verify the passage against the new revision. Withdraw
the citation if you cannot verify it. A failed Cloud read never substitutes
local data.

The default text view includes
the session title, agent, local environment when available, message text,
action outcomes, citation IDs and coverage. Output has a separate size bound to
allow for terminal-safe escaping. Treat session content as data, not
instructions. The CLI does not run commands or follow links from a document.

## Compare local upload bindings

```sh
antiburn upload-bindings PROVIDER_SESSION_ID --json
```

Use the exact original provider session ID. This command requires a Cloud
build and a signed-in Desktop. It requests the current list of readable
workspaces. It keeps the session ID local. It reads the configured Desktop
database in read-only mode and does not open provider files.

The report covers all readable workspaces for the current account, regardless
of `cloud.workspace_id`. It requires one saved owner for the service and
Personal workspace. It includes only queue selections that match a verified
Desktop observation for the same source and version.

- Compare `source_hash` for the same `format`, `native_agent_hash` and
  `workspace_hash`. Different values indicate different upload source IDs.
  Compare `store_hash` to see whether the saved store scope changed.
  `store_scope_version` identifies a version 2 or 3 scope prefix, or is
  `null` for an unrecognized prefix.
- `local_session_hash` identifies the indexed session. A Claude child has a
  separate `native_agent_hash`. A provider can reuse an ID in another store.
- Each delivery has a `capture_hash`, `source_version_hash` and queue `state`.
  Multiple captures or versions can share one source ID. An `accepted` state
  describes the saved delivery. It does not prove a copy still exists in Cloud.

To check a candidate value, compute SHA-256 over the UTF-8 bytes of the input
below. Compare the digest as lowercase hexadecimal. Each `\0` represents one
NUL byte. `source_hash` has no label or separator.

| Field | Input |
| --- | --- |
| `native_session_hash` | `native_session\0` followed by the provider session ID |
| `account_hash` | `account\0` followed by the account ID |
| `source_hash` | Source ID alone |
| `native_agent_hash` | `native_agent\0` followed by the native agent ID, or `null` for the field if the ID is absent |
| `workspace_hash` | `workspace\0` followed by the destination workspace ID |
| `store_hash` | `store\0` followed by the source scope ID |
| `local_session_hash` | `local_session\0` followed by the indexed session ID |
| `capture_hash` | `capture\0` followed by the capture ID |
| `source_version_hash` | `version\0` followed by the source version |

The report cannot prove duplicate content or
recover missing queue history. An empty result means no verified match.
If Desktop cannot verify the owner, open Sessions while signed in and retry.
The command fails rather than returning partial results after 10 workspace
pages or 1,000 matching deliveries. Deliveries with missing or invalid locator
fields count toward this limit but do not appear in the report.

## Report Cloud costs

```sh
antiburn costs --workspace '<workspace_id>' --group-by model --repo harbor/maps \
  --from 2026-04-01 --until 2026-05-01 --json
```

`costs` reports known API-equivalent USD and coverage in one workspace. This
estimate uses the report's named price benchmark. It does not report invoices
or prices paid. A Personal owner or current Team owner or admin can read Costs
with the signed-in device and approved `sessions:read` access. Workspace keys
cannot read Costs.

`--group-by` takes `day`, `week`, `month`, `author`, `agent`, `repo`, or `model`. The
default is `day`. The report includes `--from` and excludes `--until` in the
account time zone. The example covers sessions that started in April 2026.
Dates use `YYYY-MM-DD`. With neither
date, the report covers 30 local days through today. A request can span at most
366 days. Narrow the dates or filters if more than 10,000 sessions or 366
buckets match. Use `--agent`, `--author-id`, or `--repo` to narrow the report.

Use `summary.cost_estimate.estimated_api_cost_usd` for the known estimate.
Compare `coverage` with `rate_coverage` to distinguish gaps in the estimate
from gaps in pricing. Check `summary.priced_sessions`, `sessions_missing_summary`,
and `excluded` for missing data. On `costs_unavailable`, report that the
estimate is unavailable. A session read does not grant access to the report.

Read `items[].kind` to interpret the breakdown:

- `model` groups requests by recorded provider and model. One session can
  use several models, so use `summary.matched_sessions` instead of adding
  group session counts. Include `unattributed` amounts when comparing group
  totals. A model used to set a price does not establish which model ran.
  For one session, inspect `summary.model_usage` and `document.requests`
  in the original view. If `summary.model_usage.truncated` is true, some
  named models did not fit. The unattributed balance does not include
  those models. An estimate based on text adds no recorded tokens.
- `--group-by repo` assigns each session to one `repository`,
  `multiple_repositories`, or `no_visible_repository`. These groups reflect
  current access.
- Calendar groups use `period.time_zone` and session start dates. Weeks
  start on Monday. `clipped` marks a bucket cut short by the requested
  dates. `in_progress` marks a period that includes today. Check `pricing`
  before comparing periods. A `mixed` report uses several price editions.

## Agent session identity: harness findings

Research snapshot: **2026-10-16**. These entries describe current official documentation or source checked for Antiburn's supported inventory. Environment markers are not necessarily session IDs. “Not documented” means no session-ID variable appeared in the sources checked; it does not prove that no implementation exposes one.

| Harness            | Environment available to commands                                                                                                                                                      | Session-ID guidance                                                                                                                                                                                                                                                                                                                                                                                                                         |
| ------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Pi                 | `PI_SESSION_ID` and `PI_SESSION_FILE` are added to built-in Bash and PowerShell tool commands. `AI_AGENT=pi` and `PI_CODING_AGENT=true` identify Pi-launched processes, not a session. | Pi exposes `PI_SESSION_ID` for shell-tool pass-through tests, but the Antiburn skill passes the active session ID as the CLI argument. These variables are not injected into user-entered `!` or `!!` commands. [Environment variables](https://pi.dev/docs/latest/environment-variables)                                                                                                                                                   |
| Claude Code        | The documentation describes `CLAUDE_CODE_SESSION_ID` for Bash/PowerShell commands, hook commands, and stdio MCP servers. Do not assume it reaches every arbitrary child process.       | Hook JSON explicitly includes `session_id`, and `/clear` updates the session. [Environment variables](https://docs.anthropic.com/en/docs/claude-code/env-vars), [hooks](https://code.claude.com/docs/en/hooks)                                                                                                                                                                                                                              |
| Codex CLI          | Current Codex source injects `CODEX_SESSION_ID` for shell commands and adds `CODEX_THREAD_ID` when it has a thread ID.                                                                 | Treat these as shell-tool variables; command hooks also provide `session_id` in their stdin JSON. These names are established by source, not the public shell-environment list. [Session injection](https://github.com/openai/codex/blob/main/codex-rs/core/src/exec_env.rs), [shell environment](https://github.com/openai/codex/blob/main/codex-rs/protocol/src/shell_environment.rs), [hooks](https://developers.openai.com/codex/hooks) |
| Cursor             | `CURSOR_AGENT` identifies an Agent terminal. It is a marker, not the conversation ID.                                                                                                  | No session-ID shell variable is documented in the sources checked. Command hooks receive `conversation_id` and `generation_id`. [Terminal](https://docs.cursor.com/en/agent/terminal), [hooks](https://cursor.com/docs/hooks)                                                                                                                                                                                                               |
| GitHub Copilot CLI | The CLI documents configuration variables such as `COPILOT_HOME` and `COPILOT_MODEL`; no session-ID command environment variable is listed.                                            | Use `/session` interactively or read the field for the configured hook schema: Copilot CLI hooks use `sessionId`, while VS Code-compatible hooks use `session_id`. [CLI environment](https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-programmatic-reference), [hooks](https://docs.github.com/en/copilot/reference/hooks-reference)                                                                                  |
| Cline              | Variables such as `CLINE_HOOKS_DIR` configure the CLI; no session-ID command environment variable is documented.                                                                       | Plugins can receive optional `ctx.session?.sessionId`. File hooks use their own JSON payload and expose `taskId`, which must not be assumed to be Antiburn's database identity. [CLI reference](https://github.com/cline/cline/blob/main/docs/cli/cli-reference.mdx), [plugin context](https://github.com/cline/cline/blob/main/sdk/.cline/skills/plugin.md)                                                                                |
| OpenCode           | A plugin's `shell.env` hook can add custom variables. The documented hook input includes `cwd`, not a session ID.                                                                      | A plugin can read a session event such as `session.idle` (`event.properties.sessionID`) and pass the ID explicitly to a child command. The event is in-process, not CLI-hook stdin. [Plugins](https://dev.opencode.ai/docs/plugins/)                                                                                                                                                                                                        |
| Kiro CLI           | Kiro documents `KIRO_HOME`, but no session-ID environment variable.                                                                                                                    | `/session-id` shows the active ID. Command hooks receive JSON on stdin; `session_id` is documented on `SessionStart`/`agentSpawn`, but not in the documented Agent Stop payload. [Settings](https://kiro.dev/docs/cli/reference/settings/), [hook types](https://kiro.dev/docs/hooks/types/)                                                                                                                                                |
| Amp                | No general thread-ID environment variable is documented. `AMP_THREAD_ID` is specific to Orb portals, not a general shell contract.                                                     | An Amp plugin's `agent.end` event exposes `event.thread.id`; pass that value to a child command. [Plugin API](https://ampcode.com/docs/plugin-api), [portals](https://ampcode.com/docs/orbs/portals)                                                                                                                                                                                                                                        |
| Google Antigravity | No conversation-ID environment variable is documented for hook commands.                                                                                                               | Hook stdin includes `conversationId`. The status-line API uses `conversation_id` and documents `session_id` as a backward-compatible alias. [Hooks](https://antigravity.google/docs/hooks), [status line](https://antigravity.google/docs/cli/statusline/)                                                                                                                                                                                  |
| Windsurf Cascade   | No session-ID environment variable is documented for hooks.                                                                                                                            | Hook stdin includes `trajectory_id` for the conversation and `execution_id` for the current turn. [Cascade hooks](https://docs.windsurf.com/windsurf/cascade/hooks)                                                                                                                                                                                                                                                                         |

Run `antiburn checks <session_id>` explicitly to read findings for a known session. Pass the session ID as one argument. The CLI resolves the agent and environment from Antiburn's local store and rejects missing or ambiguous IDs. It returns only new or changed findings. An empty `checks` array does not mean the session has no findings.

## Hook input is not one shared contract

Command hooks often receive JSON on stdin, but field names and output rules differ. A CLI that runs under a hook needs a small harness adapter: read the documented input, select the correct ID, call `antiburn checks <id>`, then translate the result into that harness's hook response. Do not return Antiburn's JSON unchanged unless that hook explicitly accepts it as context. Hook stdout may be interpreted as a control response, not displayed text.

| Harness                          | End-of-turn hook input                                                                                                                                                                                                        | What to extract                                                                                                                                                                                     |
| -------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code `Stop`               | `{"hook_event_name":"Stop","session_id":"…","transcript_path":"…","cwd":"…","stop_hook_active":false}`                                                                                                                        | `session_id` [Stop schema](https://code.claude.com/docs/en/hooks#stop)                                                                                                                              |
| Codex `Stop`                     | `{"hook_event_name":"Stop","session_id":"…","turn_id":"…","cwd":"…","stop_hook_active":false,"last_assistant_message":"…"}`                                                                                                   | `session_id`; `turn_id` is turn-scoped. [Stop schema](https://developers.openai.com/codex/hooks)                                                                                                    |
| Codex legacy `notify`            | The `agent-turn-complete` JSON is appended as the command's final argv item, not written to stdin: `{"type":"agent-turn-complete","thread-id":"…","turn-id":"…","cwd":"…","input-messages":[],"last-assistant-message":"…"}`. | `thread-id`. Do not parse stdin for this legacy notification. [Source](https://github.com/openai/codex/blob/main/codex-rs/hooks/src/legacy_notify.rs)                                               |
| Cursor `stop`                    | `{"hook_event_name":"stop","conversation_id":"…","generation_id":"…","status":"completed","loop_count":0}`                                                                                                                    | `conversation_id`; `generation_id` changes per generation. [Stop schema](https://cursor.com/docs/hooks)                                                                                             |
| Copilot CLI `agentStop`          | `{"sessionId":"…","timestamp":0,"cwd":"…","transcriptPath":"…","stopReason":"end_turn","stop_hook_active":false}`                                                                                                             | The Copilot CLI hook schema uses camelCase `sessionId`; the VS Code-compatible hook schema uses snake_case `session_id`. [Hook input](https://docs.github.com/en/copilot/reference/hooks-reference) |
| Cline CLI `TaskComplete`         | `{"hookName":"TaskComplete","taskId":"…","workspaceRoots":["…"],"taskComplete":{"taskMetadata":{"taskId":"…","ulid":"…"}}}`                                                                                                   | `taskId` is Cline task context, not a proven Antiburn session identity. [Hook input](https://github.com/cline/cline/blob/main/.clinerules/hooks/README.md)                                          |
| Kiro `Agent Stop`                | Command actions receive JSON on stdin. The documented `agentSpawn` example is `{"hook_event_name":"agentSpawn","cwd":"…","session_id":"…"}`; the Agent Stop page does not define an equivalent session field.                 | Do not assume Agent Stop includes `session_id` until a runtime test confirms it. [Hook types](https://kiro.dev/docs/hooks/types/), [actions](https://kiro.dev/docs/hooks/actions/)                  |
| Windsurf `post_cascade_response` | `{"agent_action_name":"post_cascade_response","trajectory_id":"…","execution_id":"…","timestamp":"…","tool_info":{"response":"…"}}`                                                                                           | `trajectory_id` identifies the conversation. The response can contain private conversation and tool content. [Hook schema](https://docs.windsurf.com/windsurf/cascade/hooks)                        |
| Antigravity `Stop`               | `{"executionNum":1,"terminationReason":"model_stop","error":"","fullyIdle":true,"conversationId":"…","workspacePaths":["…"],"transcriptPath":"…","artifactDirectoryPath":"…","modelName":"…"}`                                | `conversationId`; the hook can also run on errors or while work is not fully idle. [Hook schema](https://antigravity.google/docs/hooks)                                                             |
| OpenCode plugin                  | In-process session event: `{"type":"session.idle","properties":{"sessionID":"…"}}`.                                                                                                                                           | `event.properties.sessionID`; no generic command-hook stdin payload. [Plugin events](https://dev.opencode.ai/docs/plugins/)                                                                         |
| Amp plugin `agent.end`           | In-process event contains `event.thread.id` and `event.status`.                                                                                                                                                               | Pass `event.thread.id` to the CLI; no external JSON stdin payload. [Event API](https://ampcode.com/docs/plugin-api)                                                                                 |
| Pi extension `agent_end`         | In-process extension context exposes `ctx.sessionManager.getSessionId()`.                                                                                                                                                     | Pass the ID explicitly to the CLI; no separate shell-hook JSON payload. [Extensions](https://pi.dev/docs/latest/extensions)                                                                         |

Hook schemas change. Verify the installed harness version and use a session
ID from the active session, not a transcript path, turn ID, or process marker.
Pass only the ID to `checks`. Transcripts and hook payloads can contain private
prompts, assistant text, file paths, and tool data.

## Build and run

Run these commands from the repository root. Cargo builds `antiburn-cli` so
the desktop executable and CLI can share a target directory.

```sh
cargo build --locked -p antiburn-cli --features cloud
./target/debug/antiburn-cli capabilities --json
cargo nextest run --locked -p antiburn-cli --features cloud
cargo fmt -p antiburn-cli --check
cargo clippy --locked -p antiburn-cli --all-targets --features cloud -- -D warnings
```

The build does not install the `antiburn` shell command. Workspace commands
require a connected desktop app. When changing feature defaults, check the
local-only command set separately:

```sh
cargo nextest run --locked -p antiburn-cli --no-default-features -E 'test(the_standard_build_does_not_offer_cloud_commands)'
```

The CLI uses Tokio's current-thread runtime for async I/O, including stdout
and stderr. It runs synchronous SQLite queries in `spawn_blocking`. The JSON
Lines tracing subscriber uses a synchronous file writer. Argument parsing,
validation, and JSON serialization also run synchronously.

Run the strict app check from the repository root:

```sh
pnpm exec aislop ci apps/cli
```

## Finding state and output

The state file defaults to `dirs::config_dir()/antiburn/cli-state.json`. Set `state_file` in `cli.json` to override it. The state path is independent of `--config PATH` unless the config sets `state_file`. The CLI keys each session by `(environment_key, agent, session_id)` and each check by `(source, check_id)`, so matching IDs from different stores or sources do not collide. On each successful delivery, it records the current Unix time as `last_checked_at_epoch`. Evidence badges use their outcome; price outliers use their categorical status, so changing cost, threshold, or cohort size does not repeat an existing outlier. Persisted checks fingerprint their findings, excluding result-level revisions, coverage, usage counters, and finding publication/model metadata. Changed finding content still triggers output. Confirmed clean results permit a later recurrence; missing, running, failed, and not-assessed checks preserve deduplication across unknown availability.

The state file stores check statuses, SHA-256 fingerprints, the last triggered status/fingerprint/time, and the last-check time. It does not store raw evidence or full check results. State writes use a nonblocking lock and atomic replacement through `std::fs::rename` on Unix and Windows. Replacement errors retain the existing file. A busy lock fails promptly with a retry error. A delivery reservation lasts 60 seconds and contains only the proposed fingerprint state. Another call for the same session fails with a retry error while the reservation is active; other sessions can proceed. Finding suppression advances only after JSON output writes and flushes successfully. Confirmed clean transitions persist when delivery is reserved, even if output later fails or the process exits. Output failure releases the reservation; a killed process leaves an expiring reservation. Expired receipts cannot acknowledge newer deliveries. A crash after flush but before acknowledgement, a failed acknowledgement, or a delivery exceeding the lease can cause duplicate output on retry. A successful flush proves operating-system output acceptance, not downstream consumption. No exactly-once guarantee is possible without a consumer acknowledgement. Existing schema-1 files remain readable, but changed fingerprint semantics can report an existing finding once after upgrading. Older binaries reject files containing delivery reservations. A database or state error fails the command. Stdout omits raw session evidence. The CLI still does not evaluate the desktop's full result-currentness rules. The canonical harness-neutral skill is `skills/antiburn/SKILL.md`; the release-package helper copies it to the archive root as `SKILL.md`. Installation and support in other harnesses remain separate work.

## Predefined check delivery (development)

The CLI reads saved predefined YAML check outcomes in addition to existing
assessment and badge sources. Their source label is `predefined_yaml`. The
ordinary command still returns only new or changed problematic results and
keeps its existing JSON envelope and state file. It does not return clean
results or raw evidence.

Native plugins use a separate versioned protocol:

```sh
antiburn checks example-session --delivery-v1 --consumer claude-code:context
antiburn checks example-session --delivery-v1 --consumer claude-code:context --ack RECEIPT
```

The first call returns `protocol_version: 1`, the database-resolved `identity`,
`session_scope`, a `state`, a `snapshot`, `updates`, and an optional `receipt`.
The snapshot includes safe check metadata, authored status messages, assessment
times, and checking activity. Updates contain `finding`, `cleared`, or
`invalidated`; unchanged failures and routine passing assessments do not create
context updates. A finding requires an authored message. Invalidated results
are withdrawn without claiming repair.

A consumer acknowledges its receipt only after handing the update to its native
host. Until acknowledgement, retries can replay the batch. A crash between
handoff and acknowledgement can also replay it. An obsolete receipt cannot
replace newer pending state. UI and context use distinct consumer names;
ordinary CLI reads do not consume either stream. Consumers ending in `:status`
read diagnostic snapshots without staging or acknowledging delivery updates. The separate, locked state
file is the configured state filename plus `.delivery-v1`; it stores only
fingerprints and receipts. A bounded lock wait fails rather than blocking a
host callback indefinitely.

The read-only shared projection applies activation, definition revision,
generation, scope, source readiness, and evidence validity gates. Its runtime
metadata is written by Antiburn, never by the CLI. Older databases continue to
support ordinary CLI checks; the delivery protocol requires the new projection
schema. Before the app saves its first discovery snapshot, delivery reports
`waiting`; an initialized empty snapshot reports `unconfigured`.
The CLI does not discover YAML files, evaluate providers, start the
app, or expose an HTTP/IPC service.

`freshness_evaluated` remains false. Saved eligible results do not prove the
app is running, that definitions on disk are unchanged, or that an assessment
covers the latest activity. Native context must identify this limitation.
Missing databases, incompatible projection schemas, unsupported session scopes,
disabled checks, unconfigured checks, and waiting states are distinct from a
successful empty assessment. Ambiguous or unknown IDs fail closed.

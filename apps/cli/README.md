# Antiburn CLI

Desktop distribution builds package the native `antiburn` CLI target under the private runtime filename `antiburn-cli` and prepare its durable per-user runtime automatically. See [installation, ownership and acceptance](../../docs/cli-installation.md). Run `antiburn capabilities --json` without opening any database. The desktop launcher remains separately packaged.

The CLI gives agent harnesses a JSON interface for Antiburn check updates and local session search.

**Current status:** `antiburn checks <session_id>` reads Antiburn's local SQLite database in read-only mode, derives six evidence-based checks with `antiburn-local`, synthesizes a bounded priced-session outlier from cached analysis, and returns only new or changed problematic findings. It omits raw evidence from stdout and tracks per-session changes in a separate local state file.

The CLI starts a Tokio current-thread runtime. Stdout and stderr use Tokio async I/O. The SQLite lookup runs in `spawn_blocking` because rusqlite is synchronous. The low-volume JSON Lines tracing subscriber uses its synchronous file writer for diagnostics. Argument parsing, validation, and JSON serialization remain synchronous.

## Build and run

From this directory:

```sh
cargo build
cargo nextest run
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

The executable is `target/debug/antiburn`:

```sh
./target/debug/antiburn checks example-session-id
```

The successful response is one JSON object on stdout. The CLI returns only new or changed problematic checks. It omits raw evidence from the response:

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

`freshness_evaluated` is always `false`. The CLI does not apply the desktop's full evidence-currentness rules. A returned evidence-derived finding reflects the stored evidence snapshot; do not describe it as current. The CLI evaluates clean states internally to detect resolution; missing, not-assessed, and incomplete checks preserve the last assessed fingerprint, but it never returns them. For persisted rows, `result_matches_input_revision` is only one part of currentness; the CLI returns a finding only when a completed result has findings. Malformed stored JSON or a missing required table returns an error on stderr and a non-zero exit code.

Every returned item in `checks` names its source. Persisted findings come from `burn_check_assessment`. Evidence-derived findings come from the public `antiburn_local::insights::session_badges_with_selection` API, which uses the same default catalogs as the desktop. It derives `sessions_over_depth`, `model_overthinking`, `overpowered_subagents`, `old_model_usage`, `overuse_of_fast_mode`, and `cache_churn` from typed session evidence. It keeps findings from each source distinct if they share a check ID. The CLI does not implement those evidence-detector rules.

The CLI also returns the `session_price_outlier` source. It reprices cached `session_analysis.pricing_breakdown_json` with the adjacent `model-pricing.json` snapshot; it does not read a stored high-cost flag. The cohort contains the target and up to 15 neighboring sessions within 72 hours of the target's last-activity timestamp. The CLI orders neighbors by time distance, then activity recency. It selects at most 16 sessions before checking whether their prices are usable, so it does not reach farther back to replace an unpriced neighbor. At least 8 sessions must have fully priced breakdowns. The target is flagged only when its estimated cost is strictly greater than `max($2, 3 × median(cohort costs))`. The defaults match the desktop's numerical threshold, but the bounded target-centered cohort can differ from the desktop's visible activity-list cohort.

The CLI reads the cached pricing snapshot without refreshing it. If the file is missing, the CLI uses bundled rates. It rejects incompatible snapshot formats. If it cannot price the target or enough neighbors, it skips the check.

By default, the CLI looks for `antiburn.sqlite3` under `ai.antiburn.desktop` in the platform data directory. It assumes release-build values and does not fall back to debug paths. The database is opened with SQLite read-only flags and `query_only` enabled. `antiburn-local` does not expose a reader for Antiburn's product database; its read-only source-database readers are for agent session formats. The desktop's product `Store` lives in the Tauri app, so the standalone CLI keeps a small read-only query layer for the product tables. The session ID comes only from the command argument; the CLI does not read `PI_SESSION_ID` or another harness variable. It fails closed if the ID matches multiple agent/environment identities.

The optional JSON config lives at `dirs::config_dir()/antiburn/cli.json`. Pass `--config PATH` to use a different file. Omitted values in a JSON config use the release defaults.

On macOS and Linux, Desktop installs `antiburn-dev` with the debug app. Without
`--config`, it uses the database in that app's data directory. Cloud builds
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
  "pricing_snapshot_path": "/Users/example/Library/Application Support/ai.antiburn.desktop/model-pricing.json",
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

Run the debug binary by its full path from this crate:

```sh
cargo build
./target/debug/antiburn capabilities --json
```

Checks write their own local diagnostic log. Capabilities does not initialize file
logging or load config. Source builds do not install a shell command automatically.

## Search and get local sessions

```sh
antiburn search "example migration" --limit 10
antiburn search "example migration" --json
antiburn get example-session-id --agent pi --environment native --json
```

`search` and `get` show a text summary by default. Pass `--json` for scripts
and agents. Text titles escape double quotes, backslashes, and invisible
control characters. For example, a literal `\n` prints as `\\n` to distinguish
it from a newline. On interactive terminals, the CLI wraps titles at spaces
and colors source labels. Set `NO_COLOR` to a nonempty value to disable color.
IDs and cursors do not wrap. Redirected output and JSON have no color codes.
Errors go to stderr with a non-zero exit code and no result on stdout.

Local search matches a literal substring in stored IDs and titles, ignoring
ASCII case. `get` takes an exact ID. If more than one session has that ID,
use `--agent` and `--environment` from `local.identity` in the search result.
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
  "sources": {"local": {"truncated": false}},
  "sessions": [
    {
      "local": {
        "identity": {
          "environment_key": "native",
          "agent": "pi",
          "session_id": "example-session-id"
        },
        "title": "Example migration",
        "updated_at_epoch": 1780000000
      }
    }
  ],
  "truncated": false
}
```

Results sort by latest activity first, with unknown times last. Ties sort by
environment, agent, then session ID.
`--limit` takes 1 to 100 and overrides the `search_limit` value in `cli.json`,
which defaults to 20. `truncated` is `true` when more matches exist than the
limit allows. No matches return an empty `sessions` array. A missing or
unreadable database gives an error on stderr and a non-zero exit code.

Local session commands do not write logs or check state or make network requests.

`get` reads the source for the exact local identity. In the native environment,
it supports Claude Code, Codex CLI, Pi, and Cursor CLI transcripts indexed as
JSONL files up to 16 MiB. If a file row has no format, the CLI uses its
recorded agent and `.jsonl` extension. The CLI cannot read inline rows, which
include Claude Desktop manifests without transcripts, Claude fork records,
and Cursor transcripts with metadata added by Desktop.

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

## List, search, and read Cloud sessions

Official Desktop installs and upgrades include the CLI with Cloud. The default
Cargo build uses only local sessions. On macOS and Linux, the bundled CLI can
reuse the Cloud connection in a running Desktop app. On Windows, search uses
the local index. Explicit Cloud reads can report `not_connected` even if
Desktop is signed in. Signing in again cannot enable Cloud reads on Windows.

On macOS and Linux, sign in with GitHub in **Settings > Sessions**. To upload
sessions, choose folders and a workspace there and confirm your choices.
Installing or upgrading does not enable sync for local-only users.
If a command reports missing device access, open Antiburn Desktop Settings,
choose **Update device access**, then retry. Settings shows one update for all
actions missing from this release. Canceling leaves your current connection in place. The CLI
does not ask for a separate key or store a credential. Use a matching Desktop build that
provides a read-only token. If Cloud is disabled, the app is closed,
or the device is not connected, search uses only the local index. If Desktop is
connected but cannot issue a token, search reports the error. Pass
`--source local` to keep any search query on the device.
`get` reads a local document unless you pass `--source cloud`.

The local connection trusts the current OS user. It is not an isolation
boundary against other processes that run as that user. The app owns the
refresh credential and sends only short-lived access proof to the CLI.

List the workspaces you can read with `antiburn workspaces --limit 1 --json`. The CLI uses
`GET /v1/me/workspaces?page%5Bsize%5D=1` with no body. It obtains its bearer
token from Desktop. The token needs both `sessions:list` and `sessions:read`.
The command does not accept an API key.

Example response:

```json
{
  "items": [{"workspace_id":"82000000-0000-4000-8000-000000000001","display_label":"Synthetic team","kind":"team"}],
  "page": {"size":1,"next_cursor":null,"previous_cursor":null,"total_count":null}
}
```

Without `--limit`, the page size is 10. Each item has a `workspace_id`, `display_label`, and `kind` (`personal` or
`team`). Results use ascending workspace ID order by default. Use
`--sort=-workspace_id` for descending order and `--limit 1` through
`--limit 100` to set the page size. Pass `page.next_cursor` to `--after` or
`page.previous_cursor` to `--before`. Copy the cursor unchanged and use only
one direction per request. `--include-total` requests `page.total_count` as a
decimal string. A failed request writes an error to stderr and no page to stdout.

To look up active members of a Team workspace, use its ID from `workspaces`:

```sh
antiburn members --workspace '<workspace_id>' --name-prefix 'Alex' --limit 10 --json
```

Team owners and admins can browse without a filter, search by name prefix, or use
`--email` for an exact verified email. The response contains user IDs and display
names, not email addresses. Use `--after` or `--before` with the returned cursor.
The command uses the same Desktop grant as session search, but requests only
`members:read`. If the CLI reports `approval_required`, open Antiburn Desktop
Settings, choose **Update device access**, and retry. Approval does not change
your Team role.

Cloud reads default to the account's Personal workspace. To select another
workspace you can access, set `cloud.workspace_id` in the CLI configuration:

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
`schema_version`, `items`, and `page`. Each row identifies its workspace,
session, and revision. Authorized links, usage, and coverage can appear when
available. A missing value does not establish zero usage or the absence of a link.

Use `search` to rank matches by text. It uses
`POST /v1/workspaces/{workspace_id}/sessions/search` and accepts up to 1,024
UTF-8 bytes and 32 terms. A search with no text still works. JSON search
puts the Cloud row under `sessions[].cloud` to keep the same shape for local,
Cloud, and combined results. Flat search also returns `schema_version` and `page`.
Older Cloud versions can answer compatible searches in the legacy format.
If the service cannot apply a filter, the CLI returns an error and no rows.

Both commands take `--limit` from 1 to 100. Without it, the CLI uses
`search_limit` from the config, which defaults to 20. Use `page.next_cursor`
with `--after` and `page.previous_cursor` with `--before` for a Cloud-only page.
Use `--sort started_at`, `--sort total_tokens`, or `--sort cost` to set the Cloud
order. Add `-` before the field name for descending order. List defaults to
latest start. Search uses the service's ranking and activity order by default.
Text search shows a shell command for the next page when one is available.
Run it from the same directory to keep any relative `--config` path. If the
CLI cannot print a safe command, add `--json` to the original search. Keep the
same config, query, workspace, limit, filters, and source when passing
`next_cursor` to `--after`. For Cloud-only searches, pass `previous_cursor` to
`--before` to go back.
Combined search returns Cloud hits in server order, then local hits in local
index order. A row contains both `local` and `cloud` only when a returned Cloud
hit and a local search result have one matching accepted upload binding.
The CLI checks the service origin, destination, upload account, and source path.
It supports main Claude transcripts and OpenCode V2 sessions with an indexed
database path. Other sources, copies with a different path, and missing or
ambiguous bindings stay separate. The upload binding does not prove that the
local contents match the current Cloud revision.

Combined search pairs rows only when the whole Cloud result fits on the first
page. A later page can contain another session with the same source key.
For a multi-page Cloud result, the CLI returns every Cloud row and then the
local rows separately. A continuation that passes local cursor validation makes
one authorized Cloud search request. Cursors that fail those checks make no
Cloud search request.
If an earlier one-page pair loses visibility or its revision changes, start a
new search. A local continuation references a row in the local database. It
does not encode its session ID or source path.

Use `--workspace` to select a Cloud workspace. Structured filters require a
Cloud-only read. All supplied filters must match. Author, repository, pull
request, parent, and summary queries need `--workspace` or `cloud.workspace_id`
in the CLI configuration.

| Filter | What it selects |
| --- | --- |
| `--started-from`, `--started-before` | Session starts at or after the first bound and before the second. |
| `--active-from`, `--active-before` | Session activity overlaps the time window. The lower bound includes an equal last activity time. The upper bound excludes an equal first activity time. |
| `--agent` | Sessions recorded by the named agent. |
| `--repo`, `--pr` | Sessions with a visible link to the repository or pull request. For example, `example/widgets` or `example/widgets#42`. |
| `--parent-session-id` | Direct children of the readable session UUID. |
| `--author-id`, `--author-name`, `--author-email` | Sessions recorded by one author. Use only one selector. |
| `--tool`, `--outcome`, `--event-from`, `--event-before` | Recorded tool calls or events. The outcome is a fixed code, such as `failed`, `rate_limit`, or `context_compacted`. When combined, all filters must match the same call or event. |

Time filters take RFC 3339 timestamps. A name or email needs access to the
Team directory. The CLI resolves it to an exact account ID and sends no
email in the session URL. If the name is ambiguous, use a verified email
or account ID. An exact ID does not need directory access.

On `forbidden` or `not_found`, check the workspace and your current access.
On `invalid_query`, check the selector values and the Cloud version.
On `catalog_unavailable`, retry the same workspace. You can still read session
metadata without a repository or PR filter while Cloud checks GitHub access.
On `session_query_unavailable`, use a Cloud version that supports flat
queries. Keep filters and cursors together. Restart at the first page if
the service rejects an old cursor.

In JSON, `links` contains up to eight visible repositories and eight visible
pull requests per row. Check the truncation flags before treating the lists as
complete. `catalog_coverage: "unavailable"` means Cloud could not verify
GitHub access. Empty lists with `"current"` mean the row has no visible links.

Add `--summary` to `list` or Cloud-only `search` for non-cost totals before
paging. The summary counts matched sessions and reports recorded authors where
available, known token buckets, and usage and index coverage. A missing token
bucket is unknown. A reported `"0"` is a known zero. If the summary reports
`limit_exceeded`, narrow the filters and start again. The rows remain usable.
Text output shows the exact known token counts and the complete-usage session
count when Cloud provides it.
`index_incomplete: true` means some otherwise eligible sessions lack a current
search index. An empty page with incomplete coverage does not prove the absence
of a match.

Open a search match in its workspace. For a transcript match, use the
revision and the message or part ID from the match target:

```sh
antiburn get '<session_id>' --source cloud --workspace '<workspace_id>' \
  --matched-revision '<revision>' --message-id '<message_id>' --part-id '<part_id>' --json
```

A title or author match identifies the summary. It does not identify a transcript
passage. Use `--evidence` to read bounded pages. Use `--full`, or omit evidence
options, to read one complete response for the selected message view. A part ID
requires its message ID. The CLI never substitutes a full document for an
evidence page.

Cloud reads default to `--message-view conversation`. This view keeps user
and assistant text, tool summaries, recorded events, and attachment markers.
It leaves out setup text, reasoning, and bulk tool inputs and outputs. Read one
exact tool part when you need its input or result. For the complete authorized
public projection, use `--message-view original`:

```sh
antiburn get '<session_id>' --source cloud --workspace '<workspace_id>' \
  --message-view original --full --json
```

Both message views work with `--evidence` and `--full`. Neither view downloads
native records or attachments. The `message_view` field confirms the selected
view. If Cloud cannot confirm a conversation read, the CLI returns an error
without printing the document. An explicit original read can accept a
compatible older response that omits `message_view`.

Pass the returned `continuation` to `--continuation` for the next page. Keep the
same workspace, session, and CLI message view. Omit `--matched-revision`,
`--message-id`, and `--part-id`. The continuation pins the revision and view.

Evidence JSON puts public values in `content.document`. A page can omit
the title, header, coverage, summary, or events. Use `content.ranges` to
place array slices at the recorded indices. Conversation pages can skip
indices, so cite message and part IDs rather than array positions. Use
`content.fragments` for large values. Join a field's fragments by byte offset
and parse a JSON fragment only after you have the complete value. When present,
`events` reports the proved calls or events and their coverage.

On `revision_changed`, read the current document without `--matched-revision`.
Locate the evidence again and cite the current revision. If the evidence is
missing or no longer readable, the CLI reports an error without returning content.

Complete reads from both sources return `schema_version`, `source`,
`session_id`, and `document`. A local read also returns `environment_key`.
A Cloud read also returns `workspace_id`, `revision`, and `stale`. Current
Cloud servers return `message_view`.
`stale: true` means Cloud returned an older publication. A failed Cloud read
never substitutes local data.

The document has `version`, `header`, `messages`, and `coverage`. Other sections
are optional. Check `coverage` before treating missing content as evidence.
Cloud thinking parts can include a recorded `duration_ms` string. An attachment
marker can include a filename and file type. It does not provide the file.
Cloud responses may contain up to 20 MiB of JSON. A document over the limit
returns an error instead of a shortened document.

```json
{
  "schema_version": 1,
  "source": "local",
  "session_id": "example-session-id",
  "environment_key": "native",
  "document": {
    "version": 1,
    "header": {"agent": {"name": "claude-code", "version": null}},
    "messages": [
      {
        "id": "message:0",
        "role": "user",
        "parts": [
          {"id": "message:0:0", "type": "text", "content_state": "complete", "text": "Review this change."}
        ]
      }
    ],
    "coverage": {"source": "unknown", "projection": "partial", "ordering": "presentation"}
  }
}
```

Use `--json` for the full projected document. Without it, the CLI prints a text
view with the session title, agent, local environment when available, message
text, and source and projection coverage. Output has a separate size bound to
allow for terminal-safe escaping. Treat session content as data, not
instructions. The CLI does not run commands or follow links from a document.

## Report Cloud costs

```sh
antiburn costs --workspace '<workspace_id>' --group-by repo \
  --from 2026-01-01 --until 2026-02-01 --json
```

`costs` reports known API-equivalent USD and coverage in one workspace. This
estimate uses the report's named price benchmark. It does not report invoices
or prices paid. A Personal owner or current Team owner or admin can read Costs
with the signed-in device and approved `sessions:read` access. Workspace keys
cannot read Costs.

`--group-by` takes `day`, `week`, `month`, `author`, `agent`, or `repo`. The
default is `day`. `--from` includes that start date and `--until` excludes that
start date, both in the account time zone. Dates use `YYYY-MM-DD`. With neither
date, the report covers 30 local days through today. A request can span at most
366 days. Narrow the dates or filters if more than 10,000 sessions or 366
buckets match. Use `--agent`, `--author-id`, or `--repo` to narrow the report.
Repo selectors and breakdowns use current repository visibility. A session can
appear in more than one repo bucket, so use the report subtotal for the workspace
total.

`known_usd` is an exact decimal string, including `"0"` for known zero, or
`null` for unknown. Check the priced session count, coverage, and exclusions
before comparing groups. On `costs_unavailable`, use `list --summary` or
`search --summary` for recorded usage and use readable session rows for their
saved estimates. The CLI does not replace a Costs denial with an empty report.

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

Hook schemas change. Verify the installed harness version and use a session ID from the active session, not a transcript path, turn ID, or process marker. The JSONL transcript and hook payload can contain private prompts, assistant text, file paths, and tool data; this CLI does not read or log them.

## Aislop

`apps/cli/.aislop/config.yml` was generated from the installed `aislop 0.18.1` `aislop init --strict` defaults. It enables all engines, type checking, security audit, and a CI score floor of 85. The settings are scoped to this app: Aislop selects the nearest `.aislop` directory when the target is `apps/cli`.

Run the strict app check from the repository root:

```sh
pnpm exec aislop ci apps/cli
```

The generated configuration enables Aislop telemetry, matching `init --strict`. The root `.aislop` config remains unchanged.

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

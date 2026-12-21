# Cursor session capture

Cursor stores IDE and CLI sessions differently. With the `cloud` feature,
the [capture library](capture.md) reads two layouts:

- [IDE composer](#ide-composer): verify the workspace and global stores
  together, then export the selected SQLite rows.
- [CLI transcript](#cli-transcript): match the transcript to its CLI
  metadata, then export the original JSONL bytes.

These rules cover the layouts below, not every Cursor release. See the
[local source contract](../session-coverage.md) for local analysis.

The host must authorize the exact provider source and bind the candidate to a
stable account and source scope. It must approve a recorded project folder
before capture. A cached local session, provider directory name, encoded path,
message, tool path, or inferred fork cannot grant permission.

## IDE composer

`CursorIdeComposer` binds one composer ID to one authorized
`User/workspaceStorage/<workspace-id>` directory and the paired
`User/globalStorage/state.vscdb`. The host must authorize both stores.

- Bounded discovery returns independent IDs in lexical order. It reads the
  exact `composer.composerData` workspace row and checks bounded global composer
  metadata and the native `composerHeaders` index for a recorded workspace ID.
  It does not read bubble payload.
  An ambiguous composer index marks the page incomplete. Other proved
  composers and the continuation remain available.
- `workspace.json` must record one absolute local `folder` URI. Unix paths
  cannot use escapes. On Windows the capture library accepts drive URIs such
  as `file:///C%3A/Users/avery/work`. Windows rejects network shares and
  escaped path separators. For chunked headers, the global `composerHeaders` table
  must have exactly one row with the root's `composerId` and the directory's
  `workspaceId`. An inline composer can also match through its own
  `workspaceIdentifier` or through the workspace's `allComposers` list. A
  selected or last-focused list alone cannot prove ownership. It also needs a
  matching `workspaceId` in the composer. A conflicting recorded workspace or
  composer ID blocks capture.
- Before consent, SQL returns only bounded composer identity, workspace
  fields, and layout flags. After reservation, the library rechecks folder and composer
  membership before it selects global payload. It exports the exact
  `cursorDiskKV` row with key `composerData:<composer-id>` and the exact
  `bubbleId:<composer-id>:<bubble-id>` rows named in its native headers. The
  headers come from a non-empty `fullConversationHeadersOnly`, or from the
  `_v: 18` `headerLog` layout with an empty inline list. Missing or duplicate
  keys, duplicate header IDs, and other nonempty conversation representations
  are unsupported. There is no fallback to inferred bubble order.
- A single read snapshot binds all selected global rows. The workspace proof
  comes from a different database and file. The library checks it before
  export and again before publication. It does not claim an atomic snapshot
  across those stores.

The supported IDE layouts do not establish an immediate parent composer ID.
`isSubagent` does not identify a parent. The chat field
`subagentInfo.parentAgentId` has no verified mapping to an IDE composer ID.
Capture preserves these fields if present in the selected rows and reports
`relationship.kind` as `unknown`. It does not emit `cursor-ide-subagent-v1`
or use a shared conversation prefix to infer delegation.

### Chunked header snapshots

In Cursor 3.31.15, build `3eb8c1339083`, the local IDE and Desktop writers
publish the composer root and changed header chunks in one SQLite transaction.
Incremental writes check the preceding root `headerLog.generation` and can
reuse unchanged chunks. Chunk keys do not contain a generation. Bubble writes
commit separately. A snapshot can contain a bubble update that committed
before the corresponding header update. The capture represents the stored
snapshot, not an atomic revision of every message or a complete history. The
observed build supports this layout claim, not a release range.

The library reads `headerLog` with a `generation` of 1 through 128 ASCII
letters, digits, underscores, or hyphens. It requires a `chunkSize` of 256,
`chunkCount` from 1 through 256, and `count` from 1 through 16,384.
It reads only the declared `composerConvHeaders:<composer-id>:<six-digit-index>`
keys, starting at `000000`. Each chunk is a JSON array of at most 256 headers.
Chunks can be sparse, including nonfinal chunks. The sum of array lengths must
equal `count`. Every header must have a unique `bubbleId` and numeric `type`
of 1 or 2. Its exact composer-scoped bubble row must record the same ID and
type. Root, chunk, and scoped bubble JSON values used for proof are limited to
1 MiB each. Expanded stream and time limits still apply.

The native composer-index row is checked in the same snapshot as the exported
rows, and its workspace ID is checked again before publication. The paired
`workspace.json` must still prove the approved folder. None of the workspace
or index rows are uploaded.

The row stream uses ID `cursor-ide-rows`, role `native_rows`, and schema
`antiburn-sqlite-native`. It declares `cursorDiskKV` with `key` as its logical
key. The composer row comes first, then declared chunk rows in index order for
chunked sources, then exact bubble rows in header order. The stream contains no
workspace index, workspace file, unreferenced row, or other composer's row.

## CLI transcript

`CursorCliAgentJsonl` binds one exact `projects/<project>/agent-transcripts/`
`<session>/<session>.jsonl` or `<parent>/subagents/<child>.jsonl` file under
the authorized `.cursor` root. The same
root must have exactly one `chats/<workspace>/<session>/meta.json` for that
ID. Its `schemaVersion` must be `1`, `hasConversation` must be true, and its
top-level `cwd` must match an approved folder. In the observed
`2026.11.22-e9042b2` sample, the chat workspace name is the lowercase MD5 of
that exact CWD. On Unix the transcript project name drops the leading slash
and replaces remaining slashes with hyphens. The reader accepts either all
periods preserved or all periods replaced with hyphens. A project name can
match more than one CWD. The exact chat hash and folder approval still apply.
The Windows library recognizes
fixed-drive keys such as `C--Users-avery-work` for `C:\Users\avery\work`.
Both bindings must
match. The library rejects duplicate IDs across project roots, parent
directories and the two layouts.
Storage directory names and transcript contents do not grant permission. GUI
transcript mirrors without same-ID CLI metadata do not qualify.

Discovery lists names under a shared `discovery_entries` limit for project,
session and child entries. Each page checks metadata for up to 16 distinct IDs
in lexical order and reads no transcript bytes. Resume after the last visited ID.
An entry whose supported sidecar reports `hasConversation: false` is not a
session. Skip it without marking the page incomplete.
Ambiguous or oversized sidecars block only their own candidate and mark the
page incomplete. Folder discovery and Save follow continuations within a shared
budget. Save still needs valid evidence for each selected folder group.
Capture pins the transcript before reservation. The candidate binds the
sidecar's project and `updatedAtMs` at admission. Capture checks both fields
after reservation and again before publication. A changed date needs a new
source read. Every record must be a bounded LF-terminated JSON object. The
first record must be a user record with the observed `message.content` array.
Capture verifies framing without rewriting bytes. The transcript stream uses ID
`transcript`, role `native_transcript`, and schema `cursor-cli-jsonl`. It
preserves exact bytes. Capture does not upload the sidecar, `store.db`, encrypted
blobs, database keys, or external files. Legacy `chatSessions` JSON and
unbound transcripts remain unsupported.

### CLI children

Authorize the paired chat directory, including `store.db` and its SQLite
sidecars, before discovery or reopen. A child needs its own `meta.json`,
approved CWD, conversation and valid `updatedAtMs`. The library checks
`agentId` when present. It requires direct `subagentInfo.parentAgentId`
evidence that matches the parent directory and differs from the child ID.
When `store.db` exists, the single `meta` row keyed by `sessionMeta` must
record the child's `agentId` and that parent. The library accepts JSON or
ASCII hex encoded JSON up to 64 KiB. Without the database, the child's
`meta.json` must record the parent. Conflicting records or missing proof
mark the page incomplete. The parent can be absent.

Save the exact child JSONL path and the child ID for `reopen_cursor_cli`.
Keep the `agent-transcripts` root locator for top-level sessions. Reopen
checks for mirrors by probing the exact filename in bounded session
directories. Capture rechecks the relationship and exports only the child's
file. The child keeps `cursor/cli/<child>` and a null `native_agent_id`.
Its V1 `child` relationship uses the scoped `cursor/cli/<parent>` key and
proof `cursor-subagents-v1`. The edge grants no access to either session.

If `store.db` exists beside the proved CLI `meta.json`, the worker can read one
bounded [title observation](capture-metadata.md#desktop-session-title). It
requires one `meta` row with key `sessionMeta` and a matching top-level
`agentId`. Its `value` must be JSON text or ASCII hex that decodes to JSON.
The worker requires a top-level `name`. Explicit `null` proves a clear; a
missing, blank, unreadable, conflicting, or oversized value leaves the title
unavailable. The worker does not read message blobs or upload the database.

## Bounds and fixtures

Composer rows use the [typed SQLite format](sqlite-native.md). Unknown ordinary
columns in those rows retain their exact SQLite types and bytes. Composer proof
values are at most 1 MiB each. Bounds include the configured discovery entry
limit and 16,384 bubble references. CLI sidecar proof is at most 64 KiB.
Each export has a 30-second deadline and must fit the expanded source byte
limit. The library never publishes a truncated capture.

Capture metadata uses agent `cursor` and the exact source format name. Runtime
version remains unknown. Only verified CLI children report a relationship.
No installed version, title, or
prefix match proves a historical producer or lineage.

The [Cursor fixtures](../../fixtures/cloud/cursor) are synthetic. Tests create
temporary stores and files and verify selected bytes, row order, project
rechecks, and exclusion of unrelated inputs. The fixture shapes are not a
release range claim.

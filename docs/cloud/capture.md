# Desktop capture

Desktop packages the original provider records for each session that matches
an [approved folder or repository](desktop-contract.md#destination-and-content-consent).
An approval selects whole sessions. It does not remove messages, tool output,
or private data from those records. For setup, see [Choose folders](onboarding.md#choose-folders).

Each capture includes [metadata](capture-metadata.md) and one or more source
streams. Here, *native* means the provider's original format, bytes, schema,
and recorded identities.

| Source | What the capture preserves |
| --- | --- |
| [Claude Code](#claude-files) | Exact transcript bytes and any eligible companion stream |
| [Codex](codex.md) | Exact rollout file bytes |
| [Pi](pi.md) | Exact session file bytes, including all branches |
| [Cursor CLI](cursor.md#cli-transcript) | Exact transcript bytes |
| [Cursor IDE](cursor.md#ide-composer) | Typed SQLite cells for the composer and its referenced bubbles |
| [OpenCode V2](opencode.md) | Typed SQLite cells for session-owned rows, including eligible stored media |

The [SQLite stream](sqlite-native.md) preserves selected cells without copying
the database. The [stream layout](#stream-order) lists wire names and schemas.

`CaptureManifest.version` and `CaptureMetadata.version` are the integer `1`.
Strings, missing versions, and unsupported numbers are invalid. The synthetic
fixture package has its own identity, separate from this numeric format version.

## Capture and local analysis

[`antiburn-cloud-capture`](../../crates/antiburn-cloud-capture) discovers and
captures sources within configured limits. It saves chunks in a private disk
spool and checks upload status through a host-supplied `Transport`. The crate
has no network client or default features. Its capture API requires `cloud`.
It does not depend on `antiburn-local`.

[`antiburn-local`](../../crates/antiburn-local) owns local session discovery,
parsing, and analysis. Its parsed evidence and metrics support the desktop's local
session views, API-equivalent cost estimates, and Burn Checks. A capture package
contains native source streams and capture metadata, not those local results.
The hosted service parses the uploaded source separately.
Successful capture does not prove local parser or Check support. Local parsing
and Burn Check coverage remain governed by [session coverage](../session-coverage.md)
and [check coverage](../check-coverage.md).

The desktop host selects the service URL and supplies the upload transport.
Local discovery and model settings cannot authorize uploads. Folder approval
does not authorize requests to a model provider.

## Standalone sync worker

[`antiburn-cloud-sync`](../../crates/antiburn-cloud-sync) runs approved deliveries
with SQLite, the capture spool, and Tokio HTTP. It also requires the explicit
`cloud` feature.
The worker can run without Tauri or a local session index. The Desktop folder
editor supplies the current [folder policy](desktop-contract.md#destination-and-content-consent)
and binds each approval to exact provider source scopes in the verified inventory.
Desktop can extend an existing rule to a [new Claude project store](desktop-contract.md#source-access-and-discovery-limits)
after it checks the store and current access. This does not approve a new folder.

### Select sessions and resume discovery

The host submits exact source locators, owned activity in Unix milliseconds,
and verified route evidence. The queue saves first-read times and observations
before it selects deliveries. A page that matches many workspaces can take
several transactions. The queue advances the provider cursor only after all
decisions for the page commit. A restart resumes the saved page when the
policy revision still matches, even if the store is not currently readable.
The worker still needs current source access before sending content.
Each approval sets a fixed cutoff 30 days before the approval time. Verified
activity at or after that cutoff qualifies. The worker can select saved observations
without another store walk. The queue tracks deliveries by owned activity,
destination and any selected metadata change.

Before a source read, the queue saves when the read can start. Desktop
saves the activity proof before it measures an export or checks the folder
route. It keeps the proof when a later check rejects that source read. If
the process stops before saving that proof, unseen activity uses the
earlier time. The queue cannot prove which fingerprint the interrupted read
saw. Later reads keep that bound for previously unseen activity from the same
source. Activity dated after the bound stays unverified and cannot start a new
upload, even after a successful read.

### Verify the source again before export

The worker reopens the source in its original format and checks the exact
identity, version, and activity. Desktop compares the opened store with the
reviewed store. For a folder route, measurement and export must match all
recorded working directories from the routing read. A move to a child folder
requires a new routing read. A previously frozen folder capture without this
proof cannot send new content. Desktop retains its saved bytes and can read
its receipt if it already has a plan. Claude Code, Codex, OpenCode V2, and
Cursor need proved source-owned working-directory (CWD) evidence. Pi can qualify
without an approved CWD if a [repository route](#pinned-pi-routing) still matches
the saved proof and a surviving approval. A write alone cannot qualify.
The worker checks the proof against
the reopened transcript and requires the same file generation before
reservation. Source access alone grants no upload consent.

Codex and Cursor CLI can supply a [title observation](capture-metadata.md#desktop-session-title)
from the exact session's approved companion. A newly observed title or clear
can select another delivery for the same verified activity. It does not change
the activity date or the transcript bytes. The worker checks the selected
title again before export. If the metadata is unavailable, new activity can
still upload without the section. If an upload already reserved a selected
title, a temporary read failure keeps that reservation available for retry.
Pending retries keep their saved bytes.

Normal discovery checks the local checkout reader version for accepted
captures in all six formats. A missing or older version can qualify for a
review when an owned working directory has a directly approved checkout.
Desktop checks the same source generation, membership, approvals, directory
identities and recorded paths. The worker rebuilds the source fingerprint
without Git metadata. It retains any verified title and reads the bounded
source without saving chunks. Only a match with the accepted fingerprint
proves that the checkout was absent. An approval alone cannot prove that
an earlier Git read succeeded.

The local review key combines the original activity and title selection,
the reader version and the accepted fingerprint. The reader version is
independent of the v1 wire format. A review does not change the session ID
or activity date. A temporary Git read failure leaves the review available for retry,
including after restart. The worker needs a verified checkout section before
reservation. It uses the usual upload plan and receipt, so the destination
can reuse confirmed parts. A new observation time alone does not select work.

Windows folder route checks accept ordinary and verbatim spellings of the
same drive path. Drive letters ignore case. Folder names keep their case for
approval, and exclusions block possible case aliases. Desktop rechecks
directory identity and rejects reparse points. A Git marker limits a Windows
folder route without granting approval for the repository. Working directories
inside `.git` do not qualify.

### Schedule exports and uploads

The delivery queue admits up to 64 selections and 1 MiB of encoded data per
transaction. Each free lane takes its newest ready delivery across workspaces.
One export lane creates spool bytes. Two other lanes can send parts for distinct
saved captures. They stream the checked gzip files over HTTP. A slow PUT does
not hold the SQLite write lock or block source export. All lanes share the
existing spool quota. A database owner lock prevents a second worker even if the
spool name is replaced. The worker also checks that the spool path still names
the admitted directory. The host must allow the signed storage origin and path.
When the entry quota is full, the worker does not open sources for new exports.
Transfers and recovery can still run. Releasing an entry wakes the export lane.
A capture that exceeds the available disk space can wait while a smaller capture
uses the space. The worker wakes after committed queue changes or at the next
retry or receipt expiry. It rechecks once a minute if no event arrives.

The worker saves the exact reservation request before dispatch. After a lost
reply it uses the same ID and body. It saves verified integrity acceptance and
byte counts in SQLite before it releases the spool record and chunks. A restart
can finish that commit from the spool receipt without access to the source.
The first poll of a request shares the SQLite writer lock with approval and
pause saves. The worker releases that lock before it waits for the response.
A save can stop new requests. It cannot undo a request that already started.
Pause applies to one account on this device. The worker skips that account's
selected and frozen deliveries while it is paused. It can still reconcile
revoked deliveries and release bytes after saving a verified receipt or confirmed
cancellation. Resume keeps the saved approval dates, capture IDs, and spool bytes.
When no saved approval survives, the worker stops content dispatch and removes
the delivery from the owed counts. It keeps the original reservation and spool
bytes until it can save a verified receipt or confirmed cancellation. An
unresolved delivery that started export blocks replacements for the same
activity and destination. A verified receipt prevents a replacement. Confirmed
cancellation allows the queue to check current approvals again. An
interrupted export with staged bytes uses the same recovery. It can select a
replacement only after confirmed cancellation and a verified new source version.
The HTTP worker records possible manifest dispatch after authorization and
request validation, before the first poll. A process stop between the record
and the first poll leaves dispatch uncertain. If the worker proves it never
polled the request, it preserves the saved proof that the manifest was not sent.
If a manifest may have reached the service, the worker needs the verified plan
ID to reconcile that capture. If revocation happens before the plan reply is
saved, it retains the bytes. The public routes do not provide a read-only plan
lookup without the plan ID.
After revocation, a status conflict can permit cancellation under the exact
saved reservation and plan. A newer unverified attempt cannot supply a receipt.

An HTTP 403 from the capture API saves a wait of at least 60 seconds for new claims
at the same service, account, and destination. It does not block local spool
release after acceptance or cancellation. Other destinations can continue.
Desktop varies local retry delays up to five minutes. A valid `Retry-After`
in seconds or as an HTTP date can extend that wait. Temporary storage PUT
failures delay the affected delivery only. These waits survive a worker restart.

### Verify receipts

Desktop can skip OpenCode and Cursor IDE export measurement when the current activity and
routes match accepted receipts for every destination. An indexed session
also needs a binding to the accepted version for its current local revision.
Desktop checks the receipts again when it routes the observation. A new
destination or a missing binding requires a fresh measurement. A skipped
measurement cannot supply a version for a new upload.

The standalone loopback suite checks a separate integrity receipt for each
of eight cases: Claude Code root, Claude Code child, Codex, Pi, OpenCode V2,
Cursor CLI, Cursor IDE inline composer, and Cursor Desktop chunked composer.
The two Cursor composer cases use separate workspace and global stores with
the same `CursorIdeComposer` format. These synthetic cases do not verify
installed application stores, hosted receipts, or receipts from packaged
Desktop builds. Windows runs standalone capture and sync tests.

```sh
cargo nextest run --manifest-path crates/antiburn-cloud-sync/Cargo.toml --locked --features cloud
```

### Pinned Pi routing

The worker can match a supported Pi V3 journal to an approved repository even
when the old checkout is gone. It requires a linear chain of unique entries
and the exact result for an earlier call in the same call batch. See the
[Pi source contract](pi.md#recorded-routing-evidence) for the pinned tool
shapes. The worker accepts these repository routes:

- Observed origin requires a successful `bash` call for exactly
  `git remote -v`, a call CWD that matches the session header, and complete
  output with one fetch URL for `origin`.
- A repository fetch requires a successful `git fetch <url>` with an explicit
  supported endpoint. The URL identifies the requested repository.
- A GitHub pull request requires the exact command
  `gh pr view https://github.com/OWNER/REPO/pull/NUMBER --json url` and a
  successful result with a single `url` field that exactly matches the URL in
  the command. The repository in that URL must match an approved repository.
  Text links and a pull request number alone do not qualify.

The worker binds the evidence to the exact call entry ID, tool call ID, result
entry ID, and pinned file generation. It compares the saved URL with the
result of a fresh read before export. A fetch target or a pull request URL
does not establish the checkout's origin.

The library can extract a built-in `write` or `edit` target when the bound
result gives its exact success message. A relative target also needs a CWD
recorded with the call batch that matches the session header. This gives a
lexical path but cannot prove which directory the write reached at the time.
The worker withholds write-only uploads until the provider can prove
historical directory identity.

## Source ownership and capture

Discovery accepts one explicitly authorized source: a Claude `projects/<project>`
directory, a Codex rollout file, a Pi session file, an OpenCode database, or a
[supported Cursor source](cursor.md).
It never finds a home directory. Automated tests read only public synthetic
fixtures and files they create in temporary directories. The host owns current source access
policy, selected sources, consent, and scheduling.

The host assigns one stable `source_scope_id` per account and device-local source
root, then calls `Candidate::in_source_scope` before capture. Replacing a directory
access grant must not change that scope. It is not a grant ID or a repository ID.
The library permits unscoped candidates for synthetic fixtures; a host must not
use unscoped keys across accounts or roots.

`Candidate::source_kind()` identifies the source contract. `source_path()` is a
display locator for the transcript or database; many OpenCode sessions share one
path. Use `native_session_id()` and `source_id()` to identify selections, not that
path alone. The host scopes candidates before assigning capture identities.

`discover_claude_page` returns bounded pages in native source-key order, including
independent child transcripts. Each call checks the bounded directory listing and
retains one page plus one candidate. Bind cursors to the same authorized root and
policy. Restart a sweep to find new entries before its cursor.

After current full-content consent and project admission, the host can use
`Candidate::opencode_content_digest(limits, selection)` to check an approved
session for changes. The required `ProjectSelection` contains the host's approved
folder trees. The export rechecks the recorded CWD in its read snapshot before
reading session payload or dependencies. A nonmatching CWD returns `SourceChanged`;
cached metadata cannot authorize the read, and no unrestricted fallback exists.
The host checks current account and content-consent authority immediately before
calling. The method hashes the same bounded native-row stream as capture,
including proved owned dependencies, without saving or uploading bytes. Unrelated
database writes do not change this digest. The check creates no reservation or
capture; it does not replace capture's fresh snapshot or integrity checks.

### Project folder selection

Source access and project permission are separate. A provider storage directory
or database can contain sessions for excluded projects. Granting source access
does not permit upload of every session in that store.

After the host obtains local source access, `Candidate::project_evidence()`
streams recorded project/CWD evidence. This local lookup can read session content
before reservation. It can read the full bounded Claude transcript, not just a
prefix, so it can find CWD changes late in a session. It never spools or uploads
content, reads companions or external files, or grants ongoing upload consent.
Full capture still requires reservation first. The host must separately obtain
and enforce current account-bound full-content upload consent.

Deleted recorded CWDs do not match `ProjectSelection`. Another existing owned
CWD can still admit the session. Missing approved roots, aliases, and permission
failures do not grant permission. The worker's separately proved
[Pi routes](#pinned-pi-routing) do not change this CWD matching rule.

Claude reads through the admitted directory handle and keeps at most one
`PROJECT_RECORD_BYTES` (8 MiB) record and 256 distinct CWD paths of at most
4,096 UTF-8 bytes. It streams up to `Limits.source_bytes` (512 MiB by default)
with a 30-second deadline. `project_evidence_with_limits` uses the host's byte
and schema bounds. An exceeded byte, path-count, or time bound returns `Limit`,
not a complete-looking partial set. It inspects source-owned top-level `cwd`
and discards message fields.
Reads use 64 KiB buffers. Large tool results below the record bound do not hide
other CWDs or prevent admission. A record above 8 MiB still makes the scan
incomplete and blocks folder-selected capture; the library does not clip it.
An owned Claude root needs its exact filename session ID, no child agent ID,
and no true sidechain marker. A child needs its exact parent session ID and
filename agent ID. Replayed records cannot supply the current source's CWD.
OpenCode reads only bounded schema and the exact session's
`session_v2.directory` cell, not messages or other payload tables.
That cell supplies current recorded metadata, not a complete historical CWD list.
Codex and Pi use only the recorded CWD from the bounded first owned header.

`ProjectEvidence::project_paths()` returns sorted distinct proved paths.
Multiple owned CWDs are valid; they do not conflict. Missing or invalid CWDs
grant nothing. For Claude, malformed, oversized, unfinished, or ambiguous
unowned records make `scan_complete()` false. Such a result can help local
discovery, but cannot admit capture.
The encoded Claude directory name, provider storage path, project identifier,
parent or fork links, tool CWD, and touched file paths never supply permission.
The scan does not infer a repository root or perform Git reads.

The desktop host owns metadata caching, source-change checks, and eviction.
Claude's `source_digest()` reports the full streamed transcript SHA-256 as a
local cache value, not permission, freshness proof, or a capture fingerprint.
Codex, Pi, and OpenCode return no whole-source digest because their lookups do not
hash the full source. The library owns no global cache or background metadata service.

`ProjectSelection::new` accepts up to 100 explicitly approved project folders.
`matches` includes the selected path and descendants by path component:
`/work/app` includes `/work/app/src`, but not `/work/app-other`. Paths must be
existing absolute directories. On Windows, the library normalizes ordinary
drive syntax and checks the opened ancestor's file identity before admitting
a case variant. It rejects device paths and reparse points. On Unix, it
rejects lexical aliases and symlinks. Unavailable paths fail closed. A separate
worktree outside the selected tree needs its own folder selection.

`ProjectSelection::admit` returns an independent candidate when any proved owned
CWD matches an approved folder tree. It freezes the approved root policy, not one
exact CWD. `admitted_project_paths()` returns all initially matched CWDs.
The host owns project/worktree grouping and must keep each approved worktree path
in that policy. A group label does not merge captures or grant access to another
path. The single-path getters return the first path only; use the plural getters
for discovery and grouping.
The host binds folder choices to the current account, destination, and explicit
full-content consent. Empty selections permit nothing.

For CWD-based admission, capture rechecks the approved root policy after
reservation. OpenCode checks the same snapshot used for payload export.
Claude checks the full stream
as it captures. Codex and Pi recheck the first header in the pinned file before
spooling its bytes. CWD changes remain valid when any proved owned CWD still matches
the approved trees. If none matches, or the full check is incomplete, capture
cannot publish uploadable bytes. Preserve the source and inspect it locally;
do not weaken folder permission or clip the transcript to retry.
`ProjectSelection` cannot admit a source without a proved owned CWD.

A matched session uploads in full under the existing source contract. Folder
selection does not remove messages, tool results, or file text that names paths
outside that folder. It also retains records from other CWDs in that session.
External files remain outside capture.

`reopen_claude` and `reopen_opencode` re-admit one saved native locator without
enumerating other sessions or reading payload. They do not restore a saved
project permission. The host must authorize source access again, retain its
stable account/source scope, and admit the reopened candidate against current
folder choices before a new capture. All these calls block and need a bounded
blocking worker. Saved upload retries continue from immutable spool bytes.

### Claude files

Discovery reads directory entries and metadata, not native content. It admits:

- Direct `<session-id>.jsonl` transcripts, excluding `audit.jsonl`.
- Independent `<session-id>/subagents/agent-<id>.jsonl` transcripts.
- Only an admitted child's exact same-stem `agent-<id>.meta.json` companion.

Non-UTF-8 filenames cannot name admitted sources. Discovery ignores them but
counts them toward its directory-entry bound. Spool names remain strict UTF-8.

Each root, child, orphan child, or fork has its own capture, reservation, and retry
state. A parent capture does not merge child transcripts or fork replay sources.
A child can remain available when its parent's transcript is absent. Project
files, job state, audit logs, arbitrary JSON files, referenced attachments, and
paths named inside transcripts are outside this source scope.

Discovery keeps admitted directory handles for enumeration, child traversal,
companion checks, and later native file opens. Native opens use `O_NOFOLLOW`.
A renamed ancestor cannot redirect capture to another source. Symlinked sources
are unavailable. Native inputs must be regular files with one hard link.

Default bounds are 4,096 directory entries and 512 candidates. Discovery fails
when it exceeds a bound; it does not return a truncated list as complete.
Candidates retain at most one source-directory handle each and share handles
when possible.

Capture pins file identity, size, modification time, and change time before
reservation. Desktop saves the exact reservation request in a `preparing` entry
before sending it. Capture checks the pinned files before and after streaming.
If the reserve reply is lost, Desktop can replay the saved request without the
source. Reading content still requires current permission and the same source
generation. Staged chunks from an interrupted read cannot start another capture.

Repeating `capture` with an existing identity returns the saved entry. New source
bytes or metadata sections cannot replace that pending capture. Native bytes
retain invalid JSON, original line endings, unknown fields, and an incomplete
final record. Capture does not repair or clip them.

### Codex rollout files

[`reopen_codex`](codex.md) admits an explicitly authorized rollout path with an
expected native session ID. The bounded first `session_meta` header must prove
that ID. Later copied headers retain their bytes but do not supply authority.
The library exports the exact rollout with separate capture metadata. The
Desktop host finds candidate rollouts and checks current source access.

### Pi session files

[`reopen_pi`](pi.md) admits one explicitly authorized Pi JSONL file. The exact
filename suffix and bounded first `session` header must match the expected
native session ID. The library exports the whole file, including recorded
branches and tool results. `Candidate::reopen_pi_child` verifies a separate
worker transcript against an independently discovered parent. The locator
stores the child file and the verified parent IDs in order, starting with the
immediate parent. The host must authorize each file before reopening the chain.
The reader derives filenames from the layout and never opens a path from a
header or tool result.

### Cursor sources

The [Cursor source contract](cursor.md) defines the IDE composer and CLI transcript
ownership rules. Both require current project admission. Capture rechecks the
recorded folder after reservation. The library exports exact CLI transcript
bytes or selected IDE rows, not database copies or normalized local sessions.
Cursor CLI child locators keep the exact file under `subagents/`. Ordinary
CLI locators keep the provider root. Both require independent chat metadata.

### OpenCode SQLite

`discover_opencode` reads bounded schema and session identities, not session
payload. It returns independent root, child, and fork candidates from the
OpenCode V2 `session_v2` source contract. V1 stores do not select a fallback.
Native keys include the provider, database namespace, and session ID before the
host's stable source scope is added. Reservation and replay use the exact SQLite
session ID, including punctuation such as the period in `session.1`.

After reservation succeeds, capture opens a read-only snapshot and exports the
selected session's owned rows and proved native dependencies. Ordinary additive
columns retain their typed values. Known optional tables, native blob data,
structural limits, and unsafe-source rejection are defined in the
[OpenCode source guide](opencode.md). Capture does not copy database or WAL files,
read another session's content through a parent edge, follow external file paths,
or fetch URLs.

The [SQLite native format](sqlite-native.md) preserves table, column, key, order,
and cell information without exporting DDL or indexes. It retains integer values,
real-value bits, text bytes, and blob bytes with bounded fragments. Base64 and
envelope overhead count toward the expanded source bound. The connection closes
before capture returns.

For OpenCode and Cursor composer, `Candidate::capture_version` measures
the admitted export with `Candidate::measure_sqlite_export`. It counts
framed bytes while hashing the selected rows. The worker measures again
when it reopens a saved selection and checks the saved version. The spool
uses the measured size plus `METADATA_BYTES` for the reservation, capped at
the capture limit. After reservation, the export snapshot must pass the
folder checks and match the measured digest. The export and metadata must
fit the reservation. Failure leaves no uploadable manifest. Recovery uses
the original saved request.

Library callers that do not measure an export use the configured source
limit plus `METADATA_BYTES`, also capped at the capture limit. This needs no payload read before
reservation. Both paths also check the compressed disk budget and room for two
queue records.

## Independent stream layout

### Native usage and historical Git records

The [synthetic sources](../../fixtures/cloud/six-routes/README.md) show how
to keep native measurements apart. Counts are tokens in the provider's own
categories. Missing fields do not mean zero. Do not add session totals to
request usage or treat a selected model as proof of the served model.

- OpenCode retains the selected `session_v2` counters, `session_message`
  model and variant, split `session_part` rows and owned `event` records.
  A `session.step.ended.1` record can contain provider-specific response
  data. A `session.usage.recorded.1` record has its own source and counters.
- Codex retains settings, turn context, response IDs, `token_usage_record`
  and legacy `token_count` events. A cumulative counter can cover the same
  response as a request record.
- Claude and Pi keep the original message, model, API, speed, cache and
  response fields when recorded. Pi keeps branch links. Cursor keeps the
  selected composer and referenced bubbles or the original CLI transcript.

Historical branch names, commit IDs and repository references stay with
their original records. For Pi, use the [paired call and result](pi.md#recorded-routing-evidence)
to identify the operation and target. Keep the entry IDs and timestamps.
These records do not describe the [current checkout](capture-metadata.md#desktop-git-checkout).
Desktop does not copy command output into metadata or calculate token estimates
for upload.

### Stream order

Claude captures contain transcript, optional companion, and metadata streams in
that order. Codex, Pi, and Cursor CLI captures contain transcript and metadata
only. OpenCode and Cursor IDE captures contain native rows and metadata only.
These are ordered independent streams, not one concatenated upload body.

| Stream ID | Role | Schema | Bytes |
| --- | --- | --- | --- |
| `transcript` | `native_transcript` | `claude-jsonl` | Exact native JSONL |
| `transcript` | `native_transcript` | `codex-jsonl` | Exact native Codex rollout JSONL |
| `transcript` | `native_transcript` | `pi-jsonl` | Exact native Pi session JSONL |
| `transcript` | `native_transcript` | `cursor-cli-jsonl` | Exact native Cursor CLI JSONL |
| `native-companion` | `native_companion` | `claude-agent-meta-json` | Exact owned companion, when present |
| `native-rows` | `native_rows` | `antiburn-sqlite-native` | Typed OpenCode SQLite cells; numeric format version inside its header |
| `cursor-ide-rows` | `native_rows` | `antiburn-sqlite-native` | Typed Cursor IDE composer, declared header chunks when present, and referenced bubbles |
| `capture-metadata` | `capture_metadata` | `antiburn-capture-metadata-v1` | Compact UTF-8 metadata JSON |

Each stream records its stable ID, role, schema, full expanded byte length,
lowercase SHA-256, and ordered chunks. These schema names define framing, not a
claim that every historical native producer has the same semantic schema.
The generated metadata stream is always present and nonempty.

Chunk boundaries restart for every stream. Each non-final chunk expands to
exactly 8,388,608 bytes (8 MiB). Each final chunk expands to 1 through 8,388,608
bytes. A small companion or metadata sidecar has its own chunk. An empty Claude
file stream has length zero, SHA-256 of the empty byte string, and zero chunks.
It does not create an empty gzip member. An OpenCode stream is nonempty and
includes the SQLite native header and end record.

Each chunk is one independent gzip member: level 6, modification time zero, OS
byte 255, and no filename or comment. The compression name is
`gzip-mtime0-os255-level6`. Each chunk records a zero-based index within its
stream, expanded and compressed lengths, and both digests.
`ChunkKey { stream_id, index }` identifies a chunk. The expanded offset is
`index * 8,388,608` after validating consecutive indices, full non-final chunks,
and the stream's total expanded length. Offsets are stream-local and are not
serialized on chunks.

The lockfile and synthetic wire references pin this implementation's compressor
output. Resume sends saved compressed bytes. An upgrade must not recompress a
pending capture. No stream ID, source path, or payload field is an extraction
path.

The manifest digest is SHA-256 of compact JSON serialization of `CaptureManifest`
in its declared field order. Operation identity appears in this manifest, not in
the stable metadata stream.

## Stable metadata and source fingerprint

`CaptureMetadata` has integer `version: 1`, native identity, provider version
evidence, relationship, history completeness, and optional typed sections.
Claude uses agent `claude-code`, source format `ClaudeJsonl`, and native filename
session and child agent IDs. OpenCode uses agent `opencode`, source format
`OpenCodeSqliteV2`, and its native session ID. OpenCode personas do not set
`native_agent_id`.
Codex uses agent `codex`, source format `CodexJsonl`, and its first owned header's
native session ID. Codex leaves `native_agent_id` null.
Pi uses agent `pi`, source format `PiJsonl`, and its first owned header's native
session ID. Pi leaves `native_agent_id` null.
Cursor uses agent `cursor`, source format `CursorIdeComposer` or
`CursorCliAgentJsonl`, and the proved composer or CLI session ID.
It has no capture ID, account, destination, automatic timestamp, or queue state.
These operation values must not change the source bytes for an unchanged
native source and unchanged meaningful metadata.

`metadata_fingerprint` is SHA-256 of compact, sorted-key metadata JSON after
removing only `unix_millis` from each typed `ObservedAt` observation envelope.
`CaptureMetadata::stable_fingerprint()` computes it. The projection retains
observation kind, source positions, producer versions, evidence, data, and all
unknown fields. A data field named `unix_millis` is not removed. The saved metadata
stream retains the actual observation time and its exact wire digest.

`source_fingerprint` hashes compact JSON with fields in this order:
`version` with integer value `1`, `metadata_fingerprint`, and `streams`. The last
field contains only ordered native stream descriptors, each with `stream_id`, `role`, `schema`,
`expanded_bytes`, and `expanded_sha256` in that order. It excludes operation
identity, compressed representation, and the physical metadata stream descriptor.
Consumers must verify the metadata fingerprint against expanded metadata and
verify every stream's wire digests separately.

A timestamp-only observation change does not mark a source changed. A meaningful
metadata change does, even when native JSONL is unchanged. The manifest digest
still binds the actual metadata stream bytes, including observation timestamps.
Freeze observation boundaries and every saved byte for retries.

Only an integrity-accepted entry exposes
`QueueEntry::accepted_source_fingerprint()`. The host may store this value in its
durable source state. It binds the stable fingerprint to the account,
destination, and device-local source key. `matches_source(manifest)` compares
those bindings while ignoring the new capture ID.

This comparison is not authorization or a cancellation operation. It never
deletes, replaces, or releases a pending capture. An unchanged-source check must
not discard pending or fenced retries. The host must retain immutable request
and consent state, honor current permissions and deletion state, and continue
reconciliation for saved captures. A prior fingerprint does not prove that
remote data remains available.

### Claude historical producer versions

`source_agent_version` comes only from records owned by the captured source.
It never comes from an installed executable or another agent's replayed record.
A root record needs its exact session ID, no child agent ID, and no true
sidechain marker. A child record needs its exact parent session ID and its
filename agent ID. Missing or different ownership fields do not become owned
version evidence.

When records name another owner and none names the filename owner, capture fails
with `InvalidSource`. A companion's fork edge cannot establish a new transcript
identity on its own. The interrupted entry remains private and cannot upload;
explicit cancellation releases its saved bytes. Empty or unknown-shape sources
can retain bytes without claiming an owned runtime version.

The scanner keeps at most 16 distinct version strings, plus their bounded
`owned`, `inherited`, or `unknown` observations. Here `inherited` means that a
record names another logical owner; it does not itself prove a fork edge.
`version_observations` retains these values and their ownership without
attributing inherited or unknown versions to the current producer. Consumers
can derive a distinct version set from these observations.

The source version is non-null only when a complete bounded scan finds owned
records, every owned record has a valid recorded version, and all owned versions
agree. Otherwise it is JSON null. `owned_version_complete` and
`version_scan_complete` expose those separate limits. Each inspected JSONL record
is bounded to 64 KiB. Malformed, oversized, or incomplete records deny a complete
scan but remain intact in the native stream.

In particular, a fork can replay a worker's versioned records and then append an
owned record without a version. Its source version stays null. Version
observations do not establish complete retained history. History completeness
is always `unknown`.

### OpenCode historical producer versions

`source_agent_version` is null. A native session creation or import version does
not prove the runtime that produced its full history. Those cells remain in the
native row stream. `version_observations` is empty, and `version_scan_complete`
and `owned_version_complete` are false because the Claude scanner does not apply.
History completeness remains `unknown`.

### Relationships

`unknown` means that capture has no accepted direct relationship proof. For
Claude, `child` names the root from the subagents layout or the agent that
owns a verified nested launch. Desktop rechecks the family inventory and
file generations before it records a [Claude launch claim](capture-metadata.md#claude-launch-claims).
Competing companions leave the relationship `unknown`. If a non-fork
companion names a `parentAgentId` without a `toolUseId`, keep the parent
unknown. The directory layout alone cannot override that claim. Only a verified
launch with one claimant can establish `unique`. A root `fork` needs
an owned native `forkedFrom.sessionId`. A child `fork` needs its exact companion's
`isFork: true` and unprefixed `parentAgentId`. Self-references and conflicting
owned fork evidence do not prove a fork edge. Similar text, timestamps, or
repository association do not establish lineage. A parent edge does not imply
that the parent was captured.

OpenCode takes `parent_session_id` and `fork_session_id` from the same snapshot as
its native rows. Capture rejects self-references and rows that name both a
parent and a fork. Parent keys stay in the selected database namespace and
host scope. Missing columns and absent edges do not prove a relationship.
A relationship grants no access to the parent.

## Typed optional metadata sections

`sections` is a namespaced map with at most eight entries and 32 KiB of compact
JSON in total. Each section is bounded to 16 KiB and requires:

- A schema identifier and producer name and version.
- An observation: exact native source position, or observation time.
- One through eight evidence items.
- A JSON data value.

Unknown fields round-trip in section, producer, observation, evidence, and data
envelopes. They remain subject to the same size bounds. Reserved-field
collisions are invalid.

`SourcePosition` binds a stream ID and expanded byte offset strictly inside a
native stream. It requires `NativeStream` evidence with the exact stream ID and
full expanded digest. Evidence cannot bind to the generated metadata stream.
`ObservedAt` records positive Unix milliseconds and requires `LocalObservation`
evidence with the method and SHA-256 of compact JSON data. A local observation
does not prove a historical native fact.

The synthetic `antiburn.allowance-contribution` example binds declared
contribution data to a native stream position and digest. It is not a provider
request or a claim about a current allowance. Consumers must respect its schema,
source limits, and producer trust.

The synthetic `antiburn.capture-checkout` example records a checkout/worktree
snapshot at observation time. It explicitly does not identify the session's
historical checkout. The library performs no automatic Git, worktree, or provider
reads. A host that adds such sections must obtain appropriate consent and keep
their evidence and observation boundary frozen for retries.

Metadata can disclose private project associations, identifiers, provider usage,
or repository state. Keep sections minimal, use reviewed schemas, and omit
credentials, signed URLs, and unneeded local paths. Unknown fields are not
permission to collect more data. An accepted envelope proves consistent framing
and digest binding, not the truth of an arbitrary producer claim.

## Frozen negotiation and confirmed uploads

`Transport` handles reservation, negotiation, status, part upload, renewal, and
completion.
The host owns authentication, consent fences, endpoint and redirect policy,
timeouts, bounded HTTP decoding, and scheduling. A destination ID is not a URL.
The host must preserve the verified account, destination, source, capture ID,
and consent binding across refresh and retries.

Reservation and completion are idempotent for the fixed capture ID.
`ReservationRequest` contains the capture identity, expanded byte bound, agent,
source format, native session ID, and Team membership generation or Personal
`null`. The spool saves these fields before calling `reserve_saved`. It does not
save credentials or signed URLs. A retry sends the same body under current
authority. Once capture finishes, no transfer step needs the original file.

`UploadPlan` binds the capture identity, manifest digest, and plan ID. It contains
one ordered `Upload` or `Reuse` decision for every stream chunk, with its exact
compressed digest. The plan separately declares required transfer bytes and
reused bytes. The library verifies these sums and saves the plan before upload.
Resume validates and uses the saved plan without negotiating again. If a response
is lost before the plan is saved, negotiation repeats with the same manifest and
must return the original plan. Current status must bind that exact manifest and
plan before upload or acceptance. Invalid bindings fail closed without changing
saved bytes or progress.
Plan digests register the expected saved bodies. They do not prove that stored
bytes have passed integrity verification.

`ServerStatus` binds the same identity, manifest digest, and plan ID. Its
`uploaded_parts` confirm uploaded chunks only. A reuse decision is not an upload
receipt. Unknown keys, duplicates, reused chunks in uploaded receipts, and wrong
hashes fail closed. Before integrity acceptance, storage expiry can remove
provisional parts from current status. The library keeps the same saved bytes,
manifest, and plan, uploads those missing parts again, then resubmits the exact
finalization request. A restart preserves this recovery state. Integrity
acceptance cannot regress. Confirmation never comes from local bytes sent or a
successful HTTP upload alone.

Each `PartReceipt.compressed_sha256` is the registered expected saved-body digest.
It binds the service's stored-part acknowledgment to the expected chunk in the
manifest and frozen plan. It does not claim that storage returned SHA-256 or
independently verified those bytes. A transfer receipt confirms the stored part
and its request identity, not full capture integrity. Optional storage checksum
metadata can be unavailable without changing this distinction. Never use an ETag
as SHA-256 or describe an unavailable checksum as verified. The library still
requires an exact digest match against the bound request.

Only `integrity_accepted: true` confirms that the service has read and verified
the complete stored capture. Verification covers compressed and expanded chunk
lengths and digests, stream lengths and digests, and manifest and metadata
bindings, including reused chunks. Transfer receipts and storage checksum
metadata do not replace those full-byte checks or permit automatic spool release.

Each negotiated logical chunk can map to one remote object. Its complete saved
gzip body can be the single final multipart part for that object's upload.
Chunk indices are not multipart part numbers. Small compressed chunks do not
need artificial splitting to satisfy non-final multipart size limits.
The host must bind object/upload identifiers to the frozen plan and use
server-confirmed status after a lost response. Library transport tests do not
prove an HTTP adapter or hosted multipart behavior.

## Durable queue and bounded execution

Unix spool directories use mode `0700`; files use `0600`, belong to the effective
user, and have one hard link. The queue rejects shared modes and symlinks.
Operations stay relative to admitted directory handles, including iteration,
creation, record replacement, and deletion. An exclusive lock admits one
executor across processes. The Windows spool requires a fixed local drive and
a protected ACL that grants access to the current user. It rejects reparse
points and files with more than one hard link.

Chunks and queue records are synced before publication. Record updates use
write, file sync, and atomic rename. Unix also syncs the directory. Windows
renames entries relative to the open directory without a directory flush.
Publication and cleanup can roll back after a power loss. Before reserve, the spool
writes `.new-<id>/record.next`, renames the file to `record.json`, then renames
the directory to `<id>`. On restart, it removes an unpublished directory if it
is empty or contains only the complete initial record for that ID under either
name. A conflicting directory for the same ID, an uncertain record, or any
other file keeps the marker and its bytes in place. Fully saved captures become
`queued` and survive restart without reopening sources.

Standalone library defaults are 512 MiB per transcript or expanded native-row stream,
64 KiB per companion and generated metadata stream, 1 GiB expanded capture
size, 512 queue entries, and 2 GiB of spool bytes. A record cannot exceed 512 KiB.
Desktop also applies the [service's advertised whole-capture limit](desktop-contract.md#capture-limits).
Claude, Codex, and Pi capture read
pinned transcripts in 64 KiB blocks. Cursor CLI checks one JSONL record of at
most 8 MiB at a time. During a Windows transcript read, the capture library
blocks data-write access to the open file. It defers the read if a writer
already holds the file. Desktop preserves the transcript bytes without
building a canonical CSV or JSONL copy.

SQLite emits 32 KiB cell fragments in JSONL envelopes of at most 64 KiB.
OpenCode retains up to 100,000 row IDs and checks referenced media against
separate limits of 64 MiB per cell and 256 MiB total. Cursor IDE allows up to
16,384 bubble IDs and limits each JSON value used for ownership proof to 1 MiB.

Gzip writes directly to disk with at most 8 MiB of expanded input per chunk.
On replay, Desktop verifies a saved part in 64 KiB blocks and sends one part
per PUT, at most 9 MiB compressed. Plans and status contain descriptors and
receipts. JSON API requests and responses have a 2 MiB limit.
Control requests use a 15-second HTTP deadline. A PUT has a size-based deadline
limited by the fixed attempt deadline and any explicit signing deadline. The
worker stops a PUT after 15 seconds without body progress. This progress does
not confirm uploaded bytes.

Before writing native chunks, the spool checks its disk budget against the
conservative compressed size and room for two bounded queue records.

`SpoolCapacity` distinguishes a queue or disk admission refusal before publication
and reservation. The host may save a capacity wait and retry the same ID after
fresh consent, source, and project checks. A missing entry with unknown delivery
history does not establish this permission.

`resume_step` negotiates only when no plan is saved, reconciles current status,
hashes at most one selected saved chunk, and sends at most that chunk. It validates
every status response but does not rewrite or sync the queue record when status
and capture state are unchanged. It does not scan every saved part on each turn.
Completion uses a later step after required uploads are confirmed. The host can
round-robin pending captures and keep uncaptured selections in its own durable
state. `resume` is a synchronous draining helper, not a fair scheduler.

One spool permits one executor. The synchronous API runs one step at a time.
The standalone worker uses independent claims on the same spool for separate
captures. The host must also bound its root list, discovery workers, and pending
selections. Per-root discovery limits are not an aggregate limit across roots.
Run capture library calls on bounded blocking workers. Keep them off the UI
thread and async runtime threads. The capture library does not own an executor
or require a Tokio runtime.

Progress separates total compressed bytes, required transfer bytes, reused
bytes, and server-confirmed upload bytes. Before negotiation,
`negotiated: false` means the transfer/reuse split is unknown. These counters do
not establish integrity acceptance. Plan and confirmed status survive restart.

The worker can send two parts during one claim. It saves the first receipt
before sending the second part. Only a receipt for the same unexpired attempt
can replace the next status check. The worker rechecks access, approval,
priority, and shutdown before it continues. It yields to newer ready work
unless the other transfer slot already owns that work. After a restart or an
uncertain response, it checks service status again. A pending finalization releases
the transfer slot and delays the first repeat poll by 250 ms.

Completion intent is durable before submission. A lost completion response may
repeat only the same idempotent request. Once submission succeeds, later library
steps poll its status rather than resubmitting it. After validated status still
reports pending integrity, the host can call `Spool::replay_finalization` with
bounded backoff. This uses the saved capture identity, reservation, manifest,
and plan. A `202` confirms submission only.
The worker checks status before replay, then backs off when status does not
change. After eight sends for a renewal or finalization on one attempt, the
worker allows at most one send of that request every five minutes. Restart
does not reset this limit.
HTTP 202, logout, auth loss, executor stop, or process exit never release bytes.
Only status with exact bindings, all required upload receipts, and
`integrity_accepted: true` proves acceptance. The spool saves the verified status
and accepted state together. It keeps every remaining chunk, including reused
chunks, until the host commits the accepted fingerprint, transfer progress, and
terminal request state. Then `acknowledge_accepted` removes the chunks and receipt.
Restart preserves both. Opening also promotes an older pending record with a
valid accepted status. An older build may already have removed accepted chunks.
`cancel` rejects an accepted entry with `AlreadyAccepted`; acknowledgment rejects
a pending entry with `NotAccepted`. Explicit cancellation or an existing proved
source exclusion can release an unaccepted capture. None of these operations
deletes a provider file.

The host generates globally unique capture IDs, never reuses terminal IDs, and
keeps terminal request and accepted-source state durably. The spool is not an
unbounded ID registry. Local cancellation does not delete remote content.

Transport errors use closed values. Filesystem errors expose only their error
kind. Content, credentials, paths, signed URLs, and raw service errors must not
enter logs, analytics, or renderer status.

### Desktop HTTP routes

Desktop uses these routes on the configured resource origin:

| Route | Purpose |
| --- | --- |
| `GET /v1/captures/capabilities` | Read the supported source formats and capture limits. |
| `POST /v1/captures/lookup` | Check the current acceptance of approved sources when capabilities include `lookup_version: 1`. |
| `POST /v1/captures` | Reserve a capture before reading its full source. |
| `POST /v1/captures/{capture_id}/manifest` | Register the manifest and get the upload plan. |
| `GET /v1/captures/{capture_id}` | Read status for the saved `plan_id` and `manifest_sha256` query values. |
| `POST /v1/captures/{capture_id}/part-urls` | Get the signed upload request for one part. |
| `POST /v1/captures/{capture_id}/finalize` | Request verification of the stored capture. |
| `POST /v1/captures/{capture_id}/renew-lease` | Renew the same capture lease. |
| `POST /v1/captures/{capture_id}/cancel` | Cancel an unaccepted capture under its exact saved reservation. |

### Check acceptance after reinstall

Use a device bearer with capture permission. Send a JSON object with
`version: 1`, `account_id`, `destination_id`, `membership_generation` and
`items`. Send the current Team generation or explicit `null` for Personal.
Send 1 to 500 distinct sources for one destination, up to 2 MiB. Each item
has `source_id`, `agent`, `source_format`, `native_session_id`, `activity_sha256`
and optionally `source_fingerprint`. Use 64 lowercase hexadecimal digits for
each hash. Never send paths, credentials or session text as lookup evidence.

The response repeats the version, account, destination and membership. Each
item repeats its `source_id` in request order and gives one `status`:

| Status | Client action |
| --- | --- |
| `accepted` | Check the returned `capture_id`, `source_fingerprint` and echoed `activity_sha256`. If the request included a fingerprint, it must match. Save acceptance for this source and destination only. |
| `unknown` | When possible, compute the complete source fingerprint with the selected metadata and check again. |
| `changed` or `missing` | Use normal capture selection. |
| `ambiguous` | A native session ID alone cannot prove store continuity. Keep the stores separate. Do not infer acceptance. |

Desktop can send `Antiburn-Capture-Activity-SHA256` on an authorized
reservation when capabilities include `lookup_version: 1`. A replay to
reconcile a revoked reservation omits the header. The service keeps the
original hint even when a replay omits it. Version 1 hashes a compact
JSON array with SHA-256. In order,
the values are `"lookup-v1"`, the activity ID, Unix milliseconds, title
fingerprint or `null`, source format, native session ID, native agent ID or
`null`, and checkout reader version. A retry cannot change the first
reservation's hint. A hint alone never proves acceptance. A supplied source
fingerprint must match even when the activity matches.

If capabilities omit lookup or the service rejects the batch with HTTP 400,
use normal capture selection without restoring any acceptance from that batch.
Other batches can still use lookup after a 400. Respect
`Retry-After` on temporary failures. Never treat a failed request as proof of
a missing capture.

### Capture response headers

Successful reserve, manifest, part-URL, status, renewal, and finalize responses
can include `Antiburn-Upload-Attempt` and `Antiburn-Upload-Expires-At`. The
first header contains a UUID. The second contains the attempt's fixed deadline
in RFC 3339 UTC. Both must occur exactly once or both must be absent. Desktop
can use status without these headers until it saves an attempt ID. After that,
Desktop retries a status reply that lacks matching headers. It keeps its saved
receipts and bytes. A part URL reply can omit both headers even when Desktop
has saved an attempt. Desktop uses the saved deadline and still checks the
signed URL and any explicit expiry. When a part URL reply includes the
headers, they must match the saved attempt. Additional response JSON fields
do not change these rules.

The service sets a 24-hour deadline for each attempt. The worker uses the service
deadline and does not extend it on activity. `Spool::open` checks expired
attempts. Expiry clears provisional receipts and sets `attempt_retired`.
The record and chunks still count toward local spool capacity. The
reservation, manifest, plan, and finalization intent remain.
If a status reply arrives after expiry, only matching integrity acceptance can
restore credit for that attempt. On reconnect, Desktop checks status. If a
matching status is pending after expiry and the finalize reply was lost,
Desktop can replay the exact request. If Desktop already received a `202`,
it keeps polling a pending retired attempt. A pending status alone does not
authorize renewal. If finalization may have reached the service and status conflicts,
Desktop replays the exact finalize request before renewal. A replacement attempt
starts without the old receipts under the same capture and plan. If the renewal
reply was lost, Desktop confirms the new ID by reading the frozen plan under the saved
reservation. It then saves the attempt and asks for fresh status. When renewal
supplies the first ID for an older capture, Desktop clears unbound receipts
before asking for status. If the service refused finalization, Desktop can submit it
again after that check. Only a validated status restores credit.

Finalization returns HTTP 202 with `operation_id` and `status_url`. Desktop
requires `status_url` to match
`/v1/captures/{capture_id}?plan_id={plan_id}&manifest_sha256={manifest_sha256}`
for the saved capture and plan. Desktop builds the polling request from its
saved values on the configured origin. It does not follow a URL from the response.

Cancellation sends the saved `reservation_id`, `manifest_sha256`, and
`plan_id`. When there is no registered plan and the worker can prove the
manifest request did not start, the last two fields are `null`.
Only HTTP 204 confirms cancellation. The same request can repeat after a
lost reply. A mismatch or an already accepted capture does not authorize
release of the local entry.

### Caller and transport ownership

The desktop host owns source grants, current consent, credentials, durable request
selection, and accepted-source state. The spool owns its records and saved bytes.
Returned entries are snapshots, not a storage API. Renderer code must not choose
upload locations, hold credentials, or run synchronous capture and upload calls.

`Transport` keeps service I/O outside the capture library. Implementors must
preserve exact request bindings, validate upload locations and redirects, bound
response sizes and timeouts, and map failures to closed errors. Upload must send
the exact supplied gzip body. A short body is an error, not a reason to repair or
recompress it. A failed request can still have succeeded remotely; reconcile
under the same saved identity, manifest, and plan.

The [`Transport` API](../../crates/antiburn-cloud-capture/src/contract.rs) states
the ordering, idempotency, and receipt rules for each method. Those rules do not
select an HTTP API or enable a service endpoint.

### Failure and operator recovery

`UnsupportedSource` means that the native database schema or ownership rules are
unsupported or unsafe. Capture fails if it cannot export source covered by
the provider's selection rules. It does not switch formats or expose raw SQL
errors. The [OpenCode selection rules](opencode.md#structural-v2-support)
exclude unrecognized tables, even when they link to a selected session.
This is separate from a saved wire format that the current build cannot read.

The spool leaves records with a different wire format in place and excludes them
from `entries`. Direct access returns `UnsupportedFormat`. The spool does not
rewrite their records, recompress their chunks, or release their bytes. This
includes the string-version format.
Before switching to a worker that cannot read the saved wire format, drain or
explicitly cancel pending captures under the original build. Acknowledge
accepted receipts after saving host state. If that build is unavailable,
preserve a private copy for operator recovery. Do not edit version fields or
assign a new ID to make an old retry appear compatible.

#### Downgrading across session title support

A title-aware Desktop worker saves the selected title digest with the provider
activity key. A worker that predates title support compares that whole key with
the provider's activity key. It can mark a selected capture stale even when the
transcript has not changed. If reservation already started, the same mismatch
can send the capture to recovery, which can cancel the reserved upload.

For a frozen capture, the older worker can reuse the saved manifest and exact
compressed bytes under current consent, even if the transcript and title
companion are gone. The older worker can also revisit saved observations without
their title evidence and select another delivery for the same activity.
Pausing uploads still allows policy reevaluation.

To keep sync active during a rollback, use a build that supports
title-selected deliveries. To run a build that predates title support, close
Desktop and use that build with the `cloud` feature disabled. Keep the sync database and
spool together, and preserve the sources for pending exports. To resume, close
the older build and reopen the original profile with a title-aware build.

#### Recovering a saved capture

Inspect saved entries after a capture failure. Errors before queue publication
may leave no entry. A published `preparing` entry normally requires explicit
cancellation, then a new ID to capture a later source generation. Do not replace a
queued capture when the source or metadata changes.

For library retry, `Spool::is_empty_preparation` requires only `record.json` and
no saved manifest, plan, status, or completion. Staged chunks prevent this
recovery. A published preparation with `record.next` stays isolated, even at
expiry. The spool keeps both records. It also rejects duplicate fields in a
saved reservation. The caller saves its recovery decision before it acts.
For a reserved entry it must save service confirmation before
`Spool::cancel_empty_preparation` can release the local entry.

For an empty preparation with the exact request and an unknown reserve reply,
`Spool::replay_reservation` sends the saved body and records the reservation ID.
It does not read the source or authorize capture of a later generation.
`Spool::retry_reservation` can finish the empty preparation after the host
rechecks the account, destination, service, source access, project policy, and
source observation. A restart can leave an empty preparation with both the exact
request and a confirmed reservation ID. In that case the reply must match the
saved ID.
Absence from one discovery page does not prove that the source disappeared.

Older records can lack the request. For those entries, only a proved capacity
refusal with no reservation permits automatic retry. The host clears that proof
durably before retrying. A generic HTTP 429 does not prove refusal. A missing
record, staged chunk, or temporary record cannot authorize same-ID source reads.

The spool keeps damaged records and unrecognized directories in place. Valid
captures can still resume. Retained files count toward capacity. If the spool
cannot measure them safely, it refuses new captures until the operator restores
access. `entries` rechecks a repaired record's layout and retires its attempt
if the deadline has passed. Use `Spool::is_absent` to confirm a local deletion.
Omission from `entries` does not prove absence. A root, lock, or global
inventory failure can still block the spool.
To recover a damaged entry:

1. Stop all executors before inspecting or moving files. If the whole inventory
   exceeds the entry bound, restore the prior queue limit before reopening it.
2. Preserve a private copy of the spool, its ownership and modes, and the host's
   request and terminal state. Do not attach native bytes or raw records to logs,
   analytics, issues, or support reports.
3. Have an operator inspect the affected entry locally. Correct an access or
   permission problem only against the trusted spool setup. Do not weaken the
   symlink, ownership, hard-link, mode, or digest checks.
4. If repair needs more work, an operator may move the whole affected capture
   directory to a separate private quarantine while execution is stopped. Keep
   every saved byte and its identity. Quarantine does not cancel the request or
   authorize recapture. Retain its host selection and consent state, and restore
   the entry under the same ID before resuming it.

The library does not repair corrupt records or reconstruct missing saved chunks
from a newer source. An explicit user cancellation remains the decision to
release an unaccepted capture. An accepted receipt still needs the host's durable
terminal state and acknowledgment.

## Synthetic fixtures and checks

The [six-format fixtures](../../fixtures/cloud/six-routes/README.md) exercise
folder-selected capture through the spool and the standalone worker. Rebuild
the native sources in a temporary directory. The Cursor CLI fixture covers a
prompt, a reply, and an idle record. It does not establish a producer version
or how that CLI records tools.

[`fixtures/cloud/capture-v1`](../../fixtures/cloud/capture-v1) is the public
`claude-native-capture-fixtures-v1` package. Its manifest pins each native input,
typed section example, and independent reference stream part by length and
SHA-256. These synthetic shapes do not certify every historical Claude release.

[`fixtures/cloud/opencode`](../../fixtures/cloud/opencode) contains synthetic
earlier/current SQL inputs and real saved `ses_main` wire references. Tests
rebuild the current source in separate temporary roots and compare its manifest
and exact gzip parts with the checked-in output. The package manifest pins each
input and reference file by byte length and SHA-256.

The [Codex rollout fixtures](../../crates/antiburn-cloud-capture/tests/fixtures/codex)
exercise exact capture and distinguish owned headers from copied headers.
The [Pi fixture](../../crates/antiburn-cloud-capture/tests/fixtures/pi) exercises
exact capture of branches and tool results without assigning separate workers.

```sh
cargo fmt --manifest-path crates/antiburn-cloud-capture/Cargo.toml --check
cargo check --manifest-path crates/antiburn-cloud-capture/Cargo.toml --lib --locked
cargo clippy --manifest-path crates/antiburn-cloud-capture/Cargo.toml --all-targets --features cloud --locked -- -D warnings
cargo nextest run --manifest-path crates/antiburn-cloud-capture/Cargo.toml --features cloud --locked
```

CI selects this workspace for capture source and synthetic package changes. It
checks the default library separately and enables `cloud` for Clippy and Nextest.
The non-UTF-8 filesystem cases run on Linux, which permits those filenames.
On Windows, test Desktop access and receipts separately from the library and
standalone worker.

The explicit reference writer reads only these two synthetic packages:

```sh
cargo run --manifest-path crates/antiburn-cloud-capture/Cargo.toml --features cloud --locked --example write_fixture
```

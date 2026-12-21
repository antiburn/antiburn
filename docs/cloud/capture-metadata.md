# Capture metadata

Every [capture](capture.md) has one `capture-metadata` stream. It identifies
the provider and session and can record observations such as a [Git
checkout](#desktop-git-checkout) or [session title](#desktop-session-title).
For example, Desktop can record a Codex title without editing the rollout.

Claude, Codex, Pi, OpenCode, and Cursor use the same `CaptureMetadata`
structure in compact UTF-8 JSON. Native file bytes and typed SQLite cells
stay in separate streams.

The [JSON Schema](capture-metadata.schema.json) uses Draft 2020-12 and integer
`version: 1`. It describes the full metadata object, not the capture manifest or
the SQLite framing header. These contracts have separate roles even when their
numeric versions are equal.

## Common fields

This is a synthetic OpenCode-shaped metadata object with no optional sections:

```json
{
  "version": 1,
  "agent": "opencode",
  "source_format": "OpenCodeSqliteV2",
  "native_session_id": "synthetic-session",
  "native_agent_id": null,
  "source_agent_version": null,
  "version_observations": [],
  "version_scan_complete": false,
  "owned_version_complete": false,
  "relationship": {"kind": "unknown"},
  "history_completeness": "unknown",
  "sections": {}
}
```

Claude uses `agent: "claude-code"` and `source_format: "ClaudeJsonl"`. Its
session ID and optional child agent ID come from the admitted source identity.
Codex uses `agent: "codex"` and `source_format: "CodexJsonl"`. Its first owned
rollout header supplies the session ID, and `native_agent_id` is null.
Pi uses `agent: "pi"` and `source_format: "PiJsonl"`. Its first owned session
header supplies the session ID, and `native_agent_id` is null.
OpenCode uses its native session ID; a persona is not `native_agent_id`.
Cursor uses `agent: "cursor"` and `source_format: "CursorIdeComposer"` or
`"CursorCliAgentJsonl"`. The native composer or CLI session supplies the session ID.
Cursor leaves `native_agent_id` null.
Capture IDs, account IDs, destination IDs, queue state, and automatic capture
timestamps do not belong in this object.

`source_agent_version` describes a historical native runtime only when owned
native records prove it. It is not the installed runtime or a section producer's
version. Claude retains bounded `version_observations` with `owned`, `inherited`,
or `unknown` ownership. Its two completeness flags describe scan limits, not
complete retained history. OpenCode leaves the source version null, the
observations empty, and both flags false. A native creation or import version
does not prove which runtime produced the session's whole history.
Codex can retain one owned `cli_version` observation from the first header.
It leaves the source version null and both flags false. See the
[Codex source contract](codex.md) for ownership and relationship rules.
Pi leaves the source version null, the observations empty, and both flags false.
Its header version identifies the format, not a runtime. See
[Pi session capture](pi.md) for the file and header rules.
Cursor leaves the source version null, the observations empty, and both flags
false. See the [Cursor source contract](cursor.md) for ownership rules.

`relationship` is `unknown`, or a directly proved `child` or `fork` with
`parent_source_id` and `proof`. An edge grants no access and does not mean that
the parent was captured. `history_completeness` remains `unknown`.

The parent key uses the child's source scope. A verified [Pi child](pi.md)
uses `pi-subagents-v1` with a `pi.subagent` section bound to the child
transcript. Its `session_file_sha256` matches the exact UTF-8 `sessionFile`
in the parent's result. A [Cursor CLI child](cursor.md) uses
`cursor-subagents-v1` with a `cursor/cli/<parent-id>` key in that scope.
Both use their own `native_session_id` and leave `native_agent_id` null.

For nested Claude sessions, `claude-subagents-tool-use-v1` requires a unique
launch in the parent agent's transcript. The scoped parent key ends in
`<root>/subagents/agent-<parent>`. Capture keeps the native companion with
`toolUseId`. When two sibling companions claim the same launch, both
relationships are unknown. Cursor IDE
composer records lack verified parent evidence, so capture does not emit
`cursor-ide-subagent-v1`.

The core object has declared fields. Extend metadata through namespaced
`sections`, rather than adding unrelated fields to each core type. The schema
rejects extra core fields; Rust does not promise to retain them.

## Claude launch claims

Desktop writes `sections["claude.launch_conflict"]` with schema
`claude-launch-conflict-v1` and producer `antiburn-cloud-capture` at its package
version. The `source_position` observation has `stream_id: "native-companion"`
and `expanded_offset: 0`. The only evidence item has kind `native_stream`,
the same stream ID and the full `expanded_sha256` of this child's companion.
The section contains no sibling names, paths, digests or content.

`data` has two fields. `tool_use_id_sha256` is the lowercase SHA-256 hex
digest of the valid `toolUseId` string in UTF-8. `state` has two values:

- `conflict`: Another non-fork child companion claims the same call ID.
  The relationship is `unknown`, even if the launch transcript is missing.
- `unique`: A fresh scan proves one claimant and one matching `Agent` or
  `Task` launch in the root or a parent agent. The relationship is `child`.

When a companion includes `agentId` or `sessionId`, each must match the
agent filename or session directory exactly. Explicit null IDs are invalid.
A mismatched child has an unknown relationship. A mismatched sibling blocks
uniqueness and cannot prove a conflict.

An absent section proves neither state. Layout alone, an unresolved launch,
and a fork cannot establish `unique`. Desktop includes the observed state
and call ID hash in receipt selection. A sibling change can require a new
capture even when the selected child's own files have not changed.
When a claim returns to a previous state, Desktop selects a new delivery.
An earlier receipt cannot confirm that the latest dispute has cleared.
Readers that understand this section keep a dispute until they receive
fresh `unique` evidence. Older readers can retain the section as opaque
metadata and cannot enforce this rule.

## Section envelope

Each section has the same required envelope:

| Field | Rule |
| --- | --- |
| Map key | Namespaced ASCII identifier such as `example.session-billing`, at most 128 bytes. |
| `schema` | Producer-defined data contract identifier with nonempty dot-separated ASCII parts. It is not a URL to fetch. |
| `producer` | Required `name` and `version`. These identify the section producer, not the native runtime. |
| `observation` | `source_position` with a stream ID and expanded offset, or `observed_at` with positive Unix milliseconds. |
| `evidence` | One through eight typed `native_stream` or `local_observation` items. |
| `data` | A JSON object, array, scalar, or null, subject to the decoder rule below. |

Identifiers use ASCII letters, digits, `_`, and `-`; dotted identifiers also use
`.` between nonempty parts. Each identifier is at most 128 bytes. A section key
needs at least two parts. Producer names and observation methods do not use dots.

Unknown fields round-trip in the section, producer, observation, and evidence
envelopes. Unknown fields inside `data` also remain intact. The same size bounds
apply to all of them. Extension maps must not collide with declared fields,
including an enum's `kind`. This rule also applies to values constructed
directly in Rust. Extra fields are not a way to replace required fields or bypass
their types.

The Rust decoder rejects the `serde_json` private `RawValue` key in section
data or extensions. The JSON Schema does not check this restriction.

A `source_position` offset is a zero-based byte position strictly inside a native
stream. It requires `native_stream` evidence for that exact stream and its full
expanded SHA-256. This works with a JSONL transcript, a native companion, or the
[SQLite native stream](sqlite-native.md). The offset addresses exported stream
bytes, not a database page or a position inside decoded cell data. Generated
metadata cannot serve as native evidence.

An `observed_at` time requires `local_observation` evidence. Its `data_sha256`
binds the crate's compact JSON encoding of `data`, not pretty-printed JSON or the
whole envelope. Times range from 1 through 253,402,300,799,999 Unix milliseconds.
A digest proves a byte binding, not the truth of a claim.

## Desktop Git checkout

Desktop can add the optional `antiburn.git-checkout` section just before a new
capture. It checks admitted, source-owned working directories in path order.
Directories in the same checkout share one lookup. A linked worktree has its
own root. Version 1 carries the first verified snapshot. If a directory has
no eligible checkout, Desktop tries the next root. Folder approval alone
cannot associate a repository with a session. The checkout
root must have a live folder approval for this delivery. A repository-origin
approval can still qualify an inherited worktree for upload, but it does not
qualify that worktree for this section.

Desktop does not open Git metadata at an unapproved checkout. For an approved
linked worktree, it checks the registration and backlink before reading shared
config and refs. Local path exclusions apply to the working directory, its Git
marker, and each metadata path, including paths in the common Git directory.

Desktop reads only regular Git metadata files with one hard link. It does not
follow symlinks or open Git's object store. It reads detached `HEAD` or the exact
loose or packed branch ref, then checks the ref and checkout again before saving.
Other ref layouts and failed checks leave the section unavailable.

This observation describes the local checkout at capture time. It does not
prove which commit, branch, or worktree the session used earlier. The recorded
working directory stays in the native source. The capture library does not
collect Git state on its own.

| Data field | Rule |
| --- | --- |
| `commit` | Required. The commit ID recorded by `HEAD` or its branch ref, as 40 or 64 lowercase hex digits. |
| `kind` | Required. `checkout` for a regular checkout or `worktree` for a linked Git worktree. |
| `branch` | Optional. The checked-out branch name, up to 255 UTF-8 bytes. Absent for detached HEAD. |
| `repository` | Optional. The `owner` and `name` from a supported `github.com` address in the local `origin` configuration. Desktop does not verify the repository on GitHub. |

Desktop accepts direct HTTPS, SSH (`ssh://git@`), and SCP-style (`git@`) GitHub
clone addresses. It omits unsupported or ambiguous addresses. The section
contains no raw remote URL, URL credentials, or local paths.

```json
{
  "schema": "antiburn.git-checkout.v1",
  "producer": {"name": "antiburn-desktop", "version": "0.11.1"},
  "observation": {"kind": "observed_at", "unix_millis": 1794873600000},
  "evidence": [{
    "kind": "local_observation",
    "method": "git-checkout",
    "data_sha256": "bde8ad553bd8db9886acecf30f95539a84d54e9e2f56ec15b93bfa38947e2fd8"
  }],
  "data": {
    "branch": "example",
    "commit": "0123456789abcdef0123456789abcdef01234567",
    "kind": "checkout",
    "repository": {"name": "example-repo", "owner": "example-owner"}
  }
}
```

## Desktop session title

Desktop can include `antiburn.session-title.v1` for a title stored outside
the retained Codex or Cursor CLI transcript. Use `antiburn.session-title.v1`
as both the section key and `schema`. Use `observed_at` and one
`local_observation` with method `session-title`. The producer is
`antiburn-desktop`.

The UTF-8 JSON `data` object has two required fields:

| Field | Rule |
| --- | --- |
| `native_session_id` | Exact native session ID from the admitted source. It must equal `CaptureMetadata.native_session_id`. |
| `title` | A nonempty string of at most 1024 UTF-8 bytes, or `null` for a clear proved by the title source. |

The compact JSON for the entire section value, including its envelope, must
fit in 4096 bytes. Omit the section if the title source is missing, unreadable,
unsupported, ambiguous, or outside the approved source root. An omitted
section does not clear a title from a prior accepted capture of the same
source. Use `null` only when the exact source record proves the clear.

Read only a provider title bound to the approved source and exact native
session. Do not use a local display label, prompt excerpt, related session's
title, or a title lookup from another store. Do not upload the title store or
its other fields. The observation time describes the read, not when the
provider recorded the title. Pending retries keep the saved section bytes.

The synthetic [recorded title][title-recorded] and [clear][title-cleared]
fixtures contain complete section values. A capture with an unavailable title
omits the map entry.

[title-recorded]: ../../fixtures/cloud/session-title/recorded.json
[title-cleared]: ../../fixtures/cloud/session-title/cleared.json

## Session billing evidence example

Billing context belongs to the selected session and its proved observation
boundary. It is not a generic payment-service integration or a current account
snapshot. The plan in effect when a session was created is unknown unless the
source proves it. A later account plan must not fill that gap.

The following synthetic section illustrates the plan at creation, metered cost,
and this session's contribution to a subscription allowance. It is not a universal
billing contract or a claim that Claude or OpenCode currently exposes these fields.
Its native evidence refers only to this invented JSONL record, including its
final LF byte:

```json
{"synthetic":true,"session_id":"synthetic-session","plan_at_creation":"example-plan","metered_cost_usd":"0.012","allowance_tokens":120,"period":"2026-11"}
```

```json
{
  "schema": "example.session-billing.v1",
  "producer": {"name": "synthetic-host", "version": "1.0.0"},
  "observation": {
    "kind": "source_position",
    "stream_id": "transcript",
    "expanded_offset": 0
  },
  "evidence": [{
    "kind": "native_stream",
    "stream_id": "transcript",
    "expanded_sha256": "6a173527812d91d80270128eb0bca9f8447fbc1ae3ade669ea9f64f7c84deb42"
  }],
  "data": {
    "synthetic": true,
    "session_id": "synthetic-session",
    "plan_at_creation": {"status": "source_proven", "id": "example-plan"},
    "metered_cost": {"amount": "0.012", "currency": "USD"},
    "subscription_allowance_contribution": {
      "quantity": "120", "unit": "tokens", "period": "2026-11"
    },
    "provenance": {"kind": "synthetic_native_record", "expanded_offset": 0}
  }
}
```

Place it under a key such as `example.session-billing`. For an unproved plan,
use an explicit unknown value under the producer's data contract or omit that
claim. Amount, currency, unit, period, and provenance fields can evolve inside
`data` without losing unknown values. Prefer decimal strings for exact amounts,
including money, under the producer's namespaced data contract. State their
currency or unit there. This envelope does not define money calculations.

A session contribution must not become an account aggregate or a calculated
paid balance. A projection must not include private child sessions, or totals
derived from them, when the viewer lacks access. Source relationships do not
grant that access. Missing session-specific evidence stays unknown or absent,
not zero.

## Bounds and validation

| Compact JSON value | Maximum |
| --- | --- |
| One section, including extensions | 16 KiB |
| Entire `sections` map | Eight sections and 32 KiB |
| Full generated metadata stream | 64 KiB |
| One section's evidence | Eight items, at least one required |

Rust enforces serialized UTF-8 byte bounds, including JSON syntax and escaping.
JSON Schema string length limits count characters, not UTF-8 bytes. ASCII
identifier limits agree, but a general `maxLength` cannot enforce these payload
budgets. Arrays, nested data, null values, and unknown fields all consume the
same byte budget.

The schema checks required fields, types, supported numeric version, identifier
shapes, evidence kinds, and counts. Rust validation still checks reserved-field
collisions, compact JSON size, local data digests, matching native stream IDs and
digests, unique native descriptors, and offsets strictly inside those streams.
Callers must verify descriptors against actual bytes and assess producer claims
against source evidence. Neither check proves privacy, current permissions,
historical truth, or provider billing semantics.

Flexible JSON does not authorize reading billing accounts, extra files, or URLs.
The host owns consent, source scope, reviewed data contracts, and minimal
collection. Omit credentials, signed URLs, and unneeded paths. The envelope does
not grant access to title companions, billing accounts, or Git repositories.

## Fingerprints and retries

`CaptureMetadata::stable_fingerprint()` hashes compact, sorted-key metadata after
removing only `unix_millis` from typed `observed_at` envelopes. Observation kind,
source position, producer version, evidence, unknown fields, and all `data`
remain. A `data` field named `unix_millis` is not removed.

The Rust producer sorts decoded object keys at every depth by their UTF-8 bytes.
For example, U+E000 sorts before U+1F600. JavaScript's default string sort uses
UTF-16 code units and reverses that pair.

Consumers that verify digests need lossless JSON numbers. Preserve the numeric
text in the produced sidecar: `18446744073709551615`, `1.0`, and `-0.0` must not
become a rounded integer, `1`, or `0`. A plain `JSON.parse` and `JSON.stringify`
round-trip through JavaScript `Number` cannot preserve these forms. Use lossless
number handling and compare decoded keys by UTF-8 bytes when rebuilding the
fingerprint input.
The schema does not enforce this byte fidelity, data digests, native proof, or
UTF-8 byte budgets. These rules describe the producer's encoding; they do not
define a general JSON canonicalization format.

A meaningful metadata-only change affects the source fingerprint even when
native bytes stay the same. A change only to the typed observation timestamp
does not. The saved metadata stream and manifest digest still bind the actual
timestamp and exact bytes. Freeze all metadata, observation boundaries, native
bytes, and compressed bodies for a pending retry. New metadata must not replace
that saved capture.

Desktop reads the commit only when it is ready to start a capture. A Git-only change
does not trigger an automatic recapture. Upload retries reuse the saved Git
section and its original observation time. An earlier attempt that stopped
before saving capture bytes has no Git section to reuse.

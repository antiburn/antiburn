# Codex rollout capture

Codex records a session in a *rollout*, a JSONL file. The [capture library](capture.md)
preserves that file byte for byte. It uses the first record to verify which
session the file belongs to. A matching filename alone is not enough.

The host finds the rollout, checks source access and upload consent for the
account, and schedules library calls on a bounded blocking worker.

## Source identity and folder permission

`reopen_codex(path, expected_id, limits)` accepts one absolute `rollout-*.jsonl`
path and the expected native session ID. It does not scan for other sessions,
resolve home directories, or read a session index or database. The host supplies
the expected ID for the selected source. The first physical line must be a
complete JSON object with `type: "session_meta"` and a matching `payload.id`.
The header is bounded to 64 KiB including its newline. The filename, a
`payload.session_id` alias, and later records cannot prove identity. An empty,
missing, oversized, malformed, ambiguous, or mismatched header does not admit a
source. The file must be regular with one hard link, and no path component may
be a symlink.

Desktop excludes automatic Guardian review from sync when the first
header for the exact thread records `source: {"subagent":{"other":"guardian"}}`
with no `thread_source` or with `thread_source: "guardian_review"`. These
shapes follow [Codex state extraction][guardian-state] and the
[Codex Guardian thread manager][guardian-thread]. A client label alone
cannot establish that origin. Unknown or conflicting origin markers do not
grant upload permission. Title and prompt text do not affect admission.

Desktop admits a spawned child only when the first header records an exact
`thread_spawn` parent and the Codex home's `state_5.sqlite` agrees on the
parent, child and rollout path. Missing or unreadable SQLite cannot prove a
child. Mounted WSL stores support local lookup only.

Before sending parts or submitting finalization, Desktop applies the same
admission rule to the digest-verified frozen header. A proved exclusion stops
content transfer. If a request might already have reached the service, Desktop
checks its receipt or cancels using the original identifiers. It keeps the
saved state while that result is unknown.
If current source or SQLite proof is unavailable, Desktop can read the receipt
for an existing plan. That read cannot send parts, renew, register a plan, or
finalize. New transfers wait for current proof.

`Candidate::in_source_scope` adds the host's stable account and source-root scope
to `codex/<id>`. A fork or spawned thread is an independent source with its own
capture and retry state. The library does not read the parent to export a child
or fork.

`Candidate::project_evidence()` uses only the first owned header's `payload.cwd`.
It does not report changes during the session or hash the full file.
`ProjectSelection::admit` requires the recorded directory to match an approved
folder tree. Missing or invalid CWDs grant nothing. Later copied headers,
`turn_context`, tool arguments, and paths inside messages cannot grant permission.
The host must check current content consent separately.

## Export and evidence limits

The library pins the file generation before reservation. After reservation, it
checks the same file and reads the header again to prove the native ID and
recheck any approved folder policy before spooling the body. Mutation interrupts
capture instead of publishing a partial package. Wait for the rollout to settle.
If the spool has an interrupted entry, explicitly cancel it before capturing a
later generation under a new ID.

An admitted capture keeps the whole rollout as `transcript` with role
`native_transcript` and schema `codex-jsonl`. The shared `Limits::source_bytes`
bound defaults to 512 MiB. The library does not clip or rewrite the bytes.
It keeps original line endings, copied records, unrecognized fields, invalid
UTF-8, and interrupted final records after the header. This is a framing
contract, not a claim about support for every Codex version. It exports no
companion or external attachment and does not follow paths or URLs.

The separate [metadata stream](capture-metadata.md) uses `agent: "codex"` and
`source_format: "CodexJsonl"`. The first owned header can report:

| Native field under `session_meta.payload` | Metadata |
| --- | --- |
| `id` | `native_session_id`; `native_agent_id` is null |
| `cli_version` | One `owned` version observation if it has a supported version string |
| `forked_from_id` | `fork` with proof `codex-session-meta-fork-v1` |
| `source.subagent.thread_spawn.parent_thread_id` | `child` with proof `codex-session-meta-thread-spawn-v1` |

Missing, invalid, or self-referential edges do not prove a relationship.
When the header proves both a spawn and a fork, version 1 metadata reports the
spawn. The native transcript keeps both facts. An edge grants no access and
does not prove that the parent has a capture. Later copied headers keep their
native bytes but supply no CWD, version observation, or relationship evidence.
The library does not infer lineage from other fields or from matching content.

A recorded `cli_version` identifies the first header's observed producer version.
It does not prove the producer for all retained content. `source_agent_version`
is null, both version completeness flags are false, and `history_completeness`
is `unknown`.

## Optional title observation

The worker can read a bounded [title observation](capture-metadata.md#desktop-session-title)
from the Codex home that Desktop recorded when it approved the `sessions` root.
Desktop checks the physical identity of that home on each title read.
An existing approval without a saved home proof can still sync transcripts.
If a home is replaced, its old approval does not grant access to the new title
store. To use titles from a replacement home, remove the old approvals for
that source before approving it again. This proof does not change the
transcript's upload identity.

The worker uses `threads.name` from `state_5.sqlite` after it checks the exact
`threads.id` and `rollout_path`. It does not use `threads.title` as title evidence.
Codex can put prompt text in that column, including a later prompt when the
first message only contains an image or audio.

If the database is absent or does not supply a name, the worker can read
`session_index.jsonl` in that provider home. It uses the last complete record
for the exact `id`, with a valid `updated_at` and a string `thread_name`.
The [Codex 0.160.1 name writer](https://github.com/openai/codex/blob/d27764b82f7118f674371e6d6e76271d9d606edb/codex-rs/thread-store/src/local/update_thread_metadata.rs)
appends an empty string when a name patch clears it. The worker sends
`title: null` for that record. An unset database `name`, missing record,
incomplete index, unreadable database, or conflicting rollout path does not
prove a clear. The worker reads at most 16 MiB of index data and 64 KiB per
record. It does not search another provider home or upload the index.

The [synthetic rollout fixtures](../../crates/antiburn-cloud-capture/tests/fixtures/codex)
cover a fork with a copied header and an independent spawned thread. Capture
tests create files in temporary directories and compare expanded spool bytes
with the original input.

Desktop derives activity only from supported records. A paginated spawn with
`thread_source: "subagent"` can prove activity starting at its positive
`subagent_history_start_ordinal`. The child header must have ordinal zero and no
`history_base`. The saved ordinals must be consecutive, including the copied
records before the start. A gap ends activity proof for the rest of the rollout.
Activity proved before the gap still counts.

For an attached TUI side chat, the settings event must identify the child thread
before the [Codex bootstrap messages][side-chat] can prove where inherited history
ends. A copied bootstrap or turn start cannot establish that boundary.
A fork without a supported boundary supplies no activity for automatic capture.

[guardian-state]: https://github.com/openai/codex/blob/d27764b82f7118f674371e6d6e76271d9d606edb/codex-rs/state/src/extract.rs
[guardian-thread]: https://github.com/openai/codex/blob/c376cf7396eff83ce4c6ac61b9553df142e7a0be/codex-rs/core/src/thread_manager.rs
[side-chat]: https://github.com/openai/codex/blob/c376cf7396eff83ce4c6ac61b9553df142e7a0be/codex-rs/context-fragments/src/side_conversation.rs

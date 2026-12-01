# OpenCode native capture fixtures

These files contain authored synthetic values only. They contain no real
sessions, credentials, machine captures, or private service fixtures.

`earlier.sql` defines the minimum supported V2 session/message capability.
`current.sql` uses the public OpenCode `v2.3.0` table shapes at commit
`a6b15d33daf6ab7d35569f6d711fdb630b9f04e7`, with synthetic session-owned values.
The fixture is a capture-selection input, not a complete replay of every
producer event schema.

The current input includes:

- Independent main, child, detached-child, and fork identities.
- Inline and split assistant content, including timing and opaque provider data.
- Initial, changed, and removed instructions, a nested file load, and an event
  whose message was removed by a revert.
- Media referenced by current rows, split/inline tool content, retained events,
  and queued inputs. Some descriptors have no stored bytes.
- Typed shell and subagent reports, including repeated child updates and a
  shell completion with no remaining job row.
- Unrelated credentials, schedules, child content, jobs, and shared values that
  must not enter the selected main capture.

Tests construct SQLite databases from these SQL files in private temporary
directories. They never open installed OpenCode stores. Provider tests check
selection, snapshots, admission, and saved retries. The row comparison checks
the saved stream against the fixture's ordered SQLite rows and exact JSON and
BLOB cell bytes. Generic SQLite format tests cover the stream grammar.

`reference/main.capture.json` and its `main.native-rows.chunk-*.gz` and
`main.capture-metadata.chunk-*.gz` files come from real spool capture of
`current.sql` session `ses_main`. The database filename is `opencode.db`, the
scope is `synthetic-root`, and the capture ID is `fixture-opencode-main`.
Account and destination are `synthetic-account` and `synthetic-destination`.
Temporary directory paths do not enter these references. Both wire envelopes use
numeric capture version `1`; SQLite native format version is inside its header.

The reference retains selected opaque values and native blob data. It excludes
other session bodies and unrelated global values under the source ownership
rules. Consumers must decode the typed stream before interpreting its content;
the compressed body is not a database file or normalized session document.

## Reading the current capture

| Evidence | Retained source and limits |
| --- | --- |
| Instruction history | `evt_instruction_initial` has a delta and no rendered text or message. `msg_instruction` and `msg_instruction_current` match their update events by ID and sequence. `instruction_state` and `instruction_blob` preserve the initial, retired, and current values. The `instruction_entry` row for `deleted` has `removed = 1` and a SQL `NULL` value. Read the rendered update from its recorded row. Do not use the current value for an older update. |
| Nested instructions and revert | `msg_nested` has `metadata.instruction.paths` and matches `evt_nested`. It has the same timestamp as the next system update. `evt_nested_reverted` remains after the committed revert, but `msg_nested_reverted` is absent. The event is not a surviving message. |
| Background shell | The two `shell` calls in `msg_split` keep their call IDs and `state.metadata.shellID`. The completion messages keep `metadata.source`, `shellID`, `jobID`, and `state`, and their inbox events keep the message IDs in `inboxID`. Only `msg_shell_saved` has a matching `job.notification_id`. The other report still has a completed status. |
| Subagent reports | `msg_child_first` and `msg_child_next` have identical text, timestamp, and child ID, but different message IDs and sequences. Their wrapper text says `running` while `metadata.state` says `completed`. Neither has a matching job row. The retained parent-owned job for the same child is not a match by itself. |
| Split reasoning | `msg_split` has split ordinals `0` through `6`, followed by an inline text suffix. The [reasoning event producer][reasoning-events] counts only reasoning fragments, starting at zero for the assistant message. SQLite split ordinals count all parts. Split ordinal `2` corresponds to event ordinal `0` and has empty reasoning text, opaque provider data, and JSON times 25 ms apart. The fixture omits JSON time at split ordinal `3` to test the reader's fallback to the start and end events for event ordinal `1`, 3 ms apart. Split ordinal `4` has no timing evidence. The part row write times and the assistant message time do not give the duration of any reasoning part. |
| Media | `msg_user` and the terminal tool in `msg_inline` have named `media:` references that resolve to the exact stored BLOB bytes `hello` and `abc`. The terminal tool at `msg_split` ordinal `1` is the only reference to the stored bytes `split-only`; the fixture omits its `blob_ref` row to test selection by the tool descriptor. The same tool has an unresolved descriptor with a path-like name. `msg_missing_media` also has a descriptor without stored bytes. Missing bytes and local files outside SQLite are not recoverable from this capture. |

The [pinned OpenCode history reader][history] specifies split-part order. Its
[projector][projector] stores inbox notifications under their inbox IDs and
removes message rows on committed revert. The [message updater][updater]
derives instruction message IDs from event IDs and records reasoning times.
See the [event schema][events], [instruction state writer][instruction-state],
[instruction entry removal][instruction-removal], [nested file load][instructions],
[shell notice writer][shell], [subagent notice writer][subagent], and
[stored media types][media] for the native fields. This fixture includes
selected retained events. It does not prove that a producer keeps those events
in every store or that an absent job, part time, or BLOB can be recreated.

[history]: https://github.com/anomalyco/opencode/blob/a6b15d33daf6ab7d35569f6d711fdb630b9f04e7/packages/core/src/session/history.ts#L90-L123
[projector]: https://github.com/anomalyco/opencode/blob/a6b15d33daf6ab7d35569f6d711fdb630b9f04e7/packages/core/src/session/projector.ts
[updater]: https://github.com/anomalyco/opencode/blob/a6b15d33daf6ab7d35569f6d711fdb630b9f04e7/packages/core/src/session/message-updater.ts
[events]: https://github.com/anomalyco/opencode/blob/a6b15d33daf6ab7d35569f6d711fdb630b9f04e7/packages/schema/src/session-event.ts
[reasoning-events]: https://github.com/anomalyco/opencode/blob/a6b15d33daf6ab7d35569f6d711fdb630b9f04e7/packages/core/src/session/runner/publish-llm-event.ts#L165-L273
[instruction-state]: https://github.com/anomalyco/opencode/blob/a6b15d33daf6ab7d35569f6d711fdb630b9f04e7/packages/core/src/session/instruction-state.ts
[instruction-removal]: https://github.com/anomalyco/opencode/blob/a6b15d33daf6ab7d35569f6d711fdb630b9f04e7/packages/core/src/session/instruction-entry.ts#L148-L159
[instructions]: https://github.com/anomalyco/opencode/blob/a6b15d33daf6ab7d35569f6d711fdb630b9f04e7/packages/core/src/session/instructions.ts
[shell]: https://github.com/anomalyco/opencode/blob/a6b15d33daf6ab7d35569f6d711fdb630b9f04e7/packages/core/src/tool/plugin/shell.ts
[subagent]: https://github.com/anomalyco/opencode/blob/a6b15d33daf6ab7d35569f6d711fdb630b9f04e7/packages/core/src/session/subagent-completion.ts
[media]: https://github.com/anomalyco/opencode/blob/a6b15d33daf6ab7d35569f6d711fdb630b9f04e7/packages/core/src/session/stored.ts

## Rebuild the references

`manifest.json` pins input, documentation, and actual wire-reference bytes.
Tests capture the same source in two private temporary roots and compare every
manifest field and saved gzip body with the references. Regenerate only for an
intentional fixture or byte-contract change:

```sh
cargo run --manifest-path crates/antiburn-cloud-capture/Cargo.toml --features cloud --locked --example write_fixture
```

This command regenerates both public capture packages. See the
[OpenCode capture contract](https://github.com/antiburn/antiburn/blob/main/docs/cloud/opencode.md)
and [SQLite native format](https://github.com/antiburn/antiburn/blob/main/docs/cloud/sqlite-native.md).

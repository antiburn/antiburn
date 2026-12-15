# `antiburn-cloud-capture`

This crate packages an authorized session for upload to a personal or team
workspace. It preserves the provider's original file bytes or selected SQLite
cells and adds a separate [metadata stream](../../docs/cloud/capture-metadata.md).
It saves chunks in a private disk spool so the host can retry an upload after
a restart. Each chunk expands to at most 8 MiB.

Enable the `cloud` Cargo feature to use the capture API. The default build
exposes no capture API. The crate has no network client. The desktop host
manages [folder approvals](../../docs/cloud/onboarding.md#choose-folders),
credentials, service endpoints, and scheduling.

Use [`antiburn-local`](../antiburn-local) for local analysis. A capture does
not include the local parser's evidence, cost estimates, or Burn Check results.
See [capture and local analysis](../../docs/cloud/capture.md#capture-and-local-analysis)
for how consent applies to each operation.

## Select a source

| Provider | Entry point or required input |
| --- | --- |
| [Claude Code](../../docs/cloud/capture.md#claude-files) | Call `discover_claude` on an authorized project directory. |
| [Codex](../../docs/cloud/codex.md) | Pass one authorized rollout and its expected native session ID to `reopen_codex`. |
| [Pi](../../docs/cloud/pi.md) | Pass one authorized session file and its expected native session ID to `reopen_pi`. |
| [OpenCode](../../docs/cloud/opencode.md) | Call `discover_opencode` on an authorized V2 database. |
| [Cursor](../../docs/cloud/cursor.md) | Verify the paired IDE stores or the CLI transcript and its matching metadata. |

Use `Candidate::source_kind()` to identify the provider format. Use
`source_path()` for display only. For example, two OpenCode sessions can
share a database path but have different native IDs and scoped source keys.
See the [SQLite stream rules](../../docs/cloud/sqlite-native.md) for cell
preservation. A source schema error does not require a saved-format migration.

## Host integration

1. Authorize a supported provider source. Scope each candidate with the host's
   stable account and device-local source scope.
2. Save request and consent bindings, then capture with a new globally unique ID.
   Replay a lost reservation reply with the exact saved request. Recheck the
   source generation before reading any content from an empty preparation.
3. Recheck consent before each `resume_step`. Give each pending request a
   turn. One step handles at most one saved chunk. Retry with the saved bytes
   and bindings, not a new source generation.
4. Check attempt deadlines at startup, on wake, and during regular work. Expiry
   retires the transfer but keeps the saved chunks and plan. If validated status
   still reports pending integrity for an expired `AwaitingIntegrity` entry,
   call `Spool::replay_finalization` with bounded retries and backoff. See the
   [durable queue contract](../../docs/cloud/capture.md#durable-queue-and-bounded-execution).
5. Commit the accepted fingerprint, transfer progress, and terminal request.
   Then call `acknowledge_accepted` to release the chunks and receipt.

The host implements [`Transport`](src/contract.rs). Follow its method order,
exact body handling, frozen upload plans, and defined errors. Persist folder
selections and accepted fingerprints in the host. Keep credentials and upload
decisions outside renderer code. Run blocking work on bounded workers, never
on UI or async runtime threads. Read the
[recovery instructions](../../docs/cloud/capture.md#failure-and-operator-recovery)
before handling a spool that cannot open or reducing limits.

## Tests

From the repository root, run the capture tests with synthetic fixtures:

```sh
cargo nextest run --manifest-path crates/antiburn-cloud-capture/Cargo.toml --features cloud --locked
```

Tests create files in temporary directories. See [fixtures and checks](../../docs/cloud/capture.md#synthetic-fixtures-and-checks)
for the default build, formatting, and lint commands.

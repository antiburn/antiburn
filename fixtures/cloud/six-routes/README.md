# Six-route native capture fixtures

Reusable public synthetic native source trees and databases for the six
`antiburn-cloud-capture` routes (`CaptureSourceKind`). Everything here is
authored synthetic data. These shapes do not certify any
historical producer release; see `docs/cloud/capture.md`, `docs/cloud/cursor.md`,
`docs/cloud/codex.md`, `docs/cloud/pi.md`, `docs/cloud/opencode.md`, and
`docs/session-coverage.md` for exact contracts.

## Reusable source trees

| Route | `CaptureSourceKind` | `source_format` | Native source in this package |
| --- | --- | --- | --- |
| Claude | `ClaudeJsonl` | `ClaudeJsonl` | `claude/projects/synthetic-project/` Claude `projects/<project>` directory. `synthetic-main-session.jsonl` root plus independent child `synthetic-main-session/subagents/agent-synthetic-worker.jsonl` and same-stem `agent-synthetic-worker.meta.json`. Main records carry `sessionId`, `isSidechain: false`, and matching `version`. A native `summary` record carries a synthetic title. Child records carry parent `sessionId`, `agentId`, `isSidechain: true`. |
| Codex | `CodexJsonl` | `CodexJsonl` | `codex/sessions/2026/01/01/rollout-2026-01-01T00-00-00-019b76da-a801-7000-8000-000000000002.jsonl`. First line `type: "session_meta"`, `payload.id`, `payload.cwd`, `payload.cli_version`. |
| Pi | `PiJsonl` | `PiJsonl` | `pi/2026-01-01T00-00-00-000Z_synthetic-pi-session.jsonl`. `<timestamp>_<id>.jsonl`, first line `type: "session"`, `version: 3`, `id`, `cwd`. |
| OpenCode | `OpenCodeSqliteV2` | `OpenCodeSqliteV2` | `opencode/opencode.sql`. OpenCode 2.4.5 capture shapes with an approved child and a parent outside its folder. The source includes `session_inbox.wake_on_restart`, `blob_ref`, `blob`, and a populated `blob_v2` catalog. Apply to a SQLite database in a private temporary directory. |
| Cursor IDE | `CursorIdeComposer` | `CursorIdeComposer` | `cursor-ide/workspace.sql`, `cursor-ide/global.sql`, `cursor-ide/workspace.json`. Seed `User/workspaceStorage/synthetic-workspace/state.vscdb`, `User/globalStorage/state.vscdb`, write `workspace.json`. `name` carries a synthetic title. |
| Cursor Desktop | `CursorIdeComposer` | `CursorIdeComposer` | `cursor-desktop/workspace.sql` and `cursor-desktop/global.sql`. A second paired store uses the chunked `_v: 18` header layout and records its own workspace and composer IDs. |
| Cursor CLI | `CursorCliAgentJsonl` | `CursorCliAgentJsonl` | `cursor-cli/synthetic-cli-session.jsonl`, `cursor-cli/meta.json`. Assemble `.cursor/projects/<project-key>/agent-transcripts/synthetic-cli-session/synthetic-cli-session.jsonl` and `.cursor/chats/<md5(cwd)>/synthetic-cli-session/meta.json`. The sidecar `cwd` must match the approved folder. The chat key is the lowercase MD5 of the exact `cwd`. |

## `__SYNTHETIC_PROJECT__`

The [shared test helper](materialize.rs) copies the sources into a private
temporary directory and replaces `__SYNTHETIC_PROJECT__` with the canonical
absolute path of an existing approved project folder. It also seeds the SQLite
databases and computes the Cursor CLI project and workspace keys. Both test
suites use the same helper.

See the [Cursor CLI contract](../../../docs/cloud/cursor.md#cli-transcript) for
the project and chat key rules. The Windows IDE and Desktop fixtures use a
local `file:///C%3A/...` folder URI.

Folder selection uses
`ProjectSelection::new(vec![project])` with canonical paths without symlinks,
then `ProjectSelection::admit`. Source storage roots are authorized separately
and grant no project permission.

## Native titles and ownership

Native titles are retained inside native source bytes or cells (Claude `summary`
records, Pi `session_info.name`, Cursor IDE `name`, OpenCode
`session_v2.title`). They are not promoted to `CaptureMetadata`, and they never
prove source ownership, lineage, producer version, or folder permission. See
`docs/cloud/capture.md` for the ownership rules per route.

The Cursor CLI transcript contains a prompt, a reply, and an idle record. The sidecar proves the folder and is not uploaded. This sample does not establish a producer version or a CLI tool-call or tool-result format.

The OpenCode capture keeps the child's scoped parent link and its own rows.
It preserves `time_busy`, both stored integer values of `wake_on_restart`,
and the in-store blob proved by `blob_ref`. The `blob_v2` rows include labels
for the child, the parent, and no session. They supply no content or permission.
The catalog-only hash does not select a row from `blob`.

## Usage examples

The OpenCode child has 19 session input tokens. Its assistant step has 12
and its separate generation has 7. The step repeats the assistant counters.
The step's `native.synthetic` fields illustrate opaque provider data, not a
required provider schema. The parent event must not appear in the child export.
Compare the [earlier OpenCode source](../opencode/current.sql) with no
assistant usage. A missing message counter differs from a stored integer zero.

The Codex rollout records one response in both the per-response and legacy
formats. The Claude assistant has a message ID, cache counts and speed. The
Pi assistant has an API route and response ID on one branch. The Cursor IDE
composer and bubble model names differ. The CLI transcript has a reply model
but no token count.

## Run the checks

Run these commands from the repository root on macOS, Linux, or Windows:

```sh
cargo nextest run --manifest-path crates/antiburn-cloud-capture/Cargo.toml --locked --features cloud --test six_capture_routes_integration_tests
cargo nextest run --manifest-path crates/antiburn-cloud-sync/Cargo.toml --locked --features cloud --no-tests=fail --test runtime_integration_tests -E 'test(=all_source_setups_reach_exact_workspace_receipts)'
```

The capture tests check the native streams. The standalone worker test saves a
dated folder policy and submits eight observations with provider-owned activity.

On macOS and Linux, also run the Desktop backend test:

```sh
cargo nextest run --manifest-path apps/desktop/src-tauri/Cargo.toml --locked --features cloud --lib --no-tests=fail -E 'test(=cloud::folder_sync::receipts::reviewed_desktop_folder_reaches_eight_provider_receipts)'
```

This test saves a reviewed folder with Desktop's approval code. Both worker
tests require eight integrity receipts in one workspace. Claude's root and
child each have a receipt. Cursor IDE and Cursor Desktop each have a separate
composer receipt. Codex, Pi, OpenCode, and Cursor CLI each have one receipt.
The tests use a local HTTP service. They do not exercise the native folder
picker or contact hosted Cloud.

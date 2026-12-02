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
| OpenCode | `OpenCodeSqliteV2` | `OpenCodeSqliteV2` | `opencode/opencode.sql`. Minimal `session_v2` + `session_message`; `session_v2.title` carries a synthetic title; `session_v2.directory` carries the project. Apply to a SQLite database in a private temporary directory. |
| Cursor IDE | `CursorIdeComposer` | `CursorIdeComposer` | `cursor-ide/workspace.sql`, `cursor-ide/global.sql`, `cursor-ide/workspace.json`. Seed `User/workspaceStorage/synthetic-workspace/state.vscdb`, `User/globalStorage/state.vscdb`, write `workspace.json`. `name` carries a synthetic title. |
| Cursor CLI | `CursorCliAgentJsonl` | `CursorCliAgentJsonl` | `cursor-cli/synthetic-cli-session.jsonl`, `cursor-cli/meta.json`. Assemble `.cursor/projects/<project-key>/agent-transcripts/synthetic-cli-session/synthetic-cli-session.jsonl` and `.cursor/chats/<md5(cwd)>/synthetic-cli-session/meta.json`. `cwd` must match the approved folder. `<project-key>` is the canonical project path without its leading slash, slashes replaced by hyphens; `<md5(cwd)>` is the lowercase MD5 of the exact canonical `cwd`. |

## `__SYNTHETIC_PROJECT__`

The literal `__SYNTHETIC_PROJECT__` stands in for a project working directory.
Consumers copy these files into a private temporary directory and replace every
`__SYNTHETIC_PROJECT__` occurrence with the canonical absolute path of an
existing approved project folder. Folder selection uses
`ProjectSelection::new(vec![project])` with canonical paths without symlinks,
then `ProjectSelection::admit`. Source storage roots are authorized separately
and grant no project permission. Cursor CLI `<project-key>` and `<md5(cwd)>` are
computed after substitution.

## Native titles and ownership

Native titles are retained inside native source bytes or cells (Claude `summary`
records, Pi `session_info.name`, Cursor IDE `name`, OpenCode
`session_v2.title`). They are not promoted to `CaptureMetadata`, and they never
prove source ownership, lineage, producer version, or folder permission. See
`docs/cloud/capture.md` for the ownership rules per route.

The Cursor CLI transcript contains a prompt, a reply, and an idle record. The sidecar proves the folder and is not uploaded. This sample does not establish a producer version or a CLI tool-call or tool-result format.

## Run the checks

Run these commands from the repository root on macOS or Linux:

```sh
cargo nextest run --manifest-path crates/antiburn-cloud-capture/Cargo.toml --locked --features cloud --test six_capture_routes_integration_tests
cargo nextest run --manifest-path apps/desktop/src-tauri/Cargo.toml --locked --features cloud -E 'test(six_route_fixtures_reach)'
```

The capture tests check the native streams. The Desktop test uses the saved
folder policy, restarts the scheduler, and waits for local acceptance receipts
from a synthetic HTTP service. Claude's main session and child have separate
receipts. The other five providers have one receipt each.

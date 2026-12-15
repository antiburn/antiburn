# Antiburn

**See where your coding agents spend tokens. Find the session that explains why.**

Antiburn shows your usage limits, estimates the cost of each session, and flags
expensive choices like running a whole group of subagents on a premium model.
The desktop app and CLI are free and open source. Start locally without an account.

[Download Antiburn](https://github.com/antiburn/antiburn/releases/latest) ·
[Install from the terminal](#install) ·
[Set up a workspace](docs/cloud/onboarding.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://github.com/user-attachments/assets/3369144d-61b0-4b94-8373-41f2541cba95" />
  <img width="100%" alt="Antiburn showing usage limits, today's sessions, a context chart, and a breakdown of cost and tool use" src="https://github.com/user-attachments/assets/d1c1404e-4e6e-4ef3-8dbd-726150888e3d" />
</picture>

[![License](https://img.shields.io/github/license/antiburn/antiburn)](LICENSE)
[![Platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Windows%20%7C%20Linux-informational)](docs/support.md)
[![Release](https://img.shields.io/github/v/release/antiburn/antiburn?filter=antiburn-v*)](https://github.com/antiburn/antiburn/releases/latest)
[![CI](https://github.com/antiburn/antiburn/actions/workflows/ci.yml/badge.svg)](https://github.com/antiburn/antiburn/actions/workflows/ci.yml)

## What used up my limit?

Open Antiburn from the menu bar or system tray. Check how much of your
provider limit remains, then open a session to see what happened.

- **Trace a spike.** Follow the context chart to the turn where usage jumped.
  See which model ran, which tools it called, and how much work it delegated.
- **Compare costs.** See what the same token usage would cost at API rates,
  even if you pay for a subscription. [Estimates](docs/pricing.md) work
  offline. They are separate from your provider's bill.
- **Find a change worth making.** Burn Checks point to the sessions and
  settings behind repeated cache writes, long conversations, and unused tools.

Antiburn reads sessions from Claude Code, Codex, Cursor, GitHub Copilot,
Cline, OpenCode, Kiro, Amp, Antigravity, Devin (Windsurf), Pi, and Oh My Pi.
[Support varies by agent](docs/support.md). An agent can support local analysis
without supporting uploads or every check.

## Why sign in?

Say you fixed a flaky test last month. You remember the error but not which
agent you used, which machine you were on, or what finally worked.

With a **personal workspace**, you can search sessions you uploaded from
different computers. Find the error in the original conversation and pick up
where you left off.

With a **team workspace**, a teammate can find that same investigation
without asking you to reconstruct it. Search by repository or pull request
when GitHub links are available. Open the session to see what the agent tried
and which tests passed. Team owners and admins can also compare estimated
costs across projects.

### Choose what to upload

1. Open **Settings > Sessions** in Antiburn and sign in with GitHub.
2. Choose a project folder. Select **Personal** or a team you belong to.
3. Review the folders and destinations before you confirm. Linked worktrees
   and other checkouts with the same verified Git fetch origin can count too.

Installing, upgrading, or signing in does not turn on uploads. Each approval
covers eligible sessions with activity in the previous 30 days and new
activity from then on. Antiburn uploads the **full session**, which can
include prompts, code, tool output, and secrets. If a session matches two
workspaces, both can receive the full session.

[Set up sync and manage folders](docs/cloud/onboarding.md) ·
[See what gets uploaded](docs/cloud/capture.md)

### What's open source?

This repository contains the MIT-licensed desktop app, local analysis engine,
CLI, and client code that prepares and uploads sessions. You can build and
use the local tools without signing in or running a server.

Personal and team cloud workspaces are part of Antiburn's optional
commercial service. The hosted dashboard and server are closed source.
They are not included in this repository.

## Install

Download the [latest release](https://github.com/antiburn/antiburn/releases/latest)
or use a command below. The app includes the CLI.

**macOS 13 or later, Apple silicon or Intel**

```sh
brew install --cask antiburn/tap/antiburn
```

Switching to Homebrew? Quit Antiburn and move the existing
`/Applications/antiburn.app` to the Trash first. Keep the app data folder
to preserve your settings and local history.

**macOS or Linux**

```sh
curl -fsSL https://antiburn.com/install.sh | sh
```

**Windows 11, x64 or ARM64, in PowerShell**

```powershell
irm https://antiburn.com/install.ps1 | iex
```

The installers verify release checksums. macOS also checks the app signature
with Gatekeeper. See [installation and updates](docs/support.md#installation-and-updates)
for package choices and troubleshooting.

## Search from the terminal

Local search matches session IDs and titles. Workspace search also finds
words in the conversation. Keep Desktop running and signed in for workspace
search. Replace `<workspace_id>` with an ID from `antiburn workspaces`.

On Windows, [locate the bundled CLI](docs/cli-installation.md) and use
`.\antiburn-cli.exe` in PowerShell in place of `antiburn`.

```sh
antiburn search 'invoice retry' --source local --json
antiburn workspaces --json
antiburn search 'invoice retry' --source cloud --workspace '<workspace_id>' --json
```

See the [CLI guide](apps/cli/README.md) for filters, transcripts, and cost
reports. The [Claude Code plugin](plugins/README.md) works independently
of Desktop.

## Checks

Start with the finding that matches your session:

- Large prompts or repeated work: [session depth](https://antiburn.com/docs/findings/session-overdepth/)
  and [cache rehydration](https://antiburn.com/docs/findings/excess-cache-rehydration/).
- Model choices: [Fast mode](https://antiburn.com/docs/findings/fast-mode-overuse/),
  [reasoning effort](https://antiburn.com/docs/findings/model-overthinking/),
  [older models](https://antiburn.com/docs/findings/old-model-usage/), and
  [subagent models](https://antiburn.com/docs/findings/overpowered-subagents/).
- Context you rarely use: [built-in tools](https://antiburn.com/docs/findings/unused-built-in-tools/),
  [MCP servers](https://antiburn.com/docs/findings/unused-mcp-servers/), and
  [skills](https://antiburn.com/docs/findings/unused-skills/).

### Write your own checks with YAML

Want an agent to verify a fix before ending a session? Start with the
[example checks](docs/burn-check/README.md). Put a `.yml` file in
`.antiburn/checks/` for one project or `~/.antiburn/checks/` for all projects.
Antiburn finds these files automatically.

To run installed checks on new activity, configure a compatible connection
in **Settings > Checks > Model-based checks** and turn on **Run checks**.
Model requests can send selected messages, tool results, and file contents
to your provider and incur charges. This setting is separate from sync.

The [YAML format](docs/burn-check/authoring.md#supported-subset) is experimental.
To give your coding agent the [authoring skill](.agents/skills/antiburn-checks/SKILL.md):

```sh
npx skills add antiburn/antiburn --skill antiburn-checks
```

## Privacy

Local analysis reads sessions on your computer. Provider usage meters can
contact your provider. Desktop also downloads public model prices.

Official builds send product analytics by default. Analytics can include
unrecognized transcript record type names, but not the messages in those
records. Turn analytics off in **Settings > Privacy**. See the
[privacy policy](docs/privacy-policy.md) and [analytics fields](docs/analytics.md).

## Development

Install the Rust toolchain in `rust-toolchain.toml`, Node.js 22 or later,
pnpm, and the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/).

```sh
corepack enable
pnpm install
pnpm --filter @antiburn/desktop dev
```

Cargo defaults to a local build. The [Desktop launcher](apps/desktop/README.md)
selects the `cloud` feature and uses an isolated debug profile. See the
[client contract](docs/cloud/desktop-contract.md) for connection settings.

Run the local engine checks:

```sh
cd crates/antiburn-local
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo nextest run
```

[Contributing](CONTRIBUTING.md) · [Debugging](docs/debugging.md) ·
[Security policy](SECURITY.md) · [Third-party notices](THIRD_PARTY_NOTICES)

## Community

[Join Slack](https://antiburn.com/slack?utm_source=github&utm_medium=readme&utm_campaign=github_readme&utm_content=slack_badge)
to compare setups. For a reproducible bug, [open an issue](SUPPORT.md)
with a synthetic example.

[Documentation](https://antiburn.com/docs/) · [Configuration guides](https://antiburn.com/guides/) ·
[Release notes](https://antiburn.com/release-notes/) · [Governance](GOVERNANCE.md) ·
[Code of conduct](CODE_OF_CONDUCT.md) · [MIT license](LICENSE) · [Copyright](NOTICE)

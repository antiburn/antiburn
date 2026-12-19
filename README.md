# Antiburn

**See where your tokens went. Find what worked last time.**

Antiburn tracks usage and estimates costs for Claude Code, Codex, Cursor,
OpenCode, and other coding agents. Check your limits in the menu bar or
system tray. When usage jumps, open the session to see what the agent ran
and which tasks it handed to subagents.

The **desktop app and CLI are free and open source**. Use them locally without
an account. Antiburn also offers **cloud workspaces** as an optional commercial
service. Search across your computers or share project history with your team.

[Download Antiburn](https://github.com/antiburn/antiburn/releases/latest) ·
[Install from the terminal](#install) ·
[Set up sync](docs/cloud/onboarding.md) ·
[What's open source?](#whats-open-source)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://github.com/user-attachments/assets/3369144d-61b0-4b94-8373-41f2541cba95" />
  <img width="100%" alt="Antiburn showing usage limits, today's sessions, a context chart, and a breakdown of cost and tool use" src="https://github.com/user-attachments/assets/d1c1404e-4e6e-4ef3-8dbd-726150888e3d" />
</picture>

[![License](https://img.shields.io/github/license/antiburn/antiburn)](LICENSE)
[![Platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Windows%20%7C%20Linux-informational)](docs/support.md)
[![Release](https://img.shields.io/github/v/release/antiburn/antiburn?filter=antiburn-v*)](https://github.com/antiburn/antiburn/releases/latest)
[![CI](https://github.com/antiburn/antiburn/actions/workflows/ci.yml/badge.svg)](https://github.com/antiburn/antiburn/actions/workflows/ci.yml)

## Install

[Download Antiburn for macOS, Windows, or Linux](https://github.com/antiburn/antiburn/releases/latest).
The app includes the CLI. To install from a terminal, use the command for your platform.

**macOS 13 or later, Apple silicon or Intel**

```sh
brew install --cask antiburn/tap/antiburn
```

Switching to Homebrew? Quit Antiburn and move only `/Applications/antiburn.app`
to the Trash. Keep the app data folder to preserve your settings and history.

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

## What used up my limit?

Open **Sessions** and pick a recent conversation. Look for the point where
the context chart jumps. Did the agent read a huge log? Did it send the
same context to five subagents?

- **Trace the spike.** Check which model ran, which tools it called, and
  how many tokens subagents used.
- **Compare sessions.** See what the tokens would cost at API rates, even on
  a subscription. [Cost estimates](docs/pricing.md) work offline and are
  separate from your provider's bill.
- **Change the next run.** Burn Checks flag patterns like repeated cache
  writes or using a premium model for simple subagent tasks.

Antiburn reads sessions from Claude Code, Codex, Cursor, GitHub Copilot,
Cline, OpenCode, Kiro, Amp, Antigravity, Devin (Windsurf), Pi, and Oh My Pi.
[Check which features your agent supports](docs/support.md).

## Find a fix without starting over

The invoice retry test is failing again. You remember the error, but not
which agent helped you fix it.

- **On this computer**, search local session titles and IDs. Open the
  transcript to see what the agent tried.
- **On another computer**, search the conversations you synced to your
  personal workspace. A line from the error message is enough to start.
- **On your team**, search shared sessions by repository or pull request
  when GitHub links are available. Read the investigation and see which
  change made the test pass.

### Choose what to sync

Open **Settings > Sessions**, sign in with GitHub, and approve your device.
Choose a folder and its destination, **Personal** or a team workspace.
Review the folders before you confirm.

**Uploads start only after you approve folders.** Installing, upgrading,
signing in, or joining a team does not grant approval. Sync includes
eligible sessions active in the past 30 days and new activity. Linked
worktrees and other checkouts with the same verified Git fetch origin can
also match.

Antiburn uploads the **full session** to each matching workspace. It can
include prompts, secrets, tool output, and code from outside the folder.

[Manage folders and destinations](docs/cloud/onboarding.md) ·
[See what gets uploaded](docs/cloud/capture.md)

## What's open source?

This repository includes the desktop app, local analysis engine, CLI, and
upload client under the [MIT license](LICENSE). You can build and use the
local tools without an account or a server.

Antiburn hosts personal and team cloud workspaces as an optional commercial
service. The web dashboard and server are closed source.

## Search from the terminal

Local search matches session IDs and titles. Workspace search also finds
words in the conversation. Keep Desktop running and signed in for workspace
search. Replace `<workspace_id>` with an ID from `antiburn workspaces`.

On Windows, [locate the bundled CLI](docs/cli-installation.md). Open
PowerShell in that folder and use `.\antiburn-cli.exe` in place of `antiburn`.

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
records. Cloud sign-in requires analytics, links installation history to your
account and can send profile details including your name and email. This also
applies to existing connections after upgrade. While signed out, turn off new
collection in **Settings > Privacy**. Pending linked events and ID-only account
links can still arrive later. See the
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

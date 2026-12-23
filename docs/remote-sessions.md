# Remote sessions

Antiburn no longer connects to SSH hosts to find or download sessions.
To read sessions from another computer, use an optional personal or team
cloud workspace. On the computer that recorded the sessions, open
**Settings > Sessions** and [approve folders for sync](cloud/onboarding.md#choose-folders).
Review the destination first. Antiburn uploads full matching sessions.

On the computer where you want to search, sign in and keep the desktop app
open. Run these commands in a terminal. On Windows, replace `antiburn`
with the [installed CLI path](cli-installation.md) as shown below.

```sh
antiburn workspaces --json
antiburn search "example migration" --source cloud --json
```

Search defaults to your personal workspace unless you configured another
one. To search a team workspace, add `--workspace` followed by its ID from
`workspaces`. See [CLI examples](../apps/cli/README.md#list-search-and-read-cloud-sessions).

In PowerShell, run these commands from the directory that contains
`antiburn-cli.exe`. Find the path in **Settings > Agents > CLI > Technical details**.

```powershell
.\antiburn-cli.exe workspaces --json
.\antiburn-cli.exe search "example migration" --source cloud --json
```

## Upgrade cleanup

Before session workers or windows start, Antiburn removes previously synced SSH
sessions and their owned analysis and evidence from its local database. It also
removes cached transcripts, staging files, and SSH inventory snapshots from the
app's known SSH cache locations. If cached files cannot be removed, Antiburn logs
the failure, continues startup, and retries file cleanup on the next launch.
SSH database cleanup must succeed before startup continues. Cleanup can safely
retry after an interrupted launch and does not need a saved migration flag.

Local and WSL sessions, preferences, scan folders, and repository choices remain
unchanged. Cleanup does not follow transcript paths stored in database rows or
cache symlinks to files elsewhere. Remote originals are untouched. Antiburn does
not connect to another computer or uninstall a helper left there.

Saved SSH sessions are no longer available in the app. See
[session coverage](session-coverage.md) and [check coverage](check-coverage.md) for
current supported sources and evidence contracts.

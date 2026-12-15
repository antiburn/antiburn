# Choose where to keep your sessions

You can use Antiburn locally without an account. The local app is open source.
Cloud workspaces use Antiburn's commercial, closed-source hosted service.
Official Desktop releases support folder sync and CLI workspace reads on
macOS, Windows, and Linux. Installing, upgrading, signing in, or joining a
workspace does not approve any folders for upload.

| Goal | Choice |
| --- | --- |
| Search and review sessions on this computer without uploading them | **Use locally for now** on **Sync sessions to a workspace** |
| Access a project's sessions in your own cloud workspace | **Set up Sync**, then **Personal** for that folder |
| Share project sessions with people who have access in a team workspace | **Set up Sync**, then the team's workspace for that folder |

You can mix these choices on one computer. If you already selected **Set up
Sync**, use **Back** to return to the local option. In a local build without
sync, select **Done** to open Sessions or **Learn more** for details.

## Sign in

1. Select **Sign in with GitHub** in Desktop. In your browser, verify your
   work email if prompted. You can accept a workspace invitation or skip it.
2. Approve the device in your browser. Return to Desktop and wait for it to
   confirm sign-in.
3. Select **Continue to folders**. Desktop checks which workspaces can accept
   uploads from your account.

If the link expired or you denied access, start sign-in again. If you closed
the browser while Desktop was waiting, select **Cancel sign-in** first.
If Desktop cannot verify your personal workspace, select **Check again**.
If the destination check fails, retry **Continue to folders** or sign in
again if Desktop asks.

To [read workspace sessions from the CLI](desktop-contract.md#read-sessions-from-the-cli),
keep Desktop running and signed in. You can read sessions you have access
to without approving any local folders for upload.

## Choose folders

**Review what a session contains before you approve a folder.** A folder
selects sessions. It does not limit which parts of a session get uploaded.
The full session can include prompts, private thinking, tool calls and
results, secrets, and file text from outside that folder. If one session
matches approvals for two workspaces, both can receive the full session.
Model-based Burn Checks have [separate network controls](../../apps/desktop/README.md#data-and-network-requests).

1. Select **Add folder** to pick a project, or **Add** next to a suggestion.
   You can pick an empty folder.
2. Choose a workspace for each folder. Expand each parent and review its
   subfolders. A subfolder can use the parent's workspace, use another
   workspace, or stay local. Review new folder suggestions before adding them.
3. On macOS, select **Resolve access** if Desktop needs permission. If macOS
   denied access, open **System Settings > Privacy & Security > Files and
   Folders**, allow access, then check again. You can skip that folder and
   sync others.
4. Select **Start syncing** to save and approve your choices. To revise them
   before approval, use **Back**. Desktop keeps your draft if you return with
   the same device access. If another window changed the saved choices,
   select **Reload saved folders** and review them again.

For example, suppose `work/` contains `shop/`, `notes/`, and `client/`.
Choose the shop team's workspace for `work/shop/`, **Personal** for
`work/notes/`, and leave `work/client/` local. If you paste client logs
into a shop session, those logs go with the shop session. Start a separate
local session for client work.

### Check the history and worktrees included

Each approval includes sessions with verified activity in the 30 days before
approval or later. The cutoff stays fixed. A session that started a year ago
and was active yesterday can upload in full, including the older messages.

The number beside a folder counts local sessions active in the last 30 days.
It changes over time and does not predict the upload total. A collapsed
parent includes its descendants. Expand it to see its own count. Desktop
shows a minimum or no count if it cannot check every source.

Approving a primary Git checkout can also include sessions from linked
worktrees and other checkouts with the same verified fetch `origin`. The
worktree count appears beside the primary checkout. Change its workspace
there. Without a verified `origin`, use **Add folder** to approve each
checkout separately. See the [folder and repository rules](desktop-contract.md#project-suggestions-and-worktrees).

## Finish setup and manage sync

Select **Done** as soon as you see **Ready to continue**. Desktop can sync
while it runs, even with Settings closed. You do not need to wait for uploads
or the CLI check. If you close setup before **Done**, Desktop reopens the
confirmation. If Sessions fails to open, select **Open Sessions** to retry.
For a CLI problem, use **Repair** in **Settings > CLI**.

Open **Settings > Sessions** to manage sync:

- **Check progress.** Look below the upload switch for sessions uploaded,
  sessions left, and remaining bytes when available. **Sync now** checks
  approved folders when sync is idle. [Sync progress](desktop-contract.md#sync-progress)
  explains when Desktop can report **Up to date**.
- **Pause uploads.** Turn off the upload switch for this device. The pause
  survives a restart. It cannot undo a request that already started.
- **Add or change a destination.** With a verified personal workspace, select
  **Refresh workspaces** after joining a team. This updates the list without
  changing any folder. Choose a destination and confirm the change. Moving
  a folder starts a new 30-day cutoff. It does not move or delete sessions
  already in the previous workspace.
- **Renew approval.** Select **Sync folder** when a saved folder needs new
  approval. Add and approve folders from earlier prerelease versions again.

# Choose where to keep your sessions

You can search and review sessions on your computer without an account.
To access sessions across devices or share them with a team, choose which
project folders to sync. **Signing in does not approve uploads.**

The Antiburn desktop app and CLI are open source. Optional personal and team
cloud workspaces use Antiburn's commercial, closed-source service. Official
releases support sync and CLI workspace access on macOS, Windows, and Linux.

On **Sync sessions to a workspace**, choose one of these options:

- **Use locally for now** opens Sessions without uploading sessions. You can
  set up sync later in **Settings > Sessions**.
- **Set up Sync** opens the sign-in screen. Use **Back** to return to the
  local option before you approve any folders.

If your build has no sync support, select **Done** to open Sessions.

## Sign in

1. Select **Sign in with GitHub** during setup or in **Settings > Sessions**.
2. In your browser, sign in with GitHub if prompted. If a sign-in or setup page
   appears, you can open **What Desktop can do** to see the device name and
   permissions. If you are already signed in, the browser may return to the
   desktop app without showing a page.
3. Verify your work email if prompted. Accept a workspace invitation if you
   want to join that team now, or skip it.
4. Return to the desktop app and wait for it to confirm sign-in. Signing in
   connects the device.
5. To set up uploads, select **Continue to folders** during setup or
   **Choose a folder** in Settings.

To [read workspace sessions from the CLI](desktop-contract.md#read-sessions-from-the-cli),
keep the desktop app running and signed in. You can read sessions you have access
to without approving any local folders for upload.

## Choose folders

**Folder approval covers the full session.** A folder determines which
sessions to upload. It does not filter their contents. Sessions can include
prompts, private thinking, tool calls and results, secrets, and text from
files outside the folder. If a session matches approvals for two workspaces,
both can receive the full session.

For example, you can sync `shop/` with your team, sync `notes/` to
**Personal**, and keep `client/` local. If you paste client logs into a
shop session, the team can see those logs. Use a separate local session
for client work.

1. Pick a project folder. Use **Add folder** to browse or **Add** next to
   a suggestion. You can choose an empty folder.
2. Choose **Personal** for your own workspace or a team workspace to share
   sessions with people who have access there.
3. Review the subfolders under each parent. A subfolder can use the parent's
   workspace, use a different workspace, or stay local. In the workspace menu,
   **Follows "folder name"** marks the option that moves with the parent if its
   workspace changes. If a subfolder has its own choice and the parent moves to
   that workspace, the checkmark stays on the subfolder's separate choice.
   Select the option with the **Follows** badge to use the parent's choice.
4. During setup, select **Start syncing** to approve all your choices.
   In Settings, review the subfolders found and choose their workspaces before
   selecting **Add and sync**. Existing choices stay in place unless you change
   them. Sync starts immediately and can upload full sessions active in the
   last 30 days, including sessions from matching Git checkouts. If uploads are
   paused, **Add folder** saves the choices and leaves uploads paused.

When switching a subfolder away from its parent's workspace during setup, select
**Don’t ask again for this workspace** and then **Change workspace** to skip repeat
prompts for that destination in this setup. This applies to Personal and team
workspaces. Desktop still asks you to confirm a change that also moves subfolders
using the current folder's workspace. Select **Start syncing** when you are ready
to approve the folder choices.

In Settings, the same checkbox applies only while you review the folder you
are adding. **Change workspace** updates the review. Only **Add and sync**
or **Add folder** saves the new choices. Canceling the review discards them
and clears the checkbox preference.

Installing or upgrading Antiburn, joining a workspace, and granting file
access do not approve folders. Model-based Burn Checks have
[separate network controls](../../apps/desktop/README.md#data-and-network-requests).

### Check the history and worktrees included

Antiburn includes sessions with activity it can verify in the 30 days before
approval or any time after approval. The cutoff stays fixed. If you resumed
a year-old session yesterday, Antiburn can upload all its messages.

The number beside a folder counts local sessions active in the last 30 days.
It changes over time and does not predict the upload total. A collapsed
parent includes its subfolders. Expand it to see its own count. Antiburn
shows a minimum or no count if it cannot check every source.

Approving a primary Git checkout can also include sessions from linked
worktrees and other checkouts with the same verified fetch `origin`. The
worktree count appears beside the primary checkout. Change its workspace
there. Without a verified `origin`, use **Add folder** to approve each
checkout separately. See the [folder and repository rules](desktop-contract.md#project-suggestions-and-worktrees).

## Finish setup and manage sync

When you see **Your folder choices are saved**, select **Done**. You can
open Sessions before uploads or the CLI check finish. Sync continues while
the desktop app runs, even with Settings closed.

Open **Settings > Sessions** to manage sync:

- **Check progress.** Look below **Upload sessions** for sessions uploaded,
  sessions left, and remaining bytes when available. **Sync now** checks
  approved folders when sync is idle. [Sync progress](desktop-contract.md#sync-progress)
  explains when Antiburn can report **Up to date**.
- **Pause uploads.** Turn off **Upload sessions** on this device. Uploads
  stay paused after a restart. A request already in progress can finish.
- **Change workspaces.** Choose a different workspace for the folder and
  confirm the change. This starts a new 30-day cutoff. It does not move or
  delete sessions in the previous workspace.
- **Stop syncing a folder.** Select **Remove folder**. If prompted, choose
  whether to keep syncing its subfolders or remove them all.

## Troubleshooting

| Problem | What to do |
| --- | --- |
| You verified your email in another browser. | Return to the original setup tab and select **Check verification**. |
| You closed the browser, cancelled device setup, or the link expired. | If the app is still waiting, select **Cancel sign-in**. Select **Sign in with GitHub** again. Links expire after 10 minutes. |
| Antiburn cannot verify your personal workspace. | Select **Check again**. If the workspace list fails to load during setup, retry **Continue to folders**. |
| A team workspace is missing. | Accept the invitation in your browser. In **Settings > Sessions**, select **Refresh workspaces**. This updates the list without changing your folders. |
| Antiburn needs more device permissions. | During setup, use **Back** until you can select **Use locally for now**. In **Settings > Sessions**, select **Update device access**, then select **Update access** in your browser. |
| macOS blocks a folder. | Select **Resolve access**. If macOS denied access, allow it in **System Settings > Privacy & Security > Files and Folders**, then check again. You can skip that folder and sync others. |
| Another window changed your folders. | Select **Reload saved folders** and review the choices again. |
| A saved folder needs approval again. | Select **Sync folder**. For folders from an earlier prerelease, add and approve them again. |
| Sessions did not open after setup. | Select **Open Sessions** to retry. |
| The CLI check reports a problem. | Open **Settings > Agents > CLI** and select **Repair**. |

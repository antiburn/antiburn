# Cloud onboarding in Desktop

Official Desktop releases include Cloud. Installing, upgrading, or signing
in does not start uploads for local-only users. You can finish locally
without signing in, joining a workspace, or enabling sync.
Select **Use locally for now** on **Sync all your sessions**. If you already
selected **Set up Sync**, use **Back** to return to that screen.

Windows supports sign-in. Folder sync and CLI Cloud reads require macOS or
Linux. Local builds without Cloud show an information screen instead.
Select **Learn more** for the Cloud page or **Done** to open Sessions.

## Sign in

1. Select **Sign in with GitHub** in Desktop. Complete sign-in in your browser.
   If prompted, verify your work email. The browser can also show matching
   workspace invitations. You can join a workspace or skip the invitations.
2. Approve the device in the browser, then return to Desktop. The browser
   reports when approval reaches the app. Wait for Desktop to confirm sign-in.
   If you denied access or the browser link expired, start sign-in again in
   Desktop. If you closed the browser and Desktop is still waiting, select
   **Cancel sign-in** and try again.
3. On macOS or Linux, select **Continue to folders**. Desktop checks which workspaces can accept
   uploads before it shows folder choices. If Desktop asks you to sign in
   again, select **Sign in with GitHub**. If the check fails and you are still
   signed in, select **Continue to folders** again. Select **Back** to return
   to the sync introduction.

When signed in to a verified Personal workspace, select **Refresh workspaces**
in **Settings > Sessions** to check for new destinations. A workspace appears
as a destination only when it can accept uploads from your account. Joining a
workspace or refreshing the list does not approve folders or change saved
destinations. Desktop needs folder approval before it can sync.

## Choose folders

1. Select **Add folder** to pick a project folder, or **Add** next to a suggestion.
   You can add a folder before it has any sessions.
2. Choose **Personal** or an eligible Team. Review the subfolders under each
   added folder. A subfolder can follow its parent's workspace, use another
   workspace, or stay local. Folders found later need review before they can
   gain approval.
3. On macOS, select **Resolve access** if a chosen folder needs filesystem
   access. If macOS has already denied access, allow it in **System Settings
   > Privacy & Security > Files and Folders**, then check again in Desktop.
   You can leave that folder out and sync other folders.
4. Select **Start syncing** to approve your reviewed choices. Select **Back**
   to return to account setup. If you select **Continue to folders** again
   from there with the same device access, the unapproved draft is still
   available. To finish locally, select **Back** from account setup and
   choose **Use locally for now**. Desktop saves
   the choices and the confirmation together when you select **Start syncing**.
   If you close onboarding before **Done**, it opens on the confirmation again.
   If a save reports a conflict, select **Reload saved folders** and review your
   choices before trying again.

The count beside a folder shows local sessions active in the last 30 days.
Collapsed parents include their subfolders. Expand a parent to see its own
count. If Desktop cannot check all sources, it shows a known minimum or
omits the count.

Linked worktrees usually appear as a count on the primary checkout. Approve
that checkout for a workspace to sync eligible sessions from worktrees with
the same verified Git fetch `origin`. You do not need to add each worktree.
Use the primary checkout's workspace control to change where the repository
syncs.
Without a verified `origin`, use **Add folder** to approve another checkout.

Each Cloud approval has its own fixed 30-day cutoff. It covers verified
activity at that cutoff and newer activity that matches the approval. A folder
count does not authorize uploads. A matching upload includes the full session,
which can contain private thinking, secrets, or file text. See the
[folder consent rules](desktop-contract.md#destination-and-content-consent).

Earlier prerelease folder selections do not carry over. Add and approve those
folders again if you still want to sync them.

## Finish setup and manage sync

Select **Done** after you save your choices. You do not need to wait for
discovery, uploads, Cloud acceptance, or the CLI check. Onboarding stays open
until Desktop shows Sessions. If the window does not open, select **Open
Sessions** to retry without approving folders again. A green **Ready to
continue** means you can finish. If Desktop reports a CLI problem, use
**Repair** in **Settings > CLI**. The worker can sync while Desktop runs
with onboarding and Settings closed.

Open **Settings > Sessions** to change folders or workspaces in the same
editor. Confirm each change in its dialog. If a saved row needs fresh
approval, use **Sync folder**. **Sync now** checks for work under the current
approvals when sync is idle. The button reads **Syncing..** while a sync is
active. **Upload sessions to Antiburn Cloud** pauses or resumes the device.
The [sync status](desktop-contract.md#sync-progress) reports sessions uploaded
and sessions left. It also shows how much data is left when Desktop can measure
it. The status appears below the upload switch. **Refresh workspaces** only
checks which destinations you can use.

# Cloud onboarding in Desktop

Cloud is optional. Standard builds do not include Cloud controls. In a
Cloud-enabled build, you can finish onboarding locally without signing in,
joining a workspace, or enabling sync.

## Sign in

1. Select **Sign in with GitHub** in Desktop. Complete sign-in in your browser.
   If prompted, verify your work email. The browser can also show matching
   workspace invitations. You can join a workspace or skip the invitations.
2. Approve the device in the browser, then return to Desktop. The browser
   reports when approval reaches the app. Wait for Desktop to confirm sign-in.
   If you denied access or the browser link expired, start sign-in again in
   Desktop. If you closed the browser and Desktop is still waiting, select
   **Cancel sign-in** and try again.
3. Select **Continue to folders**. Desktop checks which workspaces can accept
   uploads before it shows folder choices. If Desktop asks you to sign in
   again, select **Sign in with GitHub**. If the check fails and you are still
   signed in, select **Continue to folders** again or choose **Continue locally**.

When signed in to a verified Personal workspace, select **Refresh workspaces**
in **Settings > Sessions** to check for new destinations. A workspace appears
as a destination only when it can accept uploads from your account. Joining a
workspace or refreshing the list does not approve folders or change saved
destinations. Desktop needs folder approval before it can sync.

## Choose folders

After you sign in, continue locally or review the folders you want to sync.
Choose a destination for each folder you want to sync, even when Personal is
your only destination. If a repository matches exactly one eligible Team's
GitHub organization, Desktop shows the Team badge. It can preselect that
Team for a verified folder when the scan finishes or pauses with more folders
to check. If the scan stops after an error, Desktop can restore a suggestion
that it verified again. Select **Check more folders** to continue the scan.
Review the suggestions and leave the folders you want to keep local set to
**Don't sync**.

On macOS, **More folders need access** appears when local sessions point to a
folder Desktop could not read. Select **Allow access** beside Documents,
Desktop, or Downloads. If macOS has already declined access, select **Open
System Settings**, allow the location in **Privacy & Security > Files and
Folders**, then select **Check access again**. Desktop checks for the missing
folders after a grant. This does not approve uploads. You can continue locally
or sync other folders without granting access.

Onboarding shows saved destinations next to new choices. To change a saved
destination or turn it off, choose the new value and select **Save folder
changes**. A folder with rules in multiple workspaces can keep one of its
saved destinations or stop syncing. You can keep editing while a save runs.
Desktop saves only the choices you confirmed. New changes need another save.

Select **Back** to return to account setup. If a setup error or failed save
blocks that action, Desktop returns to the Cloud introduction.

Choose **Start syncing** to approve the selected folders. If Desktop cannot
confirm a workspace's folders, review the remaining choices and try again.
Desktop does not resubmit folders it has confirmed.

You can select **Done** while Desktop checks the CLI. A green **Ready to
continue** means you can finish without waiting. If the CLI needs repair,
open **Settings > CLI** and select **Repair**. Your folders can still sync.

In **Settings > Sessions**, a discovered Cloud folder can show a local scan
switch next to its sync control. Local-only folders and added search locations
appear in **Session folders**. Changing local scanning leaves saved upload
permissions as they are.

# Desktop sign-in and sync contract

Desktop needs both a device connection from browser sign-in and a saved folder
approval before it can upload sessions. Installing, upgrading, or signing in
does not approve uploads. To set up sync, see [Choose where to keep your
sessions](onboarding.md).

| Client operation | Required access |
| --- | --- |
| Browse local sessions | Local source access. No account required. |
| [Read workspace sessions from the CLI](#read-sessions-from-the-cli) | An active Desktop connection with read access and current workspace permissions. |
| [Upload a session](#destination-and-content-consent) | A matching folder or repository approval, verified source activity, and current upload access to that workspace. |
| [Show a session as synced](#sync-status-in-sessions) | An acceptance receipt for the source in at least one workspace the account can access. |

The device connection is specific to Antiburn. It does not provide a general
OAuth or OpenID Connect service.

## Local analysis and capture

[`antiburn-local`](../../crates/antiburn-local) owns local session discovery,
parsing, and analysis. Its parsed evidence and metrics support local session
views, API-equivalent cost estimates, and Burn Checks. It does not manage
upload consent, saved captures, or uploads.

The separate [`antiburn-cloud-capture`](../../crates/antiburn-cloud-capture)
library prepares bounded native source packages and reconciles uploads through
a host-supplied `Transport`. These packages contain native source streams and
capture metadata, not serialized local evidence, cost estimates, or Check results.
See the [capture contract](capture.md) for source fidelity and transport rules.

Desktop builds with the `cloud` feature use the standalone
[`antiburn-cloud-sync`](../../crates/antiburn-cloud-sync) worker. The worker
discovers and delivers sessions for confirmed folder choices while Desktop
runs, even when onboarding and Settings are closed. Signing in, listing
folders, and granting filesystem access do not approve uploads.

Model-based Burn Checks use their own connection and **Run checks** setting.
They can send selected inputs even when sync is off. Approving a folder does
not authorize these requests. See [data and network requests](../../apps/desktop/README.md#data-and-network-requests)
for the separate controls and input limits.

## Desktop build gate

Workspace access requires the non-default Cargo feature `cloud`. Neither an
environment variable nor the `distribution` feature enables it. The desktop
debug launcher and official release commands select it explicitly. Builds
without it omit account commands, account permissions, and account controls.

The standard debug launchers use a separate app identifier and data directory.
Settings, folder consent, auth state, and retry files remain separate from the
release app. Credentials stay bound to their original service origins.

Desktop reads `AppInfo.cloudEnabled` once per onboarding window. Earlier steps
remain available during the lookup. After Checks or when resuming a saved sync
step, Desktop waits up to five seconds if the lookup is still pending.
A true result opens the sync introduction and setup screens.
A false result, a failure, or a timeout shows the informational screen. Late
replies do not change that screen. **Learn more** opens the public sync page in
the system browser. **Done** opens Sessions. Service configuration and
offline errors do not turn the build feature off.
During setup, **Back** returns to the sync introduction from
sign-in or account setup. Choose **Use locally for now** there to finish
onboarding without source or content consent.

Desktop saves introduction progress separately from the session database.
**Done** can open Sessions while a scan holds the database lock. Workspace
setup waits and retries if another writer has the database. **Start syncing**
saves folder approvals and the completed setup step together. If the save
fails, retry with the same choices. No new uploads start from unsaved choices.

When Rust debug assertions are enabled (`cfg(debug_assertions)`), the issuer
and resource both default to `http://localhost:3000` when neither
`ANTIBURN_CLOUD_ISSUER` nor `ANTIBURN_CLOUD_RESOURCE` is set. The local service
must be running for sign-in to work. Partial or invalid overrides disable
authentication instead of falling back to localhost.

Both variables are build-time canonical origins without a trailing slash. They
must match the service's exact issuer and resource strings. Debug assertions
also permit canonical loopback HTTP service origins. A custom release build
that explicitly enables debug assertions uses the same debug behavior.

Builds with `cloud` but without debug assertions, including official releases, default
both origins to `https://api.antiburn.com` when
neither variable is set. Set both variables to override that default with
canonical HTTPS origins. The resource origin owns the device API routes.

For the **Open dashboard** shortcut in Settings, set the build-time
`ANTIBURN_CLOUD_DASHBOARD` to the dashboard's canonical origin without a
trailing slash. It must use HTTPS, or loopback HTTP in a build with debug
assertions.
**Open dashboard** opens the root of this origin in the system browser.
An invalid or missing dashboard origin hides this shortcut. It does not
change device sign-in.

Users can open invitations in their browser after sign-in. After joining a
workspace, users signed in to a verified Personal workspace can select
**Refresh workspaces** in **Settings > Sessions** to check current access.

The explicit feature command also works for a debug build:

```sh
cd apps/desktop
pnpm tauri dev --features cloud --config src-tauri/tauri.debug.conf.json
```

The build feature does not grant access. The service still controls sign-in.
Capture and upload require the current service capabilities and explicit
ongoing content consent.

## Browser sign-in

The connection opens in the system browser. It uses S256 PKCE and a random
32-byte state. Before browser launch, the client binds an ephemeral port on
literal `127.0.0.1`. Its exact callback URI is
`http://127.0.0.1:<port>/cloud/callback`.

The listener accepts only loopback peers, GET, HTTP/1.1, the exact callback path,
and one Host matching the bound IP and port. It rejects request bodies, Origin,
duplicate Host headers, absolute request targets, encoded path variants,
fragments, unknown query fields, and duplicate query keys. Reads and header size
are bounded. Both state and issuer must match the pending transaction.

A browser can open a connection before it has a request. The listener closes an
idle connection without a reply, so the browser cannot show an old reply for a
later request.

Attempts expire after ten minutes. Cancellation, logout, another connection
attempt, and a process restart invalidate the old attempt. A restarted process
does not restore an ephemeral listener or reuse its verifier.
An OS missing-launcher error before browser handoff clears only that attempt and
permits retry. Other opener errors do not prove that handoff failed.
After an abandoned attempt, start a new sign-in. A missing callback cannot
prove that the service revoked a grant. Check active devices in web settings.

For a new connection, signing in through the browser approves the device. The
browser may first require work email verification and show matching workspace
invitations. The user must complete any required step. The sign-in and setup
pages show the device and permitted actions in a collapsed
**What Desktop can do** note. When the browser is already signed in and no steps
are needed, it returns to Desktop without showing a page. If setup cannot
continue, the user can select **Cancel device setup** to return to Desktop
without connecting.

An access update still needs a choice in the browser. The page shows the
account, new actions, and device, then asks the user to select **Update access**
or **Don't allow**.

The approved scope covers the first-party device connection only. It does not
grant general API-client or third-party authorization.
Token responses bind opaque credentials to an account grant, user,
fixed grant deadline, scope, resource, and issuer. The session
response supplies those same bindings, a nullable display name, a nullable
`avatar_url`, the device label, and the access deadline. Deadlines use RFC 3339
strings. Desktop uses the avatar only for display in onboarding and
**Settings > Sessions**. It accepts HTTPS images on `avatars.githubusercontent.com`
under `/u/` and requests a 128-pixel image. If the field is absent, invalid, or the image fails to load, Desktop
shows the default account icon. The avatar does not affect grant checks.
`GET /v1/devices/grants/current` returns the owner's `user_id` (the same as
`/v1/me` user `id`) and keeps `display_name`. For full device grants, including
existing grants with any action subset, the same response can include these
top-level account fields. Delegated tokens do not get this extension.

- `identities` with optional `github.username`.
- `email` (primary, otherwise pending primary, never secondary), `email_verified`
  and `email_verified_at` (RFC 3339 or null) for that address.
- `desktop_approved` (prior Desktop approval), `time_zone` and `time_zone_unset`.

An explicit null `email` means no address. If profile data is unavailable,
the service can omit the extension. Missing fields mean unknown and do not
invalidate the grant or clear known traits. Older clients ignore the extension.
[Analytics account links](../analytics.md#account-links) use this response
without a new permission, approval, browser credential or profile request.
This does not change folder approvals or workspace access.

Desktop checks each action in the space-delimited `scope` field:

- `capture:write` permits session uploads to workspaces that allow uploads.
- `sessions:list` permits session search and metadata lists.
- `sessions:read` permits reading complete session documents.
- `members:read` permits member lookup where the account has directory access.

The service still checks current workspace access. Unknown action names do
not enable or disable any known action. Desktop checks that the action set,
including any unknown actions, stays the same across refresh.

For a new connection, Desktop requires the token and session bindings to
match before it saves the refresh credential. During refresh it checks the
rotation reply against the saved grant, then saves the replacement proof
before it verifies account and workspace access. A changed grant, account,
scope, or fixed deadline cannot restore the saved connection. Settings checks
the actions supported on this platform. If any are missing, Settings shows one
**Update device access** button, regardless of workspace or role. Onboarding
does not ask for an access update. If all actions are present, Settings shows
no update prompt.
Desktop asks the same account to approve the union of its existing actions and
all required actions. This preserves existing actions, including unknown ones.
If that scope exceeds the service limit, Desktop stops before opening approval.
The CLI uses this same connection. It does not start browser sign-in.
An access update cannot overlap a sign-in or another access update. Once the
pending attempt expires, a new attempt can start.
You can still cancel an access update if Desktop loses the current session.
Desktop keeps the current grant until it verifies and securely saves the
replacement. Desktop stores both refresh proofs in one credential record during
this change.
Desktop commits the replacement generation before trying to revoke the previous
grant. After a restart it uses only the proof for the committed generation. If
both proofs remain, Desktop attempts to revoke the other grant in the background.
A later access update replaces that proof only after the service confirms revocation.
After a rejected refresh or sign-out, Desktop keeps a staged proof in the
credential store until the logout worker tries it. The saved proof cannot sign in.
Desktop can start a fresh sign-in while that work runs.
Denial and failed verification keep the previous grant. Cancellation keeps it
when rollback succeeds. If Desktop cannot confirm rollback, a restart uses
only the grant selected by the committed generation.
An access update does not change folder settings.

Device authentication requests use the configured API origin:

| Request | Proof |
| --- | --- |
| `GET /devices/authorize/account` | `redirect_uri`, `state`, `code_challenge`, `code_challenge_method=S256`, and the display label `device_name`. For an access update, also send the requested `scope` and current `account_id`. |
| `POST /v1/devices/token` | JSON `{grant_type:"authorization_code",code,code_verifier}` or `{grant_type:"refresh_token",refresh_token,next_refresh_token}` |
| `GET /v1/devices/grants/current` | Access bearer |
| `GET /v1/captures/destinations` | Access bearer |
| `POST /v1/devices/grants/current/revoke` | JSON `{refresh_token}` |

Desktop uses the short OS hostname as `device_name`. It omits the domain suffix
and falls back to `Antiburn Desktop` if the name is unavailable or unsuitable.
The label is sent when starting browser sign-in and is saved for that
connection. A rename does not change labels on existing connections.

Token, session, workspace list, and logout requests send no cookies or Origin
header. Token and logout proof does not use a bearer header. The HTTP client
does not follow redirects or automatically resend a request.

Desktop ignores unknown JSON fields in API responses. It still requires
and validates the fields it uses. A legacy workspace-scoped grant is not an
account grant. Desktop rejects an account session response that contains
`workspace_id` or `workspace`, including a null value. On token responses,
Desktop reads these claims so it can revoke a bounded refresh proof, but it
rejects the grant before using the access token. Desktop gets destinations
from the eligible workspace list.

The workspace list returns `{workspaces:[{workspace_id,name,type,membership_generation,identities}]}`.
Each `workspace_id` is a UUID string and `type` is `personal` or `team`.
`membership_generation` is an opaque string for Team and `null` for Personal.
`identities` lists verified identities. Each entry has `provider`, `authority`,
a stable string `subject`, and provider-specific `metadata`. A GitHub
organization has this shape:

```json
{
  "provider": "github",
  "authority": "https://github.com",
  "subject": "42",
  "metadata": { "kind": "organization", "login": "example-org" }
}
```

Desktop ignores unknown providers and GitHub kinds. It uses the organization
only when a Team lists exactly one GitHub organization entry and that entry is
valid. Missing, invalid, or ambiguous organization metadata leaves the
workspace available without a suggestion. Personal has an empty array.
The identities do not affect workspace access or folder consent.
Desktop verifies that the list includes the signed-in account's Personal
workspace. **Continue to folders** checks destinations for the same account
and grant before it opens the editor. **Refresh workspaces** in
**Settings > Sessions** uses the same list request. These actions do not issue
a grant or change consent. Desktop checks current access again when it saves
folder choices.
A workspace list response of `401` clears cached access so Desktop can
refresh the saved grant. The same rule applies to an upload API or a
CLI token request that rejects the current device bearer with `401`. A late
response for an older token cannot clear newer access. A `403` tells the user
that workspace access is denied without changing the connection. Neither
response grants upload permission. An open folder editor retries a temporary
workspace or upload availability check failure. It keeps unsaved choices
during a disconnect and resumes editing only when the same grant returns.
Saves still require a fresh authority check.

One device connection covers Personal and current or future Teams where the
account can upload. Connecting does not turn on uploads or approve a folder. Each
capture names its exact workspace and sends the saved membership generation for
Team or `null` for Personal. A missing or stale Team permission does not fall
back to Personal. An old workspace grant does not become an account grant.
Sign in again to use the account flow. Old refresh proof can only sign out the
grant it belongs to.

### Return to Desktop

The loopback page reports only the browser step. It shows an approved sign-in,
a cancelled request, or a return link that does not match the pending attempt.
It reports a cancelled request after **Cancel device setup** or **Don't allow**.
For an access update, the page names the access update instead of sign-in.
When it receives a valid authorization code, it says that Desktop is signing the
user in or saving the new access. It asks the user to return to the app.
The user does not select anything else.
A link that does not match leaves the attempt pending. The page asks the user to
cancel the attempt in the app, then start again.
The page never says that the device is connected or that access changed.
An approved result runs one fixed script, allowed by its hash, for decoration.
The script does not read the page address. Other results allow no script.
Desktop confirms sign-in only after it exchanges the code, verifies the
connection, and saves the refresh credential in the OS credential store.
Desktop uses the workspace list, not the browser return, to determine eligible
destinations.

### Open sign-in from a link

`antiburn://sign-in` opens the screen where the user can sign in. It is the only
link that Desktop accepts. If setup is unfinished, the link opens setup at the
current step. Otherwise it opens the account control in **Settings > Sessions**.

The link only navigates. It never starts sign-in, a scan, or an upload, so a
website cannot start a device approval. It does not carry an approval result:
browser approval still returns through the loopback callback. An existing
sign-in or a pending approval continues.

Desktop accepts that exact route, with an optional final slash. It ignores
other routes, parameters, fragments, user information, ports, and more path
parts. An ignored link opens no window, unless it also started the app. Logs
do not contain the link. A link that arrives during startup waits until
Desktop is ready. A link opens only its own screen, not the main window too.

| Build | Scheme |
| --- | --- |
| Release | `antiburn` |
| Debug bundle | `antiburn-debug` |
| Memory probe | None |

The `antiburn` scheme and the `sign-in` route are a permanent public format. Other
apps and websites can depend on them. Do not rename or remove them, and do not
change what the link does. The debug scheme is for development only.

The operating system reads the scheme from an installed app, or from an app
bundle on macOS. An unbundled `pnpm dev` run and an AppImage without desktop
integration do not register it. Open **Settings > Sessions** in those builds. A
build without the `cloud` feature has no account control, so the link opens only
the Sessions page.

## Credential and logout safety

### Read sessions from the CLI

Keep Desktop running and signed in to read workspace sessions with the CLI.
The CLI needs the `cloud` feature and a device connection with read access.
Desktop handles sign-in and refresh. It requests a read-only token with `POST
/v1/devices/grants/current/token`. It sends the device bearer and a JSON body
with a nonempty `scope`. For session commands it requests `sessions:list
sessions:read`. Member lookup requests only `members:read`. A name or
verified email lookup requires directory access. The CLI resolves the
selector to one user ID before it queries sessions. If lookup fails, the
query stops. An exact author ID does not require a directory lookup. Desktop checks
that the response contains a distinct access token and exactly the requested
actions. It sends no cookies or `Origin` header.
The read token cannot upload or claim membership. It expires with the original
access token, within 15 minutes, and has no refresh token.

Desktop sends only the read token to the CLI. It uses a local named pipe on
Windows and a Unix domain socket on macOS and Linux. Both check that the
client runs as the same OS user as Desktop. This check cannot distinguish
processes that run as that user. Desktop does not store the read token or
give the CLI a refresh credential. If it cannot get a read token, it never
substitutes the device bearer.

`search` and `get` default to the configured workspace or Personal.
`members`, `list`, and `costs` require an explicit workspace ID.
The service checks current workspace and session permissions on every
search and document read. It uses the workspace session API, not a device-only
or CLI-only endpoint. If the device grant lacks an action needed by the command, the CLI gives this
instruction: Open Antiburn Desktop Settings, choose **Update device access**,
then retry. Cancel or retry without signing out. A grant update does not change
folder selections or workspace roles.

| Request | Required scope | Response |
| --- | --- | --- |
| `GET /v1/me/workspaces` | `sessions:list` and `sessions:read` | Readable workspace IDs, display names, kinds, and page cursors |
| `POST /v1/workspaces/{workspace_id}/members/search` | `members:read` | Active user IDs, display names, and page cursors for an authorized Team owner or admin |
| `GET /v1/workspaces/{workspace_id}/sessions` | `sessions:list` and `sessions:read` | Readable sessions, including children, with optional totals for all matches |
| `POST /v1/workspaces/{workspace_id}/sessions/search` with JSON filters and paging | `sessions:list` and `sessions:read` | Session metadata with `items` and `page.next_cursor` |
| `GET /v1/workspaces/{workspace_id}/sessions/{session_id}/document` | `sessions:read` | Session content with its revision, message view, and paging information |
| `GET /v1/workspaces/{workspace_id}/costs` | `sessions:read` | API-equivalent estimates for a Personal owner or Team owner or admin |

Send the access token as `Authorization: Bearer <token>`. The default
`message_view=conversation` omits setup text and bulk tool payloads. Use
`message_view=original` for the authorized public projection. Neither view
returns native provider bytes. On continuation, send the opaque cursor for
the same workspace and session. Omit the initial revision, target, and view
selectors from the HTTP request. The CLI verifies the returned `message_view`
on every page. An older publication can return `stale: true`.
See the [CLI guide](../../apps/cli/README.md#list-search-and-read-cloud-sessions)
for filters, paging, and revision checks.

### Device credentials

Opaque access tokens expire after at most 15 minutes. The app and CLI keep
them in memory. The OS keyring stores rotating refresh tokens on macOS and
Linux. On Windows, Desktop stores a DPAPI-encrypted file bound to the current
Windows user. There is no plaintext or database fallback. The connection has a
fixed one-year deadline. Refresh does not extend that deadline.

Desktop limits synchronous work for the service before it enters Tokio's blocking pool.
Workspace and folder reads can run while a save or scan is in progress.
Credential changes and folder policy writes keep their required order.
Sign-out and browser cancellation invalidate the earlier account or browser
generation before waiting for cleanup. A request that has lost its account or
browser attempt cannot replace newer state. Desktop initializes the local
workspace tables before the first operation that needs them.
A database failure does not prevent local sign-out.

Loopback accept, read, write, cancellation polling, and expiry use Tokio async I/O
outside the controller mutex and blocking-work permit. The existing HTTP transport
remains synchronous with a 15-second timeout per request. Auth requests run on bounded blocking workers. Cancellation releases the caller
without waiting for HTTP. A worker that receives a late exchange reply can revoke
the obsolete proof, but cannot change local state. Access updates and sign-out
also send revocations outside the engine lock.

Desktop stores `cloud/auth/state.json` under its platform app-data directory.
On macOS the directory is `~/Library/Application Support/ai.antiburn.desktop`.
The profile lock `cloud/auth/owner.lock` has a stable name across versions.
The state file contains `version`, `generation` and `state`. Missing state means
signed out. Desktop rejects an unknown version and keeps its contents intact.
Desktop binds the versioned credential to the profile, issuer and resource.
Windows checks the old Credential Manager entry only when the protected file is
absent and that profile has not closed legacy lookup. Under the profile lock,
Desktop saves the protected copy, closes legacy lookup, then removes the old
entry. It records completed cleanup before it can use the proof. A failed
protected save keeps the old entry available. If cleanup is interrupted, the
next read of the protected file retries it. Legacy lookup stays closed even
when the protected file is later absent. Sign-out completes any pending legacy
cleanup before deleting the protected file.
Only the credential for the committed active generation can restore access.
If Desktop stops after saving the first credential but before committing active
state, restart closes that pending generation and cleans up its proof.

When the account requires sign-in again, the main window shows **Sign in**
beside **Settings**. Select **Sign in** to sign in with GitHub in your browser.
Select **Cancel sign-in** to stop waiting. After sign-in, the sidebar briefly
shows **Signed in**. If sign-in fails, Desktop opens
**Settings > Sessions** for recovery. Temporary reconnects do not show this button.
Desktop logs can identify the failed refresh step, the type of failure,
the HTTP status when available, and elapsed milliseconds. They also identify
the step that stops sign-in before the browser opens.

Before it sends a refresh, Desktop writes auth state. If that write fails,
Desktop sends nothing and keeps the saved proof for a later attempt.

Desktop chooses the next refresh proof. It generates 32 random bytes, encodes
them as unpadded base64url, and saves the result beside the current proof in
the OS credential store. It then sends both as `refresh_token` and
`next_refresh_token`. If Desktop cannot read the credential or save the next
proof, it sends nothing and tries again after a delay.

A lost reply, a timeout, or an HTTP error such as `429` or `503` does not show
whether the service used the proof. Desktop stops service reads and uploads,
then sends the identical pair again after a delay. It also does this after a
restart. If the service did not process the first request, it rotates the proof.
If it did, it returns a new access token for the same successor. There is no
local time limit, because a computer can sleep for hours. Desktop never sends a
saved proof with a different successor. Any other token request with a spent
proof revokes the grant. Sign-out can still use a spent proof to revoke its own
grant. A rejected pair, a malformed success reply, or a reply with a different
successor requires sign-in. Desktop never sends a browser approval code a
second time.

An app version without this behavior cannot read a credential while a next
proof is pending. That version also cannot start a new sign-in, and its
sign-out cannot revoke the grant. To recover, open a version with this behavior
and let it complete the refresh. The saved format is then unchanged, and the
older version can read it. To revoke the grant instead, check active devices in
web settings. When Desktop
closes a connection, such as after a rejected refresh or sign-out, it also tries
to remove the next proof.

When Desktop gets a matching rotation reply, one write replaces the previous
proof with the new proof in the OS credential store. If that write fails or
Desktop stops first, the saved pair remains and Desktop sends it again. A
temporary failure during account or workspace verification keeps the saved
proof. It does not permit service reads or uploads with the new access token.
Desktop retries verification in the background with
increasing delays of up to five minutes. A valid `Retry-After` can extend the
delay. Desktop saves the retry schedule for the current grant. **Check again** can shorten a local delay
once, but cannot override a server deadline. If Desktop restarts
or the unverified access token expires, it uses only the saved successor on
the next exchange. A rejected account proof or a verified identity mismatch
closes the grant. A workspace denial alone does not revoke the account.
Settings and the CLI distinguish temporary unavailability from a requirement
to sign in again.

Sign-out stops local access, browser callbacks, new uploads and CLI token
requests. Desktop commits a new signed-out generation before removing local
proof. If both the state write and credential removal fail, Desktop reports a
storage failure. A credential that remains in storage cannot restore access
after a successful commit. On startup or repeated sign-out, Desktop uses the
closed generation to identify and remove that exact credential when the store
is available. A newer credential stays intact. If state is missing or damaged,
explicit sign-out uses the credential for this profile, issuer, and resource to
identify the generation to close. An unknown state version still blocks cleanup.
Desktop tries to revoke available proofs at their original service. Offline
sign-out cannot confirm revocation. Check active devices in web settings to
revoke a grant. No remote response or local reset is required to reconnect.

Callback URLs, codes, tokens, PKCE material, and raw provider errors do not enter
renderer events, logs, or analytics. Identity and folder paths do not enter
analytics. Logout, auth failure, and cancellation do not delete, rebuild, or
retarget saved capture bytes.

## Destination and content consent

Onboarding and **Settings > Sessions** use the same folder editor. The editor
starts with folders you have added or approved in this editor. Use **Add folder**
to choose a project directory, or **Add** next to a suggestion. Choose Personal
or an eligible Team. A suggestion, a workspace badge, or an operating system
access grant gives no upload permission.

In onboarding, **Start syncing** saves the reviewed selections, dated approvals,
and account-bound confirmation in one transaction. A lost reply can restore
that confirmation without another approval. **Back** returns to account setup
and keeps the unapproved draft in memory for the current device grant. If
Desktop cannot return to account setup, **Back** opens the sync introduction.
When onboarding asks to confirm a switch away from a parent folder's workspace,
the user can select **Don’t ask again for this workspace** for a Personal or
team destination. A confirmed edit remembers the destination workspace ID with
the in-memory draft. A change that also moves subfolders using the current
folder's workspace still requires confirmation. The preference survives Back
and return to the same draft and ends when that draft closes or setup completes.
In Settings, review each addition before **Add and sync**. The dialog lists
identified subfolders and keeps existing workspace choices. Changing the parent
updates only folders following it. Switching a subfolder away from its parent
shows an inline choice. **Keep** or Escape dismisses it. **Change workspace**
edits only the review. The final action stays disabled until the choice is resolved.
**Don’t ask again for this workspace** skips later prompts for that destination
within this review unless the change also moves inherited subfolders. Canceling
the prompt keeps the previous choice. Closing the review clears the preference.
Cancel discards the draft. Final confirmation saves
the selection and approvals together. Previously approved sessions can continue
syncing during review. With uploads paused, **Add folder** keeps them paused.
Confirm a workspace change, removal, or renewed approval in its own dialog. The editor stays
open after a save. If saved choices changed in another window, use **Reload
saved folders** before trying again.

An added parent can include known subfolders. Review the nested list before
confirmation. A reviewed subfolder can inherit its parent's workspace, use a
different workspace, or stay local. When adding a parent above an existing
selection, Desktop shows which subfolders keep their choices. When removing a
parent, the editor can offer to keep its subfolders with their current
workspaces or remove them all. Folders that appear on later catalog pages do
not gain approval through inheritance alone.

Desktop checks the selection revision, account, grant, workspace access, and
folder identity before it commits the choices and upload policy together. It
keeps the account, issuer, resource, destination, and exact provider source
scopes from the verified inventory with each approval. Team approval also
binds the current membership generation. Missing access blocks the affected
work. Desktop never routes it to Personal instead. A move revokes the old
assignment and can approve a new one. It does not move or delete sessions
already in the previous workspace.

Desktop does not import earlier prerelease folder selections or one-time
capture requests into this editor. Add and approve the folders again. Earlier
consent cannot authorize the current worker. This does not require a new
browser connection when the saved grant still meets the account checks.

A match permits the full session, including messages, private thinking, tool
calls and results, and session metadata. These can contain secrets or private
file text from outside the approved folder. OpenCode V2 can also include
proved session-owned content stored in the database, including native blobs.
External attachments, arbitrary linked files, and URL downloads stay outside
capture. Local scanning and model-based Checks use separate controls.

### Project suggestions and worktrees

The work folder catalog uses `GHQ_ROOT` when set. Otherwise, it reads local
Git config for `ghq.root` values. It skips symlinked config files and Git
includes because they can point outside the checked locations. The crawl
reports an incomplete result when it skips these sources. You can set
`GHQ_ROOT` to the ghq root paths or choose a folder directly.

The folder catalog checks local work locations in bounded pages. Desktop
suggests a parent when it verifies a Git working tree in one of the parent's
immediate children. A project can qualify before it has indexed sessions.
Use **Add folder** to choose a repo, an empty folder, or a folder without Git.
On macOS, automatic suggestions omit protected folders even after the app
gets access. Use the picker to start access review for a protected folder.
Filesystem access does not authorize uploads.

The editor lists one primary checkout per verified fetch origin, even when
checkouts use different Git common directories. It prefers a folder whose name
exactly matches the fetch repository name, then the oldest checkout when that
age is known. The linked worktree count adds verified registrations once per
Git common directory. A clone itself does not add to the count. A standalone
choice or a checkout with a separate saved workspace keeps its own row.
Changing the primary checkout's workspace does not split inherited clones or
linked worktrees into separate rows. Confirming the move removes redundant
inherited approvals for those checkouts. Separate folder choices keep their
own approvals.
Onboarding and Settings keep displayed groups in place while Desktop checks
new checkout suggestions.

Approving the primary checkout adds its verified fetch `origin` to the
approved repositories for that workspace. A hidden worktree needs no separate
folder approval. It can match the repository rule if Desktop verifies the same
fetch origin and the recorded working directory belongs to that checkout.
The display group and count give no upload permission.
Desktop checks the checkout identity and fetch origin again before dispatch.
The identity includes the authority and complete repository path.
The verifier keeps the transport when it cannot prove two URL forms are
equivalent. A repository name, a push URL, or a fork's `upstream` does not
prove the same origin. A checkout without a verified origin has only its
exact-folder approval.

Folder approval follows the canonical folder path. Restarting the computer or
recreating a folder at that path keeps its saved choice, including an exclusion.
Moving a folder does not transfer approval to the new path. Desktop checks
access again before it uses a saved location. For a recorded path,
the nearest reviewed folder in the proved ancestry controls the match. A
reviewed exclusion or blocked folder does not fall through to a parent rule.
A path match cannot cross an unreviewed checkout boundary. Provider databases
and the private upload directory still have separate replacement checks.
Desktop identifies each provider store by account, provider, location, volume
and file replacement evidence. It checks macOS volume UUIDs, Windows volume
GUIDs and Linux filesystem UUIDs or filesystem IDs. A mounted device number
does not identify a new store. A changed volume identifier needs verification.
If volume evidence is missing, Desktop can still check an existing, unmigrated
approval against its original identity. It cannot assign a new portable identity.

On upgrade, an exact match to a previous approval keeps its original upload
ID. Desktop saves that association before using it. It does not rewrite the
approval date, pending requests or receipts. If the original device number
changed before migration, Desktop can recover it on macOS for stores on the
same volume as the saved upload directory. An unproved match cannot inherit
an approval.

An expanded folder or a folder without child rows counts sessions that touched
that exact folder. A collapsed parent includes all descendants, even when the
catalog has no row for them. A session counts once per result. Counts use the
source-recorded working folder and confirmed local changes where the provider
records them. They use verified session activity in the rolling 30-day window.
Counts do not authorize uploads or estimate the upload queue.

### Source access and discovery limits

The worker reads supported provider sources in bounded pages. It checks the
provider's own identity, activity, and working-directory (CWD) evidence.
Provider storage paths, encoded Claude directory names, parent or fork links,
and generic tool paths give no project permission. Each child or fork is a
separate source. OpenCode support follows the structural [V2 source
contract](opencode.md). V1 and unsafe or unsupported stores cannot upload.

Desktop lists up to 64 stores per page and keeps the directory open for the
next page. There is no fixed total. After a restart, Desktop lists the stores
again and skips stores that finished in the interrupted round. It matches
store identities because directory order can change. If a page takes eight
seconds, Desktop finishes the current read and resumes at the next entry.
If a single store identity check takes eight seconds, Desktop reports a
source access gap and continues with other approved stores. It waits for
a later check before adding new stores to the folder rules.

Desktop waits up to 24 seconds for setup or any one page, including time
waiting for the worker. If a system call stalls for longer, Desktop stops
waiting and reports an access gap. The worker stays busy until the call
returns. A later check starts a fresh listing.

Claude Code can create a project store after you approve a folder. Desktop
checks the store identity, saved folder, account and workspace access before
it adds that store to the existing folder rules. This keeps the approval date.
Each session still needs its own activity and project evidence. A replacement
at a known project location needs explicit approval. Desktop adds a new
store only when the folder already has an approved store in the same Claude
projects directory. On upgrade, Desktop must match the saved store IDs to
the current inventory. If a match is missing, Desktop reports a source access
gap and leaves the new store unapproved.

Discovery can finish while uploads continue. A failed store does not make
Desktop repeat completed stores on every retry. Unreadable and unsupported
stores wait for the next check. Desktop checks again within five minutes
after a pass. Local edits can start a check after 30 seconds. A folder edit
or manual request can start one immediately.

For Claude Code, OpenCode V2, Codex, and Cursor, the worker uses proved
source-owned CWD evidence. For example, bounded Claude records can prove CWD
changes during a session. A Claude record above 8 MiB can leave the scan
incomplete. OpenCode's current recorded directory does not prove a complete
history of CWD changes. See the [source rules](capture.md#project-folder-selection).

Pi can match its owned CWD or the worker's [pinned Pi routing
evidence](capture.md#pinned-pi-routing). A supported journal can prove the
observed fetch `origin`, an explicit repository fetch target, or a GitHub
pull request whose successful `gh pr view` result returns the exact requested
URL. The worker checks that evidence again on the pinned file before export.
Text links alone do not qualify. Recorded writes and edits do not prove the
historical directory identity, so the worker does not upload on that evidence
alone.

### Activity and backfill

Each new approval includes verified activity from the 30 days before its
approval time, including the exact lower boundary. It also includes verified
activity at approval and later. The cutoff is 30 times 24 hours before the
approval time. The cutoff stays fixed for an unchanged approval, including
when discovery resumes after the device was offline. Moving a folder to a
different workspace requires a new approval with its own cutoff.

The worker uses the provider's proved owned activity timestamp. A filesystem
timestamp or a metadata-only change does not establish session activity.
Missing, invalid, or future-dated activity cannot qualify. An unchanged reread
does not make a future-dated event valid. The 30-day backfill cutoff is
separate from the editor's rolling local count and the Sessions date filter.

Several matching routes in one workspace do not add deliveries. An eligible
[title change or checkout review](capture.md#standalone-sync-worker) can
update the same session without changing its activity date.
A blocked workspace does not redirect or stop a delivery whose
own approval and access still hold.

### Capture limits

Before enabling sync or making a capture, Desktop reads
`GET /v1/captures/capabilities`. It sends only formats in the response: `ClaudeJsonl`,
`OpenCodeSqliteV2`, `CodexJsonl`, `PiJsonl`, `CursorCliAgentJsonl`, or
`CursorIdeComposer`. `max_expanded_bytes` limits the **whole capture** before
gzip. The worker caps this bound at 1 GB (1,000,000,000 bytes) and also applies
its local source and spool limits. The whole capture includes the transcript
or native-row stream, any Claude companion, and the generated metadata. All
workspaces share the same disk spool.

The advertised limit must exceed 131,072 bytes and must not exceed the protocol
maximum of 1 GiB (1,073,741,824 bytes). The chunk size stays at 8 MiB.
The worker uses the capture library's 512 MiB source default, or the smaller
advertised limit. Missing support blocks new capture and keeps saved bytes intact.

### Background sync and saved bytes

**Start syncing** finishes the folder step after Desktop saves the selection.
It does not wait for discovery, transfer, or service acceptance. **Done** is
available while sync continues. Onboarding waits for Sessions to open before
closing its window. **Sync now** in Settings requests a new check for the current
approvals when sync is idle. It does not start another check while a sync is
active. The request does not approve folders or clear a device pause.

The upload switch in **Settings > Sessions** pauses or resumes uploads for the
signed-in account's destinations on this device. It is available after folder
approval. The setting survives restart. A folder change does not clear a pause.
Pause, sign-out, and consent changes stop new work covered by that change.
They cannot undo a request that has already started.

Saved captures keep their original account, service, workspace, source
version, capture ID, request, and bytes. A retry needs a surviving approval
that originally qualified that delivery. Temporary access loss holds the
delivery. New approval cannot revive a revoked capture. A revoked capture can
reconcile the old request with the service; it cannot send new content.
Desktop checks current exclusions for the selected transcript and its
required companion files before sending content, including saved parts.
Losing access does not prevent a status check or cancellation.

If the service explicitly refuses a status or cancellation request with
`invalid_capture` and `retryable: false`, Desktop keeps the saved upload and
stops repeating that request across restarts. The refusal does not prove
whether Cloud accepted the upload. Use **Sync now** to retry after correcting
the problem. Desktop still checks the original account, destination and
current permission. A pending cancellation keeps the saved bytes until a
confirmed cancellation or a verified acceptance.

If a reinstall removes the saved upload data, sign in and approve the folders
again. When Cloud supports [capture lookup](capture.md#check-acceptance-after-reinstall),
Desktop checks approved sessions in batches before export. It checks a page
of visible OpenCode sessions first. A verified match restores sync status
without counting a new upload. A prior upload under another store ID cannot
prove acceptance after the local mapping is lost. Desktop can prepare a new
capture from a source that is still available.
It retries if the service still has a reservation for an earlier upload of that
session.
An accepted session does not depend on the saved upload data.

Desktop sends capture requests to the configured resource origin. The
[capture routes](capture.md#desktop-http-routes) define request and response
bindings. Desktop sends saved gzip bodies only to validated, short-lived
upload locations, without the API bearer or cookies. It keeps signed URLs
out of saved state, renderer status, and diagnostics. A debug loopback API
can sign an HTTP upload URL for a separate loopback storage service.

The worker saves verified integrity acceptance and terminal state before
releasing its spool bytes. HTTP 202, an operation ID, a successful PUT, and a
transfer receipt do not prove acceptance. If a request may have reached the service,
the worker keeps its bytes until it has the required proof to finish the old
request. Confirmed cancellation releases an unaccepted capture. It does not
delete a provider file or a published workspace session. See the
[capture contract](capture.md) for recovery when a reservation or plan reply
is lost.

### Sync progress

Settings reads progress below the upload switch. The status read uses the
current queue and worker. It does not read folders or refresh workspaces.
Folder row counts do not contribute to these measurements.

| Measurement | Meaning |
| --- | --- |
| **Sessions uploaded** | Distinct source sessions that finish during this sync. A session needs a new acceptance receipt and no remaining delivery for the routes Desktop found. Previously accepted sessions, retries, and cancellations do not add to this count. |
| **Sessions left** | Distinct source sessions with at least one owed delivery. A child with its own source identity counts separately. |
| **Uploads left** | Owed deliveries by source version and workspace. One session can owe two uploads to two workspaces. A retry of the same capture does not add another upload. |
| **Uploading** | Distinct source sessions with at least one owed delivery whose upload body has started sending. |
| **Bytes left** | Required compressed bytes minus current, confirmed part bytes. An exact total requires a current plan for every owed delivery and complete discovery. Reused bytes and expired receipts do not count as confirmed transfer. |

During discovery, a known session count is a lower bound. Access, source, or
activity gaps cannot produce an exact total or **Up to date**. Settings shows
**Up to date** only after discovery and routing finish without gaps under the
current grant and saved folder choices, and the queue owes no deliveries.
Settings shows **More sessions to check** while discovery is pending.
If evidence is incomplete, Settings shows **Some sessions could not be
checked**. **Check complete** can appear when only activity dates are unknown.
If Desktop cannot read a store, the idle status says **Will check again**. A
failed delivery backs off while other ready deliveries can proceed. Settings
shows the number of sessions still owed during this work. Routine preparation
and scheduled retries do not replace the count.
**Sync now** reports the result of that check, separate from later queue
progress. While an automatic or manual sync is active, the button reads
**Syncing..** and is disabled. Scheduled retry delays alone do not keep it
disabled. The button is also disabled until Desktop knows the activity state.

The status stays on one line beside the button. It reports progress in
sentence case:

`42 sessions uploaded · at least 317 left · at least 8 MB remaining`

The full text remains available on hover and keyboard focus. File-read details
appear in the manual check result below the line. Desktop waits two seconds
before showing a new byte measurement and removes it when the value becomes
unknown or reaches zero. The session counts stay visible across those changes.

A session stays in the remaining count until the service confirms its uploads, even
if no bytes remain to send. Desktop can count confirmed uploads while it
checks other folders. The worker keeps the count when the sync finishes.
Opening or closing Settings does not reset it.
Accepted, canceled, excluded, and revoked deliveries are out of the owed
counts, even if the worker keeps an old request to reconcile it. **Uploading**
requires a part request that has started sending its body.

### Sync status in Sessions

The main-window Sessions list checks acceptance receipts for loaded local session
identities in bounded batches with a current sign-in. Desktop binds each eligible
local session and its provider source locator during authorized discovery,
including when a matching receipt already exists. Receipts without a verified
binding remain unknown until discovery proves that binding. The folder-sync
worker records the binding before it routes the observed source version.
If a provider reuses a local session identity, acceptance of a capture bound
to the new local source can establish Synced status for that source. A provider's
own cloud session origin does not establish sync status in Antiburn.

Synced requires durable acceptance in at least one workspace the current account
can access on the current service. A suppressed or deleted copy supplies no
acceptance evidence. Multiple workspaces contribute at most one result per
local session. An active transfer or finalization can show the upload glyph
before a first acceptance or while sending a later version. The first upload
remains Local only until acceptance. Later uploads preserve Synced membership
when an earlier accepted copy remains accessible. Queued, paused, deferred,
and failed jobs supply no active upload evidence. Unknown status appears under
All sessions and has no membership in the two narrower choices. The sync
tooltip names the active upload destination or the accessible workspaces with
accepted copies. Workspace display names do not establish copy acceptance or
workspace access. For an active upload, the tooltip uses "Syncing to your
Personal workspace" or "Syncing to Team workspace:" with the team name on the
next line. For an accepted copy, it uses "Synced to your Personal workspace"
or "Synced to Team workspace:" with the team name on the next line.

Sync changes refresh the loaded rows and contextual counts in place. The
account, service, and local source revisions qualify each reply. Desktop shows
verified batches as they finish and clears stale evidence from failed batches.
Pending reads and failures carry separate list feedback from
a settled result with no matches. Users can look for older matches when a sync
status check fails for loaded rows. While Sessions is visible, Desktop checks
Team access for loaded rows about every 30 seconds even if uploads are paused.
Adjacent batches can reuse the result of a successful Team access check or a
connectivity failure for up to five seconds under the same account and grant.

During a connectivity failure, Sessions keeps Synced status from a matching
receipt with a valid saved sign-in for the same account and service. A Personal
copy uses the Personal workspace bound to that sign-in. A Team copy also needs
saved access proof from a validated workspace list. Desktop saves that proof
and the last verified workspace names across restarts. Older proof without a
name uses a generic Team workspace label until a validated list supplies a name.
A new list that omits a Team, or a confirmed access denial, removes that proof
and its name. If the workspace-list write fails, a durable recheck marker
prevents reuse of the previously saved Team proof after restart. A timeout
leaves the last verified proof in place. A Team
receipt without saved access proof remains Unknown offline, and known deletion
or suppression removes the copy from Synced. A sign-out, account or service
change, expired grant, or required sign-in ends receipt display for that scope.
Permission to display a receipt never authorizes uploads or other API requests.

### Local tools status

In release and debug builds with `cloud`, completion reads `get_local_tools_status`
and observes `local-tools:changed`. Both report the
[CLI installation status](../cli-installation.md#onboarding-status).
Onboarding tries to attach the listener first. It still reads the status if it
cannot attach the listener. Without a listener, onboarding checks the CLI
again when the user returns to the completion window. It ignores older
revisions and late replies after the observer closes. A read error does not
replace a confirmed result.

A green **CLI installed** means Desktop verified the installed executable.
A separate skill conflict or terminal PATH issue does not remove that check.
When Desktop cannot verify the status, the green **Ready to continue** means
the user can finish onboarding. It makes no claim about the installation.
Only a confirmed CLI problem points to **Repair** in **Settings > Agents > CLI**.
Tool status does not block **Done**, folder discovery, or upload consent.

## Validation

Desktop checks use synthetic sessions, in-memory keyrings, temporary state files,
separate test processes, and loopback sockets. They must cover PKCE, callback
guards, generation fences, restart, uncertain refresh, keyring failure, fixed
deadlines, logout, and cross-process locking. Folder and worker checks cover
reviewed selection, dated consent, route evidence, pause and revocation,
retained bytes, and receipt-based progress. Use synthetic provider sources and
credentials.

Synthetic service-transport HTTP tests run only with debug assertions enabled.
General workspace tests remain enabled in every test profile. These mocks do not
prove a live service connection.

The Desktop backend loopback test saves a folder policy, reads provider-owned
activity and requires eight integrity receipts in one workspace. See the
[receipt cases](capture.md#verify-receipts). Check source access, receipts,
and same-user CLI connections on Windows, macOS, and Linux. CI also runs the
standalone worker receipt test on Windows. Loopback tests use
synthetic credentials and do not prove hosted or packaged Desktop delivery.

Run desktop Rust formatting, Clippy, and focused Nextest checks with `--features cloud`.
Run `cargo nextest run --release --features cloud -E 'test(cloud_auth)'` in
`apps/desktop/src-tauri` after building the frontend to check release origins.
Also check the ordinary build with `--no-default-features`. Frontend checks cover
workspace stores, consent, ordinary-build entry-point exclusion, and searchable
Settings controls. System-browser and OS-keyring acceptance on each supported
platform remains separate from synthetic checks.

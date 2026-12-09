# Cloud desktop contract

Antiburn Cloud is waitlisted. [Sign up for the waiting list](https://antiburn.com/cloud/).
Standard public builds keep Cloud disabled. This contract covers opt-in
Cloud-enabled development builds, not production availability.

Development builds use a browser-approved device connection, not a general
OAuth or OpenID Connect service. Builds without the `cloud` feature omit Cloud
account commands, account permissions, the callback scheme, and account controls.
Their Cloud onboarding step links to the public waitlist. Local sessions and
Checks do not need Cloud.

## Local analysis and Cloud capture

[`antiburn-local`](../../crates/antiburn-local) owns local session discovery,
parsing, and analysis. Its parsed evidence and metrics support local session
views, API-equivalent cost estimates, and Burn Checks. It does not own Cloud
consent, capture spools, or uploads.

The separate [`antiburn-cloud-capture`](../../crates/antiburn-cloud-capture)
library prepares bounded native source packages and reconciles uploads through
a host-supplied `Transport`. These packages contain native source streams and
capture metadata, not serialized local evidence, cost estimates, or Check results.
See the [capture contract](capture.md) for source fidelity and transport rules.

On supported Unix platforms, Desktop can capture and upload supported native
sessions after you enable upload for a folder. Enabling a folder is the upload
decision. There is no second content prompt. Workspace sign-in and browser
approval are separate and do not enable folders. A desktop scheduler runs
independently of onboarding or Settings. Discovery does not start it.

Local analysis needs no Cloud account or content consent. Model-based Burn Checks
use their own configured connection and **Run checks** setting. They can send
selected inputs when Cloud is disabled; Cloud content consent does not authorize
these provider requests. See [data and network requests](../../apps/desktop/README.md#data-and-network-requests)
for the separate controls and input limits.

## Desktop build gate

Cloud requires the explicit, non-default Cargo feature `cloud`. Neither an
environment variable nor the `distribution` feature enables it. The standard
desktop debug launcher selects it explicitly. Production build commands do not.

The standard debug launchers use a separate app identifier and data directory.
Settings, folder consent, auth state, and retry files remain
separate from the release app. Source selections can be reused within one profile;
this does not move credentials between service origins.

Desktop reads `AppInfo.cloudEnabled` once per onboarding window. Earlier steps
remain available during the lookup. After Checks or when resuming a saved Cloud
step, Desktop waits up to five seconds if the lookup is still pending.
A true result makes the Cloud teaching and setup screens available.
A false result, a failure, or a timeout shows the informational screen. Late
replies do not change that screen. **Learn more** opens the public Cloud page in
the system browser. **Done** opens Sessions. Service configuration, offline
errors, and unsupported capture platforms do not turn the build feature off.
Cloud setup always permits local completion without source or content consent.

When Rust debug assertions are enabled (`cfg(debug_assertions)`), the issuer
and resource both default to `http://localhost:3000` when neither
`ANTIBURN_CLOUD_ISSUER` nor `ANTIBURN_CLOUD_RESOURCE` is set. The local service
must be running for sign-in to work. Partial or invalid overrides disable
authentication instead of falling back to localhost.

Both variables are build-time canonical origins without a trailing slash. They
must match the service's exact issuer and resource strings. Debug assertions
also permit canonical loopback HTTP service origins. A custom release build
that explicitly enables debug assertions uses the same debug behavior.

Standard release builds keep Cloud disabled. Manually enabling `cloud` without
debug assertions defaults both origins to `https://api.antiburn.com` when
neither variable is set. Set both variables to override that default with
canonical HTTPS origins. The resource origin owns the device API routes.

For the **Open Cloud dashboard** shortcut in Settings, set the build-time
`ANTIBURN_CLOUD_DASHBOARD` to the dashboard's canonical origin without a
trailing slash. It must use HTTPS, or loopback HTTP in a build with debug
assertions.
**Open Cloud dashboard** opens the root of this origin in the system browser.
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

Enabling Cloud does not grant access. The service still controls sign-in.
Capture and upload require the current service capabilities and explicit
ongoing content consent.

## Browser approval

The connection opens in the system browser. It uses S256 PKCE and a random
32-byte state. Before browser launch, the client binds an ephemeral port on
literal `127.0.0.1`. Its exact callback URI is
`http://127.0.0.1:<port>/cloud/callback`.

The listener accepts only loopback peers, GET, HTTP/1.1, the exact callback path,
and one Host matching the bound IP and port. It rejects request bodies, Origin,
duplicate Host headers, absolute request targets, encoded path variants,
fragments, unknown query fields, and duplicate query keys. Reads and header size
are bounded. Both state and issuer must match the pending transaction.

Attempts expire after ten minutes. Cancellation, logout, another connection
attempt, and a process restart invalidate the old attempt. A restarted process
does not restore an ephemeral listener or reuse its verifier.
An OS missing-launcher error before browser handoff clears only that attempt and
permits retry. Other opener errors do not prove that handoff failed.
After an abandoned approval, start a new sign-in. A missing callback cannot
prove that Cloud revoked a grant. Use Cloud Settings to check active devices.

The user signs in through the browser. The browser may require work email
verification and show matching workspace invitations before approval. It must
show the account, permitted actions, and device before approval. The approved
scope covers the first-party device connection only. It does not grant general
API-client or third-party authorization.
Token responses bind opaque credentials to an account grant, user,
fixed grant deadline, scope, resource, and issuer. The session
response supplies those same bindings, a nullable display name, a nullable
`avatar_url`, the device label, and the access deadline. Deadlines use RFC 3339
strings. Desktop uses the avatar only for display in onboarding and
**Settings > Sessions**. It accepts HTTPS images on `avatars.githubusercontent.com`
under `/u/` and requests a 128-pixel image. If the field is absent, invalid, or the image fails to load, Desktop
shows the default account icon. The avatar does not affect grant checks.
Desktop checks each action in the space-delimited `scope` field:

- `capture:write` permits session uploads to workspaces that allow uploads.
- `sessions:list` permits session search and metadata lists.
- `sessions:read` permits reading complete session documents.
- `members:read` permits member lookup where the account has directory access.

The service still checks current workspace access. Unknown action names do
not enable or disable any known action. Desktop checks that the action set,
including any unknown actions, stays the same across refresh.

Desktop requires the token and session bindings to match before it saves a
refresh credential. A changed grant, account, scope, or fixed deadline
cannot restore the saved connection. Settings checks the actions supported
on this platform. If any are missing, Settings shows one **Update device access** button, regardless
of workspace or role. Onboarding does not ask for an access update. If all
actions are present, Settings shows no update prompt.
Desktop asks the same account to approve the union of its existing actions and
all required actions. This preserves existing actions, including unknown ones.
If that scope exceeds the service limit, Desktop stops before opening approval.
The CLI uses this same connection. It does not start browser approval.
An access update cannot overlap
another browser approval. Once the approval expires, a new attempt can start.
You can still cancel an access update if Desktop loses the current session.
Desktop keeps the current grant until it verifies and securely saves the
replacement. Both refresh proofs share one keyring entry during this change.
Desktop commits the replacement generation before trying to revoke the previous
grant. After a restart it uses only the proof for the committed generation. If
both proofs remain, Desktop attempts to revoke the other grant in the background.
A later access update replaces that proof only after Cloud confirms revocation.
After a rejected refresh or sign-out, Desktop keeps a staged proof in the
keyring until the logout worker tries it. The saved proof cannot sign in.
Desktop can start a fresh sign-in while that work runs.
Denial and failed verification keep the previous grant. Cancellation keeps it
when rollback succeeds. If Desktop cannot confirm rollback, a restart uses
only the grant selected by the committed generation.
An access update does not change folder settings.

Device authentication requests use the configured API origin:

| Request | Proof |
| --- | --- |
| `GET /devices/authorize/account` | `redirect_uri`, `state`, `code_challenge`, `code_challenge_method=S256`, and the display label `device_name`. For an access update, also send the requested `scope` and current `account_id`. |
| `POST /v1/devices/token` | JSON `{grant_type:"authorization_code",code,code_verifier}` or `{grant_type:"refresh_token",refresh_token}` |
| `GET /v1/devices/grants/current` | Access bearer |
| `GET /v1/captures/destinations` | Access bearer |
| `POST /v1/devices/grants/current/revoke` | JSON `{refresh_token}` |

Desktop uses the short OS hostname as `device_name`. It omits the domain suffix
and falls back to `Antiburn Desktop` if the name is unavailable or unsuitable.
The label is sent when starting browser approval and is saved for that
connection. A rename does not change labels on existing connections.

Token, session, workspace list, and logout requests send no cookies or Origin
header. Token and logout proof does not use a bearer header. Desktop requests do
not follow redirects or retry automatically.

Desktop ignores unknown JSON fields in Cloud API responses. It still requires
and validates the fields it uses. A legacy workspace-scoped grant is not an
account grant. Desktop rejects an account session response that contains
`workspace_id` or `workspace`, including a null value. On token responses,
Desktop reads these claims so it can revoke a bounded refresh proof, but it
rejects the grant before using the access token. Desktop gets destinations
from the eligible workspace list.
Desktop 0.13.0 requests compatible responses with these headers:

- Workspace list: `Antiburn-Workspace-Metadata: github-organization`.
- Account session: `Antiburn-Device-Metadata: github-avatar`.

The workspace list returns `{workspaces:[{workspace_id,name,type,membership_generation,identities}]}`.
Current Desktop builds request this response without a workspace metadata header.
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
Current Desktop builds ignore the older `github_organization` field. When
Desktop 0.13.0 requests workspace metadata with its header, Cloud sends the
optional `github_organization` field instead of `identities`. This also applies
to Personal workspaces.
Desktop verifies that the list includes the signed-in account's Personal
workspace. In onboarding, new folders start with **Don't sync** unless Desktop
suggests a Team. Choose a destination for each folder you want to sync, even
when Personal is the only eligible workspace.
If workspace discovery is temporarily unavailable, Desktop retries while the
folder pane is open. In Settings, choose **Check again** if Desktop could not
read the account or verify its Personal workspace. This does not enable upload.
When the user selects **Continue to folders** after sign-in, Desktop checks
destinations for the same account and grant before it shows folder choices.
Desktop checks the grant again when saving the new step. If the list check
fails or the grant changed, the user can retry with the same action while
signed in. **Refresh workspaces** is available in **Settings > Sessions**
when the user is signed in to a verified Personal workspace. Both actions
use the same workspace list request.
They do not issue a grant or change consent.
A workspace list response of `401` clears cached access and asks the user to
sign in again. It does not revoke the saved grant. A `403` tells the user that
workspace access is denied without changing the connection. Neither response
grants upload permission.

One account approval covers Personal and current or future Teams where the
account can upload. Approval does not turn on uploads or approve a folder. Each
capture names its exact workspace and sends the saved membership generation for
Team or `null` for Personal. A missing or stale Team permission does not fall
back to Personal. An old workspace grant does not become an account grant.
Sign in again to use the account flow. Old refresh proof can only sign out the
grant it belongs to.

### Return to Desktop

The loopback page reports approval, denial, or an invalid return link. When it
receives a valid approval, it asks the user to return to Desktop. Desktop
confirms sign-in only after it exchanges the approval code, verifies the
connection, and saves the refresh credential in the OS keyring. Desktop uses
the workspace list, not the browser return, to determine eligible destinations.

## Credential and logout safety

### Read sessions from the CLI

On macOS and Linux, a Cloud-enabled CLI can reuse an active, read-capable
device connection from a running Antiburn Desktop app. The app owns sign-in
and refresh. Desktop requests a read-only token with `POST
/v1/devices/grants/current/token`. It sends the device bearer and a JSON body
with a nonempty `scope`. For session commands it requests `sessions:list
sessions:read`. Author-filtered search also requests `members:read` if the parent
grant has it. Cloud checks directory permission when it handles the search.
Without that permission it can return ordinary hits with `author_filter_applied: false`.
Member lookup requests only `members:read`. Desktop checks
that the response contains a distinct access token and exactly the requested
actions. It sends no cookies or `Origin` header.
The read token cannot upload or claim membership. It expires with the original
access token, within 15 minutes, and has no refresh token.

Desktop gives the CLI only the read token over a private local socket that
checks the OS user. If Desktop cannot get a read token, it does not pass the
device bearer instead. Desktop does not store the read token or give the CLI a
refresh credential. The socket does not isolate processes that run as the
same OS user.

The CLI starts with the Personal workspace. It can request another workspace
by ID. The service checks current workspace and session permissions on every
search and document read. It uses the workspace session API, not a device-only
or CLI-only endpoint. If the device grant lacks an action needed by the command, the CLI gives this
instruction: Open Antiburn Desktop Settings, choose **Update device access**,
then retry. Cancel or retry without signing out. A grant update does not change
folder selections or workspace roles.

| Request | Device scope | Response |
| --- | --- | --- |
| `POST /v1/workspaces/{workspace_id}/members/search` | `members:read` | Active user IDs, display names, and page cursors for an authorized Team owner or admin |
| `POST /v1/workspaces/{workspace_id}/sessions/search` with JSON filters and paging | `sessions:list` and `sessions:read` | Session metadata with `items` and `page.next_cursor` |
| `GET /v1/workspaces/{workspace_id}/sessions/{session_id}/document` | `sessions:read` | One projected document with `schema_version`, `source`, `workspace_id`, `session_id`, `revision`, and `stale` |

Send the access token as `Authorization: Bearer <token>`. A document read
returns one publication without a cursor. The Cloud response body must fit
within 20 MiB, including the envelope and JSON escaping. The server returns
an error for a document that exceeds the limit. An older publication can be
returned with `stale: true`.

### Device credentials

Opaque access tokens expire after at most 15 minutes. The app and CLI keep
them in memory. Only the OS keyring stores rotating refresh
tokens. There is no plaintext or database fallback. The connection has a fixed
one-year deadline. Refresh does not extend that deadline.

Desktop bounds synchronous Cloud work before it enters Tokio's blocking pool.
Workspace and folder reads can run while a save or scan is in progress.
Credential changes and folder policy writes keep their required order.
Sign-out and browser cancellation invalidate the earlier account or browser
generation before waiting for cleanup. A request that has lost its account or
browser attempt cannot replace newer state. Cloud tables initialize before the first operation that needs them.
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
Desktop binds the versioned OS keyring entry to the profile, issuer and resource.
Only the credential for the committed active generation can restore access.
If Desktop stops after saving the first credential but before committing active
state, restart closes that pending generation and cleans up its proof.

Before sending a refresh, Desktop saves a reauthentication state. A lost reply
cannot cause a second exchange with the same proof. A connection failure before
dispatch permits retry. A locked keyring before dispatch does not consume the
credential. Successful rotation requires the same grant ID, account, resource,
scope, issuer and fixed deadline.

Sign-out stops local access, approval callbacks, new uploads and CLI token
requests. Desktop commits a new signed-out generation before removing local
proof. If both the state write and credential removal fail, Desktop reports a
storage failure. An old credential left in a locked keyring cannot restore
access after a successful commit. On startup or repeated sign-out, Desktop uses
the closed generation to identify and remove that exact credential after the
keyring unlocks. A newer credential stays intact. If state is missing or damaged,
explicit sign-out uses the credential for this profile, issuer, and resource to
identify the generation to close. An unknown state version still blocks cleanup.
Desktop tries to revoke available proofs at their original service. Offline
sign-out cannot confirm revocation. Check active devices in Cloud Settings to
revoke a grant. No remote response or local reset is required to reconnect.

Callback URLs, codes, tokens, PKCE material, and raw provider errors do not enter
renderer events, logs, or analytics. Identity and folder paths do not enter
analytics. Logout, auth failure, and cancellation do not delete, rebuild, or
retarget saved capture bytes.

## Destination and content consent

Only a verified account grant and current permission for the chosen workspace
can enable sync. Folder approval stays bound to the account, workspace, issuer,
and resource. Team policies also save the membership generation. If the saved
proof is missing or no longer current, Desktop holds uploads for those folders.
Once Desktop verifies the current membership for the same Team, Settings lists
the exact saved folders. **Sync now** approves that list and any folders you chose
for the same Team in one update. It checks the current policy revision and
validates the new choices. It does not unlock old jobs, change their saved bytes,
or resume a paused device.

If a session matches enabled folders in more than one workspace, Desktop
uploads the full session independently to each matching workspace where consent
and membership are current. Each upload has its own destination and capture ID.
An unavailable workspace does not block another eligible destination. Existing
jobs keep their original destination, capture ID, and retry conditions.

An older capture with no saved issuer cannot retry. An explicit folder approval can
replace folder consent that has no issuer with the current verified scope.
Desktop does not add an issuer to old captures. Eligible sessions can use new
capture IDs. Desktop keeps the old spool bytes and counts them toward its
storage limit. It also keeps accepted receipts and deletion markers for the
same resource, account, and workspace.

Sign-in, source access, and the legacy local **Upload sessions** preference do
not grant upload consent. In onboarding, choose where to sync each folder and
select **Start syncing**. If you change a saved choice, select **Save folder
changes**. Desktop saves each workspace separately and checks the exact
folders in each result.
Settings shows a change as soon as you confirm it. If Desktop cannot save it,
Settings shows the last confirmed choice and what to do next. A failed
onboarding choice stays selected for retry.
To move a folder, choose and confirm the new workspace. Desktop removes the old
rule before it approves the new one.
This does not move sessions already in Cloud. The new rule may upload older local
sessions. If Desktop confirms the removal but cannot save the new rule, the old
rule stays off. Choose a workspace to start syncing the folder again.
`desktop-project-sync-v1` binds the account, workspace, exact provider
sources, and approved folders or repositories. It enables full content and
ongoing sync, but not external attachments. It covers existing and new
sessions that match those rules while uploads remain enabled.

Full native content includes messages, private thinking, tool calls and results,
and session metadata. It can contain secrets or private file text. OpenCode V2
also includes proved session-owned content stored inside the selected database,
including native blobs. External attachment files, arbitrary linked files, and
URL downloads remain excluded. This consent remains separate from local analysis
and model-based Checks.

Changing the account, destination, provider source, or selected path membership
invalidates any pending approval for an earlier selection. Count-only updates do
not change consent.

### Project suggestions and worktrees

On macOS and Linux, approval for a Git checkout with a supported fetch
`origin` covers other local checkouts and linked worktrees with the same
origin. Standard HTTPS and SSH forms can match on supported hosting services.
For other endpoints, Desktop keeps the transport and full path, including
any `.git` suffix. A saved origin label that does not prove the full path
cannot grant upload access. Older opt-outs still apply unless you select
the folder again. Desktop does not match a fork through its `upstream` remote.
This is a local Git configuration check, not proof of remote ownership.

Desktop keeps one rule per repository in each workspace. The rule uses only
its approved provider sources. A non-Git folder or a checkout without a
supported origin keeps exact-folder approval. Desktop can upgrade a legacy
rule when the saved path is still the exact root of a verified checkout.
The upgrade uses its current origin because the old rule did not store one.
Desktop keeps the exact rule if an old exclusion or another workspace could
conflict. The upgrade does not resume uploads or override a source exclusion.

For a repository with a supported origin, Desktop checks up to 512 checkouts
per Git worktree list for display. Entries Git marks as prunable do not count.
The list limit does not block approval of a verified checkout or restrict
which checkouts of that remote can sync under the saved rule.

The project list uses cached local session metadata from all discovered agents.
Within each page, Desktop checks folders with the latest indexed session
activity first. For a repository, Desktop checks worktrees that contain
recent session folders first. It uses Git's list order for worktrees without
an activity hint. The list can also show projects for agents that cannot
upload. By default, folder rows show indexed local sessions. For an approved
row in one verified workspace,
Settings can instead show `N sessions found` from sync discovery. That count
includes only sessions assigned to the row's saved rules. It is not a total or
a count of new uploads. A session without one verified rule does not add to a
row. Settings does not add row counts across workspaces.
Only qualified Claude, OpenCode V2, Codex, Pi,
and [Cursor](cursor.md) sources can produce upload jobs.
A suggested project or checked row does not add support for another provider.

Onboarding matches a repository's GitHub origin owner to the eligible Teams'
GitHub organization logins. The match ignores letter case and must identify
exactly one Team. Desktop shows that Team's badge and can preselect it for a
verified folder when a scan finishes or pauses with more folders to check.
After a scan error, Desktop restores a prior suggestion only if the current
scan verified the same folder and linked organization. It makes no new
suggestions after an error. Rows seen only in the cache cannot get a
suggestion. If the folder proof or linked organization changes,
Desktop clears the suggestion and asks the user to choose a destination.
Manual choices, saved destinations, and saved opt-outs take precedence.
Loading the page or changing an onboarding row does not save consent or
turn on uploads.
**Start syncing** approves only the selected groups. **Load more folders**
does not approve unseen groups.
Before each workspace write, Desktop checks that its suggestions still match
the current folder and organization and that no saved choice replaced them.
The organization check applies before Desktop submits a folder choice.
Consent names the selected workspace ID. If the linked organization changes
after Desktop submits that choice, the change does not grant access or change
the destination. Native writes still check workspace eligibility and membership.
If a check fails, earlier confirmed writes stay saved.
Until confirmation, an existing saved policy stays unchanged.

Settings reads more folder pages in the background. In onboarding and
Settings, a partial scan keeps existing folders, their destination choices,
and their last known session counts and worktree details. New confirmed rows
appear at the end. A folder without a count shows **Checking sessions…**.
In Cloud onboarding, indexed counts become totals when Desktop checks all
index pages under one folder policy. The index can finish while Desktop still
checks provider sources. A refresh labels a previously verified count
**last checked** while the account and folder policy still match. A changed
account or folder policy clears the old count. If discovery stops before a total is available, the row shows
**Session count unavailable**. **Check more folders** resumes the unfinished
page under the current policy without replacing the picker.
**Retry folder check** rechecks folder access and discovery when the picker
cannot resume an unfinished page.

You can choose a destination during discovery. Before saving an upload
choice, Desktop checks the current folder identity, source evidence, and
workspace access. A matching cursor or a cached row cannot grant upload
permission. A workspace that no longer accepts uploads is unavailable in the
picker. You can still use other available destinations and local scanning.
If folder access changes between pages, Desktop starts again at the first
page under the new policy.

After initial consent, Settings shows the saved folder rules. Turning off a
group removes its folder or repository rule immediately. Adding a folder does not grant
permission until you select **Sync now**. Folder approval covers full sessions
for the selected folders and matching Git checkouts. First-time approval checks
current source and recorded folder evidence, just like later additions.
Changes check the current policy revision and do not change other groups,
unseen pages, or the device pause. Turning off the last group does not delete
saved captures.
Settings lists folders with verified local directories. Use **Manage other
saved folders** to turn off a saved rule that does not appear in the folder
list. You do not need access to the original source to turn the rule off.

Confirmation saves the complete `projectChoices` map, including exclusions,
atomically with the upload policy. Status returns the same map for reopen.
These group choices are UI preferences, separate from provider-file preferences.
Only the policy's folder and repository rules grant upload permission. Older policies
without a choice map load an empty map; the UI requires review before changing
their selection.

Matching Git checkouts share one row. Desktop verifies the nearest checkout
for a recorded directory. It does not need a list of every worktree to apply
the saved repository rule. Foreign environment paths are not probed as local
directories.

Recorded project and working-directory (CWD) evidence controls session eligibility.
Any proved source-owned CWD inside an approved folder or its descendants can match.
Matching uses path components, so `/work/app` does not include `/work/app-other`.
CWD changes during a session are valid. Provider storage paths, encoded Claude
directory names, parent/fork links, file-touch paths, and tool CWDs grant no
project permission. Each child and fork remains an independent native source.

A matching session uploads in full. This is an allowlist, not redaction:
messages and tool results from other CWDs or paths in the same session remain
part of the upload.

### Source access and discovery limits

The desktop host finds supported provider sources through existing local metadata
and provider adapters. Settings uses these default discoveries without source pickers.
Source access does not permit every project in that directory or database.
OpenCode support follows the structural [V2 source contract](opencode.md), not
every historical or future release. V1 and unsafe or unsupported stores have no
fallback. Windows has no desktop capture fallback.

Project lookup can read bounded local Claude transcript bytes to collect recorded
CWDs, but does not upload content. The host keeps a bounded metadata cache and
checks source changes. Cached evidence can suggest work; new capture still needs
fresh admission and a full project-policy check after reservation. Unknown or
ambiguous owned CWDs cannot enable capture. A Claude record above 8 MiB makes the
project scan incomplete; large tool results below that bound can retain valid
CWD evidence. Malformed or incomplete records can also block admission.
OpenCode's recorded session directory does not prove a complete historical CWD list.
See [project folder selection](capture.md#project-folder-selection) for the source rules.

Folder listing uses a separate local worker from upload approval and sync.
It uses the current signed-in account without refreshing the Cloud session.
Settings can show local suggestions while it checks workspace access. A
background refresh does not block already verified choices in the same scope.

Listings can return partial results. Desktop checks the standard Pi and Codex
locations before paging the Claude index and Cursor directories. A provider
scan gets its own 3-second budget. The interface stops waiting after 30 seconds
without progress on a page or two minutes for the entire listing, even when
pages keep making progress. You can retry an unfinished listing.
For Codex and Pi, Settings can show a folder as soon as a native header proves
its path. The same listing page can continue while the user confirms the folder.
Confirmation reopens the source and checks the folder evidence. The header does
not establish that the session ID is unique for upload.

Desktop shares a budget of 4,096 visits across source roots per listing call.
Each root gets a first turn before later pages use the remaining
budget. A Codex or Pi directory open, entry read, header check, or directory
validation uses one visit. Desktop descends at most three levels for Codex and
one for Pi. The visit budget applies per call, without a total entry limit.
Desktop stores session IDs, paths, and directory checks in a private temporary
SQLite database. After restart, Desktop uses its saved folder choices and starts
a fresh scan. Before uploading, the scheduler finishes
the inventory and withholds conflicting IDs. Accepted receipts prevent a new
upload of an unchanged source. Cursor IDE uses its assigned share because it
does not report how many IDs it inspected.

Automatic Codex discovery checks the origin in the first owned rollout header
and any exclusions from the owning Codex state's supported schema. It skips
internal and spawned threads without marking the listing partial. Missing
state and recognized legacy schemas use the available header and state evidence.
Unreadable or unsupported state defers that root.
Claude folder checks share a 64 MiB budget per page. The first uncached
transcript can exceed that budget, up to the source limit. Desktop defers the
next uncached transcript if it does not fit the remaining budget. Discovery
before negotiation uses the 1 GiB protocol maximum. The scan reads 64 KiB at
a time, with an 8 MiB record limit and a 30-second deadline. Incomplete folder
evidence cannot authorize an upload.

A saved policy permits at most 100 source roots and 100 distinct project
directories. It can store up to 512 exact pairs of source and project directory.
Missing access, unsupported schemas, and exceeded bounds do not become a
complete empty listing or permission to upload an excluded source.
You can still sign out when folder setup fails.

### Capture limits

Before enabling sync or making a capture, Desktop reads
`GET /v1/captures/capabilities`. It sends only formats in the response: `ClaudeJsonl`,
`OpenCodeSqliteV2`, `CodexJsonl`, `PiJsonl`, `CursorCliAgentJsonl`, or
`CursorIdeComposer`. `max_expanded_bytes` limits the **whole capture** before
gzip. Desktop accepts up to 1 GB (1,000,000,000 bytes), or the workspace's
advertised limit if it is smaller. It counts the actual lengths of the transcript
or native-row stream, any Claude companion, and the generated metadata. A capture
at the limit fits; one extra byte stops it before upload. All workspaces share
the same disk spool.

The advertised limit must exceed 131,072 bytes and must not exceed the protocol
maximum of 1 GiB (1,073,741,824 bytes). The chunk size stays at 8 MiB. A 1 GB
advertisement uses the existing `enabled`, `max_expanded_bytes`, `chunk_expanded_bytes`, and
`source_formats` fields. Desktop 0.13.0 accepts that response, rejects unknown
capability fields, and still caps each primary source at 128 MiB. The standalone
capture library defaults to 512 MiB per source. Missing support blocks new
capture and keeps saved bytes intact.

### Background sync and saved bytes

**Start syncing** moves onboarding to completion without waiting for capture,
transfer, or integrity acceptance. Saved folders count as selected. Starting
again with only saved folders keeps their destinations and upload settings.
**Done** remains available while setup or
uploads are pending. Closing onboarding stops renderer observation, not the
saved ongoing policy or desktop scheduler. Local tools setup remains
independent of Cloud sync.

Settings → Sessions shows the account, verified workspace count, device upload
switch, folder choices, and a short sync status.
Settings shows a brief inline message for failures that need attention. Offline
uploads retry automatically. Settings shows their status without an alert. Blocked
or interrupted work remains visible while other uploads run or uploads are paused.
Jobs excluded by the current folder policy keep their bytes and do not count as
current upload failures.

While the first account and sync-status reads are pending, Settings shows skeletons
for the content that depends on those reads. It announces one accessible
`Loading Cloud settings` status. Missing results do not imply a signed-out account,
switch values, folder approval, or zero counters. Verified account and folder content
stays visible during background refreshes in the same account, destination, and
service scope. A read failure ends loading and shows a recovery action instead of
an indefinite skeleton.

`storageKnown` is true only when saved-state reads succeed. When false, status
counters and progress are unknown or last-known values, not current results. The desktop
still publishes `storage_unavailable` when it cannot read saved files. Last-known
values must match the current account, destination, and service.
**Upload sessions to Antiburn Cloud** pauses or resumes uploads to every
destination on this device. Before the first folder approval, Settings shows the
folder choices without a device switch. The switch shows the requested choice
while Desktop applies it. Pause stops new upload work as soon as Desktop
receives the request. Resume uses the current connection and does not change
folder approval or start a retry.
Folder changes while the device is paused do not resume uploads. On upgrade,
an old workspace pause starts the device switch off. The old workspace pause
stays in force until that workspace is reviewed, because it can also mean the
saved source choices changed. **Sync now** can clear a source hold after Desktop
checks the selected folders and verifies that all kept source bindings are still
allowed. Restore access or remove folders with unavailable sources before saving.
**Retry saved uploads** is separate. It does not
resume the device switch, clear a source-change pause, or expand the selection.
It retries only the displayed workspace and saved folder rules. If those rules
change in another window, reload them before retrying.
**Start syncing** approves the first folder choices in Settings. **Sync now**
applies pending folder changes. Both request a full scan of eligible saved
folders after approval succeeds.
The scan skips sessions when the accepted receipt matches their current version.
Desktop keeps deletion markers, existing jobs and bytes, and upload retry delays.
The scan does not resume paused uploads or retry failed jobs. Starting a scan
does not confirm any uploads. While Desktop runs, scheduled sync continues with
Settings closed. It skips matching receipts and reads sources in bounded pages.
Before advancing a page, Desktop saves each selected source, its observed
version, and its destination in SQLite and flushes the commit to disk.
Selections waiting for their first capture use no spool space or transfer slots.
After restart, Desktop checks
current folder consent and source evidence before capturing a saved selection.
If a source's complete folder binding exceeds the local record limit, Desktop
reports a scan gap and continues with the other sources on the page.
When it reaches the last discovery page, it schedules the next discovery
60 seconds later. On restart, Desktop rechecks previously skipped sources
under the current saved folder rules. If an updated build can admit a source,
its matching sessions can upload without new folder approval. **Sync now**
also starts a new discovery pass when the scheduler is idle.

After an upgrade, an unchanged Claude, Codex, or Pi file can be offered again if its
receipt uses the old observation format. That receipt does not prove a match with
`file-generation-v1`, so the re-offer can require more capture and transfer work.
If the same scan is already active, Desktop reports its progress. Before
scheduling a new scan, Desktop checks the account, upload controls, and saved
folder policy again.
The full scan starts at the first retained source key and reads bounded pages.
The desktop activity date range does not limit this scan. When the Claude
metadata read budget or OpenCode content check budget is reached, the scan
continues from the first unread source on a later turn. An unavailable source
root or approved folder does not stop work in other verified folders. The
scan reports a gap.
The scan cannot recover history the coding tool removed, use files outside
approved source roots, or read sources that exceed the provider limits.
Settings shows when the scan is active. The scan can finish before Cloud
accepts every upload.
Desktop saves each scan and its receipts for the same account, sign-in,
destination, and folder policy. After restart, Desktop checks source versions
again in scans with pending work, even if discovery previously finished.
Totals can be unknown during that check. Desktop can repeat discovery pages in
the same scan.
Select **Sync now** to start a new explicit scan after the current one finishes.
Each destination reports its last explicit scan in `uploadProgress`. `uploaded`
counts the latest version found for each source that has a matching Cloud
integrity receipt. A session in two selected folders counts once in that
destination. Sending it to two workspaces counts once in each workspace.
`total` counts matching sources without a deletion marker. It is null while
discovery runs or has gaps. In either case, `found` is a lower bound.
If fresh evidence proves that a source moved outside all approved folders,
Desktop removes it from this count.
A late receipt for an older version does not change the version discovery found.
If capture reads a different version from the one selected, Desktop checks the
source again. Only a new discovery pass can mark that source as missing. A
missing source does not prove that it moved outside the approved folders.
When Desktop resumes a scan with pending work, a saved receipt can add confirmed bytes
before discovery confirms the version and increases `uploaded`.
`scanIncomplete` reports known gaps in the scan. `blocked` counts discovered
sources that could not proceed or whose captured bytes did not match the
scanned version. `unsupported` counts discovered sources whose format Cloud
does not currently accept. A failed capability request does not prove that a
format is unsupported. These two counts exclude versions with matching
acceptance receipts. Neither the counts nor `total - uploaded` show the number
of saved upload jobs.
Settings does not show a percentage without a known nonzero total.
`uploadProgress.transfer` reports required compressed bytes across the captures
in that scan. `sentBytes` counts bytes backed by current service receipts.
Desktop writes each accepted capture's byte counts, integrity receipt, and
terminal job in one SQLite transaction. It flushes that commit to disk before
releasing retry bytes. If the commit fails, the worker keeps the capture and
retries it. Desktop checks a retained receipt against its own capture even if a
newer version of the same source has since uploaded.

### Cloud evidence in Sessions

The main-window Sessions list reads Cloud evidence for loaded local session
identities in bounded batches with a current sign-in. Desktop binds each eligible
local session and its provider source locator during authorized discovery,
including when a matching receipt already exists. Receipts without a verified
binding remain unknown until discovery proves that binding. Desktop records the
current local binding when it dispatches a new capture. If a provider reuses a
local session identity, acceptance of a capture bound to the new local source
can establish Synced status for that source. A provider's own cloud session
origin has no bearing on Antiburn Cloud status.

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
workspace access. For an active upload, the tooltip uses “Syncing to your
Personal workspace” or “Syncing to Team workspace:” with the Team name on the
next line. The tooltip identifies an accepted Personal copy as “Synced
to your Personal workspace” and a named Team copy as “Synced to Team workspace:
Example Team”, with the name on the next line.

Cloud changes refresh the loaded rows and contextual counts in place. The
account, service, and local source revisions qualify each reply. Desktop shows
verified batches as they finish and clears stale evidence from failed batches.
Pending reads and failures carry separate list feedback from
a settled result with no matches. Users can look for older matches when a Cloud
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
and its name. A timeout leaves the last verified proof in place. A Team
receipt without saved access proof remains Unknown offline, and known deletion
or suppression removes the copy from Synced. A sign-out, account or service
change, expired grant, or required sign-in ends receipt display for that scope.
Receipt display authority never enables upload or other Cloud requests.

### Transfer measurements

Matching acceptance receipts from before the scan add no new transfer bytes.
`totalBytes` stays null until discovery finishes without gaps and every source
without a matching receipt has a known upload plan. Zero is valid for an empty
scan or one whose source versions already have matching acceptance receipts.
The counters exclude reused bytes. Upload attempts, retries, and repeated
status reads do not add the same required chunk twice. Provisional receipt
expiry can reduce `sentBytes`; Desktop does not keep invalidated credit.
Earlier accepted versions retain their transfer work if the same source changes
during the scan. Its new version needs its own plan or matching receipt before
the total is known again. Proven folder exclusions and deletion markers remove
that source's contributions. A scan with more than 4,096 observations uses
the same counting rules. An individual source read can still have gaps.
Desktop can report `backgroundProgress` for a separate background sweep.
It uses the same version and transfer rules as explicit progress. It does not
reuse the last explicit scan or include other sweeps. `backgroundSyncInProgress`
reports active background work, even before the sweep has measurements.
`fullSyncInProgress` stays true after explicit discovery finishes if uploads
or integrity checks can still advance. `backfillInProgress` reports explicit
discovery only. Waiting for the next sweep does not count as work in progress.
When present, the runtime activity flags take precedence over the general
sync status, which can remain `syncing` after the last acceptance.
Session counts describe accepted source versions. Transfer counts describe
confirmed compressed bytes, not raw network traffic or session acceptance.
Combined workspace counts use `session uploads`, such as
`Syncing 3 of 8 session uploads`, because sending one local session to two
workspaces counts as two deliveries. A combined session or byte total is known
only when every included workspace supplies that measurement with a known total.
A sum of known members is not a complete aggregate when another member is unknown.
Settings does not combine an active full scan with background counters or with
an idle workspace's earlier results.

Settings lists session acceptance and compressed transfer separately for each
verified workspace. For example, Cloud can confirm all `12 MB` of required
chunks when it has accepted only `97 of 98 sessions`. Bytes use decimal units:
`1 MB` is `1,000,000 B`. If all `98 of 98` current versions already have
matching receipts on the next scan, it shows `0 B to transfer`. Before any
plan or receipt gives a byte measurement, it shows `Unknown`. While discovery
or planning is incomplete, a measured byte count says `confirmed so far`;
the final transfer total stays unknown.

The activity line shows background and explicit sync work. With measurements, it
uses a short line such as `Syncing 2 of 5 sessions (12 MB transferred)`. If the
total is unknown, `sessions found` describes only the sessions found so far.
If discovery has no count, Settings shows the accepted count alone when known.
Unavailable measurements are omitted. Settings does not guess totals,
percentages, or time remaining.
Without measurements, an explicit scan can show `Checking folders`. Transfer
and automatic recovery can show `Syncing sessions`.
When idle, Settings can show the last background or explicit scan for each
destination. These results include the known totals for sessions
and transferred bytes. When active work has no scan measurements, Settings can
show pending saved uploads.
That count is not a scan total. If exactly one pending upload has a known byte
counter, Settings labels it `Current upload` rather than using it as an
aggregate transfer count.
Without measurements, Settings shows the activity alone.
Errors replace the progress line and offer a supported recovery action. Settings
does not claim `Up to date` without evidence that the current scan scope is complete
and has no pending, blocked, unsupported, or undiscovered work.
The same footer button keeps its location and size. It shows `Syncing` and uses the
native `disabled` attribute while a scan, upload, or automatic recovery is active.
Completion of the command response does not enable it while background work
remains active. It returns to `Sync now` only after that activity ends.
While a scan is active, `found` can report how many matching sessions Desktop
has found so far. It is not a final total. If Desktop can identify one current
upload, `uploadTransfer` reports confirmed compressed bytes and the bytes the
service requires for that upload. It does not count reused bytes or prove that
Cloud accepted the session.
`recoveryRequiredCount` identifies missing or incomplete local captures with
no saved retry path. These count as interrupted, not queued.
They do not block healthy sources. When only these failures remain, Settings
shows a local-recovery message without a Retry button that cannot fix them.
`automaticRecoveryCount` is a subset of `queuedCount`. It counts saved work
the current scheduler can advance without **Retry saved uploads**. This
includes eligible integrity polls, bounded retries of the same upload,
proved capacity waits, and saved decisions to recover an empty preparation.
Ordinary queued uploads, exhausted conflict probes, incomplete captures,
and missing entries without saved recovery proof do not count. Desktop
omits the count when it cannot verify current scheduling authority or storage,
or when uploads are paused. A recovery count does not confirm acceptance.
Pause stops new capture and upload work and saves the device setting across
restarts. It does not sign out, discard retry bytes, undo requests already sent,
or delete remote content. Sign-out and account changes also stop unauthorized
work without retargeting or deleting saved captures.
Signing in again to the same account and workspace resumes eligible saved uploads
automatically. A new sign-in clears conflict cooldowns but preserves capacity
and offline backoff. It does not replace the capture, change its destination,
expand folder consent, or resume a paused policy.

During background sync, an HTTP 403 from the capture API means Cloud denied
uploads to that workspace. Desktop keeps the account signed in and does not
pause other destinations. After each denial, Desktop waits 60 to 300 seconds
before the next automatic capture request for that destination. A new sign-in
or **Retry saved uploads** clears that wait. An HTTP 401 instead invalidates
the cached access token. A denial does not grant permission to repeat an
incomplete reservation or read source again.

Temporary request failures and HTTP 429 capacity rejections defer the current
upload until its retry deadline. Valid `Retry-After` hints use a 1 to 300 second
bound. A saved request's delay does not block other ready uploads.
Once its delay expires, the reservation takes turns with other ready sources.
The desktop then retries the same saved capture ID after checking current source
and policy bindings. Saved uploads take priority over new captures. Saved bytes
remain intact. Historical unknown failures before reservation still require explicit **Retry**.
Desktop saves the exact reservation request before sending it. If capture
stops before the request is saved, the selection can restart under the same ID.
If Desktop loses the reply after sending the request, it replays
that request under current account and destination authority. For Codex, Desktop
checks current thread state and the bounded rollout header before replay.
It does not capture the transcript during replay. Once Cloud confirms the
reservation, Desktop checks the source observation and folder access before
capturing new bytes.
If the source changed or disappeared, Desktop keeps the reservation for
explicit cancellation.

A proved local queue or disk-capacity refusal before publication saves a separate
wait. The same capture ID can retry after fresh source and project checks.
Other sources can use the space that remains. Unknown missing entries cannot
use that permission. A successful chunk schedules the next ready transfer
after 50 milliseconds. Desktop rotates among ready captures and Team
destinations and checks current upload controls on each turn.

Initial registration, part, and finalization conflicts first try renewal of the same reservation,
manifest hash, and plan. Only a successful renewal permits one replay of the
original request. This recovers idle expiry without reading source again or changing
capture identity. Server authority, absolute expiry, writer, and cleanup fences still
apply. Desktop probes a saved upload at most three times after repeated
conflicts, with at least 60 seconds between probes. A successful step, a new
sign-in, an app restart, or explicit Retry resets that limit. Empty interrupted
captures do not gain permission to read source through this recovery path.

After sign-in, process restart, or explicit Retry, the scheduler checks saved
finalization status. If integrity is still pending, it can replay the exact
saved finalization once. This can restart stopped processing without new source
reads or a new capture. If both status and renewal conflict, Desktop can replay
the exact saved finalization once for a capture with saved finalization intent.
Temporary finalization failures use the service's retry delay and a separate
three-attempt limit. During backfill, Desktop gives discovery a turn between
pending integrity checks even if the next poll is already due. A failed Team
membership lookup keeps the current scan position
and retry limits but does not let the device upload until it verifies access.
It keeps the saved bytes until the service confirms integrity acceptance.

Time expiry is recoverable, including after a weekend offline. The service
rechecks current authority and the saved request before renewing storage work.
Expired incomplete parts can require transfer again from the same local bytes.
This never grants permission to read source again, change the capture, or
overwrite a newer publication. Deletion and cancellation remain final.

Desktop sends capture API requests to the configured resource origin with its
own credentials. See the [capture routes](capture.md#desktop-http-routes).
Saved gzip bodies go only to validated, short-lived upload locations supplied
for the bound request. Those body uploads carry no API bearer or cookies.
Upload locations never enter saved state, renderer status, or diagnostics.
Resume diagnostics record closed states, whether a saved plan exists, request
routes, renewal outcomes, timing, and retry delays. They never contain capture
content, source paths, sign-in proof, signed URLs, or raw provider errors.
Backfill summaries record discovery, saved-job decisions, retry reasons, and
receipt matches at info level. Desktop limits progress summaries to one per
minute and records scan and acceptance outcomes separately. Retry counts
describe attempts, not distinct sources. Summaries do not record source,
folder, or capture IDs.

The scheduler and capture spool serialize bounded work. Pending captures keep
their original account, destination, service, source, capture ID, compressed
bytes, and frozen plan across restarts. Narrowing the approved folder policy
blocks affected saved captures rather than removing part of their content.
For Claude, Codex, Pi, and Cursor CLI, the spool checks the file generation in
the saved job against the files it pins before reservation. A changed file cannot earn a
receipt for the previous version. Desktop can retire a new job when the spool
proves that its first reservation never started. A changed file cannot
authorize release of a request that might already have reached Cloud.
Desktop offers the new version on a normal scan after the old job retires.
Older queued Codex captures must pass the same origin check on the saved
transcript header before transfer. Desktop rechecks native Codex state before
reservation, transfer, and finalization. A temporary state database lock delays
the upload and schedules another check. Desktop also waits briefly if a
previously observed database disappears or a thread has no record. If that
state remains unavailable, Desktop holds the saved capture and offers Retry
when the saved evidence permits it.
For a root with no observed state database, Desktop requires access to the
configured sessions directory and checks the rollout header. After it saves
a Codex exclusion, Desktop discards the local queued copy and frees its spool
capacity. It can finish this local work after sign-out. The original Codex
rollout stays in place. Older exclusion archives stay outside the active queue.
Excluded jobs prevent duplicate admission without using active job slots.
Deliberate exclusions do not count as recovery work. Retry can
recheck an unverifiable saved capture. An eligible saved capture keeps its
original ID, bytes, and plan across resume.
Jobs bind the approved tree used for admission, not unrelated folders in the
same provider store. Removing an unrelated folder does not fence the job.
Retry can replace a verified empty preparation. It must have only its queue
record and no manifest, plan, status, or completion. Desktop saves intent before
acting. If the preparation has a reservation, Desktop checks current account,
workspace, service, and folder consent before asking Cloud to cancel that
reservation. Only HTTP 204 lets Desktop save cancellation confirmation and
release the empty record. HTTP 403 defers cancellation under the destination's
retry delay. Other failures leave the record available for Retry. A restart can
finish a saved decision without reading source.
Missing entries cannot start recovery or prove remote cancellation. They can
only finish a saved local release after Desktop has the required proof.
Partial and frozen captures keep their IDs and bytes. Once Desktop retires a
verified empty preparation, normal discovery checks consent and source eligibility
again before assigning a new capture ID.

Older jobs with no saved issuer cannot resume. They keep their IDs and spool
files but do not use active job slots. Approve the folder again with the current
issuer to allow a new capture. A job with a different known issuer can resume
only under its original binding. It blocks a second job for the same source.
Retained files still count against local spool limits.

HTTP 202, a successful upload request, transfer receipts, progress counters, and
an operation ID do not prove full integrity acceptance. Automatic spool release
requires exact bound status with `integrity_accepted: true` after full stored-byte
verification. The host saves the accepted source fingerprint and terminal job
state before acknowledging the retained library receipt. Explicit cancellation
is the separate release path for an unaccepted capture, not remote deletion.
Saved bytes and operator recovery remain governed by the [capture contract](capture.md).

### Local tools status

In Cloud-enabled release and debug builds, completion reads `get_local_tools_status`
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
Only a confirmed CLI problem points to **Repair** in **Settings > CLI**.
Tool status does not block **Done**, folder discovery, or upload consent.

### Retired saved source requests

Desktop no longer opens or runs one-time source requests. SQLite upgrades keep
the old request rows and source scopes unchanged. Desktop does not convert
their consent into folder sync permission. Approve folders in the current
workspace to enable uploads.

## Validation

Desktop checks use synthetic sessions, in-memory keyrings, temporary state files,
separate test processes, and loopback sockets. They must cover PKCE, callback
guards, generation fences, restart, uncertain refresh, keyring failure, fixed
deadlines, logout, cross-process locking, ongoing account/project consent,
multi-CWD matching, worktree grouping without implied permission, policy pause
and retry, negotiated capture bounds, retained retry bytes, integrity acceptance,
stable legacy records, provider dispatch, and independent database sessions.
Source checks use the public synthetic SQL fixtures in private temporary
databases. Tests must not read user provider folders, installed databases, or
real credentials.

Synthetic service-transport HTTP tests run only with debug assertions enabled.
General Cloud tests remain enabled in every test profile. These mocks do not
prove a live service connection.

Run desktop Rust formatting, Clippy, and focused Nextest checks with `--features cloud`.
Run `cargo nextest run --release --features cloud -E 'test(cloud_auth)'` in
`apps/desktop/src-tauri` after building the frontend to check release origins.
Also check the ordinary build with `--no-default-features`. Frontend checks cover
Cloud stores, consent, ordinary-build entry-point exclusion, and searchable
Settings controls. System-browser and OS-keyring acceptance on each supported
platform remains separate from synthetic checks.

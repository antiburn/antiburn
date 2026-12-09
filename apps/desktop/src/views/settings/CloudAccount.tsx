import { ArrowUpRight, CircleAlert, Folder, LoaderCircle } from "lucide-react"
import { useId, useState, type ReactNode } from "react"
import { flushSync } from "react-dom"
import {
  type CloudSession,
  canBackfillUploads,
  canRetryPersonalUploads,
  cloudGithubSignInLabel,
  cloudStatusMessage,
  cloudUploadStatusUnknown,
  teamFoldersToConfirm,
  type CloudViewSnapshot,
} from "../../onboarding/CloudSession"
import { canRetryTeamUploads } from "../../onboarding/cloudTeamRetry"
import { DeviceAccessUpdate } from "../../onboarding/DeviceAccessUpdate"
import { changeFolderWithFocus } from "../../onboarding/cloudFolderFocus"
import {
  cloudCaptureUnsupported,
  cloudDiscoveryRetryMessage,
} from "../../onboarding/cloudProjectScope"
import { CloudFolderList } from "./CloudFolderList"
import {
  canShowScanProgress,
  destinationScan,
  failedUploadsReported,
  folderSyncFoundCount,
  idleSyncMessage,
  matchesSavedFolderRule,
  onlyAutomaticRecovery,
  savedFolderSyncFoundCount,
  savedUploadDisplayState,
  syncActivityReported,
  syncingSessionsMessage,
  workspaceProgressPolicies,
} from "./CloudDestinationSyncStatus"
import {
  currentUploadProgressMessage,
  savedUploadProgressMessage,
  CloudSyncActivity,
  CloudWorkspaceProgress,
} from "./CloudSyncActivity"
import {
  CloudFolderSyncControl,
  CloudProjectFolderSummary,
  folderSessionsFoundLabel,
} from "../../onboarding/CloudOnboardingFolders"
import {
  confirmationContextKey,
  displayedProjectConfirmationKey,
  folderSaveRecovery,
  matchesUploadPolicy,
  uploadPolicy,
} from "../../onboarding/cloudSessionState"
import { Skeleton } from "../../components/ui/Skeleton"
import {
  CloudFolderSyncHost,
  type FolderSyncSettingsControls,
} from "../../onboarding/CloudFolderSyncHost"
import { cloudFolderSyncBinding } from "../../lib/cloudFolderSync"
import { CloudAccountAvatar } from "../../components/CloudAccountAvatar"
import { ToggleSwitch } from "../../components/ui/ToggleSwitch"
import { SettingsRow, SettingsToggleRow } from "./SettingsSearchRows"
import { writeClipboardText } from "../../lib/clipboard"
import { personalCloudDestination } from "../../lib/cloudDestination"
import {
  cloudDisplayPath,
  type CloudOngoingStatus,
  type CloudProjectGroup,
} from "../../lib/cloud"

const uploadErrors: Partial<Record<CloudOngoingStatus["status"], string>> = {
  offline: "Cloud is offline. Saved uploads are kept.",
  reauth_required: "Sign in again to resume uploads.",
  upload_unavailable: "Cloud uploads are unavailable.",
  route_denied: "Cloud denied uploads to this workspace. Check your workspace access.",
  fenced: "Some saved uploads are blocked.",
  interrupted: "Some sessions could not be prepared.",
  storage_unavailable: "Could not read saved uploads.",
}
const uploadCount = new Intl.NumberFormat()

/** Describe current failures, including any uploads that cannot resume from saved files. */
function savedUploadError(policy: CloudOngoingStatus) {
  if (policy.status === "offline" && onlyAutomaticRecovery(policy)) return undefined
  const status = savedUploadDisplayState(policy)
  const error = uploadErrors[status]
  const incomplete = policy.recoveryRequiredCount ?? 0
  const interrupted = policy.interruptedCount
  const interruptedMessage =
    interrupted === 1
      ? "1 upload was interrupted."
      : interrupted > 1
        ? `${uploadCount.format(interrupted)} uploads were interrupted.`
        : undefined
  const recoveryMessage =
    incomplete > 0
      ? `Desktop can’t retry ${uploadCount.format(incomplete)} ${incomplete === 1 ? "upload" : "uploads"} because the saved files are missing or incomplete.`
      : undefined
  return (
    [
      status === "interrupted" && (interruptedMessage || recoveryMessage) ? undefined : error,
      interruptedMessage,
      recoveryMessage,
    ]
      .filter(Boolean)
      .join(" ") || (policy.fencedCount > 0 ? uploadErrors.fenced : undefined)
  )
}

/** Manual retry must not interrupt scheduled recovery or substitute for a connection. */
function showSavedUploadRetry(policy: CloudOngoingStatus) {
  return (
    policy.storageKnown &&
    policy.status !== "offline" &&
    policy.status !== "reauth_required" &&
    !policy.folderConfirmationRequired &&
    !policy.sourceConfirmationRequired &&
    !onlyAutomaticRecovery(policy)
  )
}

/** A manual sync only scans saved folders in eligible workspaces. */
function canSyncSavedFolders(value: CloudViewSnapshot) {
  return [undefined, ...Object.keys(value.teamStatuses ?? {})].some((teamId) => {
    const policy = uploadPolicy(value, teamId)
    return policy && !syncActivityReported(policy) && canBackfillUploads(value, teamId)
  })
}

/** Explain why a folder has no editable sync control. */
function FolderUploadState({ children }: { children: ReactNode }) {
  return (
    <span className="min-w-0 type-footnote text-label-secondary wrap-anywhere">{children}</span>
  )
}

/** Keep counts next to the folder they describe, including saved rules outside discovery. */
function SavedFolderSummary({
  path,
  homeDirectory,
  found,
}: {
  path: string
  homeDirectory: string | null
  found: number | undefined
}) {
  return (
    <div className="min-w-0 flex-1 type-callout text-label wrap-anywhere">
      <span title={path}>{cloudDisplayPath(path, homeDirectory)}</span>
      {found !== undefined && (
        <p className="type-footnote text-label-secondary">{folderSessionsFoundLabel(found)}</p>
      )}
    </div>
  )
}

/** Explain why a discovered folder cannot add upload permission. */
function folderUploadUnavailable(group: CloudProjectGroup) {
  if (group.discoveryStale) return "Folder details unavailable"
  if (group.groupingComplete === false) return "Could not check this folder"
  if (!group.captureSupported) return "No sessions ready to upload"
  return null
}

/** Give a short warning and its optional action room to wrap independently. */
function CloudFolderWarning({
  id,
  children,
  action,
}: {
  id?: string
  children: ReactNode
  action?: ReactNode
}) {
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
      <p
        id={id}
        role="alert"
        className="flex min-h-8 min-w-0 items-center type-footnote text-system-red-text"
      >
        <span className="flex min-w-0 items-start gap-2">
          <span className="flex h-[1lh] shrink-0 items-center" aria-hidden="true">
            <CircleAlert size={15} />
          </span>
          <span className="min-w-0 wrap-anywhere">{children}</span>
        </span>
      </p>
      {action}
    </div>
  )
}

/** Show loading in the same columns as the folder list, without implying a count. */
function CloudFolderLoadingRow({ message }: { message: string }) {
  return (
    <div className="grid grid-cols-[auto_minmax(0,1fr)] items-start gap-x-3 gap-y-2 py-2 @min-[30rem]:grid-cols-[auto_minmax(0,1fr)_minmax(0,12rem)]">
      <Folder size={16} className="mt-0.5 shrink-0 text-label-secondary" aria-hidden />
      <div className="min-w-0">
        <p className="type-callout text-label-secondary" role="status">
          {message}
        </p>
        <Skeleton className="mt-2 h-3 w-32 max-w-full motion-reduce:animate-none" />
      </div>
      <Skeleton className="col-start-2 h-5 w-8 motion-reduce:animate-none @min-[30rem]:col-start-3 @min-[30rem]:justify-self-end" />
    </div>
  )
}

/** Reserve Settings rows until their first read settles. Do not show guessed controls. */
function CloudSettingsLoading({
  account,
  uploadControl,
  folders,
  folderRowId,
}: {
  account: boolean
  uploadControl: boolean
  folders: boolean
  folderRowId: string | undefined
}) {
  return (
    <>
      <div aria-busy="true">
        {account && (
          <div className="flex items-start justify-between gap-3 px-4 py-3">
            <div className="min-w-0 space-y-2">
              <Skeleton className="h-4 w-40 max-w-full motion-reduce:animate-none" />
              <Skeleton className="h-3 w-20 motion-reduce:animate-none" />
            </div>
            <Skeleton className="h-6 w-16 shrink-0 motion-reduce:animate-none" />
          </div>
        )}
        {uploadControl && (
          <SettingsRow
            searchId="cloudUpload"
            className="border-t border-separator"
            trailing={<Skeleton className="h-5 w-8 motion-reduce:animate-none" />}
          />
        )}
        {folders && (
          <SettingsRow
            searchId="cloudFolders"
            id={folderRowId}
            role="group"
            aria-label="Cloud folders"
            className="@container border-t border-separator"
          >
            <Skeleton className="mt-1 h-3 w-64 max-w-full motion-reduce:animate-none" />
            <div className="mt-3 grid min-h-32 @min-[30rem]:min-h-24">
              {["w-32", "w-24"].map((width) => (
                <div
                  key={width}
                  className="grid grid-cols-[auto_minmax(0,1fr)_auto] items-start gap-3 py-2"
                >
                  <Skeleton className="h-4 w-4 motion-reduce:animate-none" />
                  <div className="min-w-0 space-y-2">
                    <Skeleton
                      className={`h-3 max-w-full motion-reduce:animate-none ${width}`}
                    />
                    <Skeleton className="h-3 w-40 max-w-full motion-reduce:animate-none" />
                  </div>
                  <Skeleton className="h-5 w-8 motion-reduce:animate-none" />
                </div>
              ))}
            </div>
          </SettingsRow>
        )}
      </div>
      <footer className="grid grid-cols-[minmax(0,1fr)_auto] items-start gap-x-4 border-t border-separator px-4 py-2 type-footnote text-label-secondary">
        <p role="status" className="flex min-h-8 items-center">
          Loading Cloud settings…
        </p>
        <button
          type="button"
          className="ui-push-button min-h-8 min-w-28 disabled:bg-surface-tertiary disabled:text-label-secondary"
          disabled
        >
          Sync now
        </button>
      </footer>
    </>
  )
}

function RetryUploadButton({
  label,
  busy,
  retrying,
  foldersId,
  retry,
}: {
  label: string
  busy: boolean
  retrying: boolean
  foldersId: string
  retry: () => Promise<void>
}) {
  return (
    <button
      type="button"
      className="ui-push-button min-h-8 aria-disabled:opacity-50"
      aria-label={label}
      aria-disabled={busy || undefined}
      aria-busy={retrying || undefined}
      onClick={(event) => {
        if (!busy) void changeFolderWithFocus(event.currentTarget, foldersId, undefined, retry)
      }}
    >
      {retrying ? "Retrying uploads…" : "Retry saved uploads"}
    </button>
  )
}

/** Copy the visible, safe failure summary without including session or account data. */
function CopyUploadDetailsButton({ message }: { message: string }) {
  const [state, setState] = useState<"copying" | "copied" | "failed">()
  return (
    <>
      <button
        type="button"
        className="ui-push-button min-h-8 aria-disabled:opacity-50"
        aria-disabled={state === "copying" || undefined}
        onClick={() => {
          if (state === "copying") return
          setState("copying")
          void writeClipboardText(`Antiburn Cloud\n${message}`).then(
            () => setState("copied"),
            () => setState("failed"),
          )
        }}
      >
        {state === "copied" ? "Upload details copied" : "Copy upload details"}
      </button>
      {state === "failed" && (
        <p role="alert" className="basis-full text-system-red-text">
          Could not copy upload details. Try again.
        </p>
      )}
    </>
  )
}

/** Keep dashboard feedback only while the current account can open the shortcut. */
function CloudDashboardShortcut({ open }: { open: () => Promise<void> }) {
  const [opening, setOpening] = useState(false)
  const [failed, setFailed] = useState(false)
  return (
    <>
      <button
        type="button"
        className="inline-flex items-center gap-1 rounded-control border-0 bg-transparent p-0 underline underline-offset-2 hover:text-label aria-disabled:opacity-50"
        aria-disabled={opening || undefined}
        onClick={() => {
          if (opening) return
          setOpening(true)
          setFailed(false)
          void open()
            .catch(() => setFailed(true))
            .finally(() => setOpening(false))
        }}
      >
        Open Cloud dashboard <ArrowUpRight size={13} aria-hidden="true" />
      </button>
      {failed && (
        <p className="basis-full text-system-red-text" role="alert">
          Could not open the Cloud dashboard. Try again.
        </p>
      )}
    </>
  )
}

function CloudFolderPauseControl({ snapshot, saving, pause }: FolderSyncSettingsControls) {
  return snapshot.hasApprovals ? (
    <SettingsToggleRow
      searchId="cloudUpload"
      checked={snapshot.deviceUploadEnabled}
      aria-busy={saving || undefined}
      disabled={saving || (!snapshot.deviceUploadEnabled && snapshot.availability !== "ready")}
      onChange={(enabled) => pause(!enabled)}
    />
  ) : null
}

/** Keep sign-out available when folder setup fails. */
export function CloudAccount({
  session,
  value,
  children,
  folderRowId,
  uploadSwitchRowId,
  unifiedFolders = false,
}: {
  session: CloudSession
  value: CloudViewSnapshot
  /** The caller owns the upload switch and its saved-policy gate. */
  children?: ReactNode
  /** Lets the upload control guide the user to folder setup. */
  folderRowId?: string
  unifiedFolders?: boolean
  /** The row ID when the caller renders an upload switch. */
  uploadSwitchRowId?: string | undefined
}) {
  const [retryingSignInRead, setRetryingSignInRead] = useState(false)
  const [refreshingWorkspaces, setRefreshingWorkspaces] = useState(false)
  const exactFolderSync = value.cloud.folderSyncVersion === 1
  const folderSyncBinding = cloudFolderSyncBinding(value.cloud)
  const folderSyncPort = session.folderSyncPort
  const accessUpdateWaiting = value.cloud.accessUpdate === "waiting"
  const waitingForBrowser = value.cloud.status === "opening" || value.cloud.status === "waiting"
  const checkingSignIn = value.cloud.status === "returned"
  const readFailed =
    value.loaded && value.accountReadFailed && !value.cloud.identity && !waitingForBrowser
  const checkingAgain = retryingSignInRead && !value.cloud.identity
  const checkingAccount = !value.loaded || checkingAgain
  const needsSignOut =
    !!value.cloud.identity ||
    value.cloud.status === "reauth_required" ||
    value.cloud.status === "credential_failed"
  const workspaceCount =
    value.cloud.status === "signed_in" && !value.projects?.error
      ? value.projects?.workspaces?.length
      : undefined
  const verifiedAccount =
    value.cloud.status === "signed_in" &&
    !!value.cloud.identity &&
    personalCloudDestination(value.cloud.destination ?? null)
  const canRefreshWorkspaces = verifiedAccount && !exactFolderSync
  const showDashboard = verifiedAccount && value.cloud.dashboardAvailable
  const accountMessage = readFailed
    ? "Could not check Cloud sign-in."
    : (value.error ??
      (waitingForBrowser
        ? cloudStatusMessage("waiting")
        : !["idle", "signed_in", "signed_out"].includes(value.cloud.status)
          ? cloudStatusMessage(value.cloud.status)
          : null))
  if (!value.loaded)
    return (
      <>
        <CloudSettingsLoading
          account
          uploadControl={!!children}
          folders={!unifiedFolders}
          folderRowId={folderRowId}
        />
      </>
    )
  const loadingSyncStatus =
    !exactFolderSync &&
    value.cloud.status === "signed_in" &&
    personalCloudDestination(value.cloud.destination ?? null) &&
    !value.ongoing &&
    !value.projects?.loaded &&
    !value.projects?.error &&
    !value.projects?.refreshError &&
    !value.cloud.setupError &&
    !value.error
  return (
    <>
      <div className="flex items-start justify-between gap-3 px-4 py-3">
        {value.cloud.identity && (
          <CloudAccountAvatar variant="settings" avatarUrl={value.cloud.identity.avatarUrl} />
        )}
        <div className="min-w-0 flex-1">
          <p
            className="type-headline text-label wrap-anywhere"
            role={checkingAccount ? "status" : undefined}
          >
            {checkingAccount
              ? "Checking Cloud sign-in…"
              : readFailed
                ? "Cloud account"
                : value.cloud.identity
                  ? `Signed in as ${value.cloud.identity.login}`
                  : value.cloud.authEnabled
                    ? "Not signed in"
                    : "Antiburn Cloud is coming soon"}
          </p>
          {value.cloud.identity &&
            (workspaceCount !== undefined || canRefreshWorkspaces || showDashboard) && (
              <div className="mt-1 flex flex-wrap items-center gap-x-3 type-footnote text-label-secondary">
                {workspaceCount !== undefined && (
                  <p aria-live="polite">
                    {workspaceCount} {workspaceCount === 1 ? "workspace" : "workspaces"}
                  </p>
                )}
                {canRefreshWorkspaces && (
                  <button
                    type="button"
                    className="rounded-control border-0 bg-transparent p-0 underline underline-offset-2 hover:text-label aria-disabled:opacity-50"
                    aria-disabled={refreshingWorkspaces || undefined}
                    aria-busy={refreshingWorkspaces || undefined}
                    onClick={() => {
                      if (refreshingWorkspaces) return
                      setRefreshingWorkspaces(true)
                      void session
                        .retryFolderScope()
                        .finally(() => setRefreshingWorkspaces(false))
                    }}
                  >
                    Refresh workspaces
                  </button>
                )}
                {showDashboard && (
                  <CloudDashboardShortcut
                    key={value.cloud.identity.id}
                    open={session.openDashboard}
                  />
                )}
              </div>
            )}
          {accountMessage && (
            <p
              className={`type-footnote ${value.error ? "text-system-red-text" : "text-label-secondary"}`}
              role={value.error ? "alert" : "status"}
            >
              {accountMessage}
            </p>
          )}
        </div>
        {(readFailed || checkingAgain) && (
          <button
            className="ui-push-button shrink-0"
            disabled={retryingSignInRead}
            onClick={() => {
              setRetryingSignInRead(true)
              void session.load().finally(() => setRetryingSignInRead(false))
            }}
          >
            Check again
          </button>
        )}
        {!checkingAccount && !readFailed && !value.cloud.authEnabled && !needsSignOut && (
          <button
            className="inline-flex min-h-10 shrink-0 items-center gap-1 rounded-control type-callout text-label-secondary hover:text-label disabled:opacity-50"
            disabled={value.accountBusy}
            onClick={() => void session.begin()}
          >
            Learn more <ArrowUpRight size={13} aria-hidden="true" />
          </button>
        )}
        {!checkingAccount &&
          value.cloud.authEnabled &&
          !readFailed &&
          !value.cloud.identity &&
          !accessUpdateWaiting &&
          !checkingSignIn && (
            <button
              className="ui-push-button shrink-0 aria-disabled:opacity-50"
              aria-disabled={value.accountBusy || undefined}
              onClick={() => {
                if (value.accountBusy) return
                void (waitingForBrowser ? session.cancel() : session.begin())
              }}
            >
              {waitingForBrowser ? "Cancel sign-in" : cloudGithubSignInLabel}
            </button>
          )}
        {needsSignOut && (
          <button
            className="ui-push-button shrink-0"
            disabled={value.accountBusy}
            onClick={() => void session.signOut()}
          >
            Sign out
          </button>
        )}
      </div>
      {(value.cloud.status === "signed_in" || accessUpdateWaiting) && (
        <DeviceAccessUpdate
          value={value.cloud}
          busy={value.busy}
          update={session.begin}
          cancel={session.cancel}
        />
      )}
      {!exactFolderSync && !loadingSyncStatus && children && (
        <div className="border-t border-separator">{children}</div>
      )}
      {exactFolderSync ? (
        folderSyncBinding && folderSyncPort ? (
          <CloudFolderSyncHost
            key={JSON.stringify(folderSyncBinding)}
            port={folderSyncPort}
            binding={folderSyncBinding}
            wrapEditor={(editor, loading) => (
              <SettingsRow
                searchId="cloudFolders"
                id={folderRowId}
                aria-busy={loading}
                className="border-t border-separator"
              >
                {editor}
              </SettingsRow>
            )}
            settingsControls={CloudFolderPauseControl}
          />
        ) : (
          <SettingsRow
            searchId="cloudFolders"
            id={folderRowId}
            className="border-t border-separator"
            description={
              value.cloud.status === "signed_in"
                ? "Cloud folder setup is unavailable."
                : "Sign in to manage Cloud folders."
            }
          />
        )
      ) : loadingSyncStatus ? (
        <>
          <CloudSettingsLoading
            account={false}
            uploadControl={!!children}
            folders={!unifiedFolders}
            folderRowId={folderRowId}
          />
        </>
      ) : (
        <CloudProjectsAccount
          session={session}
          value={value}
          folderRowId={folderRowId}
          uploadSwitchRowId={uploadSwitchRowId}
          unifiedFolders={unifiedFolders}
        />
      )}
    </>
  )
}

/** Keep new folders and workspace changes local until the primary sync action.
 * A saved switch can turn off uploads immediately.
 */
function CloudProjectsAccount({
  session,
  value,
  folderRowId,
  uploadSwitchRowId,
  unifiedFolders = false,
}: {
  session: CloudSession
  value: CloudViewSnapshot
  folderRowId?: string | undefined
  uploadSwitchRowId?: string | undefined
  unifiedFolders?: boolean
}) {
  const fallbackFolderRowId = useId()
  const uploadActionWarningId = useId()
  const folderWarningId = useId()
  const foldersId = folderRowId ?? fallbackFolderRowId
  const [saveTeam, setSaveTeam] = useState<{
    accountId: string
    destinationId: string
    revision: string | null
  }>()
  const [syncPhase, setSyncPhase] = useState<"saving" | "starting">()
  const [checkingWorkspaces, setCheckingWorkspaces] = useState(false)
  const [folderMove, setFolderMove] = useState<{
    accountId: string
    groupId: string
    confirmationKey: string | undefined
    from: string
    to: string | undefined
    sourceRevision: string
  }>()
  const projects = value.projects
  const policy = value.ongoing
  const identity = value.cloud.identity
  const hasConsent = policy?.consentVersion === "desktop-project-sync-v1"
  const storageUnknown = cloudUploadStatusUnknown(policy)
  const starting = value.sync.status === "starting"
  const syncPending = starting || !!syncPhase
  const syncActionBusy = value.busy || syncPending || !!value.retryingUpload
  if (!identity || value.cloud.status !== "signed_in") return null
  const accountId = identity.id
  const personal = personalCloudDestination(value.cloud.destination ?? null)
  if (!personal) {
    const isTeam = value.cloud.destination?.kind === "team"
    if (value.error && isTeam) return null
    return (
      <>
        <div className="flex flex-wrap items-center gap-2 px-4 py-3">
          {!value.error && (
            <p className="type-footnote text-label-secondary" role="status">
              {isTeam
                ? "Personal uploads are unavailable for this connection."
                : "Could not verify your Cloud workspaces."}
            </p>
          )}
          {!isTeam && (
            <button
              className="ui-push-button"
              disabled={checkingWorkspaces}
              aria-busy={checkingWorkspaces || undefined}
              onClick={() => {
                setCheckingWorkspaces(true)
                void session.load().finally(() => setCheckingWorkspaces(false))
              }}
            >
              Check again
            </button>
          )}
        </div>
      </>
    )
  }
  const checkingUploadStatus =
    projects?.loading ||
    (projects?.retrying && (!projects.retryStage || projects.retryStage === "setup"))
  const uploadError = storageUnknown
    ? checkingUploadStatus
      ? null
      : "Could not read saved uploads. Saved files are kept."
    : policy
      ? savedUploadError(policy)
      : null
  const visibleGroups = projects?.groups.filter((group) => group.memberPaths.length > 0)
  const empty =
    projects?.loaded &&
    !projects.loading &&
    !projects.error &&
    !projects.refreshError &&
    !projects.scopeInvalid &&
    !projects.hasMore &&
    !projects.partial &&
    !value.cloud.setupError &&
    !value.error &&
    !visibleGroups?.length
  const teamPolicies = Object.entries(value.teamStatuses ?? {})
  const confirmableTeams = teamPolicies.filter(([id]) => teamFoldersToConfirm(value, id))
  const reviewChoice = saveTeam?.accountId === identity.id ? saveTeam : undefined
  const showTeamChoice = confirmableTeams.length > 1 || !!reviewChoice
  const savedTeamToConfirm = showTeamChoice
    ? confirmableTeams.find(
        ([id, team]) =>
          id === reviewChoice?.destinationId && team.policyRevision === reviewChoice.revision,
      )
    : confirmableTeams[0]
  const savedTeamPolicies = teamPolicies.filter(
    ([, team]) => team.projects.length > 0 || !!team.savedFolders?.length,
  )
  const hasTeamFolders = savedTeamPolicies.length > 0
  const hasSavedFolders =
    hasTeamFolders || !!policy?.projects.length || !!policy?.savedFolders?.length
  const hasSavedPolicy = hasConsent || teamPolicies.length > 0
  const multipleWorkspaces = (projects?.workspaces?.length ?? 0) > 1
  const personalId = personal.id
  const savedTeams = (id: string) =>
    teamPolicies.filter(([, policy]) => session.projectHasSavedPermission(id, policy, true))
  const moveGroup = projects?.groups.find(
    (group) =>
      folderMove?.accountId === identity.id &&
      folderMove.groupId === group.id &&
      folderMove.confirmationKey === displayedProjectConfirmationKey(group) &&
      !group.discoveryStale &&
      !group.discoveryMissing &&
      group.groupingComplete !== false &&
      projects.workspaces?.some(({ id }) => id === folderMove.from),
  )
  const move =
    moveGroup &&
    folderMove &&
    (folderMove.from === personalId
      ? session.projectHasSavedPermission(moveGroup.id, undefined, true)
      : savedTeams(moveGroup.id).some(([id]) => id === folderMove.from))
      ? folderMove
      : undefined
  const cachedMove =
    folderMove?.accountId === identity.id &&
    projects?.groups.some(
      (group) =>
        group.id === folderMove.groupId && group.discoveryStale && group.previouslyEligible,
    )
      ? folderMove
      : undefined
  const moveTargetUnavailable =
    !!move?.to && !projects?.workspaces?.some(({ id }) => id === move.to)
  const moveSourcePolicy = (snapshot: CloudViewSnapshot, from: string) =>
    uploadPolicy(snapshot, from === personalId ? undefined : from)
  const moveSourceChanged =
    !!move && moveSourcePolicy(value, move.from)?.policyRevision !== move.sourceRevision
  const showsSavedFolder = (
    group: CloudProjectGroup,
    policy: CloudOngoingStatus,
    folder: NonNullable<CloudOngoingStatus["savedFolders"]>[number],
  ) =>
    matchesSavedFolderRule(group, policy, folder) &&
    session.projectHasSavedPermission(group.id, policy, true)
  const teamName = (id: string, policy: CloudOngoingStatus) =>
    projects?.workspaces?.find((workspace) => workspace.id === id)?.name ??
    policy.workspaceName ??
    `Team workspace (${id})`
  const savedTeamControl = (
    folderId: string,
    label: string,
    team: string,
    teamPolicy: CloudOngoingStatus,
    descriptionId?: string,
    showTeamName = true,
  ) => {
    const controlLabel = `${label} to ${teamName(team, teamPolicy)}`
    return (
      <div key={team} data-cloud-workspace={team} className="flex min-w-0 items-center gap-2">
        {showTeamName && (
          <span className="min-w-0 type-footnote text-label-secondary wrap-anywhere">
            {teamName(team, teamPolicy)}
          </span>
        )}
        {!teamPolicy.policyRevision ? (
          <FolderUploadState>Saved</FolderUploadState>
        ) : (
          <ToggleSwitch
            aria-label={controlLabel}
            aria-describedby={descriptionId}
            checked
            aria-disabled={folderControlsBusy}
            onCheckedChange={(next) => {
              if (next) return
              const active = document.activeElement
              void changeFolderWithFocus(
                active?.getAttribute("aria-label") === controlLabel ? active : null,
                foldersId,
                folderId,
                async () => {
                  await session.setSavedProject(value, folderId, false, team)
                },
              )
            }}
          />
        )}
      </div>
    )
  }
  const waitingForFolders =
    !projects?.loaded && !projects?.error && !projects?.retrying && !value.cloud.setupError
  const exactTeamFolders = teamPolicies.flatMap(([team, policy]) =>
    (policy.savedFolders ?? [])
      .filter(
        (folder) =>
          policy.status === "reauth_required" ||
          !visibleGroups?.some((group) => showsSavedFolder(group, policy, folder)),
      )
      .map((folder) => ({ ...folder, team, policy })),
  )
  const exactPersonalFolders =
    policy?.savedFolders?.filter(
      (folder) => !visibleGroups?.some((group) => showsSavedFolder(group, policy, folder)),
    ) ?? []
  const coldFolderLoad =
    (waitingForFolders ||
      (projects?.loading && !projects.error) ||
      (projects?.retrying && projects.partial && !projects.hasMore && !projects.error)) &&
    !visibleGroups?.length &&
    !exactPersonalFolders.length &&
    !exactTeamFolders.length
  const retryingFolders = projects?.retrying && projects.retryStage !== undefined
  const showFolderRetryStatus = retryingFolders && !coldFolderLoad && !visibleGroups?.length
  const selected = (id: string) =>
    savedTeams(id).length > 0 ||
    session.projectHasSavedPermission(id, undefined, true) ||
    (hasSavedPolicy ? !!projects?.targets?.[id] : (projects?.choices[id] ?? true))
  const draftFolders = unifiedFolders
    ? []
    : (projects?.groups.filter(
        (group) =>
          group.captureSupported &&
          selected(group.id) &&
          !session.projectHasSavedPermission(group.id, undefined, true) &&
          !savedTeams(group.id).length,
      ) ?? [])
  const draftTargets = new Set(
    draftFolders.map(({ id }) => projects?.targets?.[id] ?? personalId),
  )
  const unavailableTarget = [...draftTargets].some(
    (id) =>
      id !== personalId && !projects?.workspaces?.some((workspace) => workspace.id === id),
  )
  const confirmTeam = draftFolders.length
    ? draftTargets.size === 1
      ? confirmableTeams.find(([id]) => draftTargets.has(id))
      : undefined
    : savedTeamToConfirm
  const startableFolder =
    draftFolders.length > 0 && draftTargets.size === 1 && !unavailableTarget
  const savedSourceToReview =
    !draftFolders.length && !confirmTeam && policy?.sourceConfirmationRequired
      ? projects?.groups.find((group) => session.projectHasReviewableSource(group.id))
      : undefined
  const canSave = move
    ? !storageUnknown &&
      value.cloud.captureEnabled &&
      !value.cloud.setupError &&
      projects?.loaded &&
      !projects.loading &&
      !projects.scopeInvalid &&
      !projects.error &&
      !moveTargetUnavailable &&
      !moveSourceChanged
    : (!!confirmTeam && !draftFolders.length) ||
      (!storageUnknown &&
        value.cloud.captureEnabled &&
        !value.cloud.setupError &&
        projects?.loaded &&
        !projects.loading &&
        !projects.scopeInvalid &&
        !projects.error &&
        (startableFolder || !!savedSourceToReview))
  const syncPolicies = [
    ...(policy && (!hasTeamFolders || policy.projects.length || policy.savedFolders?.length)
      ? [policy]
      : []),
    ...savedTeamPolicies
      .filter(([id]) => projects?.workspaces?.some((workspace) => workspace.id === id))
      .map(([, team]) => team),
  ]
  const { policies: progressPolicies, folderPolicies } = workspaceProgressPolicies(value)
  const scanPolicies = progressPolicies.filter(canShowScanProgress)
  const workingPolicies = progressPolicies.filter(
    (policy) => value.deviceUploadEnabled === true && syncActivityReported(policy),
  )
  const activePolicies = workingPolicies.filter(canShowScanProgress)
  const unverifiedTeamActivity =
    value.deviceUploadEnabled === true &&
    !projects?.workspaces &&
    !projects?.error &&
    !projects?.refreshError
      ? savedTeamPolicies.filter(
          ([, policy]) =>
            policy.storageKnown &&
            !policy.paused &&
            (policy.fullSyncInProgress ||
              policy.backgroundSyncInProgress ||
              policy.backfillInProgress),
        )
      : []
  const unverifiedTeamWorking = unverifiedTeamActivity.length > 0
  const unverifiedTeamOnline = unverifiedTeamActivity.some(
    ([, { status }]) => status !== "offline",
  )
  const scanning = activePolicies.some((policy) => policy.backfillInProgress)
  const hasStagedChoices = !!move || draftFolders.length > 0 || confirmableTeams.length > 0
  const syncWorking = syncPending || unverifiedTeamWorking || workingPolicies.length > 0
  const showSyncActivity = syncPending || unverifiedTeamOnline || activePolicies.length > 0
  const folderControlsBusy = value.busy || syncPhase === "saving"
  const syncActivity =
    syncPhase === "saving"
      ? "Saving folder choices"
      : syncPending && !scanning
        ? "Starting sync"
        : scanning
          ? "Checking folders"
          : syncingSessionsMessage
  const showWorkspaceProgress =
    value.deviceUploadEnabled === true && !projects?.scopeInvalid && !value.cloud.setupError
  const canSummarizeProgress = showWorkspaceProgress && !unverifiedTeamOnline
  const measuredProgress =
    canSummarizeProgress && (scanning || !syncPending)
      ? currentUploadProgressMessage(activePolicies)
      : null
  const syncProgressMessage = showSyncActivity
    ? (measuredProgress ??
      ((syncActivity === syncingSessionsMessage && canSummarizeProgress
        ? savedUploadProgressMessage(activePolicies).join(" • ")
        : "") ||
        syncActivity))
    : null
  const canSubmit =
    !syncPending &&
    !cachedMove &&
    (canSave || (!hasStagedChoices && canSyncSavedFolders(value)))
  const hasUsableFolder =
    canSubmit ||
    (!storageUnknown &&
      !!policy?.policyRevision &&
      (exactPersonalFolders.length > 0 ||
        visibleGroups?.some((group) =>
          session.projectHasSavedPermission(group.id, undefined, true),
        ))) ||
    exactTeamFolders.some(({ policy }) => !!policy.policyRevision) ||
    visibleGroups?.some((group) =>
      savedTeams(group.id).some(([, policy]) => !!policy.policyRevision),
    ) ||
    (value.cloud.captureEnabled &&
      !storageUnknown &&
      !value.cloud.setupError &&
      projects?.loaded &&
      !projects.loading &&
      !projects.error &&
      visibleGroups?.some((group) => !folderUploadUnavailable(group)))
  const folderError = projects?.scopeInvalid
    ? projects.error
    : projects?.loading
      ? null
      : value.cloud.setupError
        ? value.cloud.setupError === cloudCaptureUnsupported
          ? "Uploads are unavailable on this device."
          : "Could not read Cloud folder settings on this device."
        : !hasUsableFolder && !projects?.retrying
          ? (projects?.error ??
            projects?.refreshError ??
            (projects?.loaded && projects.partial && !projects.hasMore
              ? "Could not check session folders."
              : null))
          : null
  const hasError = value.uploadActionError || folderError || uploadError
  const workspaceUnavailable =
    !!projects?.workspaces &&
    savedTeamPolicies.some(
      ([id]) => !projects.workspaces?.some((workspace) => workspace.id === id),
    )
  const idleStatusOptions = {
    policies: syncPolicies,
    deviceEnabled: value.deviceUploadEnabled,
    workspaceUnavailable,
  }
  const blockedSyncStatus =
    unverifiedTeamWorking || workingPolicies.some(({ status }) => status === "offline")
      ? "Cloud offline"
      : confirmableTeams.length
        ? "Review saved folders"
        : null
  const footerStatus =
    syncProgressMessage ?? blockedSyncStatus ?? idleSyncMessage(idleStatusOptions)
  const syncAnnouncement = showSyncActivity
    ? syncActivity
    : (blockedSyncStatus ??
      idleSyncMessage({ ...idleStatusOptions, includeMeasurements: false }))
  const paging = projects?.paging
  const canCheckFolders = !!folderError && value.cloud.setupError !== cloudCaptureUnsupported

  function uploadWarning(
    policy: CloudOngoingStatus,
    error: string | null | undefined,
    teamId?: string,
  ) {
    const canRetry =
      value.cloud.captureEnabled &&
      !value.cloud.setupError &&
      policy.consentVersion === "desktop-project-sync-v1" &&
      showSavedUploadRetry(policy) &&
      (teamId
        ? canRetryTeamUploads(value, teamId)
        : !!policy.policyRevision && canRetryPersonalUploads(value))
    if (!error && !canRetry) return null
    const workspace = teamId ? teamName(teamId, policy) : hasTeamFolders ? "Personal" : null
    let message = error ?? "Saved uploads are ready to retry."
    let action: ReactNode
    const incomplete = policy.recoveryRequiredCount ?? 0
    const failed =
      failedUploadsReported(policy) || (policy.storageKnown && policy.status === "interrupted")
    const mayRetry =
      failed &&
      (incomplete === 0 || policy.fencedCount > 0 || policy.interruptedCount > incomplete)
    const needsFolderReview =
      policy.sourceConfirmationRequired ||
      policy.folderConfirmationRequired ||
      (policy.paused && value.deviceUploadEnabled === true)
    const needsWorkspaceCheck =
      !!teamId && !projects?.workspaces?.some(({ id }) => id === teamId)
    if (canRetry) {
      action = (
        <RetryUploadButton
          label={workspace ? `Retry saved uploads to ${workspace}` : "Retry saved uploads"}
          busy={syncActionBusy}
          retrying={
            value.retryingUpload?.accountId === accountId &&
            value.retryingUpload.destinationId === policy.destinationId
          }
          foldersId={foldersId}
          retry={() =>
            teamId ? session.retryTeamSync(value, teamId) : session.retrySync(value)
          }
        />
      )
    } else if (mayRetry && needsFolderReview) {
      message += " Review the saved folders before retrying."
      action = (
        <button
          type="button"
          className="ui-push-button min-h-8"
          onClick={() => document.getElementById(foldersId)?.focus()}
        >
          Review folders
        </button>
      )
    } else if (mayRetry && value.deviceUploadEnabled === false && uploadSwitchRowId) {
      message += " Uploads are paused on this device."
      action = (
        <button
          type="button"
          className="ui-push-button min-h-8"
          onClick={() =>
            document
              .getElementById(uploadSwitchRowId)
              ?.querySelector<HTMLElement>('[role="switch"]')
              ?.focus()
          }
        >
          Go to upload switch
        </button>
      )
    } else if (
      mayRetry &&
      (policy.status === "offline" ||
        policy.status === "reauth_required" ||
        !policy.policyRevision ||
        needsWorkspaceCheck)
    ) {
      if (needsWorkspaceCheck) message += " Check access to this workspace before retrying."
      else if (!policy.policyRevision) message += " Check the saved folders before retrying."
      action = (
        <button
          type="button"
          className="ui-push-button min-h-8"
          onClick={() => void session.retryFolderScope()}
        >
          Check Cloud
        </button>
      )
    } else if (failed) {
      if (incomplete === 0) message += " Desktop can’t retry these uploads."
      action = <CopyUploadDetailsButton key={message} message={message} />
    }
    return (
      <CloudFolderWarning key={teamId} action={action}>
        {workspace ? `${workspace}: ${message}` : message}
      </CloudFolderWarning>
    )
  }

  const runSavedSync = async () => {
    setSyncPhase("starting")
    try {
      await session.syncNow(value)
    } finally {
      setSyncPhase(undefined)
    }
  }
  const runSync = async (trigger: HTMLButtonElement) => {
    const before = session.getSnapshot()
    if (
      syncActionBusy ||
      !canSubmit ||
      before.contextRevision !== value.contextRevision ||
      confirmationContextKey(before) !== confirmationContextKey(value) ||
      (move && moveSourcePolicy(before, move.from)?.policyRevision !== move.sourceRevision)
    )
      return
    if (!canSave) return runSavedSync()
    const focus = new AbortController()
    const stopFollowingSave = () => focus.abort()
    if (document.activeElement === trigger) {
      document.addEventListener(
        "focusin",
        (event) => {
          if (event.target !== trigger && event.target !== document.body) stopFollowingSave()
        },
        { signal: focus.signal },
      )
      window.addEventListener("blur", stopFollowingSave, { signal: focus.signal })
    } else stopFollowingSave()
    setSyncPhase("saving")
    try {
      await changeFolderWithFocus(
        trigger,
        foldersId,
        move?.groupId ?? (draftFolders.length === 1 ? draftFolders[0]?.id : undefined),
        () =>
          saveAndSync().finally(() => {
            // Commit the retry control before restoring focus.
            flushSync(() => setSyncPhase(undefined))
          }),
      )
      if (
        !focus.signal.aborted &&
        document.activeElement === trigger &&
        session.getSnapshot().uploadActionError
      )
        document.getElementById(uploadActionWarningId)?.scrollIntoView?.({ block: "nearest" })
    } finally {
      stopFollowingSave()
    }

    async function saveAndSync() {
      if (move) {
        const outcome = await session.moveSavedProject(value, move.groupId, move.from, move.to)
        if (outcome === "keep_draft") return
        setFolderMove((pending) => (pending === move ? undefined : pending))
      } else if (
        (await session.startPendingProjects(
          value,
          hasSavedPolicy,
          confirmTeam?.[0],
          savedSourceToReview?.id,
        )) !== true
      )
        return
      const current = session.getSnapshot()
      if (
        current.busy ||
        current.uploadActionError ||
        current.cloud.status !== "signed_in" ||
        current.cloud.identity?.id !== accountId ||
        current.cloud.destination?.kind !== "personal" ||
        current.cloud.destination.id !== personalId
      )
        return

      const savedTeamId = confirmTeam?.[0] ?? [...draftTargets].find((id) => id !== personalId)
      if (
        !move &&
        savedTeamId &&
        !current.projects?.workspaces?.some(
          ({ id, kind }) => id === savedTeamId && kind === "team",
        )
      )
        return

      // A finished move can clear the draft without changing the saved policy.
      const savedMoveChange = (groupId: string, destinationId: string, added: boolean) => {
        const teamId = destinationId === personalId ? undefined : destinationId
        const updated = uploadPolicy(current, teamId)
        const previous = uploadPolicy(before, teamId)
        const revision = updated?.policyRevision
        return (
          updated?.consentVersion === "desktop-project-sync-v1" &&
          !!revision &&
          (revision !== previous?.policyRevision ||
            previous.consentVersion !== updated.consentVersion) &&
          matchesUploadPolicy(updated, { accountId, destinationId }, revision) &&
          (!teamId ||
            current.projects?.workspaces?.some(
              ({ id, kind }) => id === teamId && kind === "team",
            )) &&
          session.projectHasSavedPermission(groupId, updated, true) === added
        )
      }
      if (
        move &&
        (current.projects?.scopeInvalid ||
          !current.projects?.groups.some(
            (group) =>
              group.id === move.groupId &&
              displayedProjectConfirmationKey(group) === move.confirmationKey &&
              !group.discoveryStale,
          ) ||
          !savedMoveChange(move.groupId, move.from, false) ||
          (move.to && !savedMoveChange(move.groupId, move.to, true)))
      )
        return
      if (!canSyncSavedFolders(current)) return
      setSyncPhase("starting")
      await session.syncNow(current)
    }
  }
  const saveRecovery = folderSaveRecovery(value.uploadActionError)
  const scanRetry = value.uploadActionError === "Could not start sync."
  const canRetryAction = scanRetry ? canSyncSavedFolders(value) : canSave && !scanning
  const saveRecoveryLabel =
    saveRecovery === "retry" && canRetryAction
      ? "Try again"
      : saveRecovery === "retry"
        ? "Check Cloud"
        : "Review folders"
  const checkFoldersInPrimary = canCheckFolders && !saveRecovery && !canSubmit
  const primaryBlocked = !saveRecovery && !canSubmit && !checkFoldersInPrimary
  const primaryBusy = syncPending || unverifiedTeamWorking || (syncWorking && primaryBlocked)
  const primaryLabel = primaryBusy
    ? "Syncing"
    : saveRecovery
      ? saveRecoveryLabel
      : checkFoldersInPrimary
        ? "Check again"
        : hasSavedFolders
          ? "Sync now"
          : "Start syncing"
  const keepPrimaryFocusable = syncActionBusy || (primaryBlocked && !!projects?.loading)
  const recoverFolderSave = async () => {
    if (saveRecoveryLabel === "Check Cloud") {
      await session.retryFolderScope()
    } else {
      document.getElementById(foldersId)?.focus()
      if (saveRecovery === "refresh") await session.retryFolderScope()
    }
    session.clearUploadActionError(value.uploadActionError)
  }
  const workspaceProgress =
    !unifiedFolders && showWorkspaceProgress
      ? scanPolicies.flatMap((policy) => {
          const id = policy.destinationId
          const scan = destinationScan(policy)
          if (!scan || (!scan.active && (syncPending || syncActivityReported(policy))))
            return []
          return [
            <CloudWorkspaceProgress
              key={id}
              workspace={id === personalId ? "Personal" : teamName(id, policy)}
              scan={scan.label}
              progress={scan.progress}
            />,
          ]
        })
      : []
  return (
    <>
      {!unifiedFolders && (
        <SettingsRow
          searchId="cloudFolders"
          id={foldersId}
          role="group"
          aria-label="Cloud folders"
          className="@container border-t border-separator"
          description={`Uploads include full sessions from approved folders.${draftFolders.some((group) => group.repositoryWide) || (move?.to && moveGroup?.repositoryWide) ? " Matching Git checkouts are included." : ""}`}
        >
          {!!visibleGroups?.length && projects?.loading && !projects.scopeInvalid && (
            <p className="mt-2 type-footnote text-label-secondary" role="status">
              {retryingFolders
                ? cloudDiscoveryRetryMessage(projects.retryStage)
                : "Checking Cloud workspace access…"}
            </p>
          )}
          <div className="grid min-h-32 @min-[30rem]:min-h-24">
            <CloudFolderList groups={visibleGroups}>
              {projects &&
                visibleGroups?.map((group) => {
                  const teams = savedTeams(group.id)
                  const displayedTeams = teams.filter(
                    ([, team]) =>
                      !team.savedFolders ||
                      (team.status !== "reauth_required" &&
                        team.savedFolders.some((folder) =>
                          showsSavedFolder(group, team, folder),
                        )),
                  )
                  const savedPersonal = session.projectHasSavedPermission(
                    group.id,
                    undefined,
                    true,
                  )
                  const unverifiedGroup =
                    group.discoveryStale ||
                    group.discoveryMissing ||
                    group.groupingComplete === false
                  const savedDestination =
                    teams.length === 0 && savedPersonal
                      ? personalId
                      : !savedPersonal && teams.length === 1
                        ? displayedTeams[0]?.[0]
                        : undefined
                  const syncFound = savedDestination
                    ? folderSyncFoundCount(group, folderPolicies.get(savedDestination))
                    : undefined
                  const cachedChoice = !!(
                    group.discoveryStale &&
                    group.previouslyEligible &&
                    !storageUnknown &&
                    !projects.scopeInvalid &&
                    !projects.error &&
                    !value.cloud.setupError
                  )
                  const displayedMove =
                    cachedChoice && cachedMove && cachedMove.from === savedDestination
                      ? cachedMove
                      : move
                  const pendingMove =
                    displayedMove?.groupId === group.id ? displayedMove : undefined
                  const sourceRevision =
                    savedDestination &&
                    moveSourcePolicy(value, savedDestination)?.policyRevision
                  const showMovePicker =
                    !value.cloud.setupError &&
                    !projects.scopeInvalid &&
                    (multipleWorkspaces || !!pendingMove) &&
                    !!savedDestination &&
                    !!sourceRevision &&
                    projects.workspaces?.some(({ id }) => id === savedDestination) &&
                    ((!unverifiedGroup && group.captureSupported) || cachedChoice)
                  const showChoice = showMovePicker || teams.length === 0 || savedPersonal
                  const descriptionId = `cloud-settings-folder-${encodeURIComponent(group.id)}`
                  if (!showChoice && displayedTeams.length === 0) return null
                  const showPersonal =
                    !showMovePicker && savedPersonal && (teams.length > 0 || multipleWorkspaces)
                  const draftTarget = projects.targets?.[group.id]
                  const pickWorkspace =
                    showMovePicker ||
                    (!savedPersonal &&
                      (multipleWorkspaces || (!!draftTarget && draftTarget !== personalId)))
                  const label = `Sync ${group.name}: ${group.path}`
                  const controlLabel = showPersonal ? `${label} to Personal` : label
                  const hasSavedControl = !!savedDestination || savedPersonal
                  const unavailable =
                    hasSavedControl || cachedChoice ? null : folderUploadUnavailable(group)
                  const controlMessage =
                    unavailable ??
                    (storageUnknown
                      ? "Sync status unavailable"
                      : (savedPersonal && !policy?.policyRevision) ||
                          (showMovePicker && move && !pendingMove)
                        ? "Saved"
                        : !hasSavedControl && projects.loading
                          ? "Not ready"
                          : !hasSavedControl &&
                              (value.cloud.setupError ||
                                projects.error ||
                                projects.scopeInvalid)
                            ? "Uploads unavailable"
                            : null)
                  return (
                    <div
                      key={group.id}
                      data-cloud-folder={group.id}
                      className="grid grid-cols-[auto_minmax(0,1fr)] items-start gap-x-3 gap-y-2 py-2 @min-[30rem]:grid-cols-[auto_minmax(0,1fr)_minmax(0,12rem)]"
                    >
                      <Folder
                        size={16}
                        className="mt-0.5 shrink-0 text-label-secondary"
                        aria-hidden
                      />
                      <div className="min-w-0 type-callout text-label">
                        <strong className="block wrap-anywhere">{group.name}</strong>
                        <CloudProjectFolderSummary
                          id={descriptionId}
                          group={group}
                          homeDirectory={value.homeDirectory}
                          syncFound={syncFound}
                          stackPath
                        />
                      </div>
                      <div className="col-start-2 flex min-w-0 max-w-full flex-col items-start gap-2 @min-[30rem]:col-start-3 @min-[30rem]:items-end">
                        {!showMovePicker &&
                          displayedTeams.map(([team, teamPolicy]) =>
                            savedTeamControl(group.id, label, team, teamPolicy, descriptionId),
                          )}
                        {showChoice && (
                          <div
                            data-cloud-workspace={
                              showMovePicker
                                ? savedDestination
                                : savedPersonal
                                  ? personalId
                                  : undefined
                            }
                            className="flex min-w-0 max-w-full items-center gap-2"
                          >
                            {showPersonal && (
                              <span className="type-footnote text-label-secondary">
                                Personal
                              </span>
                            )}
                            {controlMessage && (!pickWorkspace || unavailable) ? (
                              <FolderUploadState>{controlMessage}</FolderUploadState>
                            ) : (
                              <CloudFolderSyncControl
                                label={controlLabel}
                                descriptionId={descriptionId}
                                selected={
                                  pendingMove
                                    ? !!pendingMove.to
                                    : savedPersonal ||
                                      ((!unverifiedGroup || cachedChoice) && selected(group.id))
                                }
                                showSelectedWorkspaceLabel
                                keepWorkspacePicker={!!pendingMove}
                                workspaces={pickWorkspace ? projects.workspaces : undefined}
                                destinationId={personalId}
                                selectedWorkspace={
                                  showMovePicker
                                    ? (pendingMove?.to ?? savedDestination)
                                    : pickWorkspace
                                      ? draftTarget
                                      : undefined
                                }
                                disabled={
                                  !!controlMessage || !!(showMovePicker && projects.loading)
                                }
                                disableWorkspaceOptions={cachedChoice}
                                disableOffOption={cachedChoice && !!showMovePicker}
                                busy={
                                  folderControlsBusy ||
                                  (cachedChoice && !pickWorkspace && !savedPersonal)
                                }
                                onSelect={(next, workspace) => {
                                  if (
                                    folderControlsBusy ||
                                    (cachedChoice && (next || showMovePicker))
                                  )
                                    return
                                  if (showMovePicker && savedDestination && sourceRevision) {
                                    const to = next ? workspace : undefined
                                    setFolderMove(
                                      to === savedDestination
                                        ? undefined
                                        : {
                                            accountId: identity.id,
                                            groupId: group.id,
                                            confirmationKey:
                                              displayedProjectConfirmationKey(group),
                                            from: savedDestination,
                                            to,
                                            sourceRevision,
                                          },
                                    )
                                  } else if (savedPersonal) {
                                    const active = document.activeElement
                                    void changeFolderWithFocus(
                                      active?.getAttribute("aria-label") === controlLabel
                                        ? active
                                        : null,
                                      foldersId,
                                      group.id,
                                      async () => {
                                        await session.setSavedProject(value, group.id, next)
                                      },
                                    )
                                  } else
                                    session.selectProject(
                                      group.id,
                                      next,
                                      next ? (workspace ?? personalId) : undefined,
                                      true,
                                    )
                                }}
                              />
                            )}
                          </div>
                        )}
                      </div>
                    </div>
                  )
                })}
              {(exactPersonalFolders.length > 0 || exactTeamFolders.length > 0) && (
                <details className="py-2">
                  <summary className="cursor-pointer type-footnote text-label-secondary">
                    Manage other saved folders
                  </summary>
                  <div className="mt-2 flex flex-col divide-y divide-separator">
                    {exactPersonalFolders.map(({ groupId, path }) => (
                      <div
                        key={`personal:${groupId}`}
                        data-exact-folder={path}
                        data-cloud-workspace={personalId}
                        className="flex items-center gap-3 py-2"
                      >
                        <Folder
                          size={16}
                          className="shrink-0 text-label-secondary"
                          aria-hidden
                        />
                        <SavedFolderSummary
                          path={path}
                          homeDirectory={value.homeDirectory}
                          found={savedFolderSyncFoundCount(
                            groupId,
                            folderPolicies.get(personalId),
                          )}
                        />
                        {hasTeamFolders && (
                          <span className="type-footnote text-label-secondary">Personal</span>
                        )}
                        {storageUnknown || !policy?.policyRevision ? (
                          <FolderUploadState>Saved</FolderUploadState>
                        ) : (
                          <ToggleSwitch
                            aria-label={`Sync ${path} to Personal`}
                            checked
                            aria-disabled={folderControlsBusy}
                            onCheckedChange={(next) => {
                              if (next) return
                              void changeFolderWithFocus(
                                document.activeElement,
                                foldersId,
                                undefined,
                                async () => {
                                  await session.stopSavedProject(value, groupId, undefined, {
                                    reportSharedError: true,
                                  })
                                },
                              )
                            }}
                          />
                        )}
                      </div>
                    ))}
                    {exactTeamFolders.map(({ groupId, path, team, policy }) => (
                      <div
                        key={`${team}:${groupId}`}
                        data-exact-folder={path}
                        data-cloud-workspace={team}
                        className="grid grid-cols-[auto_minmax(0,1fr)] items-start gap-x-3 gap-y-2 py-2 @min-[30rem]:grid-cols-[auto_minmax(0,1fr)_minmax(0,12rem)]"
                      >
                        <Folder
                          size={16}
                          className="mt-0.5 shrink-0 text-label-secondary"
                          aria-hidden
                        />
                        <SavedFolderSummary
                          path={path}
                          homeDirectory={value.homeDirectory}
                          found={savedFolderSyncFoundCount(groupId, folderPolicies.get(team))}
                        />
                        <div className="col-start-2 min-w-0 @min-[30rem]:col-start-3 @min-[30rem]:justify-self-end">
                          {savedTeamControl(groupId, `Sync ${path}`, team, policy)}
                        </div>
                      </div>
                    ))}
                  </div>
                </details>
              )}
              {coldFolderLoad && (
                <CloudFolderLoadingRow
                  message={
                    retryingFolders
                      ? cloudDiscoveryRetryMessage(projects.retryStage)
                      : "Loading folders…"
                  }
                />
              )}
              {empty && (
                <div className="flex flex-wrap items-center gap-2 py-2">
                  <p className="type-footnote text-label-secondary">
                    No session folders found. Start a session in a supported coding tool.
                  </p>
                </div>
              )}
            </CloudFolderList>
          </div>
          {!syncProgressMessage && (paging || showFolderRetryStatus) && (
            <p role="status" className="mt-2 type-footnote text-label-secondary">
              {paging
                ? paging === "loading"
                  ? "Loading more folders…"
                  : "Still checking for more folders."
                : cloudDiscoveryRetryMessage(projects?.retryStage)}
            </p>
          )}
        </SettingsRow>
      )}
      <div className="flex min-w-0 flex-col gap-1.5 px-4 pb-2 type-footnote text-label-secondary wrap-anywhere empty:hidden">
        {!syncPending && value.uploadActionError && (
          <CloudFolderWarning id={uploadActionWarningId}>
            {value.uploadActionError}
          </CloudFolderWarning>
        )}
        {!syncPending && folderError && (
          <CloudFolderWarning
            id={folderWarningId}
            action={
              canCheckFolders && !checkFoldersInPrimary ? (
                <button
                  type="button"
                  className="ui-push-button min-h-8 aria-disabled:opacity-50"
                  aria-describedby={folderWarningId}
                  aria-disabled={projects?.retrying || undefined}
                  onClick={(event) => {
                    if (projects?.retrying) return
                    void changeFolderWithFocus(
                      event.currentTarget,
                      foldersId,
                      undefined,
                      session.retryFolderScope,
                    )
                  }}
                >
                  Check again
                </button>
              ) : undefined
            }
          >
            {folderError}
          </CloudFolderWarning>
        )}
        {policy && uploadWarning(policy, uploadError)}
        {teamPolicies.map(([id, team]) => {
          if (!team.projects.length) return null
          if (checkingUploadStatus && team.status === "storage_unavailable") return null
          const unavailable =
            projects?.workspaces &&
            !projects.workspaces.some(({ id: workspaceId }) => workspaceId === id)
          const error =
            team.status === "reauth_required" && !team.interruptedCount && !team.fencedCount
              ? unavailable
                ? "Uploads are unavailable."
                : null
              : cloudUploadStatusUnknown(team)
                ? uploadErrors.storage_unavailable
                : savedUploadError(team)
          return uploadWarning(team, error, id)
        })}
        {!move && !draftFolders.length && showTeamChoice && confirmableTeams.length > 0 && (
          <label className="flex flex-wrap items-center gap-1">
            Save folders for
            <select
              className="max-w-full rounded-control bg-surface-card text-label"
              disabled={folderControlsBusy}
              value={savedTeamToConfirm?.[0] ?? ""}
              onChange={(event) => {
                const choice = confirmableTeams.find(([id]) => id === event.target.value)
                setSaveTeam({
                  accountId: identity.id,
                  destinationId: choice?.[0] ?? "",
                  revision: choice?.[1].policyRevision ?? null,
                })
              }}
            >
              <option value="">Choose Team</option>
              {confirmableTeams.map(([id, team]) => (
                <option key={id} value={id}>
                  {teamName(id, team)}
                </option>
              ))}
            </select>
          </label>
        )}
        {!syncPending &&
          (move && !value.uploadActionError ? (
            <p>
              {moveSourceChanged
                ? "The saved folder changed. Choose a workspace again."
                : moveTargetUnavailable
                  ? "That workspace is unavailable. Choose another."
                  : move.to
                    ? "Previous uploads stay in the old workspace."
                    : "Sync now stops uploads for this folder."}
            </p>
          ) : confirmTeam && !value.uploadActionError ? (
            <p>
              {draftFolders.length
                ? "Sync now approves the listed and new Team folders."
                : "Sync now approves the listed Team folders."}
            </p>
          ) : unavailableTarget ? (
            <p>
              A selected workspace is unavailable. Choose another destination or turn off its
              folder.
            </p>
          ) : draftTargets.size > 1 ? (
            <p>Choose one workspace at a time.</p>
          ) : null)}
        {!syncPending &&
          !hasError &&
          (policy?.sourceConfirmationRequired ||
            teamPolicies.some(([, team]) => team.sourceConfirmationRequired)) && (
            <p>
              {savedSourceToReview || draftFolders.length ? (
                "Sync now checks changed sources."
              ) : (
                <button
                  type="button"
                  className="underline underline-offset-4"
                  aria-description="Restore access to saved sources, or review the folders that use them."
                  onClick={() => document.getElementById(foldersId)?.focus()}
                >
                  Review folders with changed sources
                </button>
              )}
            </p>
          )}
      </div>
      <footer className="grid grid-cols-[minmax(0,1fr)_auto] items-start gap-x-4 border-t border-separator px-4 py-2 type-footnote text-label-secondary">
        <CloudSyncActivity
          message={footerStatus}
          active={showSyncActivity}
          announcement={syncAnnouncement}
        />
        {(!unifiedFolders || hasSavedPolicy || checkFoldersInPrimary || saveRecovery) && (
          <button
            type="button"
            className="ui-push-button min-h-8 min-w-28 gap-1 enabled:bg-accent-fill enabled:text-white enabled:hover:bg-accent-hover disabled:bg-surface-tertiary disabled:text-label-secondary aria-disabled:opacity-50"
            disabled={primaryBusy || (primaryBlocked && !keepPrimaryFocusable)}
            aria-disabled={(!primaryBusy && keepPrimaryFocusable) || undefined}
            aria-busy={primaryBusy || undefined}
            aria-describedby={
              primaryBusy
                ? undefined
                : saveRecovery
                  ? uploadActionWarningId
                  : checkFoldersInPrimary
                    ? folderWarningId
                    : undefined
            }
            aria-description={
              primaryBusy || saveRecovery || checkFoldersInPrimary
                ? undefined
                : move
                  ? "Apply the selected workspace change to this folder."
                  : confirmTeam
                    ? `Save full-session uploads for the exact listed paths in ${teamName(...confirmTeam)}.`
                    : canSave
                      ? `Approve full-session uploads for the selected folders and worktrees for ${identity.login}, then check saved folders for updates.`
                      : "Check saved folders for new or changed sessions."
            }
            onClick={(event) => {
              if (syncActionBusy || primaryBusy) return
              if (checkFoldersInPrimary) {
                void session.retryFolderScope()
              } else if (scanRetry && canRetryAction) {
                void runSavedSync()
              } else if (!saveRecovery || (saveRecovery === "retry" && canRetryAction)) {
                void runSync(event.currentTarget)
              } else {
                void recoverFolderSave()
              }
            }}
          >
            <span className="flex w-3.5 shrink-0 items-center justify-center" aria-hidden>
              {primaryBusy && <LoaderCircle size={13} className="motion-safe:animate-spin" />}
            </span>
            <span>{primaryLabel}</span>
          </button>
        )}
      </footer>
      {workspaceProgress}
    </>
  )
}

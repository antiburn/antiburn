import {
  useId,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type CSSProperties,
  type ReactNode,
} from "react"
import { ArrowUp, ArrowUpRight, Check, LoaderCircle, Plus } from "lucide-react"
import appIcon from "../assets/app-icon.png"
import { CloudAccountAvatar } from "../components/CloudAccountAvatar"
import { cloudFolderLocalOnlyReason, type CloudPort } from "../lib/cloud"
import { cloudFolderSyncBinding } from "../lib/cloudFolderSync"
import { noteCloudAction } from "../lib/onboardingAnalytics"
import {
  CloudSession,
  cloudGithubSignInLabel,
  cloudStatusMessage,
  cloudOngoingStatusMessage,
  cloudUploadStatusUnknown,
  type CloudViewSnapshot,
} from "./CloudSession"
import { CloudProjectFolders, teamUploadPrivacyNotice } from "./CloudOnboardingFolders"
import { CloudFolderAccess } from "./CloudFolderAccess"
import { CloudFolderSyncHost } from "./CloudFolderSyncHost"
import { DeviceAccessUpdate } from "./DeviceAccessUpdate"
import { CloudOnboardingLocalTools } from "./CloudOnboardingLocalTools"
import { changeFolderWithFocus } from "./cloudFolderFocus"
import { cloudCaptureUnsupported, cloudDiscoveryRetryMessage } from "./cloudProjectScope"
import { displayedProjectConfirmationKey, teamFoldersToConfirm } from "./cloudSessionState"
import "./onboarding.css"
import "../styles/session-rows.css"
import "./cloud.css"

/** Existing optional setup flow. The desktop build capability gates its caller;
 * runtime service or platform failures must still allow local completion.
 */
export interface CloudOnboardingProps {
  onBack: () => void
  onComplete: () => void
  /** Open CLI settings on request. Read-only previews omit this action. */
  onOpenSettings?: (pane: "cli") => Promise<void>
  busy?: boolean
  error?: string | null | undefined
  visible?: boolean
  port?: CloudPort
  analytics?: boolean
  session?: CloudSession
}
const focusHeading = (node: HTMLHeadingElement | null) => node?.focus()

interface FolderEdit {
  destinationId: string | null
  context: CloudViewSnapshot
  after?: FolderEdit
}

function CloudHandoff({
  authEnabled,
  children,
}: {
  authEnabled: boolean
  children: ReactNode
}) {
  return (
    <section className="cloud-setup" aria-label="Account connection">
      <div className="cloud-connection">
        <img className="cloud-app-icon" src={appIcon} alt="" />
        <h1 className="type-onboarding-title" tabIndex={-1} ref={focusHeading}>
          {authEnabled ? "Sign in to Antiburn" : "Session sync is coming soon"}
        </h1>
        <p className="type-onboarding-body text-onboarding-muted">
          {authEnabled
            ? "Sign in with GitHub, then approve this device in your browser. Choose which folders to sync in Desktop."
            : "Learn about bringing your session insights together across devices."}
        </p>
        {children}
      </div>
    </section>
  )
}

/** Observe one CloudSession. Completion can stay local without content consent;
 * leaving browser approval cancels only that attempt, not upload consent.
 */
export function CloudOnboarding({
  onBack,
  onComplete,
  onOpenSettings,
  busy = false,
  error,
  visible = true,
  port,
  analytics = true,
  session: sharedSession,
}: CloudOnboardingProps) {
  const documentVisible = useSyncExternalStore(
    subscribeVisibility,
    () => !document.hidden,
    () => true,
  )
  const session = useMemo(
    () => sharedSession ?? new CloudSession(port, { analytics, projectMode: "onboarding" }),
    [sharedSession, port, analytics],
  )
  const [checkingWorkspaces, setCheckingWorkspaces] = useState(false)
  const [folderEdits, setFolderEdits] = useState<Record<string, FolderEdit>>({})
  const [savingFolderEdits, setSavingFolderEdits] = useState(false)
  const [folderSaveError, setFolderSaveError] = useState<string | null>(null)
  const submittedEdits = useRef<ReadonlyMap<string, FolderEdit>>(new Map())
  const choiceRevision = useRef(0)
  const foldersId = useId()
  const value = useSyncExternalStore(
    session.subscribe,
    session.getSnapshot,
    session.getSnapshot,
  )
  const exactFolderSync = value.cloud.folderSyncVersion === 1
  const folderSyncBinding = cloudFolderSyncBinding(value.cloud)
  const folderSyncPort = session.folderSyncPort
  const showExactFolders = exactFolderSync && value.screen === "folders"
  const personalSyncReady =
    value.cloud.destination?.kind === "personal" &&
    value.ongoing?.storageKnown &&
    value.ongoing.destinationId === value.cloud.destination.id &&
    ["ready", "syncing"].includes(value.ongoing.status)
  const disabled = busy || value.busy || savingFolderEdits
  const canReconnect = ["signed_out", "reauth_required"].includes(value.cloud.status)
  const canContinueToFolders = session.canContinueToFolders(value)
  const continueDisabled = disabled || checkingWorkspaces || !canContinueToFolders
  const projects = value.projects
  const accessUpdateWaiting = value.cloud.accessUpdate === "waiting"
  const waiting =
    !accessUpdateWaiting &&
    value.cloud.authEnabled &&
    ["waiting", "opening"].includes(value.cloud.status)
  const checkingSignIn = value.cloud.authEnabled && value.cloud.status === "returned"
  const signInFailed =
    value.loaded &&
    [
      "expired",
      "browser_failed",
      "offline",
      "rejected",
      "invalid_response",
      "credential_failed",
    ].includes(value.cloud.status)
  const footerError = error ?? (value.screen !== "complete" ? value.error : null)
  const ongoing = value.lastTeamSync ?? value.ongoing
  const syncFailed =
    value.sync.status === "ambiguous" ||
    ongoing?.status === "storage_unavailable" ||
    (ongoing?.storageKnown &&
      (["route_denied", "fenced", "interrupted"].includes(ongoing.status) ||
        (ongoing.status === "upload_unavailable" && !!ongoing.consentVersion)))
  const syncReady =
    ongoing?.storageKnown === true && ["ready", "syncing"].includes(ongoing.status)
  const syncing =
    syncReady && (ongoing?.status === "syncing" || (ongoing?.queuedCount ?? 0) > 0)
  const destination = value.cloud.destination
  const personalDestination = destination?.kind === "personal" ? destination : undefined
  const workspaces = projects?.workspaces ?? (personalDestination ? [personalDestination] : [])
  const hasWorkspaceChoice = workspaces.length > 1
  const savedTeamPolicies = Object.values(value.teamStatuses ?? {})
  const savedDestinations = new Map<
    string,
    {
      id: string
      label?: string
      editable: boolean
      hasTeam: boolean
      allowedWorkspaceIds?: readonly string[]
    }
  >()
  for (const group of projects?.groups ?? []) {
    const saved: { id: string; label: string; kind: "personal" | "team" }[] = []
    if (personalDestination && session.projectHasSavedPermission(group.id, value.ongoing)) {
      saved.push({ id: personalDestination.id, label: "Personal", kind: "personal" })
    }
    for (const policy of savedTeamPolicies) {
      if (policy.destinationId && session.projectHasSavedPermission(group.id, policy)) {
        saved.push({
          id: policy.destinationId,
          label: policy.workspaceName ?? "Team workspace",
          kind: "team",
        })
      }
    }
    const first = saved[0]
    if (first) {
      const exact = session.settingsFolderDestinations(group.id)
      const savedPolicy = {
        editable: saved.every(({ id }) => exact.includes(id)),
        hasTeam: saved.some(({ kind }) => kind === "team"),
      }
      savedDestinations.set(
        group.id,
        saved.length > 1
          ? {
              id: ":saved-workspaces",
              label: "Multiple workspaces",
              ...savedPolicy,
              allowedWorkspaceIds: exact,
            }
          : {
              id: first.id,
              label: first.label,
              ...savedPolicy,
              ...(!workspaces.some(({ id }) => id === first.id) && {
                allowedWorkspaceIds: [],
                ...(projects?.workspaces &&
                  first.label && { label: `${first.label} (unavailable)` }),
              }),
            },
      )
    }
  }
  const stagedEdits = new Map(
    Object.entries(folderEdits).filter(([id, { context }]) => {
      const key = displayedProjectConfirmationKey(
        context.projects?.groups.find((group) => group.id === id),
      )
      return (
        context.cloud.identity?.id === value.cloud.identity?.id &&
        context.cloud.destination?.id === value.cloud.destination?.id &&
        context.cloud.grantId === value.cloud.grantId &&
        context.cloud.grantExpiresAt === value.cloud.grantExpiresAt &&
        !!key &&
        projects?.groups.some(
          (group) => group.id === id && displayedProjectConfirmationKey(group) === key,
        )
      )
    }),
  )
  const editedDestinations = new Map(
    [...stagedEdits].map(([id, edit]) => [id, edit.destinationId] as const),
  )
  const editUnavailable = [...editedDestinations].some(
    ([id, destinationId]) =>
      savedDestinations.get(id)?.editable === false ||
      (!!destinationId &&
        (!workspaces.some((workspace) => workspace.id === destinationId) ||
          savedDestinations.get(id)?.allowedWorkspaceIds?.includes(destinationId) === false)),
  )
  const hasFolderEdits = stagedEdits.size > 0
  const selectableGroups = projects?.groups.filter((group) => group.captureSupported) ?? []
  const visibleGroups =
    projects?.groups.filter(
      (group) =>
        group.captureSupported || group.previouslyEligible || savedDestinations.has(group.id),
    ) ?? []
  const selectedProjects = visibleGroups.filter(
    (group) =>
      (group.captureSupported || group.confirmationPending) &&
      !savedDestinations.has(group.id) &&
      !editedDestinations.has(group.id) &&
      projects?.choices[group.id] === true,
  )
  const selectedFolders =
    selectedProjects.length +
    visibleGroups.filter(({ id }) =>
      editedDestinations.has(id)
        ? editedDestinations.get(id) !== null
        : savedDestinations.has(id),
    ).length
  const selectedFoldersNeedCheck = selectedProjects.some((group) => group.confirmationPending)
  const savedOnly = !hasFolderEdits && selectedProjects.length === 0 && selectedFolders > 0
  const selectionNeedsReview = session.onboardingSelectionNeedsReview
  const selectedDestinations = new Map(
    selectedProjects.map(({ id }) => [id, projects?.targets?.[id] ?? null] as const),
  )
  const selectedWorkspaceIds = [...selectedDestinations.values()]
  const needsWorkspaceChoice = selectedWorkspaceIds.includes(null)
  const workspaceUnavailable = selectedWorkspaceIds.some(
    (id) => id !== null && !workspaces.some((workspace) => workspace.id === id),
  )
  const teamWorkspaceIds = new Set(
    workspaces.filter(({ kind }) => kind === "team").map(({ id }) => id),
  )
  const submittedWorkspaceIds = hasFolderEdits
    ? [...editedDestinations.values()]
    : selectedWorkspaceIds
  const workspaceNeedsReview = selectedWorkspaceIds.some(
    (id) => id !== null && teamFoldersToConfirm(value, id),
  )
  const uploadStatusUnknown = cloudUploadStatusUnknown(value.ongoing)
  const hasTeamSelection =
    [...savedDestinations].some(
      ([id, saved]) => saved.hasTeam && !editedDestinations.has(id),
    ) || submittedWorkspaceIds.some((id) => id !== null && teamWorkspaceIds.has(id))
  const editsNeedProof = [...editedDestinations].some(
    ([id, target]) =>
      !!target && !selectableGroups.some((group) => group.id === id && !group.discoveryStale),
  )
  const showWorkspaceNote = projects?.loaded && !projects.error
  const folderDiscoveryFailed =
    !!projects?.error ||
    (!!value.cloud.setupError && value.cloud.setupError !== cloudCaptureUnsupported)
  const emptyPartialListing =
    projects?.loaded &&
    !projects.loading &&
    !projects.retrying &&
    !projects.hasMore &&
    projects.partial &&
    selectableGroups.every((group) => savedDestinations.has(group.id))
  const folderInventoryPaused = session.folderInventoryPaused
  const canCheckForMoreFolders =
    !folderDiscoveryFailed &&
    ((folderInventoryPaused && !projects?.refreshError) ||
      !!projects?.groups.some(
        (group) =>
          !group.discoveryMissing &&
          (group.sessionCountStatus === "unavailable" ||
            (projects.refreshError && group.sessionCountStatus === "last-checked")),
      ))
  const canResumeFolderCheck =
    canCheckForMoreFolders &&
    !projects?.refreshError &&
    !uploadStatusUnknown &&
    (projects?.folderContinuation
      ? projects.folderContinuation === "resume"
      : projects?.foregroundElapsed)
  const folderUploadCheckFailed =
    projects?.loaded &&
    !projects.loading &&
    !projects.hasMore &&
    !projects.partial &&
    projects.groups.some(
      (group) =>
        group.captureSupported === false &&
        !group.discoveryMissing &&
        !cloudFolderLocalOnlyReason(group),
    )
  const folderMessage =
    error ??
    value.error ??
    folderSaveError ??
    (projects?.loading || projects?.retrying
      ? ""
      : projects?.scopeInvalid
        ? (projects.error ?? "")
        : folderDiscoveryFailed
          ? "Antiburn could not check your session folders. You can continue locally."
          : !value.cloud.captureEnabled
            ? "Uploads are unavailable on this device."
            : projects?.needsChoiceReview
              ? "Review your folders before starting sync."
              : emptyPartialListing
                ? "Folder discovery is incomplete."
                : folderUploadCheckFailed
                  ? "Could not check uploads for some folders."
                  : "")
  const projectListComplete =
    projects?.loaded &&
    !projects.loading &&
    !projects.partial &&
    !projects.hasMore &&
    !projects.error &&
    !value.cloud.setupError &&
    !value.error &&
    !error
  const checkingFolders =
    !folderMessage &&
    (!projects ||
      projects.loading ||
      projects.retrying ||
      (projects.hasMore && !!projects.paging && !projects.refreshError))
  const canRetryFolderCheck =
    !checkingFolders &&
    (projects?.error ||
      projects?.refreshError ||
      folderUploadCheckFailed ||
      folderInventoryPaused ||
      emptyPartialListing ||
      (projects?.loaded &&
        !projects.loading &&
        !projects.retrying &&
        (uploadStatusUnknown || (!projects.hasMore && selectedFoldersNeedCheck))) ||
      value.cloud.setupError)
  const syncBlocker =
    !savedOnly && uploadStatusUnknown
      ? "Couldn’t check saved uploads."
      : editUnavailable || (!hasFolderEdits && workspaceUnavailable)
        ? "A selected workspace can’t receive uploads. Choose another destination or Don’t sync."
        : !hasFolderEdits && workspaceNeedsReview
          ? "Review saved folders for the selected Team in Settings, or choose another destination."
          : !hasFolderEdits && selectedFoldersNeedCheck
            ? checkingFolders
              ? "Checking selected folders. Choose Don’t sync to skip them."
              : "Selected folders need another check. Retry the folder check or choose Don’t sync."
            : editsNeedProof || (!hasFolderEdits && selectionNeedsReview)
              ? "Review the destination for any folder whose check changed."
              : !hasFolderEdits && needsWorkspaceChoice
                ? "Choose a workspace or Don’t sync for each marked folder before starting."
                : null
  const workspaceNote =
    syncBlocker ??
    (hasWorkspaceChoice ? "Each folder uploads only to its selected workspace." : null)
  const selectableFolders = visibleGroups.filter(
    (group) => !group.discoveryMissing || savedDestinations.has(group.id),
  ).length
  const deferredDirs =
    session.canRequestFolderAccess && !projects?.scopeInvalid
      ? projects?.deferredDirs
      : undefined
  const showFolderAccess = !!deferredDirs?.length
  const folderStatus = useRef<HTMLSpanElement>(null)
  const [inlineStatusVisible, setInlineStatusVisible] = useState(true)
  const initialCheck =
    checkingFolders &&
    !projects?.foregroundElapsed &&
    !visibleGroups.length &&
    !showFolderAccess
  const startingSync = value.sync.status === "starting"
  const retryStage = projects?.retryStage
  const retryMessage =
    (projects?.retrying || projects?.foregroundElapsed) &&
    projects.loading &&
    (retryStage === "setup" || retryStage === "workspaces")
      ? cloudDiscoveryRetryMessage(retryStage)
      : undefined
  const initialCheckMessage = retryMessage ?? "Checking folders…"
  const hideFooterLoading =
    checkingFolders && !projects?.foregroundElapsed && inlineStatusVisible && !retryMessage
  const folderStatusMessage =
    folderMessage ||
    (initialCheck
      ? ""
      : checkingFolders
        ? projects?.foregroundElapsed
          ? (retryMessage ?? "Folder checks are taking longer than usual.")
          : (retryMessage ??
            (hideFooterLoading ? "Checking more folders" : "Checking more folders…"))
        : projectListComplete && !selectableFolders
          ? "No folders available to sync"
          : "")
  const showFoundCount =
    checkingFolders || canCheckForMoreFolders || selectableFolders > 0 || projectListComplete
  const folderStatusFailed =
    !!error ||
    !!value.error ||
    (!projects?.loading &&
      (folderDiscoveryFailed ||
        (value.cloud.captureEnabled &&
          !projects?.needsChoiceReview &&
          folderUploadCheckFailed)))
  const finish = async () => {
    if (busy || savingFolderEdits || (value.screen !== "complete" && value.busy)) return
    if (analytics)
      noteCloudAction(
        value.screen,
        value.screen === "complete" || !value.cloud.authEnabled ? "done" : "use_locally",
      )
    if (waiting && !(await session.cancelSilently())) return
    onComplete()
  }
  const back = async () => {
    if (disabled) return
    if (value.screen === "complete") return
    if (value.screen === "folders") {
      if (await session.goBackToIdentity()) return
    } else if (analytics) noteCloudAction(value.screen, "back")
    if (waiting && !(await session.cancelSilently())) return
    onBack()
  }
  const chooseFolderDestination = (id: string, selected: boolean, workspace?: string) => {
    choiceRevision.current++
    setFolderSaveError(null)
    session.clearUploadActionError(value.uploadActionError)
    const after = submittedEdits.current.get(id)
    if (savedDestinations.has(id) || editedDestinations.has(id) || after) {
      const destinationId = selected ? (workspace ?? null) : null
      setFolderEdits((current) => {
        const next = { ...current }
        if (!after && destinationId === savedDestinations.get(id)?.id) delete next[id]
        else next[id] = { destinationId, context: value, ...(after && { after }) }
        return next
      })
    } else session.selectProject(id, selected, workspace)
  }
  const reconcileFolderEdit = (
    id: string,
    edit: FolderEdit,
    saved: boolean,
    stale = false,
    verifiedEmpty?: CloudViewSnapshot,
  ) => {
    const context = session.getSnapshot()
    const destinations = session.settingsFolderDestinations(id, context)
    const confirmed =
      saved &&
      context.cloud.identity?.id === edit.context.cloud.identity?.id &&
      context.cloud.grantId === edit.context.cloud.grantId &&
      context.cloud.grantExpiresAt === edit.context.cloud.grantExpiresAt &&
      (edit.destinationId
        ? destinations.length === 1 && destinations[0] === edit.destinationId
        : !destinations.length)
    setFolderEdits((current) => {
      const draft = current[id]
      if (!draft) return current
      const next = { ...current }
      if (verifiedEmpty && (draft === edit || draft.after === edit)) {
        if (draft.destinationId === null) delete next[id]
        else next[id] = { destinationId: draft.destinationId, context: verifiedEmpty }
      } else if (draft === edit && (saved || stale)) delete next[id]
      else if (confirmed && draft.after === edit)
        next[id] = { destinationId: draft.destinationId, context }
      else return current
      return next
    })
  }
  const saveFolderChoices = async () => {
    if (submittedEdits.current.size) return
    if (savedOnly) {
      if (
        !session.continueWithSavedFolders(value) &&
        session.getSnapshot().screen === "folders"
      )
        setFolderSaveError("Check your folder choices and try again.")
      return
    }
    if (!hasFolderEdits) {
      const confirmedRevision = choiceRevision.current
      const submitted = new Map(
        [...selectedDestinations].map(([id, destinationId]) => [
          id,
          { context: value, destinationId },
        ]),
      )
      submittedEdits.current = submitted
      try {
        const saved = await session.startSync(
          value,
          () => confirmedRevision !== choiceRevision.current,
        )
        if (saved) for (const [id, edit] of submitted) reconcileFolderEdit(id, edit, true)
      } finally {
        submittedEdits.current = new Map()
      }
      return
    }
    setSavingFolderEdits(true)
    setFolderSaveError(null)
    submittedEdits.current = stagedEdits
    try {
      const results = await Promise.all(
        [...stagedEdits].map(async ([id, edit]) => {
          let verifiedEmpty: CloudViewSnapshot | undefined
          const saved = await session.changeSettingsFolder(
            edit.context,
            id,
            edit.destinationId,
            (context) => {
              verifiedEmpty = context
            },
          )
          const changed =
            !saved && !verifiedEmpty && !session.folderEditRoutesMatch(edit.context, id)
          reconcileFolderEdit(id, edit, saved, changed, verifiedEmpty)
          return saved
            ? null
            : changed
              ? "Folder changed. Choose again."
              : "Could not save changes. Try again."
        }),
      )
      setFolderSaveError(results.find((error) => error !== null) ?? null)
    } finally {
      submittedEdits.current = new Map()
      setSavingFolderEdits(false)
    }
  }
  const accountAndLegacySetup = (
    <main
      ref={() => session.setVisible(visible)}
      data-paused={!visible || !documentVisible}
      data-auth-enabled={value.cloud.authEnabled}
      className={`onboarding-shell cloud-shell cloud-screen-${value.screen}${value.screen === "folders" ? " flex! flex-col!" : ""}`}
      aria-label="Antiburn sync setup"
    >
      <div className="onboarding-drag-region" data-tauri-drag-region />
      {value.screen === "handoff" ? (
        <CloudHandoff authEnabled={value.cloud.authEnabled}>
          {waiting ? (
            <button
              className="onboarding-secondary"
              disabled={disabled}
              onClick={() => void session.cancel()}
            >
              Cancel sign-in
            </button>
          ) : !accessUpdateWaiting && !checkingSignIn ? (
            <button
              className={
                value.cloud.authEnabled ? "onboarding-primary" : "onboarding-secondary"
              }
              disabled={
                busy || value.accountBusy || (!canReconnect && disabled) || !value.loaded
              }
              onClick={() =>
                void (!value.cloud.authEnabled ||
                value.cloud.status === "idle" ||
                value.cloud.status === "signed_out"
                  ? session.begin()
                  : session.retry())
              }
            >
              {value.cloud.authEnabled ? cloudGithubSignInLabel : "Learn more"}
              <ArrowUpRight size={16} aria-hidden />
            </button>
          ) : null}
          <p
            className={`cloud-status type-footnote ${signInFailed ? "text-system-red-text" : "text-onboarding-muted"}`}
            role="status"
          >
            {value.loaded
              ? accessUpdateWaiting
                ? "Continue locally, then open Settings to cancel the pending device access update before signing in."
                : value.cloud.authEnabled || value.cloud.status === "browser_failed"
                  ? cloudStatusMessage(value.cloud.status)
                  : ""
              : "Checking sign-in availability…"}
          </p>
        </CloudHandoff>
      ) : value.screen === "identity" ? (
        <section className="cloud-setup">
          <div className="cloud-connection cloud-identity">
            <CloudAccountAvatar
              variant="onboarding"
              avatarUrl={value.cloud.identity?.avatarUrl}
            >
              <span className="cloud-verified">
                <Check size={16} aria-hidden />
              </span>
            </CloudAccountAvatar>
            <h1 className="type-onboarding-title" tabIndex={-1} ref={focusHeading}>
              You’re signed in to antiburn
            </h1>
            {value.cloud.status === "signed_in" &&
              !value.cloud.setupError &&
              !canContinueToFolders && (
                <p className="type-callout text-onboarding-muted" role="status">
                  Desktop could not verify your Personal workspace. You can continue locally.
                </p>
              )}
            {value.cloud.setupError && (
              <>
                <p
                  className={`type-callout ${folderDiscoveryFailed ? "text-system-red-text" : "text-onboarding-muted"}`}
                  role="status"
                >
                  {value.cloud.setupError} You can continue locally and manage Cloud in
                  Settings.
                </p>
                <button
                  className="onboarding-secondary"
                  disabled={disabled}
                  onClick={() => void finish()}
                >
                  Continue locally
                </button>
              </>
            )}
          </div>
        </section>
      ) : value.screen === "folders" ? (
        <section className="cloud-folder-content min-h-0 flex-1 gap-2! overflow-hidden">
          <header className="flex flex-col gap-1 pb-4">
            <h1 className="type-cloud-folder-title" tabIndex={-1} ref={focusHeading}>
              Choose sources for <span className="text-brand">antiburn</span>
            </h1>
            <p
              id="cloud-sync-description"
              className="type-onboarding-body text-onboarding-muted"
            >
              Sync full sessions from selected folders and their linked worktrees.
              {hasTeamSelection && ` ${teamUploadPrivacyNotice}`}
            </p>
          </header>
          {showWorkspaceNote && workspaceNote && (
            <p
              id="cloud-workspace-note"
              role={syncBlocker ? "status" : undefined}
              className={syncBlocker ? "type-callout text-onboarding-muted" : "sr-only"}
            >
              {workspaceNote}
            </p>
          )}
          <CloudProjectFolders
            id={foldersId}
            groups={visibleGroups}
            suggestedProjectIds={projects?.suggestedProjectIds}
            checkingMore={
              checkingFolders && !initialCheck && !projects?.foregroundElapsed && !retryMessage
            }
            folderAccess={
              session.canRequestFolderAccess && (
                <CloudFolderAccess
                  key={value.cloud.grantId}
                  dirs={deferredDirs ?? []}
                  foldersId={foldersId}
                  session={session}
                />
              )
            }
            emptyState={
              projectListComplete && !showFolderAccess ? undefined : initialCheck ? (
                <div role="status">
                  <div className="px-4 py-2 type-callout text-onboarding-muted">
                    <span
                      className={
                        projects?.retrying
                          ? undefined
                          : "cloud-folder-loading activity-row-active activity-row-title-shimmer inline-block"
                      }
                      data-text={projects?.retrying ? undefined : initialCheckMessage}
                    >
                      {initialCheckMessage}
                    </span>
                  </div>
                </div>
              ) : null
            }
            onCheckingMoreVisibility={setInlineStatusVisible}
            choices={projects?.choices ?? {}}
            disabled={
              busy ||
              !!projects?.scopeInvalid ||
              !!value.cloud.setupError ||
              !personalDestination
            }
            homeDirectory={value.homeDirectory}
            onOpenFolder={session.openProjectFolder}
            workspaces={workspaces}
            destinationId={personalDestination?.id}
            targets={projects?.targets}
            savedDestinations={savedDestinations}
            editedDestinations={editedDestinations}
            onSelect={chooseFolderDestination}
          />
          <div className="cloud-folder-footer type-callout">
            <div id="cloud-folder-status" className="flex min-w-0 items-center gap-2">
              <span
                ref={folderStatus}
                role="status"
                tabIndex={-1}
                className="min-w-0 wrap-anywhere text-onboarding-muted tabular-nums"
              >
                {folderStatusMessage && (
                  <span
                    className={
                      hideFooterLoading
                        ? "sr-only"
                        : folderStatusFailed
                          ? "text-system-red-text"
                          : undefined
                    }
                  >
                    {folderStatusMessage}
                  </span>
                )}
                {showFoundCount && (
                  <span>
                    {folderStatusMessage && !hideFooterLoading && <span aria-hidden> · </span>}
                    {selectableFolders} found
                  </span>
                )}
              </span>
              {canRetryFolderCheck && (
                <button
                  className={
                    canCheckForMoreFolders
                      ? "min-h-10! shrink-0 whitespace-nowrap px-0! text-onboarding-muted underline underline-offset-2"
                      : "cloud-folder-retry"
                  }
                  aria-disabled={busy || value.accountLoading || projects?.loading || undefined}
                  onClick={(event) => {
                    if (busy || value.accountLoading || projects?.loading) return
                    if (event.detail === 0) folderStatus.current?.focus({ preventScroll: true })
                    void (value.cloud.setupError
                      ? session.load()
                      : canResumeFolderCheck
                        ? session.loadMoreProjects()
                        : session.retryFolderScope())
                  }}
                >
                  {canCheckForMoreFolders ? "Check more folders" : "Retry folder check"}
                </button>
              )}
              {projects?.paging === "retrying" && (
                <span role="status" className="sr-only">
                  Still checking for more folders.
                </span>
              )}
            </div>
            <span id="cloud-sync-selection" className="text-onboarding-muted tabular-nums">
              {selectedFolders} {selectedFolders === 1 ? "folder" : "folders"} selected
            </span>
          </div>
          {projects?.hasMore && !session.usesContinuousFolderDiscovery && (
            <button
              className="onboarding-secondary cloud-add"
              aria-disabled={
                busy ||
                projects.loading ||
                !!projects.paging ||
                projects.scopeInvalid ||
                undefined
              }
              onClick={(event) => {
                if (busy || projects.loading || projects.paging || projects.scopeInvalid) return
                void changeFolderWithFocus(
                  event.currentTarget,
                  foldersId,
                  undefined,
                  session.loadMoreProjects,
                )
              }}
            >
              Load more folders
            </button>
          )}
        </section>
      ) : (
        <>
          <section
            className="onboarding-stage cloud-ready-stage"
            aria-label="Example session questions"
          >
            <ul className="cloud-ready-questions">
              {[
                "Where did I spend the most tokens this week?",
                "Which sessions cost the most, and why?",
              ].map((question, index) => (
                <li
                  key={question}
                  style={
                    {
                      "--cloud-question-start": `var(--cloud-question-${index + 1}-start)`,
                    } as CSSProperties
                  }
                >
                  <p className="type-onboarding-body" aria-label={question}>
                    <span aria-hidden>
                      {Array.from(question).map((character, position) => (
                        <span
                          key={position}
                          className="cloud-prompt-character"
                          style={{ "--cloud-character-index": position } as CSSProperties}
                        >
                          {character}
                        </span>
                      ))}
                    </span>
                  </p>
                  <div aria-hidden>
                    <Plus size={20} />
                    <span>
                      <ArrowUp size={20} />
                    </span>
                  </div>
                </li>
              ))}
            </ul>
          </section>
          <section className="onboarding-copy cloud-ready-copy">
            <h1 className="type-onboarding-title" tabIndex={-1} ref={focusHeading}>
              {exactFolderSync
                ? "Your folder choices are saved"
                : syncReady
                  ? "Syncing your sessions"
                  : "Continue using Antiburn locally"}
            </h1>
            <p className="type-onboarding-body">
              {exactFolderSync || personalSyncReady
                ? "Your folder choices are saved. Sessions will sync in the background."
                : "Manage uploads in Settings. You can pause uploads and review saved work there."}
            </p>
          </section>
        </>
      )}
      <footer
        className={`onboarding-footer cloud-footer${value.screen === "identity" ? " flex!" : ""}`}
      >
        <div className="flex w-full flex-wrap items-center justify-between gap-3">
          {value.screen === "complete" ? (
            <div
              className="cloud-outcomes"
              role="group"
              aria-label="Setup status"
              aria-live="polite"
            >
              {!exactFolderSync && (
                <div>
                  <span
                    className={`cloud-sync-dot${syncing ? " is-syncing" : ""}${!syncReady ? " is-inactive" : ""}`}
                    aria-hidden
                  />
                  <strong
                    className={
                      syncFailed ? "type-headline text-system-red-text" : "type-headline"
                    }
                  >
                    {ongoing && cloudUploadStatusUnknown(ongoing)
                      ? cloudOngoingStatusMessage(ongoing)
                      : value.sync.status === "starting"
                        ? "Starting background sync"
                        : value.sync.status === "ambiguous"
                          ? "Sync not confirmed"
                          : personalSyncReady
                            ? "Syncing to Personal"
                            : ongoing
                              ? cloudOngoingStatusMessage(ongoing)
                              : "Sync not confirmed"}
                  </strong>
                  <span className="type-callout text-onboarding-muted">
                    Manage uploads in Settings
                  </span>
                </div>
              )}
              <CloudOnboardingLocalTools
                status={value.localTools}
                onOpenSettings={onOpenSettings}
              />
            </div>
          ) : (
            <button
              className="onboarding-secondary"
              disabled={disabled}
              onClick={() => void back()}
            >
              Back
            </button>
          )}
          <div className="onboarding-actions ml-auto flex-wrap">
            {value.screen === "identity" && checkingWorkspaces && (
              <span className="type-footnote" role="status">
                Checking workspaces…
              </span>
            )}
            {value.screen !== "folders" && footerError && (
              <span className="type-footnote text-system-red-text" role="alert">
                {footerError}
              </span>
            )}
            {value.screen === "handoff" && !value.cloud.authEnabled && (
              <button
                className={
                  value.cloud.authEnabled ? "onboarding-secondary" : "onboarding-primary"
                }
                disabled={disabled}
                onClick={() => void finish()}
              >
                {!value.cloud.authEnabled
                  ? "Done"
                  : value.cloud.status === "returned" || waiting
                    ? "Continue to Sessions"
                    : "Use locally for now"}
              </button>
            )}
            {((value.screen === "handoff" && value.cloud.authEnabled) ||
              (value.screen === "identity" && !value.cloud.setupError) ||
              value.screen === "folders") && (
              <button
                className="onboarding-secondary"
                disabled={disabled}
                onClick={() => void finish()}
              >
                Continue locally
              </button>
            )}
            {value.screen === "identity" && !value.cloud.setupError && (
              <button
                className="onboarding-primary aria-disabled:opacity-50"
                aria-disabled={continueDisabled || undefined}
                aria-busy={checkingWorkspaces || undefined}
                onClick={() => {
                  if (continueDisabled) return
                  setCheckingWorkspaces(true)
                  void session.continueToFolders().finally(() => setCheckingWorkspaces(false))
                }}
              >
                Continue to folders
              </button>
            )}
            {value.screen === "folders" && (
              <>
                <span role="status" className="sr-only">
                  {savingFolderEdits
                    ? "Saving folder changes…"
                    : startingSync
                      ? "Starting sync…"
                      : ""}
                </span>
                <button
                  className="onboarding-primary"
                  disabled={
                    disabled ||
                    !value.cloud.captureEnabled ||
                    value.cloud.status !== "signed_in" ||
                    !!value.cloud.setupError ||
                    !value.cloud.identity ||
                    value.cloud.destination?.kind !== "personal" ||
                    !value.cloud.destination.id ||
                    (!savedOnly &&
                      (!projects?.loaded ||
                        uploadStatusUnknown ||
                        projects.loading ||
                        projects.scopeInvalid ||
                        !!projects.error ||
                        (hasFolderEdits
                          ? editUnavailable || editsNeedProof
                          : needsWorkspaceChoice ||
                            workspaceUnavailable ||
                            workspaceNeedsReview ||
                            selectionNeedsReview ||
                            selectedFolders === 0)))
                  }
                  aria-busy={startingSync || savingFolderEdits || undefined}
                  aria-describedby={[
                    "cloud-sync-description",
                    "cloud-sync-selection",
                    "cloud-folder-status",
                    showWorkspaceNote && workspaceNote && "cloud-workspace-note",
                  ]
                    .filter(Boolean)
                    .join(" ")}
                  onClick={() => void saveFolderChoices()}
                >
                  <span className="grid">
                    <span
                      className={`col-start-1 row-start-1${startingSync || savingFolderEdits ? " invisible" : ""}`}
                      aria-hidden={startingSync || savingFolderEdits}
                    >
                      {hasFolderEdits ? "Save folder changes" : "Start syncing"}
                    </span>
                    <span
                      className={`col-start-1 row-start-1 flex items-center justify-center gap-2${startingSync || savingFolderEdits ? "" : " invisible"}`}
                      aria-hidden={!startingSync && !savingFolderEdits}
                    >
                      <LoaderCircle
                        size={14}
                        className="motion-safe:animate-spin"
                        aria-hidden
                      />
                      {savingFolderEdits ? "Saving folder changes…" : "Starting sync…"}
                    </span>
                  </span>
                </button>
              </>
            )}
            {value.screen === "complete" && (
              <button
                className="onboarding-primary"
                disabled={busy}
                onClick={() => void finish()}
              >
                Done
              </button>
            )}
          </div>
        </div>
      </footer>
    </main>
  )
  return (
    <>
      {folderSyncPort && folderSyncBinding && (
        <CloudFolderSyncHost
          key={JSON.stringify(folderSyncBinding)}
          port={folderSyncPort}
          binding={folderSyncBinding}
          active={visible && showExactFolders}
          onBack={() => void back()}
          onContinueLocally={() => void finish()}
          onStarted={() => session.completeFolderSync(folderSyncBinding.grantId)}
          deviceAccess={
            <DeviceAccessUpdate
              value={value.cloud}
              busy={value.busy}
              update={session.begin}
              cancel={session.cancel}
            />
          }
        />
      )}
      {showExactFolders ? (
        <div
          hidden={!!(folderSyncPort && folderSyncBinding)}
          ref={() => session.setVisible(visible)}
          className="folder-sync-body"
        >
          <p role="status">Cloud folder setup is unavailable.</p>
          <div className="flex gap-2">
            <button className="onboarding-secondary" onClick={() => void back()}>
              Back
            </button>
            <button className="onboarding-secondary" onClick={() => void finish()}>
              Continue locally
            </button>
          </div>
        </div>
      ) : (
        accountAndLegacySetup
      )}
    </>
  )
}
function subscribeVisibility(listener: () => void) {
  document.addEventListener("visibilitychange", listener)
  return () => document.removeEventListener("visibilitychange", listener)
}

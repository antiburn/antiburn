import { ScrollPane } from "../components/ui/ScrollPane"
import { ToggleSwitch } from "../components/ui/ToggleSwitch"
import { useRef, useState, useSyncExternalStore, type CSSProperties } from "react"
import {
  ArrowUp,
  ArrowUpRight,
  Check,
  Folder,
  LoaderCircle,
  Plus,
  UserRound,
} from "lucide-react"
import appIcon from "../assets/app-icon.png"
import {
  CLOUD_BUSY_MESSAGE,
  cloudSourceKey,
  cloudSourceKind,
  cloudSourceLabel,
  desktopCloudPort,
  type CloudPort,
} from "../lib/cloud"
import { noteCloudAction } from "../lib/onboardingAnalytics"
import {
  CloudSession,
  cloudGithubSignInLabel,
  cloudStatusMessage,
  cloudOngoingStatusMessage,
  cloudUploadStatusUnknown,
} from "./CloudSession"
import {
  CloudProjectFolders,
  cloudOnboardingDestinationLabel,
  cloudWorkspaceLabel,
  orderOnboardingProjectGroups,
} from "./CloudOnboardingFolders"
import { CloudInvitations } from "./CloudInvitations"
import { desktopInvitationPort, type CloudInvitationPort } from "./cloudInvitationPort"
import { projectSyncLimitMessage } from "./cloudProjectRoutes"
import {
  cloudAccountCleanupPending,
  cloudInvitationResultWarning,
  cloudSignOutBeforeSignIn,
} from "./cloudSessionState"
import "./onboarding.css"
import "../styles/session-rows.css"
import "./cloud.css"

const emptyFolderCheckStatus = "Checking folders…"

/** Existing optional setup flow. The desktop build capability gates its caller;
 * runtime service or platform failures must still allow local completion.
 */
export interface CloudOnboardingProps {
  onBack: () => void
  onComplete: () => void
  busy?: boolean
  error?: string | null | undefined
  visible?: boolean
  port?: CloudPort
  invitationPort?: CloudInvitationPort
  previewInvitationCheck?: boolean
  /** Keep unconfirmed choices in memory across the host’s onboarding steps. */
  session?: CloudSession
  analytics?: boolean
  holdIdentity?: boolean
}
function CloudIdentityAvatar({ avatar }: { avatar: string | undefined }) {
  const [loaded, setLoaded] = useState(false)
  return (
    <div className="cloud-identity-icon">
      {!loaded && <UserRound size={32} aria-hidden />}
      {avatar && (
        <img
          src={avatar}
          alt=""
          referrerPolicy="no-referrer"
          hidden={!loaded}
          onLoad={() => setLoaded(true)}
        />
      )}
      <span className="cloud-verified">
        <Check size={16} aria-hidden />
      </span>
    </div>
  )
}

const focusHeading = (node: HTMLHeadingElement | null) => node?.focus()
export { CloudProjectFolders } from "./CloudOnboardingFolders"
/** Observe one CloudSession. Completion can stay local without content consent;
 * leaving browser approval cancels only that attempt, not saved source requests.
 */
export function CloudOnboarding({
  onBack,
  onComplete,
  busy = false,
  error,
  visible = true,
  port,
  invitationPort = desktopInvitationPort,
  previewInvitationCheck = false,
  session: hostSession,
  analytics = true,
  holdIdentity = false,
}: CloudOnboardingProps) {
  const documentVisible = useSyncExternalStore(
    subscribeVisibility,
    () => !document.hidden,
    () => true,
  )
  const [session] = useState(
    () => hostSession ?? new CloudSession(port, analytics, holdIdentity, true),
  )
  const value = useSyncExternalStore(
    session.subscribe,
    session.getSnapshot,
    session.getSnapshot,
  )
  const setupError = value.cloud.setupError
    ?.replace("Cloud setup", "sync setup")
    .replace("Cloud sync consent", "saved sync permissions")
  const sessionError =
    value.error === CLOUD_BUSY_MESSAGE ? "Sync setup is busy. Try again." : value.error
  const disabled = busy || value.busy
  const grouped = session.projectSyncSupported
  const projects = value.projects
  const waiting = value.cloud.authEnabled && ["waiting", "opening"].includes(value.cloud.status)
  const checkingSignIn = value.cloud.authEnabled && value.cloud.status === "returned"
  const cleanupPending = cloudAccountCleanupPending(value.cloud)
  const invitationWarning = value.cloud.invitationResultUnconfirmed && (
    <p className="type-footnote text-onboarding-muted" role="status">
      {cloudInvitationResultWarning}
    </p>
  )
  const accepted = "operationId" in value.sync
  const captureEnabled = !grouped && value.cloud.captureEnabled === true
  const captureSaved = value.sync.status === "upload_unavailable"
  const ongoing = value.lastTeamSync ?? value.ongoing
  const syncReady = grouped
    ? ongoing?.storageKnown === true && ["ready", "syncing"].includes(ongoing.status)
    : ["accepted", "syncing"].includes(value.sync.status)
  const syncing = grouped
    ? syncReady && (ongoing?.status === "syncing" || (ongoing?.queuedCount ?? 0) > 0)
    : syncReady
  const syncUncertain = ["ambiguous", "failed", "cancelled"].includes(value.sync.status)
  const destination = value.cloud.destination
  const personalDestination = destination?.kind === "personal" ? destination : undefined
  const personalSyncReady =
    grouped &&
    syncReady &&
    ongoing?.consentVersion === "desktop-project-sync-v1" &&
    ongoing.destinationId === personalDestination?.id
  const workspaces = projects?.workspaces ?? (personalDestination ? [personalDestination] : [])
  const savedTeamPolicies = Object.values(value.teamStatuses ?? {})
  const savedDestinations = new Map<string, string>()
  for (const group of projects?.groups ?? []) {
    const labels: string[] = []
    if (personalDestination && session.projectHasSavedPermission(group.id)) {
      labels.push(cloudWorkspaceLabel(personalDestination))
    }
    for (const policy of savedTeamPolicies) {
      if (!session.projectHasSavedPermission(group.id, policy)) continue
      const team = workspaces.find((workspace) => workspace.id === policy.destinationId)
      labels.push(team ? cloudWorkspaceLabel(team) : (policy.workspaceName ?? "Team workspace"))
    }
    if (labels.length) savedDestinations.set(group.id, labels.join(" · "))
  }
  const selectableGroups = projects?.groups.filter((group) => group.captureSupported) ?? []
  const onOpenFolder = (port ?? desktopCloudPort).openProjectFolder
    ? session.openProjectFolder
    : undefined
  const selectedProjects = selectableGroups.filter(
    (group) => !savedDestinations.has(group.id) && projects?.choices[group.id] === true,
  )
  const selectedFolders = grouped
    ? selectedProjects.length
    : value.cloud.draft.folders.filter((folder) => folder.selected).length
  const needsWorkspaceChoice = selectedProjects.some((group) => !projects?.targets?.[group.id])
  const selectedWorkspaceCounts = new Map<string, number>()
  for (const group of selectedProjects) {
    const target = projects?.targets?.[group.id]
    if (target)
      selectedWorkspaceCounts.set(target, (selectedWorkspaceCounts.get(target) ?? 0) + 1)
  }
  const personalSelection =
    grouped &&
    !!personalDestination &&
    !needsWorkspaceChoice &&
    selectedWorkspaceCounts.size === 1 &&
    selectedWorkspaceCounts.has(personalDestination.id)
  const startingFolderSync = grouped && value.sync.status === "starting"
  const personalLimitExceeded =
    value.screen === "folders" &&
    personalSelection &&
    projects?.loaded &&
    !projects.loading &&
    !projects.hasMore &&
    session.personalSelectionExceedsLimit(selectedProjects)
  const workspaceUnavailable = Array.from(selectedWorkspaceCounts.keys()).some(
    (id) => !workspaces.some((workspace) => workspace.id === id),
  )
  const workspaceSummary =
    !projects?.loaded || projects.workspaceCheckFailed
      ? ""
      : needsWorkspaceChoice
        ? "Choose a sync destination"
        : workspaceUnavailable
          ? "Selected workspace unavailable"
          : workspaces
              .flatMap((workspace) => {
                const count = selectedWorkspaceCounts.get(workspace.id)
                if (!count) return []
                return `${count} to ${cloudOnboardingDestinationLabel(workspace)}`
              })
              .join(" · ")
  const workspaceNote = workspaceUnavailable
    ? "A selected workspace can’t receive uploads. Choose another destination or Don't sync."
    : needsWorkspaceChoice
      ? "Choose a workspace or Don't sync for each marked folder before starting."
      : null
  const showWorkspaceNote = grouped && projects?.loaded && !projects.loading && !projects.error
  const emptyPartialListing =
    projects?.loaded &&
    !projects.loading &&
    !projects.hasMore &&
    projects.partial &&
    selectableGroups.every((group) => savedDestinations.has(group.id))
  const canRetryFolderCheck =
    grouped &&
    value.cloud.captureEnabled &&
    (value.cloud.setupError || projects?.error || emptyPartialListing)
  const folderStatusRef = useRef<HTMLSpanElement>(null)
  const selectFoldersRef = useRef<HTMLButtonElement>(null)
  const [inlineFolderStatusVisible, setInlineFolderStatusVisible] = useState(true)
  const retryingFolderCheck = projects?.loading && projects.retrying
  const folderError = projects?.error
    ? projects.workspaceCheckFailed
      ? "Workspace availability could not be confirmed."
      : selectableGroups.length
        ? "Couldn’t finish checking folders."
        : "Couldn’t check folders."
    : null
  const folderMessage =
    error ??
    (projects?.error ? null : sessionError) ??
    (personalLimitExceeded ? projectSyncLimitMessage : null) ??
    (grouped
      ? (folderError ??
        setupError ??
        (!value.cloud.captureEnabled
          ? "Uploads are unavailable on this device."
          : projects?.needsChoiceReview
            ? "Review your folders before starting sync."
            : emptyPartialListing
              ? "Some folders couldn’t be checked."
              : ""))
      : captureEnabled
        ? "Upload unavailable. You can save a capture request on this device."
        : value.cloud.syncEnabled
          ? ""
          : "Session sync is coming soon. Nothing will upload.")
  const projectListComplete =
    projects?.loaded &&
    !projects.loading &&
    !projects.partial &&
    !projects.hasMore &&
    !projects.error &&
    !value.cloud.setupError &&
    !value.error &&
    !error
  const showFolderLoading =
    grouped && !folderMessage && (!projects?.loaded || projects.loading || projects.hasMore)
  const showProjectRows = selectableGroups.length > 0
  const hideFooterLoading = showFolderLoading && (!showProjectRows || inlineFolderStatusVisible)
  const showInitialFolderShimmer = showFolderLoading && !showProjectRows && !retryingFolderCheck
  const folderStatusMessage = showFolderLoading
    ? showProjectRows
      ? "Checking more folders"
      : "Checking folders"
    : folderMessage ||
      (projectListComplete && !showProjectRows ? "No folders available to sync" : "")
  const retryUnavailable = disabled || !!projects?.loading
  const showFolderCount = showProjectRows || projectListComplete || showFolderLoading
  const folderStatus = (
    <>
      <span
        id="cloud-folder-status"
        ref={folderStatusRef}
        role="status"
        tabIndex={-1}
        className="min-w-0 wrap-anywhere text-onboarding-muted tabular-nums"
      >
        {folderStatusMessage && (
          <>
            <span className={hideFooterLoading ? "sr-only" : undefined}>
              {folderStatusMessage}
            </span>{" "}
            {!hideFooterLoading && showFolderCount && <span aria-hidden="true">· </span>}
          </>
        )}
        {showFolderCount && <span>{selectableGroups.length} found</span>}
      </span>
      {canRetryFolderCheck && (
        <button
          type="button"
          className="cloud-folder-retry"
          aria-disabled={retryUnavailable}
          onClick={(event) => {
            if (retryUnavailable) return
            if (event.detail === 0) folderStatusRef.current?.focus({ preventScroll: true })
            void (value.cloud.setupError ? session.load() : session.retryFolderCheck())
          }}
        >
          {value.cloud.setupError ? "Retry" : "Retry folder check"}
        </button>
      )}
    </>
  )
  const toolsPhase = value.localTools?.phase ?? "pending"
  const toolsReady = !value.localToolsError && toolsPhase === "ready"
  const toolsTitle = value.localToolsError
    ? "Local tools status unavailable"
    : {
        ready: "Local tools ready",
        pending: "Setting up local tools",
        unavailable: "Local tools unavailable",
        failed: "Local tools setup failed",
      }[toolsPhase]
  const toolsDetail = value.localToolsError
    ? "Check Settings → CLI."
    : toolsPhase === "ready"
      ? "CLI tested · Skill installed"
      : toolsPhase === "failed"
        ? "Try Repair in Settings → CLI."
        : toolsPhase === "unavailable"
          ? "Unavailable for this setup."
          : "CLI and skill"
  const finish = async () => {
    if (busy || (value.screen !== "complete" && value.busy)) return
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
    if (["handoff", "identity", "folders"].includes(value.screen)) {
      if (analytics) noteCloudAction(value.screen, "back")
      if (waiting && !(await session.cancelSilently())) return
      onBack()
    } else await session.go("handoff", "back")
  }
  return (
    <main
      ref={() => session.setVisible(visible)}
      data-paused={!visible || !documentVisible}
      data-auth-enabled={value.cloud.authEnabled}
      className={`onboarding-shell cloud-shell cloud-screen-${value.screen}${value.screen === "folders" ? " flex! flex-col!" : ""}`}
      aria-label="Antiburn sync setup"
    >
      <div className="onboarding-drag-region" data-tauri-drag-region />
      {value.screen === "handoff" ? (
        <section className="cloud-setup" aria-label="Account connection">
          <div className="cloud-connection">
            <img className="cloud-app-icon" src={appIcon} alt="" />
            <h1 className="type-onboarding-title" tabIndex={-1} ref={focusHeading}>
              {value.cloud.authEnabled ? "Sign in to Antiburn" : "Session sync is coming soon"}
            </h1>
            <p className="type-onboarding-body text-onboarding-muted">
              {value.cloud.authEnabled
                ? "Use GitHub in your browser to approve this device. Signing in doesn’t start uploads."
                : "Learn about bringing your session insights together across devices."}
            </p>
            {waiting ? (
              <button
                className="onboarding-secondary"
                disabled={disabled}
                onClick={() => void session.cancel()}
              >
                Cancel sign-in
              </button>
            ) : cleanupPending ? (
              !value.cloud.localResetAvailable && (
                <button
                  className="onboarding-secondary"
                  disabled={disabled || !value.loaded}
                  onClick={() => void session.signOut()}
                >
                  {value.cloud.localCleanupPending ? "Finish signing out" : "Sign out"}
                </button>
              )
            ) : !checkingSignIn ? (
              <button
                className={
                  value.cloud.authEnabled ? "onboarding-primary" : "onboarding-secondary"
                }
                disabled={disabled || !value.loaded}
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
            <p className="cloud-status type-footnote" role="status">
              {value.loaded
                ? cleanupPending
                  ? value.cloud.localResetAvailable
                    ? "Reset sign-in on this device in Settings."
                    : cloudSignOutBeforeSignIn
                  : value.cloud.authEnabled || value.cloud.status === "browser_failed"
                    ? cloudStatusMessage(value.cloud.status)
                    : ""
                : "Checking sign-in availability…"}
            </p>
            {invitationWarning}
          </div>
        </section>
      ) : value.screen === "identity" ? (
        <section className="cloud-setup">
          <div className="cloud-connection cloud-identity w-full">
            <CloudIdentityAvatar
              key={value.cloud.identity?.avatar}
              avatar={value.cloud.identity?.avatar}
            />
            <h1 className="type-onboarding-title" tabIndex={-1} ref={focusHeading}>
              You’re signed in to antiburn
            </h1>
            {invitationWarning}
            {visible && value.cloud.invitationEnabled && value.cloud.identity && (
              <CloudInvitations
                accountId={value.cloud.identity.id}
                onJoined={session.load}
                port={invitationPort}
                previewInvitationCheck={previewInvitationCheck}
                nextStepRef={selectFoldersRef}
                onboarding
              />
            )}
            {value.cloud.setupError && (
              <>
                <p className="type-callout text-onboarding-muted" role="status">
                  {setupError} You can continue locally and manage sync in Settings.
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
            {value.error && (
              <>
                <p className="type-callout text-onboarding-muted" role="alert">
                  {sessionError}
                </p>
                <button
                  className="onboarding-primary"
                  disabled={disabled}
                  onClick={() => void session.go("folders")}
                >
                  Try again
                </button>
              </>
            )}
          </div>
        </section>
      ) : value.screen === "folders" ? (
        <section
          className={`cloud-folder-content min-h-0 flex-1 overflow-hidden${grouped ? " gap-2!" : ""}`}
        >
          <header className={grouped ? "flex flex-col gap-1 pb-4" : "contents"}>
            <h1 className="type-cloud-folder-title" tabIndex={-1} ref={focusHeading}>
              {captureEnabled ? "Choose sources for " : "Choose what to sync to "}
              <span className="text-brand">antiburn</span>
            </h1>
            <p
              id="cloud-sync-description"
              className="type-onboarding-body text-onboarding-muted"
            >
              {grouped
                ? "Sync full sessions from selected folders and their linked worktrees."
                : captureEnabled
                  ? "Choose the folders where Claude saves sessions, or choose an OpenCode V2 database."
                  : "Choose folders to sync their existing and future coding sessions across your devices."}
            </p>
          </header>
          {!grouped && (
            <div className="flex flex-wrap items-center justify-between gap-2 type-callout text-onboarding-muted">
              <span id="cloud-sync-selection">
                {selectedFolders} {selectedFolders === 1 ? "folder" : "folders"} selected
              </span>
              {value.cloud.identity && destination && (
                <span
                  id="cloud-sync-destination"
                  className="min-w-0 wrap-anywhere rounded-control bg-surface-card px-2 py-1 type-footnote"
                  aria-live="polite"
                >
                  {destination.name} · {value.cloud.identity.login}
                </span>
              )}
            </div>
          )}
          {showWorkspaceNote && workspaceNote && (
            <p
              id="cloud-workspace-note"
              className="type-callout text-onboarding-muted"
              role="status"
            >
              {workspaceNote}
            </p>
          )}
          {grouped ? (
            projects && showProjectRows ? (
              <CloudProjectFolders
                groups={
                  projects.loaded && !projects.loading && !projects.hasMore && !projects.error
                    ? orderOnboardingProjectGroups(selectableGroups, workspaces)
                    : selectableGroups
                }
                choices={projects.choices}
                checkingMore={showFolderLoading}
                onCheckingMoreVisibility={setInlineFolderStatusVisible}
                disabled={
                  disabled ||
                  (projects.loading && !projects.loaded) ||
                  !!value.cloud.setupError ||
                  !personalDestination
                }
                homeDirectory={value.homeDirectory}
                workspaces={workspaces}
                destinationId={personalDestination?.id}
                targets={projects.targets}
                suggestedProjectIds={projects.suggestedProjectIds}
                savedDestinations={savedDestinations}
                onOpenFolder={onOpenFolder}
                onSelect={session.selectProject}
              />
            ) : (
              <div aria-hidden="true" className="cloud-folder-list flex-1">
                {showFolderLoading && (
                  <div className="px-4 py-2 type-callout text-onboarding-muted">
                    <span
                      className={
                        showInitialFolderShimmer
                          ? "cloud-folder-loading activity-row-active activity-row-title-shimmer inline-block"
                          : undefined
                      }
                      data-text={showInitialFolderShimmer ? emptyFolderCheckStatus : undefined}
                    >
                      {emptyFolderCheckStatus}
                    </span>
                  </div>
                )}
              </div>
            )
          ) : (
            <ScrollPane
              className="cloud-folder-list"
              viewportLabel="Sync folders"
              viewportTabIndex={0}
              topEdgeFade
              bottomEdgeFade
            >
              {value.cloud.draft.folders.length ? (
                value.cloud.draft.folders.map((folder) => (
                  <div key={cloudSourceKey(folder)} className="cloud-folder-row">
                    <div className="cloud-folder-label">
                      <Folder size={18} aria-hidden />
                      <span>
                        <strong className="type-title-3 font-medium!">
                          {folder.path.split(/[\\/]/).filter(Boolean).at(-1) ?? folder.path}
                        </strong>
                        <small className="type-callout text-onboarding-muted">
                          {captureEnabled && `${cloudSourceLabel(folder)}: `}
                          {folder.path}
                        </small>
                      </span>
                    </div>
                    <span className="cloud-folder-count type-callout text-onboarding-muted">
                      {folder.sessionCount == null
                        ? "Count unavailable"
                        : `${folder.sessionCount}${folder.sessionCountIsPartial ? " recent" : ""} sessions`}
                    </span>
                    <ToggleSwitch
                      aria-label={`${captureEnabled ? "Select" : "Sync"} ${folder.path}`}
                      checked={folder.selected}
                      disabled={disabled}
                      onCheckedChange={(selected) =>
                        void session.selectFolder(
                          folder.path,
                          selected,
                          cloudSourceKind(folder),
                        )
                      }
                    />
                  </div>
                ))
              ) : (
                <p className="cloud-empty type-body text-onboarding-muted">
                  {captureEnabled
                    ? "No sources added. Add a Claude source directory or OpenCode V2 database to save a capture request."
                    : "No folders added. Add a folder to choose what to sync."}
                </p>
              )}
            </ScrollPane>
          )}
          {!grouped && (
            <>
              <button
                className="onboarding-secondary cloud-add"
                disabled={disabled}
                onClick={() => void session.addFolders()}
              >
                <Plus size={16} aria-hidden />
                {captureEnabled ? "Add Claude sources…" : "Add a folder…"}
              </button>
              {captureEnabled && (
                <button
                  className="onboarding-secondary cloud-add"
                  disabled={disabled}
                  onClick={() => void session.addFolders("opencode_sqlite_v2")}
                >
                  <Plus size={16} aria-hidden />
                  Add OpenCode databases…
                </button>
              )}
            </>
          )}
          {!grouped && folderMessage && (
            <p role="status" className="type-callout text-onboarding-muted">
              {folderMessage}
            </p>
          )}
          {grouped && (
            <div className="cloud-folder-footer">
              <div className="flex min-w-0 items-center gap-3 type-callout">{folderStatus}</div>
              {showProjectRows && (
                <div
                  id="cloud-sync-selection"
                  role="status"
                  aria-label="Sync selection"
                  className="flex min-w-0 flex-wrap items-baseline justify-end gap-x-3 gap-y-1 wrap-anywhere text-right type-callout text-onboarding-muted tabular-nums"
                >
                  <strong className="font-medium text-onboarding-ink">
                    {selectedFolders} {selectedFolders === 1 ? "folder" : "folders"} selected
                  </strong>
                  {workspaceSummary && (
                    <>
                      {" "}
                      <span>{workspaceSummary}</span>
                    </>
                  )}
                </div>
              )}
            </div>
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
              {grouped
                ? syncReady
                  ? "Syncing your sessions"
                  : "Continue using Antiburn locally"
                : captureEnabled
                  ? captureSaved
                    ? "Capture request saved"
                    : value.sync.status === "starting"
                      ? "Saving capture request"
                      : "Continue using Antiburn locally"
                  : value.cloud.syncEnabled
                    ? "Syncing your sessions"
                    : "Continue using Antiburn locally"}
            </h1>
            <p className="type-onboarding-body">
              {personalSyncReady ? (
                "Your folder choices are saved. Sessions will sync in the background."
              ) : grouped ? (
                "Manage uploads in Settings. You can pause uploads and review saved work there."
              ) : captureEnabled ? (
                "Upload is unavailable. Saving a request does not confirm that any content was read or captured."
              ) : !value.cloud.syncEnabled ? (
                (setupError ?? "Uploads are unavailable. Continue using Antiburn locally.")
              ) : (
                <>
                  Continue using Antiburn while your sessions sync. Manage uploads in Settings.
                </>
              )}
            </p>
            {value.folderRetryMessage && (
              <p className="type-callout text-onboarding-muted" role="status">
                {value.folderRetryMessage}
              </p>
            )}
          </section>
        </>
      )}
      <footer className="onboarding-footer cloud-footer">
        <div className="flex w-full flex-wrap items-center justify-between gap-3">
          {value.screen === "complete" ? (
            <div className="cloud-outcomes" role="group" aria-label="Setup status">
              <div>
                <span
                  className={`cloud-sync-dot${syncing ? " is-syncing" : ""}${(grouped ? !syncReady : !accepted && !syncing) ? " is-inactive" : ""}`}
                  aria-hidden
                />
                <strong className="type-headline">
                  {grouped
                    ? ongoing && cloudUploadStatusUnknown(ongoing)
                      ? cloudOngoingStatusMessage(ongoing)
                      : value.sync.status === "starting"
                        ? "Starting background sync"
                        : value.sync.status === "ambiguous"
                          ? "Sync not confirmed"
                          : personalSyncReady
                            ? "Syncing to Personal"
                            : ongoing
                              ? cloudOngoingStatusMessage(ongoing)
                              : "Sync not confirmed"
                    : captureEnabled
                      ? "Upload unavailable"
                      : accepted || syncing
                        ? value.sync.status === "partial"
                          ? "Sync needs attention"
                          : value.sync.status === "complete"
                            ? `Synced ${selectedFolders} ${selectedFolders === 1 ? "folder" : "folders"}`
                            : `Syncing ${selectedFolders} ${selectedFolders === 1 ? "folder" : "folders"}`
                        : syncUncertain
                          ? "Sync status unavailable"
                          : value.sync.status === "starting"
                            ? "Starting background sync"
                            : "Sync not started"}
                </strong>
                <span className="type-callout text-onboarding-muted">
                  {grouped
                    ? "Manage uploads in Settings"
                    : captureEnabled
                      ? captureSaved
                        ? "Capture request saved on this device"
                        : value.sync.status === "starting"
                          ? "Saving capture request"
                          : value.sync.status === "cancelled"
                            ? "Capture request cancelled"
                            : "Capture request not confirmed"
                      : accepted || syncing
                        ? value.sync.status === "partial"
                          ? "Some items could not sync"
                          : value.sync.status === "complete"
                            ? "Selected items are up to date"
                            : "Sessions upload in the background"
                        : syncUncertain
                          ? "Your folder selection is kept"
                          : selectedFolders
                            ? "Sync has not started"
                            : "No folders selected for sync"}
                </span>
              </div>
              <div>
                {toolsReady ? (
                  <Check className="cloud-agent-tick" size={12} aria-hidden />
                ) : (
                  <span aria-hidden />
                )}
                <strong className="type-headline">{toolsTitle}</strong>
                <span className="type-callout text-onboarding-muted">{toolsDetail}</span>
              </div>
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
            {value.screen !== "folders" &&
              (error ||
                (value.screen !== "complete" &&
                  value.screen !== "identity" &&
                  value.error)) && (
                <span className="type-footnote" role="alert">
                  {error ?? sessionError}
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
            {value.screen === "identity" &&
              value.cloud.invitationEnabled &&
              !value.cloud.setupError && (
                <button
                  className="onboarding-primary"
                  disabled={disabled}
                  ref={selectFoldersRef}
                  onClick={() => void session.go("folders")}
                >
                  Select folders to sync
                </button>
              )}
            {value.screen === "folders" && (
              <>
                <span role="status" className="sr-only">
                  {startingFolderSync ? "Starting sync…" : ""}
                </span>
                <button
                  className="onboarding-primary"
                  aria-busy={startingFolderSync || undefined}
                  disabled={
                    disabled ||
                    !(grouped
                      ? value.cloud.captureEnabled
                      : captureEnabled || value.cloud.syncEnabled) ||
                    value.cloud.status !== "signed_in" ||
                    !!value.cloud.setupError ||
                    !value.cloud.identity ||
                    value.cloud.destination?.kind !== "personal" ||
                    !value.cloud.destination.id ||
                    (grouped
                      ? !projects?.loaded ||
                        cloudUploadStatusUnknown(value.ongoing) ||
                        projects.loading ||
                        projects.hasMore ||
                        !!projects.error ||
                        needsWorkspaceChoice ||
                        workspaceUnavailable ||
                        personalLimitExceeded ||
                        selectedFolders === 0
                      : !value.cloud.draft.folders.some((folder) => folder.selected))
                  }
                  aria-describedby={[
                    "cloud-sync-description",
                    grouped && folderStatusMessage && "cloud-folder-status",
                    grouped && showProjectRows && "cloud-sync-selection",
                    !grouped && value.cloud.identity && destination && "cloud-sync-destination",
                    showWorkspaceNote && workspaceNote && "cloud-workspace-note",
                  ]
                    .filter(Boolean)
                    .join(" ")}
                  onClick={() => void session.startSync(value)}
                >
                  {grouped ? (
                    <span className="grid">
                      <span
                        className={`col-start-1 row-start-1${startingFolderSync ? " invisible" : ""}`}
                        aria-hidden={startingFolderSync}
                      >
                        Start syncing
                      </span>
                      <span
                        className={`col-start-1 row-start-1 flex items-center justify-center gap-2${startingFolderSync ? "" : " invisible"}`}
                        aria-hidden={!startingFolderSync}
                      >
                        <LoaderCircle
                          size={14}
                          className="motion-safe:animate-spin"
                          aria-hidden
                        />
                        Starting sync…
                      </span>
                    </span>
                  ) : captureEnabled ? (
                    "Save capture request"
                  ) : (
                    "Start syncing"
                  )}
                </button>
              </>
            )}
            {value.screen === "complete" && value.folderRetryMessage && (
              <button
                className="onboarding-secondary"
                disabled={disabled}
                onClick={session.reviewRemainingFolders}
              >
                Review remaining folders
              </button>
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
}
function subscribeVisibility(listener: () => void) {
  document.addEventListener("visibilitychange", listener)
  return () => document.removeEventListener("visibilitychange", listener)
}

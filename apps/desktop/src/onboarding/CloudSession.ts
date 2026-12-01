import {
  emptyCloudSnapshot,
  desktopCloudPort,
  cloudProjectChoices,
  type CloudAccessUpdate,
  type CloudPort,
  type CloudScreen,
  type CloudSnapshot,
  type SyncResult,
  type CloudProjectGroup,
  type CloudProjectChoices,
  type DesktopCloudProjectGroup,
  type CloudProjectSelection,
  type CloudOngoingStatus,
  type CloudDestinationBinding,
  type CloudWorkspace,
  type CloudWorkspaceRecovery,
} from "../lib/cloud"
import { noteCloudAction, noteCloudScreenViewed } from "../lib/onboardingAnalytics"
import { advanceFolderMoveScope, createFolderMove } from "./cloudFolderMove"
import { createFolderRouteWriter, projectSyncConsent } from "./cloudProjectRoutes"
import type { ProjectPages } from "./cloudProjectPages"
import { CloudProjectReader } from "./cloudProjectReader"
import { matchingCloudTeam } from "./CloudOnboardingFolders"
import { cloudReadScopeMessage, retryCloudRead } from "./cloudReadRetry"
import {
  cloudFolderReadChanged,
  savedUploadStatusBecameUnavailable,
  shouldRecheckCloudFolders,
} from "./cloudProjectScope"
import {
  accountViewPatch,
  backfillTarget,
  cloudContextChange,
  cloudUploadStatusUnknown,
  confirmationContextKey,
  confirmsSavedWrite,
  expectedFolderRoute,
  folderSaveError,
  hasSavedProjectPermission,
  matchesUploadPolicy,
  matchesFolderGrant,
  ongoingDestination,
  projectBinding,
  projectConfirmationKey,
  projectSelectionKey,
  projectSyncChoices,
  retryTarget,
  reviewableProjectSelections,
  sameCloudPolicyVersion,
  sameSavedProjectRoutes,
  savedProjectRoutes,
  selectedProjects,
  supportedProjectSelections,
  teamFoldersToConfirm,
  teamStatusPatch,
  uploadPolicy,
  workspaceRecoveryPatch,
  type CloudViewSnapshot,
} from "./cloudSessionState"
import {
  createExactSavedProjectStop,
  createFolderDestinationChange,
  createFolderWriteQueue,
  createSavedProjectUpdate,
} from "./cloudSavedProjectUpdate"
import { createSyncControl } from "./cloudSyncControl"
import { createTeamFolderConfirmation } from "./cloudTeamFolders"
export {
  canBackfillUploads,
  canRetryPersonalUploads,
  cloudOngoingStatusMessage,
  cloudStatusMessage,
  cloudUploadStatusUnknown,
  teamFoldersToConfirm,
  type CloudViewSnapshot,
} from "./cloudSessionState"

/** Use the same browser sign-in label in onboarding and Settings. */
export const cloudGithubSignInLabel = "Sign in with GitHub"

/** Use the same discovery and analytics settings in Sessions and its preloader. */
export const cloudFolderSessionOptions = { analytics: false, projectMode: "automatic" } as const

/**
 * Own one surface's Cloud view, timers, and explicit Start actions.
 * Desktop state owns credentials and durable requests. Events can arrive before
 * IPC replies; revisions reject late replies, and context changes clear consent.
 * Unsubscribing stops observation, not saved requests or desktop byte retention.
 */
export class CloudSession {
  private snapshot: CloudViewSnapshot = {
    contextRevision: 0,
    homeDirectory: null,
    cloud: emptyCloudSnapshot,
    screen: "handoff",
    sync: { status: "unavailable" },
    localTools: null,
    localToolsError: false,
    accountLoading: false,
    accountBusy: false,
    busy: false,
    error: null,
    loaded: false,
  }
  private listeners = new Set<() => void>()
  private stop: (() => void) | undefined
  private stopOngoing: (() => void) | undefined
  private stopWorkspace: (() => void) | undefined
  private stopLocalTools: (() => void) | undefined
  private localToolsLoading = false
  private localToolsEventGeneration = 0
  private localToolsStatusRevision = -1
  private accountRead: AbortController | undefined
  private accountActionPending = false
  private otherActionPending = false
  private workspaceRead: AbortController | undefined
  private projectPages: ProjectPages | undefined
  private previewPages: ProjectPages | undefined
  private discoveryChoices = new Map<string, string>()
  private suggestedProjectIds = new Set<string>()
  private readonly projectReader: CloudProjectReader
  private projectChoices: Record<string, boolean> = {}
  private projectTargets: Record<string, string> = {}
  private confirmedProjectChoices: CloudProjectChoices = {}
  private needsChoiceReview = false
  private ongoingRevision = 0
  private projectSyncState: "pending" | "started" | undefined
  private returnedFromFolderDraftFor: string | undefined
  private timer: ReturnType<typeof setTimeout> | undefined
  private generation = 0
  private revision = 0
  private active = false
  private visible = true
  private viewed: CloudScreen | null = null
  private syncInFlight = false
  private consentRevision = 0
  private folderMoveScope = { authority: 0, account: 0 }
  private readonly port: CloudPort
  private readonly analytics: boolean
  private readonly onboardingProjectPicker: boolean
  private readonly requireOnboardingDestination: boolean
  /** Set folder paging and consent defaults for the caller. */
  constructor(
    port: CloudPort = desktopCloudPort,
    {
      analytics = true,
      projectMode = "manual",
    }: { analytics?: boolean; projectMode?: "manual" | "automatic" | "onboarding" } = {},
  ) {
    this.port = port
    this.analytics = analytics
    this.onboardingProjectPicker = projectMode !== "automatic"
    this.requireOnboardingDestination =
      projectMode === "onboarding" ||
      (this.onboardingProjectPicker && !!port.ongoing?.previewGroups)
    this.projectReader = new CloudProjectReader(port, {
      automaticPaging: projectMode === "automatic",
      getSnapshot: this.getSnapshot,
      accountRevision: () => this.revision,
      policyRevision: () => this.ongoingRevision,
      receiveAccount: (cloud) => {
        if (!this.accountActionPending) this.receive(cloud)
      },
      receivePolicy: (status) => this.receiveOngoing(status),
      receiveWorkspace: (recovery) => this.receiveWorkspaceRecovery(recovery),
      isActive: () => this.active,
      isVisible: () => this.visible,
      getPages: () => this.projectPages,
      needsChoiceReview: () => this.needsChoiceReview,
      publishProjects: (projects) => {
        if (projects.scopeInvalid && !this.snapshot.projects?.scopeInvalid)
          this.invalidateContentConfirmation()
        this.publish({ projects })
      },
      publishWorkspaces: (workspaces) => {
        const projects = this.snapshot.projects
        if (!projects) return
        const selectionKey = this.projectSelectionKey(
          projects.groups,
          projects.choices,
          workspaces ?? [],
        )
        if (selectionKey !== projects.selectionKey) this.invalidateContentConfirmation()
        this.publish({ projects: { ...projects, workspaces, selectionKey } })
      },
      publishGroups: (pages, workspaces, state) =>
        this.publishProjectGroups(pages, workspaces, state),
    })
  }
  /** Return the stable snapshot expected by useSyncExternalStore. */
  getSnapshot = () => this.snapshot
  /** Fence device upload controls when the account or grant authority changes. */
  deviceUploadAuthority = () => this.folderMoveScope.authority
  /** Observe snapshots without starting reads. The host owns the active subscription. */
  subscribeSnapshot = (listener: () => void) => {
    this.snapshotListeners.add(listener)
    return () => {
      this.snapshotListeners.delete(listener)
    }
  }
  private snapshotListeners = new Set<() => void>()

  /** Start observation for the first reader; the last unsubscribe fences late replies. */
  subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    if (!this.active) {
      this.active = true
      document.addEventListener("visibilitychange", this.visibility)
      window.addEventListener("focus", this.refreshIncompleteProjects)
      void this.load()
    }
    return () => {
      this.listeners.delete(listener)
      if (this.listeners.size === 0) {
        this.active = false
        this.generation++
        this.stop?.()
        this.stop = undefined
        this.stopOngoing?.()
        this.stopOngoing = undefined
        this.stopWorkspace?.()
        this.stopWorkspace = undefined
        this.stopLocalTools?.()
        this.stopLocalTools = undefined
        this.localToolsLoading = false
        this.accountActionPending = false
        this.projectReader.abort()
        this.accountRead?.abort()
        this.workspaceRead?.abort()
        clearTimeout(this.timer)
        document.removeEventListener("visibilitychange", this.visibility)
        window.removeEventListener("focus", this.refreshIncompleteProjects)
        this.viewed = null
        this.publish({ busy: false, accountLoading: false, canPauseBackfill: false })
      }
    }
  }
  /** Suspend timers and screen analytics while the host surface is hidden. */
  setVisible = (visible: boolean) => {
    if (this.visible === visible) return
    this.visible = visible
    if (!visible && this.projectReader.hasRead) this.projectReader.suspend()
    else if (visible) this.refreshIncompleteProjects()
    this.visibility()
  }
  private visibility = () => {
    if (!this.visible || document.hidden) this.viewed = null
    this.schedule()
    this.recordView()
  }
  private refreshIncompleteProjects = () => {
    const { projects } = this.snapshot
    if (!this.active || !this.visible) return
    if (this.projectReader.queueFailedPageRecheck()) return
    if (
      !this.projectReader.hasRead &&
      (this.projectReader.hasPendingAutomaticPages ||
        shouldRecheckCloudFolders(this.snapshot) ||
        !!projects?.refreshError ||
        (!!projects && !projects.loaded && !projects.scopeInvalid))
    )
      void this.loadProjects(this.projectReader.hasPendingAutomaticPages)
  }
  /** Count visible entries only, not state events or repeated renders. */
  private recordView() {
    if (
      this.analytics &&
      this.active &&
      this.visible &&
      !document.hidden &&
      this.snapshot.loaded &&
      this.viewed !== this.snapshot.screen
    ) {
      this.viewed = this.snapshot.screen
      noteCloudScreenViewed(this.snapshot.screen)
    }
  }
  /** Replace view state and notify subscribers without changing desktop authority. */
  private publish(patch: Partial<CloudViewSnapshot>) {
    const wasBusy = this.snapshot.busy
    if (patch.busy !== undefined) this.otherActionPending = patch.busy
    this.snapshot = {
      ...this.snapshot,
      ...patch,
      busy: this.accountActionPending || this.otherActionPending,
      accountBusy: this.accountActionPending,
      contextRevision: this.consentRevision,
    }
    this.listeners.forEach((listener) => listener())
    this.snapshotListeners.forEach((listener) => listener())
    this.recordView()
    this.schedule()
    // A cancelled folder request can release its worker before the save finishes.
    if (wasBusy && !this.snapshot.busy) void this.projectReader.resumeAfterWrite()
  }
  /** Desktop state owns bindings. Authority and root changes clear pending consent.
   * Setup failures stop pending discovery and keep cached choices available.
   */
  private receive(value: CloudSnapshot) {
    this.revision++
    const previous = this.snapshot.cloud
    const { resetProjects, contextChanged, sourcesChanged } = cloudContextChange(
      previous,
      value,
    )
    const setupFailed = !!value.setupError && !this.snapshot.cloud.setupError
    if (resetProjects || sourcesChanged || setupFailed) {
      this.projectReader.abort()
      this.previewPages = undefined
      for (const id of this.discoveryChoices.keys()) {
        delete this.projectChoices[id]
        delete this.projectTargets[id]
      }
      this.discoveryChoices.clear()
      for (const id of this.suggestedProjectIds) {
        delete this.projectChoices[id]
        delete this.projectTargets[id]
      }
      this.suggestedProjectIds = new Set()
    }
    if (resetProjects || sourcesChanged) this.folderRouteWriter.reset()
    if (resetProjects) {
      if (this.snapshot.cloud.identity) this.projectReader.forgetCachedPages()
      this.projectPages = undefined
      this.projectChoices = {}
      this.projectTargets = {}
      this.confirmedProjectChoices = {}
      this.needsChoiceReview = false
      this.projectSyncState = undefined
    }
    const patch = accountViewPatch(this.snapshot, value, {
      resetProjects,
      contextChanged,
      projectSyncState: this.projectSyncState,
    })
    // Keep a local Back action when a desktop event repeats the unsaved screen.
    const accountId = value.identity?.id
    if (this.returnedFromFolderDraftFor && accountId) {
      if (accountId !== this.returnedFromFolderDraftFor || value.draft.screen !== "folders")
        this.returnedFromFolderDraftFor = undefined
      else if (patch.screen === "folders")
        patch.screen = value.status === "signed_in" ? "identity" : "handoff"
    }
    if (!resetProjects && (sourcesChanged || setupFailed) && this.snapshot.projects)
      patch.projects = {
        ...this.snapshot.projects,
        preview: false,
        loaded: sourcesChanged ? false : this.snapshot.projects.loaded,
        loading: false,
        retrying: false,
        retryStage: undefined,
        paging: undefined,
        hasMore: sourcesChanged ? false : this.snapshot.projects.hasMore,
      }
    if (contextChanged) {
      this.folderMoveScope = advanceFolderMoveScope(this.folderMoveScope, previous, value)
      this.consentRevision++
    }
    this.publish(patch)
  }
  /** Check browser expiry while visible; never poll signed-in accounts. */
  private schedule() {
    clearTimeout(this.timer)
    if (
      this.active &&
      this.visible &&
      !document.hidden &&
      !this.accountActionPending &&
      this.snapshot.cloud.authEnabled &&
      ["opening", "waiting"].includes(this.snapshot.cloud.status)
    ) {
      const expiresAt = this.snapshot.cloud.expiresAt
      if (expiresAt) {
        const delay = expiresAt * 1000 - Date.now() + 100
        // Desktop owns expiry. Do not poll after the deadline passes.
        if (delay > 0) this.timer = setTimeout(() => void this.refresh(), delay)
      }
    }
  }
  /** Discard reads superseded by a desktop event or a later subscription generation. */
  private async refresh() {
    const generation = this.generation
    const revision = this.revision
    const previousError = this.snapshot.error
    const current = () =>
      this.active &&
      !this.accountActionPending &&
      generation === this.generation &&
      revision === this.revision
    try {
      const value = await this.port.read()
      if (current()) this.receive(value)
    } catch {
      if (current() && !this.snapshot.busy && this.snapshot.error === previousError)
        this.publish({
          accountReadFailed: true,
          error: "Could not check Cloud. Try again.",
        })
    }
  }
  /** Observe tools without blocking account or folder reads. Order successful
   * results by native revision. Later events take priority over query errors,
   * which have no revision.
   */
  private async loadLocalTools() {
    if (!this.active || this.localToolsLoading) return
    const generation = this.generation
    const current = () => this.active && generation === this.generation
    this.localToolsLoading = true
    let eventGeneration = this.localToolsEventGeneration
    try {
      if (!this.stopLocalTools) {
        this.publish({ localTools: null, localToolsError: false })
        const stop = await this.port.localTools.watch((localTools) => {
          if (current() && localTools.revision >= this.localToolsStatusRevision) {
            this.localToolsEventGeneration++
            this.localToolsStatusRevision = localTools.revision
            this.publish({ localTools, localToolsError: false })
          }
        })
        if (!current()) {
          stop()
          return
        }
        this.stopLocalTools = stop
      }
      eventGeneration = this.localToolsEventGeneration
      const localTools = await this.port.localTools.read()
      if (current() && localTools.revision >= this.localToolsStatusRevision) {
        this.localToolsStatusRevision = localTools.revision
        this.publish({ localTools, localToolsError: false })
      }
    } catch {
      if (current() && eventGeneration === this.localToolsEventGeneration)
        this.publish({ localToolsError: true })
    } finally {
      if (current()) this.localToolsLoading = false
    }
  }
  /** Attach events before independent account and tool reads. */
  load = async () => {
    const generation = this.generation
    this.accountRead?.abort()
    const read = (this.accountRead = new AbortController())
    const { signal } = read
    const currentLoad = () =>
      this.active && generation === this.generation && this.accountRead === read
    const accountTimeout = new Error("Cloud account read timed out.")
    const timeout = setTimeout(() => read.abort(accountTimeout), 30_000)
    this.publish({
      accountLoading: true,
      ...(this.snapshot.accountReadFailed ? { error: null, accountReadFailed: false } : {}),
    })
    void this.loadLocalTools()
    let readRevision: number | undefined
    let startedDuringAction = this.accountActionPending
    let projectsAtDispatch = this.snapshot.projects
    const acceptsReply = () =>
      (readRevision === undefined || readRevision === this.revision) &&
      !startedDuringAction &&
      !this.accountActionPending
    try {
      if (!this.stop) {
        const stop = await this.port.watch((value) => {
          if (this.active && generation === this.generation) {
            const previous = this.snapshot.cloud
            // A recovery event cancels backoff even while an account read is pending.
            if (previous.setupError && !value.setupError) this.projectReader.abort()
            this.receive(value)
            if (cloudFolderReadChanged(previous, this.snapshot)) void this.loadProjects()
          }
        })
        if (!currentLoad()) {
          stop()
          return
        }
        this.stop = stop
      }
      if (!this.stopOngoing) {
        const stop = await this.port.ongoing.watch((status) => {
          if (this.active && generation === this.generation) this.receiveOngoing(status, true)
        })
        if (!currentLoad()) {
          stop()
          return
        }
        this.stopOngoing = stop
      }
      if (this.port.watchWorkspace && !this.stopWorkspace) {
        const stop = await this.port.watchWorkspace((connection) => {
          if (this.active && generation === this.generation) this.receiveWorkspace(connection)
        })
        if (!currentLoad()) {
          stop()
          return
        }
        this.stopWorkspace = stop
      }
      if (this.port.displayHome) {
        void this.port
          .displayHome()
          .then((homeDirectory) => {
            if (this.active && generation === this.generation) this.publish({ homeDirectory })
          })
          .catch(() => {
            // A failed display lookup leaves raw paths visible without blocking setup.
            if (this.active && generation === this.generation)
              this.publish({ homeDirectory: null })
          })
      }
      readRevision = this.revision
      startedDuringAction = this.accountActionPending
      projectsAtDispatch = this.snapshot.projects
      const value = await retryCloudRead(
        () => this.projectReader.request(this.port.read, signal),
        signal,
        (value) => value.status === "signed_in" && !value.destination,
      )
      if (signal.aborted || !currentLoad()) return
      if (acceptsReply()) this.receive(value)
    } catch {
      if ((signal.aborted && signal.reason !== accountTimeout) || !currentLoad()) return
      if (acceptsReply() && !this.snapshot.busy) {
        this.publish({
          loaded: true,
          accountReadFailed: true,
          error: "Could not load Cloud. Try again or continue locally.",
        })
        return
      }
    } finally {
      clearTimeout(timeout)
      if (this.accountRead === read) {
        this.accountRead = undefined
        if (this.active && generation === this.generation)
          this.publish({ accountLoading: false })
      }
    }
    if (
      this.active &&
      generation === this.generation &&
      this.snapshot.cloud.identity &&
      (!this.snapshot.projects || projectsAtDispatch === this.snapshot.projects)
    )
      await this.loadProjects()
  }
  /** Apply legacy cleanup only to the active account. It does not change consent. */
  private receiveWorkspace(recovery: CloudWorkspaceRecovery) {
    const { accountId, workspaceId } = recovery
    const binding = this.projectBinding(true)
    if (binding?.accountId !== accountId || binding.destinationId === workspaceId) return
    this.receiveWorkspaceRecovery(recovery)
  }
  /** Merge recovery from a status read or a newer cleanup event. */
  private receiveWorkspaceRecovery(recovery: CloudWorkspaceRecovery) {
    const patch = workspaceRecoveryPatch(this.snapshot, recovery)
    if (patch) this.publish(patch)
  }
  /** Accept only the observed account's policy. No status event grants new consent. */
  private receiveOngoing(status: CloudOngoingStatus, includeTeams = false) {
    const destination = ongoingDestination(this.snapshot.cloud, status)
    const device =
      status.deviceUploadEnabled === undefined
        ? {}
        : { deviceUploadEnabled: status.deviceUploadEnabled }
    if (destination === "device") {
      if (status.deviceUploadEnabled !== undefined) {
        this.ongoingRevision++
        this.publish(device)
      }
      return
    }
    // A pending folder change owns the readback for its write.
    const recheck =
      includeTeams &&
      !this.syncInFlight &&
      savedUploadStatusBecameUnavailable(this.snapshot, status)
    if (destination === "team" && status.destinationId) {
      this.publish({
        ...device,
        ...teamStatusPatch(this.snapshot, status.destinationId, status),
      })
      if (recheck) void this.loadProjects()
      return
    }
    if (destination !== "personal") return
    this.ongoingRevision++
    if (includeTeams) {
      for (const team of status.teamStatuses ?? []) this.receiveOngoing(team)
    }
    if (cloudUploadStatusUnknown(status)) {
      this.invalidateContentConfirmation()
      this.publish({ ...device, ongoing: status })
      if (recheck) void this.loadProjects()
      return
    }
    this.confirmedProjectChoices = status.projectChoices ?? {}
    this.needsChoiceReview =
      status.consentVersion === "desktop-project-sync-v1" &&
      Object.keys(this.confirmedProjectChoices).length === 0
    const projects = this.snapshot.projects
    if (projects?.loaded && !projects.loading) {
      const choices = cloudProjectChoices(
        projects.groups,
        this.confirmedProjectChoices,
        this.projectChoices,
        this.defaultProjectSelection(projects.workspaces),
      )
      const selectionKey = this.projectSelectionKey(projects.groups, choices)
      if (selectionKey !== projects.selectionKey) this.invalidateContentConfirmation()
      this.publish({
        ...device,
        ongoing: status,
        projects: {
          ...projects,
          choices,
          selectionKey,
          needsChoiceReview: this.needsChoiceReview,
        },
      })
    } else this.publish({ ...device, ongoing: status })
  }
  private projectBinding(allowSetupError = false): CloudDestinationBinding | null {
    return projectBinding(this.snapshot.cloud, allowSetupError)
  }
  /** Keep destination choices explicit when a team policy already exists. */
  private defaultProjectSelection(workspaces?: readonly CloudWorkspace[]) {
    return (
      !this.requireOnboardingDestination &&
      !this.needsChoiceReview &&
      (workspaces?.length ?? 0) <= 1 &&
      Object.keys(this.snapshot.teamStatuses ?? {}).length === 0
    )
  }
  private supportedProjectSelections(group: DesktopCloudProjectGroup): CloudProjectSelection[] {
    return supportedProjectSelections(group, this.projectPages?.sources ?? [])
  }
  private selectedProjects(
    choices: CloudProjectChoices = this.snapshot.projects?.choices ?? {},
  ): CloudProjectSelection[] {
    return selectedProjects(
      this.projectPages?.groups ?? [],
      this.projectPages?.sources ?? [],
      choices,
    )
  }
  private projectSelectionKey(
    groups: CloudProjectGroup[],
    choices: CloudProjectChoices,
    workspaces = this.snapshot.projects?.workspaces,
  ) {
    return projectSelectionKey(
      groups,
      choices,
      this.selectedProjects(choices),
      this.projectTargets,
      workspaces,
    )
  }
  private projectConfirmationKey(group: DesktopCloudProjectGroup) {
    return projectConfirmationKey(group, this.supportedProjectSelections(group))
  }
  /** Display account-bound folder evidence. Desktop checks additions before saving. */
  private publishProjectGroups(
    pages: ProjectPages,
    workspaces: readonly CloudWorkspace[] | undefined,
    state?: "provisional" | "preview" | "refreshing" | "paging" | "paused",
  ) {
    const provisional = state === "provisional"
    const preview = state === "preview"
    if (preview) this.previewPages = pages
    else if (!provisional) this.projectPages = pages
    const listing = this.projectReader.viewProjects(pages, provisional, state === "paused")
    const { hasMore } = listing
    const keepPrevious =
      !this.snapshot.projects?.scopeInvalid && (state !== undefined || hasMore || pages.partial)
    const groups = listing.groups
    if (keepPrevious) {
      const current = new Map(groups.map((group) => [group.id, group]))
      for (const previous of this.snapshot.projects?.groups ?? []) {
        if (!previous.captureSupported && !previous.previouslyEligible) continue
        const next = current.get(previous.id)
        if (next?.captureSupported) continue
        if (next) next.previouslyEligible = true
        else
          groups.push({
            ...previous,
            captureSupported: false,
            discoveryStale: true,
            previouslyEligible: true,
          })
      }
    }
    if (!provisional && !preview && !hasMore && state === undefined) {
      for (const [id, binding] of this.discoveryChoices) {
        const group = pages.groups.find((item) => item.id === id)
        if (group?.captureSupported && this.projectConfirmationKey(group) === binding) continue
        this.discoveryChoices.delete(id)
        delete this.projectTargets[id]
        if (group) this.projectChoices[id] = false
        else delete this.projectChoices[id]
      }
      this.previewPages = undefined
      if (this.port.ongoing?.previewGroups && this.onboardingProjectPicker && !pages.partial) {
        const suggested = new Set<string>()
        const previousSuggestions = this.suggestedProjectIds
        const savedChoices = [
          this.confirmedProjectChoices,
          ...Object.values(this.snapshot.teamStatuses ?? {}).map(
            (policy) => policy.projectChoices ?? {},
          ),
        ]
        for (const group of groups) {
          const team = matchingCloudTeam(group.githubOrganization, workspaces)
          const automaticallySelected = previousSuggestions.has(group.id)
          if (automaticallySelected) {
            delete this.projectChoices[group.id]
            delete this.projectTargets[group.id]
            this.discoveryChoices.delete(group.id)
          }
          if (
            !team ||
            !group.captureSupported ||
            this.needsChoiceReview ||
            cloudUploadStatusUnknown(this.snapshot.ongoing) ||
            this.hasSavedProject(group.id) ||
            Object.hasOwn(this.projectChoices, group.id) ||
            savedChoices.some(
              (saved) =>
                Object.hasOwn(saved, group.id) ||
                (!!group.legacyOptOutId && Object.hasOwn(saved, group.legacyOptOutId)),
            ) ||
            !!teamFoldersToConfirm(this.snapshot, team.id)
          )
            continue
          this.projectChoices[group.id] = true
          this.projectTargets[group.id] = team.id
          if (group.confirmationKey) this.discoveryChoices.set(group.id, group.confirmationKey)
          suggested.add(group.id)
        }
        for (const id of previousSuggestions) {
          if (!suggested.has(id) && !groups.some((group) => group.id === id)) {
            delete this.projectChoices[id]
            delete this.projectTargets[id]
            this.discoveryChoices.delete(id)
          }
        }
        this.suggestedProjectIds = suggested
      }
    }
    const choices = provisional
      ? Object.fromEntries(groups.map(({ id }) => [id, false]))
      : cloudProjectChoices(
          groups,
          this.confirmedProjectChoices,
          this.projectChoices,
          this.defaultProjectSelection(workspaces),
        )
    const selectionKey = provisional
      ? ""
      : this.projectSelectionKey(groups, choices, workspaces ?? [])
    if (this.snapshot.projects?.selectionKey !== selectionKey)
      this.invalidateContentConfirmation()
    this.publish({
      projects: {
        groups,
        choices,
        workspaces,
        targets: provisional ? undefined : this.projectTargets,
        loaded: !provisional && !preview,
        loading: provisional || preview,
        preview,
        suggestedProjectIds: this.suggestedProjectIds,
        retrying: state === "refreshing",
        paging:
          state === "paging" || (state === "refreshing" && hasMore) ? "pending" : undefined,
        partial: pages.partial,
        hasMore: state === "paging" || hasMore,
        scopeInvalid: provisional && !!this.snapshot.projects?.scopeInvalid,
        needsChoiceReview: this.needsChoiceReview,
        error: null,
        selectionKey,
      },
    })
  }
  get usesContinuousFolderDiscovery() {
    return !!this.port.ongoing?.previewGroups
  }
  get waitingForFolderInventory() {
    return this.usesContinuousFolderDiscovery && !!this.snapshot.projects?.hasMore
  }
  get folderInventoryPaused() {
    const projects = this.snapshot.projects
    return (
      this.waitingForFolderInventory &&
      !!projects?.loaded &&
      !projects.loading &&
      !projects.retrying &&
      !projects.paging
    )
  }
  get onboardingSelectionNeedsReview() {
    const projects = this.snapshot.projects
    return Object.keys(this.projectTargets).some((id) => {
      if (this.hasSavedProject(id)) return false
      const group = projects?.groups.find((item) => item.id === id)
      const staged = this.discoveryChoices.get(id)
      return (
        !group?.captureSupported ||
        group.discoveryStale ||
        !staged ||
        group.confirmationKey !== staged
      )
    })
  }
  openProjectFolder = async (id: string) => {
    const binding = this.projectBinding()
    const group = this.snapshot.projects?.groups.find((item) => item.id === id)
    const open = this.port.ongoing?.openProjectFolder
    if (!binding || !group?.canOpen || !group.captureSupported || group.discoveryStale || !open)
      throw new Error("The folder is no longer available.")
    await open(binding, id)
  }
  /** Read folder evidence without saving draft choices. */
  loadProjects = (more = false, retryInBackground = true) =>
    this.projectReader.load(more, retryInBackground)
  /** Check folder access without blocking the rest of the account pane. */
  retryFolderScope = () => this.projectReader.retryScope()
  /** Extend the visible draft only after an explicit page request. */
  loadMoreProjects = () => this.loadProjects(true)
  /** Stage a local group choice for the current account. Only Start saves consent. */
  selectProject = (id: string, selected: boolean, target?: string, settings = false) => {
    const projects = this.snapshot.projects
    const group = projects?.groups.find((item) => item.id === id)
    const binding = this.projectBinding()
    if (
      !binding ||
      !projects ||
      (!projects.preview && !this.projectReader.canUseChoices) ||
      !!projects.error ||
      this.accountActionPending ||
      !group ||
      this.hasSavedProject(id, settings) ||
      (selected &&
        (!group.captureSupported ||
          (target &&
            target !== binding.destinationId &&
            !projects.workspaces?.some(({ id, kind }) => id === target && kind === "team"))))
    )
      return
    if (!settings) this.discoveryChoices.delete(id)
    if (!settings && selected && target) {
      const pages = projects.preview ? this.previewPages : this.projectPages
      const row = pages?.groups.find((item) => item.id === id)
      if (row && pages)
        this.discoveryChoices.set(
          id,
          projectConfirmationKey(row, supportedProjectSelections(row, pages.sources)),
        )
    }
    this.invalidateContentConfirmation()
    if (this.suggestedProjectIds.has(id)) {
      this.suggestedProjectIds = new Set(this.suggestedProjectIds)
      this.suggestedProjectIds.delete(id)
    }
    this.projectTargets = { ...this.projectTargets }
    delete this.projectTargets[id]
    if (selected && target) this.projectTargets[id] = target
    this.projectChoices = { ...this.projectChoices, [id]: selected }
    const choices = { ...projects.choices, [id]: selected }
    this.publish({
      projects: {
        ...projects,
        choices,
        targets: this.projectTargets,
        suggestedProjectIds: this.suggestedProjectIds,
        selectionKey: this.projectSelectionKey(projects.groups, choices),
      },
    })
  }

  /** Match saved repository IDs or exact folder grants, without comparing origin URLs. */
  projectHasSavedPermission = (
    id: string,
    policy: CloudOngoingStatus | null | undefined = this.snapshot.ongoing,
    exact = false,
  ) => {
    return hasSavedProjectPermission(
      this.projectPages?.groups.find((item) => item.id === id),
      policy,
      exact,
    )
  }

  private hasSavedProject(id: string, exact = false) {
    return (
      this.projectHasSavedPermission(id, undefined, exact) ||
      Object.values(this.snapshot.teamStatuses ?? {}).some((policy) =>
        this.projectHasSavedPermission(id, policy, exact),
      )
    )
  }

  /** Source recovery may recheck only an already saved Personal binding. */
  projectHasReviewableSource = (id: string) => {
    const group = this.projectPages?.groups.find((item) => item.id === id)
    return !!group && this.reviewableProjectSelections(group, this.snapshot.ongoing).length > 0
  }

  private reviewableProjectSelections(
    group: DesktopCloudProjectGroup,
    policy: CloudOngoingStatus | null | undefined,
  ) {
    return reviewableProjectSelections(
      this.supportedProjectSelections(group),
      policy,
      group.repositoryWide ? group.id : undefined,
    )
  }

  setSavedProject = createSavedProjectUpdate({
    getPort: () => this.port.ongoing,
    getBinding: (allowSetupError) => this.projectBinding(allowSetupError),
    getGroup: (id) => this.projectPages?.groups.find((group) => group.id === id),
    getSnapshot: this.getSnapshot,
    isCurrentConfirmation: (context) => this.isCurrentConfirmation(context),
    isSyncInFlight: () => this.syncInFlight,
    canUseChoices: () => this.projectReader.canUseChoices,
    hasSavedProject: (id) => this.hasSavedProject(id, true),
    confirmationKey: (group) => this.projectConfirmationKey(group),
    reviewableSelections: (group, policy) => this.reviewableProjectSelections(group, policy),
    supportedSelections: (group) => this.supportedProjectSelections(group),
    getGeneration: () => (this.active ? this.generation : undefined),
    getAuthority: () => this.folderMoveScope.authority,
    publish: (patch) => this.publish(patch),
    finishRead: () => this.projectReader.finishRead(),
    receive: (status) => this.receiveOngoing(status),
  })
  /** Move one saved folder group after explicit Settings Save. */
  moveSavedProject = createFolderMove({
    getPort: () => this.port.ongoing,
    getSnapshot: this.getSnapshot,
    getDiscovery: () => ({ pages: this.projectPages, choices: this.confirmedProjectChoices }),
    canStart: (context) => !this.syncInFlight && this.isCurrentConfirmation(context),
    scope: () => ({ ...this.folderMoveScope, generation: this.active ? this.generation : -1 }),
    setInFlight: (busy) => (this.syncInFlight = busy),
    publish: (patch) => this.publish(patch),
    receiveStatus: (status) => this.receiveOngoing(status),
  })
  /** Pause or resume uploads on this device without retrying interrupted work. */
  controlSync = (paused: boolean, context = this.snapshot) =>
    this.changeSyncControl(
      (port) =>
        paused
          ? port.setEnabled(false)
          : port.setEnabled(true, projectBinding(context.cloud, false) ?? undefined),
      { pause: paused },
    ).then((result) => result === "requested")

  private confirmTeamFolders = createTeamFolderConfirmation({
    getPort: () => this.port.ongoing,
    getSnapshot: this.getSnapshot,
    getDraft: () => ({
      pages: this.projectPages,
      choices: this.projectChoices,
      targets: this.projectTargets,
    }),
    generation: () => (this.active ? this.generation : undefined),
    authority: () => this.folderMoveScope.authority,
    canStart: (context) => !this.syncInFlight && this.isCurrentConfirmation(context),
    canUseChoices: () => this.projectReader.canUseChoices,
    hasSavedProject: (id) => this.hasSavedProject(id, true),
    finishRead: () => this.projectReader.finishRead(),
    publish: (patch) => this.publish(patch),
    receive: (status) => this.receiveOngoing(status),
    clearCommittedChoices: (ids, draft, targets) =>
      this.clearCommittedChoices(ids, draft, targets),
  })

  /** Retry only the Personal policy shown when the user selected Retry. */
  retrySync = async (context: CloudViewSnapshot) => {
    const target = retryTarget(context, this.snapshot, this.projectBinding(true))
    if (target)
      await this.changeSyncControl((port) => port.retry(target.binding, target.revision))
  }

  /** Retry the exact Team chosen in Settings. Never fall back to Personal. */
  retryTeamSync = async (context: CloudViewSnapshot, destinationId: string) => {
    const target = retryTarget(context, this.snapshot, this.projectBinding(true), destinationId)
    const policy = this.snapshot.teamStatuses?.[destinationId]
    if (target && policy && !this.syncInFlight)
      await this.changeSyncControl((port) => port.retry(target.binding, target.revision), {
        team: policy,
      })
  }

  /** Ask desktop to scan the exact saved policy shown in Settings. */
  private backfillSync = async (context: CloudViewSnapshot, teamId?: string) => {
    const backfill = this.port.ongoing.backfill
    const target = backfillTarget(context, this.snapshot, this.projectBinding(true), teamId)
    if (!backfill || !target || this.syncInFlight) return "stopped" as const
    return this.changeSyncControl(() => backfill(target.binding, target.revision), {
      team: target.team,
      backfillCurrent: () =>
        matchesUploadPolicy(
          uploadPolicy(this.snapshot, teamId),
          target.binding,
          target.revision,
        ),
    })
  }

  /** Request a full scan of each eligible saved workspace without changing folder access. */
  syncNow = async (context: CloudViewSnapshot) => {
    const generation = this.generation
    const anchor = projectBinding(context.cloud, false)
    if (!anchor) return false
    let requested = false
    let scanError: string | undefined
    for (const teamId of [undefined, ...Object.keys(context.teamStatuses ?? {})]) {
      if (!this.active || generation !== this.generation) return false
      const current = this.snapshot
      if (!backfillTarget(context, current, this.projectBinding(), teamId)) continue
      const result = await this.backfillSync(context, teamId)
      if (result === "stopped") return false
      if (result === "requested") requested = true
      else scanError ??= result.error
    }
    if (scanError && this.active && generation === this.generation && !this.snapshot.busy)
      this.publish({ uploadActionError: scanError })
    return requested && !scanError
  }

  /** Clear only the error that the user chose to review. */
  clearUploadActionError = (message: string | null | undefined) => {
    if (message && this.snapshot.uploadActionError === message)
      this.publish({ uploadActionError: null })
  }

  private changeSyncControl = createSyncControl({
    getPort: () => this.port.ongoing,
    getSnapshot: this.getSnapshot,
    generation: () => (this.active ? this.generation : undefined),
    authority: this.deviceUploadAuthority,
    policyRevision: () => this.ongoingRevision,
    publish: (patch) => this.publish(patch),
    receive: (status) => this.receiveOngoing(status, true),
  })
  /** Serialize surface actions and reject replies superseded by desktop events. */
  private async run(
    action: Parameters<typeof noteCloudAction>[1] | null,
    task: () => Promise<CloudSnapshot>,
    {
      failureMessage = () => "Cloud could not complete that action. Try again.",
      canInterrupt = false,
    }: { failureMessage?: (error: unknown) => string | null; canInterrupt?: boolean } = {},
  ) {
    if (this.accountActionPending || (this.snapshot.busy && !canInterrupt)) return false
    if (this.analytics && action) noteCloudAction(this.snapshot.screen, action)
    const generation = this.generation
    this.accountActionPending = true
    // An account read already in flight can hold state from before this action.
    const revision = ++this.revision
    this.publish({ error: null, accountReadFailed: false })
    try {
      const value = await task()
      if (!this.active || generation !== this.generation) return false
      const fresh = revision === this.revision
      if (fresh) this.receive(value)
      const consistent = fresh || JSON.stringify(this.snapshot.cloud) === JSON.stringify(value)
      return consistent && value.status !== "credential_failed"
    } catch (error) {
      if (this.active && generation === this.generation)
        this.publish({ error: failureMessage(error) })
      return false
    } finally {
      if (this.active && generation === this.generation) {
        this.accountActionPending = false
        this.publish({})
      }
    }
  }
  /** Start browser approval, optionally for an action missing from the active grant. */
  begin = (update?: CloudAccessUpdate) =>
    this.run(
      update ? null : this.snapshot.cloud.authEnabled ? "sign_in" : "learn_more",
      () => this.port.begin(update),
      { canInterrupt: !update && this.canReconnect() },
    )
  retry = () =>
    !this.snapshot.cloud.authEnabled
      ? this.begin()
      : this.run("retry", this.port.begin, { canInterrupt: this.canReconnect() })
  private canReconnect() {
    return ["signed_out", "reauth_required"].includes(this.snapshot.cloud.status)
  }
  /** Record explicit browser cancellation without cancelling saved source requests. */
  cancel = () => this.run("cancel", this.port.cancel)
  /** Cancel while navigating away without adding a second action event. */
  cancelSilently = () => this.run(null, this.port.cancel)
  /** Close the account connection and let desktop code clean up old Team grants. */
  signOut = () =>
    this.run(
      "sign_out",
      () => {
        this.folderMoveScope.authority++
        this.folderMoveScope.account++
        this.invalidateContentConfirmation()
        this.projectReader.suspend()
        this.publish({})
        return this.port.signOut()
      },
      { canInterrupt: true },
    )
  /** Run only after the UI's separate reset confirmation; keep the remote warning. */
  resetLocal = () => this.run(null, this.port.resetLocal)
  /** Clear an old Team connection without changing the account or folder consent. */
  resetWorkspace = async (workspaceId: string) => {
    const binding = this.projectBinding(true)
    const connection = this.snapshot.workspaceConnections?.[workspaceId]
    const reset = this.port.resetWorkspace
    if (
      !this.active ||
      !binding ||
      connection?.accountId !== binding.accountId ||
      !connection.localResetAvailable ||
      !reset ||
      this.snapshot.busy
    )
      return false
    const generation = this.generation
    const authority = this.folderMoveScope.authority
    const current = () =>
      this.active &&
      generation === this.generation &&
      authority === this.folderMoveScope.authority &&
      this.projectBinding(true)?.accountId === binding.accountId &&
      this.projectBinding(true)?.destinationId === binding.destinationId
    this.publish({ busy: true, error: null, accountReadFailed: false })
    try {
      const status = await reset(binding, workspaceId)
      if (!current()) return false
      if (status !== "signed_out") {
        this.publish({ error: "Could not clear the old Team connection. Try again." })
        return false
      }
      if (this.snapshot.workspaceConnections?.[workspaceId] === connection)
        this.receiveWorkspace({
          ...connection,
          localResetAvailable: false,
          remoteRevocationUnconfirmed: true,
        })
      return true
    } catch {
      if (current())
        this.publish({
          error: "Could not clear the old Team connection. Try again.",
        })
      return false
    } finally {
      if (this.active && generation === this.generation) this.publish({ busy: false })
    }
  }
  /** Fence in-flight work when its account, sources, or selected folders change. */
  private invalidateContentConfirmation() {
    this.consentRevision++
  }
  /** Return to account setup without changing consent. Return false to leave
   * setup if a setup error or failed save leaves the view on folders.
   */
  goBackToIdentity = async () => {
    if (this.snapshot.screen !== "folders" || this.snapshot.busy) return true
    const binding = this.projectBinding()
    if (binding) {
      const { draft } = this.snapshot.cloud
      const generation = this.generation
      await this.run("back", () =>
        this.port.save({ ...draft, screen: "identity" }, binding, false),
      )
      if (!this.active || generation !== this.generation || this.snapshot.screen !== "folders")
        return true
      if (this.projectBinding()) return false
    } else if (this.analytics) {
      noteCloudAction("folders", "back")
    }
    const { cloud } = this.snapshot
    if (cloud.setupError) return false
    this.returnedFromFolderDraftFor = cloud.identity?.id
    this.publish({
      screen: cloud.status === "signed_in" ? "identity" : "handoff",
      error: null,
    })
    return true
  }
  /** Open the configured dashboard root without sending device proof. */
  openDashboard = () =>
    this.port.openDashboard?.() ??
    Promise.reject(new Error("The Cloud dashboard is unavailable."))

  private folderContinuationBinding(value: CloudViewSnapshot) {
    return value.screen === "identity" ? projectBinding(value.cloud, false) : null
  }

  /** Report whether onboarding can start the workspace check from the signed-in step. */
  canContinueToFolders = (value: CloudViewSnapshot) =>
    this.folderContinuationBinding(value) !== null

  /** Require a fresh destination list for the same device grant before showing folders. */
  continueToFolders = async () => {
    const { grantId, grantExpiresAt } = this.snapshot.cloud
    const binding = this.folderContinuationBinding(this.snapshot)
    if (!binding) return
    const generation = this.generation
    const grant = grantId && grantExpiresAt != null ? { grantId, grantExpiresAt } : null
    let savedWithAuthority: number | undefined
    await this.run(
      "continue",
      async () => {
        if (!grant) throw new Error("Could not verify the current Cloud connection.")
        this.projectReader.suspend()
        // The native check can rotate the grant before reading destinations.
        const read = (this.workspaceRead = new AbortController())
        const workspaces = await this.projectReader
          .request(() => this.port.workspaces?.(binding) ?? Promise.resolve(null), read.signal)
          .finally(() => {
            if (this.workspaceRead === read) this.workspaceRead = undefined
          })
        const { cloud: current, screen } = this.snapshot
        if (
          !this.active ||
          this.generation !== generation ||
          screen !== "identity" ||
          !matchesFolderGrant(current, binding, grant) ||
          !workspaces?.some(
            ({ id, kind }) => id === binding.destinationId && kind === "personal",
          )
        )
          throw new Error("Could not verify Cloud workspaces.")
        if (this.projectPages && this.projectReader.canUseChoices)
          this.publishProjectGroups(this.projectPages, workspaces)
        const authority = this.folderMoveScope.authority
        const saved = await this.port.save(
          { ...current.draft, screen: "folders" },
          binding,
          false,
          grant,
        )
        if (saved.draft.screen !== "folders" || !matchesFolderGrant(saved, binding, grant))
          throw new Error("Could not confirm the saved folder step.")
        savedWithAuthority = authority
        return saved
      },
      {
        failureMessage: (error) =>
          this.snapshot.cloud.status === "reauth_required"
            ? null
            : (cloudReadScopeMessage(error) ??
              "Could not continue to Cloud folders. Try again."),
      },
    )
    // The workspace check can publish an account event before the save returns.
    // Use the confirmed save for local navigation and keep the latest desktop snapshot.
    if (
      grant &&
      this.active &&
      this.generation === generation &&
      savedWithAuthority === this.folderMoveScope.authority &&
      this.returnedFromFolderDraftFor === binding.accountId &&
      this.snapshot.screen === "identity" &&
      matchesFolderGrant(this.snapshot.cloud, binding, grant) &&
      this.snapshot.cloud.draft.screen === "folders"
    ) {
      this.returnedFromFolderDraftFor = undefined
      this.publish({ screen: "folders" })
    }
    const view = this.getSnapshot()
    if (view.screen === "folders" && !view.projects?.loaded) await this.loadProjects()
  }
  /** Confirm the rendered folder choices only after an explicit Start click. */
  startSync = async (
    context: CloudViewSnapshot = this.snapshot,
    keepReviewing?: () => boolean,
  ) => {
    if (!this.isCurrentConfirmation(context)) return
    return this.startProjectSync(false, false, undefined, keepReviewing)
  }
  private isCurrentConfirmation(context: CloudViewSnapshot) {
    return (
      this.active &&
      context.contextRevision === this.consentRevision &&
      confirmationContextKey(context) === confirmationContextKey(this.snapshot)
    )
  }

  /** Finish setup with saved rules without relying on a discovery revision. */
  continueWithSavedFolders = (context: CloudViewSnapshot) =>
    this.snapshot.screen === "folders" &&
    !this.snapshot.busy &&
    this.snapshot.cloud.captureEnabled &&
    this.folderWriteScope(context, false)?.current() &&
    this.folderRouteWriter.continueWithSavedFolders()

  settingsFolderDestinations(id: string, context = this.snapshot): string[] {
    const group = this.projectPages?.groups.find((item) => item.id === id)
    const policies = Object.entries(context.teamStatuses ?? {})
    const personal = context.cloud.destination?.id
    if (personal && context.ongoing) policies.unshift([personal, context.ongoing])
    return policies.flatMap(([destination, policy]) =>
      hasSavedProjectPermission(group, policy, true) ? [destination] : [],
    )
  }
  /** Check that a folder draft still applies to the saved source routes it displayed. */
  folderEditRoutesMatch = (context: CloudViewSnapshot, id: string) => {
    const group = this.projectPages?.groups.find((group) => group.id === id)
    return (
      !!group &&
      sameSavedProjectRoutes(
        savedProjectRoutes(group, this.snapshot),
        savedProjectRoutes(group, context),
      )
    )
  }

  private readonly queueFolderWrite = createFolderWriteQueue(
    () => this.snapshot.busy || this.syncInFlight,
    this.subscribeSnapshot,
  )

  /** Capture the account, grant, and source authority shared by queued folder writes. */
  private folderWriteScope(context: CloudViewSnapshot, allowSetupError: boolean) {
    const binding = projectBinding(context.cloud, allowSetupError)
    if (!binding) return null
    const generation = this.generation
    const authority = this.folderMoveScope.authority
    const current = () => {
      const anchor = this.projectBinding(allowSetupError)
      const { cloud } = this.snapshot
      return (
        this.active &&
        this.generation === generation &&
        this.folderMoveScope.authority === authority &&
        anchor?.accountId === binding.accountId &&
        anchor.destinationId === binding.destinationId &&
        cloud.grantId === context.cloud.grantId &&
        cloud.grantExpiresAt === context.cloud.grantExpiresAt
      )
    }
    return { binding, current }
  }

  /** Queue an exact stop. Return false for the row to report without changing shared errors. */
  stopSavedProject = createExactSavedProjectStop({
    getSnapshot: this.getSnapshot,
    scopeFor: (context) => this.folderWriteScope(context, true),
    queue: this.queueFolderWrite,
    reportFailure: (uploadActionError) => this.publish({ uploadActionError }),
    remove: (context, id, team, path) =>
      this.setSavedProject(context, id, false, team, false, {
        exactStopPath: path,
        reportSharedError: false,
      }),
  })

  /** Queue a confirmed row change. The caller reports a failed result on that row. */
  changeSettingsFolder = createFolderDestinationChange({
    getSnapshot: this.getSnapshot,
    getGroup: (id) => this.projectPages?.groups.find((group) => group.id === id),
    scopeFor: (context, allowSetupError) => this.folderWriteScope(context, allowSetupError),
    queue: this.queueFolderWrite,
    move: async (context, id, from, to) => {
      let outcome: "saved" | "removed" | "failed" = "saved"
      await this.moveSavedProject(context, id, from, to, {
        onError: () => {
          if (outcome !== "removed") outcome = "failed"
        },
        onVerifiedRemoval: () => {
          outcome = "removed"
        },
      })
      return outcome
    },
    add: async (id, destination) => {
      this.selectProject(id, true, destination, true)
      return (
        this.projectChoices[id] === true &&
        this.projectTargets[id] === destination &&
        (await this.startProjectSync(true, true, id)) === true
      )
    },
    remove: (context, id, team) =>
      this.setSavedProject(context, id, false, team, false, { reportSharedError: false }),
  })

  /** Save new choices and renew a stale saved selection only for the same Team. */
  startPendingProjects = async (
    context: CloudViewSnapshot,
    pendingOnly = true,
    confirmTeam?: string,
    reviewSavedSource?: string,
  ) => {
    if (!this.isCurrentConfirmation(context)) return
    if (confirmTeam) return this.confirmTeamFolders(context, confirmTeam)
    if (reviewSavedSource)
      return this.setSavedProject(context, reviewSavedSource, true, undefined, true)
    return this.startProjectSync(pendingOnly, true)
  }

  private projectPolicy(destinationId: string) {
    return destinationId === this.snapshot.cloud.destination?.id
      ? this.snapshot.ongoing
      : this.snapshot.teamStatuses?.[destinationId]
  }

  /** Clear only choices submitted by this operation. Keep later edits staged. */
  private clearCommittedChoices(
    ids: string[],
    draft: CloudProjectChoices,
    submittedTargets: Readonly<Record<string, string>>,
  ) {
    const projects = this.snapshot.projects
    if (!projects) return
    const choicesDraft = { ...this.projectChoices }
    const targets = { ...this.projectTargets }
    let changed = false
    for (const id of ids) {
      if (
        !(id in choicesDraft) ||
        choicesDraft[id] !== draft[id] ||
        targets[id] !== submittedTargets[id]
      )
        continue
      delete choicesDraft[id]
      delete targets[id]
      this.discoveryChoices.delete(id)
      changed = true
    }
    if (!changed) return
    this.projectChoices = choicesDraft
    this.projectTargets = targets
    this.invalidateContentConfirmation()
    const choices = cloudProjectChoices(
      projects.groups,
      this.confirmedProjectChoices,
      choicesDraft,
      this.defaultProjectSelection(projects.workspaces),
    )
    this.publish({
      projects: {
        ...projects,
        choices,
        targets,
        selectionKey: this.projectSelectionKey(projects.groups, choices),
      },
    })
  }

  /** Commit the exact current group members through desktop ongoing consent. The
   * completion screen stays available while desktop acceptance is still unknown.
   */
  private async startProjectSync(
    pendingOnly = false,
    settings = false,
    onlyId?: string,
    keepReviewing?: () => boolean,
  ) {
    const port = this.port.ongoing
    const binding = this.projectBinding()
    const projects = this.snapshot.projects
    const draft = this.projectChoices
    const targets = this.projectTargets
    const { choicesForStart, explicitOnly } = projectSyncChoices(
      this.snapshot,
      targets,
      pendingOnly,
      (id) => this.hasSavedProject(id, settings),
      !settings && (this.requireOnboardingDestination || this.waitingForFolderInventory),
    )
    if (onlyId)
      for (const id of Object.keys(choicesForStart))
        if (id !== onlyId) choicesForStart[id] = false
    const selected = this.selectedProjects(choicesForStart)
    if (
      !port ||
      !binding ||
      this.snapshot.busy ||
      this.syncInFlight ||
      cloudUploadStatusUnknown(this.snapshot.ongoing) ||
      !this.snapshot.cloud.captureEnabled ||
      !projects ||
      (!settings && (projects.preview || this.onboardingSelectionNeedsReview)) ||
      !this.projectReader.canUseChoices ||
      !selected.length
    )
      return
    const groups = projects.groups.filter(
      (group) => group.captureSupported && choicesForStart[group.id],
    )
    const destinations = [
      ...new Set(groups.map(({ id }) => targets[id] ?? binding.destinationId)),
    ]
    if (!settings) {
      const singleWorkspaceChoices =
        destinations.length === 1 && !explicitOnly
          ? Object.fromEntries(
              Object.entries(choicesForStart).filter(
                ([id]) => (targets[id] ?? binding.destinationId) === destinations[0],
              ),
            )
          : undefined
      return this.folderRouteWriter.startOnboardingRoutes(
        port,
        binding,
        groups,
        destinations,
        singleWorkspaceChoices,
        keepReviewing,
      )
    }
    if (destinations.length > 1) {
      if (!onlyId)
        this.publish({
          uploadActionError:
            "Enable folders for one workspace at a time. No folder choices were saved.",
        })
      return
    }
    const destinationId = destinations[0]
    if (!destinationId) return
    const isTeam = destinationId !== binding.destinationId
    if (isTeam && teamFoldersToConfirm(this.snapshot, destinationId)) return
    if (
      isTeam &&
      !projects.workspaces?.some(({ id, kind }) => id === destinationId && kind === "team")
    ) {
      if (!onlyId)
        this.publish({
          uploadActionError: "A selected team is unavailable. Check the folder choices.",
        })
      return
    }
    const target = { ...binding, destinationId }
    const generation = this.generation
    const authority = this.folderMoveScope.authority
    const consentRevision = this.consentRevision
    const stillBound = () =>
      this.active &&
      generation === this.generation &&
      authority === this.folderMoveScope.authority &&
      this.projectBinding()?.accountId === binding.accountId &&
      this.projectBinding()?.destinationId === binding.destinationId
    const current = () => stillBound() && consentRevision === this.consentRevision
    this.syncInFlight = true
    const starting: SyncResult = { status: "starting" }
    try {
      if (!current() || groups.some((group) => this.hasSavedProject(group.id, settings))) return
      if (this.analytics) noteCloudAction(this.snapshot.screen, "start_sync")
      if (!pendingOnly) this.projectSyncState = "started"
      this.publish({
        ...(!pendingOnly ? { screen: "complete" as const } : {}),
        busy: pendingOnly,
        ...(!onlyId && { sync: starting, uploadActionError: null }),
      })
      this.projectReader.finishRead()
      if (!current() || !this.projectReader.canUseChoices) return
      const policy = this.projectPolicy(destinationId)
      let confirmed: boolean
      if (policy?.consentVersion === "desktop-project-sync-v1") {
        confirmed =
          (await this.folderRouteWriter.addPendingProjects(
            port,
            target,
            groups,
            stillBound,
            settings,
            draft,
            targets,
          )) === true
      } else {
        const expected = expectedFolderRoute(this.projectPages?.groups ?? [], selected, groups)
        const choices = explicitOnly
          ? Object.fromEntries(groups.map(({ id }) => [id, true]))
          : Object.fromEntries(
              Object.entries(choicesForStart).filter(
                ([id]) => (targets[id] ?? binding.destinationId) === destinationId,
              ),
            )
        const status = await port.enable(
          projectSyncConsent(target, this.projectPages?.sources ?? [], selected, {
            ...(destinationId === binding.destinationId ? this.confirmedProjectChoices : {}),
            ...choices,
          }),
        )
        if (!stillBound()) return
        const observed = this.projectPolicy(destinationId)
        if (sameCloudPolicyVersion(observed, policy)) this.receiveOngoing(status)
        if (isTeam) this.publish({ lastTeamSync: this.projectPolicy(destinationId) ?? null })
        confirmed = confirmsSavedWrite(
          this.projectPolicy(destinationId),
          status,
          target,
          expected,
        )
        if (confirmed) this.clearCommittedChoices(Object.keys(choices), draft, targets)
      }
      if (!stillBound()) return false
      if (!confirmed) {
        if (!onlyId)
          this.publish({
            sync: { status: "ambiguous" },
            uploadActionError: folderSaveError(undefined),
          })
        return false
      }
      if (this.snapshot.sync === starting) this.publish({ sync: { status: "idle" } })
      return true
    } catch (error) {
      const message = error instanceof Error ? error.message : error
      if (!onlyId && stillBound() && (pendingOnly || current()))
        this.publish({
          sync: { status: "ambiguous" },
          uploadActionError: folderSaveError(message),
        })
    } finally {
      this.syncInFlight = false
      if (this.active && generation === this.generation)
        this.publish({
          ...(pendingOnly ? { busy: false } : {}),
          ...(this.snapshot.sync === starting ? { sync: { status: "unavailable" } } : {}),
        })
    }
  }

  private readonly folderRouteWriter = createFolderRouteWriter({
    getSnapshot: this.getSnapshot,
    getPages: () => this.projectPages,
    getDraft: () => ({ choices: this.projectChoices, targets: this.projectTargets }),
    generation: () => (this.active ? this.generation : undefined),
    authority: () => this.folderMoveScope.authority,
    hasSavedProject: (id, exact) => this.hasSavedProject(id, exact),
    confirmationKey: (group) => this.projectConfirmationKey(group),
    supportedSelections: (group) => this.supportedProjectSelections(group),
    canUseChoices: () => this.projectReader.canUseChoices,
    finishRead: () => this.projectReader.finishRead(),
    readBack: () => this.loadProjects(false, false),
    policy: (id) => this.projectPolicy(id),
    receive: (status) => this.receiveOngoing(status),
    publish: (patch) => this.publish(patch),
    recordStart: () => {
      if (this.analytics) noteCloudAction(this.snapshot.screen, "start_sync")
    },
    setInFlight: (pending) => (this.syncInFlight = pending),
    setSyncState: (state) => (this.projectSyncState = state),
    clearCommittedChoices: (ids, draft, targets) =>
      this.clearCommittedChoices(ids, draft, targets),
  })
}

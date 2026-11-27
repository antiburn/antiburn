/** Isolated preview data and timers. This module never uses desktop credentials or source I/O. */
import avatar from "../assets/cloud-dev-avatar.jpg"
import {
  CLOUD_BUSY_MESSAGE,
  emptyCloudSnapshot,
  type CloudPort,
  type CloudSnapshot,
  type CloudStatus,
  type CloudWorkspace,
  type SyncResult,
  type CloudOngoingStatus,
  type DesktopCloudProjectGroup,
} from "../lib/cloud"
import type {
  CloudInvitationPort,
  InvitationReply,
  InvitationState,
} from "./cloudInvitationPort"

/** Closed desktop-menu scenarios; unknown values must not select a preview. */
export const cloudDevScenarios = [
  "walkthrough",
  "marketing",
  "auth",
  "waiting",
  "cancelled",
  "expired",
  "browser_failed",
  "offline",
  "rejected",
  "invalid_response",
  "credential_failed",
  "identity",
  "invitation-check",
  "invitation-check-waiting",
  "invitation-verify",
  "invitation-waiting",
  "invitation-join",
  "invitation-joined",
  "folders-personal",
  "folders",
  "folders-checking",
  "folders-retry-personal",
  "folders-retry-team",
  "folders-retry-empty",
  "empty",
  "unavailable",
  "complete-ready",
  "complete-pending",
  "complete-unavailable",
  "complete-failed",
] as const
/** One synthetic scenario, not a service response or desktop account state. */
export type CloudDevScenario = (typeof cloudDevScenarios)[number]
/** Validate desktop preview selection before reading it as a scenario. */
export function isCloudDevScenario(value: unknown): value is CloudDevScenario {
  return typeof value === "string" && cloudDevScenarios.some((scenario) => scenario === value)
}
/** Create a separate in-memory preview. The last observer stops its timers. */
export function createCloudDevPort(
  scenario: CloudDevScenario,
): CloudPort & { invitations: CloudInvitationPort } {
  const invitationPreview = scenario.startsWith("invitation-")
  const completion = scenario.startsWith("complete-")
  const teamFolders = scenario === "folders" || scenario === "folders-retry-team"
  const folderPreview = scenario.startsWith("folders")
  const signedIn =
    completion ||
    folderPreview ||
    invitationPreview ||
    ["identity", "empty", "unavailable"].includes(scenario)
  const identity = { id: "cloud-dev-account", login: "example", avatar }
  const personal: CloudWorkspace = {
    id: "cloud-dev-personal",
    name: "Example personal workspace",
    kind: "personal",
  }
  const team: CloudWorkspace = {
    id: "cloud-dev-team",
    name: invitationPreview ? "Acme Engineering" : "Studio",
    kind: "team",
    githubOrganization: "example-studio",
  }
  const invitation = {
    id: "cloud-dev-invite",
    workspace_name: team.name,
    workspace_slug: "acme",
  }
  const previewAttempt = (state: InvitationState, join = true): InvitationReply => ({
    kind: "attempt",
    id: "cloud-dev-invitation-attempt",
    join,
    invitation_id: join ? invitation.id : null,
    state,
    workspace_id: state === "joined" ? team.id : null,
    workspace_name: join ? invitation.workspace_name : null,
    workspace_slug: join ? invitation.workspace_slug : null,
  })
  const discoveryWaitingFixture = scenario === "invitation-check-waiting"
  const waitingFixture = scenario === "invitation-waiting" || discoveryWaitingFixture
  let checkRequired = scenario === "invitation-check" || discoveryWaitingFixture
  let invitationAttempt = waitingFixture
    ? previewAttempt("waiting", !discoveryWaitingFixture)
    : scenario === "invitation-join"
      ? previewAttempt("ready")
      : scenario === "invitation-joined"
        ? previewAttempt("joined")
        : null
  const invitations: CloudInvitationPort = async (accountId, request) => {
    if (accountId !== identity.id) throw new Error("Unknown preview account")
    if (!invitationPreview)
      return { kind: "list", listing: { state: "checked", invitations: [] } }
    const pending: InvitationReply = {
      kind: "list",
      listing: { state: "checked", invitations: [invitation] },
    }
    if (request.action === "list") {
      return (
        invitationAttempt ??
        (checkRequired ? { kind: "list", listing: { state: "check_required" } } : pending)
      )
    }
    if (
      request.action === "start" &&
      request.invitation_id === null &&
      checkRequired &&
      !invitationAttempt
    )
      return (invitationAttempt = previewAttempt("waiting", false))
    if (
      request.action === "start" &&
      request.invitation_id === invitation.id &&
      !invitationAttempt
    )
      return (invitationAttempt = previewAttempt("waiting"))
    if (
      invitationAttempt?.kind !== "attempt" ||
      !("id" in request) ||
      request.id !== invitationAttempt.id
    )
      throw new Error("Unknown preview invitation")
    if (request.action === "status") {
      if (invitationAttempt.state === "waiting" && !waitingFixture)
        invitationAttempt = invitationAttempt.join
          ? previewAttempt("ready")
          : previewAttempt("checked", false)
      return invitationAttempt
    }
    if (request.action === "finish" && invitationAttempt.state === "ready")
      return (invitationAttempt = previewAttempt("joined"))
    if (request.action === "cancel" && ["waiting", "ready"].includes(invitationAttempt.state))
      return (invitationAttempt = previewAttempt("canceled", invitationAttempt.join))
    if (request.action === "dismiss") {
      if (invitationAttempt.state === "checked") checkRequired = false
      else if (invitationAttempt.state !== "canceled")
        throw new Error("Unavailable preview invitation action")
      invitationAttempt = null
      return checkRequired ? { kind: "list", listing: { state: "check_required" } } : pending
    }
    throw new Error("Unavailable preview invitation action")
  }
  const result = (status: string): SyncResult => {
    if (["accepted", "syncing", "complete", "partial"].includes(status))
      return {
        status: status as "accepted" | "syncing" | "complete" | "partial",
        operationId: "cloud-dev-operation",
        completed: status === "complete" ? 2 : status === "accepted" ? 0 : 1,
        total: 2,
      }
    return { status: status as "failed" | "ambiguous" | "cancelled" }
  }
  let value: CloudSnapshot = {
    ...emptyCloudSnapshot,
    authEnabled: scenario !== "marketing",
    syncEnabled: completion,
    invitationEnabled: invitationPreview,
    captureEnabled: !["unavailable", "marketing"].includes(scenario),
    status: signedIn
      ? "signed_in"
      : ["walkthrough", "auth", "marketing"].includes(scenario)
        ? "idle"
        : (scenario as CloudStatus),
    identity: signedIn ? identity : null,
    destination: personal,
    draft: {
      screen: completion
        ? "complete"
        : signedIn
          ? scenario === "identity" || invitationPreview
            ? "identity"
            : "folders"
          : "handoff",
      folders: [],
    },
  }
  const listeners = new Set<(snapshot: CloudSnapshot) => void>()
  const syncListeners = new Set<(status: CloudOngoingStatus) => void>()
  const groups: DesktopCloudProjectGroup[] =
    scenario === "empty"
      ? []
      : [
          ["Studio", 128],
          ["Website", 64],
        ].map(([name, count]) => {
          const path = `/Example/${name}`
          const isTeamRepo = teamFolders && name === "Studio"
          const worktrees = isTeamRepo
            ? ["/Example/Worktrees/studio-menu", "/Example/Worktrees/studio-docs"]
            : []
          const folderPaths = [path, ...worktrees]
          return {
            id: `cloud-dev-${name}`,
            environment: "native",
            path,
            label: String(name),
            folderPaths,
            worktreeCount: worktrees.length,
            ...(isTeamRepo && { isRepository: true, githubOrganization: "example-studio" }),
            agents: ["claude"],
            sessionCount: Number(count),
            captureSessionCount: Number(count),
            captureSupported: true,
            groupingComplete: true,
            projects: folderPaths.map((projectPath) => ({
              sourceKind: "claude_jsonl",
              sourcePath: `/Example/Sources/${name}`,
              projectPath,
            })),
          }
        })
  let folderPageRequests = 0
  let devicePreference: boolean | undefined
  let ongoing: CloudOngoingStatus = {
    storageKnown: completion,
    status: completion ? "ready" : "consent_required",
    accountId: identity.id,
    destinationId: "cloud-dev-personal",
    consentVersion: completion ? "desktop-project-sync-v1" : null,
    policyRevision: "preview-policy",
    deviceUploadEnabled: completion,
    paused: false,
    selectedSources: completion
      ? groups.flatMap((group) =>
          group.projects.map((project) => ({
            sourceKind: project.sourceKind,
            path: project.sourcePath,
          })),
        )
      : [],
    projects: completion ? groups.flatMap((group) => group.projects) : [],
    projectChoices: completion
      ? Object.fromEntries(groups.map((group) => [group.id, true]))
      : {},
    queuedCount: 0,
    interruptedCount: 0,
    fencedCount: 0,
    acceptedCount: 0,
    suppressedCount: 0,
    progress: {
      negotiated: false,
      totalCompressedBytes: 0,
      requiredTransferBytes: 0,
      reusedBytes: 0,
      confirmedUploadBytes: 0,
    },
  }
  let teamStatus: CloudOngoingStatus | undefined
  const timers = new Set<ReturnType<typeof setTimeout>>()
  const clear = () => {
    timers.forEach(clearTimeout)
    timers.clear()
  }
  const publish = () => listeners.forEach((listener) => listener(value))
  const publishSync = (status = ongoing) =>
    syncListeners.forEach((listener) => listener(status))
  const saveStatus = (status: CloudOngoingStatus) => {
    if (status.destinationId === team.id) teamStatus = status
    else ongoing = status
    publishSync(status)
  }
  const later = (action: () => void, delay: number) => {
    const timer = setTimeout(() => {
      timers.delete(timer)
      action()
    }, delay)
    timers.add(timer)
  }
  const progress = (requestId: string) => {
    for (const [delay, status] of [
      [1500, "syncing"],
      [3500, "complete"],
    ] as const) {
      if (scenario === "walkthrough" && status === "complete") continue
      later(() => {
        value = { ...value, pendingSync: { requestId, result: result(status) } }
        publish()
      }, delay)
    }
  }
  const statusFor = (destinationId: string) =>
    destinationId === team.id ? teamStatus : ongoing
  const ongoingProgress = (destinationId = personal.id) => {
    later(() => {
      const status = statusFor(destinationId)
      if (status) saveStatus({ ...status, status: "syncing", queuedCount: 2 })
    }, 1500)
    if (scenario !== "walkthrough")
      later(() => {
        const status = statusFor(destinationId)
        if (status) saveStatus({ ...status, status: "ready", queuedCount: 0, acceptedCount: 2 })
      }, 3500)
  }
  return {
    invitations,
    ...((teamFolders || scenario === "folders-personal") && {
      workspaces: async () => (teamFolders ? [personal, team] : [personal]),
    }),
    ...(invitationPreview && {
      workspaces: async () =>
        invitationAttempt?.kind === "attempt" && invitationAttempt.state === "joined"
          ? [personal, team]
          : [personal],
    }),
    ongoing: {
      groups: async (_binding, after) => {
        const attempt = ++folderPageRequests
        if (
          (scenario === "folders-checking" && attempt === 1) ||
          (scenario === "folders-retry-empty" && attempt === 2) ||
          (scenario.startsWith("folders-retry-") && attempt === 3)
        )
          await new Promise<void>((resolve) => later(resolve, 12_000))
        if (scenario === "folders-retry-team" && attempt === 2) throw CLOUD_BUSY_MESSAGE
        if (
          (scenario === "folders-retry-personal" && attempt === 2) ||
          (scenario === "folders-retry-empty" && attempt === 1)
        )
          throw new Error("Example folder check failed")

        return {
          groups,
          sourceRoots: groups.flatMap((group) =>
            group.projects.map((project) => ({
              sourceKind: project.sourceKind,
              path: project.sourcePath,
            })),
          ),
          nextCursor:
            !after &&
            (scenario === "folders" || (attempt === 1 && scenario.startsWith("folders-retry-")))
              ? { revision: 1 }
              : null,
          replaceGroups: scenario.startsWith("folders-retry-"),
          partial: false,
        }
      },
      status: async () => (teamStatus ? { ...ongoing, teamStatuses: [teamStatus] } : ongoing),
      watch: async (listener) => {
        syncListeners.add(listener)
        return () => {
          syncListeners.delete(listener)
          if (!listeners.size && !syncListeners.size) clear()
        }
      },
      enable: async (consent) => {
        clear()
        if (scenario === "folders" && consent.destinationId === team.id)
          await new Promise<void>((resolve) => later(resolve, 2_500))
        const enabled = devicePreference ?? true
        const status: CloudOngoingStatus = {
          ...ongoing,
          destinationId: consent.destinationId,
          ...(consent.destinationId === team.id && { workspaceName: team.name }),
          storageKnown: true,
          status: enabled ? "ready" : "paused",
          deviceUploadEnabled: enabled,
          consentVersion: consent.version,
          selectedSources: consent.selectedSources,
          projects: consent.projects,
          projectChoices: consent.projectChoices,
          paused: !enabled,
        }
        if (consent.destinationId === personal.id) value = { ...value, syncEnabled: enabled }
        saveStatus(status)
        if (enabled) ongoingProgress(consent.destinationId)
        return status
      },
      setProject: async ({ destinationId, groupId, selected, projects }) => {
        const current = statusFor(destinationId)
        if (!current?.consentVersion) throw new Error("No simulated sync policy.")
        const paths = new Set(groups.find((group) => group.id === groupId)?.folderPaths)
        const next = current.projects.filter((project) => !paths.has(project.projectPath))
        const status = {
          ...current,
          projects: selected ? [...next, ...projects] : next,
          projectChoices: { ...current.projectChoices, [groupId]: selected },
        }
        saveStatus(status)
        return status
      },
      setEnabled: async (enabled) => {
        clear()
        devicePreference = enabled
        ongoing = {
          ...ongoing,
          deviceUploadEnabled: enabled,
          status: !ongoing.consentVersion ? "consent_required" : enabled ? "ready" : "paused",
          paused: !!ongoing.consentVersion && !enabled,
        }
        value = { ...value, syncEnabled: enabled && !!ongoing.consentVersion }
        publish()
        publishSync()
        if (value.syncEnabled) ongoingProgress()
        return ongoing
      },
      retry: async () => {
        if (!value.syncEnabled) throw new Error("Enable uploads before retrying.")
        ongoing = { ...ongoing, status: "ready", paused: false }
        value = { ...value, syncEnabled: true }
        publish()
        publishSync()
        ongoingProgress()
        return ongoing
      },
    },
    read: async () => value,
    watch: async (listener) => {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
        if (!listeners.size) clear()
      }
    },
    begin: async () => {
      clear()
      if (scenario === "marketing") return value
      value = { ...value, status: "waiting", identity: null, pendingSync: null }
      later(() => {
        value = {
          ...value,
          status: "signed_in",
          identity,
          draft: { ...value.draft, screen: "identity" },
        }
        publish()
      }, 1800)
      return value
    },
    cancel: async () => {
      clear()
      value = { ...value, status: "cancelled" }
      return value
    },
    save: async (draft) => {
      value = { ...value, draft, pendingSync: null }
      return value
    },
    signOut: async () => {
      clear()
      value = { ...value, status: "signed_out", identity: null, pendingSync: null }
      return value
    },
    resetLocal: async () => {
      clear()
      value = {
        ...value,
        status: "signed_out",
        identity: null,
        pendingSync: null,
        revocationPending: false,
        localResetAvailable: false,
        remoteRevocationUnconfirmed: true,
      }
      return value
    },
    pick: async () => ["/Example/New folder"],
    localTools: {
      read: async () => {
        const phase =
          scenario === "complete-pending"
            ? "pending"
            : scenario === "complete-unavailable"
              ? "unavailable"
              : scenario === "complete-failed"
                ? "failed"
                : "ready"
        return {
          revision: 0,
          phase,
          cliInstalled: phase === "ready",
          cliTested: phase === "ready",
          skillInstalled: phase === "ready",
          reason: phase === "failed" ? "setup_unavailable" : null,
        }
      },
      watch: async () => () => {},
    },
    prepareSync: async () => {},
    start: async (_folders, requestId) => {
      clear()
      const accepted = result("accepted")
      value = { ...value, pendingSync: { requestId, result: accepted } }
      progress(requestId)
      return accepted
    },
    reconcile: async (requestId) => {
      clear()
      value = { ...value, pendingSync: { requestId, result: result("accepted") } }
      progress(requestId)
      return value.pendingSync!.result
    },
    cancelSync: async (requestId) => {
      clear()
      const cancelled = { status: "cancelled" } as const
      value = { ...value, pendingSync: { requestId, result: cancelled } }
      return cancelled
    },
  }
}

/** Simulated Cloud onboarding. This port never reads credentials or local source files. */
import { open } from "@tauri-apps/plugin-dialog"
import avatar from "../assets/cloud-dev-avatar.jpg"
import {
  emptyCloudSnapshot,
  type CloudPort,
  type CloudSnapshot,
  type CloudStatus,
} from "../lib/cloud"
import type { CloudFolderSyncSnapshot, CloudFolderSyncStatus } from "../lib/cloudFolderSync"
import { mergePickedFolders } from "./folderSyncCatalog"
import { createFolderSyncFixture, personalWorkspaceId } from "./folderSyncFixtures"
import { inspectPreviewFolder } from "./folderSyncPicker"

/** Closed desktop menu scenarios. */
export const cloudDevScenarios = [
  "walkthrough",
  "marketing",
  "sidebar-sign-in",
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
  "folders",
  "empty",
  "unavailable",
  "complete-ready",
  "complete-pending",
  "complete-unavailable",
  "complete-failed",
] as const
export type CloudDevScenario = (typeof cloudDevScenarios)[number]

/** Reject unknown preview names. */
export function isCloudDevScenario(value: unknown): value is CloudDevScenario {
  return typeof value === "string" && cloudDevScenarios.some((scenario) => scenario === value)
}

/** Use isolated synthetic account and folder state for each preview. */
export function createCloudDevPort(
  scenario: CloudDevScenario,
  pickFolder = () => open({ title: "Choose a folder", directory: true, multiple: false }),
): CloudPort {
  const completion = scenario.startsWith("complete-")
  const signedIn =
    completion || ["identity", "folders", "empty", "unavailable"].includes(scenario)
  const identity = { id: "cloud-dev-account", login: "example", avatarUrl: avatar }
  const grant = {
    grantId: "cloud-dev-grant",
    grantExpiresAt: 10_000,
    destination: { id: personalWorkspaceId, name: "Personal", kind: "personal" as const },
  }
  let value: CloudSnapshot = {
    ...emptyCloudSnapshot,
    authEnabled: scenario !== "marketing",
    status:
      scenario === "sidebar-sign-in"
        ? "reauth_required"
        : signedIn
          ? "signed_in"
          : ["walkthrough", "auth", "marketing"].includes(scenario)
            ? "idle"
            : (scenario as CloudStatus),
    ...(signedIn && { identity, ...grant }),
    draft: {
      screen: completion
        ? "complete"
        : scenario === "identity"
          ? "identity"
          : signedIn
            ? "folders"
            : "handoff",
    },
  }
  const fixture = createFolderSyncFixture("empty")
  let folders: CloudFolderSyncSnapshot = {
    sequence: 0,
    revision: "0:preview",
    inputs:
      scenario === "empty"
        ? { ...fixture.inputs, folders: [], suggestionIds: [] }
        : fixture.inputs,
    saved: { ...fixture.seed, reviewedIds: [] },
    needsApprovalIds: [],
    availability: scenario === "unavailable" ? "capture-unavailable" : "ready",
    workspaceCount: fixture.inputs.workspaces.length,
  }
  let status: CloudFolderSyncStatus = {
    sequence: 0,
    savedRevision: 0,
    paused: false,
    hasApprovals: false,
    hasHeldRecovery: false,
    hasHeldUpload: false,
    workerReady: scenario !== "unavailable",
    deviceAccess: true,
    coverageComplete: false,
    coveragePending: false,
    coverageGaps: [],
    syncing: false,
    discovering: false,
    preparing: false,
    waitingForCloud: false,
    awaitingConfirmation: 0,
    retrying: false,
    sessionsUploaded: 0,
    uploading: 0,
    lastCheckedAt: null,
    check: null,
    sessionsLeft: 0,
    measuredBytesLeft: null,
    bytesComplete: false,
    onboardingComplete: completion,
  }
  const accountListeners = new Set<(snapshot: CloudSnapshot) => void>()
  const folderListeners = new Set<() => void>()
  const statusListeners = new Set<() => void>()
  let approval: ReturnType<typeof setTimeout> | undefined
  const updateFolders = (patch: Partial<CloudFolderSyncSnapshot>) => {
    folders = { ...folders, ...patch, sequence: folders.sequence + 1 }
    folderListeners.forEach((listener) => listener())
    return folders
  }
  const updateStatus = (patch: Partial<CloudFolderSyncStatus>) => {
    status = { ...status, ...patch, sequence: status.sequence + 1 }
    statusListeners.forEach((listener) => listener())
  }

  return {
    workspaces: async () =>
      value.identity
        ? folders.inputs.workspaces.map(({ id, kind, label }) => ({ id, kind, name: label }))
        : null,
    folderSync: {
      read: async () => folders,
      watch: async (listener) => {
        folderListeners.add(listener)
        return () => {
          folderListeners.delete(listener)
        }
      },
      refreshWorkspaces: async () => {},
      readStatus: async () => status,
      watchStatus: async (listener) => {
        statusListeners.add(listener)
        return () => {
          statusListeners.delete(listener)
        }
      },
      pick: async () => {
        const path = await pickFolder()
        if (typeof path !== "string") return null
        const picked = await inspectPreviewFolder(folders.inputs.folders, path)
        if (picked.changes)
          updateFolders({
            inputs: {
              ...folders.inputs,
              folders: mergePickedFolders(folders.inputs.folders, picked.changes),
            },
          })
        return { folderId: picked.folderId, snapshot: folders }
      },
      requestAccess: async (_binding, folderId) =>
        updateFolders({
          inputs: {
            ...folders.inputs,
            folders: folders.inputs.folders.map((entry) =>
              entry.id === folderId ? { ...entry, access: "ready" } : entry,
            ),
          },
        }),
      save: async (_binding, confirmation) => {
        if (confirmation.expectedRevision !== folders.revision) return { outcome: "conflict" }
        if (folders.availability !== "ready")
          return { outcome: "blocked", reason: folders.availability }
        const { mode, selection } = confirmation
        const savedRevision = status.savedRevision + 1
        const revision = `${savedRevision}:preview`
        if (mode === "onboarding") value = { ...value, draft: { screen: "complete" } }
        updateFolders({
          revision,
          saved: selection,
        })
        updateStatus({
          savedRevision,
          hasApprovals: selection.roots.length > 0,
          sessionsUploaded: 0,
          onboardingComplete: value.draft.screen === "complete",
        })
        return { outcome: "saved", revision, saved: selection }
      },
      setPaused: async (_binding, _revision, paused) => updateStatus({ paused }),
      syncNow: async () => {
        if (status.syncing || status.paused) return null
        const id = (status.check?.id ?? 0) + 1
        const now = Math.floor(Date.now() / 1000)
        updateStatus({
          check: {
            id,
            phase: "finished",
            acceptedAt: now,
            startedAt: now,
            finishedAt: now,
            result: { coveragePending: false, coverageGaps: [], sessionsLeft: 0 },
          },
          lastCheckedAt: now,
          coverageComplete: true,
        })
        return id
      },
    },
    read: async () => value,
    watch: async (listener) => {
      accountListeners.add(listener)
      return () => {
        accountListeners.delete(listener)
        if (!accountListeners.size) clearTimeout(approval)
      }
    },
    begin: async () => {
      clearTimeout(approval)
      if (scenario === "marketing") return value
      value = { ...value, status: "waiting", identity: null }
      approval = setTimeout(() => {
        value = {
          ...value,
          status: "signed_in",
          identity,
          ...grant,
          draft: { screen: "identity" },
        }
        accountListeners.forEach((listener) => listener(value))
      }, 1800)
      return value
    },
    cancel: async () => {
      clearTimeout(approval)
      value = { ...value, status: "cancelled" }
      return value
    },
    save: async (draft) => {
      value = { ...value, draft }
      return value
    },
    signOut: async () => {
      clearTimeout(approval)
      value = { ...emptyCloudSnapshot, authEnabled: value.authEnabled, status: "signed_out" }
      return value
    },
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
          terminal:
            phase === "ready" ? { command: "antiburn-dev", availability: "ready" } : null,
          reason: phase === "failed" ? "cli_unavailable" : null,
        }
      },
      watch: async () => () => {},
    },
  }
}

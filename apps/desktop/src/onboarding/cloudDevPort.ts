/** Simulated Cloud onboarding. This port never reads credentials or local source files. */
import avatar from "../assets/cloud-dev-avatar.jpg"
import {
  emptyCloudSnapshot,
  type CloudPort,
  type CloudSnapshot,
  type CloudStatus,
} from "../lib/cloud"
import type { CloudFolderSyncSnapshot } from "../lib/cloudFolderSync"
import { createFolderSyncFixture, personalWorkspaceId } from "./folderSyncFixtures"
import { inspectPreviewFolder } from "./folderSyncPicker"

/** Closed desktop menu scenarios. */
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
export function createCloudDevPort(scenario: CloudDevScenario): CloudPort {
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
    status: signedIn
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
    revision: "preview-0",
    inputs:
      scenario === "empty"
        ? { ...fixture.inputs, folders: [], suggestionIds: [] }
        : fixture.inputs,
    saved: { ...fixture.seed, reviewedIds: [] },
    needsApprovalIds: [],
    availability: scenario === "unavailable" ? "capture-unavailable" : "ready",
    deviceUploadEnabled: true,
    hasApprovals: false,
    status: { state: "idle" },
  }
  const accountListeners = new Set<(snapshot: CloudSnapshot) => void>()
  const folderListeners = new Set<() => void>()
  let approval: ReturnType<typeof setTimeout> | undefined
  const updateFolders = (patch: Partial<CloudFolderSyncSnapshot>) => {
    folders = { ...folders, ...patch, sequence: folders.sequence + 1 }
    folderListeners.forEach((listener) => listener())
    return folders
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
      inspect: async (_binding, path) => {
        const picked = await inspectPreviewFolder(folders.inputs.folders, path)
        if (picked.folders)
          updateFolders({ inputs: { ...folders.inputs, folders: picked.folders } })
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
        const revision = `preview-${folders.sequence + 1}`
        if (mode === "onboarding") value = { ...value, draft: { screen: "complete" } }
        updateFolders({
          revision,
          saved: selection,
          hasApprovals: selection.roots.length > 0,
          status: { state: "discovering", uploadsLeft: 0 },
        })
        return { outcome: "saved", revision, saved: selection }
      },
      setPaused: async (_binding, paused) =>
        updateFolders({
          deviceUploadEnabled: !paused,
          status: { state: paused ? "paused" : "idle" },
        }),
      syncNow: async () => updateFolders({ status: { state: "discovering", uploadsLeft: 0 } }),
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

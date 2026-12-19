/** Cloud IPC exposes account state and approved folder controls without credentials or source bytes. */
import { invoke } from "@tauri-apps/api/core"
import { appInfo, hasShell } from "./ipc"
import { listen } from "./tauriEvents"
import type { LocalToolsStatus } from "./ipcPayloads"
import { desktopLocalTools } from "./localToolsIpc"
import type { CloudFolderSyncPort } from "./cloudFolderSync"

import type { LocalSessionIdentity } from "./types/session"

type SessionCloudWorkspace = { kind: "personal" } | { kind: "team"; name: string | null }

/** Upload activity and acceptance are independent for a session with multiple versions. */
export interface SessionCloudSyncStatus {
  /** Workspace access could not be verified for this read. */
  workspaceCheckPending?: boolean
  /** A Team copy can affect membership and needs periodic access checks. */
  workspaceCheckRequired?: boolean
  copy: "local" | "synced" | "unknown"
  uploading: boolean
  /** Active upload destination, with a verified name when available for a Team. */
  uploadWorkspace?: SessionCloudWorkspace
  /** Workspace kinds and Team names for accessible accepted copies. */
  syncedWorkspaces?: SessionCloudWorkspace[]
}

/** Read session upload status in request order, or null when there is no account. */
export function readSessionCloudSync(
  sessions: (LocalSessionIdentity & { sourceRevision?: string })[],
) {
  return folderSyncCommand<SessionCloudSyncStatus[] | null>("cloud_session_sync", {
    sessions,
  })
}

/** Observe status invalidations without receiving Cloud source identities. */
export async function watchSessionCloudSync(invalidate: (workspaceChanged?: boolean) => void) {
  if (!(await cloudBuildEnabled())) return
  const subscriptions = await Promise.allSettled([
    listen("cloud:session-sync-changed", () => invalidate()),
    listen("cloud:session-sync-workspaces-changed", () => invalidate(true)),
  ])
  const cleanup = () => {
    for (const sub of subscriptions) if (sub.status === "fulfilled") sub.value()
  }
  if (subscriptions.some((sub) => sub.status === "rejected")) {
    cleanup()
    throw new Error("Could not watch session sync status.")
  }
  return cleanup
}

/** Closed desktop auth states. A signed-in account still needs content consent. */
export type CloudStatus =
  | "idle"
  | "opening"
  | "waiting"
  | "returned"
  | "signed_in"
  | "signed_out"
  | "cancelled"
  | "expired"
  | "browser_failed"
  | "offline"
  | "rejected"
  | "invalid_response"
  | "credential_failed"
  | "unavailable"
  | "reauth_required"

/** Workspace identity returned by the account and verified workspace reads. */
export interface CloudWorkspace {
  id: string
  name: string
  kind: "personal" | "team"
}

/** Nested setup view, separate from the host's persisted onboarding step. */
export type CloudScreen = "handoff" | "identity" | "folders" | "complete"
type CloudDraft = { screen: CloudScreen }

/** Bind renderer intent to the current internal account and granted destination. */
export interface CloudDestinationBinding {
  accountId: string
  destinationId: string
}

/** Pin a write to the grant that verified its destinations. */
export interface CloudDraftGrantBinding {
  grantId: string
  grantExpiresAt: number
}

/** Desktop account state. The folder sync snapshot owns upload availability and status. */
export interface CloudSnapshot {
  authEnabled: boolean
  /** The shell reports the committed account policy even without a live session. */
  analyticsRequired?: boolean
  dashboardAvailable?: boolean
  accessUpdateAvailable?: boolean
  accessUpdate?: "waiting" | "denied" | "failed" | null
  status: CloudStatus
  /** A saved connection can recover without approval. This does not grant access. */
  reconnecting?: boolean
  identity: { id: string; login: string; avatarUrl?: string | null } | null
  expiresAt?: number | null
  grantId?: string | null
  grantExpiresAt?: number | null
  destination?: CloudWorkspace | null
  /** A verified sign-in scope for local receipt display, including offline. */
  sessionReceiptScope?: { key: string; expiresAt: number; live: boolean } | null
  setupError?: string | null
  draft: CloudDraft
}

/** Additional actions a signed-in device can request in the browser. */
export type CloudAccessUpdate = "required"

/** Skip the reconnect delay for an explicit account check. */
export interface CloudReadOptions {
  retryNow: boolean
}

/** Attach watch before read. Desktop commands can emit new state before replying. */
export interface CloudPort {
  folderSync?: CloudFolderSyncPort
  openDashboard?(): Promise<void>
  /** List eligible destinations for the current account. This does not change consent. */
  workspaces(binding: CloudDestinationBinding): Promise<CloudWorkspace[] | null>
  read(options?: CloudReadOptions): Promise<CloudSnapshot>
  watch(listener: (value: CloudSnapshot) => void): Promise<() => void>
  begin(accessUpdate?: CloudAccessUpdate): Promise<CloudSnapshot>
  cancel(): Promise<CloudSnapshot>
  /** Save only the screen. The folder editor owns all consent writes. */
  save(
    draft: CloudDraft,
    binding: CloudDestinationBinding,
    expectedGrant: CloudDraftGrantBinding,
  ): Promise<CloudSnapshot>
  signOut(): Promise<CloudSnapshot>
  /** Observe CLI and skill setup without installing or repairing tools. */
  localTools: {
    read(): Promise<LocalToolsStatus>
    watch(listener: (status: LocalToolsStatus) => void): Promise<() => void>
  }
}

/** Closed renderer default for a browser or a desktop build without Cloud. */
export const emptyCloudSnapshot: CloudSnapshot = {
  authEnabled: false,
  status: "idle",
  identity: null,
  draft: { screen: "handoff" },
}

/** Last verified binary capability. It does not grant account authority. */
let verifiedCloudBuild = false
async function cloudBuildEnabled() {
  verifiedCloudBuild = hasShell() && (await appInfo())?.cloudEnabled === true
  return verifiedCloudBuild
}

/** Send editor actions immediately after a verified desktop read. */
function folderSyncCommand<T>(command: string, args: Record<string, unknown>): Promise<T> {
  if (hasShell() && verifiedCloudBuild) return invoke<T>(command, args)
  return cloudBuildEnabled().then((enabled) => {
    if (!enabled) throw new Error("Cloud is unavailable in this build.")
    return invoke<T>(command, args)
  })
}

async function cloudCommand(command: string, args?: Record<string, unknown>) {
  if (!(await cloudBuildEnabled())) return emptyCloudSnapshot
  return args ? invoke<CloudSnapshot>(command, args) : invoke<CloudSnapshot>(command)
}

async function watchFolderSync(onChange: () => void) {
  if (!(await cloudBuildEnabled())) {
    return () => {
      // Cloud-off builds have no listeners to remove.
    }
  }
  let timer: ReturnType<typeof setTimeout> | undefined
  const localChange = () => {
    if (timer !== undefined) return
    timer = setTimeout(() => {
      timer = undefined
      onChange()
    }, 1000)
  }
  const listeners = await Promise.allSettled([
    listen("cloud:folder-sync-changed", onChange),
    listen("session:folder-counts-changed", localChange),
    listen("session:index-changed", localChange),
    listen("scan:finished", localChange),
  ])
  return () => {
    clearTimeout(timer)
    for (const listener of listeners) {
      if (listener.status === "fulfilled") listener.value()
    }
  }
}

/** Invoke Cloud commands only when Rust AppInfo confirms the non-default feature. */
export const desktopCloudPort: CloudPort = {
  folderSync: {
    read: (binding, refresh = false) =>
      folderSyncCommand("cloud_folder_sync_read", { binding, refresh }),
    watch: watchFolderSync,
    refreshWorkspaces: (binding) =>
      folderSyncCommand("cloud_folder_sync_refresh_workspaces", { binding }),
    readStatus: (binding) => folderSyncCommand("cloud_folder_sync_status", { binding }),
    watchStatus: async (onChange) =>
      (await cloudBuildEnabled())
        ? listen("cloud:folder-sync-status-changed", onChange)
        : () => {},
    pick: (binding) => folderSyncCommand("cloud_folder_sync_inspect", { binding }),
    requestAccess: (binding, folderId) =>
      folderSyncCommand("cloud_folder_sync_request_access", { binding, folderId }),
    save: (binding, confirmation) =>
      folderSyncCommand("cloud_folder_sync_save", { binding, confirmation }),
    setPaused: (binding, revision, paused) =>
      folderSyncCommand("cloud_folder_sync_set_paused", { binding, revision, paused }),
    syncNow: (binding, revision) =>
      folderSyncCommand("cloud_folder_sync_now", { binding, revision }),
  },
  openDashboard: async () => {
    if (!(await cloudBuildEnabled())) throw new Error("Cloud is unavailable.")
    await invoke("cloud_open_dashboard")
  },
  workspaces: async (binding) =>
    (await cloudBuildEnabled())
      ? invoke<CloudWorkspace[] | null>("cloud_workspaces", { binding })
      : null,
  read: (options) =>
    cloudCommand("cloud_status", options?.retryNow ? { retryNow: true } : undefined),
  watch: async (listener) =>
    (await cloudBuildEnabled())
      ? listen<CloudSnapshot>("cloud:changed", (event) => listener(event.payload))
      : () => {},
  begin: (accessUpdate) =>
    cloudCommand("cloud_begin", accessUpdate ? { accessUpdate } : undefined),
  cancel: () => cloudCommand("cloud_cancel"),
  save: (value, binding, expectedGrant) =>
    cloudCommand("cloud_save_draft", { value, binding, expectedGrant }),
  signOut: () => cloudCommand("cloud_sign_out"),
  localTools: desktopLocalTools,
}

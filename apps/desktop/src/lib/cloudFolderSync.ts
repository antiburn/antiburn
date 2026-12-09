import { open } from "@tauri-apps/plugin-dialog"
import type {
  FolderSyncInputs,
  FolderSyncSeed,
  ReadyFolder,
} from "../onboarding/folderSyncDraft"
import type { CloudDestinationBinding, CloudDraftGrantBinding, CloudSnapshot } from "./cloud"

/** Opaque grant and account binding. The desktop also verifies service and membership. */
export type CloudFolderSyncBinding = CloudDestinationBinding & CloudDraftGrantBinding

/** Bind the editor to a verified Personal workspace and current device grant. */
export function cloudFolderSyncBinding(cloud: CloudSnapshot): CloudFolderSyncBinding | null {
  const { identity, destination, grantId, grantExpiresAt } = cloud
  return cloud.folderSyncVersion === 1 &&
    cloud.status === "signed_in" &&
    identity &&
    destination?.kind === "personal" &&
    grantId &&
    grantExpiresAt != null
    ? { accountId: identity.id, destinationId: destination.id, grantId, grantExpiresAt }
    : null
}

/** Current worker status. Known counts are lower bounds until discovery completes. */
export type CloudFolderSyncStatus =
  | { state: "idle" | "paused" }
  | { state: "discovering"; uploadsLeft: number }
  | { state: "current"; sessionsLeft: number; uploadsLeft: number; bytesLeft: number | null }
  | {
      state: "incomplete"
      reason: "folder-access" | "workspace-access" | "activity" | "source"
    }

/** An account-bound read from the exact folder sync runtime. Counts never set eligibility. */
export type CloudFolderSyncSnapshot = {
  sequence: number
  revision: string
  inputs: FolderSyncInputs
  saved: FolderSyncSeed & { reviewedIds: readonly string[] }
  /** Saved choices without proved current consent, including legacy choices that need review. */
  needsApprovalIds: readonly string[]
  availability: "ready" | "device-access" | "workspace-access" | "capture-unavailable"
  deviceUploadEnabled: boolean
  hasApprovals: boolean
  status: CloudFolderSyncStatus
}

/** All folder intent in one revision. UI paths and counts never cross this write boundary. */
export type CloudFolderSyncConfirmation = {
  expectedRevision: string
  mode: "onboarding" | "settings"
  selection: CloudFolderSyncSnapshot["saved"]
  assignments: readonly (ReadyFolder & { blockedBy: string | null })[]
  /** Only these ready folders can gain consent. Other saved choices can keep or lose consent. */
  approveFolderIds: readonly string[]
}

/** Success means the desktop committed this exact request before replying. */
export type CloudFolderSyncSaveResult =
  | { outcome: "saved"; snapshot: CloudFolderSyncSnapshot }
  | { outcome: "conflict" }
  | {
      outcome: "blocked"
      reason: Exclude<CloudFolderSyncSnapshot["availability"], "ready"> | "folder-access"
    }

/**
 * Both hosts use this port after the desktop advertises exact routing.
 * Reads and picker/access checks never grant consent. Save validates the full selection
 * and revision in one transaction. No operation can fall back to a legacy project write.
 */
export interface CloudFolderSyncPort {
  read(binding: CloudFolderSyncBinding, refresh?: boolean): Promise<CloudFolderSyncSnapshot>
  watch(onChange: () => void): Promise<() => void>
  inspect(
    binding: CloudFolderSyncBinding,
    path: string,
  ): Promise<{ folderId: string; snapshot: CloudFolderSyncSnapshot }>
  requestAccess(
    binding: CloudFolderSyncBinding,
    folderId: string,
  ): Promise<CloudFolderSyncSnapshot>
  save(
    binding: CloudFolderSyncBinding,
    confirmation: CloudFolderSyncConfirmation,
  ): Promise<CloudFolderSyncSaveResult>
  setPaused(binding: CloudFolderSyncBinding, paused: boolean): Promise<CloudFolderSyncSnapshot>
  syncNow(binding: CloudFolderSyncBinding): Promise<CloudFolderSyncSnapshot>
}

/** Only the raw OS picker result goes to the desktop for canonical identity and access checks. */
export function chooseCloudFolder() {
  return open({ title: "Choose a folder", directory: true, multiple: false })
}

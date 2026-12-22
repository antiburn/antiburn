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
  return cloud.status === "signed_in" &&
    identity &&
    destination?.kind === "personal" &&
    destination.id &&
    grantId &&
    grantExpiresAt != null
    ? { accountId: identity.id, destinationId: destination.id, grantId, grantExpiresAt }
    : null
}

/** Explain what Start syncing approves in Desktop. */
export const folderSyncUploadScope =
  "Syncs full sessions from your chosen folders and matching Git checkouts, starting with the last 30 days."

/** Reasons the queue cannot give an exact upload total. */
export type CloudSyncCoverageGap =
  | "SourceAccess"
  | "WorkspaceAccess"
  | "UnknownActivity"
  | "IncompleteEvidence"
  | "UnsupportedSource"
  | "StorageUnavailable"

/** Counts and coverage captured when the requested check ends. */
type CloudSyncCheckResult = {
  coveragePending: boolean
  coverageGaps: readonly CloudSyncCoverageGap[]
  sessionsLeft: number
}

/** Queue work and worker activity for the current grant and saved revision. */
export type CloudFolderSyncStatus = CloudSyncCheckResult & {
  sequence: number
  savedRevision: number
  hasApprovals: boolean
  /** A refused recovery request can be retried without approving a folder. */
  hasHeldRecovery: boolean
  /** A refused upload needs an explicit retry under its original approval. */
  hasHeldUpload: boolean
  paused: boolean
  workerReady: boolean
  deviceAccess: boolean
  coverageComplete: boolean
  /** True while a check or transfer is active, including work that can finish after pause. */
  syncing: boolean
  discovering: boolean
  preparing: boolean
  /** True only when a Cloud wait has lasted long enough to report. */
  waitingForCloud: boolean
  /** Deliveries with pending integrity checks. One session can have several. */
  awaitingConfirmation: number
  retrying: boolean
  /** Distinct source sessions whose new uploads finished during this sync. */
  sessionsUploaded: number
  /** Distinct source sessions with an active upload body. */
  uploading: number
  lastCheckedAt: number | null
  check: {
    id: number
    phase: "requested" | "running" | "finished" | "failed" | "cancelled"
    acceptedAt: number
    startedAt: number | null
    finishedAt: number | null
    result: CloudSyncCheckResult | null
  } | null
  /** Remaining compressed bytes for deliveries with a known size. Null means no measurement. */
  measuredBytesLeft: number | null
  /** The measurement covers all owed deliveries and discovery is complete. */
  bytesComplete: boolean
  onboardingComplete: boolean
}

/** The prefix is the durable selection revision. The suffix binds membership and grant. */
export function savedFolderRevision(revision: string) {
  return Number(revision.split(":", 1)[0])
}

/** An account-bound read from the exact folder sync runtime. Counts never set eligibility. */
export type CloudFolderSyncSnapshot = {
  sequence: number
  revision: string
  /** The device is still checking suggestions. Reads do not advance the check. */
  catalogPending?: boolean
  inputs: FolderSyncInputs
  saved: FolderSyncSeed & { reviewedIds: readonly string[] }
  /** Saved choices without current consent. */
  needsApprovalIds: readonly string[]
  availability: "ready" | "device-access" | "workspace-access" | "capture-unavailable"
  workspaceCount: number | null
}

/** All folder intent in one revision. UI paths and counts never cross this write boundary. */
type CloudFolderSyncConfirmation = {
  expectedRevision: string
  mode: "onboarding" | "settings"
  selection: CloudFolderSyncSnapshot["saved"]
  assignments: readonly (ReadyFolder & { blockedBy: string | null })[]
  /** Only these ready folders can gain consent. Other saved choices can keep or lose consent. */
  approveFolderIds: readonly string[]
  /** Old checkout IDs and their replacements. Desktop verifies both fetch origins before saving. */
  replacedCheckoutApprovals?: Readonly<Record<string, string>>
}

/** Success means the desktop committed this exact request before replying. */
type CloudFolderSyncSaveResult =
  | { outcome: "saved"; revision: string; saved: CloudFolderSyncSnapshot["saved"] }
  | { outcome: "conflict" }
  | {
      outcome: "blocked"
      reason: Exclude<CloudFolderSyncSnapshot["availability"], "ready"> | "folder-access"
    }

/**
 * Both hosts use this port for the signed-in account.
 * Reads and picker/access checks never grant consent. Save validates the full selection
 * and revision in one transaction.
 */
export interface CloudFolderSyncPort {
  read(binding: CloudFolderSyncBinding, refresh?: boolean): Promise<CloudFolderSyncSnapshot>
  watch(onChange: () => void): Promise<() => void>
  refreshWorkspaces(binding: CloudFolderSyncBinding): Promise<void>
  readStatus(binding: CloudFolderSyncBinding): Promise<CloudFolderSyncStatus>
  watchStatus(onChange: () => void): Promise<() => void>
  pick(
    binding: CloudFolderSyncBinding,
  ): Promise<{ folderId: string; snapshot: CloudFolderSyncSnapshot } | null>
  requestAccess(
    binding: CloudFolderSyncBinding,
    folderId: string,
  ): Promise<CloudFolderSyncSnapshot>
  save(
    binding: CloudFolderSyncBinding,
    confirmation: CloudFolderSyncConfirmation,
  ): Promise<CloudFolderSyncSaveResult>
  setPaused(binding: CloudFolderSyncBinding, revision: number, paused: boolean): Promise<void>
  /** Return the new check ID, or null when no new check starts. */
  syncNow(binding: CloudFolderSyncBinding, revision: number): Promise<number | null>
}

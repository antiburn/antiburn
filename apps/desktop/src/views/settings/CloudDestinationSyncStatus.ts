import type { CloudOngoingStatus, CloudProjectGroup } from "../../lib/cloud"
import { projectBinding, type CloudViewSnapshot } from "../../onboarding/cloudSessionState"
import { uploadProgressMessage } from "./CloudSyncActivity"

/** Activity text when Desktop cannot distinguish transfer from recovery. */
export const syncingSessionsMessage = "Syncing sessions"

/** Use the active scan or, if no scan is active, the last scan for this workspace. */
export function destinationScan(policy: CloudOngoingStatus) {
  if (policy.fullSyncInProgress || policy.backfillInProgress)
    return { active: true, label: "Full scan", progress: policy.uploadProgress }
  if (policy.backgroundSyncInProgress)
    return { active: true, label: "Background sync", progress: policy.backgroundProgress }
  if (policy.backgroundProgress)
    return { active: false, label: "Last background sync", progress: policy.backgroundProgress }
  if (policy.uploadProgress)
    return { active: false, label: "Last full scan", progress: policy.uploadProgress }
  return null
}

/** A running scan with no measurements does not have a folder count yet. */
function currentFolderFound(policy: CloudOngoingStatus) {
  return destinationScan(policy)?.progress?.folderFound
}

/** Match a rule within its saved destination. Repository rules use IDs. Exact rules use listed paths. */
export function matchesSavedFolderRule(
  group: CloudProjectGroup,
  policy: CloudOngoingStatus,
  { groupId, path }: NonNullable<CloudOngoingStatus["savedFolders"]>[number],
) {
  const repositoryRule = policy.repositoryGroupIds?.includes(groupId) === true
  return group.repositoryWide
    ? repositoryRule && groupId === group.id
    : !repositoryRule && (path === group.path || group.memberPaths.includes(path))
}

/** Sum rules within one verified workspace. A scan counts each source in at most one rule. */
export function folderSyncFoundCount(
  group: CloudProjectGroup,
  policy: CloudOngoingStatus | undefined,
) {
  if (
    !policy ||
    group.discoveryStale ||
    group.discoveryMissing ||
    group.groupingComplete === false
  )
    return undefined
  const counts = currentFolderFound(policy)
  if (!counts) return undefined
  const ruleIds = new Set(
    policy.savedFolders
      ?.filter((folder) => matchesSavedFolderRule(group, policy, folder))
      .map(({ groupId }) => groupId),
  )
  return [...ruleIds].reduce((sum, id) => sum + (counts[id] ?? 0), 0) || undefined
}

/** Read an exact saved rule's count even if the folder is outside discovery. */
export function savedFolderSyncFoundCount(
  groupId: string,
  policy: CloudOngoingStatus | undefined,
) {
  if (!policy?.savedFolders?.some((folder) => folder.groupId === groupId)) return undefined
  return currentFolderFound(policy)?.[groupId]
}

const unavailableSyncStatus: Partial<Record<CloudOngoingStatus["status"], string>> = {
  offline: "Cloud offline",
  route_denied: "Workspace denied uploads",
  reauth_required: "Sign-in or workspace access required",
  upload_unavailable: "Uploads unavailable",
  storage_unavailable: "Status unavailable",
}

/** After verifying the saved policy, allow local counts when only the upload route is blocked. */
function canShowFolderScanCounts(policy: CloudOngoingStatus) {
  const { status, folderConfirmationRequired, sourceConfirmationRequired } = policy
  return (
    !folderConfirmationRequired &&
    !sourceConfirmationRequired &&
    (status === "ready" ||
      status === "syncing" ||
      status === "fenced" ||
      status === "interrupted" ||
      status === "route_denied" ||
      status === "upload_unavailable")
  )
}

/** Use progress for the signed-in account and its verified workspaces.
 * Folder counts also require a valid folder scope and current folder approval.
 */
export function workspaceProgressPolicies(value: CloudViewSnapshot | null) {
  const binding = value && projectBinding(value.cloud, true)
  const folderPolicies = new Map<string, CloudOngoingStatus>()
  if (!value || !binding) return { policies: [], folderPolicies }
  const candidates = [
    ...(value.ongoing?.destinationId === binding.destinationId ? [value.ongoing] : []),
    ...Object.entries(value.teamStatuses ?? {}).flatMap(([id, policy]) =>
      id !== binding.destinationId &&
      id === policy.destinationId &&
      value.projects?.workspaces?.some(
        (workspace) => workspace.id === id && workspace.kind === "team",
      )
        ? [policy]
        : [],
    ),
  ]
  const policies = candidates.filter(
    (policy): policy is CloudOngoingStatus & { destinationId: string } =>
      policy.accountId === binding.accountId &&
      !!policy.destinationId &&
      policy.consentVersion === "desktop-project-sync-v1" &&
      policy.projects.length > 0 &&
      policy.storageKnown &&
      !policy.paused,
  )
  if (!value.projects?.scopeInvalid) {
    for (const policy of policies) {
      if (canShowFolderScanCounts(policy)) folderPolicies.set(policy.destinationId, policy)
    }
  }
  return { policies, folderPolicies }
}

/** Let a blocked route's status take the place of workspace upload progress. */
export function canShowScanProgress(policy: CloudOngoingStatus) {
  return (
    policy.status !== "route_denied" &&
    policy.status !== "upload_unavailable" &&
    canShowFolderScanCounts(policy)
  )
}

/** Use current failure counters only after Desktop reads the saved upload state. */
export function failedUploadsReported(policy: CloudOngoingStatus) {
  return (
    policy.storageKnown &&
    (policy.fencedCount > 0 ||
      policy.interruptedCount > 0 ||
      (policy.recoveryRequiredCount ?? 0) > 0)
  )
}

/** Report when every affected upload has automatic recovery and needs no user action. */
export function onlyAutomaticRecovery(policy: CloudOngoingStatus) {
  return (
    policy.storageKnown &&
    (policy.automaticRecoveryCount ?? 0) > 0 &&
    !failedUploadsReported(policy)
  )
}

/** Hide transient failure labels while Desktop still plans to recover all affected uploads. */
export function savedUploadDisplayState(policy: CloudOngoingStatus) {
  return onlyAutomaticRecovery(policy) &&
    (policy.status === "fenced" || policy.status === "interrupted")
    ? "syncing"
    : policy.status
}

/** A runtime report overrides the older coarse status after the final upload. */
export function syncActivityReported(policy: CloudOngoingStatus) {
  if (policy.backfillInProgress || policy.fullSyncInProgress || policy.backgroundSyncInProgress)
    return true
  if (policy.fullSyncInProgress !== undefined || policy.backgroundSyncInProgress !== undefined)
    return false
  if (policy.status === "syncing" && failedUploadsReported(policy))
    return policy.queuedCount > 0
  return (
    (policy.status === "ready" && onlyAutomaticRecovery(policy)) ||
    savedUploadDisplayState(policy) === "syncing"
  )
}

/** Show idle status and optionally its measurements. The upload notices own current failures. */
export function idleSyncMessage({
  policies,
  deviceEnabled,
  workspaceUnavailable,
  includeMeasurements = true,
}: {
  policies: readonly CloudOngoingStatus[]
  deviceEnabled: boolean | undefined
  workspaceUnavailable: boolean
  includeMeasurements?: boolean
}) {
  if (workspaceUnavailable) return "Workspace unavailable"
  if (!policies.length) return "Checking folder sync…"
  if (
    policies.some(
      ({ folderConfirmationRequired, sourceConfirmationRequired }) =>
        folderConfirmationRequired || sourceConfirmationRequired,
    )
  )
    return "Review saved folders"

  for (const policy of policies) {
    const unavailable = unavailableSyncStatus[savedUploadDisplayState(policy)]
    if (unavailable) return unavailable
  }
  const enabled = policies.filter(
    ({ consentVersion, projects }) =>
      consentVersion === "desktop-project-sync-v1" && projects.length > 0,
  )
  if (!enabled.length) return "Folder sync not started"
  if (deviceEnabled === false || enabled.every(({ paused }) => paused))
    return "Folder sync paused"
  if (deviceEnabled !== true) return "Checking folder sync…"
  const current = enabled.filter(({ paused }) => !paused)
  if (current.some(({ storageKnown }) => !storageKnown)) return "Status unavailable"
  if (
    current.some(
      (policy) =>
        failedUploadsReported(policy) ||
        savedUploadDisplayState(policy) === "fenced" ||
        savedUploadDisplayState(policy) === "interrupted",
    )
  )
    return null
  const phase = current.some((policy) => policy.uploadProgress?.scanIncomplete)
    ? "Folder scan incomplete"
    : undefined
  if (!includeMeasurements) return phase ?? "Folder sync is idle"
  const progress = uploadProgressMessage(current, phase)
  if (progress) return phase ? progress : `Last full scan • ${progress}`
  return "Folder sync enabled"
}

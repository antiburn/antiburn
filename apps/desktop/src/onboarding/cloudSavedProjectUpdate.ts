import type {
  CloudDestinationBinding,
  CloudOngoingStatus,
  CloudPort,
  CloudProjectSelection,
  DesktopCloudProjectGroup,
} from "../lib/cloud"
import {
  confirmsSavedWrite,
  expectedFolderRoute,
  matchesUploadPolicy,
  sameCloudPolicyVersion,
  type CloudViewSnapshot,
} from "./cloudSessionState"

/** Save the folder choice that the user confirmed in Settings. */
export function createSavedProjectUpdate({
  getPort,
  getBinding,
  getGroup,
  getSnapshot,
  isCurrentConfirmation,
  isSyncInFlight,
  canUseChoices,
  hasSavedProject,
  confirmationKey,
  reviewableSelections,
  supportedSelections,
  getGeneration,
  getAuthority,
  publish,
  finishRead,
  receive,
}: {
  getPort: () => CloudPort["ongoing"]
  getBinding: (allowSetupError: boolean) => CloudDestinationBinding | null
  getGroup: (id: string) => DesktopCloudProjectGroup | undefined
  getSnapshot: () => CloudViewSnapshot
  isCurrentConfirmation: (context: CloudViewSnapshot) => boolean
  isSyncInFlight: () => boolean
  canUseChoices: () => boolean
  hasSavedProject: (id: string) => boolean
  confirmationKey: (group: DesktopCloudProjectGroup) => string
  reviewableSelections: (
    group: DesktopCloudProjectGroup,
    policy: CloudOngoingStatus,
  ) => CloudProjectSelection[]
  supportedSelections: (group: DesktopCloudProjectGroup) => CloudProjectSelection[]
  getGeneration: () => number | undefined
  getAuthority: () => number
  publish: (patch: Partial<CloudViewSnapshot>) => void
  finishRead: () => void
  receive: (status: CloudOngoingStatus) => void
}) {
  return async (
    context: CloudViewSnapshot,
    id: string,
    selected: boolean,
    team?: string,
    reviewSavedSource = false,
  ) => {
    const port = getPort()
    const anchor = getBinding(!selected)
    const binding = anchor && { ...anchor, destinationId: team ?? anchor.destinationId }
    const group = getGroup(id)
    const policyOf = (value: CloudViewSnapshot) =>
      team ? value.teamStatuses?.[team] : value.ongoing
    const policy = policyOf(getSnapshot())
    const policyRevision = policyOf(context)?.policyRevision
    const savedFolder = policy?.savedFolders?.find((folder) => folder.groupId === id)
    if (
      !isCurrentConfirmation(context) ||
      !port ||
      !binding ||
      (!group && !savedFolder) ||
      !policyRevision ||
      policyRevision !== policy?.policyRevision ||
      (team && selected) ||
      getSnapshot().busy ||
      isSyncInFlight() ||
      (selected && !canUseChoices()) ||
      policy?.consentVersion !== "desktop-project-sync-v1" ||
      (!team && !policy.storageKnown) ||
      (reviewSavedSource && (!policy.sourceConfirmationRequired || !selected || !!team)) ||
      (selected && hasSavedProject(id) && !reviewSavedSource)
    )
      return
    let projects: CloudProjectSelection[] = []
    if (selected) {
      if (
        !group ||
        context.projects?.groups.find((item) => item.id === id)?.confirmationKey !==
          confirmationKey(group)
      )
        return
      projects = reviewSavedSource
        ? reviewableSelections(group, policy)
        : supportedSelections(group)
      if (!projects.length) return
    }
    const folderPaths = group
      ? selected
        ? group.folderPaths
        : [...new Set([group.path, ...group.folderPaths])]
      : savedFolder
        ? [savedFolder.path]
        : []
    const generation = getGeneration()
    const authority = getAuthority()
    const currentGeneration = () => generation !== undefined && generation === getGeneration()
    const currentScope = () => currentGeneration() && authority === getAuthority()
    publish({ busy: true, uploadActionError: null })
    try {
      if (selected) finishRead()
      if (
        !isCurrentConfirmation(context) ||
        (selected && !canUseChoices()) ||
        policyOf(getSnapshot())?.policyRevision !== policyRevision
      )
        return
      const status = await port.setProject({
        ...binding,
        groupId: id,
        selected,
        projects,
        folderPaths,
        expectedPolicyRevision: policyRevision,
      })
      if (currentScope() && sameCloudPolicyVersion(policyOf(getSnapshot()), policy))
        receive(status)
      if (!selected && currentScope()) {
        const current = policyOf(getSnapshot())
        return (
          !!status.policyRevision &&
          status.policyRevision !== policyRevision &&
          status.status !== "storage_unavailable" &&
          current?.status !== "storage_unavailable" &&
          matchesUploadPolicy(current, binding, status.policyRevision)
        )
      }
      if (reviewSavedSource && currentScope())
        return confirmsSavedWrite(
          policyOf(getSnapshot()),
          status,
          binding,
          expectedFolderRoute(group ? [group] : [], projects),
        )
    } catch {
      if (
        currentScope() &&
        getSnapshot().cloud.identity?.id === binding.accountId &&
        getSnapshot().cloud.destination?.id === anchor?.destinationId
      )
        publish({
          uploadActionError: reviewSavedSource
            ? "Restore saved sources or turn off their folders."
            : "Could not update the folder. Try again.",
        })
    } finally {
      if (currentGeneration()) publish({ busy: false })
    }
  }
}

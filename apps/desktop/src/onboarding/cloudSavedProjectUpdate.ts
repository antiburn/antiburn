import type {
  CloudDestinationBinding,
  CloudOngoingStatus,
  CloudPort,
  CloudProjectSelection,
  DesktopCloudProjectGroup,
} from "../lib/cloud"
import {
  cloudUploadStatusUnknown,
  confirmsSavedWrite,
  expectedFolderRoute,
  matchesUploadPolicy,
  sameCloudPolicyVersion,
  sameSavedProjectRoutes,
  savedProjectRoutes,
  uploadPolicy,
  type CloudViewSnapshot,
} from "./cloudSessionState"

type FolderWriteScope = {
  binding: CloudDestinationBinding
  current: () => boolean
}

/** Prompt for a new choice when the saved source no longer matches. */
export const folderEditChangedMessage = "Folder changed. Choose again."

/** Keep confirmed folder writes in order. A request waits only while its scope still exists. */
export function createFolderWriteQueue(
  writing: () => boolean,
  subscribe: (listener: () => void) => () => void,
) {
  let pending: Promise<void> = Promise.resolve()
  return (current: () => boolean, write: () => Promise<boolean>): Promise<boolean> => {
    if (!current()) return Promise.resolve(false)
    const result = pending.then(async () => {
      if (current() && writing()) {
        await new Promise<void>((resolve) => {
          const stop = subscribe(() => {
            if (current() && writing()) return
            stop()
            resolve()
          })
        })
      }
      return current() ? write() : false
    })
    pending = result.then(
      () => {},
      () => {},
    )
    return result
  }
}

/** Stop exactly the saved rule shown, including folders outside discovery. */
export function createExactSavedProjectStop({
  getSnapshot,
  scopeFor,
  queue,
  remove,
}: {
  getSnapshot: () => CloudViewSnapshot
  scopeFor: (context: CloudViewSnapshot) => FolderWriteScope | null
  queue: ReturnType<typeof createFolderWriteQueue>
  remove: (
    context: CloudViewSnapshot,
    id: string,
    team: string | undefined,
    path: string,
  ) => Promise<boolean | undefined>
}) {
  return (context: CloudViewSnapshot, id: string, team?: string) => {
    const scope = scopeFor(context)
    const saved = uploadPolicy(context, team)?.savedFolders?.find(
      (folder) => folder.groupId === id,
    )
    if (!scope || !saved) return Promise.resolve(false)
    const binding = { ...scope.binding, destinationId: team ?? scope.binding.destinationId }
    const checkedPolicy = (view: CloudViewSnapshot) => {
      const policy = uploadPolicy(view, team)
      return policy?.policyRevision &&
        policy.status !== "storage_unavailable" &&
        (policy.storageKnown || !!team) &&
        matchesUploadPolicy(policy, binding, policy.policyRevision)
        ? policy
        : null
    }
    if (!checkedPolicy(context)) return Promise.resolve(false)
    return queue(scope.current, async () => {
      const snapshot = getSnapshot()
      const policy = checkedPolicy(snapshot)
      if (!policy?.savedFolders) return false
      const folder = policy.savedFolders.find((folder) => folder.groupId === id)
      if (!folder) return true
      if (folder.path !== saved.path) return false
      const removed = await remove(snapshot, id, team, saved.path)
      const current = checkedPolicy(getSnapshot())
      return (
        removed === true &&
        scope.current() &&
        !!current?.savedFolders &&
        !current.savedFolders.some((folder) => folder.groupId === id)
      )
    })
  }
}

/** Apply a confirmed destination change only to the exact rules shown at confirmation. */
export function createFolderDestinationChange({
  getSnapshot,
  getGroup,
  scopeFor,
  queue,
  move,
  add,
  remove,
  reportChanged,
}: {
  getSnapshot: () => CloudViewSnapshot
  getGroup: (id: string) => DesktopCloudProjectGroup | undefined
  scopeFor: (context: CloudViewSnapshot, allowSetupError: boolean) => FolderWriteScope | null
  queue: ReturnType<typeof createFolderWriteQueue>
  move: (context: CloudViewSnapshot, id: string, from: string, to: string) => Promise<unknown>
  add: (id: string, destination: string) => Promise<boolean>
  remove: (
    context: CloudViewSnapshot,
    id: string,
    team?: string,
  ) => Promise<boolean | undefined>
  reportChanged: () => void
}) {
  return (context: CloudViewSnapshot, id: string, destination: string | null) => {
    const scope = scopeFor(context, !destination)
    const group = getGroup(id)
    const confirmation = context.projects?.groups.find(
      (group) => group.id === id,
    )?.confirmationKey
    if (!scope || !group || !confirmation) return Promise.resolve(false)
    const routes = savedProjectRoutes(group, context)
    const readRoutes = () => savedProjectRoutes(group, getSnapshot())
    const current = () =>
      scope.current() &&
      !!getSnapshot().projects?.groups.some(
        (row) => row.id === id && row.confirmationKey === confirmation && !row.discoveryStale,
      )
    const routesMatch = () => sameSavedProjectRoutes(readRoutes(), routes)
    const review = () => {
      reportChanged()
      return false
    }
    return queue(current, async () => {
      if (!routesMatch()) return review()
      const { ongoing } = getSnapshot()
      if (!ongoing || cloudUploadStatusUnknown(ongoing)) return false
      if (destination && !routes.has(destination)) {
        if (routes.size > 1) return false
        const [from] = routes.keys()
        if (from) {
          await move(getSnapshot(), id, from, destination)
          if (getSnapshot().uploadActionError) return false
        } else if (!(await add(id, destination))) return false
      } else {
        for (const previous of routes.keys()) {
          if (previous === destination) continue
          if (!current()) return false
          if (!routesMatch()) return review()
          const removed = await remove(
            getSnapshot(),
            id,
            previous === scope.binding.destinationId ? undefined : previous,
          )
          if (!removed || readRoutes().has(previous)) return false
          routes.delete(previous)
        }
      }
      if (!current()) return false
      const observed = readRoutes()
      return destination ? observed.size === 1 && observed.has(destination) : !observed.size
    })
  }
}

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
    exactStopPath?: string,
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
      (exactStopPath !== undefined && (selected || savedFolder?.path !== exactStopPath)) ||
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
    const folderPaths =
      exactStopPath !== undefined
        ? [exactStopPath]
        : group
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

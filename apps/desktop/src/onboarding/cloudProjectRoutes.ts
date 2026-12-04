import type {
  CloudDestinationBinding,
  CloudOngoingConsent,
  CloudOngoingPort,
  CloudOngoingStatus,
  CloudProjectChoices,
  CloudProjectGroup,
  CloudProjectSelection,
  CloudSourceSelection,
  CloudWorkspace,
  SyncResult,
} from "../lib/cloud"
import { matchingCloudTeam, workspaceGithubBinding } from "../lib/cloudDestination"
import type { ProjectPages } from "./cloudProjectPages"
import {
  checkOnboardingFolderRoutes,
  cloudUploadStatusUnknown,
  confirmsSavedWrite,
  displayedProjectConfirmationKey,
  expectedFolderRoute,
  hasRecordedFolderChoice,
  projectBinding,
  projectConfirmationKey,
  projectProofMatches,
  sameCloudPolicyVersion,
  selectedProjects,
  supportedProjectSelections,
  teamFoldersToConfirm,
  type CloudViewSnapshot,
  type RequestedFolderRoute,
} from "./cloudSessionState"

interface ProjectFolderRoute {
  id: string
  groups: CloudProjectGroup[]
  workspace: CloudWorkspace | undefined
}

function availableWorkspaces(snapshot: CloudViewSnapshot) {
  return (
    snapshot.projects?.workspaces ??
    (snapshot.cloud.destination ? [snapshot.cloud.destination] : [])
  )
}

/** Reject the whole selection if a destination has no workspace or no folders. */
function projectFolderRoutes(
  snapshot: CloudViewSnapshot,
  groups: CloudProjectGroup[],
  destinations: string[],
  destinationFor: (id: string) => string,
): ProjectFolderRoute[] | undefined {
  const routes = destinations.map((id) => ({
    id,
    groups: groups.filter((group) => destinationFor(group.id) === id),
    workspace: availableWorkspaces(snapshot).find((item) => item.id === id),
  }))
  if (routes.length && routes.every((route) => route.workspace && route.groups.length))
    return routes
}

/** Recheck the displayed folders and workspace before sending each route. */
function isCurrentProjectFolderRoute(
  snapshot: CloudViewSnapshot,
  { id, groups, workspace }: ProjectFolderRoute,
  destinationFor: (id: string) => string,
  hasSavedProject: (id: string) => boolean,
) {
  const projects = snapshot.projects
  return (
    projects?.loaded &&
    !projects.loading &&
    !projects.error &&
    !cloudUploadStatusUnknown(snapshot.ongoing) &&
    availableWorkspaces(snapshot).some(
      (item) => item.id === id && item.kind === workspace?.kind,
    ) &&
    !teamFoldersToConfirm(snapshot, id) &&
    groups.every(
      (group) =>
        destinationFor(group.id) === id &&
        !hasSavedProject(group.id) &&
        projectProofMatches(projects, group.id, displayedProjectConfirmationKey(group)),
    )
  )
}

/** Recheck a suggested route against current folder, organization, and saved-choice evidence. */
function isCurrentTeamSuggestion(
  displayed: CloudViewSnapshot,
  current: CloudViewSnapshot,
  group: CloudProjectGroup,
  destinationId: string,
) {
  if (!displayed.projects?.suggestedProjectIds?.has(group.id)) return true
  const projects = current.projects
  if (
    !projects?.suggestedProjectIds?.has(group.id) ||
    projects.targets?.[group.id] !== destinationId
  )
    return false
  const previousTeam = matchingCloudTeam(
    group.githubOrganization,
    displayed.projects.workspaces,
  )
  const currentGroup = projects.groups.find(({ id }) => id === group.id)
  const team = matchingCloudTeam(currentGroup?.githubOrganization, projects.workspaces)
  return (
    !!previousTeam &&
    team?.id === destinationId &&
    workspaceGithubBinding(previousTeam) === workspaceGithubBinding(team) &&
    ![current.ongoing, ...Object.values(current.teamStatuses ?? {})].some((policy) =>
      hasRecordedFolderChoice(policy?.projectChoices, group),
    )
  )
}

/** Send source bindings and folder choices for native validation. Exclude attachments. */
export function projectSyncConsent(
  target: CloudDestinationBinding,
  sources: CloudSourceSelection[],
  projects: CloudProjectSelection[],
  projectChoices: CloudProjectChoices,
): CloudOngoingConsent {
  return {
    ...target,
    version: "desktop-project-sync-v1",
    selectedSources: sources.filter((source) =>
      projects.some(
        (project) =>
          project.sourceKind === source.sourceKind && project.sourcePath === source.path,
      ),
    ),
    projects,
    projectChoices,
    fullContent: true,
    ongoing: true,
    attachments: false,
  }
}

interface FolderRouteSession {
  getSnapshot: () => CloudViewSnapshot
  getPages: () => ProjectPages | undefined
  getDraft: () => { choices: CloudProjectChoices; targets: Readonly<Record<string, string>> }
  generation: () => number | undefined
  authority: () => number
  hasSavedProject: (id: string, exact?: boolean) => boolean
  canUseChoices: () => boolean
  finishRead: () => void
  readBack: () => Promise<void>
  policy: (id: string) => CloudOngoingStatus | null | undefined
  receive: (status: CloudOngoingStatus) => void
  publish: (patch: Partial<CloudViewSnapshot>) => void
  recordStart: () => void
  setInFlight: (pending: boolean) => void
  setSyncState: (state: "pending" | "started") => void
  clearCommittedChoices: (
    ids: string[],
    draft: CloudProjectChoices,
    targets: Readonly<Record<string, string>>,
  ) => void
}

/** Write explicit routes. The session owns authority, discovery, and current policies. */
export function createFolderRouteWriter(session: FolderRouteSession) {
  let savedRoutes: RequestedFolderRoute[] = []

  /** Add groups one at a time. Each addition keeps the other rules in that policy. */
  async function addPendingProjects(
    port: CloudOngoingPort,
    binding: CloudDestinationBinding,
    groups: CloudProjectGroup[],
    stillBound: () => boolean,
    settings: boolean,
    draft: CloudProjectChoices,
    targets: Readonly<Record<string, string>>,
    canWriteGroup?: (group: CloudProjectGroup) => boolean,
  ) {
    for (const group of groups) {
      if (!stillBound()) return
      const { cloud, ongoing, projects } = session.getSnapshot()
      const personal = cloud.destination?.id
      const key = displayedProjectConfirmationKey(group)
      const pages = session.getPages()
      const member = pages?.groups.find(({ id }) => id === group.id)
      const selected =
        member && pages ? supportedProjectSelections(member, pages.sources) : undefined
      const policy = session.policy(binding.destinationId)
      if (
        !session.canUseChoices() ||
        cloudUploadStatusUnknown(ongoing) ||
        !member ||
        canWriteGroup?.(group) === false ||
        !projectProofMatches(projects, group.id, key) ||
        !selected ||
        key !== projectConfirmationKey(member, selected) ||
        (targets[group.id] ?? (settings ? undefined : personal)) !== binding.destinationId ||
        session.hasSavedProject(group.id, settings) ||
        !policy?.policyRevision ||
        (binding.destinationId === personal && !policy.storageKnown)
      )
        throw new Error("The saved workspace or folder changed.")
      const status = await port.setProject({
        ...binding,
        groupId: group.id,
        selected: true,
        projects: selected,
        folderPaths: member.repositoryWide ? [] : member.folderPaths,
        expectedPolicyRevision: policy.policyRevision,
      })
      if (!stillBound()) return
      if (sameCloudPolicyVersion(session.policy(binding.destinationId), policy))
        session.receive(status)
      if (
        !confirmsSavedWrite(
          session.policy(binding.destinationId),
          status,
          binding,
          expectedFolderRoute([member], selected),
        )
      ) {
        if (settings) return false
        throw new Error("Cloud did not confirm this folder.")
      }
      session.clearCommittedChoices([group.id], draft, targets)
    }
    return true
  }

  function completeOnboarding(team?: CloudOngoingStatus) {
    session.setSyncState("started")
    session.publish({
      screen: "complete",
      sync: { status: "idle" },
      error: null,
      ...(team && { lastTeamSync: team }),
    })
    return true
  }

  /** Finish setup with the current account's saved rules while discovery runs. */
  function continueWithSavedFolders() {
    const { ongoing, teamStatuses } = session.getSnapshot()
    const saved = [ongoing, ...Object.values(teamStatuses ?? {})].find(
      (policy) => policy?.projects.length,
    )
    if (!saved) return false
    session.recordStart()
    session.finishRead()
    return completeOnboarding(saved === ongoing ? undefined : saved)
  }

  /** Keep a failed route staged and skip routes already confirmed. */
  async function startOnboardingRoutes(
    port: CloudOngoingPort,
    binding: CloudDestinationBinding,
    groups: CloudProjectGroup[],
    destinations: string[],
    singleWorkspaceChoices?: CloudProjectChoices,
    keepReviewing?: () => boolean,
  ) {
    const snapshot = session.getSnapshot()
    const { choices: draft, targets } = session.getDraft()
    const destinationFor = (id: string) => targets[id] ?? binding.destinationId
    const routes = projectFolderRoutes(snapshot, groups, destinations, destinationFor)
    if (!routes) return
    const generation = session.generation()
    const authority = session.authority()
    const current = () => {
      const { cloud } = session.getSnapshot()
      const active = projectBinding(cloud, false)
      return (
        generation !== undefined &&
        generation === session.generation() &&
        authority === session.authority() &&
        cloud.captureEnabled === true &&
        active?.accountId === binding.accountId &&
        active.destinationId === binding.destinationId
      )
    }
    const requested: RequestedFolderRoute[] = []
    const pages = session.getPages()
    const check = (previous = savedRoutes) =>
      checkOnboardingFolderRoutes(requested, previous, session.policy)
    let needsReadback = false
    session.setInFlight(true)
    session.setSyncState("pending")
    const starting: SyncResult = { status: "starting" }
    session.publish({ busy: true, error: null, accountReadFailed: false, sync: starting })
    session.recordStart()
    try {
      session.finishRead()
      if (snapshot.contextRevision !== session.getSnapshot().contextRevision) return
      for (const route of routes) {
        if (!current()) return
        const { id, groups, workspace } = route
        const canWriteGroup = (group: CloudProjectGroup) =>
          isCurrentTeamSuggestion(snapshot, session.getSnapshot(), group, id)
        const target = { ...binding, destinationId: id }
        const ids = groups.map((group) => group.id)
        const choices = Object.fromEntries(ids.map((id) => [id, true]))
        const selected = selectedProjects(
          pages?.groups.filter((group) => ids.includes(group.id)) ?? [],
          pages?.sources ?? [],
          choices,
        )
        const expected = expectedFolderRoute(pages?.groups ?? [], selected, groups)
        requested.push({ target, name: workspace?.name ?? "Personal", expected })
        try {
          if (
            !session.canUseChoices() ||
            !groups.every(canWriteGroup) ||
            !isCurrentProjectFolderRoute(
              session.getSnapshot(),
              route,
              destinationFor,
              session.hasSavedProject,
            )
          )
            throw new Error("Folder choices or workspace availability changed.")
          const policy = session.policy(id)
          if (policy?.consentVersion === "desktop-project-sync-v1") {
            await addPendingProjects(
              port,
              target,
              groups,
              current,
              false,
              draft,
              targets,
              canWriteGroup,
            )
          } else {
            const status = await port.enable(
              projectSyncConsent(target, pages?.sources ?? [], selected, {
                ...singleWorkspaceChoices,
                ...choices,
              }),
            )
            if (!current()) return
            if (sameCloudPolicyVersion(session.policy(id), policy)) session.receive(status)
            if (!confirmsSavedWrite(session.policy(id), status, target, expected))
              throw new Error("Cloud did not confirm these folders.")
            session.clearCommittedChoices(
              singleWorkspaceChoices ? Object.keys(singleWorkspaceChoices) : ids,
              draft,
              targets,
            )
          }
          if (!current()) return
          if (id !== binding.destinationId)
            session.publish({ lastTeamSync: session.policy(id) ?? null })
        } catch {
          if (!current()) return
          needsReadback = true
        }
      }
      if (!current()) return
      let result = check()
      if (needsReadback || result.error) {
        await session.readBack()
        if (!current()) return
        result = check(result.savedRoutes)
      }
      savedRoutes = result.error ? result.savedRoutes : []
      if (result.error) return session.publish({ screen: "folders", error: result.error })
      if (keepReviewing?.()) return true
      return completeOnboarding()
    } finally {
      session.setInFlight(false)
      if (generation === session.generation())
        session.publish({
          busy: false,
          ...(session.getSnapshot().sync === starting ? { sync: { status: "idle" } } : {}),
        })
    }
  }

  return {
    continueWithSavedFolders,
    startOnboardingRoutes,
    addPendingProjects,
    reset: () => {
      savedRoutes = []
    },
  }
}

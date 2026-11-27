import type {
  CloudDestinationBinding,
  CloudOngoingConsent,
  CloudProjectChoices,
  CloudProjectGroup,
  CloudProjectSelection,
  CloudSourceSelection,
  CloudWorkspace,
} from "../lib/cloud"
import {
  cloudUploadStatusUnknown,
  isCloudBusy,
  teamFoldersToConfirm,
  type CloudViewSnapshot,
} from "./cloudSessionState"

const maxSyncSourceRoots = 100
export const maxSyncProjectPaths = 100
const maxSyncProjectBindings = 512

/** Match the native limits for a saved project policy. */
export function projectSyncSelectionExceedsLimit(projects: CloudProjectSelection[]) {
  const roots = new Set<string>()
  const paths = new Set<string>()
  const bindings = new Set<string>()
  for (const { sourceKind, sourcePath, projectPath } of projects) {
    roots.add(JSON.stringify([sourceKind, sourcePath]))
    paths.add(projectPath)
    bindings.add(JSON.stringify([sourceKind, sourcePath, projectPath]))
  }
  return (
    roots.size > maxSyncSourceRoots ||
    paths.size > maxSyncProjectPaths ||
    bindings.size > maxSyncProjectBindings
  )
}
export const projectSyncLimitMessage =
  "This selection includes too many folders and linked worktrees. Select fewer folders and try again."

export function folderStartError(error: unknown): string | undefined {
  if (isCloudBusy(error))
    return "Sync setup is busy. Your choices are still selected. Try again."
  const message = error instanceof Error ? error.message : error
  switch (message) {
    case projectSyncLimitMessage:
      return projectSyncLimitMessage
    case "Choose existing project directories without path aliases.":
    case "Cloud sources changed. Confirm sync again.":
    case "The project folders or session sources changed. Reload projects and confirm again.":
    case "Folder choices or workspace availability changed.":
      return "Some folders or session sources changed. Review the refreshed list, then try again."
    case "Cloud upload is unavailable. No source content was uploaded.":
      return "Cloud uploads are unavailable right now. Your choices are still selected. Try again."
    case "Cloud does not support the session formats in these folders.":
      return "Cloud doesn’t support the session formats in these folders. Choose different folders."
    case "Connect to Cloud before confirming sync.":
      return "The Cloud connection was interrupted. Reconnect to Cloud and try again."
  }
}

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
export function projectFolderRoutes(
  snapshot: CloudViewSnapshot,
  groups: CloudProjectGroup[],
  destinations: string[],
  destinationFor: (id: string) => string | undefined,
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
export function isCurrentProjectFolderRoute(
  snapshot: CloudViewSnapshot,
  { id, groups, workspace }: ProjectFolderRoute,
  destinationFor: (id: string) => string | undefined,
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
        projects.groups.some(
          (item) => item.id === group.id && item.confirmationKey === group.confirmationKey,
        ),
    )
  )
}

/** Consent covers exact source kind and path pairs. It excludes attachments. */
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

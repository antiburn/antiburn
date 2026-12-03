/** Pure destination checks. This policy cannot create grants or authorize content reads. */
import type { CloudWorkspace } from "./cloud"

/** Read the verified GitHub organization from an eligible Team workspace. */
function workspaceGithubIdentity(workspace: CloudWorkspace) {
  return workspace.kind === "team" && workspace.identities?.length === 1
    ? workspace.identities[0]
    : undefined
}

/** Compare the workspace and its linked organization without treating letter case as a change. */
export function workspaceGithubBinding(workspace: CloudWorkspace): string | undefined {
  const identity = workspaceGithubIdentity(workspace)
  if (identity)
    return JSON.stringify([workspace.id, identity.subject, identity.login.toLowerCase()])
}

/** Find the only eligible Team with an exact, case-insensitive GitHub organization match. */
export function matchingCloudTeam(
  githubOrganization: string | undefined,
  workspaces: readonly CloudWorkspace[] | undefined,
) {
  if (!githubOrganization) return
  const login = githubOrganization.toLowerCase()
  const matches = workspaces?.filter(
    (workspace) => workspaceGithubIdentity(workspace)?.login.toLowerCase() === login,
  )
  return matches?.length === 1 ? matches[0] : undefined
}

/** A deliberate team default belongs to one internal account, never the installation. */
export interface SavedTeamDefault {
  accountId: string
  teamId: string
}

/** Keep unknown membership separate from an empty team list or a required choice. */
export type CloudDestinationChoice =
  | { status: "unknown" | "missing_default"; destination: null }
  | { status: "choose"; destination: null; teams: CloudWorkspace[] }
  | { status: "ready"; destination: CloudWorkspace }

/** Resolve the future membership policy without fallback from a removed explicit default.
 * Current native setup remains personal-only and does not call this team policy.
 */
export function cloudDestinationChoice(
  accountId: string,
  memberships: CloudWorkspace[] | null,
  saved: SavedTeamDefault | null,
): CloudDestinationChoice {
  if (!accountId || memberships === null) return { status: "unknown", destination: null }
  const ids = new Set(memberships.map((workspace) => workspace.id))
  if (ids.size !== memberships.length || memberships.some((workspace) => !workspace.id)) {
    return { status: "unknown", destination: null }
  }
  const teams = memberships.filter((workspace) => workspace.kind === "team")
  const personal = memberships.filter((workspace) => workspace.kind === "personal")
  if (personal.length !== 1) return { status: "unknown", destination: null }
  if (saved?.accountId === accountId) {
    const destination = teams.find((workspace) => workspace.id === saved.teamId)
    return destination
      ? { status: "ready", destination }
      : { status: "missing_default", destination: null }
  }
  if (teams.length === 0) return { status: "ready", destination: personal[0]! }
  if (teams.length === 1) return { status: "ready", destination: teams[0]! }
  return { status: "choose", destination: null, teams }
}

/** Accept only the exact granted personal destination, never replace a requested team. */
export function personalCloudDestination(
  granted: CloudWorkspace | null,
  requestedId: string | null = null,
): CloudWorkspace | null {
  if (
    !granted ||
    granted.kind !== "personal" ||
    !granted.id ||
    (requestedId !== null && requestedId !== granted.id)
  )
    return null
  return granted
}

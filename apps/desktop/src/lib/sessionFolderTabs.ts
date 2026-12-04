/**
 * Pure view model for the Sessions tabs (Local, Personal, each Team).
 * A suggestion is not a choice. Callers get consent (Sync now) before they save.
 */
import { cloudUncapturedAgents, type CloudProjectGroup, type CloudWorkspace } from "./cloud"
import {
  environmentKey,
  NATIVE_ENVIRONMENT_KEY,
  sshHostKey,
  wslDistroKey,
} from "./presentation/localIdentity"
import type { LocalRepositoryItem } from "./types/repository"

/** The tab kinds. Local reads sessions on this Mac. The other kinds upload. */
type SessionsTabKind = "local" | "personal" | "team"

/**
 * One Sessions tab. A Personal or Team tab without `workspace` is a placeholder
 * for a signed-out user or a user without a team. The view shows a pitch there.
 */
export interface SessionsTab {
  /** Stable key: `local`, `personal`, `team`, or `team:<workspace id>`. */
  id: string
  kind: SessionsTabKind
  label: string
  workspace?: CloudWorkspace
}

/**
 * Build the tabs in display order: Local, Personal, then teams by name.
 * Personal and one Team tab always show, so a signed-out user sees what Cloud does.
 */
export function sessionsTabs(workspaces: readonly CloudWorkspace[] | undefined): SessionsTab[] {
  const personal = workspaces?.find((workspace) => workspace.kind === "personal")
  const teams = (workspaces ?? [])
    .filter((workspace) => workspace.kind === "team")
    .sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: "base" }))
  return [
    { id: "local", kind: "local", label: "Local" },
    {
      id: "personal",
      kind: "personal",
      label: "Personal",
      ...(personal && { workspace: personal }),
    },
    ...(teams.length
      ? teams.map((workspace): SessionsTab => ({
          id: `team:${workspace.id}`,
          kind: "team",
          label: `Team · ${workspace.name}`,
          workspace,
        }))
      : [{ id: "team", kind: "team" as const, label: "Team" }]),
  ]
}

/** One folder row on a tab. Display data only. It carries no permission. */
interface SessionFolderEntry {
  /** Stable row key across reads. */
  key: string
  name: string
  path: string
  /** Cloud discovery group ID, when discovery found this folder. */
  groupId?: string
  sessionCount: number | null
  worktreeCount: number
  /** Known worktree and clone paths, without `path`. Empty when only a count is known. */
  worktreePaths: readonly string[]
  githubOrganization?: string
  isRepository: boolean
  wslDistro?: string
  /** Local: no clone is on this Mac. Cloud: discovery did not find this saved folder. */
  missing: boolean
  /** Local scanning is on for some clones of this repository, not all. */
  partlyScanned: boolean
  /** Other saved destinations (workspace IDs) for this folder. Cloud tabs only. */
  otherDestinations: readonly string[]
  /** The user added or moved this folder here, but has not confirmed it with Sync now. */
  staged: boolean
  canOpen: boolean
}

/**
 * Why a folder cannot sync to Cloud. Each reason maps to one short line.
 * `check_failed` is the only reason that the user can retry.
 */
export type CantSyncReason =
  | { kind: "agents"; agents: readonly string[] }
  | { kind: "wsl"; distro: string }
  /** `hostId` is the remote host ID from the environment key, not a display name. */
  | { kind: "ssh"; hostId: string }
  /** The group has no environment, or one that is not native, WSL or SSH. */
  | { kind: "unknown_environment" }
  | { kind: "check_failed" }
  | { kind: "no_eligible_sessions" }

/** One row in the "Can't sync" list. */
interface CantSyncEntry {
  entry: SessionFolderEntry
  reason: CantSyncReason
}

/** The three lists on one tab. */
export interface SessionsTabFolders {
  /** Watching (Local) or Syncing (Cloud), including staged folders. */
  chosen: SessionFolderEntry[]
  suggested: SessionFolderEntry[]
  /** Empty on Local, and empty until folder discovery finishes. */
  cantSync: CantSyncEntry[]
}

/** A saved Cloud rule for one destination. */
interface SavedSessionFolder {
  path: string
  destination: string
}

/** Everything the model reads. Callers take these from SourcesSession and CloudSession. */
export interface SessionFolderSources {
  local: readonly LocalRepositoryItem[]
  groups: readonly CloudProjectGroup[]
  /** Saved destinations for a group, as `CloudSession.settingsFolderDestinations` gives them. */
  destinations: (groupId: string) => readonly string[]
  /** Saved rules for all destinations. A rule that matches no group shows as a missing folder. */
  savedFolders: readonly SavedSessionFolder[]
  /**
   * Staged adds and moves: group ID to the one destination workspace ID that the folder
   * will sync to after Sync now. A folder syncs to one destination, so a staged entry
   * for a folder saved elsewhere is a move.
   */
  staged: ReadonlyMap<string, string>
  includeNonRepoFolders: boolean
  /** True when Cloud discovery finished without an error. Can't-sync reasons need it. */
  discoveryComplete: boolean
  /** The signed-in GitHub login. Personal suggests folders from this owner. */
  login?: string
}

const byCountThenName = (a: SessionFolderEntry, b: SessionFolderEntry) =>
  (b.sessionCount ?? 0) - (a.sessionCount ?? 0) ||
  a.name.localeCompare(b.name, undefined, { sensitivity: "base" })

const folderName = (path: string) => path.split(/[\\/]/).filter(Boolean).pop() ?? path

/** Turn a lowercase WSL distribution key into a display name. */
type DistroLabel = (key: string) => string

/** Use the original capitalization from local clones. Fall back to the key. */
function distroLabels(local: readonly LocalRepositoryItem[]): DistroLabel {
  const names = new Map<string, string>()
  for (const { wslDistro } of local) {
    const key = wslDistro && wslDistroKey(environmentKey(wslDistro))
    if (key && wslDistro) names.set(key, wslDistro.trim())
  }
  return (key) => names.get(key) ?? key
}

const sameOwner = (a: string | undefined, b: string | undefined) =>
  !!a && !!b && a.toLowerCase() === b.toLowerCase()

function groupEntry(
  group: CloudProjectGroup,
  otherDestinations: readonly string[],
  staged: boolean,
  distroLabel: DistroLabel,
): SessionFolderEntry {
  const distro = wslDistroKey(group.environment)
  return {
    key: `cloud:${group.id}`,
    name: group.name,
    path: group.path,
    groupId: group.id,
    sessionCount: group.sessionCount,
    worktreeCount: group.worktreeCount,
    worktreePaths: group.memberPaths.filter((path) => path !== group.path),
    ...(group.githubOrganization && { githubOrganization: group.githubOrganization }),
    isRepository: group.isRepository !== false,
    ...(distro && { wslDistro: distroLabel(distro) }),
    // Discovery no longer finds a retained missing group, so Open has no folder.
    missing: !!group.discoveryMissing,
    partlyScanned: false,
    otherDestinations,
    staged,
    canOpen: !group.discoveryMissing && !!group.canOpen,
  }
}

/** True when the group is on this Mac, not in WSL or over SSH. An unknown environment is not native. */
const nativeGroup = (group: CloudProjectGroup) => group.environment === NATIVE_ENVIRONMENT_KEY

/**
 * True when a non-native environment or an unfinished check blocks the group, whatever
 * its agents. Cloud captures only native folders. A blocked group always gets a
 * can't-sync reason.
 */
function blockedGroup(group: CloudProjectGroup) {
  return !nativeGroup(group) || !!group.discoveryStale || group.groupingComplete === false
}

/** True when discovery verified that Cloud can capture this group now. */
function cloudGroupEligible(group: CloudProjectGroup) {
  return !!group.captureSupported && !blockedGroup(group)
}

/**
 * Give the most specific reason why an ineligible group cannot sync.
 * Without `distroLabel`, a WSL reason names the lowercase distribution key.
 */
export function cantSyncReason(
  group: CloudProjectGroup,
  distroLabel: DistroLabel = (key) => key,
): CantSyncReason {
  const distro = wslDistroKey(group.environment)
  if (distro) return { kind: "wsl", distro: distroLabel(distro) }
  // Discovery never finishes the check for an SSH folder, so a retry cannot help.
  const hostId = sshHostKey(group.environment)
  if (hostId) return { kind: "ssh", hostId }
  // Cloud captures only native folders, so an unknown environment blocks the group.
  if (!nativeGroup(group)) return { kind: "unknown_environment" }
  if (group.discoveryStale || group.groupingComplete === false) return { kind: "check_failed" }
  const agents = cloudUncapturedAgents(group)
  if (agents) return { kind: "agents", agents }
  return { kind: "no_eligible_sessions" }
}

/**
 * Give clones of one repository in one environment the same row key. Clones at
 * different roots share the key. Folders with no repository identity keep their root.
 */
function localRowKey(item: LocalRepositoryItem) {
  const environment = environmentKey(item.wslDistro)
  if (item.isRepository !== false && item.fullName)
    return `repo:${environment}:${item.fullName.toLowerCase()}`
  return item.repoRoot ? `folder:${environment}:${item.repoRoot}` : `local:${item.key}`
}

/**
 * Count each clone root once, with its largest count, then add the counts of
 * separate clones. Items at one root describe the same clone.
 */
function sumPerRoot(
  items: readonly LocalRepositoryItem[],
  count: (item: LocalRepositoryItem) => number | null | undefined,
): number | null {
  const byRoot = new Map<string, number>()
  for (const item of items) {
    const value = count(item)
    if (value == null) continue
    const root = item.repoRoot ?? item.key
    byRoot.set(root, Math.max(byRoot.get(root) ?? 0, value))
  }
  // Keep an unknown count unknown. Zero means that the count is known.
  return byRoot.size ? [...byRoot.values()].reduce((sum, value) => sum + value, 0) : null
}

/** Merge local clones by repository identity, so one repository is one row. */
function localTab(sources: SessionFolderSources): SessionsTabFolders {
  // Local rows with a group are native. Ignore WSL and SSH groups at the same path.
  // A repository-wide group lists its other clones in memberPaths. When groups share a path,
  // a found group wins over a missing group, then an exact path wins over a member path, then
  // a repository-wide group, then the lower ID. So the match does not change with the order
  // of discovery pages, and a row never takes a missing group while a found group covers it.
  const groupOrder = sources.groups
    .filter(nativeGroup)
    .sort(
      (a, b) =>
        Number(!!b.repositoryWide) - Number(!!a.repositoryWide) || a.id.localeCompare(b.id),
    )
  const matchRank = (group: CloudProjectGroup, path: string) =>
    (group.discoveryMissing ? 2 : 0) + (path === group.path ? 0 : 1)
  const groupByPath = new Map<string, CloudProjectGroup>()
  const rankByPath = new Map<string, number>()
  for (const group of groupOrder)
    for (const path of [group.path, ...group.memberPaths]) {
      const rank = matchRank(group, path)
      if (rank >= (rankByPath.get(path) ?? Infinity)) continue
      rankByPath.set(path, rank)
      groupByPath.set(path, group)
    }
  const rows = new Map<string, LocalRepositoryItem[]>()
  for (const item of sources.local) {
    if (!sources.includeNonRepoFolders && item.isRepository === false) continue
    const key = localRowKey(item)
    const row = rows.get(key)
    if (row) row.push(item)
    else rows.set(key, [item])
  }
  const chosen: SessionFolderEntry[] = []
  const suggested: SessionFolderEntry[] = []
  for (const [key, items] of rows) {
    const first = items[0]!
    // Treat a blank WSL name as native, as environmentKey does.
    const distro = first.wslDistro?.trim()
    const present = items.filter((item) => item.status !== "not_cloned")
    const scanning = present.filter((item) => item.enabled)
    // Show a scanned clone first, then any present clone.
    const main = scanning[0] ?? present[0] ?? first
    // A missing repository can have no known path. Its path is then empty on purpose:
    // the row key identifies the row, and the row offers no path action.
    const path = main.repoRoot ?? main.suspectedPath ?? ""
    const roots = [
      ...new Set([path, ...present.flatMap((item) => item.repoRoot ?? [])].filter(Boolean)),
    ]
    const groups = distro ? [] : roots.flatMap((root) => groupByPath.get(root) ?? [])
    // The row acts on the shown clone, so it takes only that clone's Cloud group.
    const group = distro ? undefined : groupByPath.get(path)
    const otherPaths = [...roots, ...groups.flatMap((match) => match.memberPaths)]
    const entry: SessionFolderEntry = {
      key,
      name: first.repoName || first.fullName || folderName(path),
      path,
      ...(group && { groupId: group.id }),
      sessionCount: sumPerRoot(items, (item) => item.sessionCount),
      worktreeCount: sumPerRoot(items, (item) => item.worktreeCount) ?? 0,
      worktreePaths: [...new Set(otherPaths)].filter((other) => other !== path),
      isRepository: first.isRepository !== false,
      ...(distro && { wslDistro: distro }),
      missing: present.length === 0,
      partlyScanned: scanning.length > 0 && scanning.length < present.length,
      otherDestinations: [],
      staged: false,
      // A blocked clone can have no known path. Open needs a path on this Mac.
      canOpen: main.status !== "not_cloned" && path !== "" && !distro,
    }
    // A missing repository that the user turned off is neither watched nor suggested.
    if (entry.missing && !items.some((item) => item.enabled)) continue
    if (entry.missing || scanning.length > 0) chosen.push(entry)
    else suggested.push(entry)
  }
  return {
    chosen: chosen.sort(byCountThenName),
    suggested: suggested.sort(byCountThenName),
    cantSync: [],
  }
}

/** Team suggests its GitHub organization. Personal suggests the login and folders with no owner. */
function suggests(tab: SessionsTab, group: CloudProjectGroup, login: string | undefined) {
  if (tab.kind === "team")
    return sameOwner(group.githubOrganization, tab.workspace?.githubOrganization?.login)
  return !group.githubOrganization || sameOwner(group.githubOrganization, login)
}

/** False when the group has a GitHub owner other than the tab's owner. */
function ownerFits(tab: SessionsTab, group: CloudProjectGroup, login: string | undefined) {
  const owner = tab.kind === "team" ? tab.workspace?.githubOrganization?.login : login
  return !group.githubOrganization || sameOwner(group.githubOrganization, owner)
}

/** A row for a saved rule that no shown group covers. `found` is true when discovery found the path. */
function ruleEntry(rule: SavedSessionFolder, found: boolean): SessionFolderEntry {
  return {
    key: `saved:${rule.destination}:${rule.path}`,
    name: folderName(rule.path),
    path: rule.path,
    sessionCount: null,
    worktreeCount: 0,
    worktreePaths: [],
    isRepository: true,
    missing: !found,
    partlyScanned: false,
    otherDestinations: [],
    staged: false,
    canOpen: found,
  }
}

function cloudTab(tab: SessionsTab, sources: SessionFolderSources): SessionsTabFolders {
  const destination = tab.workspace?.id
  if (!destination) return { chosen: [], suggested: [], cantSync: [] }
  const chosen: SessionFolderEntry[] = []
  const suggested: SessionFolderEntry[] = []
  const cantSync: CantSyncEntry[] = []
  // Paths that a row on this tab covers, and paths that discovery found.
  const coveredPaths = new Set<string>()
  const foundPaths = new Set<string>()
  // Saved rule destinations by exact path, for all destinations.
  const ruleDestinations = new Map<string, string[]>()
  for (const rule of sources.savedFolders)
    ruleDestinations.set(rule.path, [
      ...(ruleDestinations.get(rule.path) ?? []),
      rule.destination,
    ])
  const distroLabel = distroLabels(sources.local)
  for (const group of sources.groups) {
    // A saved rule at one of a native group's paths also counts as saved. A repository-wide
    // group is saved only by its ID, so one clone rule does not save the whole group. Its
    // clone rules still stop a suggestion, because those clones already sync.
    const paths = nativeGroup(group) ? [group.path, ...group.memberPaths] : []
    const ruleSaved = paths.flatMap((path) => ruleDestinations.get(path) ?? [])
    const idSaved = sources.destinations(group.id)
    const saved = [...new Set([...idSaved, ...(group.repositoryWide ? [] : ruleSaved)])]
    const stagedTo = sources.staged.get(group.id)
    const savedHere = saved.includes(destination)
    // Saved rules apply only to native folders, so a WSL or SSH group does not cover a rule.
    // The rules of a normal group are part of `saved`, so the group decides their row. A clone
    // rule in a repository-wide group gets its own row unless the group row shows here.
    // A staged move away hides the row here. A staged add or move to here shows it.
    // A staged move away also hides the clone rules of a repository-wide group.
    const movingAway = stagedTo !== undefined && stagedTo !== destination
    for (const path of paths) {
      // Discovery no longer finds a retained missing group, so its paths are not found.
      if (!group.discoveryMissing) foundPaths.add(path)
      if (!group.repositoryWide || movingAway) coveredPaths.add(path)
    }
    if ((savedHere && !movingAway) || stagedTo === destination) {
      // After Sync now, a staged folder syncs only to its staged destination.
      const others = stagedTo === undefined ? saved.filter((id) => id !== destination) : []
      // A staged row is pending when it is new here or when Sync now drops other destinations.
      const pending = stagedTo === destination && (!savedHere || saved.length > 1)
      chosen.push(groupEntry(group, others, pending, distroLabel))
      for (const path of paths) coveredPaths.add(path)
      continue
    }
    // A missing group that nobody saved is not a suggestion and has no real can't-sync reason.
    if (saved.length || ruleSaved.length || stagedTo !== undefined || group.discoveryMissing)
      continue
    // Keep blocked groups. Their Git check can fail, and they need a can't-sync reason.
    if (!sources.includeNonRepoFolders && group.isRepository === false && !blockedGroup(group))
      continue
    if (cloudGroupEligible(group)) {
      if (suggests(tab, group, sources.login))
        suggested.push(groupEntry(group, [], false, distroLabel))
    } else if (
      sources.discoveryComplete &&
      // Hide only a known zero. A blocked folder with an unknown count still needs its reason.
      group.sessionCount !== 0 &&
      ownerFits(tab, group, sources.login)
    ) {
      cantSync.push({
        entry: groupEntry(group, [], false, distroLabel),
        reason: cantSyncReason(group, distroLabel),
      })
    }
  }
  // Discovery loads in pages. Wait for it to finish before a saved rule shows as missing.
  for (const rule of sources.discoveryComplete ? sources.savedFolders : []) {
    if (rule.destination !== destination || coveredPaths.has(rule.path)) continue
    coveredPaths.add(rule.path)
    chosen.push(ruleEntry(rule, foundPaths.has(rule.path)))
  }
  return {
    chosen: chosen.sort(byCountThenName),
    suggested: suggested.sort(byCountThenName),
    cantSync: cantSync.sort((a, b) => byCountThenName(a.entry, b.entry)),
  }
}

/**
 * Sort every folder for one tab into chosen, suggested, and can't-sync lists.
 * The Sessions tabs in Settings and the Cloud onboarding folder step use this model.
 * Later PRs in this stack connect those views.
 */
export function sessionsTabFolders(
  tab: SessionsTab,
  sources: SessionFolderSources,
): SessionsTabFolders {
  return tab.kind === "local" ? localTab(sources) : cloudTab(tab, sources)
}

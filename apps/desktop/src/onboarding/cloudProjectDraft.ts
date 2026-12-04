import {
  cloudProjectChoices,
  type CloudOngoingStatus,
  type CloudProjectChoices,
  type CloudProjectGroup,
  type CloudWorkspace,
  type DesktopCloudProjectGroup,
} from "../lib/cloud"
import { matchingCloudTeam, workspaceGithubBinding } from "../lib/cloudDestination"
import { sortOnboardingProjectGroups } from "./CloudOnboardingFolders"
import { startProjectScan, type ProjectPages } from "./cloudProjectPages"
import {
  cloudUploadStatusUnknown,
  displayedProjectConfirmationKey,
  hasSavedProjectPermission,
  hasRecordedFolderChoice,
  projectConfirmationKey,
  projectConfirmationMayBeIncomplete,
  projectSelectionKey,
  savedProjectPolicies,
  selectedProjects,
  supportedProjectSelections,
  teamFoldersToConfirm,
  type CloudViewSnapshot,
} from "./cloudSessionState"

type Projects = NonNullable<CloudViewSnapshot["projects"]>

type TeamSuggestion = {
  kind: "suggested" | "suspended"
  binding: string
  workspaceBinding: string
}

type DiscoveryChoice = { kind: "manual"; binding: string } | TeamSuggestion

export type ProjectPublishState =
  "provisional" | "preview" | "refreshing" | "paging" | "paused" | "paused-after-error"

interface ProjectDraftObserver {
  getSnapshot: () => CloudViewSnapshot
  hasSavedProject: (id: string) => boolean
  viewProjects: (
    pages: ProjectPages,
    provisional: boolean,
    paused: boolean,
  ) => { groups: CloudProjectGroup[]; hasMore: boolean }
  replaceProjects: (projects: Projects, invalidateConfirmation: boolean) => void
  requireDestination: boolean
  sortNewGroups: boolean
  suggestTeams: () => boolean
}

/** Own folder evidence, local choices, and their confirmation keys. Only the session saves consent. */
export class CloudProjectDraft {
  /** The session reads these values for writes. Only this draft changes them. */
  pages: ProjectPages | undefined
  choices: Record<string, boolean> = {}
  targets: Record<string, string> = {}
  confirmedChoices: CloudProjectChoices = {}
  needsChoiceReview = false
  private discoveryChoices = new Map<string, DiscoveryChoice>()
  private readonly observer: ProjectDraftObserver

  constructor(observer: ProjectDraftObserver) {
    this.observer = observer
  }

  /** Drop discovery-bound choices when the source scope or setup changes. */
  clearDiscovery() {
    for (const id of this.discoveryChoices.keys()) {
      delete this.choices[id]
      delete this.targets[id]
    }
    this.discoveryChoices.clear()
  }

  /** Drop saved evidence and remaining choices after the session clears discovery. */
  reset() {
    this.pages = undefined
    this.choices = {}
    this.targets = {}
    this.confirmedChoices = {}
    this.needsChoiceReview = false
  }

  /** Remove suggestions covered by a saved choice. The session publishes both updates together. */
  receivePolicy(status: CloudOngoingStatus, personal: boolean) {
    if (personal) {
      this.confirmedChoices = status.projectChoices ?? {}
      this.needsChoiceReview =
        status.consentVersion === "desktop-project-sync-v1" &&
        Object.keys(this.confirmedChoices).length === 0
    }
    const projects = this.observer.getSnapshot().projects
    if (!projects) return
    const superseded = projects.groups.filter((group) =>
      hasRecordedFolderChoice(status.projectChoices, group),
    )
    let cleared = false
    for (const { id } of superseded) {
      const suggestion = this.discoveryChoices.get(id)
      if (!suggestion || suggestion.kind === "manual") continue
      if (!cleared) {
        this.choices = { ...this.choices }
        this.targets = { ...this.targets }
      }
      this.clearSuggestion(id, suggestion, false)
      cleared = true
    }
    if (!cleared && (!personal || !projects.loaded || projects.loading)) return
    const choices = this.viewChoices(projects.groups, projects.workspaces)
    return {
      ...projects,
      choices,
      targets: this.targets,
      suggestedProjectIds: this.suggestedProjectIds,
      selectionKey: this.selectionKey(projects.groups, choices),
      needsChoiceReview: this.needsChoiceReview,
    }
  }

  private viewChoices(groups: CloudProjectGroup[], workspaces?: readonly CloudWorkspace[]) {
    const defaultSelection =
      !this.observer.requireDestination &&
      !this.needsChoiceReview &&
      (workspaces?.length ?? 0) <= 1 &&
      Object.keys(this.observer.getSnapshot().teamStatuses ?? {}).length === 0
    return cloudProjectChoices(groups, this.confirmedChoices, this.choices, defaultSelection)
  }

  /** Resolve a group against the current source evidence. */
  supportedSelections(group: DesktopCloudProjectGroup) {
    return supportedProjectSelections(group, this.pages?.sources ?? [])
  }

  /** Return exact folder selections for the requested choices. */
  selected(choices: CloudProjectChoices) {
    return selectedProjects(
      this.pages?.groups.filter(({ id }) => Object.hasOwn(choices, id)) ?? [],
      this.pages?.sources ?? [],
      choices,
    )
  }

  /** Bind a view to its exact folder choices and available workspaces. */
  selectionKey(
    groups: CloudProjectGroup[],
    choices: CloudProjectChoices,
    workspaces = this.observer.getSnapshot().projects?.workspaces,
  ) {
    return projectSelectionKey(
      groups,
      choices,
      this.selected(choices),
      this.targets,
      workspaces,
    )
  }

  /** Bind a staged choice to the supported members of a group. */
  confirmationKey(group: DesktopCloudProjectGroup) {
    return projectConfirmationKey(group, this.supportedSelections(group))
  }

  /** Display account-bound folders. Paused scans can suggest only freshly checked rows. */
  publishGroups(
    pages: ProjectPages,
    workspaces: readonly CloudWorkspace[] | undefined,
    state?: ProjectPublishState,
  ) {
    const provisional = state === "provisional"
    const preview = state === "preview"
    if (preview) this.pages = startProjectScan(pages)
    else if (!provisional) this.pages = pages
    const { groups: discovered, hasMore } = this.observer.viewProjects(
      pages,
      provisional,
      state === "paused" || state === "paused-after-error",
    )
    const snapshot = this.observer.getSnapshot()
    const incompleteRead = state !== undefined || hasMore || pages.partial
    const prior = snapshot.projects
    const canKeepOnboardingChoice =
      this.observer.sortNewGroups && !provisional && !prior?.scopeInvalid
    const current = new Map(discovered.map((group) => [group.id, group]))
    const discoveredPaths = new Set(discovered.flatMap((group) => group.memberPaths))
    const savedPolicies = savedProjectPolicies(snapshot)
    const retained = (prior?.groups ?? []).flatMap((previous) => {
      if (!previous.captureSupported && !previous.previouslyEligible) return []
      const next = current.get(previous.id)
      const missingMembers = previous.memberPaths.some(
        (path) => !next?.memberPaths.includes(path),
      )
      const proofIncomplete =
        incompleteRead &&
        canKeepOnboardingChoice &&
        previous.confirmation &&
        next?.confirmation &&
        displayedProjectConfirmationKey(next) !== displayedProjectConfirmationKey(previous) &&
        projectConfirmationMayBeIncomplete(next.confirmation, previous.confirmation)
      const retainedRow = previous.discoveryMissing ? next : previous
      // Retained paths and keys describe the row the user saw. They cannot grant sync.
      if (
        retainedRow &&
        ((incompleteRead && (!next?.captureSupported || missingMembers || proofIncomplete)) ||
          next?.groupingComplete === false)
      ) {
        current.delete(previous.id)
        return [
          {
            ...retainedRow,
            captureSupported: false,
            discoveryStale: true,
            previouslyEligible: true,
            confirmationPending: canKeepOnboardingChoice && !!retainedRow.confirmation,
          },
        ]
      }
      if (!next) {
        if (!this.observer.sortNewGroups || prior?.scopeInvalid) return []
        const regrouped = previous.memberPaths.some((path) => discoveredPaths.has(path))
        if (
          regrouped &&
          !savedPolicies.some((policy) => hasSavedProjectPermission(previous, policy, true))
        )
          return []
        const missing: CloudProjectGroup = {
          ...previous,
          captureSupported: false,
          discoveryStale: false,
          discoveryMissing: true,
          previouslyEligible: true,
        }
        delete missing.confirmationPending
        delete missing.confirmation
        return [missing]
      }
      if (previous.destinationNeedsReview) next.destinationNeedsReview = true
      current.delete(previous.id)
      return [
        incompleteRead
          ? {
              ...next,
              sessionCount: previous.sessionCount ?? next.sessionCount,
              worktreeCount: Math.max(previous.worktreeCount, next.worktreeCount),
              ...((previous.cloneCount !== undefined || next.cloneCount !== undefined) && {
                cloneCount: Math.max(previous.cloneCount ?? 0, next.cloneCount ?? 0),
              }),
            }
          : next,
      ]
    })
    const retainedPaths = new Set(
      retained.flatMap((group) => (group.discoveryStale ? group.memberPaths : [])),
    )
    const newGroups = [...current.values()].filter(
      (group) => !group.memberPaths.some((path) => retainedPaths.has(path)),
    )
    const groups = [
      ...retained,
      ...(this.observer.sortNewGroups ? sortOnboardingProjectGroups(newGroups) : newGroups),
    ]
    this.choices = { ...this.choices }
    this.targets = { ...this.targets }
    if (!provisional && !preview) {
      const groupsById = new Map(groups.map((group) => [group.id, group]))
      for (const [id, choice] of this.discoveryChoices) {
        if (choice.kind !== "manual") continue
        const group = groupsById.get(id)
        if (group?.discoveryStale || (!group && incompleteRead)) continue
        if (group?.captureSupported && displayedProjectConfirmationKey(group) === choice.binding)
          continue
        this.discoveryChoices.delete(id)
        delete this.targets[id]
        if (group) {
          this.choices[id] = false
          if (group.captureSupported) group.destinationNeedsReview = true
        } else delete this.choices[id]
      }
    }
    if (this.observer.suggestTeams())
      this.updateTeamSuggestions(groups, workspaces, snapshot, {
        canSuggest: state === "paused" || !incompleteRead,
        scopeVerified: !provisional && !preview,
        incompleteRead,
      })
    const choices = provisional
      ? Object.fromEntries(groups.map(({ id }) => [id, this.choices[id] ?? false]))
      : this.viewChoices(groups, workspaces)
    const selectionKey = provisional ? "" : this.selectionKey(groups, choices, workspaces ?? [])
    this.observer.replaceProjects(
      {
        groups,
        choices,
        workspaces,
        targets: this.targets,
        loaded: !provisional && !preview,
        loading: provisional || preview,
        preview,
        suggestedProjectIds: this.suggestedProjectIds,
        retrying: state === "refreshing",
        paging:
          state === "paging" || (state === "refreshing" && hasMore) ? "pending" : undefined,
        partial: pages.partial,
        hasMore: state === "paging" || hasMore,
        scopeInvalid: provisional && !!snapshot.projects?.scopeInvalid,
        needsChoiceReview: this.needsChoiceReview,
        error: null,
        selectionKey,
      },
      snapshot.projects?.selectionKey !== selectionKey,
    )
  }

  private get suggestedProjectIds() {
    const ids = new Set<string>()
    for (const [id, choice] of this.discoveryChoices) {
      if (choice.kind === "suggested") ids.add(id)
    }
    return ids
  }

  /** Remove an active suggestion from the upload draft. Keep its proof if the scan is incomplete. */
  private clearSuggestion(id: string, choice: TeamSuggestion, suspend: boolean) {
    delete this.choices[id]
    delete this.targets[id]
    if (suspend) this.discoveryChoices.set(id, { ...choice, kind: "suspended" })
    else this.discoveryChoices.delete(id)
  }

  /** Check active suggestions on every read. Add suggestions only after a pause or completion. */
  private updateTeamSuggestions(
    groups: CloudProjectGroup[],
    workspaces: readonly CloudWorkspace[] | undefined,
    snapshot: CloudViewSnapshot,
    {
      canSuggest,
      scopeVerified,
      incompleteRead,
    }: { canSuggest: boolean; scopeVerified: boolean; incompleteRead: boolean },
  ) {
    const previousSuggestions = new Map<string, TeamSuggestion>()
    for (const [id, choice] of this.discoveryChoices) {
      if (choice.kind !== "manual") previousSuggestions.set(id, choice)
    }
    const savedChoices = [
      this.confirmedChoices,
      ...Object.values(snapshot.teamStatuses ?? {}).map(
        (policy) => policy.projectChoices ?? {},
      ),
    ]
    for (const group of groups) {
      const team = matchingCloudTeam(group.githubOrganization, workspaces)
      const eligible =
        scopeVerified &&
        group.captureSupported &&
        group.groupingComplete &&
        !group.discoveryStale &&
        !group.confirmationPending
      const binding = eligible ? group.confirmationKey : undefined
      const workspaceBinding = team && workspaceGithubBinding(team)
      const previous = previousSuggestions.get(group.id)
      if (previous) {
        previousSuggestions.delete(group.id)
        this.clearSuggestion(group.id, previous, !binding)
        if (!binding) continue
        if (workspaceBinding !== previous.workspaceBinding || previous.binding !== binding) {
          this.choices[group.id] = false
          continue
        }
        if (!canSuggest && previous.kind === "suspended") {
          this.discoveryChoices.set(group.id, previous)
          continue
        }
      }
      if (
        (!canSuggest && !previous) ||
        !team ||
        !workspaceBinding ||
        !binding ||
        this.needsChoiceReview ||
        cloudUploadStatusUnknown(snapshot.ongoing) ||
        this.observer.hasSavedProject(group.id) ||
        Object.hasOwn(this.choices, group.id) ||
        savedChoices.some((saved) => hasRecordedFolderChoice(saved, group)) ||
        !!teamFoldersToConfirm(snapshot, team.id)
      )
        continue
      this.choices[group.id] = true
      this.targets[group.id] = team.id
      this.discoveryChoices.set(group.id, { kind: "suggested", binding, workspaceBinding })
    }
    for (const [id, previous] of previousSuggestions)
      this.clearSuggestion(id, previous, incompleteRead)
  }

  /** Require review when a staged folder no longer matches the displayed evidence. */
  get selectionNeedsReview() {
    const projects = this.observer.getSnapshot().projects
    return Object.keys(this.targets).some((id) => {
      if (!projects?.choices[id] || this.observer.hasSavedProject(id)) return false
      const group = projects.groups.find((item) => item.id === id)
      const staged = this.discoveryChoices.get(id)
      const team = matchingCloudTeam(group?.githubOrganization, projects?.workspaces)
      return (
        !group?.captureSupported ||
        group.discoveryStale ||
        group.confirmationPending ||
        !staged ||
        displayedProjectConfirmationKey(group) !== staged.binding ||
        (staged.kind === "suggested" &&
          (!team || workspaceGithubBinding(team) !== staged.workspaceBinding))
      )
    })
  }

  /** Stage an allowed choice. The session checks account and destination access first. */
  select(projects: Projects, id: string, selected: boolean, target?: string, settings = false) {
    const group = projects.groups.find((item) => item.id === id)
    const groups = group?.destinationNeedsReview
      ? projects.groups.map((row) =>
          row === group ? { ...row, destinationNeedsReview: false } : row,
        )
      : projects.groups
    let binding: string | undefined
    if (settings) {
      const staged = this.discoveryChoices.get(id)
      if (staged?.kind !== "suspended") binding = staged?.binding
    } else if (selected && target) {
      binding = displayedProjectConfirmationKey(group)
    }
    if (binding) this.discoveryChoices.set(id, { kind: "manual", binding })
    else this.discoveryChoices.delete(id)
    this.targets = { ...this.targets }
    delete this.targets[id]
    if (selected && target) this.targets[id] = target
    this.choices = { ...this.choices, [id]: selected }
    const choices = { ...projects.choices, [id]: selected }
    this.observer.replaceProjects(
      {
        ...projects,
        groups,
        choices,
        targets: this.targets,
        suggestedProjectIds: this.suggestedProjectIds,
        selectionKey: this.selectionKey(groups, choices),
      },
      true,
    )
  }

  /** Clear only choices submitted by this operation. Keep later edits staged. */
  clearCommitted(
    ids: string[],
    draft: CloudProjectChoices,
    submittedTargets: Readonly<Record<string, string>>,
  ) {
    const projects = this.observer.getSnapshot().projects
    if (!projects) return
    const choicesDraft = { ...this.choices }
    const targets = { ...this.targets }
    let changed = false
    for (const id of ids) {
      if (
        !(id in choicesDraft) ||
        choicesDraft[id] !== draft[id] ||
        targets[id] !== submittedTargets[id]
      )
        continue
      delete choicesDraft[id]
      delete targets[id]
      this.discoveryChoices.delete(id)
      changed = true
    }
    if (!changed) return
    this.choices = choicesDraft
    this.targets = targets
    const choices = this.viewChoices(projects.groups, projects.workspaces)
    this.observer.replaceProjects(
      {
        ...projects,
        choices,
        targets,
        suggestedProjectIds: this.suggestedProjectIds,
        selectionKey: this.selectionKey(projects.groups, choices),
      },
      true,
    )
  }
}

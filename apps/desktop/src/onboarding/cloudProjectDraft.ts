import {
  cloudProjectChoices,
  type CloudOngoingStatus,
  type CloudProjectChoices,
  type CloudProjectGroup,
  type CloudWorkspace,
  type DesktopCloudProjectGroup,
} from "../lib/cloud"
import { matchingCloudTeam, sortOnboardingProjectGroups } from "./CloudOnboardingFolders"
import { startProjectScan, type ProjectPages } from "./cloudProjectPages"
import {
  cloudUploadStatusUnknown,
  displayedProjectConfirmationKey,
  hasSavedProjectPermission,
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
  private discoveryChoices = new Map<string, string>()
  private suggestedProjectIds = new Set<string>()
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
    for (const id of this.suggestedProjectIds) {
      delete this.choices[id]
      delete this.targets[id]
    }
    this.suggestedProjectIds = new Set()
  }

  /** Drop saved evidence and remaining choices after the session clears discovery. */
  reset() {
    this.pages = undefined
    this.choices = {}
    this.targets = {}
    this.confirmedChoices = {}
    this.needsChoiceReview = false
  }

  /** Merge the current Personal policy into the local choices. The session publishes the policy. */
  receivePolicy(status: CloudOngoingStatus) {
    this.confirmedChoices = status.projectChoices ?? {}
    this.needsChoiceReview =
      status.consentVersion === "desktop-project-sync-v1" &&
      Object.keys(this.confirmedChoices).length === 0
    const projects = this.observer.getSnapshot().projects
    if (!projects?.loaded || projects.loading) return
    const choices = this.viewChoices(projects.groups, projects.workspaces)
    return {
      ...projects,
      choices,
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

  /** Display account-bound folder evidence. Desktop checks additions before saving. */
  publishGroups(
    pages: ProjectPages,
    workspaces: readonly CloudWorkspace[] | undefined,
    state?: "provisional" | "preview" | "refreshing" | "paging" | "paused",
  ) {
    const provisional = state === "provisional"
    const preview = state === "preview"
    if (preview) this.pages = startProjectScan(pages)
    else if (!provisional) this.pages = pages
    const { groups: discovered, hasMore } = this.observer.viewProjects(
      pages,
      provisional,
      state === "paused",
    )
    const snapshot = this.observer.getSnapshot()
    const incompleteRead = state !== undefined || hasMore || pages.partial
    const prior = snapshot.projects
    const canKeepOnboardingChoice =
      this.observer.sortNewGroups && !provisional && !prior?.scopeInvalid
    const current = new Map(discovered.map((group) => [group.id, group]))
    const discoveredPaths = new Set(discovered.flatMap((group) => group.memberPaths))
    const savedPolicies = savedProjectPolicies(snapshot)
    const retained = (prior?.groups ?? []).flatMap<CloudProjectGroup>((previous) => {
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
            ...(next?.sessionCountStatus
              ? { sessionCount: next.sessionCount, sessionCountStatus: next.sessionCountStatus }
              : retainedRow.sessionCountStatus && {
                  sessionCount: null,
                  sessionCountStatus: state === "paused" ? "unavailable" : "checking",
                }),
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
          ...(previous.sessionCountStatus && {
            sessionCount: null,
            sessionCountStatus: "unavailable",
          }),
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
              sessionCount: next.sessionCountStatus
                ? next.sessionCount
                : (previous.sessionCount ?? next.sessionCount),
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
    if (!provisional && !preview) {
      const groupsById = new Map(groups.map((group) => [group.id, group]))
      for (const [id, binding] of this.discoveryChoices) {
        const group = groupsById.get(id)
        if (group?.discoveryStale || (!group && incompleteRead)) continue
        if (group?.captureSupported && displayedProjectConfirmationKey(group) === binding)
          continue
        this.discoveryChoices.delete(id)
        delete this.targets[id]
        if (this.suggestedProjectIds.has(id)) {
          this.suggestedProjectIds = new Set(this.suggestedProjectIds)
          this.suggestedProjectIds.delete(id)
        }
        if (group) {
          this.choices[id] = false
          if (group.captureSupported) group.destinationNeedsReview = true
        } else delete this.choices[id]
      }
      if (!incompleteRead && this.observer.suggestTeams())
        this.suggestTeamChoices(groups, workspaces, snapshot)
    }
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

  /** Refresh suggestions only after discovery finishes. Preserve explicit and saved choices. */
  private suggestTeamChoices(
    groups: CloudProjectGroup[],
    workspaces: readonly CloudWorkspace[] | undefined,
    snapshot: CloudViewSnapshot,
  ) {
    const suggested = new Set<string>()
    const previousSuggestions = this.suggestedProjectIds
    const savedChoices = [
      this.confirmedChoices,
      ...Object.values(snapshot.teamStatuses ?? {}).map(
        (policy) => policy.projectChoices ?? {},
      ),
    ]
    for (const group of groups) {
      if (previousSuggestions.has(group.id)) {
        if (group.discoveryStale) {
          suggested.add(group.id)
          continue
        }
        delete this.choices[group.id]
        delete this.targets[group.id]
        this.discoveryChoices.delete(group.id)
      }
      const team = matchingCloudTeam(group.githubOrganization, workspaces)
      if (
        !team ||
        !group.captureSupported ||
        this.needsChoiceReview ||
        cloudUploadStatusUnknown(snapshot.ongoing) ||
        this.observer.hasSavedProject(group.id) ||
        Object.hasOwn(this.choices, group.id) ||
        savedChoices.some(
          (saved) =>
            Object.hasOwn(saved, group.id) ||
            (!!group.legacyOptOutId && Object.hasOwn(saved, group.legacyOptOutId)),
        ) ||
        !!teamFoldersToConfirm(snapshot, team.id)
      )
        continue
      this.choices[group.id] = true
      this.targets[group.id] = team.id
      const key = displayedProjectConfirmationKey(group)
      if (key) this.discoveryChoices.set(group.id, key)
      suggested.add(group.id)
    }
    for (const id of previousSuggestions) {
      if (!suggested.has(id) && !groups.some((group) => group.id === id)) {
        delete this.choices[id]
        delete this.targets[id]
        this.discoveryChoices.delete(id)
      }
    }
    this.suggestedProjectIds = suggested
  }

  /** Require review when a staged folder no longer matches the displayed evidence. */
  get selectionNeedsReview() {
    const projects = this.observer.getSnapshot().projects
    return Object.keys(this.targets).some((id) => {
      if (!projects?.choices[id] || this.observer.hasSavedProject(id)) return false
      const group = projects.groups.find((item) => item.id === id)
      const staged = this.discoveryChoices.get(id)
      return (
        !group?.captureSupported ||
        group.discoveryStale ||
        group.confirmationPending ||
        !staged ||
        displayedProjectConfirmationKey(group) !== staged
      )
    })
  }

  /** Stage an allowed choice. The session checks account and destination access first. */
  select(projects: Projects, id: string, selected: boolean, target?: string, settings = false) {
    const group = projects.groups.find((item) => item.id === id)
    if (!settings) {
      const key = displayedProjectConfirmationKey(group)
      if (selected && target && key) this.discoveryChoices.set(id, key)
      else this.discoveryChoices.delete(id)
    }
    const groups = group?.destinationNeedsReview
      ? projects.groups.map((row) =>
          row === group ? { ...row, destinationNeedsReview: false } : row,
        )
      : projects.groups
    if (this.suggestedProjectIds.has(id)) {
      this.suggestedProjectIds = new Set(this.suggestedProjectIds)
      this.suggestedProjectIds.delete(id)
    }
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
        selectionKey: this.selectionKey(projects.groups, choices),
      },
      true,
    )
  }
}

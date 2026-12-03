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
  projectConfirmationKey,
  projectSelectionKey,
  selectedProjects,
  supportedProjectSelections,
  teamFoldersToConfirm,
  type CloudViewSnapshot,
} from "./cloudSessionState"

type Projects = NonNullable<CloudViewSnapshot["projects"]>

type TeamSuggestion =
  | { kind: "suggested"; binding: string }
  | { kind: "suspended"; binding: string; target: string }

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
    const current = new Map(discovered.map((group) => [group.id, group]))
    const retained = (snapshot.projects?.groups ?? []).flatMap((previous) => {
      if (!previous.captureSupported && !previous.previouslyEligible) return []
      const next = current.get(previous.id)
      const missingMembers = previous.memberPaths.some(
        (path) => !next?.memberPaths.includes(path),
      )
      // Retained paths and keys describe the row the user saw. They cannot grant sync.
      if (
        (incompleteRead && (!next?.captureSupported || missingMembers)) ||
        next?.groupingComplete === false
      ) {
        current.delete(previous.id)
        return [
          {
            ...previous,
            captureSupported: false,
            discoveryStale: true,
            previouslyEligible: true,
          },
        ]
      }
      if (!next) return []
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
    if (!incompleteRead) {
      for (const [id, choice] of this.discoveryChoices) {
        if (choice.kind !== "manual") continue
        const group = groups.find((item) => item.id === id)
        if (group?.discoveryStale || group?.confirmationKey === choice.binding) continue
        this.discoveryChoices.delete(id)
        delete this.targets[id]
        if (group) this.choices[id] = false
        else delete this.choices[id]
      }
    }
    if (this.observer.suggestTeams() && (state === "paused" || !incompleteRead))
      this.suggestTeamChoices(groups, workspaces, snapshot, state === "paused")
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
    const target = choice.kind === "suspended" ? choice.target : this.targets[id]
    delete this.choices[id]
    delete this.targets[id]
    if (suspend && target)
      this.discoveryChoices.set(id, { kind: "suspended", binding: choice.binding, target })
    else this.discoveryChoices.delete(id)
    return target
  }

  /** Stage verified Team choices while preserving saved choices and opt-outs. */
  private suggestTeamChoices(
    groups: CloudProjectGroup[],
    workspaces: readonly CloudWorkspace[] | undefined,
    snapshot: CloudViewSnapshot,
    paused: boolean,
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
      const binding = group.confirmationKey
      const eligible = group.captureSupported && group.groupingComplete && !group.discoveryStale
      const previous = previousSuggestions.get(group.id)
      if (previous) {
        previousSuggestions.delete(group.id)
        // Keep the old proof for comparison when this folder is checked again.
        const suspend = !eligible && (paused || group.discoveryStale || !group.groupingComplete)
        const target = this.clearSuggestion(group.id, previous, suspend)
        if (suspend) continue
        if (!eligible || target !== team?.id || previous.binding !== binding)
          this.choices[group.id] = false
      }
      if (
        !team ||
        !binding ||
        !eligible ||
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
      this.discoveryChoices.set(group.id, { kind: "suggested", binding })
    }
    for (const [id, previous] of previousSuggestions) {
      this.clearSuggestion(id, previous, paused)
      if (!paused) this.choices[id] = false
    }
  }

  /** Require review when a staged folder no longer matches the displayed evidence. */
  get selectionNeedsReview() {
    const projects = this.observer.getSnapshot().projects
    return Object.keys(this.targets).some((id) => {
      if (this.observer.hasSavedProject(id)) return false
      const group = projects?.groups.find((item) => item.id === id)
      const staged = this.discoveryChoices.get(id)
      return (
        !group?.captureSupported ||
        group.discoveryStale ||
        !staged ||
        group.confirmationKey !== staged.binding ||
        (staged.kind === "suggested" &&
          matchingCloudTeam(group.githubOrganization, projects?.workspaces)?.id !==
            this.targets[id])
      )
    })
  }

  /** Stage an allowed choice. The session checks account and destination access first. */
  select(projects: Projects, id: string, selected: boolean, target?: string, settings = false) {
    let binding: string | undefined
    if (settings) {
      const staged = this.discoveryChoices.get(id)
      if (staged?.kind !== "suspended") binding = staged?.binding
    } else if (selected && target) {
      binding = projects.groups.find((group) => group.id === id)?.confirmationKey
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
        choices,
        targets: this.targets,
        suggestedProjectIds: this.suggestedProjectIds,
        selectionKey: this.selectionKey(projects.groups, choices),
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

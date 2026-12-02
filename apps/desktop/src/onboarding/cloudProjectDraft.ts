import {
  cloudProjectChoices,
  type CloudOngoingStatus,
  type CloudProjectChoices,
  type CloudProjectGroup,
  type CloudWorkspace,
  type DesktopCloudProjectGroup,
} from "../lib/cloud"
import { matchingCloudTeam } from "./CloudOnboardingFolders"
import type { ProjectPages } from "./cloudProjectPages"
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
  private previewPages: ProjectPages | undefined
  private discoveryChoices = new Map<string, string>()
  private suggestedProjectIds = new Set<string>()
  private readonly observer: ProjectDraftObserver

  constructor(observer: ProjectDraftObserver) {
    this.observer = observer
  }

  /** Drop discovery-bound choices when the source scope or setup changes. */
  clearDiscovery() {
    this.previewPages = undefined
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
    return selectedProjects(this.pages?.groups ?? [], this.pages?.sources ?? [], choices)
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
    verifiedPausedGroupIds: ReadonlySet<string> = new Set(),
  ) {
    const provisional = state === "provisional"
    const preview = state === "preview"
    if (preview) this.previewPages = pages
    else if (!provisional) this.pages = pages
    const { groups, hasMore } = this.observer.viewProjects(
      pages,
      provisional,
      state === "paused" || state === "paused-after-error",
    )
    const snapshot = this.observer.getSnapshot()
    const keepPrevious =
      !snapshot.projects?.scopeInvalid && (state !== undefined || hasMore || pages.partial)
    if (keepPrevious) {
      const current = new Map(groups.map((group) => [group.id, group]))
      for (const previous of snapshot.projects?.groups ?? []) {
        if (!previous.captureSupported && !previous.previouslyEligible) continue
        const next = current.get(previous.id)
        if (next?.captureSupported) continue
        if (next) next.previouslyEligible = true
        else
          groups.push({
            ...previous,
            captureSupported: false,
            discoveryStale: true,
            previouslyEligible: true,
          })
      }
    }
    const complete = !hasMore && state === undefined
    if (this.observer.suggestTeams() && (state === "paused" || (complete && !pages.partial)))
      this.suggestTeamChoices(
        groups,
        workspaces,
        snapshot,
        state === "paused" ? verifiedPausedGroupIds : undefined,
      )
    if (complete) {
      for (const [id, binding] of this.discoveryChoices) {
        const group = pages.groups.find((item) => item.id === id)
        if (group?.captureSupported && this.confirmationKey(group) === binding) continue
        this.discoveryChoices.delete(id)
        delete this.targets[id]
        if (group) this.choices[id] = false
        else delete this.choices[id]
      }
      this.previewPages = undefined
    }
    const choices = provisional
      ? Object.fromEntries(groups.map(({ id }) => [id, false]))
      : this.viewChoices(groups, workspaces)
    const selectionKey = provisional ? "" : this.selectionKey(groups, choices, workspaces ?? [])
    this.observer.replaceProjects(
      {
        groups,
        choices,
        workspaces,
        targets: provisional ? undefined : this.targets,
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

  /** Stage verified Team choices while preserving saved choices and opt-outs. */
  private suggestTeamChoices(
    groups: CloudProjectGroup[],
    workspaces: readonly CloudWorkspace[] | undefined,
    snapshot: CloudViewSnapshot,
    verifiedPausedGroupIds?: ReadonlySet<string>,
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
      const team = matchingCloudTeam(group.githubOrganization, workspaces)
      const binding = group.confirmationKey
      if (previousSuggestions.has(group.id)) {
        const changed =
          this.targets[group.id] !== team?.id || this.discoveryChoices.get(group.id) !== binding
        delete this.choices[group.id]
        delete this.targets[group.id]
        this.discoveryChoices.delete(group.id)
        if (changed || !group.captureSupported || group.discoveryStale)
          this.choices[group.id] = false
      }
      if (
        !team ||
        !binding ||
        !group.captureSupported ||
        group.discoveryStale ||
        (verifiedPausedGroupIds !== undefined &&
          !previousSuggestions.has(group.id) &&
          !verifiedPausedGroupIds.has(group.id)) ||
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
      this.discoveryChoices.set(group.id, binding)
      suggested.add(group.id)
    }
    for (const id of previousSuggestions) {
      if (!suggested.has(id) && !groups.some((group) => group.id === id)) {
        this.choices[id] = false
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
      if (this.observer.hasSavedProject(id)) return false
      const group = projects?.groups.find((item) => item.id === id)
      const staged = this.discoveryChoices.get(id)
      return (
        !group?.captureSupported ||
        group.discoveryStale ||
        !staged ||
        group.confirmationKey !== staged ||
        (this.suggestedProjectIds.has(id) &&
          matchingCloudTeam(group.githubOrganization, projects?.workspaces)?.id !==
            this.targets[id])
      )
    })
  }

  /** Stage an allowed choice. The session checks account and destination access first. */
  select(projects: Projects, id: string, selected: boolean, target?: string, settings = false) {
    if (!settings) this.discoveryChoices.delete(id)
    if (!settings && selected && target) {
      const pages = projects.preview ? this.previewPages : this.pages
      const row = pages?.groups.find((item) => item.id === id)
      if (row && pages)
        this.discoveryChoices.set(
          id,
          projectConfirmationKey(row, supportedProjectSelections(row, pages.sources)),
        )
    }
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
        selectionKey: this.selectionKey(projects.groups, choices),
      },
      true,
    )
  }
}

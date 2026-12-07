import {
  cloudProjectChoices,
  type CloudOngoingStatus,
  type CloudProjectChoices,
  type CloudProjectGroup,
  type CloudWorkspace,
  type DesktopCloudProjectGroup,
} from "../lib/cloud"
import { sortOnboardingProjectGroups } from "./CloudOnboardingFolders"
import { startProjectScan, type ProjectPages } from "./cloudProjectPages"
import {
  cloudUploadStatusUnknown,
  displayedProjectConfirmationKey,
  hasSavedProjectPermission,
  hasRecordedChoiceForFolder,
  hasRecordedFolderChoice,
  projectConfirmationKey,
  projectConfirmationMayBeIncomplete,
  projectSelectionKey,
  savedProjectPolicies,
  sameTeamSuggestion,
  selectedProjects,
  supportedProjectSelections,
  teamFoldersToConfirm,
  teamSuggestionProof,
  verifiedFolderBinding,
  type CloudViewSnapshot,
  type TeamSuggestionBinding,
} from "./cloudSessionState"

type Projects = NonNullable<CloudViewSnapshot["projects"]>

type TeamSuggestion = TeamSuggestionBinding & {
  kind: "suggested" | "suspended"
  destinationId: string
}

type DiscoveryChoice = { kind: "manual"; binding: string } | TeamSuggestion

function sameProjectChoices(left?: CloudProjectChoices, right?: CloudProjectChoices) {
  if (left === right) return true
  const entries = Object.entries(left ?? {})
  return (
    entries.length === Object.keys(right ?? {}).length &&
    entries.every(([id, selected]) => right?.[id] === selected)
  )
}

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
    const copyChoices = this.copyChoicesBeforeEdit()
    for (const id of this.discoveryChoices.keys()) {
      if (!(Object.hasOwn(this.choices, id) || Object.hasOwn(this.targets, id))) continue
      copyChoices()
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
  receivePolicy(status: CloudOngoingStatus, personal: boolean, snapshot: CloudViewSnapshot) {
    const previous = this.observer.getSnapshot()
    const policyChoices = personal
      ? this.confirmedChoices
      : previous.teamStatuses?.[status.destinationId ?? ""]?.projectChoices
    const policyChanged = !sameProjectChoices(policyChoices, status.projectChoices)
    const projects = snapshot.projects
    const usedDefaultSelection = this.usesDefaultSelection(
      projects?.workspaces,
      previous.teamStatuses,
    )
    if (personal) {
      this.confirmedChoices = status.projectChoices ?? {}
      this.needsChoiceReview =
        status.consentVersion === "desktop-project-sync-v1" &&
        Object.keys(this.confirmedChoices).length === 0
    }
    if (!projects) return
    const reviewChanged = projects.needsChoiceReview !== this.needsChoiceReview
    const defaultSelection = this.usesDefaultSelection(
      projects.workspaces,
      snapshot.teamStatuses,
    )
    let cleared = false
    if (policyChanged && status.projectChoices && this.discoveryChoices.size) {
      const copyChoices = this.copyChoicesBeforeEdit()
      for (const group of projects.groups) {
        const suggestion = this.discoveryChoices.get(group.id)
        if (
          !suggestion ||
          suggestion.kind === "manual" ||
          !hasRecordedFolderChoice(status.projectChoices, group)
        )
          continue
        this.clearSuggestion(group.id, suggestion, false, copyChoices)
        cleared = true
      }
    }
    const unverified = !projects.loaded || projects.loading
    if (
      !cleared &&
      (unverified ||
        (!reviewChanged &&
          usedDefaultSelection === defaultSelection &&
          !(personal && policyChanged)))
    )
      return
    const { choices, targets } = this.viewSelection(
      projects.groups,
      defaultSelection,
      unverified,
    )
    const selectionKey = unverified
      ? projects.selectionKey
      : this.selectionKey(projects.groups, choices)
    if (
      !cleared &&
      !reviewChanged &&
      selectionKey === projects.selectionKey &&
      sameProjectChoices(projects.choices, choices)
    )
      return
    return {
      ...projects,
      choices,
      targets,
      ...(cleared && {
        suggestedProjectIds: this.collectSuggestedProjectIds(projects.groups, targets),
      }),
      selectionKey,
      needsChoiceReview: this.needsChoiceReview,
    }
  }

  private usesDefaultSelection(
    workspaces: readonly CloudWorkspace[] | undefined,
    teamStatuses: CloudViewSnapshot["teamStatuses"],
  ) {
    return (
      !this.observer.requireDestination &&
      !this.needsChoiceReview &&
      (workspaces?.length ?? 0) <= 1 &&
      Object.keys(teamStatuses ?? {}).length === 0
    )
  }

  /** Show previous suggestions during an unverified read. Keep them out of the upload draft. */
  private viewSelection(
    groups: CloudProjectGroup[],
    defaultSelection: boolean,
    unverified = false,
  ) {
    const choices = unverified
      ? Object.fromEntries(groups.map(({ id }) => [id, this.choices[id] ?? false]))
      : cloudProjectChoices(groups, this.confirmedChoices, this.choices, defaultSelection)
    let displayedChoices: Record<string, boolean> | undefined
    let displayedTargets: Record<string, string> | undefined
    for (const { id, confirmationPending } of groups) {
      const suggestion = this.discoveryChoices.get(id)
      if (suggestion?.kind !== "suspended" || (!unverified && !confirmationPending)) continue
      displayedChoices ??= { ...choices }
      displayedTargets ??= { ...this.targets }
      displayedChoices[id] = true
      displayedTargets[id] = suggestion.destinationId
    }
    return { choices: displayedChoices ?? choices, targets: displayedTargets ?? this.targets }
  }

  /** Copy the draft on its first edit so published snapshots keep their original choices. */
  private copyChoicesBeforeEdit() {
    const previous = this.choices
    return () => {
      if (this.choices !== previous) return
      this.choices = { ...this.choices }
      this.targets = { ...this.targets }
    }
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
    const unverified = provisional || preview
    const paused = state === "paused" || state === "paused-after-error"
    if (preview) this.pages = startProjectScan(pages)
    else if (!provisional) this.pages = pages
    const { groups: discovered, hasMore } = this.observer.viewProjects(
      pages,
      provisional,
      paused,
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
                  sessionCountStatus: paused ? "unavailable" : "checking",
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
    const displayed = [
      ...retained,
      ...(this.observer.sortNewGroups ? sortOnboardingProjectGroups(newGroups) : newGroups),
    ]
    const groups = unverified
      ? displayed.map(({ githubOrganization: _organization, ...group }) => group)
      : displayed
    const copyChoices = this.copyChoicesBeforeEdit()
    if (!unverified) {
      const groupsById = new Map(groups.map((group) => [group.id, group]))
      for (const [id, choice] of this.discoveryChoices) {
        if (choice.kind !== "manual") continue
        const group = groupsById.get(id)
        if (group?.discoveryStale || (!group && incompleteRead)) continue
        if (
          group?.captureSupported &&
          displayedProjectConfirmationKey(group) === choice.binding
        )
          continue
        this.discoveryChoices.delete(id)
        copyChoices()
        delete this.targets[id]
        if (group) {
          this.choices[id] = false
          if (group.captureSupported) group.destinationNeedsReview = true
        } else delete this.choices[id]
      }
    }
    if (this.observer.suggestTeams())
      this.updateTeamSuggestions(groups, workspaces, snapshot, copyChoices, {
        scopeVerified: !unverified,
        canSuggest: state === "paused" || !incompleteRead,
        incompleteRead,
      })
    const { choices, targets } = this.viewSelection(
      groups,
      this.usesDefaultSelection(workspaces, snapshot.teamStatuses),
      unverified,
    )
    const selectionKey = unverified ? "" : this.selectionKey(groups, choices, workspaces ?? [])
    this.observer.replaceProjects(
      {
        groups,
        choices,
        workspaces,
        targets,
        loaded: !unverified,
        loading: unverified,
        preview,
        deferredDirs: provisional
          ? undefined
          : state === "refreshing" && pages.pages.size === 0
            ? snapshot.projects?.deferredDirs
            : pages.deferredDirs,
        foregroundElapsed: snapshot.projects?.foregroundElapsed,
        suggestedProjectIds: this.collectSuggestedProjectIds(groups, targets),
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

  private collectSuggestedProjectIds(
    groups: readonly CloudProjectGroup[],
    targets: Readonly<Record<string, string>>,
  ) {
    const ids = new Set<string>()
    for (const [id, choice] of this.discoveryChoices) {
      if (
        choice.kind === "suggested" ||
        (choice.kind === "suspended" &&
          targets[id] === choice.destinationId &&
          groups.some((group) => group.id === id && group.confirmationPending))
      )
        ids.add(id)
    }
    return ids
  }

  /** Remove an active suggestion from the upload draft. Keep its proof if the scan is incomplete. */
  private clearSuggestion(
    id: string,
    choice: TeamSuggestion,
    suspend: boolean,
    copyChoices: () => void,
  ) {
    if (choice.kind === "suggested") {
      copyChoices()
      delete this.choices[id]
      delete this.targets[id]
    }
    if (!suspend) this.discoveryChoices.delete(id)
    else if (choice.kind === "suggested")
      this.discoveryChoices.set(id, { ...choice, kind: "suspended" })
  }

  /** Keep or restore a suggestion only when the read proves the same folder and Team. */
  private updateTeamSuggestions(
    groups: CloudProjectGroup[],
    workspaces: readonly CloudWorkspace[] | undefined,
    snapshot: CloudViewSnapshot,
    copyChoices: () => void,
    {
      scopeVerified,
      canSuggest,
      incompleteRead,
    }: { scopeVerified: boolean; canSuggest: boolean; incompleteRead: boolean },
  ) {
    const previousSuggestions = new Map<string, TeamSuggestion>()
    for (const [id, choice] of this.discoveryChoices) {
      if (choice.kind !== "manual") previousSuggestions.set(id, choice)
    }
    for (const group of groups) {
      const binding = scopeVerified ? verifiedFolderBinding(group) : undefined
      const proof = binding ? teamSuggestionProof(group, workspaces) : undefined
      const previous = previousSuggestions.get(group.id)
      if (previous) {
        previousSuggestions.delete(group.id)
        if (!binding) {
          this.clearSuggestion(group.id, previous, !group.discoveryMissing, copyChoices)
          continue
        }
        if (!sameTeamSuggestion(previous, proof)) {
          this.clearSuggestion(group.id, previous, false, copyChoices)
          copyChoices()
          this.choices[group.id] = false
          if (displayedProjectConfirmationKey(group) !== previous.binding)
            group.destinationNeedsReview = true
          continue
        }
      }
      if (
        (!canSuggest && !previous) ||
        !proof ||
        this.needsChoiceReview ||
        cloudUploadStatusUnknown(snapshot.ongoing) ||
        this.observer.hasSavedProject(group.id) ||
        (!previous && Object.hasOwn(this.choices, group.id)) ||
        hasRecordedChoiceForFolder(snapshot, group) ||
        !!teamFoldersToConfirm(snapshot, proof.team.id)
      ) {
        if (previous) this.clearSuggestion(group.id, previous, false, copyChoices)
        continue
      }
      if (previous?.kind === "suggested") continue
      copyChoices()
      this.choices[group.id] = true
      this.targets[group.id] = proof.team.id
      this.discoveryChoices.set(group.id, {
        kind: "suggested",
        binding: proof.binding,
        workspaceBinding: proof.workspaceBinding,
        destinationId: proof.team.id,
      })
    }
    for (const [id, previous] of previousSuggestions)
      this.clearSuggestion(id, previous, incompleteRead, copyChoices)
  }

  /** Require review when a staged folder no longer matches the displayed evidence. */
  get selectionNeedsReview() {
    const projects = this.observer.getSnapshot().projects
    return Object.keys(projects?.targets ?? {}).some((id) => {
      if (!projects?.choices[id] || this.observer.hasSavedProject(id)) return false
      const group = projects.groups.find((item) => item.id === id)
      const staged = this.discoveryChoices.get(id)
      return (
        !group?.captureSupported ||
        group.discoveryStale ||
        group.confirmationPending ||
        !staged ||
        displayedProjectConfirmationKey(group) !== staged.binding ||
        (staged.kind === "suggested" &&
          !sameTeamSuggestion(staged, teamSuggestionProof(group, projects?.workspaces)))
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
    const targets = { ...projects.targets }
    delete targets[id]
    if (selected && target) targets[id] = target
    this.observer.replaceProjects(
      {
        ...projects,
        groups,
        choices,
        targets,
        suggestedProjectIds: this.collectSuggestedProjectIds(groups, targets),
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
    const selection = this.viewSelection(
      projects.groups,
      this.usesDefaultSelection(projects.workspaces, this.observer.getSnapshot().teamStatuses),
    )
    this.observer.replaceProjects(
      {
        ...projects,
        ...selection,
        suggestedProjectIds: this.collectSuggestedProjectIds(
          projects.groups,
          selection.targets,
        ),
        selectionKey: this.selectionKey(projects.groups, selection.choices),
      },
      true,
    )
  }
}

import { useCallback, useState, type ReactNode, type Ref } from "react"
import {
  Check,
  ChevronDown,
  MessageSquare,
  Folder,
  FolderGit2,
  GitBranch,
  LoaderCircle,
} from "lucide-react"
import { siGithub } from "simple-icons"
import { MiddleTruncatedPath } from "../components/presentation/MiddleTruncatedPath"
import { Tooltip } from "../components/presentation/Tooltip"
import { ScrollPane } from "../components/ui/ScrollPane"
import { ToggleSwitch } from "../components/ui/ToggleSwitch"
import {
  cloudDisplayPath,
  type CloudProjectChoices,
  type CloudProjectGroup,
  type CloudWorkspace,
} from "../lib/cloud"
import { matchingCloudTeamForFolder } from "../lib/cloudDestination"

import { detectPlatform } from "../lib/platform"
import { restoreFocusAfterFolderControlRemoval } from "./cloudFolderFocus"

const chooseWorkspace = ":choose-workspace"

const folderNames = new Intl.Collator(undefined, { sensitivity: "base" })

/** Use this notice when asking users to approve uploads to a Team workspace. */
export const teamUploadPrivacyNotice =
  "Teammates can read these sessions if your team's privacy settings allow it."

/** Alphabetize new folders without moving rows that are already visible. */
export function sortOnboardingProjectGroups(groups: readonly CloudProjectGroup[]) {
  return [...groups].sort(
    (a, b) =>
      folderNames.compare(a.name, b.name) ||
      (a.path < b.path ? -1 : a.path > b.path ? 1 : 0) ||
      (a.id < b.id ? -1 : a.id > b.id ? 1 : 0),
  )
}

/** Label a scan count without implying that the scan covered the whole folder. */
export function folderSessionsFoundLabel(count: number) {
  return `${count} ${count === 1 ? "session" : "sessions"} found`
}

/** Show the main path and counts. Keep raw paths as selection authority. */
export function CloudProjectFolderSummary({
  group,
  homeDirectory,
  id,
  stackPath = false,
  syncFound,
  compact = false,
  showCountTooltips = false,
  onOpenFolder,
  destinationStatus,
}: {
  group: CloudProjectGroup
  homeDirectory?: string | null | undefined
  /** Connect the row's selection control to its path and counts. */
  id?: string | undefined
  /** Give the path its own line above the counts. */
  stackPath?: boolean
  /** Use a verified sync scan count instead of the local index count. */
  syncFound?: number | undefined
  compact?: boolean
  showCountTooltips?: boolean
  onOpenFolder?: (() => Promise<void>) | undefined
  destinationStatus?: string | undefined
}) {
  const sessionLabel =
    syncFound !== undefined
      ? folderSessionsFoundLabel(syncFound)
      : group.sessionCount == null
        ? group.sessionCountStatus === "unavailable"
          ? "Session count unavailable"
          : "Checking sessions…"
        : `${group.sessionCount} ${group.sessionCount === 1 ? "session" : "sessions"}${group.sessionCountStatus === "last-checked" ? " (last checked)" : ""}`
  const worktreeLabel =
    !group.discoveryMissing && group.groupingComplete !== false && group.worktreeCount > 0
      ? `${group.worktreeCount} ${group.worktreeCount === 1 ? "worktree" : "worktrees"}`
      : null
  const multipleClones =
    !group.discoveryMissing && group.groupingComplete !== false && (group.cloneCount ?? 0) > 1
  const cloneLabel = multipleClones ? `${group.cloneCount} clones` : null
  const linkedFolders = [cloneLabel, worktreeLabel].filter(Boolean).join(" · ")
  const linkedPaths = showCountTooltips
    ? group.memberPaths.filter((path) => multipleClones || path !== group.path)
    : []
  const separator = (
    <span aria-hidden className="cloud-folder-metadata-separator text-label-tertiary">
      ·
    </span>
  )
  const sessions = (
    <span
      className="cloud-folder-count inline-flex shrink-0 items-center gap-1"
      ref={restoreFocusAfterFolderControlRemoval}
      tabIndex={showCountTooltips ? 0 : undefined}
    >
      <MessageSquare size={12} aria-hidden />
      <span className="whitespace-nowrap">{sessionLabel}</span>
    </span>
  )
  const linked = (
    <span
      className="inline-flex shrink-0 items-center gap-1 whitespace-nowrap"
      ref={restoreFocusAfterFolderControlRemoval}
      tabIndex={showCountTooltips ? 0 : undefined}
    >
      <GitBranch size={12} aria-hidden />
      {cloneLabel}
      {cloneLabel && worktreeLabel && separator}
      {worktreeLabel}
    </span>
  )
  return (
    <div
      id={id}
      className={`cloud-folder-summary flex min-w-0 items-center gap-1 text-label-secondary${compact ? " flex-wrap type-footnote" : stackPath || destinationStatus ? " flex-wrap type-callout" : " type-callout"}`}
      aria-description={[
        group.path,
        !group.discoveryMissing && (destinationStatus ?? sessionLabel),
        linkedFolders,
      ]
        .filter(Boolean)
        .join(" · ")}
    >
      {onOpenFolder ? (
        <CloudFolderPath
          path={group.path}
          displayPath={cloudDisplayPath(group.path, homeDirectory)}
          onOpen={onOpenFolder}
        />
      ) : compact ? (
        <MiddleTruncatedPath
          path={group.path}
          displayPath={cloudDisplayPath(group.path, homeDirectory)}
        />
      ) : (
        <span
          className={`min-w-0 truncate${stackPath ? " basis-full" : ""}`}
          title={group.path}
        >
          {cloudDisplayPath(group.path, homeDirectory)}
        </span>
      )}
      {!stackPath && !group.discoveryMissing && !destinationStatus && separator}
      {group.discoveryMissing || destinationStatus ? null : showCountTooltips ? (
        <Tooltip
          label={
            syncFound === undefined && group.sessionCount == null
              ? "Antiburn could not determine the session count for this folder."
              : "Sessions Antiburn found for this project."
          }
        >
          {sessions}
        </Tooltip>
      ) : (
        sessions
      )}
      {linkedFolders && (
        <>
          {separator}
          {showCountTooltips ? (
            <Tooltip
              side="bottom"
              label={
                linkedPaths.length ? (
                  <span className="flex flex-col gap-1 wrap-anywhere">
                    <span>{multipleClones ? "Included folders" : "Linked worktrees"}</span>
                    {linkedPaths.map((path) => (
                      <span key={path}>{cloudDisplayPath(path, homeDirectory)}</span>
                    ))}
                  </span>
                ) : (
                  "Linked worktree paths are unavailable."
                )
              }
            >
              {linked}
            </Tooltip>
          ) : (
            linked
          )}
        </>
      )}
      {destinationStatus && !group.discoveryMissing && (
        <span className="min-w-0 basis-full wrap-anywhere">{destinationStatus}</span>
      )}
    </div>
  )
}

/** Choose this folder's destination. The caller owns approval and content consent. */
export function CloudFolderSyncControl({
  label,
  descriptionId,
  selected,
  disabled = false,
  busy = false,
  choicePending = false,
  workspaces,
  destinationId,
  selectedWorkspace,
  showSelectedWorkspaceLabel = false,
  needsWorkspaceChoice = false,
  keepWorkspacePicker = false,
  forceWorkspacePicker = false,
  disableWorkspaceOptions = false,
  disableOffOption = false,
  selectedWorkspaceLabel,
  pickerRef,
  onSelect,
}: {
  label: string
  descriptionId: string
  selected: boolean
  disabled?: boolean
  /** Disable changes during sync. A switch can keep its current focus. */
  busy?: boolean
  /** Keep the picker focused and show the current choice while it saves. */
  choicePending?: boolean
  workspaces?: readonly CloudWorkspace[] | undefined
  destinationId?: string | undefined
  selectedWorkspace?: string | undefined
  /** Show the single-line label over the native select. */
  showSelectedWorkspaceLabel?: boolean
  /** Ask for a destination when a checked draft has no workspace binding. */
  needsWorkspaceChoice?: boolean
  /** Keep a staged change editable when a workspace disappears from the list. */
  keepWorkspacePicker?: boolean
  forceWorkspacePicker?: boolean
  /** Keep destinations visible while their folder evidence needs a fresh check. */
  disableWorkspaceOptions?: boolean
  /** A staged removal also needs a verified folder before it can be saved. */
  disableOffOption?: boolean
  selectedWorkspaceLabel?: string | undefined
  pickerRef?: Ref<HTMLSelectElement>
  onSelect: (selected: boolean, destination?: string) => void
}) {
  const unavailableChoice =
    selectedWorkspace && !workspaces?.some((workspace) => workspace.id === selectedWorkspace)
  if (
    destinationId &&
    (forceWorkspacePicker ||
      keepWorkspacePicker ||
      (workspaces?.length ?? 0) > 1 ||
      unavailableChoice)
  ) {
    const value = needsWorkspaceChoice
      ? chooseWorkspace
      : selected
        ? (selectedWorkspace ?? destinationId)
        : ""
    const options = [
      {
        id: "",
        label: "Don't sync",
        disabled: disableOffOption || (choicePending && value !== ""),
      },
      ...(needsWorkspaceChoice
        ? [{ id: chooseWorkspace, label: "Choose a workspace", disabled: true }]
        : []),
      ...(unavailableChoice
        ? [
            {
              id: selectedWorkspace,
              label: selectedWorkspaceLabel ?? "Selected workspace unavailable",
              disabled: true,
            },
          ]
        : []),
      ...(workspaces?.map((workspace) => ({
        id: workspace.id,
        label: cloudFolderDestinationLabel(workspace),
        disabled: disableWorkspaceOptions || (choicePending && workspace.id !== value),
      })) ?? []),
    ]
    const selectedLabel = options.find(({ id }) => id === value)?.label
    const picker = (
      <select
        ref={pickerRef}
        aria-label={label}
        aria-describedby={descriptionId}
        title={selectedLabel}
        className={
          showSelectedWorkspaceLabel
            ? "absolute inset-0 h-full w-full cursor-pointer opacity-0 disabled:cursor-default"
            : "min-w-0 max-w-[min(100%,12rem)] truncate rounded-control bg-surface-card px-2 py-1 type-footnote text-label"
        }
        value={value}
        disabled={disabled || busy}
        onChange={(event) => {
          if (choicePending) return
          const target = event.currentTarget.value
          if (target === "") {
            if (!disableOffOption) onSelect(false)
          } else if (
            !disableWorkspaceOptions &&
            workspaces?.some((workspace) => workspace.id === target)
          )
            onSelect(true, target)
        }}
      >
        {options.map((option) => (
          <option
            key={option.id}
            value={option.id}
            disabled={"disabled" in option && option.disabled}
          >
            {option.label}
          </option>
        ))}
      </select>
    )
    if (!showSelectedWorkspaceLabel) return picker
    return (
      <div
        className={`relative flex min-h-8 min-w-0 max-w-full items-center gap-2 rounded-control bg-surface-card px-2 py-1 type-footnote text-label has-[:focus-visible]:outline-2 has-[:focus-visible]:outline-accent-fill ${disabled || busy ? "opacity-50" : ""}`}
      >
        <span className="min-w-0 truncate" aria-hidden="true">
          {selectedLabel}
        </span>
        <ChevronDown size={13} className="shrink-0" aria-hidden="true" />
        {picker}
      </div>
    )
  }
  return (
    <ToggleSwitch
      aria-label={label}
      aria-describedby={descriptionId}
      checked={selected}
      disabled={disabled}
      aria-disabled={busy}
      onCheckedChange={onSelect}
    />
  )
}

function cloudFolderDestinationLabel({ kind, name }: CloudWorkspace) {
  if (kind === "personal") return "Personal"
  return name.trim().toLowerCase() === "personal" ? `${name} (Team)` : name
}

/** Render a folder and connect its displayed counts to the row controls. */
export function SessionFolderIdentity({
  group,
  homeDirectory,
  descriptionId,
  workspaces,
  autoSelected = false,
  stackPath = false,
  syncFound,
  compact = false,
  showCountTooltips = false,
  onOpenFolder,
  destinationStatus,
}: {
  group: CloudProjectGroup
  homeDirectory?: string | null | undefined
  descriptionId?: string
  workspaces?: readonly CloudWorkspace[] | undefined
  autoSelected?: boolean
  stackPath?: boolean
  /** A verified scan count, when the caller has one for this row. */
  syncFound?: number | undefined
  compact?: boolean
  showCountTooltips?: boolean
  onOpenFolder?: (() => Promise<void>) | undefined
  destinationStatus?: string | undefined
}) {
  const ProjectIcon = group.isRepository || group.githubOrganization ? FolderGit2 : Folder
  const projectType = ProjectIcon === FolderGit2 ? "Git repository" : "Folder with sessions"
  const matchingTeam = matchingCloudTeamForFolder(group, workspaces)
  return (
    <>
      <Tooltip label={projectType}>
        <span
          className="inline-flex shrink-0 text-label-secondary"
          role="img"
          ref={restoreFocusAfterFolderControlRemoval}
          aria-label={projectType}
          tabIndex={0}
        >
          <ProjectIcon size={20} aria-hidden />
        </span>
      </Tooltip>
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-2">
          <strong
            className={
              compact || stackPath
                ? "min-w-0 truncate type-callout font-medium"
                : "min-w-0 truncate type-title-3 font-medium!"
            }
            title={group.name}
          >
            {group.name}
          </strong>
          {matchingTeam && (
            <Tooltip
              label={
                `This repository’s GitHub origin matches ${matchingTeam.name}’s organization.` +
                (autoSelected
                  ? ` We selected ${cloudFolderDestinationLabel(matchingTeam)} for this repository. You can change it before syncing.`
                  : "")
              }
              interactive
            >
              <button
                type="button"
                ref={restoreFocusAfterFolderControlRemoval}
                aria-label={`${matchingTeam.name} GitHub organization for ${group.name}`}
                className="inline-flex h-4.5 min-h-0! max-w-[50%] min-w-0 items-center gap-1! rounded-full! bg-surface-card px-1.5! py-0! type-footnote text-label-secondary hover:text-label focus-visible:text-label"
              >
                <svg
                  aria-hidden="true"
                  viewBox="0 0 24 24"
                  className="cloud-folder-organization-icon size-3 shrink-0 fill-current"
                >
                  <path d={siGithub.path} />
                </svg>
                <span className="min-w-0 truncate">{matchingTeam.name}</span>
              </button>
            </Tooltip>
          )}
        </div>
        <CloudProjectFolderSummary
          id={descriptionId}
          group={group}
          homeDirectory={homeDirectory}
          stackPath={stackPath}
          syncFound={syncFound}
          compact={compact}
          showCountTooltips={showCountTooltips}
          onOpenFolder={onOpenFolder}
          destinationStatus={destinationStatus}
        />
      </div>
    </>
  )
}

/** Show one local choice per project. Only Start saves the current selection.
 * Pass an empty list only after a complete, successful discovery.
 */
export function CloudProjectFolders({
  groups,
  choices,
  disabled = false,
  homeDirectory,
  workspaces,
  destinationId,
  targets,
  savedDestinations,
  editedDestinations,
  suggestedProjectIds,
  checkingMore = false,
  folderAccess,
  emptyState,
  onCheckingMoreVisibility,
  id,
  onOpenFolder,
  onSelect,
}: {
  groups: readonly CloudProjectGroup[]
  choices: CloudProjectChoices
  disabled?: boolean
  homeDirectory?: string | null | undefined
  workspaces?: readonly CloudWorkspace[] | undefined
  destinationId?: string | undefined
  targets?: Readonly<Record<string, string>> | undefined
  /** Show current policy bindings and the allowed edits for saved rows. */
  savedDestinations?: ReadonlyMap<
    string,
    { id: string; label?: string; editable: boolean; allowedWorkspaceIds?: readonly string[] }
  >
  editedDestinations?: ReadonlyMap<string, string | null>
  suggestedProjectIds?: ReadonlySet<string> | undefined
  checkingMore?: boolean
  folderAccess?: ReactNode
  /** Override the completed-empty copy while the first check is pending. */
  emptyState?: ReactNode
  onCheckingMoreVisibility?: (visible: boolean) => void
  /** Focus this list when the last page removes its Load more button. */
  id?: string
  onOpenFolder?: (id: string) => Promise<void>
  onSelect: (projectId: string, selected: boolean, destination?: string) => void
}) {
  const observeCheckingMore = useCallback(
    (cue: HTMLDivElement | null) => {
      if (!cue || !onCheckingMoreVisibility) return
      const viewport = cue.closest("[data-radix-scroll-area-viewport]")
      if (!viewport) return
      const bounds = cue.getBoundingClientRect()
      const clip = viewport.getBoundingClientRect()
      onCheckingMoreVisibility(
        clip.height === 0 || (bounds.top >= clip.top && bounds.bottom <= clip.bottom),
      )
      if (typeof IntersectionObserver === "undefined") return
      const threshold = 0.99
      const observer = new IntersectionObserver(
        (entries) =>
          onCheckingMoreVisibility((entries.at(-1)?.intersectionRatio ?? 0) >= threshold),
        { root: viewport, threshold },
      )
      observer.observe(cue)
      return () => observer.disconnect()
    },
    [onCheckingMoreVisibility],
  )
  return (
    <ScrollPane
      className="cloud-folder-list"
      viewportLabel="Project folders"
      viewportTabIndex={0}
      topEdgeFade
      bottomEdgeFade
    >
      <div
        id={id}
        tabIndex={-1}
        role="group"
        aria-label="Cloud project folders"
        data-cloud-folder-rows
      >
        {groups.length ? (
          groups.map((group) => {
            const descriptionId = `cloud-folder-${encodeURIComponent(group.id)}`
            const savedDestination = savedDestinations?.get(group.id)
            const edit = editedDestinations?.get(group.id)
            const target =
              edit === undefined
                ? (savedDestination?.id ?? targets?.[group.id])
                : (edit ?? undefined)
            const rowWorkspaces = savedDestination?.allowedWorkspaceIds
              ? workspaces?.filter(({ id }) =>
                  savedDestination.allowedWorkspaceIds?.includes(id),
                )
              : workspaces
            const pickerDestinationId = destinationId ?? savedDestination?.id
            const showPicker = !!pickerDestinationId
            const selected =
              edit === undefined
                ? !!savedDestination || (choices[group.id] ?? !showPicker)
                : edit !== null
            const unverified = group.discoveryStale || group.groupingComplete === false
            const destinationStatus =
              group.confirmationPending && !savedDestination
                ? checkingMore
                  ? "Checking folder details…"
                  : "Folder details need refresh"
                : group.destinationNeedsReview && !unverified && group.captureSupported
                  ? "Folder changed. Choose a destination again."
                  : undefined
            return (
              <div
                key={group.id}
                data-cloud-folder={group.id}
                className="cloud-folder-row cloud-folder-project-row"
              >
                <SessionFolderIdentity
                  group={group}
                  descriptionId={descriptionId}
                  homeDirectory={homeDirectory}
                  workspaces={workspaces}
                  showCountTooltips
                  onOpenFolder={
                    !unverified && group.captureSupported && group.canOpen && onOpenFolder
                      ? () => onOpenFolder(group.id)
                      : undefined
                  }
                  autoSelected={suggestedProjectIds?.has(group.id) ?? false}
                  destinationStatus={destinationStatus}
                />
                {group.discoveryMissing && !savedDestination ? (
                  <span className="cloud-folder-destination type-callout text-onboarding-muted">
                    Folder unavailable for sync
                  </span>
                ) : (
                  <div className="cloud-folder-destination cloud-folder-picker relative">
                    <span
                      className="cloud-folder-selection-check pointer-events-none absolute inset-y-0 left-0 grid w-3.5 place-items-center text-brand"
                      data-selected={selected}
                      aria-hidden
                    >
                      <Check size={14} />
                    </span>
                    <CloudFolderSyncControl
                      label={`${showPicker ? "Sync destination for" : "Sync"} ${group.name}: ${group.path}`}
                      descriptionId={descriptionId}
                      selected={selected}
                      disabled={disabled}
                      disableWorkspaceOptions={savedDestination?.editable === false}
                      disableOffOption={savedDestination?.editable === false}
                      workspaces={rowWorkspaces}
                      destinationId={pickerDestinationId}
                      selectedWorkspace={target}
                      selectedWorkspaceLabel={
                        edit === undefined ? savedDestination?.label : undefined
                      }
                      showSelectedWorkspaceLabel
                      forceWorkspacePicker
                      pickerRef={restoreFocusAfterFolderControlRemoval}
                      needsWorkspaceChoice={showPicker && selected && !target}
                      onSelect={(enabled, workspace) => onSelect(group.id, enabled, workspace)}
                    />
                  </div>
                )}
              </div>
            )
          })
        ) : emptyState === undefined ? (
          <p className="cloud-empty type-body text-onboarding-muted">
            No selectable folders found in your available sessions.
          </p>
        ) : (
          emptyState
        )}
        {folderAccess}
      </div>
      {checkingMore && (
        <div className="cloud-folder-loading-row px-4 py-2 type-callout text-onboarding-muted">
          <div
            ref={observeCheckingMore}
            aria-hidden
            className="flex w-fit max-w-full items-center gap-2"
          >
            <LoaderCircle size={14} className="shrink-0 motion-safe:animate-spin" />
            <span>Checking more folders…</span>
          </div>
        </div>
      )}
    </ScrollPane>
  )
}
/** Show a local folder in the platform file manager without changing its sync choice. */
function CloudFolderPath({
  path,
  displayPath,
  onOpen,
}: {
  path: string
  displayPath: string
  onOpen: () => Promise<void>
}) {
  const [failed, setFailed] = useState(false)
  const platform = detectPlatform()
  const label =
    platform === "macos"
      ? "Show in Finder"
      : platform === "windows"
        ? "Show in File Explorer"
        : "Show in file manager"
  return (
    <span className="min-w-0">
      <button
        type="button"
        ref={restoreFocusAfterFolderControlRemoval}
        aria-label={`${label} – ${displayPath}`}
        title={`${label} · ${path}`}
        className="cloud-folder-path block! min-h-0! max-w-full truncate rounded-control! p-0! text-left hover:text-onboarding-ink focus-visible:text-onboarding-ink"
        onClick={async () => {
          setFailed(false)
          try {
            await onOpen()
          } catch {
            setFailed(true)
          }
        }}
      >
        {displayPath}
      </button>
      {failed && (
        <span role="alert" className="block type-footnote text-system-red-text">
          Couldn’t open folder.
        </span>
      )}
    </span>
  )
}

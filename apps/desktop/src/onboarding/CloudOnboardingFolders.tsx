import {
  Check,
  ChevronDown,
  Folder,
  FolderGit2,
  GitBranch,
  LoaderCircle,
  MessageSquare,
} from "lucide-react"
import { useCallback, useState } from "react"
import { siGithub } from "simple-icons"
import { detectPlatform } from "../lib/platform"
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

const chooseWorkspace = ":choose-workspace"

/** Use the same unambiguous team match for ordering and the organization badge. */
function matchingCloudTeam(
  githubOrganization: string | undefined,
  workspaces: readonly CloudWorkspace[] | undefined,
): CloudWorkspace | undefined {
  if (!githubOrganization) return
  const organization = githubOrganization.toLowerCase()
  const matches = workspaces?.filter(
    (workspace) =>
      workspace.kind === "team" && workspace.githubOrganization?.toLowerCase() === organization,
  )
  return matches?.length === 1 ? matches[0] : undefined
}

/** Order the completed folder list for display. Consent uses the original order. */
export function orderOnboardingProjectGroups(
  groups: readonly CloudProjectGroup[],
  workspaces: readonly CloudWorkspace[] | undefined,
): CloudProjectGroup[] {
  const matched: CloudProjectGroup[] = []
  const others: CloudProjectGroup[] = []
  for (const group of groups) {
    const bucket = matchingCloudTeam(group.githubOrganization, workspaces) ? matched : others
    bucket.push(group)
  }
  const names = new Intl.Collator(undefined, { sensitivity: "base" })
  const compare = (a: CloudProjectGroup, b: CloudProjectGroup) =>
    names.compare(a.name, b.name) || a.path.localeCompare(b.path) || a.id.localeCompare(b.id)
  return [...matched.sort(compare), ...others.sort(compare)]
}

/** Show the main path and counts. Keep raw paths as selection authority. */
export function CloudProjectFolderSummary({
  group,
  homeDirectory,
  id,
  stackPath = false,
  compact = false,
  showCountTooltips = false,
  onOpenFolder,
}: {
  group: CloudProjectGroup
  homeDirectory?: string | null | undefined
  /** Connect the row's selection control to its path and counts. */
  id?: string | undefined
  /** Give the full path a wrapping line above the counts. */
  stackPath?: boolean
  compact?: boolean
  /** Explain the counts and reveal worktree paths during onboarding. */
  showCountTooltips?: boolean
  /** Open the displayed path only when desktop discovery authorizes it. */
  onOpenFolder?: (() => Promise<void>) | undefined
}) {
  const sessionLabel =
    group.sessionCount == null
      ? "Count unavailable"
      : `${group.sessionCount} ${group.sessionCount === 1 ? "session" : "sessions"}`
  const worktreeLabel =
    group.worktreeCount > 0
      ? `${group.worktreeCount} ${group.worktreeCount === 1 ? "worktree" : "worktrees"}`
      : null
  const sessionCount = (
    <span
      className="cloud-folder-count inline-flex shrink-0 items-center gap-1"
      tabIndex={showCountTooltips ? 0 : undefined}
    >
      <MessageSquare size={12} aria-hidden />
      <span className="whitespace-nowrap">{sessionLabel}</span>
    </span>
  )
  const multipleClones = (group.cloneCount ?? 0) > 1
  const cloneLabel = multipleClones ? `${group.cloneCount} clones` : null
  const linkedFoldersLabel = [cloneLabel, worktreeLabel].filter(Boolean).join(" · ")
  const separator = (
    <span aria-hidden className="cloud-folder-metadata-separator text-label-tertiary">
      ·
    </span>
  )
  const worktreeCount = (
    <span
      className="inline-flex shrink-0 items-center gap-1 whitespace-nowrap"
      tabIndex={showCountTooltips ? 0 : undefined}
    >
      <GitBranch size={12} aria-hidden />
      {cloneLabel}
      {cloneLabel && worktreeLabel && separator}
      {worktreeLabel}
    </span>
  )
  const worktreePaths = showCountTooltips
    ? group.memberPaths.filter((path) => multipleClones || path !== group.path)
    : []
  return (
    <div
      id={id}
      className={`cloud-folder-summary flex min-w-0 items-center gap-1 text-label-secondary${compact ? " overflow-hidden type-footnote" : stackPath ? " flex-wrap type-callout" : " type-callout"}`}
      aria-description={[group.path, sessionLabel, linkedFoldersLabel]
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
          className={stackPath ? "min-w-0 basis-full wrap-anywhere" : "min-w-0 truncate"}
          title={group.path}
        >
          {cloudDisplayPath(group.path, homeDirectory)}
        </span>
      )}
      {!stackPath && separator}
      {showCountTooltips ? (
        <Tooltip
          label={
            group.sessionCount == null
              ? "Antiburn could not determine the session count for this folder."
              : "Sessions Antiburn found for this project."
          }
        >
          {sessionCount}
        </Tooltip>
      ) : (
        sessionCount
      )}
      {linkedFoldersLabel && (
        <>
          {separator}
          {showCountTooltips ? (
            <Tooltip
              side="bottom"
              label={
                worktreePaths.length ? (
                  <span className="flex flex-col gap-1 wrap-anywhere">
                    <span>{multipleClones ? "Included folders" : "Linked worktrees"}</span>
                    {worktreePaths.map((path) => (
                      <span key={path}>{cloudDisplayPath(path, homeDirectory)}</span>
                    ))}
                  </span>
                ) : (
                  "Linked worktree paths are unavailable."
                )
              }
            >
              {worktreeCount}
            </Tooltip>
          ) : (
            worktreeCount
          )}
        </>
      )}
    </div>
  )
}

/** Choose this folder's destination. The caller owns approval and content consent. */
export function CloudFolderSyncControl({
  label,
  descriptionId,
  selected,
  disabled,
  workspaces,
  destinationId,
  selectedWorkspace,
  typedWorkspaceLabels = false,
  forceWorkspacePicker = false,
  wrapWorkspaceLabel = false,
  workspaceLabel,
  needsWorkspaceChoice = false,
  alwaysChooseWorkspace = false,
  onSelect,
}: {
  label: string
  descriptionId: string
  selected: boolean
  disabled: boolean
  workspaces?: readonly CloudWorkspace[] | undefined
  destinationId?: string | undefined
  selectedWorkspace?: string | undefined
  /** Show the workspace type and limit dropdown width without changing selection behavior. */
  typedWorkspaceLabels?: boolean
  forceWorkspacePicker?: boolean
  /** Wrap the selected label while keeping the native select as the only control. */
  wrapWorkspaceLabel?: boolean
  /** Use the caller's destination labels in both the native menu and the selected value. */
  workspaceLabel?: (workspace: CloudWorkspace) => string
  /** Ask for a destination when a checked draft has no workspace binding. */
  needsWorkspaceChoice?: boolean
  alwaysChooseWorkspace?: boolean
  onSelect: (selected: boolean, destination?: string) => void
}) {
  const unavailableChoice =
    selectedWorkspace && !workspaces?.some((workspace) => workspace.id === selectedWorkspace)
  if (
    alwaysChooseWorkspace ||
    (destinationId &&
      (forceWorkspacePicker || (workspaces?.length ?? 0) > 1 || unavailableChoice))
  ) {
    const value = needsWorkspaceChoice
      ? chooseWorkspace
      : selected
        ? (selectedWorkspace ?? destinationId)
        : ""
    const options = [
      { id: "", label: "Don't sync" },
      ...(needsWorkspaceChoice
        ? [{ id: chooseWorkspace, label: "Choose a workspace", disabled: true }]
        : []),
      ...(unavailableChoice
        ? [{ id: selectedWorkspace, label: "Selected workspace unavailable", disabled: true }]
        : []),
      ...(workspaces?.map((workspace) => ({
        id: workspace.id,
        label:
          workspaceLabel?.(workspace) ??
          (typedWorkspaceLabels ? cloudWorkspaceLabel(workspace) : workspace.name),
      })) ?? []),
    ]
    const picker = (
      <select
        aria-label={label}
        aria-describedby={descriptionId}
        title={forceWorkspacePicker ? options.find(({ id }) => id === value)?.label : undefined}
        className={
          wrapWorkspaceLabel
            ? "absolute inset-0 h-full w-full cursor-pointer opacity-0 disabled:cursor-default"
            : `rounded-control bg-surface-card px-2 py-1 type-footnote text-label${forceWorkspacePicker ? " max-w-36 truncate" : typedWorkspaceLabels ? " min-h-8 min-w-0 max-w-[min(100%,12rem)] truncate" : ""}`
        }
        value={value}
        disabled={disabled}
        onChange={(event) => {
          const target = event.currentTarget.value
          if (target === "") onSelect(false)
          else if (workspaces?.some((workspace) => workspace.id === target))
            onSelect(true, target)
        }}
      >
        {options.map((option) => (
          <option key={option.id} value={option.id} disabled={"disabled" in option}>
            {option.label}
          </option>
        ))}
      </select>
    )
    if (!wrapWorkspaceLabel) return picker
    return (
      <div
        className={`relative flex min-h-8 min-w-0 max-w-full items-center gap-2 rounded-control bg-surface-card px-2 py-1 type-footnote text-label has-[:focus-visible]:outline-2 has-[:focus-visible]:outline-accent-fill ${disabled ? "opacity-50" : ""}`}
      >
        <span className="min-w-0 wrap-anywhere" aria-hidden="true">
          {options.find(({ id }) => id === value)?.label}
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
      onCheckedChange={onSelect}
    />
  )
}

/** Distinguish workspace types, even when their names match. */
export function cloudWorkspaceLabel({ kind, name }: Pick<CloudWorkspace, "kind" | "name">) {
  if (kind === "team") return `Team workspace: ${name}`
  return name.trim().toLowerCase() === "personal"
    ? "Personal workspace"
    : `Personal workspace: ${name}`
}

/** Keep labels consistent between the onboarding picker and selection summary. */
export function cloudOnboardingDestinationLabel({ kind, name }: CloudWorkspace) {
  return kind === "team" ? `Team: ${name}` : "Personal"
}

export function SessionFolderIdentity({
  group,
  homeDirectory,
  descriptionId,
  workspaces,
  autoSelected = false,
  stackPath = false,
  compact = false,
  showCountTooltips = false,
  onOpenFolder,
}: {
  group: CloudProjectGroup
  homeDirectory?: string | null | undefined
  descriptionId?: string
  workspaces?: readonly CloudWorkspace[] | undefined
  autoSelected?: boolean
  stackPath?: boolean
  compact?: boolean
  showCountTooltips?: boolean
  onOpenFolder?: (() => Promise<void>) | undefined
}) {
  const ProjectIcon = group.isRepository || group.githubOrganization ? FolderGit2 : Folder
  const projectType = ProjectIcon === FolderGit2 ? "Git repository" : "Folder with sessions"
  const matchingTeam = matchingCloudTeam(group.githubOrganization, workspaces)
  return (
    <>
      <Tooltip label={projectType}>
        <span
          className="inline-flex shrink-0 text-label-secondary"
          role="img"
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
              compact
                ? "min-w-0 truncate type-callout font-medium"
                : stackPath
                  ? "min-w-0 wrap-anywhere type-callout font-medium"
                  : "min-w-0 truncate type-title-3 font-medium!"
            }
            title={compact ? group.name : undefined}
          >
            {group.name}
          </strong>
          {matchingTeam && (
            <Tooltip
              label={
                `This repository is in ${matchingTeam.name}’s GitHub organization.` +
                (autoSelected
                  ? ` We selected ${cloudOnboardingDestinationLabel(matchingTeam)} for this repository. You can change it before syncing.`
                  : "")
              }
              interactive
            >
              <button
                type="button"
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
          compact={compact}
          showCountTooltips={showCountTooltips}
          onOpenFolder={onOpenFolder}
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
  checkingMore = false,
  onCheckingMoreVisibility,
  disabled = false,
  homeDirectory,
  workspaces,
  destinationId,
  targets,
  savedDestinations,
  suggestedProjectIds,
  onOpenFolder,
  onSelect,
}: {
  groups: readonly CloudProjectGroup[]
  choices: CloudProjectChoices
  checkingMore?: boolean
  onCheckingMoreVisibility?: (visible: boolean) => void
  disabled?: boolean
  homeDirectory?: string | null | undefined
  workspaces?: readonly CloudWorkspace[] | undefined
  destinationId?: string | undefined
  targets?: Readonly<Record<string, string>> | undefined
  /** Name the saved destination for folders outside the onboarding batch. */
  savedDestinations?: ReadonlyMap<string, string>
  suggestedProjectIds?: ReadonlySet<string> | undefined
  onOpenFolder?: ((projectId: string) => Promise<void>) | undefined
  onSelect: (projectId: string, selected: boolean, destination?: string) => void
}) {
  const observeCheckingMore = useCallback(
    (cue: HTMLDivElement | null) => {
      const viewport = cue?.closest(".ui-scroll-viewport")
      if (!cue || !viewport || !onCheckingMoreVisibility) return
      if (typeof IntersectionObserver === "undefined") {
        onCheckingMoreVisibility(false)
        return
      }
      const bounds = cue.getBoundingClientRect()
      const clip = viewport.getBoundingClientRect()
      onCheckingMoreVisibility(
        clip.height === 0 || (bounds.top >= clip.top && bounds.bottom <= clip.bottom),
      )
      const visibleThreshold = 0.99
      const observer = new IntersectionObserver(
        (entries) =>
          onCheckingMoreVisibility(
            (entries.at(-1)?.intersectionRatio ?? 0) >= visibleThreshold,
          ),
        { root: viewport, threshold: visibleThreshold },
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
      <div data-cloud-folder-rows>
        {groups.length ? (
          groups.map((group) => {
            const descriptionId = `cloud-folder-${encodeURIComponent(group.id)}`
            const target = targets?.[group.id]
            const unavailable =
              !!target && !workspaces?.some((workspace) => workspace.id === target)
            const selectedForSync =
              choices[group.id] === true && group.captureSupported === true
            const savedDestination = savedDestinations?.get(group.id)
            const autoSelected =
              !savedDestination && suggestedProjectIds?.has(group.id) === true
            return (
              <div key={group.id} className="cloud-folder-row cloud-folder-project-row">
                <SessionFolderIdentity
                  group={group}
                  homeDirectory={homeDirectory}
                  descriptionId={descriptionId}
                  workspaces={workspaces}
                  autoSelected={autoSelected}
                  showCountTooltips
                  onOpenFolder={
                    group.canOpen && onOpenFolder ? () => onOpenFolder(group.id) : undefined
                  }
                />
                {savedDestination ? (
                  <span className="cloud-folder-destination type-callout text-onboarding-muted">
                    {(group.cloneCount ?? 0) > 1
                      ? `This group has saved sync settings for ${savedDestination}. Manage them in Settings.`
                      : `Sync is already set up for ${savedDestination}. Manage it in Settings.`}
                  </span>
                ) : (
                  <div className="cloud-folder-destination cloud-folder-picker relative">
                    <span
                      className="cloud-folder-selection-check pointer-events-none absolute inset-y-0 left-0 grid w-3.5 place-items-center text-brand"
                      data-selected={selectedForSync && !!target && !unavailable}
                      aria-hidden
                    >
                      <Check size={14} />
                    </span>
                    <CloudFolderSyncControl
                      label={`Sync destination for ${group.name}: ${group.path}`}
                      descriptionId={descriptionId}
                      selected={selectedForSync}
                      disabled={disabled || !group.captureSupported}
                      workspaces={workspaces}
                      destinationId={destinationId}
                      selectedWorkspace={target}
                      workspaceLabel={cloudOnboardingDestinationLabel}
                      wrapWorkspaceLabel
                      alwaysChooseWorkspace
                      needsWorkspaceChoice={selectedForSync && !target}
                      onSelect={(enabled, workspace) => onSelect(group.id, enabled, workspace)}
                    />
                  </div>
                )}
              </div>
            )
          })
        ) : (
          <p className="cloud-empty type-body text-onboarding-muted">
            No selectable folders found in your available sessions.
          </p>
        )}
      </div>
      {checkingMore && (
        <div className="cloud-folder-loading-row px-4 py-2 type-callout text-onboarding-muted">
          <div
            ref={observeCheckingMore}
            aria-hidden="true"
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
        <span role="alert" className="block type-footnote text-onboarding-muted">
          Couldn’t open folder.
        </span>
      )}
    </span>
  )
}

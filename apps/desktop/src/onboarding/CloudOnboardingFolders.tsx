import { Check, ChevronDown, Folder, FolderGit2, GitBranch, MessageSquare } from "lucide-react"
import { useState } from "react"
import { siGithub } from "simple-icons"
import { detectPlatform } from "../lib/platform"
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
  showCountTooltips = false,
  onOpenFolder,
}: {
  group: CloudProjectGroup
  homeDirectory?: string | null | undefined
  /** Connect the row's selection control to its path and counts. */
  id?: string
  /** Give the full path a wrapping line above the counts. */
  stackPath?: boolean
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
      className={`cloud-folder-summary flex min-w-0 items-center gap-1 type-callout text-label-secondary${stackPath ? " flex-wrap" : ""}`}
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
  wrapWorkspaceLabel = false,
  workspaceLabel,
  needsWorkspaceChoice = false,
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
  /** Wrap the selected label while keeping the native select as the only control. */
  wrapWorkspaceLabel?: boolean
  /** Use the caller's destination labels in both the native menu and the selected value. */
  workspaceLabel?: (workspace: CloudWorkspace) => string
  /** Ask for a destination when a checked draft has no workspace binding. */
  needsWorkspaceChoice?: boolean
  onSelect: (selected: boolean, destination?: string) => void
}) {
  const unavailableChoice =
    selectedWorkspace && !workspaces?.some((workspace) => workspace.id === selectedWorkspace)
  if (destinationId && ((workspaces?.length ?? 0) > 1 || unavailableChoice)) {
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
        className={
          wrapWorkspaceLabel
            ? "absolute inset-0 h-full w-full cursor-pointer opacity-0 disabled:cursor-default"
            : `rounded-control bg-surface-card px-2 py-1 type-footnote text-label${typedWorkspaceLabels ? " min-h-8 min-w-0 max-w-[min(100%,12rem)] truncate" : ""}`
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
  suggestedProjectIds,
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
  /** Name the saved destination for folders outside the onboarding batch. */
  savedDestinations?: ReadonlyMap<string, string>
  suggestedProjectIds?: ReadonlySet<string> | undefined
  onOpenFolder?: ((projectId: string) => Promise<void>) | undefined
  onSelect: (projectId: string, selected: boolean, destination?: string) => void
}) {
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
            const showPicker = !!destinationId && ((workspaces?.length ?? 0) > 1 || unavailable)
            const selected = choices[group.id] ?? !showPicker
            const selectedForSync = selected && (!showPicker || group.captureSupported === true)
            const savedDestination = savedDestinations?.get(group.id)
            const ProjectIcon =
              group.isRepository || group.githubOrganization ? FolderGit2 : Folder
            const projectType =
              ProjectIcon === FolderGit2 ? "Git repository" : "Folder with sessions"
            const matchingTeam = matchingCloudTeam(group.githubOrganization, workspaces)
            const autoSelected =
              !savedDestination && suggestedProjectIds?.has(group.id) === true
            return (
              <div key={group.id} className="cloud-folder-row cloud-folder-project-row">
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
                    <strong className="min-w-0 truncate type-title-3 font-medium!">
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
                          className="h-4.5 min-h-0! min-w-0 max-w-[50%] gap-1! rounded-full! bg-surface-card px-1.5! py-0! type-footnote text-onboarding-muted hover:text-onboarding-ink focus-visible:text-onboarding-ink"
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
                    showCountTooltips
                    onOpenFolder={
                      group.canOpen && onOpenFolder ? () => onOpenFolder(group.id) : undefined
                    }
                  />
                </div>
                {savedDestination ? (
                  <span className="cloud-folder-destination type-callout text-onboarding-muted">
                    {(group.cloneCount ?? 0) > 1
                      ? `This group has saved sync settings for ${savedDestination}. Manage them in Settings.`
                      : `Sync is already set up for ${savedDestination}. Manage it in Settings.`}
                  </span>
                ) : (
                  <div
                    className={
                      showPicker
                        ? "cloud-folder-destination cloud-folder-picker relative"
                        : "flex shrink-0 items-center"
                    }
                  >
                    {showPicker && (
                      <span
                        className="cloud-folder-selection-check pointer-events-none absolute inset-y-0 left-0 grid w-3.5 place-items-center text-brand"
                        data-selected={selectedForSync && !!target && !unavailable}
                        aria-hidden
                      >
                        <Check size={14} />
                      </span>
                    )}
                    <CloudFolderSyncControl
                      label={`${showPicker ? "Sync destination for" : "Sync"} ${group.name}: ${group.path}`}
                      descriptionId={descriptionId}
                      selected={selectedForSync}
                      disabled={disabled || (showPicker && !group.captureSupported)}
                      workspaces={workspaces}
                      destinationId={destinationId}
                      selectedWorkspace={target}
                      workspaceLabel={cloudOnboardingDestinationLabel}
                      wrapWorkspaceLabel
                      needsWorkspaceChoice={
                        showPicker && selected && group.captureSupported === true && !target
                      }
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

import { confirm } from "@tauri-apps/plugin-dialog"
import { Folder, FolderPlus, Trash2 } from "lucide-react"
import { useRef, useState } from "react"

import { MiddleTruncatedPath } from "../../../../components/presentation/MiddleTruncatedPath"
import { Tooltip } from "../../../../components/presentation/Tooltip"
import { WslOriginBadge } from "../../../../components/presentation/WslOriginBadge"
import { Card } from "../../../../components/ui/Card"
import { PushButton } from "../../../../components/ui/PushButton"
import { ToggleSwitch } from "../../../../components/ui/ToggleSwitch"
import {
  cloudDisplayPath,
  type CloudProjectGroup,
  type CloudWorkspace,
} from "../../../../lib/cloud"
import type { LocalRepositoryItem } from "../../../../lib/types/repository"
import {
  cloudUploadStatusUnknown,
  teamFoldersToConfirm,
  type CloudSession,
  type CloudViewSnapshot,
} from "../../../../onboarding/CloudSession"
import {
  CloudFolderSyncControl,
  SessionFolderIdentity,
  cloudOnboardingDestinationLabel,
} from "../../../../onboarding/CloudOnboardingFolders"
import { SettingsSectionGroup, SettingsToggleRow } from "../../../settings/SettingsSearchRows"
import type { SourcesSession, SourcesSnapshot } from "./SourcesSession"

function localGroup(item: LocalRepositoryItem): CloudProjectGroup {
  return {
    id: item.key,
    name: item.repoName || item.fullName,
    path: item.repoRoot ?? item.suspectedPath ?? "",
    memberPaths: [],
    sessionCount: item.sessionCount ?? null,
    worktreeCount: item.worktreeCount ?? 0,
    isRepository: item.isRepository !== false,
  }
}

function projectRows(local: LocalRepositoryItem[], discovered: CloudProjectGroup[]) {
  const byPath = new Map<string, CloudProjectGroup>()
  for (const group of discovered) {
    for (const path of [group.path, ...group.memberPaths]) {
      if (!byPath.has(path)) byPath.set(path, group)
    }
  }
  const byId = new Map<
    string,
    { key: string; group: CloudProjectGroup; items: LocalRepositoryItem[]; discovered: boolean }
  >()
  for (const item of local) {
    const group = item.repoRoot && !item.wslDistro ? byPath.get(item.repoRoot) : undefined
    if (!group) {
      byId.set(item.key, {
        key: item.key,
        group: localGroup(item),
        items: [item],
        discovered: false,
      })
      continue
    }
    const existing = byId.get(group.id)
    if (existing) existing.items.push(item)
    else byId.set(group.id, { key: item.key, group, items: [item], discovered: true })
  }
  for (const group of discovered) {
    if (!byId.has(group.id))
      byId.set(group.id, { key: group.id, group, items: [], discovered: true })
  }
  return [...byId.values()]
}

const rowClass = "flex flex-wrap items-center gap-x-3 gap-y-2 px-3 py-2"
const actionClass = "ms-auto flex max-w-full flex-wrap items-center justify-end gap-3"
const identityClass = "flex min-w-0 grow basis-48 items-start gap-3"

export function SessionFoldersSection({
  id,
  sources,
  local,
  cloud,
  value,
  includeNonRepoFolders,
  onIncludeNonRepoFoldersChange,
}: {
  id: string
  sources: SourcesSession
  local: SourcesSnapshot
  cloud: CloudSession
  value: CloudViewSnapshot | null
  includeNonRepoFolders: boolean
  onIncludeNonRepoFoldersChange: (enabled: boolean) => void
}) {
  const pendingAction = useRef(false)
  const [syncPending, setSyncPending] = useState(false)
  const [scanPending, setScanPending] = useState<string | null>(null)
  const [actionError, setActionError] = useState<{
    key: string
    accountId?: string | undefined
  } | null>(null)
  const connection = value?.cloud.destination
  const personal =
    value?.cloud.status === "signed_in" && connection?.kind === "personal"
      ? connection
      : undefined
  const projects = personal ? value?.projects : undefined
  const workspaces: readonly CloudWorkspace[] = personal
    ? (projects?.workspaces ?? [personal])
    : []
  const available = (projects?.groups ?? []).filter(
    (group) =>
      (group.captureSupported && !group.discoveryStale && group.groupingComplete !== false) ||
      cloud.settingsFolderDestinations(group.id).length > 0,
  )
  const rows = projectRows(
    local.repositories.filter((item) => includeNonRepoFolders || item.isRepository !== false),
    available,
  )
  const policies =
    personal && value
      ? [[personal.id, value.ongoing] as const, ...Object.entries(value.teamStatuses ?? {})]
      : []
  const nameFor = (destination: string) => {
    const workspace = workspaces.find((item) => item.id === destination)
    if (workspace) return cloudOnboardingDestinationLabel(workspace)
    const name = value?.teamStatuses?.[destination]?.workspaceName
    return name ? `Team: ${name}` : "Team workspace unavailable"
  }
  const mergedDestinations = new Map(
    available.map((group) => {
      const destinations = cloud.settingsFolderDestinations(group.id)
      return [group.id, destinations.length === 1 ? destinations[0] : undefined]
    }),
  )
  const remaining = policies
    .flatMap(([destination, policy]) =>
      (policy?.savedFolders ?? []).flatMap((saved) => {
        const merged = rows.some(
          ({ group, discovered }) =>
            discovered &&
            mergedDestinations.get(group.id) === destination &&
            (group.path === saved.path || group.memberPaths.includes(saved.path)),
        )
        return merged ? [] : [{ ...saved, destination, revision: policy?.policyRevision }]
      }),
    )
    .sort((a, b) => a.path.localeCompare(b.path) || a.destination.localeCompare(b.destination))
  const syncBusy = syncPending || !!value?.busy
  const canGrant =
    value &&
    !cloudUploadStatusUnknown(value.ongoing) &&
    value.cloud.captureEnabled &&
    !value.cloud.setupError &&
    !projects?.loading &&
    !projects?.error

  async function applySync(key: string, group: CloudProjectGroup, destination?: string) {
    if (!value || !personal || syncBusy || pendingAction.current) return
    if (
      destination &&
      (projects?.loading ||
        group.discoveryStale ||
        group.groupingComplete === false ||
        !group.captureSupported)
    )
      return
    const failure = { key, accountId: value.cloud.identity?.id }
    const restore = document.activeElement
    pendingAction.current = true
    setSyncPending(true)
    setActionError(null)
    try {
      if (destination) {
        const moving = cloud.settingsFolderDestinations(group.id).length > 0
        const target = nameFor(destination)
        const related =
          (group.cloneCount ?? 0) > 1
            ? "its grouped clones and linked worktrees"
            : "its linked worktrees"
        const scope = `${group.path} and ${related}`
        const accepted = await confirm(
          moving
            ? `Stop syncing ${group.name} to its current destination and upload full sessions from ${scope} to ${target}?`
            : `Upload full sessions from ${scope} to ${target}?`,
          { title: moving ? "Change sync destination?" : "Sync this folder?", kind: "warning" },
        )
        if (!accepted) return
      }
      await cloud.changeSettingsFolder(value, group.id, destination ?? null)
      const destinations = cloud.settingsFolderDestinations(group.id)
      if (destination ? !destinations.includes(destination) : destinations.length > 0) {
        setActionError(failure)
      }
    } catch {
      setActionError(failure)
    } finally {
      pendingAction.current = false
      setSyncPending(false)
      requestAnimationFrame(() => {
        if (restore instanceof HTMLElement && document.activeElement === document.body)
          restore.focus()
      })
    }
  }

  async function runScan(key: string, change: () => Promise<void>) {
    setScanPending(key)
    try {
      await change()
    } finally {
      setScanPending(null)
    }
  }

  return (
    <SettingsSectionGroup
      searchId="sessionFolders"
      id={id}
      role="group"
      aria-label="Session folders"
      trailing={
        <PushButton className="gap-1.5" onClick={() => void sources.locate()}>
          <FolderPlus size={14} aria-hidden />
          Add a folder…
        </PushButton>
      }
    >
      <p className="px-1 type-footnote text-label-secondary">
        {personal
          ? "Add folders, turn local scanning on or off, and choose where to sync."
          : "Choose where Antiburn looks for sessions and which folders it scans."}
      </p>
      <Card divided={false}>
        <ul aria-label="Session folders" className="divide-y divide-separator">
          {rows.map(({ key, group, items, discovered }) => {
            const descriptionId = `${id}-${encodeURIComponent(group.id)}`
            const errorId = `${descriptionId}-sync-error`
            const hasError =
              actionError?.key === key && actionError.accountId === value?.cloud.identity?.id
            const availableLocal = items.filter((item) => item.status !== "not_cloned")
            const scanningAny = availableLocal.some((item) => item.enabled)
            const scanningSome = scanningAny && availableLocal.some((item) => !item.enabled)
            const scanStateId = `${descriptionId}-scan-state`
            const target = discovered ? mergedDestinations.get(group.id) : undefined
            const savedDestinations = discovered
              ? cloud.settingsFolderDestinations(group.id)
              : []
            const canGrantGroup =
              canGrant &&
              group.captureSupported &&
              !group.discoveryStale &&
              group.groupingComplete !== false
            const displayFolder =
              personal &&
              discovered &&
              savedDestinations.length <= 1 &&
              (target || canGrantGroup)
            return (
              <li key={key} className={rowClass}>
                <div className={identityClass}>
                  <SessionFolderIdentity
                    group={group}
                    descriptionId={descriptionId}
                    homeDirectory={value?.homeDirectory}
                    workspaces={workspaces}
                    compact
                    showCountTooltips
                  />
                </div>
                <div className={actionClass}>
                  {displayFolder && (
                    <CloudFolderSyncControl
                      label={`Sync destination for ${group.name}: ${group.path}`}
                      descriptionId={hasError ? `${descriptionId} ${errorId}` : descriptionId}
                      selected={!!target}
                      busy={syncBusy}
                      disabled={!canGrantGroup && !target}
                      destinationId={personal.id}
                      selectedWorkspace={target}
                      workspaces={
                        canGrantGroup
                          ? workspaces.filter(
                              (workspace) =>
                                workspace.id === target ||
                                projects?.loading ||
                                !value ||
                                !teamFoldersToConfirm(value, workspace.id),
                            )
                          : workspaces.filter((workspace) => workspace.id === target)
                      }
                      workspaceLabel={cloudOnboardingDestinationLabel}
                      forceWorkspacePicker
                      onSelect={(selected, workspace) =>
                        void applySync(key, group, selected ? workspace : undefined)
                      }
                    />
                  )}
                  {items.some((item) => item.wslDistro) && (
                    <WslOriginBadge distro={items[0]?.wslDistro} />
                  )}
                  {scanningSome && (
                    <span id={scanStateId} className="type-footnote text-label-secondary">
                      Some folders scanned
                    </span>
                  )}
                  {availableLocal.length ? (
                    <Tooltip label="Include this folder in local session scanning. Turning it off removes its locally indexed sessions.">
                      <span className="inline-flex">
                        <ToggleSwitch
                          aria-label={`Scan ${group.name} locally`}
                          aria-describedby={
                            scanningSome ? `${descriptionId} ${scanStateId}` : descriptionId
                          }
                          checked={scanningAny && !scanningSome}
                          disabled={scanPending !== null}
                          onCheckedChange={(enabled) =>
                            void runScan(group.id, () =>
                              sources.toggleRepositories(
                                availableLocal.filter((item) => item.enabled !== enabled),
                                enabled,
                              ),
                            )
                          }
                        />
                      </span>
                    </Tooltip>
                  ) : items.length ? (
                    <PushButton onClick={() => void sources.locate()}>Locate…</PushButton>
                  ) : !includeNonRepoFolders && group.isRepository === false ? null : (
                    <Tooltip label="This folder has not been indexed on this device.">
                      <span className="inline-flex">
                        <ToggleSwitch
                          aria-label={`Scan ${group.name} locally`}
                          checked={false}
                          onCheckedChange={() => {}}
                          disabled
                        />
                      </span>
                    </Tooltip>
                  )}
                </div>
                {hasError && (
                  <p
                    id={errorId}
                    role="alert"
                    className="basis-full text-right type-footnote text-system-red-text"
                  >
                    Could not update the sync destination for {group.name}. Try again.
                  </p>
                )}
              </li>
            )
          })}
          {local.scanRoots.map(({ path, enabled }) => {
            const name = path.split(/[\\/]/).filter(Boolean).at(-1) ?? path
            return (
              <li key={`root:${path}`} className={rowClass}>
                <div className={identityClass}>
                  <Folder size={20} aria-hidden className="shrink-0 text-label-secondary" />
                  <div className="min-w-0 flex-1">
                    <div className="flex min-w-0 items-center gap-2">
                      <div className="min-w-0 truncate type-callout font-medium" title={name}>
                        {name}
                      </div>
                      <span className="max-w-[50%] min-w-0 truncate rounded-full bg-surface-card px-1.5 type-footnote text-label-secondary">
                        Added by you
                      </span>
                    </div>
                    <div className="flex min-w-0 items-center gap-1 overflow-hidden type-footnote text-label-secondary">
                      <MiddleTruncatedPath
                        path={path}
                        displayPath={cloudDisplayPath(path, value?.homeDirectory)}
                      />
                    </div>
                  </div>
                </div>
                <div className={actionClass}>
                  <Tooltip label="Remove folder">
                    <button
                      type="button"
                      aria-label={`Remove folder ${path}`}
                      className="ui-push-button w-[var(--control-height-regular)] shrink-0 px-0 disabled:opacity-50"
                      disabled={scanPending !== null}
                      onClick={() => void runScan(path, () => sources.removeRoot(path))}
                    >
                      <Trash2 size={14} aria-hidden />
                    </button>
                  </Tooltip>
                  <Tooltip label="Search this location for sessions.">
                    <span className="inline-flex">
                      <ToggleSwitch
                        aria-label={`Scan search location ${path}`}
                        checked={enabled}
                        disabled={scanPending !== null}
                        onCheckedChange={(next) =>
                          void runScan(path, () => sources.toggleRoot(path, next))
                        }
                      />
                    </span>
                  </Tooltip>
                </div>
              </li>
            )
          })}
          {remaining.map(({ groupId, path, destination, revision }) => (
            <li key={`saved:${destination}:${groupId}`} className={rowClass}>
              <div className={identityClass}>
                <Folder size={20} aria-hidden className="shrink-0 text-label-secondary" />
                <div className="min-w-0 flex-1">
                  <MiddleTruncatedPath
                    path={path}
                    displayPath={cloudDisplayPath(path, value?.homeDirectory)}
                    className="max-w-full type-callout"
                  />
                  <div className="truncate type-footnote text-label-secondary">
                    Saved sync · {nameFor(destination)}
                  </div>
                </div>
              </div>
              <PushButton
                disabled={syncBusy || !revision}
                ariaLabel={`Stop syncing ${path} to ${nameFor(destination)}`}
                onClick={() => {
                  if (!value || !personal) return
                  void cloud
                    .setSavedProject(
                      value,
                      groupId,
                      false,
                      destination === personal.id ? undefined : destination,
                    )
                    .then(() => {
                      if (document.activeElement === document.body)
                        document.getElementById(id)?.focus()
                    })
                }}
              >
                Don’t sync
              </PushButton>
            </li>
          ))}
        </ul>
        {personal && value?.loaded && cloudUploadStatusUnknown(value.ongoing) && (
          <p role="status" className="px-3 py-2 type-footnote text-label-secondary">
            Sync status unavailable
          </p>
        )}
        {rows.length === 0 && local.scanRoots.length === 0 && remaining.length === 0 && (
          <div className="flex flex-wrap items-center gap-2 px-3 py-2">
            <p role="status" className="type-footnote text-label-secondary">
              {local.scanning || projects?.loading
                ? "Checking folders…"
                : "No session folders found."}
            </p>
            {value?.cloud.captureEnabled &&
              !value.cloud.setupError &&
              !value.error &&
              projects?.loaded &&
              projects.groups.length === 0 &&
              !projects.error &&
              !projects.partial &&
              !projects.hasMore &&
              !projects.loading &&
              !local.scanning && (
                <PushButton disabled={syncBusy} onClick={() => void cloud.loadProjects()}>
                  Check folders again
                </PushButton>
              )}
          </div>
        )}
        {projects?.hasMore && (
          <div className="border-t border-separator px-3 py-2">
            <PushButton disabled={syncBusy} onClick={() => void cloud.loadMoreProjects()}>
              Load more folders
            </PushButton>
          </div>
        )}
        {local.folderError && (
          <p role="alert" className="px-3 py-2 type-footnote text-label">
            {local.folderError}
          </p>
        )}
      </Card>
      <Card>
        <SettingsToggleRow
          searchId="sourceNonRepoFolders"
          description="Counts sessions started in a folder that isn’t a repository. Burn checks still need a repository."
          checked={includeNonRepoFolders}
          onChange={onIncludeNonRepoFoldersChange}
        />
      </Card>
    </SettingsSectionGroup>
  )
}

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
  cloudFolderLocalOnlyReason,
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
} from "../../../../onboarding/CloudOnboardingFolders"
import { cloudCaptureUnsupported } from "../../../../onboarding/cloudProjectScope"
import { changeFolderWithFocus } from "../../../../onboarding/cloudFolderFocus"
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

const folderRowKey = (path: string) => `folder:${path}`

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
    const path = !item.wslDistro ? item.repoRoot : undefined
    const group = path ? byPath.get(path) : undefined
    if (!group) {
      byId.set(item.key, {
        key: path ? folderRowKey(path) : item.key,
        group: localGroup(item),
        items: [item],
        discovered: false,
      })
      continue
    }
    const existing = byId.get(group.id)
    if (existing) existing.items.push(item)
    else
      byId.set(group.id, {
        key: folderRowKey(group.path),
        group,
        items: [item],
        discovered: true,
      })
  }
  for (const group of discovered) {
    if (!byId.has(group.id))
      byId.set(group.id, { key: folderRowKey(group.path), group, items: [], discovered: true })
  }
  return [...byId.values()]
}

const rowClass = "flex flex-wrap items-center gap-x-3 gap-y-2 px-3 py-2"
const actionClass = "ms-auto flex max-w-full flex-wrap items-center justify-end gap-3"
const syncColumnClass = "flex w-36 max-w-full shrink-0 flex-col items-end gap-1"
const identityClass = "flex min-w-0 grow basis-48 items-start gap-3"

type SessionFoldersProps = {
  id: string
  sources: SourcesSession
  local: SourcesSnapshot
  cloud: CloudSession
  value: CloudViewSnapshot | null
  includeNonRepoFolders: boolean
  onIncludeNonRepoFoldersChange: (enabled: boolean) => void
}

function folderAccount(value: CloudViewSnapshot | null) {
  const account = value?.cloud
  return account?.status === "signed_in" &&
    account.identity &&
    account.destination?.kind === "personal"
    ? JSON.stringify([
        account.identity.id,
        account.destination.id,
        account.grantId,
        account.grantExpiresAt,
      ])
    : ""
}

/** Reset folder edits when the signed-in account or device grant changes. */
export function SessionFoldersSection(props: SessionFoldersProps) {
  const pendingScans = useRef(new Set<string>())
  const [scanPending, setScanPending] = useState(new Set<string>())
  const scanWrites = useRef(Promise.resolve())

  async function runScan(key: string, change: () => Promise<void>) {
    if (pendingScans.current.has(key)) return
    pendingScans.current.add(key)
    setScanPending(new Set(pendingScans.current))
    // Scan writes return the full list. Apply them in order.
    const result = scanWrites.current.then(change)
    scanWrites.current = result.catch(() => {})
    try {
      await result
    } finally {
      pendingScans.current.delete(key)
      setScanPending(new Set(pendingScans.current))
    }
  }

  return (
    <AccountSessionFolders
      key={folderAccount(props.value)}
      scanPending={scanPending}
      runScan={runScan}
      {...props}
    />
  )
}

type FolderAction = {
  phase: "confirming" | "saving" | "failed"
  destination: string | null
  previous?: string
}

const savedFolderKey = (destination: string, groupId: string) =>
  `saved:${destination}:${groupId}`

function AccountSessionFolders({
  id,
  sources,
  local,
  cloud,
  value,
  includeNonRepoFolders,
  onIncludeNonRepoFoldersChange,
  scanPending,
  runScan,
}: SessionFoldersProps & {
  scanPending: ReadonlySet<string>
  runScan: (key: string, change: () => Promise<void>) => Promise<void>
}) {
  const pendingActions = useRef(new Set<string>())
  const folderList = useRef<HTMLUListElement>(null)
  const [actions, setActions] = useState(new Map<string, FolderAction>())
  const [rowOrder, setRowOrder] = useState<string[]>([])
  const connection = value?.cloud.destination
  const personal =
    value?.cloud.status === "signed_in" && connection?.kind === "personal"
      ? connection
      : undefined
  const projects = personal ? value?.projects : undefined
  const workspaces: readonly CloudWorkspace[] = personal
    ? (projects?.workspaces ?? [personal])
    : []
  const projectGroups = projects?.groups ?? []
  const localOnlyPaths = new Map<string, string>()
  const incompletePaths = new Set<string>()
  for (const group of projectGroups) {
    const reason = cloudFolderLocalOnlyReason(group)
    for (const path of [group.path, ...group.memberPaths]) {
      if (reason) localOnlyPaths.set(path, reason)
      if (group.groupingComplete === false) incompletePaths.add(path)
    }
  }
  const available = projectGroups.filter(
    (group) =>
      (group.captureSupported && !group.discoveryStale && group.groupingComplete !== false) ||
      group.previouslyEligible ||
      actions.has(folderRowKey(group.path)) ||
      cloud.settingsFolderDestinations(group.id).length > 0,
  )
  // A verified folder can arrive before its local scan setting. Its row keeps the same key.
  const order = new Map(rowOrder.map((key, index) => [key, index]))
  const rows = projectRows(
    local.repositories.filter((item) => includeNonRepoFolders || item.isRepository !== false),
    available,
  ).sort(
    (left, right) => (order.get(left.key) ?? order.size) - (order.get(right.key) ?? order.size),
  )
  if (rows.length !== rowOrder.length || rows.some(({ key }, index) => rowOrder[index] !== key))
    setRowOrder(rows.map(({ key }) => key))
  const policies =
    personal && value
      ? [[personal.id, value.ongoing] as const, ...Object.entries(value.teamStatuses ?? {})]
      : []
  const nameFor = (destination: string) => {
    const workspace = workspaces.find((item) => item.id === destination)
    if (workspace?.kind === "personal") return "Personal"
    const name = workspace?.name ?? value?.teamStatuses?.[destination]?.workspaceName
    return name ? `Team: ${name}` : "Team workspace unavailable"
  }
  const mergedDestinations = new Map(
    available.map((group) => {
      const destinations = cloud.settingsFolderDestinations(group.id)
      return [group.id, destinations.length === 1 ? destinations[0] : undefined]
    }),
  )
  const unmatchedSaved = policies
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
  const exactByPath = new Map<string, typeof unmatchedSaved>()
  for (const saved of unmatchedSaved) {
    const atPath = exactByPath.get(saved.path)
    if (atPath) atPath.push(saved)
    else exactByPath.set(saved.path, [saved])
  }
  const localPaths = new Set(
    rows.flatMap(({ discovered, group, items }) =>
      !discovered && items.some((item) => !item.wslDistro) ? [group.path] : [],
    ),
  )
  const remaining = unmatchedSaved.filter(
    ({ path }) => !localPaths.has(path) || exactByPath.get(path)?.length !== 1,
  )
  const discoveryChecking =
    !!value?.cloud.captureEnabled &&
    !value.cloud.setupError &&
    (!projects ||
      projects.loading ||
      projects.retrying ||
      (!!projects.paging && projects.paging !== "pending"))
  const discoveryComplete =
    value?.cloud.captureEnabled &&
    !value.cloud.setupError &&
    projects?.loaded &&
    !discoveryChecking &&
    !projects.error &&
    !projects.refreshError &&
    !projects.scopeInvalid &&
    !projects.partial &&
    !projects.hasMore
  const checkFailed = !!(
    projects?.error ||
    projects?.refreshError ||
    value?.cloud.setupError ||
    (projects?.partial && !projects.hasMore)
  )
  const canRetryCheck =
    personal &&
    checkFailed &&
    !discoveryChecking &&
    value?.cloud.setupError !== cloudCaptureUnsupported
  const canStageDestination =
    value?.cloud.captureEnabled && !value.cloud.setupError && !projects?.scopeInvalid

  function updateAction(key: string, action?: FolderAction) {
    setActions((current) => {
      const next = new Map(current)
      if (action) next.set(key, action)
      else next.delete(key)
      return next
    })
  }

  async function saveFolderChoice(
    key: string,
    action: Omit<FolderAction, "phase">,
    change: () => Promise<boolean>,
    approve?: () => Promise<boolean>,
  ) {
    if (pendingActions.current.has(key)) return
    const account = folderAccount(value)
    if (!account) return
    pendingActions.current.add(key)
    let settled: FolderAction | undefined
    await changeFolderWithFocus(document.activeElement, id, key, async () => {
      try {
        if (approve) {
          updateAction(key, { ...action, phase: "confirming" })
          if (!(await approve())) return
        }
        if (!folderList.current || folderAccount(cloud.getSnapshot()) !== account) return
        updateAction(key, { ...action, phase: "saving" })
        if (!(await change())) settled = { ...action, phase: "failed" }
      } catch {
        settled = { ...action, phase: "failed" }
      } finally {
        pendingActions.current.delete(key)
        if (folderAccount(cloud.getSnapshot()) === account) updateAction(key, settled)
      }
    })
  }

  function applySync(
    key: string,
    group: CloudProjectGroup,
    previous: string | undefined,
    destination: string | null,
  ) {
    if (!value || !personal) return
    if (
      destination &&
      (!canStageDestination ||
        !workspaces.some(({ id }) => id === destination) ||
        teamFoldersToConfirm(value, destination))
    )
      return
    if ((previous ?? null) === destination) return
    let confirmed = { group, context: value }
    const target = destination ? nameFor(destination) : ""
    void saveFolderChoice(
      key,
      { destination, ...(previous ? { previous } : {}) },
      async () => {
        if (
          destination &&
          !(await cloud.checkSettingsFolder(confirmed.context, confirmed.group, destination))
        )
          return false
        const [current, ...other] = cloud.settingsFolderDestinations(confirmed.group.id)
        if (current !== previous || other.length > 0) return false
        return cloud.changeSettingsFolder(confirmed.context, confirmed.group.id, destination)
      },
      destination
        ? async () => {
            if (!group.confirmationKey) {
              const checked = await cloud.checkSettingsFolder(value, group, destination)
              if (!checked) throw new Error("Could not check folder.")
              if (!folderList.current) return false
              confirmed = checked
            }
            const related =
              confirmed.group.repositoryWide || (confirmed.group.cloneCount ?? 0) > 1
                ? "matching clones and worktrees"
                : "linked worktrees"
            const moveNotice = previous
              ? `Sync to ${nameFor(previous)} will stop. Existing uploads stay there.\n\n`
              : ""
            const teamNotice =
              destination !== personal.id ? " Team owners and admins can read them." : ""
            return confirm(
              `${moveNotice}Upload full sessions from ${confirmed.group.path} and ${related} to ${target}?${teamNotice}`,
              {
                title: previous ? "Change sync destination?" : "Sync this folder?",
                kind: "warning",
              },
            )
          }
        : undefined,
    )
  }

  function stopSavedFolder(
    groupId: string,
    destination: string,
    key = savedFolderKey(destination, groupId),
  ) {
    if (!value || !personal) return
    const team = destination === personal.id ? undefined : destination
    void saveFolderChoice(key, { destination: null }, () =>
      cloud.stopSavedProject(value, groupId, team),
    )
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
        <ul ref={folderList} aria-label="Session folders" className="divide-y divide-separator">
          {rows.map(({ key, group, items, discovered }) => {
            const descriptionId = `${id}-${encodeURIComponent(group.id)}`
            const statusId = `${descriptionId}-sync-status`
            const availableLocal = items.filter((item) => item.status !== "not_cloned")
            const scanningAny = availableLocal.some((item) => item.enabled)
            const scanningSome = scanningAny && availableLocal.some((item) => !item.enabled)
            const scanStateId = `${descriptionId}-scan-state`
            const exact =
              !discovered && localPaths.has(group.path)
                ? exactByPath.get(group.path)
                : undefined
            const exactSaved = exact?.length === 1 ? exact[0] : undefined
            const savedTarget = discovered
              ? mergedDestinations.get(group.id)
              : exactSaved?.destination
            const action = actions.get(key)
            const saving = action?.phase === "saving"
            const confirming = action?.phase === "confirming"
            const choicePending = saving || confirming
            const hasError = action?.phase === "failed"
            const target =
              saving || confirming ? (action.destination ?? undefined) : savedTarget
            const previousPolicy = action?.previous
              ? action.previous === personal?.id
                ? value?.ongoing
                : value?.teamStatuses?.[action.previous]
              : undefined
            const savedDestinations = discovered
              ? cloud.settingsFolderDestinations(group.id)
              : (exact?.map(({ destination }) => destination) ?? [])
            const eligible =
              !!group.captureSupported &&
              !group.discoveryStale &&
              group.groupingComplete !== false
            const incomplete = group.discoveryStale || incompletePaths.has(group.path)
            const unavailableReason =
              value?.cloud.setupError === cloudCaptureUnsupported
                ? cloudCaptureUnsupported
                : !value?.cloud.captureEnabled && !value?.cloud.setupError
                  ? "Cloud capture is unavailable on this device."
                  : discoveryComplete && !incomplete
                    ? (localOnlyPaths.get(group.path) ??
                      "Antiburn found no sessions eligible for Cloud sync in this folder.")
                    : undefined
            const checkingLocalFolder =
              !unavailableReason &&
              !!value?.cloud.captureEnabled &&
              availableLocal.some((item) => item.repoRoot && !item.wslDistro)
            const canEditDestination =
              !!savedTarget || eligible || group.previouslyEligible || checkingLocalFolder
            const retryFolder =
              !eligible &&
              !unavailableReason &&
              (checkFailed || (incomplete && !projects?.hasMore)) &&
              !discoveryChecking
            const unavailableTarget = !!target && !workspaces.some(({ id }) => id === target)
            const savedWorkspaceName = target && value?.teamStatuses?.[target]?.workspaceName
            return (
              <li key={key} data-cloud-folder={key} className={rowClass} tabIndex={-1}>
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
                  {items.some((item) => item.wslDistro) && (
                    <WslOriginBadge distro={items[0]?.wslDistro} />
                  )}
                  {scanningSome && (
                    <span id={scanStateId} className="type-footnote text-label-secondary">
                      Some folders scanned
                    </span>
                  )}
                  {personal && (
                    <div className={syncColumnClass}>
                      {savedDestinations.length > 1 ? (
                        <span className="type-footnote text-label-secondary">Saved sync</span>
                      ) : canEditDestination ? (
                        <CloudFolderSyncControl
                          label={`Sync destination for ${group.name}: ${group.path}`}
                          descriptionId={
                            hasError || saving || confirming || retryFolder
                              ? `${descriptionId} ${statusId}`
                              : descriptionId
                          }
                          selected={!!target}
                          destinationId={personal.id}
                          selectedWorkspace={target}
                          selectedWorkspaceLabel={
                            unavailableTarget && savedWorkspaceName
                              ? `${savedWorkspaceName} (unavailable)`
                              : undefined
                          }
                          workspaces={workspaces.filter(
                            (workspace) =>
                              workspace.id === target ||
                              (!!value && !teamFoldersToConfirm(value, workspace.id)),
                          )}
                          choicePending={choicePending}
                          disableWorkspaceOptions={!canStageDestination}
                          disableOffOption={!!exactSaved && !exactSaved.revision}
                          forceWorkspacePicker
                          onSelect={(selected, workspace) => {
                            if (exactSaved && !selected)
                              stopSavedFolder(exactSaved.groupId, exactSaved.destination, key)
                            else if (!selected || workspace)
                              applySync(key, group, savedTarget, workspace ?? null)
                          }}
                        />
                      ) : unavailableReason ? (
                        <Tooltip label={unavailableReason}>
                          <span
                            tabIndex={0}
                            aria-description={unavailableReason}
                            className="type-footnote text-label-secondary"
                          >
                            Sync unavailable
                          </span>
                        </Tooltip>
                      ) : null}
                      {(saving || confirming) && (
                        <span
                          id={statusId}
                          role="status"
                          className="type-footnote text-label-secondary"
                        >
                          {saving ? "Saving…" : "Confirming…"}
                        </span>
                      )}
                      {retryFolder && !saving && !confirming ? (
                        <div className="flex flex-wrap items-center justify-end gap-1 type-footnote text-label-secondary">
                          <span id={hasError ? undefined : statusId} role="status">
                            Could not check folder.
                          </span>
                          <button
                            type="button"
                            className="ui-push-button"
                            data-folder-retry
                            onClick={(event) =>
                              void changeFolderWithFocus(
                                event.currentTarget,
                                id,
                                key,
                                cloud.retryFolderScope,
                              )
                            }
                          >
                            Retry
                          </button>
                        </div>
                      ) : !eligible &&
                        !unavailableReason &&
                        !group.previouslyEligible &&
                        !saving &&
                        !confirming &&
                        !savedTarget ? (
                        <span role="status" className="type-footnote text-label-secondary">
                          Checking…
                        </span>
                      ) : null}
                    </div>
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
                          disabled={scanPending.has(key)}
                          onCheckedChange={(enabled) =>
                            void runScan(key, () =>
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
                    id={statusId}
                    role="alert"
                    className="basis-full text-right type-footnote text-system-red-text"
                  >
                    {action.destination &&
                    projects?.workspaces &&
                    !workspaces.some(({ id }) => id === action.destination)
                      ? "This workspace can’t receive uploads. Choose another destination."
                      : previousPolicy?.storageKnown && action.destination && !savedTarget
                        ? "Sync stopped. Choose a destination to restart."
                        : "Could not save. Try again."}
                  </p>
                )}
              </li>
            )
          })}
          {local.scanRoots.map(({ path, enabled }) => {
            const name = path.split(/[\\/]/).filter(Boolean).at(-1) ?? path
            const key = `root:${path}`
            return (
              <li key={key} className={rowClass}>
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
                      disabled={scanPending.has(key)}
                      onClick={() => void runScan(key, () => sources.removeRoot(path))}
                    >
                      <Trash2 size={14} aria-hidden />
                    </button>
                  </Tooltip>
                  <Tooltip label="Search this location for sessions.">
                    <span className="inline-flex">
                      <ToggleSwitch
                        aria-label={`Scan search location ${path}`}
                        checked={enabled}
                        disabled={scanPending.has(key)}
                        onCheckedChange={(next) =>
                          void runScan(key, () => sources.toggleRoot(path, next))
                        }
                      />
                    </span>
                  </Tooltip>
                </div>
              </li>
            )
          })}
          {remaining.map(({ groupId, path, destination, revision }) => {
            const key = savedFolderKey(destination, groupId)
            const action = actions.get(key)
            return (
              <li key={key} data-cloud-folder={key} className={rowClass}>
                <div className={identityClass}>
                  <Folder size={20} aria-hidden className="shrink-0 text-label-secondary" />
                  <div className="min-w-0 flex-1">
                    <MiddleTruncatedPath
                      path={path}
                      displayPath={cloudDisplayPath(path, value?.homeDirectory)}
                      className="max-w-full type-callout"
                    />
                    <div className="truncate type-footnote text-label-secondary">
                      {action?.phase === "saving"
                        ? "Stopping sync…"
                        : `Saved sync · ${nameFor(destination)}`}
                    </div>
                  </div>
                </div>
                <PushButton
                  disabled={action?.phase === "saving" || !revision}
                  ariaLabel={`Stop syncing ${path} to ${nameFor(destination)}`}
                  onClick={() => stopSavedFolder(groupId, destination)}
                >
                  Don’t sync
                </PushButton>
                {action?.phase === "saving" && (
                  <p role="status" className="sr-only">
                    Stopping sync for {path}…
                  </p>
                )}
                {action?.phase === "failed" && (
                  <p
                    role="alert"
                    className="basis-full text-right type-footnote text-system-red-text"
                  >
                    Could not stop sync. Try again.
                  </p>
                )}
              </li>
            )
          })}
        </ul>
        {personal && value?.loaded && cloudUploadStatusUnknown(value.ongoing) && (
          <p role="status" className="px-3 py-2 type-footnote text-label-secondary">
            Sync status unavailable
          </p>
        )}
        {rows.length === 0 && local.scanRoots.length === 0 && remaining.length === 0 && (
          <div className="flex flex-wrap items-center gap-2 px-3 py-2">
            <p role="status" className="type-footnote text-label-secondary">
              {local.scanning || discoveryChecking
                ? "Checking folders…"
                : canRetryCheck
                  ? "Could not check session folders."
                  : "No session folders found."}
            </p>
            {!local.scanning &&
              (canRetryCheck ||
                (discoveryComplete && !value?.error && projects?.groups.length === 0)) && (
                <button
                  type="button"
                  className="ui-push-button"
                  data-folder-retry
                  onClick={(event) =>
                    void changeFolderWithFocus(
                      event.currentTarget,
                      id,
                      undefined,
                      cloud.retryFolderScope,
                    )
                  }
                >
                  {canRetryCheck ? "Retry folder check" : "Check folders again"}
                </button>
              )}
          </div>
        )}
        {projects?.hasMore && (
          <div className="border-t border-separator px-3 py-2">
            <button
              className="ui-push-button"
              type="button"
              data-folder-retry={projects.refreshError ? true : undefined}
              disabled={
                projects.loading ||
                projects.retrying ||
                projects.paging === "loading" ||
                projects.paging === "retrying"
              }
              onClick={(event) =>
                void changeFolderWithFocus(
                  event.currentTarget,
                  id,
                  undefined,
                  projects.refreshError ? cloud.retryFolderScope : cloud.loadMoreProjects,
                )
              }
            >
              {projects.refreshError ? "Retry folder check" : "Load more folders"}
            </button>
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

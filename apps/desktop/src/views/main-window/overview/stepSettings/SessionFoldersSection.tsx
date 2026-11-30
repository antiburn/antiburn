import { Folder, FolderPlus, Trash2 } from "lucide-react"
import { useId, useRef, useState, type ReactNode } from "react"

import { MiddleTruncatedPath } from "../../../../components/presentation/MiddleTruncatedPath"
import { Tooltip } from "../../../../components/presentation/Tooltip"
import { WslOriginBadge } from "../../../../components/presentation/WslOriginBadge"
import { Card } from "../../../../components/ui/Card"
import { PushButton } from "../../../../components/ui/PushButton"
import { ToggleSwitch } from "../../../../components/ui/ToggleSwitch"
import { cloudDisplayPath, type CloudProjectGroup } from "../../../../lib/cloud"
import type { LocalRepositoryItem } from "../../../../lib/types/repository"
import { CloudProjectFolderSummary } from "../../../../onboarding/CloudOnboardingFolders"
import { SettingsSectionGroup, SettingsToggleRow } from "../../../settings/SettingsSearchRows"
import type { SourcesSession, SourcesSnapshot } from "./SourcesSession"

function matchesFolder(group: CloudProjectGroup, item: LocalRepositoryItem) {
  const path = item.repoRoot
  return !!path && !item.wslDistro && (group.path === path || group.memberPaths.includes(path))
}

const rowClass = "flex flex-wrap items-center gap-x-3 gap-y-2 px-3 py-2"
const actionClass = "ms-auto flex max-w-full flex-wrap items-center justify-end gap-3"
const identityClass = "flex min-w-0 grow basis-48 items-start gap-3"

export function useLocalFolderControls(
  sources: SourcesSession,
  local: SourcesSnapshot,
  includeNonRepoFolders: boolean,
) {
  const [scanPending, setScanPending] = useState(false)
  const inFlight = useRef(false)
  const id = useId()
  const folders = local.repositories.filter(
    (item) => includeNonRepoFolders || item.isRepository !== false,
  )

  async function runScan(change: () => Promise<void>) {
    if (inFlight.current) return
    inFlight.current = true
    setScanPending(true)
    try {
      await change()
    } finally {
      inFlight.current = false
      setScanPending(false)
    }
  }

  function scanControl(items: LocalRepositoryItem[], name: string, descriptionId: string) {
    const available = items.filter((item) => item.status !== "not_cloned")
    if (!available.length) {
      return items.length ? (
        <PushButton onClick={() => void sources.locate()}>Locate…</PushButton>
      ) : null
    }
    const scanningAll = available.every((item) => item.enabled)
    const scanningSome = !scanningAll && available.some((item) => item.enabled)
    const scanStateId = `${descriptionId}-scan-state`
    return (
      <>
        {scanningSome && (
          <span id={scanStateId} className="type-footnote text-label-secondary">
            Some folders scanned
          </span>
        )}
        <Tooltip label="Include this folder in local session scanning. Turning it off removes its locally indexed sessions.">
          <span className="inline-flex">
            <ToggleSwitch
              aria-label={`Scan ${name} locally`}
              aria-describedby={
                scanningSome ? `${descriptionId} ${scanStateId}` : descriptionId
              }
              checked={scanningAll}
              disabled={scanPending}
              onCheckedChange={(enabled) =>
                void runScan(() => sources.toggleRepositories(available, enabled))
              }
            />
          </span>
        </Tooltip>
      </>
    )
  }

  return {
    renderScan: (group: CloudProjectGroup, descriptionId: string) =>
      scanControl(
        folders.filter((item) => matchesFolder(group, item)),
        group.name,
        descriptionId,
      ),
    renderList: (groups: readonly CloudProjectGroup[]) => {
      const localOnly = folders.filter(
        (item) => !groups.some((group) => matchesFolder(group, item)),
      )
      if (!localOnly.length && !local.scanRoots.length && groups.length) return null
      return (
        <ul aria-label="Session folders" className="divide-y divide-separator">
          {localOnly.map((item) => {
            const name = item.repoName || item.fullName
            const path = item.repoRoot ?? item.suspectedPath ?? ""
            const descriptionId = `${id}-${encodeURIComponent(item.key)}`
            return (
              <li key={item.key} className={rowClass}>
                <div className={identityClass}>
                  <Folder size={20} aria-hidden className="shrink-0 text-label-secondary" />
                  <div className="min-w-0 flex-1">
                    <div className="truncate type-callout font-medium" title={name}>
                      {name}
                    </div>
                    <CloudProjectFolderSummary
                      id={descriptionId}
                      group={{
                        id: item.key,
                        name,
                        path,
                        memberPaths: [],
                        sessionCount: item.sessionCount ?? null,
                        worktreeCount: item.worktreeCount ?? 0,
                      }}
                    />
                  </div>
                </div>
                <div className={actionClass}>
                  {item.wslDistro && <WslOriginBadge distro={item.wslDistro} />}
                  {scanControl([item], name, descriptionId)}
                </div>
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
                      <div className="truncate type-callout font-medium" title={name}>
                        {name}
                      </div>
                      <span className="max-w-[50%] min-w-0 truncate rounded-full bg-surface-card px-1.5 type-footnote text-label-secondary">
                        Added by you
                      </span>
                    </div>
                    <div className="flex min-w-0 items-center gap-1 overflow-hidden type-footnote text-label-secondary">
                      <MiddleTruncatedPath
                        path={path}
                        displayPath={cloudDisplayPath(path, null)}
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
                      disabled={scanPending}
                      onClick={() => void runScan(() => sources.removeRoot(path))}
                    >
                      <Trash2 size={14} aria-hidden />
                    </button>
                  </Tooltip>
                  <Tooltip label="Search this location for sessions.">
                    <span className="inline-flex">
                      <ToggleSwitch
                        aria-label={`Scan search location ${path}`}
                        checked={enabled}
                        disabled={scanPending}
                        onCheckedChange={(next) =>
                          void runScan(() => sources.toggleRoot(path, next))
                        }
                      />
                    </span>
                  </Tooltip>
                </div>
              </li>
            )
          })}

          {!localOnly.length && !local.scanRoots.length && (
            <li className="px-3 py-2 type-footnote text-label-secondary" role="status">
              {local.scanning ? "Checking folders…" : "No session folders found."}
            </li>
          )}
        </ul>
      )
    },
  }
}

export function SessionFoldersSection({
  sources,
  local,
  includeNonRepoFolders,
  onIncludeNonRepoFoldersChange,
  children,
}: {
  sources: SourcesSession
  local: SourcesSnapshot
  includeNonRepoFolders: boolean
  onIncludeNonRepoFoldersChange: (enabled: boolean) => void
  children: ReactNode
}) {
  return (
    <SettingsSectionGroup
      searchId="sessionFolders"
      aria-label="Session folders"
      trailing={
        <PushButton className="gap-1.5" onClick={() => void sources.locate()}>
          <FolderPlus size={14} aria-hidden />
          Add a folder…
        </PushButton>
      }
    >
      <p className="px-1 type-footnote text-label-secondary">
        Choose where Antiburn looks for sessions and which folders it scans.
      </p>
      {children && <Card divided={false}>{children}</Card>}
      {local.folderError && (
        <p role="alert" className="px-3 py-2 type-footnote text-label">
          {local.folderError}
        </p>
      )}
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

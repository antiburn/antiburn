import {
  getConsentDiagnostics,
  getFolderPermissions,
  listScanRoots,
  listSessionFolders,
  onFolderPermissionsChanged,
  recheckFolderPermissions,
  refreshRepositories,
  removeScanRoot,
  setRepositoryEnabled,
  setScanRootEnabled,
  type RepositoryItemPayload,
  type ScanRootItem,
} from "../../../../lib/ipc"
import type { FolderPermissions } from "../../../../lib/types/repository"

/** Local folder access and saved scan choices. Cloud settings have a separate owner. */
export type SourcesSnapshot = {
  permissions: FolderPermissions
  excludedFolders: readonly RepositoryItemPayload[]
  scanRoots: readonly ScanRootItem[]
  folderError?: string | undefined
}

/** Read and update local scan choices. Watch folder permissions while Settings subscribes. */
export class SourcesSession {
  private snapshot: SourcesSnapshot = {
    permissions: { deferred: [], granted: [], supported: false },
    excludedFolders: [],
    scanRoots: [],
  }
  private listeners = new Set<() => void>()
  private generation = 0
  private stopPermissionUpdates: (() => void) | null = null
  private scanSettingsReadId = 0
  private permissionReadId = 0

  getSnapshot = () => this.snapshot

  subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    if (this.listeners.size === 1) void this.start()
    return () => {
      this.listeners.delete(listener)
      if (this.listeners.size === 0) {
        ++this.generation
        ++this.scanSettingsReadId
        ++this.permissionReadId
        this.stopPermissionUpdates?.()
        this.stopPermissionUpdates = null
      }
    }
  }

  private async start() {
    const generation = this.generation
    const unlisten = await onFolderPermissionsChanged(() => {
      if (generation === this.generation) void this.reloadPermissions()
    }).catch(() => null)
    if (generation !== this.generation) {
      unlisten?.()
      return
    }
    this.stopPermissionUpdates = unlisten
    await this.reloadScanSettings()
  }

  private async reloadPermissions() {
    const id = ++this.permissionReadId
    const permissions = await getFolderPermissions().catch(() => null)
    if (permissions && id === this.permissionReadId) this.update({ permissions })
  }

  /** Read saved scan settings and folder access without rebuilding discovery. */
  reloadScanSettings = async () => {
    const id = ++this.scanSettingsReadId
    const previous = this.snapshot
    const [folders, roots] = await Promise.all([
      listSessionFolders().catch(() => null),
      listScanRoots().catch(() => null),
      this.reloadPermissions(),
    ])
    if (id !== this.scanSettingsReadId) return

    const current = this.snapshot
    // Do not replace a saved change with a read that started before it.
    this.update({
      excludedFolders:
        folders && current.excludedFolders === previous.excludedFolders
          ? folders.filter((folder) => !folder.enabled)
          : current.excludedFolders,
      scanRoots: roots && current.scanRoots === previous.scanRoots ? roots : current.scanRoots,
      folderError: folders && roots ? undefined : "Could not load saved scan settings.",
    })
  }

  /** Rebuild local discovery after a grant, then read the current scan settings. */
  refresh = async () => {
    await refreshRepositories().catch(() => [])
    await this.reloadScanSettings()
  }

  /** Check access granted through System Settings. Rebuild discovery if access changed. */
  recheck = async () => {
    const found = await recheckFolderPermissions().catch(() => [])
    if (found.length > 0) await this.refresh()
    else await this.reloadScanSettings()
  }

  /** Restore an explicit exclusion without changing Cloud folder approval. */
  restoreFolder = async (key: string) => {
    try {
      await setRepositoryEnabled(key, true)
      this.update({
        excludedFolders: this.snapshot.excludedFolders.filter((folder) => folder.key !== key),
      })
    } finally {
      // The command can fail after the local policy changes.
      await this.reloadScanSettings()
    }
  }

  /** Change a saved repository search location. Local transcript discovery is separate. */
  toggleRoot = async (path: string, enabled: boolean) => {
    this.update({ scanRoots: await setScanRootEnabled(path, enabled) })
  }

  /** Remove a saved repository search location. */
  removeRoot = async (path: string) => {
    this.update({ scanRoots: await removeScanRoot(path) })
  }

  /** Copy folder access checks for a bug report. */
  copyDiagnostics = async () => {
    const probes = await getConsentDiagnostics().catch(() => [])
    const text = probes
      .map(({ outcome, elapsedMs, target }) => `${outcome}\t${elapsedMs}ms\t${target}`)
      .join("\n")
    await navigator.clipboard.writeText(text || "No folder-access probes this run.")
  }

  private update(change: Partial<SourcesSnapshot>) {
    this.snapshot = { ...this.snapshot, ...change }
    for (const listener of this.listeners) listener()
  }
}

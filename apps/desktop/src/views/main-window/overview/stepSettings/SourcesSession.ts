import {
  getConsentDiagnostics,
  getFolderPermissions,
  listScanRoots,
  listSessionFolders,
  recheckFolderPermissions,
  refreshRepositories,
  removeScanRoot,
  setRepositoryEnabled,
  setScanRootEnabled,
  type RepositoryItemPayload,
  type ScanRootItem,
} from "../../../../lib/ipc"
import type {
  FolderPermissions,
  LocalRepositoryItem,
  LocalRepositoryStatus,
} from "../../../../lib/types/repository"
const EMPTY_PERMISSIONS: FolderPermissions = {
  deferred: [],
  granted: [],
  supported: false,
}

export type SourcesSnapshot = {
  repositories: LocalRepositoryItem[]
  scanRoots: ScanRootItem[]
  folderError?: string | undefined
  permissions: FolderPermissions
  /** True while the repository list is being (re)built from disk. */
  scanning: boolean
}

/** Narrow the shell's status string to the list's union. */
function statusOf(payload: RepositoryItemPayload): LocalRepositoryStatus {
  switch (payload.status) {
    case "accessible":
    case "permission_denied":
    case "not_cloned":
    case "disabled":
      return payload.status
    default:
      return "accessible"
  }
}

function toItems(payloads: readonly RepositoryItemPayload[]): LocalRepositoryItem[] {
  return payloads.map((payload) => ({
    key: payload.key,
    repoName: payload.repoName,
    fullName: payload.fullName,
    status: statusOf(payload),
    repoRoot: payload.repoRoot,
    suspectedPath: payload.suspectedPath,
    worktreeCount: payload.worktreeCount,
    sessionCount: payload.sessionCount,
    wslDistro: payload.wslDistro,
    enabled: payload.enabled,
    isRepository: payload.isRepository ?? true,
  }))
}

/**
 * The imperative boundary behind the Sources pane.
 *
 * React reads immutable snapshots through `useSyncExternalStore`; the
 * repository list and folder permissions, and every command that
 * changes them — live here instead. Scan *status* is deliberately not part of
 * this session: `scanStatusStore` (`lib/scanStatusStore.ts`) already owns that
 * subscription for both panes that show it, and subscribing to it a second
 * time here would just be two listeners racing to report the same events.
 */
export class SourcesSession {
  private listeners = new Set<() => void>()
  private started = false
  private generation = 0
  private scanSettingsReadId = 0

  private snapshot: SourcesSnapshot = {
    repositories: [],
    scanRoots: [],
    permissions: EMPTY_PERMISSIONS,
    scanning: true,
  }

  private readonly onFoldersRefreshed: (() => void) | undefined

  constructor(onFoldersRefreshed?: () => void) {
    this.onFoldersRefreshed = onFoldersRefreshed
  }

  getSnapshot = (): SourcesSnapshot => this.snapshot

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    if (!this.started) void this.start()
    return () => {
      this.listeners.delete(listener)
      if (this.listeners.size === 0) this.stop()
    }
  }

  /**
   * Re-derive the repository list from what is on disk right now.
   *
   * A pass that just ran may have granted or lost access; the notice above
   * the list has to agree with the list, so this always ends with a
   * permissions read too.
   */
  refresh = async (): Promise<void> => {
    this.update({ scanning: true })
    await refreshRepositories().catch(() => [])
    try {
      await this.reloadScanSettings()
      this.onFoldersRefreshed?.()
    } finally {
      this.update({ scanning: false })
      await this.loadPermissions()
    }
  }

  /** Retry both lists without rebuilding discovery or changing saved settings. */
  reloadScanSettings = async (): Promise<void> => {
    const generation = this.generation
    const readId = ++this.scanSettingsReadId
    const previous = this.snapshot
    const [repos, roots] = await Promise.all([
      listSessionFolders().catch(() => undefined),
      listScanRoots().catch(() => undefined),
    ])
    if (generation !== this.generation || readId !== this.scanSettingsReadId) return

    const current = this.snapshot
    this.update({
      repositories:
        repos && previous.repositories === current.repositories
          ? toItems(repos)
          : current.repositories,
      scanRoots: roots && previous.scanRoots === current.scanRoots ? roots : current.scanRoots,
      folderError: repos && roots ? undefined : "Could not load saved scan settings.",
    })
  }

  /** Restore a saved exclusion and refresh the visible folders. */
  restoreFolder = async (key: string): Promise<void> => {
    try {
      await setRepositoryEnabled(key, true)
      this.update({
        repositories: this.snapshot.repositories.map((folder) =>
          folder.key === key ? { ...folder, enabled: true } : folder,
        ),
      })
    } finally {
      // The command can fail after the local policy changes.
      this.onFoldersRefreshed?.()
      await this.reloadScanSettings()
    }
  }

  toggleRoot = async (path: string, enabled: boolean): Promise<void> => {
    const scanRoots = await setScanRootEnabled(path, enabled)
    this.update({ scanRoots })
  }

  removeRoot = async (path: string): Promise<void> => {
    const scanRoots = await removeScanRoot(path)
    this.update({ scanRoots })
  }

  loadPermissions = async (): Promise<void> => {
    const next = await getFolderPermissions().catch(() => null)
    if (next) this.update({ permissions: next })
  }

  /**
   * Look for access granted in System Settings rather than through antiburn.
   *
   * The way out of a remembered refusal: macOS will not prompt again, so the
   * only path is the system pane, and nothing notices that until something
   * looks. This is the looking.
   */
  recheck = async (): Promise<void> => {
    const found = await recheckFolderPermissions().catch(() => [])
    if (found.length > 0) await this.refresh()
    else await this.loadPermissions()
  }

  /** Probe history, for a bug report. */
  copyDiagnostics = async (): Promise<void> => {
    const probes = await getConsentDiagnostics().catch(() => [])
    const text = probes
      .map((probe) => `${probe.outcome}\t${probe.elapsedMs}ms\t${probe.target}`)
      .join("\n")
    await navigator.clipboard.writeText(text || "No folder-access probes this run.")
  }

  private start = async (): Promise<void> => {
    this.started = true
    const generation = ++this.generation
    const [, permissions] = await Promise.all([
      this.reloadScanSettings(),
      getFolderPermissions()
        .then((value) => value ?? EMPTY_PERMISSIONS)
        .catch(() => EMPTY_PERMISSIONS),
    ])
    if (generation !== this.generation) return

    this.update({ permissions, scanning: false })
  }

  private stop(): void {
    this.started = false
    this.generation += 1
  }

  private update(change: Partial<SourcesSnapshot>): void {
    this.snapshot = { ...this.snapshot, ...change }
    for (const listener of this.listeners) listener()
  }
}

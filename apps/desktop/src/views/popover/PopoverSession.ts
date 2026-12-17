import type { SessionListEntry } from "../../components/session/SessionList"
import { indexOfSession, toActivityEntries, toActivityEntry } from "../../lib/activityEntries"
import { applyTheme } from "../../lib/appearance"
import type { AttentionKind } from "../../lib/attention"
import {
  DEFAULT_SETTINGS,
  EMPTY_LIVE_USAGE,
  EMPTY_PROVIDER_USAGE,
  EMPTY_SESSION_LIMIT_ALLOCATIONS,
  getLiveUsage,
  getProviderUsage,
  getSessionLimitAllocations,
  getSettings,
  getStorageHealth,
  HEALTHY_STORAGE,
  hidePopover,
  listRecentSessions,
  listRepositories,
  onPopoverHidden,
  onPopoverShown,
  onLiveUsageChanged,
  onSessionIndexChanged,
  onSessionLifecycleEvent,
  onSessionUpdated,
  onSettingsChanged,
  onStorageHealth,
  openSettingsWindow,
  popoverContentReady,
  refreshLiveUsage,
  scanNow,
  setSettings,
  type ActivityEntryPayload,
  type AppSettings,
  type LiveUsageSummaryPayload,
  type SessionUpdatedPayload,
  type ProviderUsageSummaryPayload,
  type SessionLimitAllocationSummaryPayload,
  type StorageHealthPayload,
} from "../../lib/ipc"
import { costOutlierThreshold } from "../../lib/presentation/sessionAnalysis"
import { localSessionKey } from "../../lib/presentation/localIdentity"
import {
  isLive,
  liveModels,
  liveProviders,
  sameProviderModels,
  type ProviderModels,
} from "../../lib/sessionLiveness"
import { liveDisplayableProviders, liveWindows } from "../../lib/presentation/liveUsage"
import {
  isCurrentWindowVisible,
  isFloatingHudEnabled,
  isOverlayWindowVisible,
  openOverlayWindow,
} from "../../lib/overlayWindow"
import { isMacOS } from "../../lib/platform"
import { listInterests, liveSessions, withRegistryActivity } from "../../lib/sessionLifecycle"
import { SurfaceExposureTracker, liveUsageObservations } from "../../lib/surfaceExposure"
import type { LocalRepositoryItem, LocalRepositoryStatus } from "../../lib/types/repository"

/**
 * The imperative boundary between the popover window and the shell.
 *
 * React reads immutable snapshots through `useSyncExternalStore`; IPC calls,
 * event subscriptions, and the window's own keyboard handling stay here,
 * where they belong to the external systems that created them rather than to
 * a component lifecycle.
 */

export interface PopoverSnapshot {
  /** Subscribe to row details only while the shell shows this window. */
  visible: boolean
  settings: AppSettings | null
  entries: SessionListEntry[] | null
  /** True when the initial activity-list read failed. */
  entriesUnavailable: boolean
  repositories: LocalRepositoryItem[]
  /** Provider usage, or null while the first snapshot is in flight. */
  usage: ProviderUsageSummaryPayload | null
  liveUsage: LiveUsageSummaryPayload
  /** Whether a session is live, from the shell's lifecycle bus. */
  sessionLive: boolean
  /** The providers a live session draws on, sorted. Their meters blink. */
  liveProviders: readonly string[]
  /** The models a live session runs, sorted. A model-scoped meter reads this. */
  liveModels: ProviderModels
  sessionLimitAllocations: SessionLimitAllocationSummaryPayload
  /** Whether a `refreshUsage` call is in flight, for the limits section's spinner. */
  usageRefreshing: boolean
  storage: StorageHealthPayload
  /** Banners the reader dismissed. A new storage warning clears its dismissal. */
  dismissed: readonly AttentionKind[]
  /**
   * A timestamp bumped every `NOW_TICK_MS` while the popover is visible.
   *
   * The activity list uses it for day boundaries and future-time checks.
   */
  now: number
}

/**
 * How often the store updates relative activity times while the popover is visible.
 */
const NOW_TICK_MS = 30_000

/**
 * Floor for the lifecycle-activity usage refresh. A write to an active
 * session is not, by itself, a reason to recompute 30-day usage totals and
 * resolve both live provider accounts (F1, R6): an active session writes
 * every few seconds, and a usage refresh on every write would cost as much
 * as the list rebuild it was meant to avoid. A membership change
 * (`session:index-changed`) still forces an immediate refresh, since that
 * means a session was discovered or removed.
 */
const USAGE_REFRESH_MIN_MS = 30_000

/**
 * How often usage is polled while the popover is visible, independent of any
 * scan (R6). The backend's `POPOVER_LIVE_USAGE_MAX_AGE` (50 s) is tuned to
 * sit just under this, so an open popover's own polling is what keeps a
 * live reading current.
 */
const USAGE_VISIBLE_POLL_MS = 60_000

/** Minimum spacing between cached session-allocation reads. */
const SESSION_LIMIT_ALLOCATION_REFRESH_MIN_MS = 30_000

function liveUsageActive(settings: AppSettings | null): boolean {
  return Boolean(settings?.liveUsageEnabled && settings.liveUsageStarted)
}

/**
 * Order list rows the way the backend does: newest activity first, and a
 * revived session's own id breaking a tie. `listenSessionEntryChanged`
 * re-sorts with this after patching one row in place, so a session whose
 * activity just moved reliably lands where a full re-list would put it.
 */
function compareByRecency(a: SessionListEntry, b: SessionListEntry): number {
  if (a.timestamp !== b.timestamp) return a.timestamp > b.timestamp ? -1 : 1
  const aId = a.sessionId ?? ""
  const bId = b.sessionId ?? ""
  return aId > bId ? -1 : aId < bId ? 1 : 0
}

function entryKey(entry: ActivityEntryPayload): string {
  return localSessionKey(entry.agent, entry.sessionId, entry.wslDistro, entry.remoteHostId)
}

/** Narrow the shell's status string to the repository list's union. */
function repositoryStatus(status: string): LocalRepositoryStatus {
  switch (status) {
    case "accessible":
    case "permission_denied":
    case "not_cloned":
    case "disabled":
      return status
    default:
      return "accessible"
  }
}

export class PopoverSession {
  private listeners = new Set<() => void>()
  private started = false
  private generation = 0
  private visibilityRevision = 0
  private readonly exposure = new SurfaceExposureTracker()
  private usageTask: Promise<void> | null = null
  private usageQueued = false
  private liveUsageRevision = 0
  private sessionLimitAllocationRefresh: Promise<void> | null = null
  private sessionLimitAllocationRefreshPending = false
  private sessionLimitAllocationRefreshTimer: ReturnType<typeof setTimeout> | null = null
  private lastSessionLimitAllocationRefreshAt = 0
  private sessionLimitAllocationResultRevision = 0
  private initialContentReady = false
  private contentReadyReportedGeneration: number | null = null
  private contentReadyReportInFlightGeneration: number | null = null
  private contentReadyRetryGeneration: number | null = null

  /** Set while a coalesced `refreshEntries` call is in flight. */
  private entriesRefreshInFlight: Promise<void> | null = null
  private entriesRefreshQueued = false
  private entryPatches: Map<string, ActivityEntryPayload> | null = null

  /**
   * When a usage refresh last ran from lifecycle activity. Read against
   * `USAGE_REFRESH_MIN_MS` (F1, R6) so a stream of activity events
   * refreshes usage on a shared floor, not on every event.
   */
  private lastUsageRefreshAt = 0

  private get visible(): boolean {
    return this.snapshot.visible
  }

  private nowTickTimer: ReturnType<typeof setInterval> | null = null
  /** The visible-only usage poll (R6); see `startUsagePolling`/`stopUsagePolling`. */
  private usagePollTimer: ReturnType<typeof setInterval> | null = null

  private stopSettingsListening: (() => void) | null = null
  private stopSessionIndexChangedListening: (() => void) | null = null
  private stopSessionUpdatedListening: (() => void) | null = null
  private stopSessionLifecycleListening: (() => void) | null = null
  private stopLiveSessionsListening: (() => void) | null = null
  private stopStorageHealthListening: (() => void) | null = null
  private stopPopoverShownListening: (() => void) | null = null
  private stopPopoverHiddenListening: (() => void) | null = null
  private stopLiveUsageListening: (() => void) | null = null

  private snapshot: PopoverSnapshot = {
    visible: false,
    settings: null,
    entries: null,
    entriesUnavailable: false,
    repositories: [],
    usage: null,
    liveUsage: EMPTY_LIVE_USAGE,
    sessionLive: false,
    liveProviders: [],
    liveModels: {},
    sessionLimitAllocations: EMPTY_SESSION_LIMIT_ALLOCATIONS,
    usageRefreshing: false,
    storage: HEALTHY_STORAGE,
    dismissed: [],
    now: Date.now(),
  }

  getSnapshot = (): PopoverSnapshot => this.snapshot

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    if (!this.started) this.start()
    return () => {
      this.listeners.delete(listener)
      if (this.listeners.size === 0) this.stop()
    }
  }

  dismissBanner = (id: AttentionKind): void => {
    if (this.snapshot.dismissed.includes(id)) return
    this.update({ dismissed: [...this.snapshot.dismissed, id] })
  }

  /**
   * Open or close the popover's usage-limits section, and persist the choice
   * so it never changes again on its own.
   *
   * Optimistic, the same way the settings window writes: the toggle must not
   * lag behind the pointer, and the stored answer replaces this one a moment
   * later — silently, since a boolean the store would reject does not exist.
   */
  setOverviewLimitsExpanded = (expanded: boolean): void => {
    const current = this.snapshot.settings ?? DEFAULT_SETTINGS
    if (current.overviewLimitsExpanded === expanded) return
    const next = { ...current, overviewLimitsExpanded: expanded }
    this.update({ settings: next })
    void setSettings(next)
      .then((saved) => {
        if (this.snapshot.settings === next) this.update({ settings: saved })
      })
      .catch(() => {})
  }

  setSessionBadgeMetric = (metric: AppSettings["sessionBadgeMetric"]): void => {
    const current = this.snapshot.settings ?? DEFAULT_SETTINGS
    if (current.sessionBadgeMetric === metric) return
    const next = { ...current, sessionBadgeMetric: metric }
    this.update({ settings: next })
    void setSettings(next)
      .then((saved) => {
        if (this.snapshot.settings === next) this.update({ settings: saved })
      })
      .catch(() => {})
  }

  /** Run a discovery pass to retry a failed scan operation. */
  rescan = async (): Promise<void> => {
    await scanNow().catch(() => null)
  }

  /* -----------------------------------------------------------------------
   * Lifecycle
   * -------------------------------------------------------------------- */

  private start(): void {
    this.started = true
    const generation = ++this.generation
    this.initialContentReady = false

    void this.loadInitial(generation)
    void this.listenSettings(generation)
    void this.listenSessionIndexChanged(generation)
    void this.listenSessionUpdated(generation)
    void this.listenSessionLifecycle(generation)
    void this.listenStorageHealth(generation)
    void this.startPopoverVisibility(generation)
    void this.listenLiveUsage(generation)

    // The registry, not row data, decides which rows show as active. The
    // tracker subscribes to lifecycle deltas before it reads the versioned
    // snapshot, so this overlay never derives windows from timestamps.
    this.stopLiveSessionsListening = liveSessions.subscribe(() => {
      if (this.visible) this.syncLiveness()
    })
    this.syncLiveness()

    // The preferences shortcut opens Settings. The window listener supports
    // the nonactivating popover and platforms without an application menu.
    // It is bound alongside Escape on `window`: this is the last object in an
    // event's propagation path, so every surface listening on `document` has
    // already had its chance to claim the key first.
    window.addEventListener("keydown", this.onWindowKeyDown)
  }

  private syncLiveness = (): void => {
    const live = liveSessions.getSnapshot()
    const { entries, liveModels: previousModels } = this.snapshot
    const next = entries && this.withRegistryActivity(entries)
    const sessionLive = isLive(live)
    const models = liveModels(live)
    const changed = !sameProviderModels(previousModels, models)
    if (!changed && next === entries && sessionLive === this.snapshot.sessionLive) return
    this.update({
      entries: next,
      sessionLive,
      ...(changed ? { liveProviders: liveProviders(live), liveModels: models } : {}),
    })
  }

  private resume(): void {
    this.update({ visible: true, now: Date.now() })
    if (this.snapshot.entries)
      liveSessions.setInterest(this, listInterests(this.snapshot.entries))
    this.syncLiveness()
    this.startNowTicking()
    this.startUsagePolling()
    this.requestSessionLimitAllocationRefresh(true, true)
  }

  private stop(): void {
    this.started = false
    this.snapshot = { ...this.snapshot, visible: false, usageRefreshing: false }
    this.usageQueued = false
    this.usageTask = null
    this.invalidateEntryReads()
    this.generation += 1
    this.visibilityRevision += 1
    this.exposure.suspend()
    this.stopSettingsListening?.()
    this.stopSettingsListening = null
    this.stopSessionIndexChangedListening?.()
    this.stopSessionIndexChangedListening = null
    this.stopSessionUpdatedListening?.()
    this.stopSessionUpdatedListening = null
    this.stopSessionLifecycleListening?.()
    this.stopSessionLifecycleListening = null
    this.stopLiveSessionsListening?.()
    this.stopLiveSessionsListening = null
    liveSessions.clearInterest(this)
    this.stopStorageHealthListening?.()
    this.stopStorageHealthListening = null
    this.stopPopoverShownListening?.()
    this.stopPopoverShownListening = null
    this.stopPopoverHiddenListening?.()
    this.stopPopoverHiddenListening = null
    this.stopLiveUsageListening?.()
    this.stopLiveUsageListening = null
    this.stopNowTicking()
    this.stopUsagePolling()
    this.cancelSessionLimitAllocationRefresh()
    window.removeEventListener("keydown", this.onWindowKeyDown)
  }

  // First load: read independent shell state together, then list sessions for
  // the stored time window. The cached limits do not wait for either read.
  private loadInitial = async (generation: number): Promise<void> => {
    const previousSettings = this.snapshot.settings
    const usage = this.loadCachedUsage(generation)
    const [stored, health] = await Promise.all([
      getSettings().catch(() => DEFAULT_SETTINGS),
      getStorageHealth().catch(() => HEALTHY_STORAGE),
    ])
    if (generation !== this.generation) return
    if (this.snapshot.settings === previousSettings) {
      applyTheme(stored.theme)
      this.update({ settings: stored })
    }
    this.applyStorageHealth(health)
    // The repository list is read on first paint rather than waiting for a
    // scan to finish, because the source-access banner needs it — a blocked
    // repository is exactly the case where no scan will ever complete to
    // deliver the news. Not awaited: it is a store read that nothing below
    // depends on, and the activity list is what a reader opened the popover
    // for.
    void this.refreshRepositoryList()
    await Promise.all([this.refreshEntries(this.windowDays(), generation), usage])
    if (generation !== this.generation) return
    this.initialContentReady = true
    this.reportContentReady()
    if (this.visible && !this.usageTask) void this.refreshUsage()
  }

  // Settings are written in the settings window but rendered here: the theme,
  // the day window, and the pause state all change what this window shows.
  // The shell broadcasts every write, and the popover restyles and re-queries
  // as needed instead of waiting for its next mount (which never comes — the
  // window lives for the whole run).
  private listenSettings = async (generation: number): Promise<void> => {
    const unlisten = await onSettingsChanged((settings) => {
      if (generation !== this.generation) return
      const previousDays = this.windowDays()
      const previousDisabled = (this.snapshot.settings?.disabledAgents ?? []).join(",")
      const wasLiveUsageActive = liveUsageActive(this.snapshot.settings)
      const scopeChanged =
        settings.activityWindowDays !== previousDays ||
        settings.disabledAgents.join(",") !== previousDisabled
      applyTheme(settings.theme)
      if (scopeChanged) {
        this.invalidateEntryReads()
        this.sessionLimitAllocationResultRevision += 1
        liveSessions.clearInterest(this)
        this.update({
          settings,
          entries: null,
          entriesUnavailable: false,
          sessionLimitAllocations: EMPTY_SESSION_LIMIT_ALLOCATIONS,
        })
      } else this.update({ settings })
      if (!liveUsageActive(settings)) {
        this.cancelSessionLimitAllocationRefresh()
      } else if (!wasLiveUsageActive && this.visible) {
        this.requestSessionLimitAllocationRefresh(true)
      }
      if (scopeChanged) {
        if (this.visible) this.requestEntriesRefresh()
        this.requestSessionLimitAllocationRefresh(false, true)
      }
    })
    if (generation !== this.generation) {
      unlisten()
      return
    }
    this.stopSettingsListening = unlisten
  }

  // Membership changed: a session arrived, left, or the whole list was
  // invalidated. The refetch coalesces so an event burst runs one query.
  // A `resync` cause means events were lost; it refetches everything but
  // leaves the usage refresh to its own floor and poll. A hidden popover does
  // not refresh usage: a forced refresh can start a Claude CLI recovery and a
  // Keychain read, and nobody looks at the result. `popover:shown` refreshes
  // usage when the popover opens again.
  private listenSessionIndexChanged = async (generation: number): Promise<void> => {
    const unlisten = await onSessionIndexChanged((change) => {
      if (generation !== this.generation || !this.visible) return
      this.requestEntriesRefresh()
      void this.refreshRepositoryList()
      this.requestSessionLimitAllocationRefresh(false, true)
      if (change.cause !== "resync") {
        this.lastUsageRefreshAt = Date.now()
        if (this.usageTask) this.usageQueued = true
        else void this.refreshUsage()
      }
    })
    if (generation !== this.generation) {
      unlisten()
      return
    }
    this.stopSessionIndexChangedListening = unlisten
  }

  // The projection worker pushes one enriched row per coalesced registry
  // update, so the list patches in place without a full query. The facets
  // say what else the change touched: checks and allocations refresh only
  // when their own facet is set, so a title-only change costs nothing.
  private listenSessionUpdated = async (generation: number): Promise<void> => {
    const unlisten = await onSessionUpdated((update) => {
      if (generation !== this.generation || !this.visible) return
      this.applySessionUpdate(update)
    })
    if (generation !== this.generation) {
      unlisten()
      return
    }
    this.stopSessionUpdatedListening = unlisten
  }

  private applySessionUpdate(update: SessionUpdatedPayload): void {
    this.entryPatches?.set(entryKey(update.entry), update.entry)
    this.patchOrRefetchEntry(update.entry)
    const facets = update.facets
    if (facets.metadata || facets.analysis || facets.usage || facets.limits) {
      this.requestSessionLimitAllocationRefresh(false, true)
    }
  }

  // R6: lifecycle `activity` is the usage-refresh signal while the popover
  // is visible, on the `USAGE_REFRESH_MIN_MS` floor — an active session
  // writes faster than any pass re-describes it. Hidden, this does nothing:
  // the visible-only poll keeps the next open cheap instead.
  private listenSessionLifecycle = async (generation: number): Promise<void> => {
    const unlisten = await onSessionLifecycleEvent((event) => {
      if (generation !== this.generation) return
      if (event.kind !== "activity") return
      if (this.visible && Date.now() - this.lastUsageRefreshAt >= USAGE_REFRESH_MIN_MS) {
        this.lastUsageRefreshAt = Date.now()
        void this.refreshUsage()
      }
    })
    if (generation !== this.generation) {
      unlisten()
      return
    }
    this.stopSessionLifecycleListening = unlisten
  }

  /**
   * Patch the one row `entry` describes in place, re-sorted the way the
   * backend orders the list so a revived session moves back to the top. A
   * session not already on screen — one that just re-entered the window, or
   * one the popover has never listed — triggers a coalesced full refetch
   * instead of being dropped.
   */
  private patchOrRefetchEntry(entry: ActivityEntryPayload): void {
    const entries = this.snapshot.entries
    if (!entries) return
    const index = indexOfSession(
      entries,
      entry.agent,
      entry.sessionId,
      entry.wslDistro,
      entry.remoteHostId,
    )
    if (index === -1) {
      this.requestEntriesRefresh()
      return
    }
    const previous = entries[index]!
    const next = [...entries]
    const replacement = this.withRegistryActivity([toActivityEntry(entry)])[0]!
    next[index] = replacement
    if (previous.cost?.totalUsd === replacement.cost?.totalUsd) {
      if (replacement.cost && previous.cost)
        replacement.cost.isHighCost = previous.cost.isHighCost === true
    } else {
      const threshold = costOutlierThreshold(
        next.flatMap((row) => (row.cost ? [row.cost.totalUsd] : [])),
      )
      next.forEach((row, i) => {
        if (!row.cost) return
        const isHighCost = threshold !== null && row.cost.totalUsd > threshold
        if (isHighCost !== row.cost.isHighCost)
          next[i] = { ...row, cost: { ...row.cost, isHighCost } }
      })
    }
    if (previous.timestamp !== entry.timestamp) next.sort(compareByRecency)
    this.update({ entries: next })
  }

  /** Active pills come from the lifecycle registry, never from row timestamps. */
  private withRegistryActivity(entries: SessionListEntry[]): SessionListEntry[] {
    return withRegistryActivity(liveSessions.getSnapshot(), entries)
  }

  /** Detach old reads so a new scope can load without waiting for the previous query. */
  private invalidateEntryReads(): void {
    this.entryPatches = null
    this.entriesRefreshInFlight = null
    this.entriesRefreshQueued = false
  }

  /**
   * Refresh `refreshEntries` at most once at a time: a burst of
   * `session:updated` or `session:index-changed` events (a watcher-driven
   * scan describing several new sessions in one pass, say) must not start
   * a refetch per event.
   */
  private requestEntriesRefresh = (): void => {
    if (!this.visible) return
    if (this.entriesRefreshInFlight) {
      this.entriesRefreshQueued = true
      return
    }
    const task = this.refreshEntries(this.windowDays())
    this.entriesRefreshInFlight = task
    void task.finally(() => {
      if (this.entriesRefreshInFlight !== task) return
      this.entriesRefreshInFlight = null
      if (this.entriesRefreshQueued) {
        this.entriesRefreshQueued = false
        this.requestEntriesRefresh()
      }
    })
  }

  // Storage health changes rarely and matters immediately, so it is pushed
  // rather than polled. Only changes are emitted, so this is not a per-tick
  // event.
  private listenStorageHealth = async (generation: number): Promise<void> => {
    const unlisten = await onStorageHealth((status) => {
      if (generation !== this.generation) return
      this.applyStorageHealth(status)
    })
    if (generation !== this.generation) {
      unlisten()
      return
    }
    this.stopStorageHealthListening = unlisten
  }

  private applyStorageHealth(storage: StorageHealthPayload): void {
    const current = this.snapshot.storage
    const revision = storage.revision ?? 0
    const currentRevision = current.revision ?? 0
    if (revision < currentRevision) return

    const sameWarning =
      storage.failing === current.failing &&
      storage.message === current.message &&
      (storage.operation ?? null) === (current.operation ?? null)
    if (sameWarning && revision === currentRevision) return

    this.update({
      storage,
      dismissed: this.snapshot.dismissed.filter((id) => id !== "storage"),
    })
  }

  /** Reconcile changes that the hidden popover skipped. */
  private listenPopoverShown = async (generation: number): Promise<void> => {
    const unlisten = await onPopoverShown(() => {
      if (generation !== this.generation) return
      this.visibilityRevision += 1
      this.resume()
      if (this.initialContentReady) this.reportContentReady(true)
      void this.restoreFloatingHud(generation)
      this.requestEntriesRefresh()
      void this.refreshRepositoryList()
      if (this.usageTask) this.usageQueued = true
      else void this.refreshUsage()
    })
    if (generation !== this.generation) {
      unlisten()
      return
    }
    this.stopPopoverShownListening = unlisten
    void this.restoreFloatingHud(generation)
  }

  // R6: the close-side counterpart. Usage freshness while visible does not
  // ride on a scan, so it needs its own signal for when to stop polling too.
  private listenPopoverHidden = async (generation: number): Promise<void> => {
    const unlisten = await onPopoverHidden(() => {
      if (generation !== this.generation) return
      this.visibilityRevision += 1
      this.exposure.conceal()
      this.update({ visible: false })
      liveSessions.clearInterest(this)
      this.usageQueued = false
      this.entriesRefreshQueued = false
      this.sessionLimitAllocationResultRevision += 1
      this.stopNowTicking()
      this.stopUsagePolling()
      this.cancelSessionLimitAllocationRefresh()
    })
    if (generation !== this.generation) {
      unlisten()
      return
    }
    this.stopPopoverHiddenListening = unlisten
  }

  private startPopoverVisibility = async (generation: number): Promise<void> => {
    await Promise.allSettled([
      this.listenPopoverShown(generation),
      this.listenPopoverHidden(generation),
    ])
    if (generation !== this.generation || this.visible) return
    const revision = this.visibilityRevision
    const visible = await isCurrentWindowVisible()
    if (generation !== this.generation || revision !== this.visibilityRevision) return
    if (!visible) {
      this.exposure.conceal()
      return
    }
    this.resume()
    if (this.snapshot.settings && this.snapshot.entries === null && !this.entryPatches)
      this.requestEntriesRefresh()
    if (this.initialContentReady) void this.refreshUsage()
  }

  private reportContentReady(retryAfterPendingFailure = false): void {
    const rendererGeneration = window.__ANTIBURN_WINDOW_GENERATION__
    if (typeof rendererGeneration !== "number" || !Number.isSafeInteger(rendererGeneration))
      return
    if (this.contentReadyReportedGeneration === rendererGeneration) return
    if (this.contentReadyReportInFlightGeneration === rendererGeneration) {
      if (retryAfterPendingFailure) this.contentReadyRetryGeneration = rendererGeneration
      return
    }
    this.contentReadyReportInFlightGeneration = rendererGeneration
    void popoverContentReady(rendererGeneration)
      .then(() => {
        this.contentReadyReportedGeneration = rendererGeneration
      })
      .catch(() => undefined)
      .finally(() => {
        if (this.contentReadyReportInFlightGeneration === rendererGeneration) {
          this.contentReadyReportInFlightGeneration = null
        }
        const retry =
          this.contentReadyRetryGeneration === rendererGeneration &&
          this.contentReadyReportedGeneration !== rendererGeneration
        if (this.contentReadyRetryGeneration === rendererGeneration) {
          this.contentReadyRetryGeneration = null
        }
        if (retry) this.reportContentReady()
      })
  }

  private restoreFloatingHud = async (generation: number): Promise<void> => {
    if (!isMacOS() || !isFloatingHudEnabled()) return
    const visible = await isCurrentWindowVisible()
    if (generation !== this.generation || !visible) return
    const overlayVisible = await isOverlayWindowVisible()
    if (generation !== this.generation || overlayVisible) return
    await openOverlayWindow("automatic").catch(() => {})
  }

  private listenLiveUsage = async (generation: number): Promise<void> => {
    const unlisten = await onLiveUsageChanged((liveUsage) => {
      if (generation !== this.generation || !this.visible) return
      this.liveUsageRevision += 1
      this.update({ liveUsage })
      this.requestSessionLimitAllocationRefresh()
    })
    if (generation !== this.generation) {
      unlisten()
      return
    }
    this.stopLiveUsageListening = unlisten
  }

  private onWindowKeyDown = (event: KeyboardEvent): void => {
    if (event.key === "Escape") {
      // A surface with something nearer to close — an open provider panel —
      // claims the key by calling `preventDefault`. Anything left over
      // dismisses the popover, which is the keyboard's only way out of a tray
      // window.
      if (event.defaultPrevented) return
      void hidePopover().catch(() => {})
      return
    }
    if ((event.metaKey || event.ctrlKey) && event.key === ",") {
      event.preventDefault()
      void openSettingsWindow()
    }
  }

  /* -----------------------------------------------------------------------
   * Refreshers
   * -------------------------------------------------------------------- */

  private refreshEntries = async (
    days: number,
    generation = this.generation,
  ): Promise<void> => {
    const patches = new Map<string, ActivityEntryPayload>()
    this.entryPatches = patches
    try {
      const payloads = await listRecentSessions(days)
      if (generation !== this.generation || this.entryPatches !== patches) return
      const initial = this.snapshot.entries === null
      const entries = toActivityEntries(
        patches.size ? payloads.map((row) => patches.get(entryKey(row)) ?? row) : payloads,
      )
      if (patches.size) entries.sort(compareByRecency)
      this.update({
        entries: this.withRegistryActivity(entries),
        entriesUnavailable: false,
      })
      // The listed rows are this surface's interest: the registry names
      // any of them the bounded snapshot omitted.
      if (this.visible) liveSessions.setInterest(this, listInterests(entries))
      if (initial && patches.size) {
        for (const row of payloads) patches.delete(entryKey(row))
        if (patches.size) this.requestEntriesRefresh()
      }
    } catch {
      if (this.entryPatches !== patches) return
      if (
        generation === this.generation &&
        (this.snapshot.entries === null || this.snapshot.entries.length === 0)
      ) {
        this.update({ entries: [], entriesUnavailable: true })
      }
    } finally {
      if (this.entryPatches === patches) this.entryPatches = null
    }
  }

  private loadCachedUsage = async (generation: number): Promise<void> => {
    const liveUsageRevision = this.liveUsageRevision
    const [usage, liveUsage] = await Promise.all([
      getProviderUsage().catch(() => EMPTY_PROVIDER_USAGE),
      getLiveUsage().catch(() => EMPTY_LIVE_USAGE),
    ])
    if (generation !== this.generation) return
    if (liveUsageRevision === this.liveUsageRevision) {
      this.update({ usage, liveUsage })
    } else {
      this.update({ usage })
    }
  }

  /** Refresh local usage and provider limits. This also retries saving provider usage history. */
  refreshUsage = (): Promise<void> => {
    if (this.usageTask) return this.usageTask
    const generation = this.generation
    this.usageTask = this.loadUsage(generation).finally(() => {
      if (generation !== this.generation) return
      this.usageTask = null
      if (this.usageQueued && this.visible) {
        this.usageQueued = false
        return this.refreshUsage()
      }
      this.update({ usageRefreshing: false })
    })
    if (!this.snapshot.usageRefreshing) this.update({ usageRefreshing: true })
    return this.usageTask
  }

  private async loadUsage(generation: number): Promise<void> {
    // Publish local spend without waiting for the provider refresh.
    const revision = this.liveUsageRevision
    await Promise.all([
      getProviderUsage()
        .then((usage) => {
          if (generation === this.generation) this.update({ usage })
        })
        .catch(() => undefined),
      refreshLiveUsage()
        .then((liveUsage) => {
          if (generation !== this.generation || revision !== this.liveUsageRevision) return
          this.liveUsageRevision += 1
          this.update({ liveUsage })
        })
        .catch(() => undefined),
    ])
  }

  private requestSessionLimitAllocationRefresh(
    immediate = false,
    includeDisabledCache = false,
  ): void {
    if (
      !this.started ||
      !this.visible ||
      (!includeDisabledCache && !liveUsageActive(this.snapshot.settings))
    )
      return
    this.sessionLimitAllocationRefreshPending = true
    if (immediate) this.lastSessionLimitAllocationRefreshAt = 0
    if (immediate && this.sessionLimitAllocationRefreshTimer !== null) {
      clearTimeout(this.sessionLimitAllocationRefreshTimer)
      this.sessionLimitAllocationRefreshTimer = null
    }
    if (this.sessionLimitAllocationRefresh || this.sessionLimitAllocationRefreshTimer !== null)
      return
    this.scheduleSessionLimitAllocationRefresh(immediate)
  }

  private scheduleSessionLimitAllocationRefresh(immediate = false): void {
    const delay = immediate
      ? 0
      : Math.max(
          0,
          this.lastSessionLimitAllocationRefreshAt +
            SESSION_LIMIT_ALLOCATION_REFRESH_MIN_MS -
            Date.now(),
        )
    if (delay > 0) {
      this.sessionLimitAllocationRefreshTimer = setTimeout(() => {
        this.sessionLimitAllocationRefreshTimer = null
        this.runSessionLimitAllocationRefresh()
      }, delay)
      return
    }
    this.runSessionLimitAllocationRefresh()
  }

  private runSessionLimitAllocationRefresh = (): void => {
    if (!this.sessionLimitAllocationRefreshPending || !this.visible) return
    this.sessionLimitAllocationRefreshPending = false
    this.lastSessionLimitAllocationRefreshAt = Date.now()
    const generation = this.generation
    const resultRevision = this.sessionLimitAllocationResultRevision
    this.sessionLimitAllocationRefresh = getSessionLimitAllocations()
      .then((sessionLimitAllocations) => {
        if (
          generation === this.generation &&
          this.visible &&
          resultRevision === this.sessionLimitAllocationResultRevision
        ) {
          this.update({ sessionLimitAllocations })
        }
      })
      .catch(() => undefined)
      .finally(() => {
        this.sessionLimitAllocationRefresh = null
        if (this.sessionLimitAllocationRefreshPending) {
          this.scheduleSessionLimitAllocationRefresh()
        }
      })
  }

  private cancelSessionLimitAllocationRefresh(): void {
    if (this.sessionLimitAllocationRefreshTimer !== null) {
      clearTimeout(this.sessionLimitAllocationRefreshTimer)
      this.sessionLimitAllocationRefreshTimer = null
    }
    this.sessionLimitAllocationRefreshPending = false
  }

  private refreshRepositoryList = async (): Promise<void> => {
    const payloads = await listRepositories().catch(() => [])
    this.update({
      repositories: payloads.map((payload) => ({
        ...payload,
        status: repositoryStatus(payload.status),
      })),
    })
  }

  private startNowTicking(): void {
    if (this.nowTickTimer !== null) return
    this.nowTickTimer = setInterval(() => this.update({ now: Date.now() }), NOW_TICK_MS)
  }

  private stopNowTicking(): void {
    if (this.nowTickTimer === null) return
    clearInterval(this.nowTickTimer)
    this.nowTickTimer = null
  }

  /**
   * R6: usage freshness while the popover is visible, independent of any
   * event. Each tick stamps `lastUsageRefreshAt` the same way the
   * index-changed and lifecycle-activity refreshes do, so they all share
   * one floor rather than a poll immediately re-triggering one of the
   * others.
   */
  private startUsagePolling(): void {
    if (this.usagePollTimer !== null) return
    this.usagePollTimer = setInterval(() => {
      this.lastUsageRefreshAt = Date.now()
      void this.refreshUsage()
    }, USAGE_VISIBLE_POLL_MS)
  }

  private stopUsagePolling(): void {
    if (this.usagePollTimer === null) return
    clearInterval(this.usagePollTimer)
    this.usagePollTimer = null
  }

  /* -----------------------------------------------------------------------
   * Derived
   * -------------------------------------------------------------------- */

  private windowDays(): number {
    return this.snapshot.settings?.activityWindowDays ?? DEFAULT_SETTINGS.activityWindowDays
  }

  private update(change: Partial<PopoverSnapshot>): void {
    this.snapshot = { ...this.snapshot, ...change }
    // Prewarm needs the initial render. The next show publishes later changes.
    if (!this.visible && this.initialContentReady && change.visible === undefined) return
    this.syncAnalyticsExposure()
    for (const listener of this.listeners) listener()
  }

  private syncAnalyticsExposure(): void {
    if (!this.visible) return
    const generation = this.exposure.expose({ surface: "activity", origin: "user" })
    const totals = this.snapshot.usage?.totals
    const hasLocalUsage =
      totals !== undefined &&
      [totals.today, totals.week, totals.monthToDate, totals.last30Days].some(
        (window) => window.sessionCount > 0,
      )
    const hasLiveReading = liveDisplayableProviders(this.snapshot.liveUsage).some(
      (provider) => liveWindows(provider).length > 0,
    )
    // A missing credential (Claude Desktop alone, or a tool that is not
    // signed in) is an empty state, not an error. A login that recovers
    // without the reader is not an error either.
    const hasLiveError = liveUsageObservations(this.snapshot.liveUsage).some(
      ({ state }) =>
        state !== "fresh" &&
        state !== "stale" &&
        state !== "no_credentials" &&
        state !== "not_signed_in" &&
        state !== "login_recovering",
    )
    const hasData = (this.snapshot.entries?.length ?? 0) > 0 || hasLocalUsage || hasLiveReading
    if (hasData) {
      this.exposure.observe("ready", generation)
    } else if (this.snapshot.entriesUnavailable || hasLiveError) {
      this.exposure.observe("error", generation)
    } else if (this.snapshot.entries !== null && this.snapshot.usage !== null) {
      this.exposure.observe("empty", generation)
    }
    this.exposure.observeLiveUsage(this.snapshot.liveUsage, undefined, generation)
  }
}

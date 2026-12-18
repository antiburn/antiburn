import { SidebarSignInSession } from "./SidebarSignInSession"
import type { SessionListEntry } from "../../components/session/SessionList"
import { VisitAnalytics } from "./visitAnalytics"
import {
  desktopCloudPort,
  readSessionCloudSync,
  watchSessionCloudSync,
  type CloudSnapshot,
  type SessionCloudSyncStatus,
} from "../../lib/cloud"
import { activityDayAge, isWithinActivityDays } from "../../components/activity/activityWindow"
import { toActivityEntries, toActivityEntry } from "../../lib/activityEntries"
import {
  DEFAULT_SETTINGS,
  appInfo,
  getSettings,
  setSettings,
  openSessionActivityStream,
  type SessionActivityStream,
  listOverviewSessions,
  getLiveUsage,
  getSessionLimitAllocations,
  getSessionQuota,
  getMainWindowVisible,
  noteInteraction,
  onMainWindowVisibilityChanged,
  onSettingsChanged,
  onSessionIndexChanged,
  onSessionUpdated,
  onLiveUsageChanged,
  type ActivityEntryPayload,
  type AppSettings,
  type SessionUpdatedPayload,
  type SurfaceOrigin,
  type SessionFilterAction,
} from "../../lib/ipc"
import { getSessionMemories } from "../../lib/memoriesIpc"
import { localSessionKey } from "../../lib/presentation/localIdentity"
import { listInterests, liveSessions, withRegistryActivity } from "../../lib/sessionLifecycle"
import { costOutlierThreshold } from "../../lib/presentation/sessionAnalysis"
import { AGENT_SLUGS } from "../../lib/presentation/agents"
import {
  normalizeSessionFilters,
  parseSessionFilters,
  serializeSessionFilters,
  type SessionFilters,
  type SessionResultFilter,
  type SessionSpendFilter,
  type SessionCloudSyncFilter,
} from "../../lib/sessionFilters"
import { sessionKey, loadSessionAnalysis, type SessionSubject } from "../../lib/sessionSubject"
import {
  newSessionVisitId,
  type SessionContext,
  type SessionDetailAction,
  type SessionDetailTab,
  type SessionFilterResult,
  type SessionNavigationHint,
} from "../../lib/sessionAnalytics"
import { SurfaceExposureTracker } from "../../lib/surfaceExposure"
import {
  activityEntryKey,
  analysisSurfaceState,
  cloudStatusKey,
  hasUnlistedPatch,
  initialActivitySnapshot,
  orderedActivityEntries,
  subjectForEntry,
  type MainActivitySnapshot,
} from "./mainActivitySnapshot"

export { cloudStatusKey, orderedActivityEntries, subjectForEntry, type MainActivitySnapshot }

const DETAIL_REFRESH_MIN_MS = 1_000
const LIST_REFRESH_MIN_MS = 1_000
const ALLOCATION_REFRESH_MIN_MS = 30_000

/** Own main-window requests without changing the popover's session state. */
export class MainActivitySession {
  onNavigation?: (origin: SurfaceOrigin) => void
  onDeleted?: (subject: SessionSubject) => void
  onSessionInventoryInvalidated?: () => void
  /** Apply pending native navigation before a newly visible detail can report a visit. */
  beforeWindowVisible?: () => Promise<void>
  private restoringNavigation = false

  /** Restore filters and detail. Explicit empty selection cancels late default selection. */
  restoreNavigation(
    filters: SessionFilters,
    subject: SessionSubject | null,
    origin: SurfaceOrigin = "automatic",
    reportFilterSelection = false,
    clearDefaultSelection = false,
    hint?: SessionNavigationHint,
  ): void {
    this.restoringNavigation = true
    try {
      const previous = this.snapshot.filters
      const next = normalizeSessionFilters(filters)
      const added = next.agents.filter((agent) => !previous.agents.includes(agent))
      const removed = previous.agents.filter((agent) => !next.agents.includes(agent))
      let action: SessionFilterAction | undefined
      let agent: string | undefined
      if (reportFilterSelection) {
        if (
          next.agents.length === 0 &&
          next.result === "all" &&
          next.spend === "all" &&
          !next.cloudSync
        ) {
          action = "cleared_all"
        } else if (added.length > 0) {
          action = "agent_added"
          agent = added.length === 1 ? added[0] : undefined
        } else if (removed.length > 0) {
          action = next.agents.length === 0 ? "agents_all" : "agent_removed"
          agent = action === "agent_removed" && removed.length === 1 ? removed[0] : undefined
        } else if (next.result !== previous.result) {
          action = `result_${next.result}`
        } else if (next.spend !== previous.spend) {
          action = `spend_${next.spend}`
        } else if (next.cloudSync !== previous.cloudSync) {
          action = `cloud_sync_${next.cloudSync ?? "all"}`
        }
      }
      this.changeFilters(next, action, agent)
      if (
        subject &&
        (!this.snapshot.subject || sessionKey(subject) !== sessionKey(this.snapshot.subject))
      )
        this.open(subject, [], origin, hint)
      else if (subject && hint && (hint.route === "popover" || !this.visit)) {
        this.pendingVisit = { key: sessionKey(subject), hint }
        this.exposureOrigin = origin
      } else if (!subject && (this.snapshot.subject || clearDefaultSelection))
        this.clearSelection()
    } finally {
      this.restoringNavigation = false
    }
  }

  private snapshot = initialActivitySnapshot()
  private listeners = new Set<() => void>()
  private activeListeners = new Set<() => void>()
  private listListeners = new Set<() => void>()
  private localEntriesListeners = new Set<() => void>()
  private settingsWrite: Promise<void> | null = null
  private stops: (() => void)[] = []
  private generation = 0
  private workVersion = 0
  private analysisVersion = 0
  private analysisRun = 0
  private listWorkVersion = 0
  private settingsVersion = 0
  private visible = false
  private initialized = false
  private listRunning = false
  private analytics = new VisitAnalytics()
  private cloudReceiptScope: NonNullable<CloudSnapshot["sessionReceiptScope"]> | null = null
  private signInButtonVisible = false
  private readonly sidebarSignIn = new SidebarSignInSession(
    desktopCloudPort,
    (cloudSignIn) => {
      this.update({ cloudSignIn })
      if (cloudSignIn === "required") this.syncSignInAnalytics()
    },
    (account) => this.applyReceiptScope(account),
  )
  private cloudReceiptExpiry: ReturnType<typeof setTimeout> | null = null
  private cloudRevision = 0
  private cloudReadTask: Promise<void> | null = null
  private cloudReadQueued: "missing" | "all" | null = null
  private localEntriesRunning = false
  private defaultSelectionPending = true
  private timer: ReturnType<typeof setInterval> | null = null
  private sessionTotalDay: string | null = null
  private activityStream: SessionActivityStream | null = null
  private reconcileOnResume = false
  private appendedHistory = false
  private tailTimestamp: string | undefined
  private listPatches: Map<string, ActivityEntryPayload> | null = null
  private appendPatches: Map<string, ActivityEntryPayload> | null = null
  private localPatches: Map<string, ActivityEntryPayload> | null = null
  private overviewTask: Promise<void> | null = null
  private overviewDirty = false
  private listTask: Promise<void> | null = null
  private appendTask: Promise<void> | null = null
  private listDirty = false
  private listTimer: ReturnType<typeof setTimeout> | null = null
  private nextListRead = 0
  private localReadPending = false
  private invalidated = false
  private analysisTask: Promise<void> | null = null
  private analysisDirty = false
  private detailTimer: ReturnType<typeof setTimeout> | null = null
  private nextDetailRead = 0
  private pendingAnalysis = false
  private pendingQuota = false
  private pendingMemories = false
  private sessionQuotaVersion = 0
  private sessionQuotaRun = 0
  private sessionQuotaTask: Promise<void> | null = null
  private sessionQuotaDirty = false
  private sessionMemoriesVersion = 0
  private sessionMemoriesRun = 0
  private sessionMemoriesTask: Promise<void> | null = null
  private sessionMemoriesDirty = false
  private usageTask: Promise<void> | null = null
  private usageDirty = false
  private liveUsageDirty = false
  private usageRevision = 0
  private nextAllocationRead = 0
  private allocationTimer: ReturnType<typeof setTimeout> | null = null
  private readonly exposure = new SurfaceExposureTracker()
  private exposureOrigin: SurfaceOrigin = "automatic"
  private pendingVisit: { key: string; hint: SessionNavigationHint } | null = null
  private visit: {
    key: string
    id?: string
    context: SessionContext
    origin: SurfaceOrigin
    limitsExpanded: boolean
  } | null = null
  private filterVisit: { key: string; seen: Set<SessionFilterResult> } | null = null

  /** Observe a filter result only after the deliberate filter is rendered and visible. */
  presentFilterResult(key: string, result: SessionFilterResult | null): void {
    const visit = this.filterVisit
    if (
      !this.snapshot.active ||
      !visit ||
      visit.key !== key ||
      !result ||
      visit.seen.has(result)
    )
      return
    visit.seen.add(result)
    noteInteraction({ kind: "sessionFilterResultsObserved", result })
  }

  /** Commit the subject shown by the detail slot and synchronize its visible visit. */
  presentDetail(key: string | null, context?: SessionContext): void {
    if (
      !key ||
      !context ||
      !this.snapshot.active ||
      !this.snapshot.subject ||
      !this.analytics.enabled(this.snapshot.settings.analyticsEnabled)
    ) {
      this.concealDetail()
      return
    }
    if (key !== sessionKey(this.snapshot.subject)) return
    const hint = this.pendingVisit?.key === key ? this.pendingVisit.hint : undefined
    const existing = this.visit
    if (existing?.key === key && !hint) {
      existing.context = { ...context, entryRoute: existing.context.entryRoute }
    } else {
      this.exposure.conceal("session_detail")
      this.pendingVisit = null
      const id = hint?.visit ?? newSessionVisitId()
      const scoped = { ...context, entryRoute: hint?.route ?? ("return" as const) }
      this.visit = {
        key,
        ...(id ? { id } : {}),
        context: scoped,
        origin: this.exposureOrigin,
        limitsExpanded: false,
      }
      noteInteraction({
        kind: "sessionDetailViewed",
        context: scoped,
        ...(id ? { visit: id } : {}),
        origin: this.exposureOrigin,
      })
    }
    this.syncExposure(true)
  }

  /** End the visit when its committed detail pane is removed or concealed. */
  concealDetail = (): void => {
    this.visit = null
    this.exposure.conceal("session_detail")
  }

  /** Record an explicit action only for the detail visit that owns the control. */
  noteDetailAction(
    key: string,
    interaction:
      | { kind: "sessionDetailTabSelected"; tab: SessionDetailTab }
      | { kind: "sessionDetailInteraction"; action: SessionDetailAction },
    checkBadge?: SessionContext["checkBadge"],
  ): void {
    const visit = this.visit
    if (
      !this.snapshot.active ||
      visit?.key !== key ||
      !this.snapshot.subject ||
      sessionKey(this.snapshot.subject) !== key
    )
      return
    if (
      interaction.kind === "sessionDetailInteraction" &&
      interaction.action === "limits_expanded"
    ) {
      if (visit.limitsExpanded) return
      visit.limitsExpanded = true
    }
    noteInteraction({
      ...interaction,
      context: checkBadge === undefined ? visit.context : { ...visit.context, checkBadge },
      ...(visit.id ? { visit: visit.id } : {}),
    })
  }

  getSnapshot = (): MainActivitySnapshot => this.snapshot
  subscribe = (listener: () => void): (() => void) => this.attach(listener, "detail")
  /** Subscribe to the shared session list without starting session detail work. */
  subscribeList = (listener: () => void): (() => void) => this.attach(listener, "list")
  /** Request the local projection only while a visible consumer needs it. */
  subscribeLocalEntries = (listener: () => void): (() => void) => this.attach(listener, "local")
  subscribeInactive = (listener: () => void): (() => void) => this.attach(listener)

  private update(patch: Partial<MainActivitySnapshot>): void {
    const previousEntries = this.snapshot.entries
    if (patch.entries?.length === 0) {
      patch.cloudSyncReading = false
      patch.cloudSyncError = false
    }
    this.snapshot = { ...this.snapshot, ...patch }
    if (patch.entries && this.snapshot.cloudSyncStatuses.size) {
      const loaded = new Set(patch.entries.map(cloudStatusKey))
      this.snapshot.cloudSyncStatuses = new Map(
        [...this.snapshot.cloudSyncStatuses].filter(([key]) => loaded.has(key)),
      )
    }
    this.syncExposure()
    for (const listener of this.listeners) listener()
    if (patch.entries && this.snapshot.cloudSyncAvailable) {
      // A partial failure must not stop new pages. Do not retry the same
      // missing rows on routine updates when a read has already failed.
      const previouslyLoaded = this.snapshot.cloudSyncError
        ? new Set(previousEntries?.map(cloudStatusKey))
        : null
      if (
        patch.entries.some((entry) => {
          if (!entry.sessionId) return false
          const key = cloudStatusKey(entry)
          return !this.snapshot.cloudSyncStatuses.has(key) && !previouslyLoaded?.has(key)
        })
      )
        this.queueCloudSyncRead("missing")
    }
  }

  /** Refresh Cloud evidence independently of the activity cursor. */
  refreshCloudSync = (): void => {
    this.queueCloudSyncRead("all")
  }

  private queueCloudSyncRead(mode: "missing" | "all"): void {
    if (!this.snapshot.active || !this.snapshot.cloudSyncAvailable) return
    if (this.cloudReadQueued !== "all") this.cloudReadQueued = mode
    if (this.cloudReadTask) return
    this.cloudReadTask = this.loadCloudSync().finally(() => {
      this.cloudReadTask = null
      if (this.cloudReadQueued) this.queueCloudSyncRead(this.cloudReadQueued)
    })
  }

  /** Wait for evidence on newly appended rows before filtered detail navigation. */
  waitForCloudSync(): Promise<void> | null {
    return this.cloudReadTask
  }

  private async loadCloudSync(): Promise<void> {
    while (this.cloudReadQueued && this.snapshot.active && this.snapshot.cloudSyncAvailable) {
      const mode = this.cloudReadQueued
      this.cloudReadQueued = null
      const revision = this.cloudRevision
      const previous = this.snapshot.cloudSyncStatuses
      const loaded = (this.snapshot.entries ?? []).filter((entry) => entry.sessionId)
      const entries =
        mode === "all" ? loaded : loaded.filter((entry) => !previous.has(cloudStatusKey(entry)))
      if (!entries.length) {
        this.update({
          cloudSyncReading: false,
          ...(loaded.length === 0 && { cloudSyncError: false }),
        })
        continue
      }
      const isCurrent = () => this.snapshot.active && this.cloudRevision === revision
      const statuses = new Map<string, SessionCloudSyncStatus>()
      for (const entry of loaded) {
        const key = cloudStatusKey(entry)
        const status = previous.get(key)
        if (status) statuses.set(key, status)
      }
      const publish = (reading: boolean, failed = false) => {
        const current = new Map<string, SessionCloudSyncStatus>()
        let missing = false
        let checkPending = false
        for (const entry of this.snapshot.entries ?? []) {
          if (!entry.sessionId) continue
          const key = cloudStatusKey(entry)
          const status = statuses.get(key)
          if (status) {
            current.set(key, status)
            checkPending ||= !!status.workspaceCheckPending
          } else {
            missing = true
          }
        }
        this.update({
          cloudSyncStatuses: current,
          cloudSyncReading: reading && missing,
          cloudSyncError: checkPending || (failed && missing),
        })
      }
      if (entries.some((entry) => !statuses.has(cloudStatusKey(entry)))) {
        this.update({ cloudSyncReading: true })
      }
      let failed = false
      for (let offset = 0; offset < entries.length && isCurrent(); offset += 50) {
        const page = entries.slice(offset, offset + 50)
        try {
          const result = await readSessionCloudSync(
            page.map((entry) => ({
              agent: entry.agent,
              sessionId: entry.sessionId ?? "",
              wslDistro: entry.wslDistro ?? null,
              remoteHostId: entry.remoteHostId ?? null,
              ...(entry.sourceRevision ? { sourceRevision: entry.sourceRevision } : {}),
            })),
          )
          if (!isCurrent()) break
          if (result === null) {
            this.applyCloudAccount(null)
            break
          }
          if (result.length !== page.length) throw new Error("Incomplete session sync status.")
          page.forEach((entry, index) => statuses.set(cloudStatusKey(entry), result[index]!))
        } catch {
          failed = true
          // Keep other batches eligible for verification even when this one fails.
          for (const entry of page) statuses.delete(cloudStatusKey(entry))
        }
        if (isCurrent() && offset + page.length < entries.length) publish(true, failed)
      }
      if (isCurrent()) publish(false, failed)
    }
    this.cloudReadQueued = null
  }

  setSignInButtonVisible = (visible: boolean) => {
    this.signInButtonVisible = visible
    this.syncSignInAnalytics()
  }

  private syncSignInAnalytics() {
    this.sidebarSignIn.setAnalytics(
      this.initialized && this.snapshot.settings.analyticsEnabled ? noteInteraction : undefined,
      this.visible && this.signInButtonVisible,
    )
  }

  beginSignIn = (recover: () => void) => this.sidebarSignIn.beginSignIn(recover)
  cancelSignIn = () => this.sidebarSignIn.cancelSignIn()

  private applyCloudAccount(account: CloudSnapshot | null): void {
    if (account) {
      const policy = this.analytics.apply(account, this.snapshot.settings.analyticsEnabled)
      if (policy.reset) {
        this.pendingVisit = null
        this.concealDetail()
      }
      if (policy.changed) this.update({})
      this.sidebarSignIn.receive(account)
    }
    this.applyReceiptScope(account)
  }

  private applyReceiptScope(account: CloudSnapshot | null): void {
    const scope = account?.sessionReceiptScope
    const next = scope && scope.expiresAt * 1000 > Date.now() ? scope : null
    const previous = this.cloudReceiptScope
    this.cloudReceiptScope = next
    if (next?.key === previous?.key && next?.expiresAt === previous?.expiresAt) {
      if (next?.live !== previous?.live) {
        this.cloudRevision += 1
        this.refreshCloudSync()
      }
      return
    }
    if (this.cloudReceiptExpiry !== null) clearTimeout(this.cloudReceiptExpiry)
    this.cloudReceiptExpiry = null
    if (next) this.scheduleCloudReceiptExpiry(next.expiresAt)
    this.resetCloudSync(next !== null)
    this.refreshCloudSync()
  }

  private scheduleCloudReceiptExpiry(expiresAt: number): void {
    const remaining = expiresAt * 1000 - Date.now()
    if (remaining <= 0) {
      this.applyCloudAccount(null)
      return
    }
    this.cloudReceiptExpiry = setTimeout(
      () => this.scheduleCloudReceiptExpiry(expiresAt),
      Math.min(remaining, 2_147_483_647),
    )
  }

  /** Fence replies after the account or the local identity inventory changes. */
  private resetCloudSync(available = this.snapshot.cloudSyncAvailable): void {
    this.cloudRevision += 1
    this.cloudReadQueued = null
    this.update({
      cloudSyncAvailable: available,
      cloudSyncStatuses: new Map(),
      cloudSyncReading: false,
      cloudSyncError: false,
    })
  }

  private async watchCloudSync(generation: number): Promise<void> {
    let receivedAccount = false
    await Promise.all([
      this.listen(
        generation,
        desktopCloudPort.watch((account) => {
          if (generation !== this.generation) return
          receivedAccount = true
          this.applyCloudAccount(account)
        }),
      ),
      this.listen(
        generation,
        watchSessionCloudSync((workspaceChanged) => {
          if (generation !== this.generation) return
          if (workspaceChanged) this.cloudRevision += 1
          this.refreshCloudSync()
        }),
      ),
    ])
    if (receivedAccount || generation !== this.generation) return
    const account = await desktopCloudPort.read().catch(() => null)
    if (!receivedAccount && generation === this.generation) this.applyCloudAccount(account)
  }

  private syncExposure(committed = false): void {
    const { subject, active, analysis } = this.snapshot
    const visit = this.visit
    if (!active || !subject || !visit || visit.key !== sessionKey(subject)) {
      if (!active || !subject) this.visit = null
      this.exposure.conceal("session_detail")
      return
    }
    if (!committed) return
    const state = analysisSurfaceState(subject, analysis)
    this.exposure.expose({
      surface: "session_detail",
      origin: visit.origin,
      identity: visit.key,
      ...(visit.id ? { sessionVisit: visit.id } : {}),
      state,
    })
  }

  private attach(listener: () => void, scope?: "detail" | "list" | "local"): () => void {
    this.listeners.add(listener)
    if (scope === "detail") this.activeListeners.add(listener)
    if (scope === "list" || scope === "local") this.listListeners.add(listener)
    if (scope === "local") this.localEntriesListeners.add(listener)
    if (this.listeners.size === 1) void this.start()
    this.syncActive()
    return () => {
      this.listeners.delete(listener)
      this.activeListeners.delete(listener)
      this.listListeners.delete(listener)
      this.localEntriesListeners.delete(listener)
      this.syncActive()
      if (this.listeners.size === 0) this.dispose()
    }
  }

  private async listen(
    generation: number,
    pending: Promise<(() => void) | undefined>,
  ): Promise<void> {
    const stop = await pending.catch(() => null)
    if (!stop) return
    if (generation !== this.generation) stop()
    else this.stops.push(stop)
  }

  private async start(): Promise<void> {
    const generation = ++this.generation
    void this.watchCloudSync(generation)
    // The shell still enforces capture policy while this window loads its launch settings.
    void appInfo()
      .then((info) => {
        if (generation !== this.generation || !info) return
        this.analytics.configure(info.analyticsSupported, info.analyticsEnvironmentDisabled)
        if (!this.analytics.enabled(this.snapshot.settings.analyticsEnabled)) {
          this.pendingVisit = null
          this.concealDetail()
        }
      })
      .catch(() => {})
    let visibilityRevision = 0
    const applyVisibility = (visible: boolean, revision: number) => {
      const commit = () => {
        if (generation !== this.generation || revision !== visibilityRevision) return
        this.visible = visible
        this.syncActive()
      }
      if (visible && !this.visible && this.beforeWindowVisible)
        void this.beforeWindowVisible().then(commit, commit)
      else commit()
    }
    await Promise.all([
      this.listen(
        generation,
        onMainWindowVisibilityChanged((visible) => {
          if (generation !== this.generation) return
          applyVisibility(visible, ++visibilityRevision)
        }),
      ),
      this.listen(
        generation,
        onSettingsChanged((settings) => {
          if (generation !== this.generation) return
          this.settingsVersion += 1
          this.applySettings(settings)
        }),
      ),
      this.listen(
        generation,
        onSessionIndexChanged((change) => {
          if (generation !== this.generation) return
          if (change.cause !== "scan_pass") {
            this.listWorkVersion += 1
            this.invalidated = true
            if (this.snapshot.cloudSyncAvailable) this.resetCloudSync()
            this.onSessionInventoryInvalidated?.()
          }
          if (this.listRunning) {
            if (change.cause === "scan_pass") this.scheduleListRead(true)
            else this.refreshList()
          }
          if (this.snapshot.active) {
            this.scheduleAllocationRead()
            if (change.cause !== "scan_pass") this.refreshAnalysis()
          }
        }),
      ),
      this.listen(
        generation,
        onLiveUsageChanged((liveUsage) => {
          if (generation !== this.generation) return
          this.usageRevision += 1
          if (this.snapshot.active) this.update({ liveUsage })
          this.scheduleAllocationRead()
          if (this.snapshot.active && this.snapshot.subject && !this.sessionQuotaDirty) {
            this.pendingQuota = true
            this.scheduleDetailRead()
          }
        }),
      ),
      this.listen(
        generation,
        onSessionUpdated((update) => {
          if (generation !== this.generation || !this.listRunning) return
          this.applySessionUpdate(update)
        }),
      ),
    ])
    if (generation === this.generation) {
      // The registry, not row data, decides which rows show as active.
      this.stops.push(
        liveSessions.subscribe(() => {
          if (generation !== this.generation || !this.listRunning) return
          const { entries, localEntries } = this.snapshot
          const rows = entries && this.withRegistryActivity(entries)
          const local =
            this.localEntriesRunning && localEntries
              ? this.withRegistryActivity(localEntries)
              : localEntries
          if (rows === entries && local === localEntries) return
          this.update({ ...(rows !== entries ? { entries: rows } : {}), localEntries: local })
        }),
      )
    }
    if (generation !== this.generation) return
    const settingsVersion = this.settingsVersion
    const revision = visibilityRevision
    const [settings, visible] = await Promise.all([
      getSettings().catch(() => DEFAULT_SETTINGS),
      getMainWindowVisible().catch(() => false),
    ])
    if (generation !== this.generation) return
    if (settingsVersion === this.settingsVersion) this.applySettings(settings)
    if (revision === visibilityRevision) applyVisibility(visible, revision)
    this.initialized = true
    this.syncActive()
  }

  /** Recalculate the cohort only when the updated row changes its cost. */
  private replaceRow(
    rows: SessionListEntry[],
    index: number,
    entry: ActivityEntryPayload,
  ): SessionListEntry[] {
    const next = rows.slice()
    const previous = rows[index]!
    const replacement = this.withRegistryActivity([toActivityEntry(entry)])[0]!
    next[index] = replacement
    if (previous.cost?.totalUsd === replacement.cost?.totalUsd) {
      if (replacement.cost && previous.cost)
        replacement.cost.isHighCost = previous.cost.isHighCost === true
      return next
    }
    const threshold = costOutlierThreshold(
      next.flatMap((item) => (item.cost ? [item.cost.totalUsd] : [])),
    )
    next.forEach((item, i) => {
      if (!item.cost) return
      const isHighCost = threshold != null && item.cost.totalUsd > threshold
      if (item.cost.isHighCost !== isHighCost)
        next[i] = { ...item, cost: { ...item.cost, isHighCost } }
    })
    return next
  }

  private applySessionUpdate(update: SessionUpdatedPayload): void {
    const entry = update.entry
    const entries = this.snapshot.entries
    const key = activityEntryKey(entry)
    this.listPatches?.set(key, entry)
    this.appendPatches?.set(key, entry)
    if (!entry.remoteHostId) this.localPatches?.set(key, entry)
    const localEntries = this.snapshot.localEntries
    const localPatch: Partial<MainActivitySnapshot> = {}
    if (!entry.remoteHostId && localEntries && this.localEntriesRunning) {
      const index = localEntries.findIndex((item) => activityEntryKey(item) === key)
      if (index >= 0) localPatch.localEntries = this.replaceRow(localEntries, index, entry)
    }
    const index = entries?.findIndex((item) => activityEntryKey(item) === key) ?? -1
    const days = this.snapshot.settings.activityWindowDays
    const now = new Date()
    if (entries && index >= 0) {
      const loaded = entries[index]!
      this.update({ ...localPatch, entries: this.replaceRow(entries, index, entry) })
      if (
        loaded.timestamp !== entry.timestamp &&
        isWithinActivityDays(loaded.timestamp, days, now) !==
          isWithinActivityDays(entry.timestamp, days, now)
      )
        this.scheduleListRead(!entry.remoteHostId)
      if (this.snapshot.active) this.selectDefaultEntry()
    } else if (
      this.appendedHistory &&
      this.tailTimestamp &&
      entry.timestamp >= this.tailTimestamp &&
      !this.snapshot.settings.disabledAgents.includes(entry.agent)
    ) {
      // A live row can move ahead of the native scan position between reads.
      this.update({ ...localPatch, entries: this.mergeActivityRows([entry], new Map(), true) })
      this.updateListInterests()
      // The cached rows do not show whether the session was already counted.
      if (isWithinActivityDays(entry.timestamp, days, now))
        this.scheduleListRead(!entry.remoteHostId)
      else if (!entry.remoteHostId) this.retryLocalEntries()
    } else if (this.listRunning) {
      if (localPatch.localEntries) this.update(localPatch)
      const readLocal =
        !entry.remoteHostId &&
        !localPatch.localEntries &&
        !!(localEntries || !this.localPatches)
      if (entries || !this.listPatches) this.scheduleListRead(readLocal)
      else if (readLocal) this.retryLocalEntries()
    }
    const { subject, active } = this.snapshot
    if (!active) return
    const { analysis, usage, limits, metadata, title } = update.facets
    if (analysis || usage || limits) this.scheduleAllocationRead()
    if (
      (analysis || usage || limits || metadata || title) &&
      subject &&
      localSessionKey(
        subject.agent,
        subject.subagent?.parentSessionId ?? subject.sessionId,
        subject.wslDistro,
        subject.remoteHostId,
      ) === key
    ) {
      // The detail payload owns the stored title, source paths and active flag.
      this.pendingAnalysis ||= (analysis || metadata || title) && !this.analysisDirty
      this.pendingQuota ||= (analysis || usage || limits) && !this.sessionQuotaDirty
      this.pendingMemories ||= analysis && !this.sessionMemoriesDirty
      this.scheduleDetailRead()
    }
  }

  /** Read the first change now and merge later facets until the next read. */
  private scheduleDetailRead(): void {
    if (
      this.detailTimer !== null ||
      !(this.pendingAnalysis || this.pendingQuota || this.pendingMemories)
    )
      return
    const delay = this.nextDetailRead - Date.now()
    if (delay > 0) {
      this.detailTimer = setTimeout(() => {
        this.detailTimer = null
        this.scheduleDetailRead()
      }, delay)
    } else this.readChangedDetails()
  }

  private readChangedDetails = (): void => {
    const { pendingAnalysis, pendingQuota, pendingMemories } = this
    this.resetDetailReads()
    this.nextDetailRead = Date.now() + DETAIL_REFRESH_MIN_MS
    if (pendingQuota) this.refreshSessionQuota()
    if (pendingMemories) this.refreshSessionMemories()
    if (pendingAnalysis) {
      // Publish the current read before the next one. Only invalidation rejects it.
      if (this.analysisTask) this.analysisDirty = true
      else this.refreshAnalysis()
    }
  }

  /** A queued successor can start much later than its event. Keep the first update after selection immediate. */
  private noteDetailReadStart(): void {
    if (this.nextDetailRead !== 0) this.nextDetailRead = Date.now() + DETAIL_REFRESH_MIN_MS
  }

  private resetDetailReads(): void {
    if (this.detailTimer !== null) clearTimeout(this.detailTimer)
    this.detailTimer = null
    this.nextDetailRead = 0
    this.pendingAnalysis = false
    this.pendingQuota = false
    this.pendingMemories = false
  }

  /** Active pills come from the lifecycle registry, never from row timestamps. */
  private withRegistryActivity(entries: SessionListEntry[]): SessionListEntry[] {
    return withRegistryActivity(liveSessions.getSnapshot(), entries)
  }

  private applySettings(settings: AppSettings): void {
    const previous = this.snapshot.settings
    const next = this.settingsWrite
      ? { ...settings, sessionFilter: previous.sessionFilter }
      : settings
    const filters = this.settingsWrite
      ? this.snapshot.filters
      : parseSessionFilters(next.sessionFilter)
    const filterChanged =
      serializeSessionFilters(filters) !== serializeSessionFilters(this.snapshot.filters)
    const scopeChanged =
      next.activityWindowDays !== previous.activityWindowDays ||
      next.disabledAgents.join() !== previous.disabledAgents.join()
    if (!this.analytics.required && next.analyticsEnabled !== previous.analyticsEnabled) {
      this.pendingVisit = null
      this.concealDetail()
    }
    if (scopeChanged) {
      this.listWorkVersion += 1
      this.closeActivityStream()
      this.sessionTotalDay = null
    }
    this.update({
      settings: next,
      settingsError: false,
      filters,
      ...(scopeChanged
        ? {
            entries: null,
            sessionTotal: null,
            localEntries: null,
            availableAgents: [],
            hasMoreSessions: false,
            listError: false,
            localEntriesError: false,
            loadMoreSessionsError: false,
          }
        : {}),
    })
    if (next.analyticsEnabled !== previous.analyticsEnabled) this.syncSignInAnalytics()
    if (filterChanged && !this.restoringNavigation) this.onNavigation?.("automatic")
    if (scopeChanged) {
      if (this.listRunning) this.updateListInterests()
      this.refreshList()
      if (this.snapshot.active) this.refreshUsage(false)
    }
  }

  private syncActive(): void {
    this.syncSignInAnalytics()
    const listActive =
      this.initialized &&
      this.visible &&
      (this.activeListeners.size > 0 || this.listListeners.size > 0)
    const detailActive = this.initialized && this.visible && this.activeListeners.size > 0
    const listChanged = listActive !== this.listRunning
    const detailChanged = detailActive !== this.snapshot.active
    const localEntriesActive = listActive && this.localEntriesListeners.size > 0
    const localChanged = localEntriesActive !== this.localEntriesRunning
    this.localEntriesRunning = localEntriesActive
    if (localChanged && !listChanged) {
      this.localPatches = null
      this.updateListInterests()
      if (localEntriesActive) this.retryLocalEntries()
    }
    if (!listChanged && !detailChanged) return
    this.workVersion += 1
    if (listChanged) this.listWorkVersion += 1
    this.listRunning = listActive
    if (detailChanged) this.update({ active: detailActive, now: Date.now(), refreshing: false })
    if (this.timer) clearInterval(this.timer)
    this.timer = null
    if (!detailActive) {
      this.resetDetailReads()
      this.cancelAllocationRead()
      this.cloudRevision += 1
      this.cloudReadQueued = null
    }
    if (!listActive) {
      this.resetListReads()
      if (listChanged) this.reconcileOnResume = true
      liveSessions.clearInterest(this)
    }
    if (!detailActive) {
      this.analysisRun += 1
      this.analysisTask = null
      this.sessionQuotaRun += 1
      this.sessionQuotaTask = null
      this.sessionMemoriesRun += 1
      this.sessionMemoriesTask = null
    }
    if (listActive) {
      const rows = this.snapshot.entries
      if (rows) {
        this.update({ entries: this.withRegistryActivity(rows) })
        this.updateListInterests()
      }
      if (listChanged) this.refreshList()
    }
    if (detailActive) {
      if (detailChanged) this.refreshCloudSync()
      this.timer = setInterval(() => {
        const now = Date.now()
        this.update({ now })
        if (
          this.sessionTotalDay !== null &&
          this.sessionTotalDay !== new Date(now).toDateString() &&
          !this.listTask
        )
          this.refreshList()
        if (
          !this.cloudReadTask &&
          (this.snapshot.cloudSyncError ||
            [...this.snapshot.cloudSyncStatuses.values()].some(
              (status) => status.workspaceCheckRequired,
            ))
        )
          this.refreshCloudSync()
      }, 30_000)
      if (detailChanged) {
        const hadSubject = this.snapshot.subject !== null
        if (this.snapshot.entries && !hadSubject) this.selectDefaultEntry()
        this.refreshUsage()
        if (hadSubject || this.snapshot.subject === null) {
          this.refreshAnalysis()
          this.refreshSessionQuota()
          this.refreshSessionMemories()
        }
      }
    }
  }

  dispose = (): void => {
    this.resetListReads()
    this.resetDetailReads()
    this.cancelAllocationRead()
    this.generation += 1
    this.analytics = new VisitAnalytics()
    this.signInButtonVisible = false
    this.sidebarSignIn.dispose()
    this.applyCloudAccount(null)
    this.workVersion += 1
    this.listWorkVersion += 1
    this.invalidateDetailRequests()
    this.initialized = false
    this.visible = false
    this.listRunning = false
    this.localEntriesRunning = false
    this.closeActivityStream()
    for (const stop of this.stops.splice(0)) stop()
    liveSessions.clearInterest(this)
    if (this.timer) clearInterval(this.timer)
    this.timer = null
    this.update({ active: false, refreshing: false, cloudSignIn: null })
  }

  refreshList = (): void => {
    this.resetListReads()
    this.retryLocalEntries()
    this.refreshActivityStream()
  }

  /** Bound repeated misses without delaying navigation or explicit retries. */
  private scheduleListRead(local: boolean): void {
    this.localReadPending ||= local
    if (this.listTimer !== null) return
    const delay = this.nextListRead - Date.now()
    if (delay > 0) this.listTimer = setTimeout(this.readChangedLists, delay)
    else this.readChangedLists()
  }

  private readChangedLists = (): void => {
    this.listTimer = null
    this.nextListRead = Date.now() + LIST_REFRESH_MIN_MS
    const local = this.localReadPending
    this.localReadPending = false
    if (local) this.retryLocalEntries()
    this.refreshActivityStream()
  }

  private resetListReads(): void {
    if (this.listTimer !== null) clearTimeout(this.listTimer)
    this.listTimer = null
    this.nextListRead = 0
    this.localReadPending = false
  }

  private refreshActivityStream(): void {
    // A queued refresh does not invalidate the current read or its row patches.
    this.listDirty = true
    this.startListRefresh()
  }

  private startListRefresh(): void {
    if (
      !this.listDirty ||
      !this.listRunning ||
      this.listTask ||
      this.snapshot.loadingMoreSessions
    )
      return
    this.listTask = this.loadList().finally(() => {
      this.listTask = null
      if (!this.appendTask) this.startListRefresh()
    })
  }

  /** Refresh the local-only list independently of the Sessions stream. */
  retryLocalEntries = (): void => {
    if (!this.localEntriesRunning) return
    this.overviewDirty = true
    if (this.overviewTask) return
    this.overviewTask = this.loadLocalEntries().finally(() => {
      this.overviewTask = null
      if (this.overviewDirty) this.retryLocalEntries()
    })
  }

  private async loadLocalEntries(): Promise<void> {
    while (this.overviewDirty && this.localEntriesRunning) {
      this.overviewDirty = false
      const version = this.listWorkVersion
      const days = this.snapshot.settings.activityWindowDays
      const patches = new Map<string, ActivityEntryPayload>()
      this.localPatches = patches
      try {
        const rows = await listOverviewSessions(days)
        if (this.localPatches !== patches || version !== this.listWorkVersion) continue
        if (!this.snapshot.localEntries) this.overviewDirty ||= hasUnlistedPatch(rows, patches)
        const localRows = rows.map((row) => patches.get(activityEntryKey(row)) ?? row)
        this.update({
          localEntries: this.withRegistryActivity(toActivityEntries(localRows)),
          localEntriesError: false,
        })
        this.updateListInterests()
      } catch {
        if (this.localEntriesRunning && version === this.listWorkVersion && !this.overviewDirty)
          this.update({ localEntriesError: true })
      } finally {
        this.localPatches = null
      }
    }
  }

  private closeActivityStream(): void {
    const stream = this.activityStream
    this.activityStream = null
    this.appendPatches = null
    this.appendedHistory = false
    this.tailTimestamp = undefined
    stream?.close()
  }

  private updateListInterests(): void {
    if (!this.listRunning) return
    const { entries, localEntries } = this.snapshot
    const local = this.localEntriesRunning ? localEntries : null
    liveSessions.setInterest(this, listInterests([...(entries ?? []), ...(local ?? [])]))
  }

  /** Request more rows for the current stream. Keep the list visible on failure. */
  loadMoreSessions = (): Promise<void> => {
    this.appendTask ??= this.appendActivity().finally(() => {
      this.appendTask = null
      this.startListRefresh()
    })
    return this.appendTask
  }

  private async appendActivity(): Promise<void> {
    if (this.snapshot.listError && this.activityStream && !this.listTask)
      this.refreshActivityStream()
    while (this.listTask) await this.listTask
    if (
      !this.snapshot.active ||
      this.snapshot.listError ||
      !this.snapshot.hasMoreSessions ||
      this.snapshot.loadingMoreSessions
    )
      return
    const stream = this.activityStream
    if (!stream) {
      this.refreshList()
      return
    }
    const version = this.listWorkVersion
    const patches = (this.appendPatches ??= new Map<string, ActivityEntryPayload>())
    this.update({ loadingMoreSessions: true, loadMoreSessionsError: false })
    try {
      const batch = await stream.read()
      if (stream !== this.activityStream || this.invalidated) return
      this.appendPatches = null
      // Account for an append that settles while the window is hidden. The native
      // stream has advanced, so publish these rows before the next visible refresh.
      this.appendedHistory = true
      this.tailTimestamp = batch.entries.at(-1)?.timestamp ?? this.tailTimestamp
      const rows = new Map(batch.entries.map((row) => [activityEntryKey(row), row]))
      const tail = this.tailTimestamp
      if (tail) {
        // Include updates that moved into the range after the native read.
        const { disabledAgents } = this.snapshot.settings
        for (const [key, row] of patches) {
          if (row.timestamp >= tail && !disabledAgents.includes(row.agent)) rows.set(key, row)
        }
      }
      const entries = this.mergeActivityRows([...rows.values()], patches, true)
      this.update({ entries, hasMoreSessions: !batch.exhausted, now: Date.now() })
      if (version === this.listWorkVersion && this.listRunning) this.updateListInterests()
    } catch {
      if (stream === this.activityStream && !this.invalidated)
        this.update({ loadMoreSessionsError: true })
    } finally {
      this.update({ loadingMoreSessions: false })
      this.startListRefresh()
    }
  }

  private mergeActivityRows(
    rows: ActivityEntryPayload[],
    patches: ReadonlyMap<string, ActivityEntryPayload>,
    keepHistory: boolean,
  ): SessionListEntry[] {
    const entries = new Map<string, SessionListEntry>()
    if (keepHistory)
      for (const entry of this.snapshot.entries ?? [])
        entries.set(activityEntryKey(entry), entry)
    for (const entry of toActivityEntries(
      rows.map((row) => patches.get(activityEntryKey(row)) ?? row),
    ))
      entries.set(activityEntryKey(entry), entry)
    return this.withRegistryActivity([...entries.values()])
  }

  private async loadList(): Promise<void> {
    while (this.listDirty && this.listRunning) {
      this.listDirty = false
      const version = this.listWorkVersion
      const { activityWindowDays: days } = this.snapshot.settings
      const appendFailed = this.snapshot.loadMoreSessionsError
      const reset =
        !this.activityStream || (!this.appendedHistory && !appendFailed) || this.invalidated
      const invalidated = this.invalidated
      this.invalidated = false
      if (reset) {
        this.closeActivityStream()
        this.activityStream = openSessionActivityStream(days)
      }
      const stream = this.activityStream!
      const patches = new Map<string, ActivityEntryPayload>()
      this.listPatches = patches
      const isCurrent = () => version === this.listWorkVersion
      try {
        const totalDay = new Date().toDateString()
        const batch = await (reset ? stream.read() : stream.refresh(this.reconcileOnResume))
        if (batch.replayedRefresh && stream === this.activityStream) {
          // Read the head again before publication. A replay can contain old rows
          // or predate a reconciliation request.
          this.invalidated ||= !!batch.reset
          this.listDirty = true
          continue
        }
        if (!isCurrent()) {
          this.invalidated ||= invalidated || !!batch.reset
          continue
        }
        this.reconcileOnResume = false
        if (batch.reset) {
          this.appendedHistory = false
          this.appendPatches = null
        }
        if (!this.appendedHistory) this.tailTimestamp = batch.entries.at(-1)?.timestamp
        // A failed append can still have a replayable batch beyond the displayed rows.
        const retryAppend = appendFailed && !reset && !batch.reset
        this.sessionTotalDay = batch.total == null ? null : totalDay
        if (!this.snapshot.entries) this.listDirty ||= hasUnlistedPatch(batch.entries, patches)
        this.update({
          entries: this.mergeActivityRows(
            batch.entries,
            patches,
            !reset && this.appendedHistory,
          ),
          availableAgents: batch.agents ?? [],
          sessionTotal: batch.total ?? null,
          hasMoreSessions: retryAppend || !batch.exhausted,
          loadMoreSessionsError: retryAppend,
          listError: false,
          now: Date.now(),
        })
        this.updateListInterests()
        if (this.snapshot.active) this.selectDefaultEntry()
        // Let a waiting append use this cursor before the next routine head refresh.
        if (this.appendTask && !this.invalidated && stream === this.activityStream) break
      } catch {
        if (reset && stream === this.activityStream) this.closeActivityStream()
        if (isCurrent()) this.update({ listError: true })
        this.invalidated ||= invalidated
      } finally {
        this.listPatches = null
      }
    }
  }

  private selectDefaultEntry(): void {
    if (!this.defaultSelectionPending || this.snapshot.subject) return
    const now = new Date(this.snapshot.now)
    const entry = orderedActivityEntries(this.snapshot).find(
      (item) => item.sessionId && (item.isActive || activityDayAge(item.timestamp, now) === 0),
    )
    if (entry) this.open(subjectForEntry(entry), [], "automatic", { route: "automatic" })
  }

  selectEntry = (entry: SessionListEntry, adjacent = false): void => {
    if (!entry.sessionId) return
    const subject = subjectForEntry(entry)
    const key = sessionKey(subject)
    const { agents, result, spend, cloudSync } = this.snapshot.filters
    const filtered =
      agents.length > 0 ||
      result !== "all" ||
      spend !== "all" ||
      (this.snapshot.cloudSyncAvailable && cloudSync !== undefined)
    const hint: SessionNavigationHint = {
      route: adjacent ? "adjacent" : filtered ? "filtered_list" : "session_list",
    }
    if (this.snapshot.subject && sessionKey(this.snapshot.subject) === key) {
      if (this.visit?.key !== key) {
        this.pendingVisit = { key, hint }
        this.exposureOrigin = "user"
      }
      return
    }
    this.open(subject, [], "user", hint)
  }

  revealDetail(): void {
    if (this.snapshot.subject) {
      this.update({ detailRevealRevision: this.snapshot.detailRevealRevision + 1 })
    }
  }

  openRelated = (subject: SessionSubject): void => {
    const current = this.snapshot.subject
    if (current && sessionKey(current) === sessionKey(subject)) return
    this.open(subject, current ? [...this.snapshot.history, current] : [], "user", {
      route: "related",
    })
  }

  goBack = (): void => {
    const previous = this.snapshot.history.at(-1)
    if (previous)
      this.open(previous, this.snapshot.history.slice(0, -1), "user", { route: "history" })
  }

  /** Ignore late replies and let the next selection start its own reads immediately. */
  private invalidateDetailRequests(): void {
    this.analysisVersion += 1
    this.analysisRun += 1
    this.analysisTask = null
    this.sessionQuotaVersion += 1
    this.sessionQuotaRun += 1
    this.sessionQuotaTask = null
    this.sessionMemoriesVersion += 1
    this.sessionMemoriesRun += 1
    this.sessionMemoriesTask = null
  }

  private open(
    subject: SessionSubject,
    history: SessionSubject[],
    origin: SurfaceOrigin,
    hint: SessionNavigationHint = { route: "return" },
  ): void {
    this.resetDetailReads()
    this.exposureOrigin = origin
    this.pendingVisit = { key: sessionKey(subject), hint }
    this.defaultSelectionPending = false
    this.invalidateDetailRequests()
    this.update({
      subject,
      history,
      analysis: null,
      loading: true,
      refreshing: false,
      sessionQuota: null,
      sessionMemories: null,
    })
    this.refreshAnalysis()
    this.refreshSessionQuota()
    this.refreshSessionMemories()
    if (!this.restoringNavigation) this.onNavigation?.(origin)
  }

  clearSelection = (): void => {
    this.resetDetailReads()
    this.pendingVisit = null
    this.defaultSelectionPending = false
    this.invalidateDetailRequests()
    this.update({
      subject: null,
      history: [],
      analysis: null,
      loading: false,
      refreshing: false,
      sessionQuota: null,
      sessionMemories: null,
    })
  }

  private removeSubject(subject: SessionSubject): void {
    this.clearSelection()
    this.onDeleted?.(subject)
  }

  removeDeletedSubject = (subject: SessionSubject): void => {
    const current = this.snapshot.subject
    if (!current || sessionKey(current) !== sessionKey(subject)) return
    this.removeSubject(current)
  }

  deleted = (): void => {
    const subject = this.snapshot.subject
    if (subject) this.removeSubject(subject)
    this.listWorkVersion += 1
    this.invalidated = true
    this.refreshList()
    this.refreshUsage()
  }

  refreshAnalysis = (): void => {
    this.analysisVersion += 1
    this.analysisDirty = true
    if (!this.snapshot.active || !this.snapshot.subject || this.analysisTask) return
    const run = ++this.analysisRun
    this.analysisTask = this.loadAnalysis(run).finally(() => {
      if (run !== this.analysisRun) return
      this.analysisTask = null
      if (this.analysisDirty && this.snapshot.active && this.snapshot.subject)
        this.refreshAnalysis()
    })
  }

  private async loadAnalysis(run: number): Promise<void> {
    while (
      run === this.analysisRun &&
      this.analysisDirty &&
      this.snapshot.active &&
      this.snapshot.subject
    ) {
      this.analysisDirty = false
      const subject = this.snapshot.subject
      const key = sessionKey(subject)
      const version = this.analysisVersion
      const work = this.workVersion
      this.update({ loading: !this.snapshot.analysis, refreshing: !!this.snapshot.analysis })
      try {
        this.noteDetailReadStart()
        const payload = await loadSessionAnalysis(subject)
        if (version !== this.analysisVersion || work !== this.workVersion) continue
        this.update({
          analysis: { key, payload, error: false },
          loading: false,
          refreshing: false,
        })
      } catch {
        if (version !== this.analysisVersion || work !== this.workVersion) continue
        this.update({
          analysis: { key, payload: this.snapshot.analysis?.payload ?? null, error: true },
          loading: false,
          refreshing: false,
        })
      }
    }
  }

  refreshSessionQuota = (): void => {
    this.sessionQuotaDirty = true
    if (!this.snapshot.active || !this.snapshot.subject || this.sessionQuotaTask) return
    const run = ++this.sessionQuotaRun
    this.sessionQuotaTask = this.loadSessionQuota(run).finally(() => {
      if (run !== this.sessionQuotaRun) return
      this.sessionQuotaTask = null
      if (this.sessionQuotaDirty && this.snapshot.active && this.snapshot.subject)
        this.refreshSessionQuota()
    })
  }

  /**
   * One subject's quota contributions, loaded alongside its analysis. A
   * failure keeps the last good value, so it never blanks the rest of the
   * detail view.
   */
  private async loadSessionQuota(run: number): Promise<void> {
    while (
      run === this.sessionQuotaRun &&
      this.sessionQuotaDirty &&
      this.snapshot.active &&
      this.snapshot.subject
    ) {
      this.sessionQuotaDirty = false
      const subject = this.snapshot.subject
      const version = this.sessionQuotaVersion
      const work = this.workVersion
      try {
        if (subject.remoteHostId) {
          this.update({ sessionQuota: null })
          continue
        }
        this.noteDetailReadStart()
        const sessionQuota = await getSessionQuota({
          agent: subject.agent,
          sessionId: subject.subagent?.parentSessionId ?? subject.sessionId,
          wslDistro: subject.wslDistro ?? null,
        })
        if (version !== this.sessionQuotaVersion || work !== this.workVersion) continue
        this.update({ sessionQuota })
      } catch {
        // Keep the last good payload; a failed load is not shown.
      }
    }
  }

  refreshSessionMemories = (): void => {
    this.sessionMemoriesDirty = true
    if (!this.snapshot.active || !this.snapshot.subject || this.sessionMemoriesTask) return
    const run = ++this.sessionMemoriesRun
    this.sessionMemoriesTask = this.loadSessionMemories(run).finally(() => {
      if (run !== this.sessionMemoriesRun) return
      this.sessionMemoriesTask = null
      if (this.sessionMemoriesDirty && this.snapshot.active && this.snapshot.subject)
        this.refreshSessionMemories()
    })
  }

  /**
   * The memories one subject read or wrote. A failure keeps the last good
   * value, so it never blanks the rest of the detail view.
   */
  private async loadSessionMemories(run: number): Promise<void> {
    while (
      run === this.sessionMemoriesRun &&
      this.sessionMemoriesDirty &&
      this.snapshot.active &&
      this.snapshot.subject
    ) {
      this.sessionMemoriesDirty = false
      const subject = this.snapshot.subject
      const version = this.sessionMemoriesVersion
      const work = this.workVersion
      try {
        if (subject.remoteHostId) {
          this.update({ sessionMemories: null })
          continue
        }
        this.noteDetailReadStart()
        const sessionMemories = await getSessionMemories({
          agent: subject.agent,
          sessionId: subject.subagent?.parentSessionId ?? subject.sessionId,
          wslDistro: subject.wslDistro ?? null,
          remoteHostId: null,
        })
        if (version !== this.sessionMemoriesVersion || work !== this.workVersion) continue
        this.update({ sessionMemories })
      } catch {
        // Keep the last good payload; a failed load is not shown.
      }
    }
  }

  private cancelAllocationRead(): void {
    if (this.allocationTimer !== null) clearTimeout(this.allocationTimer)
    this.allocationTimer = null
  }

  /** Coalesce row and meter events without postponing the next read on each event. */
  private scheduleAllocationRead(): void {
    if (!this.snapshot.active || this.usageDirty || this.allocationTimer !== null) return
    const delay = this.nextAllocationRead - Date.now()
    if (delay <= 0) this.refreshUsage(false)
    else this.allocationTimer = setTimeout(() => this.refreshUsage(false), delay)
  }

  private refreshUsage(readLive = true): void {
    this.cancelAllocationRead()
    this.usageDirty = true
    this.liveUsageDirty ||= readLive
    if (!this.snapshot.active || this.usageTask) return
    this.usageTask = this.loadUsage().finally(() => {
      this.usageTask = null
      if (this.usageDirty && this.snapshot.active) this.refreshUsage(this.liveUsageDirty)
    })
  }

  private async loadUsage(): Promise<void> {
    while (this.usageDirty && this.snapshot.active) {
      this.usageDirty = false
      const version = this.workVersion
      const revision = this.usageRevision
      this.nextAllocationRead = Date.now() + ALLOCATION_REFRESH_MIN_MS
      const readLive = this.liveUsageDirty
      this.liveUsageDirty = false
      const [liveUsage, allocations] = await Promise.all([
        readLive ? getLiveUsage().catch(() => null) : null,
        getSessionLimitAllocations().catch(() => null),
      ])
      if (version !== this.workVersion) continue
      this.update({
        ...(liveUsage && revision === this.usageRevision ? { liveUsage } : {}),
        ...(allocations ? { allocations } : {}),
      })
    }
  }

  setBadgeMetric = (metric: AppSettings["sessionBadgeMetric"]): Promise<void> => {
    this.settingsVersion += 1
    return this.persistSettings({ sessionBadgeMetric: metric })
  }

  private persistSettings(patch: Partial<AppSettings>): Promise<void> {
    // Save in gesture order and read current settings before each write.
    const write: Promise<void> = (this.settingsWrite ?? Promise.resolve())
      .then(async () => setSettings({ ...(await getSettings()), ...patch }))
      .then((saved) => {
        if (this.settingsWrite !== write) return
        this.settingsWrite = null
        try {
          this.applySettings(saved)
        } catch {
          if (this.settingsWrite === null) this.update({ settingsError: true })
        }
      })
      .catch(() => {
        if (this.settingsWrite !== write) return
        this.settingsWrite = null
        this.update({ settingsError: true })
      })
    this.settingsWrite = write
    return write
  }

  toggleAgent = (agent: string): void => {
    if (!agent.trim()) return
    const filters = this.snapshot.filters
    const selected = filters.agents.includes(agent)
    this.changeFilters(
      {
        ...filters,
        agents: selected
          ? filters.agents.filter((value) => value !== agent)
          : [...filters.agents, agent],
      },
      selected ? "agent_removed" : "agent_added",
      agent,
    )
  }

  resetAgents = (): void => {
    this.changeFilters({ ...this.snapshot.filters, agents: [] }, "agents_all")
  }

  setResultFilter = (result: SessionResultFilter): void => {
    this.changeFilters({ ...this.snapshot.filters, result }, `result_${result}`)
  }

  setSpendFilter = (spend: SessionSpendFilter): void => {
    this.changeFilters({ ...this.snapshot.filters, spend }, `spend_${spend}`)
  }

  /** Change the Cloud facet without changing the other session preferences. */
  setCloudSyncFilter = (value: SessionCloudSyncFilter): void => {
    const { agents, result, spend } = this.snapshot.filters
    this.changeFilters(
      { agents, result, spend, ...(value === "all" ? {} : { cloudSync: value }) },
      `cloud_sync_${value}`,
    )
  }

  clearFilters = (): void => {
    this.changeFilters(parseSessionFilters("all"), "cleared_all")
  }

  private changeFilters(
    filters: SessionFilters,
    action?: SessionFilterAction,
    agent?: string,
    origin: SurfaceOrigin = "user",
  ): void {
    const normalized = normalizeSessionFilters(filters)
    const id = serializeSessionFilters(normalized)
    if (serializeSessionFilters(this.snapshot.filters) === id) return
    this.filterVisit =
      action &&
      action !== "cleared_all" &&
      (normalized.agents.length > 0 ||
        normalized.result !== "all" ||
        normalized.spend !== "all" ||
        normalized.cloudSync !== undefined)
        ? { key: id, seen: new Set() }
        : null
    this.settingsVersion += 1
    this.update({
      settings: { ...this.snapshot.settings, sessionFilter: id },
      filters: normalized,
    })
    void this.persistSettings({ sessionFilter: id })
    if (!this.restoringNavigation) this.onNavigation?.(origin)
    if (action) {
      noteInteraction({
        kind: "sessionFiltersChanged",
        action,
        ...(agent && AGENT_SLUGS.includes(agent) ? { agent } : {}),
      })
    }
  }
}

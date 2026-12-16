import {
  cancelChecksReport,
  getBurnCheckAggregateWins,
  getChecksReport,
  listBurnCheckTargets,
  onChecksReportChanged,
  isInstalledCheckId,
  type AggregateWinsPayload,
  type BurnCheckDetectorId,
  type CheckId,
  type BurnCheckTargetListPayload,
  type ChecksReportPayload,
} from "../../../lib/insightsIpc"
import { invoke } from "@tauri-apps/api/core"
import { listen } from "../../../lib/tauriEvents"
import {
  getMainWindowVisible,
  noteInteraction,
  onMainWindowVisibilityChanged,
} from "../../../lib/ipc"
import { SurfaceExposureTracker } from "../../../lib/surfaceExposure"
import { checkRows } from "../../../lib/presentation/checkRows"

export interface BurnChecksControllerAdapter {
  getReport(consumerId: string): Promise<ChecksReportPayload | null>
  getAggregateWins(): Promise<AggregateWinsPayload | null>
  getTargets(detector: BurnCheckDetectorId): Promise<BurnCheckTargetListPayload | null>
  cancelReport(consumerId: string): Promise<void>
  getVisible(): Promise<boolean>
  onVisible(handler: (visible: boolean) => void): Promise<() => void>
  onChanged(handler: (change?: "summaryOnly" | null) => void): Promise<() => void>
  getSnoozedDetectors?(): Promise<ReadonlySet<BurnCheckDetectorId>>
  onSnoozesChanged?(handler: () => void): Promise<() => void>
}

const productionAdapter: BurnChecksControllerAdapter = {
  getReport: (consumerId) => getChecksReport(consumerId),
  getAggregateWins: () => getBurnCheckAggregateWins(),
  getTargets: (detector) => listBurnCheckTargets(detector),
  cancelReport: (consumerId) => cancelChecksReport(consumerId),
  getVisible: () => getMainWindowVisible(),
  onVisible: (handler) => onMainWindowVisibilityChanged(handler),
  onChanged: (handler) => onChecksReportChanged(handler),
  getSnoozedDetectors: async () => {
    const snoozes = await invoke<Array<{ detector: CheckId }>>("list_burn_check_snoozes")
    return new Set(
      snoozes.map((snooze) => snooze.detector).filter((id) => !isInstalledCheckId(id)),
    )
  },
  onSnoozesChanged: (handler) => listen("checks:snoozes-changed", handler),
}

interface BurnCheckTargetState {
  data: BurnCheckTargetListPayload | null
  loading: boolean
  error: boolean
}

export interface BurnChecksControllerSnapshot {
  active: boolean
  report: ChecksReportPayload | null
  aggregate: AggregateWinsPayload | null
  loading: boolean
  refreshing: boolean
  error: boolean
  targets: Partial<Record<CheckId, BurnCheckTargetState>>
}

let nextConsumer = 0
const progressDelayMs = 2_000
const changeDelayMs = 250
const maxRetryDelayMs = 30_000

/** Own the main window's Checks reads without sharing the popover consumer. */
export class BurnChecksController {
  private readonly adapter: BurnChecksControllerAdapter
  private snapshot: BurnChecksControllerSnapshot = {
    active: false,
    report: null,
    aggregate: null,
    loading: false,
    refreshing: false,
    error: false,
    targets: {},
  }
  private consumerId: string | null = null
  private readonly listeners = new Set<() => void>()
  private readonly activeListeners = new Set<() => void>()
  private readonly stops: Array<() => void> = []
  private generation = 0
  private workVersion = 0
  private refreshVersion = 0
  private reportVersion = 0
  private aggregateVersion = 0
  private visible = false
  private initialized = false
  private refreshTask: Promise<void> | null = null
  private refreshDirty = false
  private pendingChange: "summaryOnly" | "full" | null = null
  private changeTimer: ReturnType<typeof setTimeout> | null = null
  private retryDelayMs = 0
  private nextChangeAt = 0
  private targetTasks = new Map<BurnCheckDetectorId, Promise<void>>()
  private targetVersions = new Map<BurnCheckDetectorId, number>()
  private readonly exposure = new SurfaceExposureTracker()
  private exposureGeneration: number | null = null
  private readonly visibleTargets = new Set<BurnCheckDetectorId>()
  private readonly observedTargets = new Set<BurnCheckDetectorId>()
  private readonly observedOutcomes = new Set<string>()
  private snoozedDetectors = new Set<BurnCheckDetectorId>()
  private snoozesLoaded = false
  private snoozeRevision = 0

  constructor(adapter: BurnChecksControllerAdapter = productionAdapter) {
    this.adapter = adapter
  }

  getSnapshot = (): BurnChecksControllerSnapshot => this.snapshot
  subscribe = (listener: () => void): (() => void) => this.attach(listener, true)
  subscribeInactive = (listener: () => void): (() => void) => this.attach(listener, false)

  private update(patch: Partial<BurnChecksControllerSnapshot>): void {
    this.snapshot = { ...this.snapshot, ...patch }
    for (const listener of this.listeners) listener()
  }

  private attach(listener: () => void, active: boolean): () => void {
    this.listeners.add(listener)
    if (active) this.activeListeners.add(listener)
    if (this.listeners.size === 1) void this.start()
    this.syncActive()
    return () => {
      this.listeners.delete(listener)
      this.activeListeners.delete(listener)
      this.syncActive()
      if (this.listeners.size === 0) this.dispose()
    }
  }

  private async listen(generation: number, pending: Promise<() => void>): Promise<void> {
    const stop = await pending.catch(() => null)
    if (!stop) return
    if (generation !== this.generation) stop()
    else this.stops.push(stop)
  }

  private async start(): Promise<void> {
    const generation = ++this.generation
    let visibilityRevision = 0
    await Promise.all([
      this.listen(
        generation,
        this.adapter.onVisible((visible) => {
          if (generation !== this.generation) return
          visibilityRevision += 1
          this.visible = visible
          this.syncActive()
        }),
      ),
      this.listen(
        generation,
        this.adapter.onChanged((change) => {
          if (generation !== this.generation || !this.snapshot.active) return
          if (change === "summaryOnly") {
            this.pendingChange ??= change
          } else if (this.pendingChange !== "full") {
            if (!this.retryDelayMs) this.clearChangeTimer()
            this.pendingChange = "full"
          }
          this.scheduleChange()
        }),
      ),
      ...(this.adapter.onSnoozesChanged
        ? [
            this.listen(
              generation,
              this.adapter.onSnoozesChanged(() => {
                if (generation === this.generation && this.snapshot.active) this.reloadSnoozes()
              }),
            ),
          ]
        : []),
    ])
    const revision = visibilityRevision
    const visible = await this.adapter.getVisible().catch(() => false)
    if (generation !== this.generation) return
    if (revision === visibilityRevision) this.visible = visible
    this.initialized = true
    this.syncActive()
  }

  private syncActive(): void {
    const active = this.initialized && this.visible && this.activeListeners.size > 0
    if (active === this.snapshot.active) return
    this.workVersion += 1
    this.update({ active, loading: active && !this.snapshot.report, refreshing: false })
    if (!active) {
      this.exposure.conceal("burn_checks", this.exposureGeneration ?? undefined)
      this.exposureGeneration = null
      this.observedOutcomes.clear()
      this.resetChanges()
      this.refreshTask = null
      this.targetTasks.clear()
      const consumerId = this.consumerId
      this.consumerId = null
      if (consumerId) void this.adapter.cancelReport(consumerId).catch(() => undefined)
      return
    }
    this.exposureGeneration = this.exposure.expose({
      surface: "burn_checks",
      origin: "user",
      state: this.reportState(),
    })
    this.reloadSnoozes()
    this.observeOutcomes()
    this.consumerId = `main-burn-checks-${++nextConsumer}`
    this.refresh()
    for (const detector of this.visibleTargets) {
      this.loadTargets(detector, true)
    }
  }

  private clearChangeTimer(): void {
    if (this.changeTimer !== null) clearTimeout(this.changeTimer)
    this.changeTimer = null
  }

  private resetChanges(): void {
    this.clearChangeTimer()
    this.pendingChange = null
    this.retryDelayMs = 0
    this.nextChangeAt = 0
    this.refreshDirty = false
  }

  /** Wait after a slow read, so continuous progress cannot keep the report busy. */
  private scheduleChange(): void {
    if (!this.pendingChange || this.refreshTask || this.changeTimer !== null) return
    const delay = Math.max(
      this.pendingChange === "summaryOnly" ? progressDelayMs : 0,
      this.nextChangeAt - performance.now(),
    )
    if (delay > 0) this.changeTimer = setTimeout(this.refresh, delay)
    else this.refresh()
  }

  /** Explicit reads take priority and include all changes received before they start. */
  refresh = (): void => {
    this.clearChangeTimer()
    this.refreshDirty = true
    if (!this.snapshot.active || this.refreshTask) return
    const task = this.runRefresh().finally(() => {
      if (this.refreshTask !== task) return
      this.refreshTask = null
      if (this.refreshDirty && this.snapshot.active) this.refresh()
      else this.scheduleChange()
    })
    this.refreshTask = task
  }

  private async runRefresh(): Promise<void> {
    while (this.refreshDirty && this.snapshot.active) {
      this.refreshDirty = false
      const work = this.workVersion
      const version = ++this.refreshVersion
      const consumerId = this.consumerId
      if (!consumerId) return
      const background = this.pendingChange !== null
      if (this.pendingChange === "full") this.reloadSnoozes()
      this.pendingChange = null
      this.update({
        loading: !this.snapshot.report,
        refreshing: !!this.snapshot.report,
      })
      this.aggregateVersion = 0
      try {
        const report = await this.adapter.getReport(consumerId)
        if (work !== this.workVersion || consumerId !== this.consumerId) return
        if (!report) throw new Error("Checks are unavailable")
        this.retryDelayMs = 0
        this.nextChangeAt =
          background || this.pendingChange ? performance.now() + changeDelayMs : 0
        this.reportVersion = version
        this.update({ report, loading: false, refreshing: false, error: false })
        this.exposure.observe(
          this.reportState() ?? "empty",
          this.exposureGeneration ?? undefined,
        )
        void this.loadAggregate(work, version)
        this.observeOutcomes()
        for (const detector of this.visibleTargets) {
          this.loadTargets(detector, true)
        }
      } catch {
        if (work !== this.workVersion || consumerId !== this.consumerId) return
        this.retryDelayMs = Math.min(maxRetryDelayMs, this.retryDelayMs * 2 || progressDelayMs)
        this.nextChangeAt = performance.now() + this.retryDelayMs
        this.update({ loading: false, refreshing: false, error: true })
        this.exposure.observe("error", this.exposureGeneration ?? undefined)
      }
    }
  }

  private async loadAggregate(work: number, version: number): Promise<void> {
    try {
      const aggregate = await this.adapter.getAggregateWins()
      if (
        aggregate &&
        work === this.workVersion &&
        version === this.refreshVersion &&
        this.snapshot.active
      ) {
        this.aggregateVersion = version
        this.update({ aggregate })
        this.observeOutcomes()
      }
    } catch {
      // Aggregate savings are optional and must not hide the checks report.
    }
  }

  loadTargets = (detector: BurnCheckDetectorId, force = false): void => {
    if (!this.snapshot.active) return
    const current = this.snapshot.targets[detector]
    if (!force && (current?.data || current?.loading)) return
    const version = (this.targetVersions.get(detector) ?? 0) + 1
    this.targetVersions.set(detector, version)
    this.update({
      targets: {
        ...this.snapshot.targets,
        [detector]: { data: current?.data ?? null, loading: true, error: false },
      },
    })
    if (this.targetTasks.has(detector)) return
    const task = this.runTargetLoad(detector).finally(() => {
      if (this.targetTasks.get(detector) !== task) return
      this.targetTasks.delete(detector)
      const latest = this.snapshot.targets[detector]
      if (latest?.loading && this.snapshot.active && this.visibleTargets.has(detector))
        this.loadTargets(detector, true)
    })
    this.targetTasks.set(detector, task)
  }

  setTargetsVisible = (
    detector: BurnCheckDetectorId,
    visible: boolean,
    observeOutcomes = true,
  ): void => {
    if (visible) {
      this.visibleTargets.add(detector)
      if (observeOutcomes) this.observedTargets.add(detector)
      // Always relist a check that comes back into view. Target ids are
      // short-lived on the Rust side, so ids kept from an earlier visit can
      // fail the first action.
      this.loadTargets(detector, true)
      this.observeOutcomes()
    } else {
      this.visibleTargets.delete(detector)
      this.observedTargets.delete(detector)
      this.targetVersions.set(detector, (this.targetVersions.get(detector) ?? 0) + 1)
      const current = this.snapshot.targets[detector]
      if (current?.loading) {
        this.update({
          targets: {
            ...this.snapshot.targets,
            [detector]: { ...current, loading: false },
          },
        })
      }
    }
  }

  private async runTargetLoad(detector: BurnCheckDetectorId): Promise<void> {
    const work = this.workVersion
    const version = this.targetVersions.get(detector) ?? 0
    try {
      const data = await this.adapter.getTargets(detector)
      if (
        work !== this.workVersion ||
        version !== this.targetVersions.get(detector) ||
        !this.snapshot.active
      )
        return
      if (!data) throw new Error("Targets are unavailable")
      this.update({
        targets: {
          ...this.snapshot.targets,
          [detector]: { data, loading: false, error: false },
        },
      })
      this.observeOutcomes()
    } catch {
      if (
        work === this.workVersion &&
        version === this.targetVersions.get(detector) &&
        this.snapshot.active
      ) {
        const current = this.snapshot.targets[detector]
        this.update({
          targets: {
            ...this.snapshot.targets,
            [detector]: { data: current?.data ?? null, loading: false, error: true },
          },
        })
      }
    }
  }

  private async loadSnoozes(revision: number, work: number): Promise<void> {
    let loaded = false
    try {
      const snoozedDetectors = await this.adapter.getSnoozedDetectors?.()
      if (
        !this.snapshot.active ||
        revision !== this.snoozeRevision ||
        work !== this.workVersion
      )
        return
      this.snoozedDetectors = new Set(snoozedDetectors ?? [])
      loaded = true
    } catch {
      // Do not report outcomes when the active snooze state is unknown.
    } finally {
      if (
        this.snapshot.active &&
        revision === this.snoozeRevision &&
        work === this.workVersion
      ) {
        this.snoozesLoaded = loaded
        if (loaded) this.observeOutcomes()
      }
    }
  }

  private reloadSnoozes(): void {
    const revision = ++this.snoozeRevision
    if (!this.adapter.getSnoozedDetectors) {
      this.snoozesLoaded = true
      return
    }
    this.snoozesLoaded = false
    void this.loadSnoozes(revision, this.workVersion)
  }

  dispose = (): void => {
    this.resetChanges()
    this.generation += 1
    this.workVersion += 1
    this.initialized = false
    this.visible = false
    this.refreshTask = null
    this.targetTasks.clear()
    this.visibleTargets.clear()
    this.observedTargets.clear()
    this.observedOutcomes.clear()
    this.snoozedDetectors = new Set()
    this.snoozesLoaded = false
    this.snoozeRevision += 1
    this.exposure.conceal("burn_checks", this.exposureGeneration ?? undefined)
    this.exposureGeneration = null
    for (const stop of this.stops.splice(0)) stop()
    const consumerId = this.consumerId
    this.consumerId = null
    if (consumerId) void this.adapter.cancelReport(consumerId).catch(() => undefined)
    this.update({
      active: false,
      loading: false,
      refreshing: false,
    })
  }

  private reportState(): "ready" | "empty" | null {
    const report = this.snapshot.report
    if (!report) return null
    return checkRows(report).some((category) => category.finding > 0 || category.clean > 0)
      ? "ready"
      : "empty"
  }

  private observeOutcomes(): void {
    if (!this.snapshot.active || !this.snoozesLoaded) return
    const passedDetectors = new Set(
      (this.snapshot.report?.categories ?? [])
        .filter(
          (category) =>
            category.lifecycle === "passing" && !this.snoozedDetectors.has(category.id),
        )
        .map((category) => category.id),
    )
    if (this.aggregateVersion === this.reportVersion) {
      const verifiedCycles = new Set<string>()
      for (const win of this.snapshot.aggregate?.wins ?? []) {
        if (!passedDetectors.has(win.detector)) continue
        const cycle = JSON.stringify([win.detector, win.findingId, win.remediationCycleId])
        if (verifiedCycles.has(cycle)) continue
        verifiedCycles.add(cycle)
        this.observeOutcome("verified", win.origin)
      }
    }
    for (const detector of this.observedTargets) {
      if (this.snoozedDetectors.has(detector)) continue
      for (const target of this.snapshot.targets[detector]?.data?.targets ?? []) {
        const watch = target.watch
        if (!watch) continue
        const status = watch.verification.status
        if (status === "recurred") this.observeOutcome("recurred", watch.origin)
      }
    }
  }

  private observeOutcome(outcome: "verified" | "recurred", origin: "passive" | "action"): void {
    const key = `${outcome}:${origin}`
    if (this.observedOutcomes.has(key)) return
    this.observedOutcomes.add(key)
    noteInteraction({ kind: "burnCheckOutcomeObserved", outcome, origin })
  }
}

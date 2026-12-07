import { noteInteraction, type PromotionReadiness } from "../ipc"
import type { PromotionCampaign, PromotionDefinition } from "../../promotions/types"

export type PromotionInteractionAction =
  | "announcement_viewed"
  | "setup_viewed"
  | "primary_activated"
  | "learn_more_activated"
  | "command_copied"
  | "dismissed"

export interface PromotionAnalyticsContext {
  campaign: PromotionCampaign | null
  origin: "user" | "automatic"
  readonly reported: Set<PromotionInteractionAction>
}

export const PROMOTION_LAUNCHER_OPENED_KEY = "antiburn.promotions.launcher-opened.v1"

/** Load initial readiness, then deliver updates on focus or onboarding changes. */
export interface PromotionEnvironment {
  isManualReady(): boolean
  /** Return undefined when a newer request supersedes this read. */
  loadReady(): Promise<PromotionReadiness | undefined>
  onReady(listener: (ready: PromotionReadiness) => void): Promise<() => void>
  loadVisible(): Promise<boolean>
  onVisible(listener: (visible: boolean) => void): Promise<() => void>
  isForeground(): boolean
  restoreLegacySeen(): readonly string[]
  writeSeen(key: string): void
  retire(id: string): Promise<boolean>
  readLauncherOpened(): string | null
  writeLauncherOpened(value: string): void
}

export interface PromotionSnapshot {
  /** Campaigns available in this build, before applying each surface's rules. */
  availableCatalog: readonly PromotionDefinition[]
  selected: PromotionDefinition | null
  screen: "announcement" | "setup" | "catalog"
  visible: boolean
  manual: boolean
  focusPanel: boolean
  launcherOpened: readonly string[]
  launcherReady: boolean
  /** Null until the profile's retirement history has loaded. */
  retiredPromotions: ReadonlySet<string> | null
}

/** Own the panel lifecycle outside React. */
export class PromotionSession {
  private snapshot: PromotionSnapshot = {
    availableCatalog: [],
    selected: null,
    screen: "announcement",
    visible: false,
    manual: false,
    focusPanel: false,
    launcherOpened: [],
    launcherReady: false,
    retiredPromotions: null,
  }
  private listeners = new Set<() => void>()
  private stops: (() => void)[] = []
  private generation = 0
  private ready = false
  private cloudEnabled: boolean | null = null
  private claudeModInstalled = false
  private visible = false
  private automaticSelected = false
  private revealPending = false
  private seen = new Set<string>()
  private retiring = new Set<string>()
  private openingContext: PromotionAnalyticsContext = {
    campaign: null,
    origin: "automatic",
    reported: new Set(),
  }

  private readonly catalog: readonly PromotionDefinition[]
  private readonly environment: PromotionEnvironment

  constructor(catalog: readonly PromotionDefinition[], environment: PromotionEnvironment) {
    this.catalog = catalog
    this.environment = environment
    this.snapshot.availableCatalog = catalog.filter((promo) => !promo.local_only)
  }

  getSnapshot = (): PromotionSnapshot => this.snapshot

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    if (this.listeners.size === 1) void this.start()
    return () => {
      this.listeners.delete(listener)
      if (this.listeners.size === 0) {
        this.generation += 1
        for (const stop of this.stops.splice(0)) stop()
      }
    }
  }

  private publish(patch: Partial<PromotionSnapshot>): void {
    this.snapshot = { ...this.snapshot, ...patch }
    for (const listener of this.listeners) listener()
  }

  private async start(): Promise<void> {
    const generation = ++this.generation
    this.ready = false
    try {
      const stored: unknown = JSON.parse(this.environment.readLauncherOpened() ?? "[]")
      if (Array.isArray(stored)) {
        this.publish({
          launcherOpened: this.catalog
            .map((promo) => this.key(promo))
            .filter(
              (key) => stored.includes(key) || this.snapshot.launcherOpened.includes(key),
            ),
        })
      }
    } catch {
      // Keep the in-memory history when storage is unavailable.
    }
    for (const key of this.environment.restoreLegacySeen()) {
      this.seen.add(key)
    }
    let readyRevision = 0
    let visibleRevision = 0
    const keep = async (pending: Promise<() => void>) => {
      const stop = await pending.catch(() => null)
      if (!stop) return
      if (generation !== this.generation) stop()
      else this.stops.push(stop)
    }
    await Promise.all([
      keep(
        this.environment.onReady((ready) => {
          if (generation !== this.generation) return
          readyRevision += 1
          this.applyReadiness(ready)
          this.sync()
        }),
      ),
      keep(
        this.environment.onVisible(async (visible) => {
          if (generation !== this.generation) return
          const visibleVersion = ++visibleRevision
          const readyVersion = readyRevision
          this.visible = visible
          // Keep an existing panel in sync while the reveal refreshes eligibility.
          this.sync(false)
          if (!visible || this.automaticSelected || this.snapshot.selected) return
          const ready = await this.environment.loadReady().catch(() => undefined)
          if (
            !ready ||
            generation !== this.generation ||
            visibleVersion !== visibleRevision ||
            readyVersion !== readyRevision
          )
            return
          readyRevision += 1
          this.applyReadiness(ready)
          this.sync()
        }),
      ),
    ])
    if (generation !== this.generation) return
    const readyVersion = readyRevision
    const visibleVersion = visibleRevision
    const [ready, visible] = await Promise.all([
      this.environment.loadReady().catch(() => undefined),
      this.environment.loadVisible().catch(() => false),
    ])
    if (generation !== this.generation) return
    if (ready && readyVersion === readyRevision) this.applyReadiness(ready)
    const initialVisibility = visibleVersion === visibleRevision
    if (initialVisibility) this.visible = visible
    this.sync(initialVisibility)
  }

  private applyReadiness(readiness: PromotionReadiness): void {
    this.ready = readiness.automatic
    this.claudeModInstalled = readiness.claudeModInstalled
    // The desktop build capability stays fixed for this window.
    const localBuildConfirmed = this.cloudEnabled === null && readiness.cloudEnabled === false
    if (this.cloudEnabled === null && typeof readiness.cloudEnabled === "boolean") {
      this.cloudEnabled = readiness.cloudEnabled
    }
    for (const key of readiness.seenPromotions) this.seen.add(key)
    const previous = this.snapshot.retiredPromotions
    const retiredPromotions =
      readiness.retiredPromotions === null
        ? previous
        : new Set([...(previous ?? []), ...readiness.retiredPromotions])
    if (
      localBuildConfirmed ||
      readiness.manual !== this.snapshot.launcherReady ||
      previous?.size !== retiredPromotions?.size
    ) {
      this.publish({
        ...(localBuildConfirmed ? { availableCatalog: this.catalog } : {}),
        launcherReady: readiness.manual,
        retiredPromotions,
      })
    }
  }

  private sync(allowAutomatic = true): void {
    const visible =
      this.visible && (this.snapshot.manual ? this.environment.isManualReady() : this.ready)
    if (
      allowAutomatic &&
      !this.automaticSelected &&
      this.ready &&
      visible &&
      this.environment.isForeground() &&
      !this.snapshot.selected
    ) {
      const selected = this.snapshot.availableCatalog.find(
        (promo) =>
          !promo.development_only &&
          this.canOffer(promo.id) &&
          !this.seen.has(this.key(promo)) &&
          !(promo.id === "claude-mod" && this.claudeModInstalled),
      )
      if (selected) {
        this.automaticSelected = true
        this.beginOpening(selected, false)
        this.publish({ selected, screen: "announcement", manual: false, visible })
        return
      }
    }
    if (visible !== this.snapshot.visible) this.publish({ visible })
  }

  private canOffer(id: string): boolean {
    return this.snapshot.retiredPromotions?.has(id) === false && !this.retiring.has(id)
  }

  /** Save before removing the card. The callback can move focus before the card unmounts. */
  dismissFromLauncher = async (id: string, beforeRemoval: () => void): Promise<void> => {
    const promo = this.snapshot.availableCatalog.find(
      (entry) => entry.id === id && entry.sidebar && !entry.development_only,
    )
    if (!promo || !this.canOffer(id) || !this.visible || !this.snapshot.launcherReady) return
    this.retiring.add(id)
    try {
      const added = await this.environment.retire(id)
      const retiredPromotions = new Set(this.snapshot.retiredPromotions)
      retiredPromotions.add(id)
      beforeRemoval()
      if (this.snapshot.selected?.id === id) {
        this.publish({
          retiredPromotions,
          selected: null,
          screen: "announcement",
          manual: false,
          focusPanel: false,
        })
      } else {
        this.publish({ retiredPromotions })
      }
      if (added && promo.analytics) {
        noteInteraction({
          kind: "promotionInteraction",
          campaign: promo.analytics.campaign,
          origin: "user",
          action: "launcher_dismissed",
        })
      }
    } finally {
      this.retiring.delete(id)
    }
  }

  private key(promo: PromotionDefinition): string {
    return `${promo.id}@${promo.revision}`
  }

  presented = (): void => {
    const promo = this.snapshot.selected
    if (!promo || !this.snapshot.visible) return
    if (this.snapshot.screen !== "catalog") {
      this.record(this.snapshot.screen === "setup" ? "setup_viewed" : "announcement_viewed")
    }
    const key = this.key(promo)
    if (this.seen.has(key)) return
    this.seen.add(key)
    this.environment.writeSeen(key)
  }

  private beginOpening(promo: PromotionDefinition, manual: boolean): void {
    this.revealPending = true
    this.openingContext = {
      campaign: promo.development_only ? null : (promo.analytics?.campaign ?? null),
      origin: manual ? "user" : "automatic",
      reported: new Set(),
    }
  }

  takeReveal = (): boolean => {
    const pending = this.revealPending
    this.revealPending = false
    return pending
  }

  analyticsContext = (): PromotionAnalyticsContext => this.openingContext

  record = (
    action: PromotionInteractionAction,
    context: PromotionAnalyticsContext = this.analyticsContext(),
  ): void => {
    if (context.campaign && !context.reported.has(action)) {
      context.reported.add(action)
      noteInteraction({
        kind: "promotionInteraction",
        campaign: context.campaign,
        action,
        origin: context.origin,
      })
    }
  }

  open = (): void => {
    const { availableCatalog } = this.snapshot
    if (!availableCatalog.length) return
    this.automaticSelected = true
    const selected = availableCatalog[0]!
    this.beginOpening(selected, true)
    this.publish({
      selected,
      screen: availableCatalog.length > 1 ? "catalog" : "announcement",
      manual: true,
      focusPanel: true,
    })
  }

  openFromLauncher = (id: string, animate = true): boolean => {
    const selected = this.snapshot.availableCatalog.find(
      (promo) => promo.id === id && !promo.development_only,
    )
    if (
      !selected ||
      !this.canOffer(id) ||
      !this.visible ||
      !this.snapshot.launcherReady ||
      !this.environment.isManualReady()
    )
      return false
    const key = this.key(selected)
    const launcherOpened = this.snapshot.launcherOpened.includes(key)
      ? this.snapshot.launcherOpened
      : [...this.snapshot.launcherOpened, key]
    this.automaticSelected = true
    this.beginOpening(selected, true)
    this.revealPending = animate
    this.publish({
      selected,
      screen: "announcement",
      manual: true,
      focusPanel: true,
      visible: true,
      launcherOpened,
    })
    try {
      this.environment.writeLauncherOpened(JSON.stringify(launcherOpened))
    } catch {
      // Keep the badge state for this session when storage is unavailable.
    }
    return true
  }

  select = (id: string): void => {
    const selected = this.snapshot.availableCatalog.find((promo) => promo.id === id)
    if (selected) {
      this.beginOpening(selected, true)
      this.publish({ selected, screen: "announcement", manual: true, focusPanel: true })
    }
  }

  navigate = (screen: "announcement" | "setup"): void => {
    if (screen === "setup" && !this.snapshot.selected?.screens.setup) return
    this.publish({ screen, focusPanel: true })
  }

  close = (): void => {
    if (this.snapshot.selected && this.snapshot.screen !== "catalog") this.record("dismissed")
    this.automaticSelected = true
    this.publish({ selected: null, screen: "announcement", manual: false, focusPanel: false })
  }
}

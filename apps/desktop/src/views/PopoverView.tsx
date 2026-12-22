import { newSessionVisitId, noteSessionMetric, sessionContext } from "../lib/sessionAnalytics"
import { useCallback, useRef, useState, useSyncExternalStore } from "react"

import { AlertTriangle, ArrowUpRight } from "lucide-react"
import type { VirtualItem } from "@tanstack/react-virtual"

import { SessionList, type SessionListEntry } from "../components/session/SessionList"
import { UsageLimitsBar } from "../components/providerUsage"
import {
  EMPTY_USAGE_WINDOWS,
  UsageSpendSummary,
} from "../components/providerUsage/UsageSpendSummary"
import { Banner } from "../components/ui/Banner"
import { Skeleton } from "../components/ui/Skeleton"
import { renderAgentIcon } from "../lib/agentIcon"
import { attentionBanners } from "../lib/attention"
import { AnchoredTriggerController } from "../lib/anchoredTrigger"
import {
  DEFAULT_SETTINGS,
  noteInteraction,
  openMainWindowSection,
  openMainWindowSession,
  openSettingsWindow,
} from "../lib/ipc"
import {
  getPopoverPeekAnchorState,
  hidePopoverPeek,
  onPopoverPeekLifecycle,
  POPOVER_PEEK_LABEL,
  showPopoverPeek,
  type PopoverPeekData,
  type PopoverPeekTarget,
} from "../lib/popoverPeekIpc"
import { snoozedDetectorIds, useSnoozedBurnChecks } from "../lib/snoozedBurnChecks"
import {
  sessionHygieneFor,
  sessionHygieneIdentities,
  useSessionHygieneResource,
} from "../lib/useSessionHygiene"
import { PopoverSession } from "./popover/PopoverSession"
import { foldActivityHeader } from "./popover/usageChartFold"

const CURRENT_SESSION_ACTIVITY_MS = 3 * 60 * 60 * 1000
const CURRENT_SESSION_GROUP_DAYS = 2

function isCurrentOrRecentlyActive(entry: SessionListEntry, now: number): boolean {
  if (entry.isActive) return true
  const timestamp = Date.parse(entry.timestamp)
  return (
    Number.isFinite(timestamp) &&
    timestamp <= now &&
    now - timestamp <= CURRENT_SESSION_ACTIVITY_MS
  )
}

function samePopoverPeekTarget(left: PopoverPeekTarget, right: PopoverPeekTarget): boolean {
  if (left.kind !== right.kind) return false
  if (left.kind === "checks" && right.kind === "checks") return true
  if (left.kind === "checks" || right.kind === "checks") return false
  return left.provider === right.provider && left.utcOffsetMinutes === right.utcOffsetMinutes
}

function createPopoverPeekTriggers(): AnchoredTriggerController<
  PopoverPeekTarget,
  PopoverPeekData
> {
  return new AnchoredTriggerController(
    POPOVER_PEEK_LABEL,
    samePopoverPeekTarget,
    {
      request: (target, anchor, presentation) =>
        showPopoverPeek(target, anchor, presentation ?? null),
      conceal: hidePopoverPeek,
      listen: onPopoverPeekLifecycle,
      state: getPopoverPeekAnchorState,
    },
    { hoverDelayMs: 150 },
  )
}

function selectedProviderPresentation(
  presentation: PopoverPeekData | undefined,
  provider: string,
): PopoverPeekData | undefined {
  if (!presentation || presentation.kind !== "provider") return undefined
  return {
    ...presentation,
    summary: {
      ...presentation.summary,
      providers: presentation.summary.providers.filter((entry) => entry.provider === provider),
    },
    live: {
      ...presentation.live,
      providers: presentation.live.providers.filter((entry) => entry.provider === provider),
      errors: presentation.live.errors.filter((entry) => entry.provider === provider),
      meters: presentation.live.meters.filter((entry) => entry.provider === provider),
    },
  }
}

/**
 * The tray popover.
 *
 * The window shows current activity. Session cards and the footer open the
 * retained main window. Usage uses the anchored companion window.
 * `PopoverSession` owns Escape handling and temporary attention-banner dismissal.
 */

/** Placeholder rows while the first list load is in flight. */
function ActivitySkeleton() {
  return (
    <div aria-hidden data-testid="activity-skeleton" className="space-y-1 px-3 pt-10">
      {[0, 1, 2, 3].map((row) => (
        <div key={row} className="flex flex-col gap-1.5 px-2 py-2">
          <Skeleton className="h-[var(--control-height-regular)] w-full" />
          <Skeleton className="h-3.5 w-44" />
          <Skeleton className="h-3 w-28" />
        </div>
      ))}
    </div>
  )
}

export function PopoverView() {
  const [session] = useState(() => new PopoverSession())
  const [peekTriggers] = useState(createPopoverPeekTriggers)
  const state = useSyncExternalStore(
    session.subscribe,
    session.getSnapshot,
    session.getSnapshot,
  )
  const peekTrigger = useSyncExternalStore(
    peekTriggers.subscribe,
    peekTriggers.getSnapshot,
    peekTriggers.getSnapshot,
  )
  const peekPresentation: PopoverPeekData | undefined = state.usage
    ? { kind: "provider", summary: state.usage, live: state.liveUsage }
    : undefined
  const snoozes = useSnoozedBurnChecks()
  const snoozedDetectors = snoozedDetectorIds(snoozes.records)
  const currentEntries =
    state.entries?.filter((entry) => isCurrentOrRecentlyActive(entry, state.now)) ?? []
  const { snapshot: hygieneBySession, setVisibleSessions } = useSessionHygieneResource(
    state.visible ? sessionHygieneIdentities(state.entries ?? []) : [],
    state.visible,
    "viewport",
  )

  // Focus the activity heading when the popover renderer mounts.
  const focusHeading = useCallback((node: HTMLDivElement | null) => {
    node?.querySelector<HTMLElement>("[data-view-heading]")?.focus()
  }, [])

  // Keep the virtualizer offset stable across ordinary activity-list renders.
  const listScrollTop = useRef(0)
  const [listMeasurements, setListMeasurements] = useState<VirtualItem[]>([])
  const initialListScrollOffset = useCallback(() => listScrollTop.current, [])
  // The Activity header's fold wrapper, driven from the list's scroll events.
  const activityHeaderWrap = useRef<HTMLDivElement | null>(null)
  const restoreListScroll = useCallback(
    (node: HTMLDivElement | null) => {
      if (!node) return
      const record = () => {
        const moved = node.scrollTop !== listScrollTop.current
        listScrollTop.current = node.scrollTop
        foldActivityHeader(activityHeaderWrap.current, node)
        if (moved) void peekTriggers.leave()
      }
      // The restored offset must fold the header too, or the surface comes
      // back with the header at full height over a scrolled list.
      record()
      node.addEventListener("scroll", record, { passive: true })
      return () => node.removeEventListener("scroll", record)
    },
    [peekTriggers],
  )

  /* ---------------------------------------------------------------------
   * Attention banners
   * ------------------------------------------------------------------ */

  const banners = attentionBanners({
    repositories: state.repositories,
    storage: state.storage,
    providerUsage: { settings: state.settings, liveUsage: state.liveUsage },
  }).filter((banner) => !state.dismissed.includes(banner.id))

  /* ---------------------------------------------------------------------
   * Surfaces
   * ------------------------------------------------------------------ */

  function body() {
    const limitsExpanded =
      state.settings?.overviewLimitsExpanded ?? DEFAULT_SETTINGS.overviewLimitsExpanded

    return (
      <div className="flex h-full flex-col">
        {banners.length > 0 && (
          <div className="shrink-0 space-y-1 px-2 pt-2 pb-1.5">
            {banners.map(({ id, message, action, dismissLabel }) => (
              <Banner
                key={id}
                icon={AlertTriangle}
                message={message}
                {...(action && {
                  actionLabel: action.label,
                  onAction: () => {
                    switch (action.kind) {
                      case "rescan":
                        void session.rescan()
                        break
                      case "refreshUsage":
                        void session.refreshUsage()
                        break
                      case "openSettingsPane":
                        void openSettingsWindow(action.pane)
                        break
                    }
                  },
                })}
                onDismiss={() => session.dismissBanner(id)}
                dismissLabel={dismissLabel}
              />
            ))}
          </div>
        )}

        {/* The wrapper clips the Activity header while `foldActivityHeader` closes it in
            step with the list scroll. */}
        <div ref={activityHeaderWrap} className="shrink-0 overflow-hidden">
          <div>
            <div>
              <UsageLimitsBar
                live={state.liveUsage}
                liveProviders={state.visible ? state.liveProviders : []}
                liveModels={state.visible ? state.liveModels : {}}
                expanded={limitsExpanded}
                onToggleExpanded={() => {
                  void peekTriggers.leave()
                  session.setOverviewLimitsExpanded(!limitsExpanded)
                }}
                refreshing={state.visible && state.usageRefreshing}
                onHoverProvider={(provider, anchor) => {
                  if (provider && anchor) {
                    void peekTriggers.hover(
                      {
                        kind: "provider",
                        provider,
                        utcOffsetMinutes: -new Date().getTimezoneOffset(),
                      },
                      anchor,
                      selectedProviderPresentation(peekPresentation, provider),
                    )
                  } else {
                    void peekTriggers.leave()
                  }
                }}
                activeProvider={
                  peekTrigger.target?.kind === "provider" && peekTrigger.activation !== "idle"
                    ? {
                        provider: peekTrigger.target.provider,
                        activation: peekTrigger.activation,
                      }
                    : null
                }
              />
            </div>

            {state.usage && (
              <UsageSpendSummary
                totals={state.usage.totals ?? EMPTY_USAGE_WINDOWS}
                hasSubscriptionPlan={state.liveUsage.providers.some(
                  ({ plan }) => plan !== null,
                )}
              />
            )}
          </div>
        </div>

        <div className="min-h-0 flex-1">
          {state.entries == null || snoozes.status === "loading" ? (
            <ActivitySkeleton />
          ) : snoozes.status === "error" ? (
            <p role="status" className="px-4 py-3 type-callout text-label-secondary">
              Activity is unavailable.
            </p>
          ) : (
            <SessionList
              active={state.visible}
              entries={currentEntries}
              snoozedDetectors={snoozedDetectors}
              days={CURRENT_SESSION_GROUP_DAYS}
              emptyTitle="No current sessions"
              emptyDescription="Sessions active now or with activity in the last 3 hours appear here."
              onOpenSession={(entry) => {
                if (!entry.sessionId) return
                void peekTriggers.leave()
                const visit = newSessionVisitId()
                noteInteraction({
                  kind: "popoverSessionOpened",
                  context: sessionContext(entry, {
                    route: "popover",
                    isActive: entry.isActive,
                    hygiene: sessionHygieneFor(hygieneBySession, {
                      agent: entry.agent,
                      sessionId: entry.sessionId,
                      wslDistro: entry.wslDistro ?? null,
                      remoteHostId: entry.remoteHostId ?? null,
                    }),
                    snoozed: snoozedDetectors,
                    now: Date.now(),
                  }),
                  ...(visit ? { visit } : {}),
                })
                void openMainWindowSession(
                  {
                    agent: entry.agent,
                    sessionId: entry.sessionId,
                    wslDistro: entry.wslDistro ?? null,
                    ...(entry.remoteHostId ? { remoteHostId: entry.remoteHostId } : {}),
                  },
                  visit,
                )
              }}
              renderAgentIcon={renderAgentIcon}
              viewportRef={restoreListScroll}
              viewportClassName="pb-14"
              initialScrollOffset={initialListScrollOffset}
              initialMeasurementsCache={listMeasurements}
              onMeasurementsChange={setListMeasurements}
              badgeMetric={
                state.settings?.sessionBadgeMetric ?? DEFAULT_SETTINGS.sessionBadgeMetric
              }
              onBadgeMetricChange={(metric) => {
                noteSessionMetric(
                  "popover",
                  state.settings?.sessionBadgeMetric ?? DEFAULT_SETTINGS.sessionBadgeMetric,
                  metric,
                )
                session.setSessionBadgeMetric(metric)
              }}
              now={new Date(state.now)}
              liveUsage={state.liveUsage}
              sessionLimitAllocations={state.sessionLimitAllocations}
              hygieneBySession={hygieneBySession}
              setVisibleSessions={setVisibleSessions}
            />
          )}
        </div>
      </div>
    )
  }

  return (
    <div ref={focusHeading} className="relative h-full">
      <h1 data-view-heading tabIndex={-1} className="sr-only outline-none">
        Activity
      </h1>
      {body()}
      <div className="pointer-events-none absolute inset-x-0 bottom-2 z-20 flex justify-center">
        <button
          type="button"
          className="pointer-events-auto inline-flex h-10 items-center gap-1.5 rounded-control border border-separator bg-surface px-3 type-callout font-medium text-label transition-colors duration-fast hover:bg-surface-overlay"
          onClick={() => {
            void peekTriggers.leave()
            void openMainWindowSection("activity")
          }}
        >
          Open all sessions in main window
          <ArrowUpRight size={14} aria-hidden="true" />
        </button>
      </div>
    </div>
  )
}

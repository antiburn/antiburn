import {
  noteSessionFilter,
  noteSessionMetric,
  sessionContext,
} from "../../lib/sessionAnalytics"
import { lazy, Suspense, useMemo, useRef, useState, useSyncExternalStore } from "react"
import { SessionDetailBoundary } from "./SessionDetailBoundary"
import { CalendarDays } from "lucide-react"

import { SessionList, type SessionListEntry } from "../../components/session/SessionList"
import { PushButton } from "../../components/ui/PushButton"
import type { SessionQuotaOpenTarget } from "../../components/session/SessionQuotaSection"
import { renderAgentIcon } from "../../lib/agentIcon"
import {
  filterSessionEntries,
  serializeSessionFilters,
  sessionFilterCounts,
} from "../../lib/sessionFilters"
import type { LocalSessionIdentity } from "../../lib/types/session"
import { agentDisplayName } from "../../lib/presentation/agents"
import type { SessionHygienePayload } from "../../lib/insightsIpc"
import { costOutlierThreshold } from "../../lib/presentation/sessionAnalysis"
import { sessionKey, type SessionSubject } from "../../lib/sessionSubject"
import {
  getSnoozedBurnChecksSnapshot,
  snoozedDetectorIds,
  useSnoozedBurnChecks,
} from "../../lib/snoozedBurnChecks"
import {
  isSessionHygieneReadFailure,
  sessionHygieneFor,
  sessionHygieneIdentities,
  useSessionHygieneResource,
  type SessionHygieneResource,
} from "../../lib/useSessionHygiene"
import { localSessionKey } from "../../lib/presentation/localIdentity"
import { SessionEmptyDetail } from "./SessionEmptyDetail"
import { SessionFiltersHeader } from "./SessionFiltersHeader"
import { CollectionDetailPane, type CollectionItem } from "./CollectionDetailPane"
import {
  type MainActivitySession,
  type MainActivitySnapshot,
  cloudStatusKey,
  orderedActivityEntries,
  subjectForEntry,
} from "./MainActivitySession"

const SessionPane = lazy(() =>
  import("../popover/SessionPane").then((module) => ({ default: module.SessionPane })),
)
const appendErrorMessage = "Could not load more sessions. Press Right Arrow to retry."
const pendingCloudMessage = "Checking session sync status."
const linkedSessionSearchLimit = 3

function pauseSessionUpdates() {
  return () => undefined
}

interface SessionItem extends CollectionItem {
  subject: SessionSubject
}
interface AdjacentScope {
  subject: SessionSubject
  key: string
}
function itemForSubject(subject: SessionSubject): SessionItem {
  return {
    id: sessionKey(subject),
    label: subject.title || `Session ${subject.sessionId.slice(0, 7)}`,
    subject,
  }
}

function activityEntriesWithSpend(
  state: Pick<MainActivitySnapshot, "entries" | "settings" | "now" | "cloudSyncStatuses">,
) {
  const calendarEntries = orderedActivityEntries(state)
  const highCostThresholdUsd = costOutlierThreshold(
    calendarEntries.flatMap((entry) => (entry.cost ? [entry.cost.totalUsd] : [])),
  )
  const entries = calendarEntries.map((entry) => {
    const sync = state.cloudSyncStatuses.get(cloudStatusKey(entry))
    const enriched = sync ? { ...entry, cloudSync: sync } : entry
    if (!entry.cost) return enriched
    const isHighCost =
      highCostThresholdUsd != null && entry.cost.totalUsd > highCostThresholdUsd
    return entry.cost.isHighCost === isHighCost
      ? enriched
      : { ...enriched, cost: { ...entry.cost, isHighCost } }
  })
  return { entries, highCostThresholdUsd }
}

function hygieneKey(identity: LocalSessionIdentity | SessionListEntry): string {
  return localSessionKey(
    identity.agent,
    identity.sessionId ?? "",
    identity.wslDistro,
    identity.remoteHostId,
  )
}

function hasUnresolvedCheckEvidence(state: SessionHygienePayload["evidenceState"] | undefined) {
  return state === "pending" || state === "processing" || state === "stale"
}

function adjacentScopeKey(state: MainActivitySnapshot) {
  return JSON.stringify([
    serializeSessionFilters(effectiveSessionFilters(state)),
    state.settings.activityWindowDays,
    state.settings.disabledAgents,
  ])
}

function effectiveSessionFilters(state: MainActivitySnapshot) {
  if (state.cloudSyncAvailable || !state.filters.cloudSync) return state.filters
  const { agents, result, spend } = state.filters
  return { agents, result, spend }
}

export function MainActivityView({
  active,
  session,
  sessionHygiene: sharedHygiene,
  onOpenQuota,
  onOpenMemory,
  onOpenRangeSettings,
}: {
  active: boolean
  session: MainActivitySession
  /** A host with an existing badge subscription can supply its cache. */
  sessionHygiene?: SessionHygieneResource
  /** Open one quota window on the Quota screen. Omitted where there is no
   *  Quota screen to open. */
  onOpenQuota?: (target: SessionQuotaOpenTarget) => void
  onOpenMemory?: (target: { slug: string; path: string }) => void
  /** Open Settings → Sessions on the "Show the last" row. Omitted where
   *  the host cannot open Settings. */
  onOpenRangeSettings?: () => void
}) {
  const filterButtonRef = useRef<HTMLButtonElement | null>(null)
  const advancing = useRef<AbortController | null>(null)
  const [adjacentStatus, setAdjacentStatus] = useState<
    (AdjacentScope & { message: string; untilFiltersReady?: true }) | null
  >(null)
  const [checkRetry, setCheckRetry] = useState<
    (AdjacentScope & { append?: Promise<void>; loadMore?: true; direction?: "previous" }) | null
  >(null)
  const state = useSyncExternalStore(
    active ? session.subscribe : pauseSessionUpdates,
    session.getSnapshot,
    session.getSnapshot,
  )
  const { entries, settings, now, cloudSyncStatuses } = state
  const readBadges = !sharedHygiene && active && state.active
  const identities = useMemo(
    () => (readBadges ? sessionHygieneIdentities(entries ?? []) : []),
    [entries, readBadges],
  )
  const localHygiene = useSessionHygieneResource(identities, readBadges, "viewport")
  const sessionHygiene = sharedHygiene ?? localHygiene
  const snoozes = useSnoozedBurnChecks()
  const snoozedDetectors = useMemo(() => snoozedDetectorIds(snoozes.records), [snoozes.records])
  const hygieneBySession = sessionHygiene.snapshot
  const { entries: eligibleEntries, highCostThresholdUsd } = useMemo(
    () => activityEntriesWithSpend({ entries, settings, now, cloudSyncStatuses }),
    [entries, settings, now, cloudSyncStatuses],
  )
  const filters = effectiveSessionFilters(state)
  const cloudCountsPending =
    state.cloudSyncAvailable &&
    !state.cloudSyncError &&
    (state.cloudSyncReading ||
      eligibleEntries.some((entry) => entry.sessionId && !entry.cloudSync))
  const awaitingCloudFilter = !!filters.cloudSync && cloudCountsPending
  const cloudFilterError = !!filters.cloudSync && state.cloudSyncError
  const filteredEntries = useMemo(() => {
    if (snoozes.status !== "ready") return []
    // Badge results do not change the order or membership of the unfiltered list.
    if (
      !filters.agents.length &&
      filters.result === "all" &&
      filters.spend === "all" &&
      !filters.cloudSync
    )
      return eligibleEntries
    return filterSessionEntries(eligibleEntries, hygieneBySession, filters, snoozedDetectors)
  }, [snoozes.status, eligibleEntries, hygieneBySession, filters, snoozedDetectors])
  const counts = useMemo(
    () => sessionFilterCounts(eligibleEntries, hygieneBySession, filters, snoozedDetectors),
    [eligibleEntries, hygieneBySession, filters, snoozedDetectors],
  )
  const agents = [...new Set([...state.availableAgents, ...Object.keys(counts.agents)])].sort(
    (left, right) => agentDisplayName(left).localeCompare(agentDisplayName(right)),
  )
  const filterReadFailures: string[] = []
  let awaitingResultRead = false
  let awaitingResultFilter = false
  if (filters.result !== "all") {
    const candidates = filterSessionEntries(eligibleEntries, hygieneBySession, {
      ...filters,
      result: "all",
    })
    for (const entry of candidates) {
      if (!entry.sessionId) continue
      const key = hygieneKey(entry)
      const payload = hygieneBySession.get(key)
      const readFailed = isSessionHygieneReadFailure(payload)
      if (readFailed) filterReadFailures.push(key)
      if (!payload) awaitingResultRead = true
      if (!payload || readFailed || hasUnresolvedCheckEvidence(payload.evidenceState))
        awaitingResultFilter = true
    }
  }
  const ordered = useMemo(
    () => filteredEntries.filter((entry) => entry.sessionId),
    [filteredEntries],
  )
  const items = useMemo(
    () => ordered.map((entry) => itemForSubject(subjectForEntry(entry))),
    [ordered],
  )
  const selected = state.subject ? itemForSubject(state.subject) : null
  const loadedIndex = selected
    ? eligibleEntries.findIndex((entry) => sessionKey(subjectForEntry(entry)) === selected.id)
    : -1
  const index = selected ? items.findIndex((item) => item.id === selected.id) : -1
  const previous = index > 0 ? ordered[index - 1] : undefined
  const next = index >= 0 ? ordered[index + 1] : undefined
  const requiresFilterEvidence = filters.result !== "all" || filters.cloudSync !== undefined
  const canLocateSelection =
    selected !== null &&
    !state.subject?.subagent &&
    state.hasMoreSessions &&
    loadedIndex < 0 &&
    !state.entries?.some((entry) => sessionKey(subjectForEntry(entry)) === selected.id)
  const scopeKey = adjacentScopeKey(state)
  const retryChecks = checkRetry?.subject === state.subject && checkRetry.key === scopeKey
  const retryPreviousChecks = retryChecks && checkRetry.direction === "previous"
  const detailStatus =
    adjacentStatus?.subject === state.subject &&
    adjacentStatus.key === scopeKey &&
    (!adjacentStatus.untilFiltersReady || snoozes.status !== "ready")
      ? adjacentStatus.message
      : retryChecks
        ? retryPreviousChecks
          ? "Press Left Arrow to resume checking previous sessions."
          : "Press Right Arrow to resume checking older sessions."
        : canLocateSelection
          ? "Press Left or Right Arrow to find this session in the list."
          : null
  const filterEmpty = eligibleEntries.length > 0 && filteredEntries.length === 0
  const days = state.settings.activityWindowDays

  function clearFilters() {
    noteSessionFilter("clear_filters")
    session.clearFilters()
    filterButtonRef.current?.focus()
  }

  function openTimeRangeSettings() {
    if (!onOpenRangeSettings) return
    noteSessionFilter("change_time_range")
    onOpenRangeSettings()
  }

  function cancelAdjacentNavigation() {
    advancing.current?.abort()
    advancing.current = null
    setAdjacentStatus(null)
  }

  async function navigateAdjacent(direction: "previous" | "next", loadMore = false) {
    const origin = session.getSnapshot()
    const subject = origin.subject
    if (advancing.current || !subject || subject.subagent || !origin.active) return
    const request = new AbortController()
    const scope = { subject, key: adjacentScopeKey(origin) }
    const backward = direction === "previous"
    const retryArrow = backward ? "Left Arrow" : "Right Arrow"
    const subjectId = sessionKey(subject)
    const mustLocate = !origin.entries?.some(
      (entry) => sessionKey(subjectForEntry(entry)) === subjectId,
    )
    const forwardRetry =
      !backward && !loadMore && checkRetry?.subject === subject && checkRetry.key === scope.key
        ? checkRetry
        : null
    const resumedAppend = forwardRetry?.append
    const current = () => {
      const snapshot = session.getSnapshot()
      return !request.signal.aborted &&
        snapshot.active &&
        snapshot.subject === subject &&
        adjacentScopeKey(snapshot) === scope.key
        ? snapshot
        : null
    }
    const adjacentEntries = (snapshot: MainActivitySnapshot) => {
      const { entries } = activityEntriesWithSpend(snapshot)
      const index = entries.findIndex(
        (entry) => sessionKey(subjectForEntry(entry)) === subjectId,
      )
      if (index < 0) return []
      const candidates = backward ? entries.slice(0, index).reverse() : entries.slice(index + 1)
      return candidates.filter((entry) => entry.sessionId)
    }
    const readSnoozes = () => {
      const snapshot = getSnoozedBurnChecksSnapshot()
      if (snapshot.status === "ready") return snoozedDetectorIds(snapshot.records)
      setAdjacentStatus({
        ...scope,
        message:
          snapshot.status === "loading"
            ? "Loading session filters…"
            : "Sessions are unavailable.",
        untilFiltersReady: true,
      })
      return null
    }

    if (!readSnoozes()) return
    advancing.current = request
    // Stop waiting for this selection as soon as it changes. A shared list
    // append can still complete for the new selection or the Sessions list.
    const stopWatching = session.subscribeInactive(() => {
      if (current()) return
      if (advancing.current === request) {
        advancing.current = null
        setAdjacentStatus(null)
      }
      request.abort()
    })
    request.signal.addEventListener("abort", stopWatching, { once: true })
    try {
      if (mustLocate) {
        setAdjacentStatus({ ...scope, message: "Loading more sessions…" })
        let latest = origin
        for (
          let reads = 0;
          latest.hasMoreSessions && reads < linkedSessionSearchLimit;
          reads++
        ) {
          await session.loadMoreSessions()
          const snapshot = current()
          if (!snapshot) return
          latest = snapshot
          if (latest.listError || latest.loadMoreSessionsError) {
            setAdjacentStatus({
              ...scope,
              message: "Could not load more sessions. Press Left or Right Arrow to retry.",
            })
            return
          }
          const { entries } = activityEntriesWithSpend(latest)
          const position = entries.findIndex(
            (entry) => sessionKey(subjectForEntry(entry)) === subjectId,
          )
          if (position < 0) continue
          if (backward) break
          // If the target is on the tail, continue through the next batch.
          if (position < entries.length - 1 || !latest.hasMoreSessions) break
        }
        if (
          !latest.entries?.some((entry) => sessionKey(subjectForEntry(entry)) === subjectId)
        ) {
          setAdjacentStatus({
            ...scope,
            message: latest.hasMoreSessions
              ? "Press Left or Right Arrow to keep looking for this session."
              : "No more sessions to load.",
          })
          return
        }
      }
      const retryFailedAppend =
        resumedAppend &&
        !origin.loadingMoreSessions &&
        (origin.loadMoreSessionsError || origin.listError)
      let append = retryFailedAppend ? undefined : resumedAppend
      // Use at most one history batch for this key press.
      let canAppend = loadMore || resumedAppend !== undefined || forwardRetry?.loadMore === true
      let checkedCloud = false
      const checked = new Map<
        string,
        { badge: SessionHygienePayload | undefined; count: number }
      >()
      const failedReads = new Set<string>()
      while (true) {
        const latest = current()
        if (!latest) return
        const latestFilters = effectiveSessionFilters(latest)
        const { cloudSync, ...otherFilters } = latestFilters
        const hygiene = sessionHygiene.getSnapshot()
        const currentSnoozes = readSnoozes()
        if (!currentSnoozes) return
        const potential = filterSessionEntries(
          adjacentEntries(latest),
          hygiene,
          { ...otherFilters, result: "all" },
          currentSnoozes,
        )
        const candidates = cloudSync
          ? potential.filter((entry) => entry.cloudSync?.copy === cloudSync)
          : potential
        const match =
          latestFilters.result === "all"
            ? candidates[0]
            : filterSessionEntries(candidates, hygiene, latestFilters, currentSnoozes).find(
                (entry) =>
                  !hasUnresolvedCheckEvidence(hygiene.get(hygieneKey(entry))?.evidenceState),
              )
        const resultMatches =
          latestFilters.result === "all"
            ? null
            : new Set(filterSessionEntries(potential, hygiene, otherFilters, currentSnoozes))
        if (
          cloudSync &&
          (match ? potential.slice(0, potential.indexOf(match)) : potential).some((entry) => {
            const status = entry.cloudSync
            if (status && !(status.copy === "unknown" && status.workspaceCheckPending))
              return false
            const badge = hygiene.get(hygieneKey(entry))
            return (
              !resultMatches ||
              resultMatches.has(entry) ||
              !badge ||
              badge.evidenceState === "failed" ||
              hasUnresolvedCheckEvidence(badge.evidenceState)
            )
          })
        ) {
          if (checkedCloud) {
            setAdjacentStatus({
              ...scope,
              message: `Could not verify session sync. Press ${retryArrow} to retry.`,
            })
            return
          }
          checkedCloud = true
          setAdjacentStatus({ ...scope, message: "Checking session sync status…" })
          if (!session.waitForCloudSync()) session.refreshCloudSync()
          await session.waitForCloudSync()
          continue
        }
        const beforeMatch = match ? candidates.slice(0, candidates.indexOf(match)) : candidates
        const missing =
          latestFilters.result === "all"
            ? []
            : sessionHygieneIdentities(beforeMatch).filter((identity) => {
                const key = hygieneKey(identity)
                const badge = hygiene.get(key)
                return (
                  !badge ||
                  hasUnresolvedCheckEvidence(badge.evidenceState) ||
                  (badge.evidenceState === "failed" && checked.get(key)?.badge !== badge)
                )
              })
        if (!missing.length) {
          if (!match && canAppend) {
            canAppend = false
            setAdjacentStatus({ ...scope, message: "Loading more sessions…" })
            append ??= session.loadMoreSessions()
            // Keep the append available if the reader closes compact detail.
            if (latestFilters.result !== "all") setCheckRetry({ ...scope, append })
            await append
            checkedCloud = false
            continue
          }
          setCheckRetry((retry) => (backward && retry?.append ? retry : null))
          if (match) {
            setAdjacentStatus(null)
            session.selectEntry(match, true)
          } else {
            setAdjacentStatus({
              ...scope,
              message: backward
                ? "No previous matching sessions."
                : latest.loadMoreSessionsError || latest.listError
                  ? appendErrorMessage
                  : !latest.hasMoreSessions
                    ? "No more matching sessions."
                    : "No matches in this batch. Press Right Arrow to keep looking.",
            })
          }
          return
        }
        if (
          missing.some((identity) => {
            const key = hygieneKey(identity)
            return failedReads.has(key) || (checked.get(key)?.count ?? 0) >= 2
          })
        ) {
          const appendFailed = latest.loadMoreSessionsError || latest.listError
          if (appendFailed && !backward) setCheckRetry(null)
          setAdjacentStatus({
            ...scope,
            message:
              appendFailed && !backward
                ? appendErrorMessage
                : `Could not load checks for more sessions. Press ${retryArrow} to retry.`,
          })
          return
        }
        // A check read can return evidence that is still pending.
        if (
          missing.some((identity) => {
            const key = hygieneKey(identity)
            return (
              checked.has(key) && hasUnresolvedCheckEvidence(hygiene.get(key)?.evidenceState)
            )
          })
        ) {
          setAdjacentStatus({
            ...scope,
            message: `Check results are still pending. Press ${retryArrow} to retry.`,
          })
          return
        }
        setAdjacentStatus({ ...scope, message: "Loading checks for more sessions…" })
        const appendRetry = append ? { append } : { loadMore: true as const }
        setCheckRetry(
          backward
            ? { ...scope, direction: "previous" }
            : { ...scope, ...(canAppend ? appendRetry : {}) },
        )
        const resolved = await sessionHygiene.resolve(missing, request.signal, () => {
          const snapshot = current()
          return snapshot ? sessionHygieneIdentities(snapshot.entries ?? []) : null
        })
        if (!current()) return
        const resolvedHygiene = sessionHygiene.getSnapshot()
        for (const identity of missing) {
          const key = hygieneKey(identity)
          if (resolved)
            checked.set(key, {
              badge: resolvedHygiene.get(key),
              count: (checked.get(key)?.count ?? 0) + 1,
            })
          else failedReads.add(key)
        }
      }
    } finally {
      request.signal.removeEventListener("abort", stopWatching)
      if (!request.signal.aborted) stopWatching()
      if (advancing.current === request) {
        advancing.current = null
        if (!current()) setAdjacentStatus(null)
      }
    }
  }

  return (
    <CollectionDetailPane<SessionItem>
      title="Sessions"
      items={items}
      selection={selected}
      {...(canLocateSelection ? { outsideSelectionMessage: null } : {})}
      externalDetailRevealRevision={state.detailRevealRevision}
      onDetailDismiss={cancelAdjacentNavigation}
      onSelectionChange={(item) =>
        session.selectEntry({
          ...item.subject,
          timestamp: item.subject.timestamp ?? "",
          repo: item.subject.repo ?? "",
          isActive: false,
        })
      }
      emptyMessage="No sessions yet"
      detailEmptyMessage="Select a session to view its details."
      detailEmptyContent={<SessionEmptyDetail />}
      detailOwnsViewport
      onDetailUnmount={session.concealDetail}
      onDetailPresentation={(item) => {
        if (!item || !active || !state.active) {
          session.presentDetail(null)
          return
        }
        const entry = !item.subject.subagent
          ? state.entries?.find(
              (candidate) => sessionKey(subjectForEntry(candidate)) === item.id,
            )
          : undefined
        const payload = state.analysis?.key === item.id ? state.analysis.payload : null
        session.presentDetail(
          item.id,
          sessionContext(
            { ...item.subject, timestamp: entry?.timestamp ?? item.subject.timestamp },
            {
              route: "return",
              isActive:
                entry?.isActive ??
                (payload?.analysisPending === false ? payload.isActive : undefined),
              hygiene:
                snoozes.status === "ready"
                  ? sessionHygieneFor(hygieneBySession, {
                      agent: item.subject.agent,
                      sessionId: item.subject.sessionId,
                      wslDistro: item.subject.wslDistro ?? null,
                      remoteHostId: item.subject.remoteHostId ?? null,
                    })
                  : undefined,
              snoozed: snoozedDetectors,
              now: Date.now(),
            },
          ),
        )
      }}
      renderCollection={({ openDetail, compact, visible }) => (
        <div
          className="session-filter-collection flex min-h-0 min-w-0 flex-1 flex-col"
          ref={(node) => {
            sessionHygiene.setFilterReadFailures?.(
              node && active && state.active && visible && snoozes.status === "ready"
                ? filterReadFailures
                : [],
            )
            if (
              !node ||
              !active ||
              !state.active ||
              !visible ||
              snoozes.status !== "ready" ||
              state.entries === null ||
              state.listError ||
              state.loadMoreSessionsError ||
              cloudFilterError ||
              filteredEntries.length > 0
            )
              return
            session.presentFilterResult(
              serializeSessionFilters(filters),
              state.hasMoreSessions || awaitingResultFilter || awaitingCloudFilter
                ? "results_pending"
                : "no_matches",
            )
          }}
        >
          {state.entries !== null && snoozes.status === "ready" && (
            <SessionFiltersHeader
              filters={filters}
              counts={counts}
              sessionTotal={state.sessionTotal}
              hasMoreSessions={state.hasMoreSessions}
              awaitingResultFilter={awaitingResultFilter || awaitingCloudFilter}
              agents={agents}
              onToggleAgent={session.toggleAgent}
              onResetAgents={session.resetAgents}
              onResultChange={session.setResultFilter}
              onSpendChange={session.setSpendFilter}
              {...(state.cloudSyncAvailable
                ? { onCloudSyncChange: session.setCloudSyncFilter }
                : {})}
              cloudCountsPending={cloudCountsPending || state.cloudSyncError}
              onClear={session.clearFilters}
              highCostThresholdUsd={highCostThresholdUsd ?? undefined}
              days={days}
              onChangeTimeRange={openTimeRangeSettings}
              triggerRef={filterButtonRef}
            />
          )}
          {state.listError && (
            <div role="status" className="px-4 py-2 type-callout text-label-secondary">
              Could not load sessions.{" "}
              <button
                className="text-label underline"
                onClick={() => {
                  noteSessionFilter("retry_list")
                  session.refreshList()
                }}
              >
                Retry
              </button>
            </div>
          )}
          {state.settingsError && (
            <p role="status" className="px-4 py-2 type-callout text-label-secondary">
              Could not save the session preferences. Try again.
            </p>
          )}
          {cloudFilterError && (
            <div role="status" className="px-4 py-2 type-callout text-label-secondary">
              Could not load session sync status.{" "}
              <button className="text-label underline" onClick={session.refreshCloudSync}>
                Retry
              </button>
            </div>
          )}
          {snoozes.status === "error" ? (
            <p role="status" className="px-4 py-2 type-body text-label-secondary">
              Sessions are unavailable.
            </p>
          ) : state.entries === null || snoozes.status === "loading" ? (
            <p role="status" className="px-4 py-2 type-body text-label-secondary">
              {state.listError ? "Sessions are unavailable." : "Loading sessions…"}
            </p>
          ) : (
            <SessionList
              entries={filteredEntries}
              {...(state.hasMoreSessions
                ? {
                    continuation: {
                      loading: state.loadingMoreSessions,
                      autoLoad:
                        !awaitingResultRead && !awaitingCloudFilter && !cloudFilterError,
                      manualSearch: cloudFilterError,
                      ...(awaitingCloudFilter &&
                        filteredEntries.length === 0 && {
                          pendingMessage: pendingCloudMessage,
                        }),
                      filterKey: serializeSessionFilters(filters),
                      failed: state.loadMoreSessionsError,
                      onLoadMore: session.loadMoreSessions,
                      onManualLoad: (failed) =>
                        noteSessionFilter(failed ? "retry_list" : "find_older_matches"),
                    },
                  }
                : {})}
              toolbarTopPadding="space-sm"
              hideEmptyToolbar
              {...(filterEmpty
                ? {
                    emptyTitle:
                      awaitingResultFilter || awaitingCloudFilter || cloudFilterError
                        ? "No matches yet"
                        : "No matching sessions",
                    emptyDescription: awaitingCloudFilter
                      ? pendingCloudMessage
                      : awaitingResultFilter
                        ? "Some sessions still need check results."
                        : "",
                    emptyIcon: null,
                    emptyActions: <PushButton onClick={clearFilters}>Clear filters</PushButton>,
                  }
                : {
                    emptyDescription:
                      "Try a wider time range. New sessions appear here as they are discovered on this machine.",
                    emptyIcon: <CalendarDays size={20} strokeWidth={1.75} aria-hidden="true" />,
                    emptyActions: (
                      <PushButton onClick={openTimeRangeSettings}>Change time range</PushButton>
                    ),
                  })}
              draggableHeader={false}
              days={state.settings.activityWindowDays}
              selectedKey={selected?.id ?? null}
              onSelect={session.selectEntry}
              openOnClick={compact}
              onOpenDetail={(entry) => {
                if (entry.sessionId) openDetail(itemForSubject(subjectForEntry(entry)))
              }}
              active={active && state.active && visible}
              renderAgentIcon={renderAgentIcon}
              now={new Date(state.now)}
              badgeMetric={state.settings.sessionBadgeMetric}
              onBadgeMetricChange={(metric) => {
                noteSessionMetric("main_window", state.settings.sessionBadgeMetric, metric)
                void session.setBadgeMetric(metric)
              }}
              liveUsage={state.liveUsage}
              sessionLimitAllocations={state.allocations}
              hygieneBySession={hygieneBySession}
              setVisibleSessions={sessionHygiene.setVisibleSessions}
              snoozedDetectors={snoozedDetectors}
            />
          )}
        </div>
      )}
      renderDetail={(item) => (
        <Suspense
          fallback={
            <p role="status" className="px-4 py-2 type-body text-label-secondary">
              Loading session…
            </p>
          }
        >
          <div className="flex min-h-0 min-w-0 flex-1 flex-col">
            {state.analysis?.error && !state.analysis.payload && (
              <div role="status" className="px-4 py-2 type-callout text-label-secondary">
                Could not refresh this session.{" "}
                <button className="text-label underline" onClick={session.refreshAnalysis}>
                  Retry
                </button>
              </div>
            )}
            {detailStatus && (
              <p role="status" className="px-4 py-2 type-callout text-label-secondary">
                {detailStatus}
              </p>
            )}
            <SessionDetailBoundary
              key={item.id}
              onRetry={session.refreshAnalysis}
              analysis={state.analysis}
              busy={state.loading || state.refreshing}
            >
              <SessionPane
                embedded
                active={active && state.active}
                subject={item.subject}
                payload={state.analysis?.key === item.id ? state.analysis.payload : null}
                loading={state.loading}
                refreshing={state.refreshing}
                error={state.analysis?.error ?? false}
                {...(retryPreviousChecks ||
                (!previous && canLocateSelection) ||
                (requiresFilterEvidence && loadedIndex > 0)
                  ? { onPrev: () => void navigateAdjacent("previous") }
                  : previous
                    ? { onPrev: () => session.selectEntry(previous, true) }
                    : {})}
                {...(retryChecks && !retryPreviousChecks
                  ? { onNext: () => void navigateAdjacent("next") }
                  : next && !requiresFilterEvidence
                    ? { onNext: () => session.selectEntry(next, true) }
                    : canLocateSelection
                      ? { onNext: () => void navigateAdjacent("next") }
                      : next || (loadedIndex >= 0 && state.hasMoreSessions)
                        ? { onNext: () => void navigateAdjacent("next", !next) }
                        : requiresFilterEvidence &&
                            loadedIndex >= 0 &&
                            loadedIndex < eligibleEntries.length - 1
                          ? { onNext: () => void navigateAdjacent("next") }
                          : {})}
                onOpenSession={session.openRelated}
                onDetailInteraction={(interaction, badge) =>
                  session.noteDetailAction(item.id, interaction, badge)
                }
                sessionQuota={state.sessionQuota}
                {...(onOpenQuota ? { onOpenQuota } : {})}
                sessionMemories={state.sessionMemories}
                {...(onOpenMemory ? { onOpenMemory } : {})}
                onDeleted={session.deleted}
              />
            </SessionDetailBoundary>
          </div>
        </Suspense>
      )}
    />
  )
}

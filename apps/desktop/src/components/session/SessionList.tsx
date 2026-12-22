import {
  CloudCheck,
  CloudUpload,
  GitBranchPlus,
  GitFork,
  LoaderCircle,
  SquareTerminal,
} from "lucide-react"
import {
  defaultRangeExtractor,
  useVirtualizer,
  type VirtualItem,
} from "@tanstack/react-virtual"
import { useCallback, useId, useMemo, useRef, useState, type ReactNode } from "react"
import type { SessionCloudSyncStatus } from "../../lib/cloud"

import { pluralize } from "../../lib/presentation/text"
import { cn } from "../../lib/cn"
import type { BurnCheckDetectorId, SessionHygienePayload } from "../../lib/insightsIpc"
import {
  agentDisplayName,
  agentProvider,
  type AgentIconAppearance,
  type AgentSurface,
} from "../../lib/presentation/agents"
import {
  liveDisplayableProviders,
  liveProviderStatus,
  liveStatusNote,
  liveStaleNote,
  liveWindows,
} from "../../lib/presentation/liveUsage"
import { localSessionKey } from "../../lib/presentation/localIdentity"
import {
  INITIAL_SESSION_HYGIENE,
  sessionHygieneChecks,
} from "../../lib/presentation/sessionHygiene"
import {
  modelRunNames,
  modelRunShortPairs,
  type PresentableModelRun,
} from "../../lib/presentation/models"
import { relativeTime } from "../../lib/presentation/relativeTime"
import { visibleSessionHygieneChecks } from "../../lib/snoozedBurnChecks"
import {
  sessionHygieneFor,
  sessionHygieneIdentities,
  type SessionHygieneResource,
  type SessionHygieneSnapshot,
} from "../../lib/useSessionHygiene"
import { Tooltip } from "../presentation/Tooltip"
import { PushButton } from "../ui/PushButton"
import { TruncatedText } from "../presentation/TruncatedText"
import { WslOriginBadge } from "../presentation/WslOriginBadge"
import { SessionStatusBar } from "./SessionStatusBar"
import { SessionTooltipOwner } from "./SessionTooltipOwner"
import type { SessionCostBadgeProps } from "./metrics/SessionCostBadge"
import { SESSION_PILL_SHAPE } from "./metrics/sessionPill"
import { roundedLimitPercent, type SessionLimitBadgeInfo } from "./metrics/SessionLimitBadge"
import { CountPill } from "../ui/CountPill"
import { ScrollPane } from "../ui/ScrollPane"
import { ListDisplayToolbar } from "../ui/ListDisplayToolbar"
import { groupActivityByDay } from "../activity/activityFeedGrouping"
import { useActivityGroupPinning, type ViewportRef } from "../activity/useActivityGroupPinning"
import type {
  LiveUsageSummaryPayload,
  LiveUsageWindowPayload,
  SessionLimitAllocationPayload,
  SessionLimitAllocationSummaryPayload,
} from "../../lib/ipc"

import "../../styles/session-rows.css"

/** The renderer shows an agent icon and can mark its surface. The caller supplies the artwork. */
type SessionAgentIconRenderer = (
  slug: string,
  size: number,
  surface?: AgentSurface,
  appearance?: AgentIconAppearance,
) => ReactNode

/** One coding session in the list. */
export interface SessionListEntry {
  agent: string
  /** Absent for a session whose transcript id could not be read. */
  sessionId?: string | undefined
  /** Repository the session ran in; empty when it could not be resolved. */
  repo: string
  /** Other repositories the same session touched. */
  additionalRepos?: string[] | undefined
  branch?: string | undefined
  /** ISO timestamp of the session's most recent activity. */
  timestamp: string
  /** Whether the session has recent meaningful activity. */
  isActive: boolean
  /** Where the session was discovered from. */
  surface?: AgentSurface | undefined
  wslDistro?: string | null | undefined
  remoteHostId?: string | null | undefined
  /** Resolved session title; falls back to a short id, then the agent name. */
  title?: string | undefined
  /** Whether this session was forked from another. */
  hasForkParent?: boolean | undefined
  /** How many sessions were forked from this one. */
  forkChildCount?: number | undefined
  /** Session upload status scoped to the current account. */
  cloudSync?: SessionCloudSyncStatus | undefined
  /** Opaque revision of the local source checked for this row. */
  sourceRevision?: string | undefined
  /** Display values for the cost pill; omit when nothing priced the session. */
  cost?: SessionCostBadgeProps | null | undefined
  /** Every billable token the session used, by the same measure as the
   *  Overview totals. Absent or zero renders no tokens figure. */
  totalTokens?: number | undefined
  /** Parent model runs followed by runs used only by sub-agents. */
  modelRuns?: PresentableModelRun[] | undefined
}

export interface SessionListProps {
  snoozedDetectors?: ReadonlySet<BurnCheckDetectorId>
  /** Sessions to show. Ordering and grouping are this component's job. */
  entries: SessionListEntry[]
  /** Stream demand and status supplied by a host with more sessions. */
  continuation?: {
    loading: boolean
    failed: boolean
    /** The host has resolved the filters for the loaded rows. */
    autoLoad: boolean
    /** Permit explicit history reads when a filter cannot resolve all loaded rows. */
    manualSearch?: boolean
    /** Explain why the host is waiting before looking for older matches. */
    pendingMessage?: string
    /** Reset the search budget when the active filters change. */
    filterKey: string
    /** Report a manual continuation button activation. */
    onManualLoad?: (failed: boolean) => void
    onLoadMore: () => Promise<void>
  }
  /** Calendar-day window for finished sessions. Also drives the empty copy. */
  days: number
  /** Headline for the empty state; defaults to the range-aware wording. */
  emptyTitle?: string
  emptyDescription?: string
  emptyIcon?: ReactNode
  emptyActions?: ReactNode
  /** Open a session's analysis. Omitted leaves rows inert. */
  onOpenSession?: (entry: SessionListEntry) => void
  /** Select one session without opening it. This enables arrow-key navigation. */
  onSelect?: (entry: SessionListEntry) => void
  /** Move focus to the selected session's detail pane. */
  onOpenDetail?: (entry: SessionListEntry) => void
  openOnClick?: boolean
  /** Stable local identity for the selected session. */
  selectedKey?: string | null
  /** Pause hidden presentation work while keeping the list mounted. */
  active?: boolean
  /** Let a window host use the list header as a native drag region. */
  draggableHeader?: boolean
  /** Use fixed token spacing when the metric toolbar follows a contextual header. */
  toolbarTopPadding?: "default" | "space-sm"
  /** Hide metric controls when the calendar-day window has no visible sessions. */
  hideEmptyToolbar?: boolean
  /** The scrolling viewport, for a host that needs to observe it. */
  viewportRef?: ViewportRef
  /** Extra classes for a host-specific scroll viewport inset. */
  viewportClassName?: string
  initialScrollOffset?: number | (() => number)
  initialMeasurementsCache?: VirtualItem[]
  onMeasurementsChange?: (measurements: VirtualItem[]) => void
  /** Frozen clock, for tests. */
  now?: Date
  renderAgentIcon?: SessionAgentIconRenderer
  /** Glyph for the WSL-origin badge. */
  wslIcon?: ReactNode
  badgeMetric?: "cost" | "weeklyPercent" | "fiveHourPercent"
  onBadgeMetricChange?: (metric: "cost" | "weeklyPercent" | "fiveHourPercent") => void
  liveUsage?: LiveUsageSummaryPayload
  sessionLimitAllocations?: SessionLimitAllocationSummaryPayload
  /**
   * Burn check verdicts, keyed by local session identity. The caller fetches
   * this for the full unfiltered list, so a filtered view still shows the
   * right verdict per row. Missing entries show the loading state.
   */
  hygieneBySession?: SessionHygieneSnapshot
  /** Report only the visible range, excluding overscan and retained focus targets. */
  setVisibleSessions?: SessionHygieneResource["setVisibleSessions"]
}

/** The name a row shows for a session: its title, else a short id, else its agent. */
export function primaryLine(entry: SessionListEntry): string {
  const title = entry.title?.trim()
  if (title) return title
  if (entry.sessionId) return `Session ${entry.sessionId.slice(0, 7)}`
  return agentDisplayName(entry.agent)
}

/**
 * A session row's title: its name with fade truncation, plus fork
 * relationship badges. Shared by the full card and other row shapes.
 */
function SessionRowTitle({
  active,
  className = "",
  entry,
}: {
  active: boolean
  className?: string
  entry: SessionListEntry
}) {
  const primary = primaryLine(entry)
  return (
    <div className={cn("relative z-10 flex min-w-0 flex-1 items-center gap-x-1", className)}>
      <TruncatedText
        // One ink for every title. The shimmer overlay is the only
        // difference an active session shows.
        className="min-w-0 type-body font-medium! text-label"
        text={primary}
        lines={1}
        shimmer={entry.isActive && active}
        scrollOnHover
      />

      {entry.hasForkParent && (
        <Tooltip label="Forked from another session" delayMs={500}>
          <span
            className="inline-flex shrink-0 text-label-tertiary"
            aria-label="Forked from another session"
          >
            <GitFork size={12} strokeWidth={2} aria-hidden="true" />
          </span>
        </Tooltip>
      )}
      {!!entry.forkChildCount && (
        <Tooltip
          label={`${entry.forkChildCount} direct ${pluralize(entry.forkChildCount, "fork", "forks")}`}
          delayMs={500}
        >
          <span
            className="inline-flex shrink-0 text-label-tertiary"
            aria-label={`${entry.forkChildCount} direct ${pluralize(entry.forkChildCount, "fork", "forks")}`}
          >
            <GitBranchPlus size={12} strokeWidth={2} aria-hidden="true" />
          </span>
        </Tooltip>
      )}
    </div>
  )
}

function cloudSyncLabel(status: SessionCloudSyncStatus | undefined): string | undefined {
  if (status?.uploading) {
    const workspace = status.uploadWorkspace
    if (!workspace) return "Syncing to a workspace"
    if (workspace.kind === "personal") return "Syncing to your Personal workspace"
    return workspace.name
      ? `Syncing to Team workspace:\n${workspace.name}`
      : "Syncing to a Team workspace"
  }
  if (status?.copy === "synced") {
    if (!status.syncedWorkspaces?.length) return "A copy was synced to a workspace"
    return status.syncedWorkspaces
      .map((workspace) => {
        if (workspace.kind === "personal") return "Synced to your Personal workspace"
        return workspace.name
          ? `Synced to Team workspace:\n${workspace.name}`
          : "Synced to a Team workspace"
      })
      .join(".\n")
  }
}

type BadgeMetric = "cost" | "weeklyPercent" | "fiveHourPercent"

/** Default for `hygieneBySession`: every row renders as not yet assessed. */
const EMPTY_HYGIENE_SNAPSHOT: SessionHygieneSnapshot = new Map()
const MATCH_SEARCH_BATCH_LIMIT = 3

function keepScrollOffset(): false {
  return false
}

function isFiveHourWindow(provider: string, id: string): boolean {
  if (provider === "anthropic") return id === "five-hour"
  if (provider === "openai") return id === "five-hour" || id.endsWith("-300m")
  if (provider === "google") {
    return id === "antigravity-gemini-5h" || id === "antigravity-claude-gpt-5h"
  }
  return false
}

function hasDisplayedFiveHourWindow(live: LiveUsageSummaryPayload | undefined): boolean {
  return live
    ? liveDisplayableProviders(live).some((provider) =>
        liveWindows(provider).some((window) => isFiveHourWindow(provider.provider, window.id)),
      )
    : false
}

/** Whether a window reports the metric a session limit badge shows. */
function windowMatchesMetric(
  provider: string,
  window: LiveUsageWindowPayload,
  metric: Exclude<BadgeMetric, "cost">,
): boolean {
  return metric === "weeklyPercent"
    ? window.kind === "weekly"
    : isFiveHourWindow(provider, window.id)
}

/**
 * Whether `live` affirmatively shows the provider that bills `agent` has no
 * window of `metric`.
 *
 * This can say so only when `live` has loaded and the agent resolves to one
 * fixed provider. Neither condition proves absence on its own: a missing
 * summary just has not loaded yet, and an agent with no fixed provider (its
 * route depends on the model) has no single provider to check.
 */
function providerConfirmsNoWindow(
  live: LiveUsageSummaryPayload | undefined,
  agent: string,
  metric: Exclude<BadgeMetric, "cost">,
): boolean {
  if (!live) return false
  const provider = agentProvider(agent)
  if (!provider) return false
  const readings = live.providers.filter((entry) => entry.provider === provider)
  return (
    readings.length > 0 &&
    readings.every(
      (entry) =>
        entry.freshness !== "stale" &&
        liveProviderStatus(live, entry).kind === "live" &&
        !liveWindows(entry).some((window) => windowMatchesMetric(provider, window, metric)),
    )
  )
}

/** The map key one session's allocation is stored under, for one lane. */
export function sessionLimitAllocationKey(
  agent: string,
  sessionId: string,
  wslDistro: string | null | undefined,
  laneMetric: SessionLimitAllocationPayload["metric"],
): string {
  return `${localSessionKey(agent, sessionId, wslDistro)}:${laneMetric}`
}

/**
 * The limit badge for one session. `used` is false for a session with no
 * token usage, such as one the agent never answered: with no allocation,
 * it gets no badge, because it has no share to show, not an unknown one.
 */
export function sessionLimitBadge(
  metric: Exclude<BadgeMetric, "cost">,
  agent: string,
  liveUsage: LiveUsageSummaryPayload | undefined,
  allocation: SessionLimitAllocationPayload | undefined,
  used: boolean,
): SessionLimitBadgeInfo | undefined {
  if (allocation && Number.isFinite(allocation.percent)) {
    const n = roundedLimitPercent(allocation.percent)
    const label =
      metric === "weeklyPercent"
        ? `This session used about ${n}% of your ${allocation.displayName} weekly limit, across all models. Estimated.`
        : `This session used about ${n}% of your ${allocation.displayName} 5-hour limit. Estimated.`
    const reading = liveUsage?.providers.find((entry) => entry.provider === allocation.provider)
    const status = liveUsage && reading ? liveProviderStatus(liveUsage, reading) : null
    const stale =
      reading?.freshness === "stale" || status?.kind === "stale" || status?.kind === "failed"
    const note =
      status && reading
        ? (liveStatusNote(status, reading.provider) ??
          (stale
            ? liveStaleNote(Date.parse(liveUsage!.generatedAt) - Date.parse(reading.observedAt))
            : null))
        : null
    return {
      label: note ? `${label} ${note}` : label,
      stale,
      percent: allocation.percent,
      provider: allocation.provider,
      windowId: allocation.windowId,
    }
  }
  if (!used) return undefined
  if (providerConfirmsNoWindow(liveUsage, agent, metric)) {
    return {
      label: `No ${metric === "weeklyPercent" ? "weekly" : "5h"} limit for this session.`,
      percent: null,
    }
  }
  return {
    label: `Share of your ${metric === "weeklyPercent" ? "weekly" : "5-hour"} limit is not known for this session.`,
    percent: null,
    unknown: true,
  }
}

function EmptySessionList({
  title,
  description,
  emptyIcon,
  emptyActions,
}: {
  title: string
  description: string
  emptyIcon?: ReactNode
  emptyActions?: ReactNode
}) {
  const hasRecoveryActions = !!emptyActions
  return (
    <div className="flex h-full items-center justify-center px-6 text-center">
      <div className="flex max-w-[230px] flex-col items-center">
        {emptyIcon !== null && (
          <div className="mb-3 flex h-10 w-10 items-center justify-center rounded-full bg-surface-secondary text-label-tertiary">
            {emptyIcon ?? <SquareTerminal size={20} strokeWidth={1.75} aria-hidden="true" />}
          </div>
        )}
        <p
          className={cn(
            "type-body font-medium!",
            hasRecoveryActions ? "text-balance text-label" : "text-label-secondary",
          )}
        >
          {title}
        </p>
        {description && (
          <p
            className={cn(
              "mt-1.5 max-w-[230px] type-callout",
              hasRecoveryActions ? "text-pretty text-label-secondary" : "text-label-tertiary",
            )}
          >
            {description}
          </p>
        )}
        {hasRecoveryActions && (
          <div
            className={cn("flex flex-wrap justify-center gap-2", description ? "mt-4" : "mt-3")}
          >
            {emptyActions}
          </div>
        )}
      </div>
    </div>
  )
}

type GroupedSessionItem = ReturnType<
  typeof groupActivityByDay<{
    entry: SessionListEntry
    at: string
    isActive: boolean
    key: string
  }>
>[number]["items"][number]

type VirtualSessionItem =
  | {
      type: "heading"
      key: string
      groupIndex: number
      groupLabel: string
    }
  | {
      type: "row"
      key: string
      groupIndex: number
      groupLabel: string
      itemIndex: number
      rowPosition: number
      item: GroupedSessionItem
    }

/** Build the keyboard and scroll indexes once per list, not for each scroll event. */
function indexSessions(entries: SessionListEntry[], days: number, nowMs: number | undefined) {
  const items = entries.map((entry, index) => ({
    entry,
    at: entry.timestamp,
    isActive: entry.isActive,
    key: entry.sessionId
      ? localSessionKey(entry.agent, entry.sessionId, entry.wslDistro, entry.remoteHostId)
      : `${entry.agent}|${index}`,
  }))
  const groups = groupActivityByDay(items, {
    days,
    ...(nowMs !== undefined && { now: new Date(nowMs) }),
  })
  const virtualItems: VirtualSessionItem[] = []
  const rowIndexes: number[] = []
  const headingIndexes: number[] = []
  const selectableRowIndexes: number[] = []
  const byKey = new Map<string, number>()
  const repositories = new Set<string>()
  groups.forEach((group, groupIndex) => {
    const groupLabel = group.label
    headingIndexes.push(virtualItems.length)
    virtualItems.push({ type: "heading", key: `heading:${groupLabel}`, groupIndex, groupLabel })
    group.items.forEach((item, itemIndex) => {
      const { entry } = item
      if (repositories.size < 2) {
        if (entry.repo) repositories.add(entry.repo)
        for (const repo of entry.additionalRepos ?? []) repositories.add(repo)
      }
      if (entry.sessionId) {
        selectableRowIndexes.push(virtualItems.length)
        byKey.set(item.key, virtualItems.length)
      }
      rowIndexes.push(virtualItems.length)
      virtualItems.push({
        type: "row",
        key: `row:${item.key}`,
        groupIndex,
        groupLabel,
        itemIndex,
        rowPosition: rowIndexes.length,
        item,
      })
    })
  })
  return {
    groups,
    virtualItems,
    headingIndexes,
    rowIndexes,
    selectableRowIndexes,
    byKey,
    showRepositories: repositories.size > 1,
  }
}

function groupHeadingId(label: string): string {
  return `activity-${label.replaceAll(" ", "-").toLowerCase()}`
}

export interface SessionRowInteractiveState {
  clickable: boolean
  selectionMode: boolean
  openOnClick?: boolean
  tabIndex?: number | undefined
  selected?: boolean | undefined
  busy?: boolean | undefined
  onSelect?: (() => void) | undefined
  onOpen?: (() => void) | undefined
  onOpenDetail?: (() => void) | undefined
}

/**
 * Click, keyboard, and accessibility wiring shared by every clickable
 * session row shape.
 */
export function sessionRowInteractiveProps({
  clickable,
  selectionMode,
  openOnClick = false,
  tabIndex,
  selected = false,
  busy = false,
  onSelect,
  onOpen,
  onOpenDetail,
}: SessionRowInteractiveState) {
  if (!clickable) return {}
  return {
    role: "button" as const,
    tabIndex: tabIndex ?? 0,
    "aria-current": selected ? ("true" as const) : undefined,
    "aria-busy": busy || undefined,
    "aria-disabled": busy || undefined,
    "data-session-row": "",
    onClick: selectionMode
      ? (event: React.MouseEvent<HTMLDivElement>) => {
          if (busy) return
          const target = event.target as Element
          const nestedControl = target.closest(
            'button, a, input, select, textarea, [role="button"]',
          )
          if (nestedControl && nestedControl !== event.currentTarget) return
          event.currentTarget.focus()
          if (openOnClick && onOpenDetail) onOpenDetail()
          else onSelect?.()
        }
      : () => {
          if (!busy) onOpen?.()
        },
    onKeyDown: (event: React.KeyboardEvent) => {
      // Only when the row itself has focus: a nested control's Enter
      // belongs to that control, not to the card behind it.
      if (
        event.currentTarget === event.target &&
        (event.key === "Enter" || event.key === " ")
      ) {
        event.preventDefault()
        if (busy) return
        if (selectionMode) {
          if (event.key === "Enter") onOpenDetail?.()
          else onSelect?.()
        } else {
          onOpen?.()
        }
      }
    },
  }
}

export interface SessionRowProps {
  snoozedDetectors?: ReadonlySet<BurnCheckDetectorId>
  entry: SessionListEntry
  hygiene: SessionHygienePayload
  onOpen?: () => void
  onSelect?: () => void
  onOpenDetail?: () => void
  openOnClick?: boolean
  selected?: boolean
  tabIndex?: number
  active?: boolean
  renderAgentIcon?: SessionAgentIconRenderer | undefined
  wslIcon?: ReactNode | undefined
  showRepository?: boolean | undefined
  showCost?: boolean
  showAgentLabel?: boolean
  busy?: boolean
  limitBadge?: SessionLimitBadgeInfo | undefined
}

/**
 * One session in the list: its identity, location, fork relationships,
 * cost, and last activity time.
 *
 * The whole card opens the session analysis. Unsupported agents open an empty
 * analysis state that explains why no data is available.
 */
export function SessionRow({
  entry,
  hygiene,
  onOpen,
  onSelect,
  onOpenDetail,
  openOnClick = false,
  selected = false,
  tabIndex,
  active = true,
  renderAgentIcon,
  wslIcon,
  showRepository = false,
  limitBadge,
  showCost = true,
  showAgentLabel = false,
  busy = false,
  snoozedDetectors = new Set(),
}: SessionRowProps) {
  const selectionMode = !!entry.sessionId && !!onSelect
  const clickable = !!onOpen || selectionMode
  const modelRuns = entry.modelRuns ?? []
  const modelPairs = modelRunShortPairs(modelRuns)
  const modelNames = modelRunNames(modelRuns)
  const firstModel = modelPairs[0]
  const additionalModelCount = Math.max(0, modelPairs.length - 1)
  const hasContextAnchor = modelPairs.length > 0
  const hasRepo =
    entry.repo !== "" && (showRepository || (!hasContextAnchor && !renderAgentIcon))
  const repositoryLabel = entry.repo
    ? `${entry.repo}${entry.additionalRepos?.length ? ` +${entry.additionalRepos.length}` : ""}`
    : ""
  const compactTrailingTime = hasRepo && repositoryLabel.length > 18
  const hygieneChecks = visibleSessionHygieneChecks(
    sessionHygieneChecks(hygiene),
    snoozedDetectors,
  )
  const hasContextDetails = !!entry.branch || !!entry.wslDistro
  const hasContextIdentity = hasContextAnchor || hasRepo || hasContextDetails || showAgentLabel
  const contextDescription = [
    `Session source: ${agentDisplayName(entry.agent)}.`,
    modelNames.length > 0 ? `Models: ${modelNames.join(", ")}.` : "",
  ]
    .filter(Boolean)
    .join(" ")
  const contextTooltip = (
    <div className="flex min-w-[180px] flex-col gap-y-2" data-session-context-tooltip="">
      <div className="flex items-center gap-x-2">
        {renderAgentIcon && (
          <span
            className="inline-flex h-4 w-4 shrink-0 items-center justify-center"
            aria-hidden="true"
          >
            {renderAgentIcon(entry.agent, 16, entry.surface, "neutral")}
          </span>
        )}
        <span className="min-w-0 truncate type-callout font-medium! text-label">
          {agentDisplayName(entry.agent)}
        </span>
      </div>

      {modelNames.length > 0 && (
        <div className="flex flex-col gap-y-0.5">
          <span className="type-caption text-label-tertiary">Models</span>
          {modelNames.map((name) => (
            <span key={name} className="font-mono type-footnote text-label">
              {name}
            </span>
          ))}
        </div>
      )}
    </div>
  )
  const titleContent = <SessionRowTitle entry={entry} active={active} />
  const syncDescriptionId = useId()
  const syncLabel = cloudSyncLabel(entry.cloudSync)
  const SyncIcon = entry.cloudSync?.uploading ? CloudUpload : CloudCheck

  const interactiveProps = sessionRowInteractiveProps({
    clickable,
    selectionMode,
    openOnClick,
    tabIndex,
    selected,
    busy,
    onSelect,
    onOpen,
    onOpenDetail,
  })

  const cardStateClassName = cn(
    selected ? "bg-surface-selected/60" : "bg-session-card",
    entry.isActive && active && "activity-row-active",
    clickable && "cursor-pointer",
    busy && "cursor-wait! opacity-60",
    clickable &&
      !selected &&
      "hover:bg-surface-secondary/50 [&:has([data-state*=open])]:bg-surface-secondary/50",
  )

  return (
    <div
      className={cn(
        "session-card group relative isolate overflow-hidden",
        "w-full grid grid-cols-[14px_minmax(0,1fr)] gap-x-2 gap-y-0.5",
        "items-center",
        "rounded-[var(--radius-popover)] px-3 py-3",
        cardStateClassName,
      )}
      {...interactiveProps}
      aria-describedby={syncLabel ? syncDescriptionId : undefined}
    >
      {entry.isActive && <span className="sr-only">Active session</span>}

      {renderAgentIcon && (
        <span
          className="session-vendor-watermark pointer-events-none absolute -right-1.5 -bottom-1.5 z-0 inline-flex h-10 w-10 items-center justify-center"
          aria-hidden="true"
          data-session-vendor-watermark=""
        >
          {renderAgentIcon(entry.agent, 40, entry.surface, "neutral")}
        </span>
      )}

      <div className="relative z-10 col-span-full">
        <SessionStatusBar
          checks={hygieneChecks}
          evidenceState={hygiene}
          cost={showCost ? (entry.cost ?? null) : null}
          isHighCost={entry.cost?.isHighCost === true}
          limitBadge={limitBadge}
        />
      </div>

      <div className="col-2 flex min-w-0 items-center gap-2">
        {titleContent}
        {syncLabel && (
          <>
            <Tooltip label={<span className="whitespace-pre-line">{syncLabel}</span>}>
              <span
                className={cn(
                  SESSION_PILL_SHAPE,
                  "inline-flex shrink-0 items-center bg-session-sync-pill text-label-secondary",
                )}
                data-session-sync-badge=""
              >
                <SyncIcon size={13} aria-hidden="true" />
              </span>
            </Tooltip>
            <span id={syncDescriptionId} className="sr-only" aria-hidden="true">
              {syncLabel.replaceAll("\n", " ")}
            </span>
          </>
        )}
      </div>

      {(hasContextIdentity || entry.timestamp) && (
        <div
          className={cn(
            "relative z-10 col-2 flex w-full min-w-0 items-baseline gap-x-2",
            showAgentLabel && "flex-wrap gap-y-0.5",
          )}
          data-session-context-row=""
        >
          {hasContextAnchor && (
            <Tooltip label={contextTooltip}>
              <div
                aria-label={contextDescription}
                className={cn(
                  "flex items-baseline gap-x-1.5 type-callout text-label-tertiary",
                  showAgentLabel ? "min-w-0" : "shrink-0",
                )}
              >
                {firstModel && (
                  <span
                    className={
                      showAgentLabel ? "min-w-0 truncate" : "shrink-0 whitespace-nowrap"
                    }
                  >
                    <span className="font-semibold! text-label-secondary">
                      {firstModel.model}
                    </span>
                    {firstModel.thinkingMode && <span> {firstModel.thinkingMode}</span>}
                  </span>
                )}

                {additionalModelCount > 0 && (
                  <CountPill
                    count={additionalModelCount}
                    prefix="+"
                    data-additional-model-count=""
                  />
                )}
              </div>
            </Tooltip>
          )}

          {showAgentLabel && (
            <span className="inline-flex shrink-0 items-baseline gap-x-1.5 type-footnote text-label-tertiary">
              {agentDisplayName(entry.agent)}
            </span>
          )}

          {hasContextDetails && (
            <div className="flex min-w-0 items-center gap-x-1.5 overflow-hidden">
              <WslOriginBadge
                distro={entry.wslDistro}
                {...(wslIcon ? { icon: wslIcon } : {})}
              />

              {entry.branch && (
                <TruncatedText
                  className="min-w-0 truncate type-callout text-label-tertiary"
                  text={entry.branch}
                />
              )}
            </div>
          )}

          {(hasRepo || entry.timestamp) && (
            <div
              className="session-trailing-metadata ml-auto flex min-w-0 flex-1 items-baseline justify-end gap-x-0.5 font-mono type-metadata tabular-nums text-label-tertiary"
              data-session-trailing-metadata=""
            >
              {hasRepo && <span className="min-w-0 truncate">{repositoryLabel}</span>}

              {hasRepo && entry.timestamp && (
                <span className="shrink-0" aria-hidden="true">
                  ·
                </span>
              )}

              {entry.timestamp && (
                <time
                  dateTime={entry.timestamp}
                  aria-label={`Last activity ${relativeTime(entry.timestamp)}`}
                  // The host row reveals the timestamp on hover.
                  className="shrink-0 whitespace-nowrap"
                >
                  {relativeTime(
                    entry.timestamp,
                    compactTrailingTime ? { compact: true } : undefined,
                  )}
                </time>
              )}
            </div>
          )}
        </div>
      )}
    </div>
  )
}

/**
 * A scrolling list of coding sessions, grouped by activity state and day.
 *
 * The host supplies entries, the visible range, and actions. The list controls
 * ordering, grouping, the sticky group label, and row presentation.
 */
export function SessionList({
  snoozedDetectors = new Set(),
  entries,
  continuation,
  days,
  emptyTitle,
  emptyDescription = "Coding sessions appear here as they are discovered on this machine.",
  emptyIcon,
  emptyActions,
  onOpenSession,
  onSelect,
  onOpenDetail,
  openOnClick = false,
  selectedKey,
  active = true,
  draggableHeader = false,
  toolbarTopPadding = "default",
  hideEmptyToolbar = false,
  viewportRef,
  viewportClassName = "",
  initialScrollOffset = 0,
  initialMeasurementsCache,
  onMeasurementsChange,
  now,
  renderAgentIcon,
  wslIcon,
  badgeMetric = "cost",
  onBadgeMetricChange,
  liveUsage,
  sessionLimitAllocations,
  hygieneBySession = EMPTY_HYGIENE_SNAPSHOT,
  setVisibleSessions,
}: SessionListProps) {
  const fiveHourAvailable =
    badgeMetric === "fiveHourPercent" ||
    hasDisplayedFiveHourWindow(liveUsage) ||
    (sessionLimitAllocations?.allocations.some(
      (allocation) => allocation.metric === "fiveHour",
    ) ??
      false)
  const selectedMetric = badgeMetric
  const allocationBySession = useMemo(
    () =>
      new Map(
        (sessionLimitAllocations?.allocations ?? []).map((allocation) => [
          sessionLimitAllocationKey(
            allocation.agent,
            allocation.sessionId,
            allocation.wslDistro,
            allocation.metric,
          ),
          allocation,
        ]),
      ),
    [sessionLimitAllocations],
  )
  const nowMs = now?.getTime()
  const {
    groups,
    virtualItems,
    headingIndexes,
    rowIndexes,
    selectableRowIndexes,
    byKey,
    showRepositories,
  } = useMemo(() => indexSessions(entries, days, nowMs), [entries, days, nowMs])
  const visibleCount = rowIndexes.length
  const tabStopIndex =
    (selectedKey ? byKey.get(selectedKey) : undefined) ?? selectableRowIndexes[0]
  const getItemKey = useCallback(
    (index: number) => virtualItems[index]?.key ?? index,
    [virtualItems],
  )

  const { assignViewportRef, registerHeading, pinnedLabel } = useActivityGroupPinning(
    groups.map((group) => group.label),
    viewportRef,
  )
  const topLabel = pinnedLabel ?? groups[0]?.label
  const scrollElementRef = useRef<HTMLDivElement | null>(null)
  const [pendingFocusIndex, setPendingFocusIndex] = useState<number | null>(null)
  const checkEndDemand = useRef<(() => void) | null>(null)
  const searchDemand = useRef<{ key: string; attempts: number } | null>(null)
  const demandInFlight = useRef(false)
  const [exhaustedSearch, setExhaustedSearch] = useState<string | null>(null)
  const endCheckScheduled = useRef(false)
  const scheduleEndCheck = useCallback(() => {
    if (!checkEndDemand.current || endCheckScheduled.current) return
    endCheckScheduled.current = true
    requestAnimationFrame(() => {
      endCheckScheduled.current = false
      checkEndDemand.current?.()
    })
  }, [])
  // TanStack Virtual owns mutable measurement state, so the React Compiler cannot memoize this component.
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: virtualItems.length,
    getScrollElement: () => scrollElementRef.current,
    getItemKey,
    estimateSize: (index) => (virtualItems[index]?.type === "heading" ? 28 : 88),
    // Mount the initial overscan before the viewport ref attaches.
    initialRect: { width: 0, height: 1 },
    initialOffset: initialScrollOffset,
    ...(initialMeasurementsCache ? { initialMeasurementsCache } : {}),
    // Three items keep short wheel and keyboard moves mounted without retaining
    // a large part of the session list.
    overscan: 3,
    onChange: scheduleEndCheck,
    rangeExtractor: (range) => {
      const indexes = new Set(defaultRangeExtractor(range))

      // Keep the few group headings mounted for semantic grouping and pinning.
      for (const index of headingIndexes) indexes.add(index)
      if (pendingFocusIndex !== null) indexes.add(pendingFocusIndex)
      if (onSelect && tabStopIndex !== undefined) indexes.add(tabStopIndex)

      const activeElement = document.activeElement
      if (activeElement && scrollElementRef.current?.contains(activeElement)) {
        const focusedItem = activeElement.closest<HTMLElement>("[data-index]")
        const focusedIndex = Number(focusedItem?.dataset.index)
        if (Number.isInteger(focusedIndex)) indexes.add(focusedIndex)
      }

      return [...indexes].sort((left, right) => left - right)
    },
  })
  // The restored measurements preserve the old layout. Do not move the saved
  // offset when an uncached row receives its first measurement.
  virtualizer.shouldAdjustScrollPositionOnItemSizeChange = initialMeasurementsCache?.length
    ? keepScrollOffset
    : undefined
  const measuredItems = virtualizer.getVirtualItems()
  const firstVisible = virtualizer.range?.startIndex
  const lastVisible = virtualizer.range?.endIndex
  const bindVisibleSessions = useCallback(
    (node: HTMLElement | null) => {
      if (!node || !setVisibleSessions) return
      const rows =
        active && firstVisible !== undefined && lastVisible !== undefined
          ? virtualItems
              .slice(firstVisible, lastVisible + 1)
              .flatMap((item) => (item.type === "row" ? [item.item.entry] : []))
          : []
      setVisibleSessions(sessionHygieneIdentities(rows))
      return () => setVisibleSessions([])
    },
    [active, firstVisible, lastVisible, setVisibleSessions, virtualItems],
  )
  const measureAndRestoreFocus = useCallback(
    (node: HTMLDivElement | null) => {
      virtualizer.measureElement(node)
      if (!node || Number(node.dataset.index) !== pendingFocusIndex) return
      node.querySelector<HTMLElement>("[data-session-row]")?.focus()
      setPendingFocusIndex(null)
    },
    [pendingFocusIndex, virtualizer],
  )
  const focusVirtualRow = useCallback(
    (index: number) => {
      const nextRow = scrollElementRef.current?.querySelector<HTMLElement>(
        `[data-virtual-kind="row"][data-index="${index}"]`,
      )
      if (nextRow) {
        nextRow.querySelector<HTMLElement>("[data-session-row]")?.focus()
        return
      }
      setPendingFocusIndex(index)
      virtualizer.scrollToIndex(index, { align: "auto" })
    },
    [virtualizer],
  )
  const moveVirtualFocus = useCallback(
    (event: React.KeyboardEvent<HTMLDivElement>) => {
      const target = event.target instanceof Element ? event.target : null
      const currentItem = target?.closest<HTMLElement>('[data-virtual-kind="row"]')
      const sessionRow = target?.closest<HTMLElement>("[data-session-row]")
      if (!currentItem || !sessionRow) return

      if (
        onSelect &&
        target === sessionRow &&
        !event.altKey &&
        !event.ctrlKey &&
        !event.metaKey &&
        ["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)
      ) {
        const currentIndex = Number(currentItem.dataset.index)
        const currentPosition = selectableRowIndexes.indexOf(currentIndex)
        let nextIndex: number | undefined
        if (event.key === "Home") nextIndex = selectableRowIndexes[0]
        else if (event.key === "End") nextIndex = selectableRowIndexes.at(-1)
        else {
          const offset = event.key === "ArrowDown" ? 1 : -1
          nextIndex = selectableRowIndexes[currentPosition + offset]
        }
        const nextItem = nextIndex === undefined ? undefined : virtualItems[nextIndex]
        if (
          nextIndex === undefined ||
          nextItem?.type !== "row" ||
          !nextItem.item.entry.sessionId
        )
          return
        event.preventDefault()
        onSelect(nextItem.item.entry)
        focusVirtualRow(nextIndex)
        return
      }

      if (onSelect) return
      if (event.key !== "Tab" || event.altKey || event.ctrlKey || event.metaKey) return
      if (!target?.closest('[role="button"][tabindex="0"]')) return
      const currentPosition = rowIndexes.indexOf(Number(currentItem.dataset.index))
      const nextIndex = rowIndexes[currentPosition + (event.shiftKey ? -1 : 1)]
      if (nextIndex === undefined) return
      event.preventDefault()
      focusVirtualRow(nextIndex)
    },
    [focusVirtualRow, onSelect, rowIndexes, selectableRowIndexes, virtualItems],
  )
  const assignVirtualViewportRef = useCallback(
    (node: HTMLDivElement | null) => {
      scrollElementRef.current = node
      const cleanup = assignViewportRef(node)
      if (!node) return cleanup
      return () => {
        onMeasurementsChange?.(virtualizer.takeSnapshot())
        scrollElementRef.current = null
        cleanup?.()
      }
    },
    [assignViewportRef, onMeasurementsChange, virtualizer],
  )

  const loadMore = continuation?.onLoadMore
  const canAutoLoad =
    active && continuation?.autoLoad && !continuation.loading && !continuation.failed
  const tailIndex = virtualItems.length - 1
  const tailKey = virtualItems[tailIndex]?.key
  const searchKey = JSON.stringify([continuation?.filterKey, tailKey, visibleCount])
  const requestMore = useCallback(() => {
    if (!loadMore || demandInFlight.current) return
    demandInFlight.current = true
    const settled = () => {
      demandInFlight.current = false
      scheduleEndCheck()
    }
    void loadMore().then(settled, settled)
  }, [loadMore, scheduleEndCheck])
  const bindEndDemand = useCallback(
    (node: HTMLDivElement | null) => {
      if (!node || !loadMore) return
      checkEndDemand.current = () => {
        // The range excludes items mounted only by the custom range extractor.
        const range = virtualizer.range
        if (!virtualizer.scrollElement || (tailIndex >= 0 && !range)) return
        if (range && tailIndex - range.endIndex > 3) {
          searchDemand.current = null
          setExhaustedSearch(null)
          return
        }
        if (!canAutoLoad || demandInFlight.current) return
        const previous = searchDemand.current
        const attempts = previous?.key === searchKey ? previous.attempts : 0
        if (attempts >= MATCH_SEARCH_BATCH_LIMIT) {
          setExhaustedSearch(searchKey)
          return
        }
        searchDemand.current = { key: searchKey, attempts: attempts + 1 }
        requestMore()
      }
      // Eligibility and the tail can change while the visible range stays the same.
      scheduleEndCheck()
      return () => {
        checkEndDemand.current = null
      }
    },
    [canAutoLoad, loadMore, requestMore, scheduleEndCheck, searchKey, tailIndex, virtualizer],
  )
  const preserveFooterFocus = useCallback((button: HTMLButtonElement | null) => {
    if (!button) return
    return () => {
      const document = button.ownerDocument
      if (document.activeElement !== button) return
      const viewport = button.closest<HTMLElement>(".ui-scroll-viewport")
      queueMicrotask(() => {
        if (!button.isConnected && document.activeElement === document.body)
          viewport?.focus({ preventScroll: true })
      })
    }
  }, [])
  const showEmpty = visibleCount === 0 && !continuation
  const findOlderMatches =
    continuation?.manualSearch || (continuation?.autoLoad && exhaustedSearch === searchKey)
  const continuationStatus = continuation && (
    <div className="flex min-h-8 flex-col items-center justify-center px-3" ref={bindEndDemand}>
      <span
        role="status"
        className={continuation.pendingMessage ? "type-body text-label-secondary" : "sr-only"}
      >
        {continuation.pendingMessage ?? (continuation.loading ? "Loading more sessions…" : "")}
      </span>
      {continuation.loading ? (
        <LoaderCircle
          size={16}
          aria-hidden="true"
          className="text-label-secondary motion-safe:animate-spin"
        />
      ) : continuation.failed || findOlderMatches ? (
        <PushButton
          ref={preserveFooterFocus}
          onClick={() => {
            continuation.onManualLoad?.(continuation.failed)
            if (!continuation.failed) {
              searchDemand.current = { key: searchKey, attempts: 1 }
              setExhaustedSearch(null)
            }
            requestMore()
          }}
        >
          {continuation.failed ? "Retry loading sessions" : "Find older matches"}
        </PushButton>
      ) : null}
    </div>
  )

  const resolvedEmptyTitle =
    emptyTitle ?? (days === 1 ? "No sessions today" : `No sessions in the last ${days} days`)

  return (
    <section
      aria-label="Sessions"
      ref={bindVisibleSessions}
      data-tauri-drag-region={draggableHeader ? "" : undefined}
      className={cn("flex h-full min-h-0 flex-col", !onBadgeMetricChange && "pt-2")}
      onKeyDownCapture={moveVirtualFocus}
    >
      <span className="sr-only" aria-live="polite" aria-atomic="true">
        {showEmpty ? resolvedEmptyTitle : ""}
      </span>

      {onBadgeMetricChange && (!hideEmptyToolbar || visibleCount > 0) && (
        <ListDisplayToolbar
          {...(topLabel ? { label: topLabel } : {})}
          options={[
            {
              value: "cost",
              label: "Cost",
              description: "Estimated session cost.",
            },
            {
              value: "weeklyPercent",
              label: "Week %",
              description:
                "Estimated share of this session's provider's weekly limit, when available.",
            },
            ...(fiveHourAvailable
              ? [
                  {
                    value: "fiveHourPercent" as const,
                    label: "5h %",
                    description:
                      "Estimated share of this session's provider's 5-hour limit, when available.",
                  },
                ]
              : []),
          ]}
          value={selectedMetric}
          onChange={onBadgeMetricChange}
          ariaLabel="Session metric"
          dragRegion={draggableHeader}
          selectedTone="neutral"
          topPadding={toolbarTopPadding}
        />
      )}

      {topLabel && !onBadgeMetricChange && (
        <div
          data-testid="activity-pinned-group-label"
          data-tauri-drag-region={draggableHeader ? "deep" : undefined}
          // The inset matches the cards, so the label sits on their left
          // edge. The type matches the usage view's group labels.
          className="mb-1 flex h-7 shrink-0 items-center px-3 type-caption font-medium text-label-tertiary"
        >
          <span>{topLabel}</span>
        </div>
      )}

      <ScrollPane
        topEdgeFade
        viewportRef={assignVirtualViewportRef}
        viewportTabIndex={-1}
        viewportClassName={cn("px-3", showEmpty && "[&>div]:h-full", viewportClassName)}
      >
        {showEmpty ? (
          <EmptySessionList
            title={resolvedEmptyTitle}
            description={emptyDescription}
            emptyIcon={emptyIcon}
            emptyActions={emptyActions}
          />
        ) : (
          <SessionTooltipOwner>
            <div>
              <div
                role="list"
                className="relative"
                style={{ height: virtualizer.getTotalSize() }}
              >
                {groups.map((group) => {
                  const headingId = groupHeadingId(group.label)
                  return (
                    <section
                      key={group.label}
                      aria-labelledby={headingId}
                      className="absolute inset-x-0 top-0"
                    >
                      {measuredItems.flatMap((measuredItem) => {
                        const virtualItem = virtualItems[measuredItem.index]
                        if (!virtualItem || virtualItem.groupLabel !== group.label) return []

                        return (
                          <div
                            key={virtualItem.key}
                            ref={measureAndRestoreFocus}
                            data-index={measuredItem.index}
                            data-virtual-kind={virtualItem.type}
                            {...(virtualItem.type === "row"
                              ? {
                                  role: "listitem" as const,
                                  "aria-posinset": virtualItem.rowPosition,
                                  "aria-setsize": visibleCount,
                                }
                              : {})}
                            className={cn(
                              "absolute top-0 left-0 w-full",
                              virtualItem.type === "heading" &&
                                virtualItem.groupIndex > 0 &&
                                "pt-2",
                              virtualItem.type === "row" && virtualItem.itemIndex > 0 && "pt-3",
                            )}
                            style={{ transform: `translateY(${measuredItem.start}px)` }}
                          >
                            {virtualItem.type === "heading" ? (
                              <h3
                                ref={registerHeading(group.label)}
                                id={headingId}
                                className={
                                  virtualItem.groupIndex === 0
                                    ? "sr-only"
                                    : "py-1 type-caption font-medium text-label-tertiary"
                                }
                              >
                                {group.label}
                              </h3>
                            ) : (
                              <SessionRow
                                entry={virtualItem.item.entry}
                                openOnClick={openOnClick}
                                active={active}
                                selected={virtualItem.item.key === selectedKey}
                                {...(onSelect && virtualItem.item.entry.sessionId
                                  ? {
                                      tabIndex: measuredItem.index === tabStopIndex ? 0 : -1,
                                      onSelect: () => onSelect(virtualItem.item.entry),
                                      ...(onOpenDetail
                                        ? {
                                            onOpenDetail: () =>
                                              onOpenDetail(virtualItem.item.entry),
                                          }
                                        : {}),
                                    }
                                  : {})}
                                showCost={selectedMetric === "cost"}
                                hygiene={
                                  virtualItem.item.entry.sessionId
                                    ? sessionHygieneFor(hygieneBySession, {
                                        agent: virtualItem.item.entry.agent,
                                        sessionId: virtualItem.item.entry.sessionId,
                                        wslDistro: virtualItem.item.entry.wslDistro ?? null,
                                        remoteHostId:
                                          virtualItem.item.entry.remoteHostId ?? null,
                                      })
                                    : INITIAL_SESSION_HYGIENE
                                }
                                snoozedDetectors={snoozedDetectors}
                                {...(onOpenSession && virtualItem.item.entry.sessionId
                                  ? {
                                      onOpen: () => {
                                        onMeasurementsChange?.(virtualizer.takeSnapshot())
                                        onOpenSession(virtualItem.item.entry)
                                      },
                                    }
                                  : {})}
                                {...(renderAgentIcon ? { renderAgentIcon } : {})}
                                {...(wslIcon ? { wslIcon } : {})}
                                showRepository={showRepositories}
                                {...(selectedMetric !== "cost" &&
                                !virtualItem.item.entry.remoteHostId
                                  ? {
                                      limitBadge: sessionLimitBadge(
                                        selectedMetric,
                                        virtualItem.item.entry.agent,
                                        liveUsage,
                                        virtualItem.item.entry.sessionId
                                          ? allocationBySession.get(
                                              sessionLimitAllocationKey(
                                                virtualItem.item.entry.agent,
                                                virtualItem.item.entry.sessionId,
                                                virtualItem.item.entry.wslDistro,
                                                selectedMetric === "weeklyPercent"
                                                  ? "weekly"
                                                  : "fiveHour",
                                              ),
                                            )
                                          : undefined,
                                        !!virtualItem.item.entry.totalTokens ||
                                          !!virtualItem.item.entry.cost,
                                      ),
                                    }
                                  : {})}
                              />
                            )}
                          </div>
                        )
                      })}
                    </section>
                  )
                })}
              </div>
              {continuationStatus ?? <div className="h-3" aria-hidden="true" />}
            </div>
          </SessionTooltipOwner>
        )}
      </ScrollPane>
    </section>
  )
}

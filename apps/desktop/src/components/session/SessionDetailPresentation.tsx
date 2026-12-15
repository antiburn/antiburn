import type {
  SessionDetailAction,
  SessionDetailTab as AnalyticsTab,
} from "../../lib/sessionAnalytics"
import { isMacOS } from "../../lib/platform"
import {
  snoozedDetectorIds,
  useSnoozedBurnChecks,
  visibleSessionHygieneChecks,
  visibleUnusedContextRows,
} from "../../lib/snoozedBurnChecks"
import * as DropdownMenu from "@radix-ui/react-dropdown-menu"
import {
  Check,
  ChevronLeft,
  Copy,
  FolderOpen,
  GitBranchPlus,
  GitFork,
  LoaderCircle,
  Moon,
  Trash2,
  WandSparkles,
} from "lucide-react"
import {
  useCallback,
  useRef,
  useState,
  useSyncExternalStore,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
} from "react"

import { cn } from "../../lib/cn"
import { agentDisplayName } from "../../lib/presentation/agents"
import type { SessionHygienePayload } from "../../lib/insightsIpc"
import type { CalledToolPayload } from "../../lib/sessionIpc"
import { localSessionKey, sessionIdentityKey } from "../../lib/presentation/localIdentity"
import { sessionHygieneChecks } from "../../lib/presentation/sessionHygiene"
import { unusedContextRows as unusedContextRowsFor } from "../../lib/presentation/unusedContext"
import {
  modelRunNames,
  modelRunShortPairs,
  type PresentableModelRun,
} from "../../lib/presentation/models"
import { relativeTime } from "../../lib/presentation/relativeTime"
import {
  costBreakdownRows,
  costBurnupSeries,
  costFigureLabel,
  formatCompact,
  formatCost,
  formatDuration,
  isEmptySummary,
  skillMcpUsage,
  type SkillMcpUsage,
} from "../../lib/presentation/sessionAnalysis"
import { resultComponentCost, type LocalSessionCost } from "../../lib/presentation/sessionCosts"
import { efficiencyMetrics } from "../../lib/presentation/sessionEfficiency"
import type {
  ActiveSessionsSummary,
  SessionEfficiency,
  LocalSessionRelation,
  LocalSessionRelations,
} from "../../lib/types/session"
import { useGlobalKeydown } from "../../lib/useGlobalKeydown"
import { hasDiscussionModifier, useDiscussionModifiers } from "../../lib/useDiscussionModifiers"
import "../../styles/session-detail.css"
import { Tooltip } from "../presentation/Tooltip"
import { ProjectFolderActions } from "./ProjectFolderActions"
import { TruncatedText } from "../presentation/TruncatedText"
import { WslOriginBadge } from "../presentation/WslOriginBadge"
import { CountPill } from "../ui/CountPill"
import { SegmentedControl } from "../ui/SegmentedControl"
import { Skeleton } from "../ui/Skeleton"
import { ChartKey } from "./analysis/ChartKey"
import { CalledTools } from "./analysis/CalledTools"
import { CostBreakdown } from "./analysis/CostBreakdown"
import { NativeAccountingDetails } from "./NativeAccountingDetails"
import { CostBurnupChart, type CostSeries } from "./analysis/CostBurnupChart"
import { ContextTokensChart, type ChartSeries } from "./analysis/ContextTokensChart"
import { EfficiencyBreakdown } from "./analysis/EfficiencyBreakdown"
import { HygieneBreakdown } from "./analysis/HygieneBreakdown"
import { SessionMemories } from "./analysis/SessionMemories"
import { SkillsMcpChart } from "./analysis/SkillsMcpChart"
import type { SessionMemoriesPayload } from "../../lib/memoriesIpc"
import { UnusedContext } from "./analysis/UnusedContext"
import { SessionCostBadge } from "./metrics/SessionCostBadge"
import type { AgentIconRenderer } from "./orchestration/SubagentRosterRow"
import { SubagentBadge } from "./orchestration/SubagentBadge"
import { SessionQuotaSection, type SessionQuotaOpenTarget } from "./SessionQuotaSection"
import { tokensCardModel, type TokensCostSplit } from "./tokensCard"
import type { SessionQuotaPayload } from "../../lib/ipc"

/**
 * Skeleton anti-flash timing. A fast load finishes before the delay elapses,
 * so the placeholder never renders — no jarring flash and no added latency.
 * Once it does appear it stays for at least the floor, so it cannot flicker on
 * and off in the medium window.
 */
const SKELETON_DELAY_MS = 200
const SKELETON_MIN_VISIBLE_MS = 400

/** The session this view shows. */
interface SessionDetailSubject {
  agent: string
  sessionId: string
  repo?: string
  timestamp?: string
  title?: string
  wslDistro: string | null
  remoteHostId?: string | null
  /**
   * Present when the view is showing a sub-agent rather than a session the
   * user drove themselves.
   */
  subagent?: {
    /** Title of the orchestrator that launched it, for the provenance badge. */
    parentTitle?: string
  }
}

export interface SessionDetailPresentationProps {
  /** The analysis to render; null while loading or after a failure. */
  summary: ActiveSessionsSummary | null
  /** Whether the analysis is still being produced. */
  loading: boolean
  /** The hygiene reduction for this session's stored evidence. */
  hygiene: SessionHygienePayload
  /** Whether a newer analysis is on its way while `summary` stays on screen. */
  refreshing?: boolean
  refreshFailed?: boolean
  /** Whether producing it failed. */
  error: boolean
  /** The session this view describes. */
  session: SessionDetailSubject
  /**
   * False when the engine has no adapter for this agent, which changes the
   * empty state from "nothing happened" to "we cannot read this yet".
   */
  supportsAnalysis: boolean
  /**
   * True when no published row set exists yet for this session. Changes the
   * empty state to an indexing message: the worker has not analyzed the
   * session yet, so "no analyzable messages" would be wrong.
   */
  analysisPending: boolean

  /** The cost result the breakdown describes, when one was priced. */
  cost: LocalSessionCost | null
  /** Parent/sub-agents split for an orchestration total. */
  costSplit: TokensCostSplit | null
  /** Where the spend behind `cost` went. The same subject as `cost`. */
  efficiency: SessionEfficiency | null
  /** How many sub-agents this session launched. Known before the cost is priced. */
  subagentCount: number
  /** Parent model runs followed by runs used only by sub-agents. */
  modelRuns: PresentableModelRun[]
  /** Direct fork relations resolved from local transcripts. */
  relations: LocalSessionRelations | null
  /**
   * The tools this session called, most-called first. Null when the source
   * records no tool evidence. The Tools tab falls back to this list for an
   * agent that records no startup context.
   */
  calledTools?: CalledToolPayload[] | null
  /** This session's quota contributions, for the Cost tab's Quota block. */
  sessionQuota?: SessionQuotaPayload | null
  /** Open one quota window on the Quota screen. Omitted where there is no
   *  Quota screen to open, such as the popover. */
  onOpenQuota?: (target: SessionQuotaOpenTarget) => void
  /** The memories this session read or wrote, for the Tools tab. */
  sessionMemories?: SessionMemoriesPayload | null
  /** Open one memory in the Memories view. Omitted where there is none, such
   *  as the popover. */
  onOpenMemory?: (target: { slug: string; path: string }) => void
  /** Return to the previous session when navigation history exists. */
  onBack?: (() => void) | undefined
  /** Navigate to the newer adjacent session; omit when none exists. */
  onPrev?: () => void
  /** Navigate to the older adjacent session; omit when none exists. */
  onNext?: () => void
  /** Open one sub-agent's analysis from the roster. */
  onOpenSubagent: (subagentId: string, label: string) => void
  /** From a sub-agent view, open the launching orchestrator's analysis. */
  onOpenOrchestrator: () => void
  /** Open a fork parent or child. */
  onOpenRelatedSession: (target: LocalSessionRelation, title: string) => void

  /** Delete this session's local record. */
  onDeleteSession: () => void
  /** Reveal the session's transcript on disk. Omitted hides the control. */
  onRevealSource?: () => void
  /** Copy the session's transcript path to the clipboard. Omitted hides the control. */
  onCopySourcePath?: () => Promise<void>
  /** Copy a discussion prompt built from the loaded session evidence. */
  onCopyDiscussionPrompt?: () => Promise<void>
  /** The main-window visit owns analytics for explicit detail controls. */
  onDetailAction?: ((action: SessionDetailAction) => void) | undefined
  onDetailTab?: ((tab: AnalyticsTab) => void) | undefined
  projectFolder?: { path: string; onOpen: () => Promise<void>; onCopy: () => Promise<void> }
  renderAgentIcon: AgentIconRenderer
  /** Remove the popover surface when a host supplies the surrounding pane. */
  embedded?: boolean
  active?: boolean
}

/* -------------------------------------------------------------------------
 * Internal pieces
 * ---------------------------------------------------------------------- */

function RelationControl({
  relations,
  onOpen,
  onDetailAction,
}: {
  relations: LocalSessionRelations
  onDetailAction?: ((action: SessionDetailAction) => void) | undefined
  onOpen: (target: LocalSessionRelation, title: string) => void
}) {
  const titleFor = (target: LocalSessionRelation) => {
    if (target.title) return target.title
    return `Session ${target.identity.sessionId.slice(0, 7)}`
  }
  const { parent, children } = relations
  const soleChild = children.length === 1 ? children[0] : undefined

  return (
    <div className="flex shrink-0 items-center gap-0.5">
      {parent && parent.available && (
        <Tooltip label={`Open parent: ${titleFor(parent)}`}>
          <button
            type="button"
            onClick={() => {
              onDetailAction?.("open_parent")
              onOpen(parent, titleFor(parent))
            }}
            className="rounded-control p-1 text-label-tertiary hover:bg-surface-tertiary hover:text-label-secondary"
            aria-label="Open fork parent"
          >
            <GitFork size={14} aria-hidden="true" />
          </button>
        </Tooltip>
      )}
      {parent && !parent.available && (
        <Tooltip label="Parent transcript is no longer on this machine">
          <span
            className="p-1 text-label-tertiary opacity-40"
            aria-label="Fork parent is unavailable locally"
          >
            <GitFork size={14} aria-hidden="true" />
          </span>
        </Tooltip>
      )}

      {soleChild && soleChild.available && (
        <Tooltip label={`Open fork: ${titleFor(soleChild)}`}>
          <button
            type="button"
            onClick={() => {
              onDetailAction?.("open_child")
              onOpen(soleChild, titleFor(soleChild))
            }}
            className="rounded-control p-1 text-label-tertiary hover:bg-surface-tertiary hover:text-label-secondary"
            aria-label="Open forked child"
          >
            <GitBranchPlus size={14} aria-hidden="true" />
          </button>
        </Tooltip>
      )}

      {children.length > 0 && !(soleChild && soleChild.available) && (
        <DropdownMenu.Root
          onOpenChange={(open) => {
            if (open) onDetailAction?.("fork_menu_opened")
          }}
        >
          <DropdownMenu.Trigger asChild>
            <button
              type="button"
              className="inline-flex items-center gap-0.5 rounded-control px-1 py-0.5 type-caption text-label-tertiary hover:bg-surface-tertiary hover:text-label-secondary"
              aria-label={`Show ${children.length} direct forks`}
            >
              <GitBranchPlus size={14} aria-hidden="true" />
              {children.length}
            </button>
          </DropdownMenu.Trigger>
          <DropdownMenu.Portal>
            <DropdownMenu.Content
              className="ui-menu w-[250px]"
              side="bottom"
              align="end"
              sideOffset={4}
              collisionPadding={8}
            >
              <div className="px-2 py-1 type-caption text-label-tertiary">Direct forks</div>
              {children.map((child) => {
                const title = titleFor(child)
                return (
                  <DropdownMenu.Item
                    key={sessionIdentityKey(child.identity)}
                    className="ui-menu-item truncate"
                    disabled={!child.available}
                    onSelect={() => {
                      if (!child.available) return
                      onDetailAction?.("open_child")
                      onOpen(child, title)
                    }}
                  >
                    {title}
                    {!child.available && (
                      <span className="ml-auto pl-2 text-label-tertiary">unavailable</span>
                    )}
                  </DropdownMenu.Item>
                )
              })}
            </DropdownMenu.Content>
          </DropdownMenu.Portal>
        </DropdownMenu.Root>
      )}
    </div>
  )
}

const COPY_PATH_TICK_MS = 2_000

function CopySourcePathAction({
  sessionKey,
  onCopy,
  onCopyPrompt,
  modified,
}: {
  sessionKey: string
  onCopy: () => Promise<void>
  onCopyPrompt: (() => Promise<void>) | undefined
  modified: boolean
}) {
  const [feedback, setFeedback] = useState({ key: sessionKey, copied: false, prompt: false })
  // The callback ref prevents late results from updating an unmounted control.
  const liveKey = useRef("")
  const writing = useRef(false)
  // One macOS Control gesture can deliver both events, even after the clipboard promise settles.
  const controlActivation = useRef<"click" | "contextmenu" | null>(null)
  const tickTimeout = useRef<ReturnType<typeof setTimeout> | null>(null)
  if (feedback.key !== sessionKey)
    setFeedback({ key: sessionKey, copied: false, prompt: false })

  const bindKey = useCallback(
    (node: HTMLSpanElement | null) => {
      if (node) liveKey.current = sessionKey
      else {
        liveKey.current = ""
        if (tickTimeout.current) {
          clearTimeout(tickTimeout.current)
          tickTimeout.current = null
        }
      }
    },
    [sessionKey],
  )

  const clearTick = () => {
    if (tickTimeout.current) {
      clearTimeout(tickTimeout.current)
      tickTimeout.current = null
    }
  }

  const copy = async (prompt: boolean) => {
    if (writing.current) return
    const startedKey = sessionKey
    writing.current = true
    try {
      await (prompt && onCopyPrompt ? onCopyPrompt() : onCopy())
      if (liveKey.current !== startedKey) return
      clearTick()
      setFeedback({ key: startedKey, copied: true, prompt })
      tickTimeout.current = setTimeout(() => {
        tickTimeout.current = null
        if (liveKey.current !== startedKey) return
        setFeedback((value) => (value.key === startedKey ? { ...value, copied: false } : value))
      }, COPY_PATH_TICK_MS)
    } catch {
      if (liveKey.current !== startedKey) return
      clearTick()
      setFeedback({ key: startedKey, copied: false, prompt: false })
    } finally {
      writing.current = false
    }
  }

  const copied = feedback.key === sessionKey && feedback.copied
  const label = modified ? "Copy prompt to discuss session with agent" : "Copy path"
  return (
    <span ref={bindKey} className="inline-flex">
      <Tooltip label={copied ? "Copied" : label}>
        <button
          type="button"
          onMouseDown={() => {
            controlActivation.current = null
          }}
          onKeyDown={() => {
            controlActivation.current = null
          }}
          onClick={(event) => {
            if (controlActivation.current === "contextmenu") {
              controlActivation.current = null
              return
            }
            controlActivation.current =
              isMacOS() && event.ctrlKey && onCopyPrompt ? "click" : null
            void copy(!!onCopyPrompt && hasDiscussionModifier(event))
          }}
          onContextMenu={(event) => {
            if (!isMacOS() || !event.ctrlKey || !onCopyPrompt) return
            event.preventDefault()
            if (controlActivation.current === "click") {
              controlActivation.current = null
              return
            }
            controlActivation.current = "contextmenu"
            void copy(true)
          }}
          aria-label={label}
          className="rounded-control p-1 text-label-tertiary hover:bg-surface-tertiary hover:text-label-secondary"
        >
          {copied ? (
            <Check
              size={14}
              className="text-token-in"
              data-testid="copy-path-tick"
              aria-hidden="true"
            />
          ) : modified ? (
            <WandSparkles size={14} aria-hidden="true" />
          ) : (
            <Copy size={14} aria-hidden="true" />
          )}
          <span role="status" className="sr-only">
            {copied ? (feedback.prompt ? "Prompt copied" : "Path copied") : ""}
          </span>
        </button>
      </Tooltip>
    </span>
  )
}

/** The toolbar holds the host actions. */
function HostActions({
  sessionKey,
  relations,
  refreshing = false,
  onOpenRelatedSession,
  onDetailAction,
  onRevealSource,
  onCopySourcePath,
  onCopyDiscussionPrompt,
  onDeleteSession,
  modified,
  className,
}: {
  sessionKey: string
  relations: LocalSessionRelations | null
  refreshing?: boolean
  onDetailAction?: ((action: SessionDetailAction) => void) | undefined
  onOpenRelatedSession: (target: LocalSessionRelation, title: string) => void
  onRevealSource: (() => void) | undefined
  onCopySourcePath: (() => Promise<void>) | undefined
  onCopyDiscussionPrompt: (() => Promise<void>) | undefined
  onDeleteSession: () => void
  modified: boolean
  className?: string
}) {
  const hasRelations = !!relations && (!!relations.parent || relations.children.length > 0)
  return (
    <div className={cn("flex shrink-0 items-center gap-1", className)}>
      {refreshing && <RefreshingIndicator />}
      {hasRelations && relations && (
        <RelationControl
          relations={relations}
          onOpen={onOpenRelatedSession}
          onDetailAction={onDetailAction}
        />
      )}
      <Tooltip label="Delete this session">
        <button
          type="button"
          onClick={onDeleteSession}
          aria-label="Delete this session"
          className="rounded-control p-1 text-label-tertiary hover:bg-surface-tertiary hover:text-system-red-text"
        >
          <Trash2 size={14} aria-hidden="true" />
        </button>
      </Tooltip>
      {onRevealSource && (
        <Tooltip label="Reveal in file manager">
          <button
            type="button"
            onClick={onRevealSource}
            aria-label="Reveal in file manager"
            className="rounded-control p-1 text-label-tertiary hover:bg-surface-tertiary hover:text-label-secondary"
          >
            <FolderOpen size={14} aria-hidden="true" />
          </button>
        </Tooltip>
      )}
      {onCopySourcePath && (
        <CopySourcePathAction
          key={sessionKey}
          sessionKey={sessionKey}
          onCopy={onCopySourcePath}
          onCopyPrompt={onCopyDiscussionPrompt}
          modified={modified}
        />
      )}
    </div>
  )
}

/** The quiet spinner that says a newer analysis is on its way. */
function RefreshingIndicator() {
  return (
    <span role="status" className="inline-flex shrink-0 items-center text-label-tertiary">
      <LoaderCircle size={12} strokeWidth={2} aria-hidden="true" className="animate-spin" />
      <span className="sr-only">Refreshing session analysis</span>
    </span>
  )
}

/** The three views of one session's analysis. */
type SessionDetailTab = "overview" | "cost" | "tools"

const DETAIL_TABS: ReadonlyArray<{ value: SessionDetailTab; label: string }> = [
  { value: "overview", label: "Context" },
  { value: "cost", label: "Cost" },
  { value: "tools", label: "Tools" },
]

/** The name of one block inside a tab that holds more than one block. */
function TabSectionHeading({ children }: { children: string }) {
  return <h3 className="sr-only">{children}</h3>
}

/**
 * The swatch each key entry carries. Each series repeats the color its own
 * chart layer takes when it lights, so the grid reads as the chart's key.
 */
const SERIES_SWATCH_CLASS: Record<ChartSeries, string> = {
  context: "bg-context-stroke",
  in: "bg-token-in",
  out: "bg-token-out",
  rehydration: "bg-mark-rehydration",
  routingMiss: "bg-mark-routing-miss",
  compaction: "bg-mark-compaction",
}

/** The swatch each Cost-tab key entry carries, in the burnup chart's own colors. */
const COST_SERIES_SWATCH_CLASS: Record<CostSeries, string> = {
  input: "bg-token-in",
  output: "bg-token-out",
  cacheRead: "bg-cost-cache-read",
  cacheWrite: "bg-cost-cache-write",
  rehydration: "bg-mark-rehydration",
  compaction: "bg-mark-compaction",
  subagentLaunch: "bg-token-subagent",
}

/* The wasted-token figure turns red only when the waste is a large share of
   the startup context and large in absolute terms. Each test alone reports
   the wrong sessions: a big context wastes a small share of a large number,
   and a small context wastes a large share of a small one. */
const WASTED_RED_SHARE = 0.5
const WASTED_RED_TOKENS = 10_000

/** The ink for the wasted-token figure: a warning orange, or red when it is worse. */
function wastedTokensInk({ wastedTokens, totalTokens }: SkillMcpUsage): string {
  const share = totalTokens > 0 ? wastedTokens / totalTokens : 0
  const severe = share >= WASTED_RED_SHARE && wastedTokens >= WASTED_RED_TOKENS
  return severe ? "text-system-red-text" : "text-waste-warn"
}

/** Placeholder block matching a tab panel's content spacing. */
function SkeletonCardShell({ children }: { children: ReactNode }) {
  return (
    <div className="mx-4 mb-4">
      <Skeleton className="mb-3 h-3.5 w-24" />
      {children}
    </div>
  )
}

/**
 * Structural placeholder for the first load. Mirrors the real header and card
 * layout, so the wait reads as progress with minimal layout shift. The circles
 * are plain spans rather than `Skeleton` so their round radius is not subject
 * to the primitive's own.
 */
function SessionDetailSkeleton() {
  return (
    <div aria-hidden data-testid="session-analysis-skeleton">
      <div className="flex items-start gap-3 px-4 pb-3">
        <Skeleton className="mt-0.5 h-5 w-5 shrink-0" />
        <div className="min-w-0 flex-1 space-y-2">
          <Skeleton className="h-4 w-40" />
          <Skeleton className="h-3 w-28" />
        </div>
      </div>

      <SkeletonCardShell>
        <Skeleton className="h-28 w-full rounded-control" />
      </SkeletonCardShell>
      <SkeletonCardShell>
        <Skeleton className="h-28 w-full rounded-control" />
      </SkeletonCardShell>

      <SkeletonCardShell>
        <div className="flex items-center gap-4">
          <span className="block h-24 w-24 shrink-0 animate-pulse rounded-full bg-surface-tertiary" />
          <div className="grid flex-1 grid-cols-2 gap-x-3 gap-y-2">
            {[0, 1, 2, 3].map((i) => (
              <Skeleton key={i} className="h-3 w-full" />
            ))}
          </div>
        </div>
      </SkeletonCardShell>
    </div>
  )
}

/**
 * Per-instance timer/timestamp bookkeeping behind {@link useSkeletonVisible}.
 * Held once per component instance (via `useState`) rather than recreated
 * each render, so `shownAt` survives the resubscribes that happen every time
 * `loading` flips: the anti-flash delay and the minimum-visible floor both
 * depend on remembering *when* the skeleton last appeared, not just whether a
 * transition is currently in flight.
 */
class SkeletonGate {
  visible = false
  private shownAt: number | null = null
  private notify: (() => void) | null = null

  getSnapshot = (): boolean => this.visible

  /**
   * `useSyncExternalStore`'s `subscribe`, closed over the `loading` value it
   * was built for. Called fresh whenever `loading` changes (that is the
   * deliberate keyed resubscription — see useExternalSubscription.ts), so
   * each call is exactly one loading/not-loading transition.
   */
  subscribe =
    (loading: boolean) =>
    (onChange: () => void): (() => void) => {
      this.notify = onChange
      let timer: ReturnType<typeof setTimeout> | null = null

      if (loading) {
        timer = setTimeout(() => {
          timer = null
          this.shownAt = Date.now()
          this.setVisible(true)
        }, SKELETON_DELAY_MS)
      } else if (this.shownAt != null) {
        // Loading finished while the skeleton was up: hold it for the rest of
        // its minimum-visible window.
        const remaining = SKELETON_MIN_VISIBLE_MS - (Date.now() - this.shownAt)
        this.shownAt = null
        if (remaining > 0) {
          timer = setTimeout(() => {
            timer = null
            this.setVisible(false)
          }, remaining)
        } else {
          this.setVisible(false)
        }
      } else {
        // It never showed, so there is nothing to hold.
        this.setVisible(false)
      }

      return () => {
        if (timer != null) clearTimeout(timer)
        this.notify = null
      }
    }

  private setVisible(value: boolean): void {
    if (this.visible === value) return
    this.visible = value
    this.notify?.()
  }
}

/**
 * Gate the skeleton on time, not just on `loading`, to kill the flash on fast
 * loads. Returns true only once loading has persisted past the delay; once
 * shown it stays true for the minimum-visible window, so a quick finish cannot
 * flicker it. A load that resolves within the delay never flips it at all.
 */
function useSkeletonVisible(loading: boolean): boolean {
  const [gate] = useState(() => new SkeletonGate())
  const subscribe = useCallback(
    (onChange: () => void) => gate.subscribe(loading)(onChange),
    [gate, loading],
  )
  return useSyncExternalStore(subscribe, gate.getSnapshot, gate.getSnapshot)
}

/* -------------------------------------------------------------------------
 * The view
 * ---------------------------------------------------------------------- */

/**
 * The Session Detail surface shows one session's tokens, context, and tools.
 *
 * Entirely prop-driven. Every value arrives as data and every action as a
 * callback, so this file has no notion of where an analysis comes from, when
 * it refreshes, or what a host can do with a session. That is what makes the
 * whole surface renderable — and testable — from a literal.
 */
export function SessionDetailPresentation({
  summary,
  loading,
  hygiene,
  refreshing = false,
  refreshFailed = false,
  error,
  session,
  supportsAnalysis,
  analysisPending,
  cost,
  costSplit,
  efficiency,
  subagentCount,
  modelRuns,
  relations,
  calledTools = null,
  sessionQuota = null,
  onOpenQuota,
  sessionMemories = null,
  onOpenMemory,
  onBack,
  onPrev,
  onNext,
  onOpenSubagent,
  onOpenOrchestrator,
  onOpenRelatedSession,
  onDeleteSession,
  onRevealSource,
  onCopySourcePath,
  onCopyDiscussionPrompt,
  renderAgentIcon,
  projectFolder,
  onDetailAction,
  onDetailTab,
  embedded = false,
  active = true,
}: SessionDetailPresentationProps) {
  const subagent = session.subagent
  const { bindModifiers, modified } = useDiscussionModifiers(
    active && !!onCopyDiscussionPrompt,
    localSessionKey(session.agent, session.sessionId, session.wslDistro, session.remoteHostId),
  )
  const [tab, setTab] = useState<SessionDetailTab>("overview")
  // Which chart layer the key points at. The pointer sets it and the pointer
  // clears it; a click pins a layer, which holds when the pointer leaves.
  const [hovered, setHovered] = useState<ChartSeries | null>(null)
  const [pinned, setPinned] = useState<ChartSeries | null>(null)
  const highlight = hovered ?? pinned
  const togglePin = useCallback(
    (series: ChartSeries) => setPinned((current) => (current === series ? null : series)),
    [],
  )
  // The Cost tab's burnup chart keeps its own hover/pin state, so pinning a
  // layer there cannot leak onto the Context tab's chart, or back.
  const [costHovered, setCostHovered] = useState<CostSeries | null>(null)
  const [costPinned, setCostPinned] = useState<CostSeries | null>(null)
  const costHighlight = costHovered ?? costPinned
  const toggleCostPin = useCallback(
    (series: CostSeries) => setCostPinned((current) => (current === series ? null : series)),
    [],
  )
  const modelPairs = modelRunShortPairs(modelRuns)
  const firstModel = modelPairs[0]
  const snoozes = useSnoozedBurnChecks()
  const snoozedDetectors = snoozedDetectorIds(snoozes.records)
  const costHygieneChecks =
    snoozes.status === "ready"
      ? visibleSessionHygieneChecks(sessionHygieneChecks(hygiene), snoozedDetectors)
      : []
  const hasAssessedHygieneChecks = costHygieneChecks.some(
    (check) => check.status !== "notAssessed",
  )
  const unusedContextRows =
    snoozes.status === "ready"
      ? visibleUnusedContextRows(unusedContextRowsFor(hygiene), snoozedDetectors)
      : []

  const handleAdjacentKey = (event: KeyboardEvent | ReactKeyboardEvent<HTMLDivElement>) => {
    if (!active || event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey)
      return
    const target = event.target as HTMLElement | null
    if (
      target &&
      (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.isContentEditable)
    ) {
      return
    }
    if (event.key === "ArrowLeft" && onPrev) {
      event.preventDefault()
      onPrev()
    } else if (event.key === "ArrowRight" && onNext) {
      event.preventDefault()
      onNext()
    }
  }

  // The popover owns global shortcuts. Embedded hosts scope them to this pane.
  useGlobalKeydown(!embedded && active, handleAdjacentKey)

  const showSkeleton = useSkeletonVisible(active && loading && supportsAnalysis)
  // The settled gate the real content, error, and empty states all key off:
  // true only once loading is done *and* the skeleton's minimum-visible
  // window, if any, has elapsed.
  const ready = !loading && !showSkeleton

  const empty = !summary || isEmptySummary(summary)
  const showEmptyState = ready && !error && empty

  const costSubagentCount = subagentCount || (costSplit?.subagentCount ?? 0)
  const hasCostSubagents = !subagent && costSubagentCount > 0
  const costBadge = cost
    ? {
        totalUsd: cost.totalCostUsd,
        figureLabel: costFigureLabel(cost.isActive),
        models: modelRunNames(modelRuns),
        breakdownRows: costBreakdownRows(resultComponentCost(cost)),
      }
    : null

  const efficiencyCard = efficiency ? efficiencyMetrics(efficiency, session.agent) : null

  const firstSession = summary?.sessions[0]
  const toolsUsage = firstSession?.initialContext
    ? skillMcpUsage(firstSession.initialContext)
    : null

  const tokensCard = summary
    ? tokensCardModel({
        costScope: cost?.subject.scope ?? null,
        selectedCost: cost,
        selectedParentCost: costSplit?.parent ?? null,
        selectedSubagentsCost: costSplit?.subagents ?? null,
        hasCostSubagents,
        costSubagentCount,
        members: costSplit?.members ?? [],
        sessionStartedAtEpoch: costSplit?.sessionStartedAtEpoch ?? null,
        summaryCostTotalUsd: summary.costTotalUsd ?? null,
        tokensInTotal: summary.tokensInTotal,
        tokensOutTotal: summary.tokensOutTotal,
        compactionCount: summary.compactionCount ?? 0,
        cacheRehydrationCount: summary.cacheRehydrationCount ?? 0,
        // Only `SessionMetrics` carries this count, not the aggregate
        // summary, so it comes from the first (and, for this view, only)
        // session rather than from `summary` itself.
        cacheRoutingMissCount: firstSession?.cacheRoutingMissCount ?? 0,
      })
    : null
  // The context area is the chart's main shape, so the key names it first.
  // Its figure is the peak in tokens.
  const chartKeyStats =
    summary && tokensCard
      ? [
          {
            label: "Context",
            value: formatCompact(summary.peakContextTokens),
            series: "context" as const,
          },
          ...tokensCard.stats,
        ]
      : []

  const costBurnupTotal = summary ? costBurnupSeries(summary.buckets) : []
  // The four dollar figures reuse the cost card's own rows so the two can
  // never disagree by a cent after rounding. "—" shows only when the card
  // itself has no priced figure to show.
  const [costInputRow, costOutputRow, costCacheReadRow, costCacheWriteRow] =
    costBadge?.breakdownRows ?? []
  const costMoney = (row: { usd: number } | undefined) =>
    costBadge ? formatCost(row?.usd ?? 0) : "—"
  const costKeyStats: ReadonlyArray<{ label: string; value: string; series?: CostSeries }> =
    summary
      ? [
          { label: "Input", value: costMoney(costInputRow), series: "input" },
          {
            label: "Output",
            value: costMoney(costOutputRow),
            series: "output",
          },
          {
            label: "Cache write",
            value: costMoney(costCacheWriteRow),
            series: "cacheWrite",
          },
          {
            label: "Cache read",
            value: costMoney(costCacheReadRow),
            series: "cacheRead",
          },
          {
            label: "Compactions",
            value: String(costBurnupTotal.filter((point) => point.isCompactionBoundary).length),
            series: "compaction",
          },
          {
            label: "Rehydrations",
            value: String(costBurnupTotal.filter((point) => point.isCacheRehydration).length),
            series: "rehydration",
          },
          {
            label: "Sub-agents launched",
            value: String(
              costBurnupTotal.reduce((sum, point) => sum + point.subagentLaunches, 0),
            ),
            series: "subagentLaunch",
          },
        ]
      : []

  const heroTitle = relations?.title?.trim() || session.title?.trim() || "Session"
  const hostActions = (
    <HostActions
      sessionKey={localSessionKey(
        session.agent,
        session.sessionId,
        session.wslDistro,
        session.remoteHostId,
      )}
      relations={relations}
      refreshing={refreshing}
      onOpenRelatedSession={onOpenRelatedSession}
      onDetailAction={onDetailAction}
      onRevealSource={onRevealSource}
      onCopySourcePath={onCopySourcePath}
      onCopyDiscussionPrompt={onCopyDiscussionPrompt}
      onDeleteSession={onDeleteSession}
      modified={modified}
      className="session-detail-actions rounded-full bg-surface-card p-1"
    />
  )

  const sessionSummary = (
    <div
      className="flex min-w-0 flex-col gap-y-0.5 session-detail-summary flex-1 basis-48 type-body"
      aria-label="Session summary"
    >
      {(session.repo || session.wslDistro || projectFolder) && (
        <div className="flex min-w-0 items-center gap-1.5 type-caption text-label-tertiary">
          {session.repo && (
            <Tooltip label={session.repo}>
              <span className="truncate font-mono">{session.repo}</span>
            </Tooltip>
          )}
          {active && projectFolder && (
            <ProjectFolderActions
              key={`${localSessionKey(
                session.agent,
                session.sessionId,
                session.wslDistro,
                session.remoteHostId,
              )}:${projectFolder.path}`}
              {...projectFolder}
            />
          )}
          <WslOriginBadge distro={session.wslDistro} />
        </div>
      )}

      <h2
        data-view-heading
        tabIndex={-1}
        className="flex min-w-0 items-start gap-x-3 type-headline outline-none"
      >
        <TruncatedText
          className="min-w-0 flex-1 font-semibold text-label break-words"
          text={heroTitle}
          lines={1}
        />
      </h2>

      <div className="flex min-w-0 flex-wrap items-baseline gap-x-1.5 type-caption text-label-secondary">
        {summary && (
          <>
            <Tooltip label={`Active time (${formatDuration(summary.avgDurationSecs)} overall)`}>
              <span className="tabular-nums">
                {formatDuration(summary.avgActiveSecs)} active
              </span>
            </Tooltip>
            {session.timestamp && (
              <>
                <span aria-hidden="true" className="text-label-tertiary">
                  ·
                </span>
                <time dateTime={session.timestamp}>{relativeTime(session.timestamp)}</time>
              </>
            )}
          </>
        )}
        {firstModel && (
          <>
            {summary && (
              <span aria-hidden="true" className="text-label-tertiary">
                ·
              </span>
            )}
            <Tooltip label={modelRunNames(modelRuns).join(" · ")}>
              <span
                role="group"
                tabIndex={0}
                aria-label={`Models: ${modelRunNames(modelRuns).join(", ")}`}
                className="inline-flex min-w-0 items-baseline gap-x-1.5 text-label-tertiary"
              >
                <span className="min-w-0 truncate">
                  <span className="font-semibold! text-label-secondary">
                    {firstModel.model}
                  </span>
                  {firstModel.thinkingMode && <span> {firstModel.thinkingMode}</span>}
                </span>
                {modelPairs.length > 1 && (
                  <CountPill
                    count={modelPairs.length - 1}
                    prefix="+"
                    data-additional-model-count=""
                  />
                )}
              </span>
            </Tooltip>
          </>
        )}
      </div>
    </div>
  )

  const compositionSection = efficiencyCard && (
    <div>
      <TabSectionHeading>Cost composition</TabSectionHeading>
      <EfficiencyBreakdown metrics={efficiencyCard} section="composition" />
    </div>
  )

  const costSection = (
    <section className="shrink-0">
      <TabSectionHeading>Cost</TabSectionHeading>
      {cost && tokensCard ? (
        <CostBreakdown
          cost={cost}
          split={tokensCard.split}
          onOpenSubagent={(id, label) => {
            onDetailAction?.("open_subagent")
            onOpenSubagent(id, label)
          }}
        />
      ) : (
        <p className="type-callout text-label-tertiary">
          {summary?.sessions[0]?.accounting
            ? "A catalog cost estimate is unavailable for this session."
            : "No cost has been recorded for this session."}
        </p>
      )}
    </section>
  )

  const efficiencySection = efficiencyCard && (
    <section className="mt-auto shrink-0">
      <TabSectionHeading>Efficiency</TabSectionHeading>
      <EfficiencyBreakdown metrics={efficiencyCard} section="cost" />
    </section>
  )

  const quotaSection = onOpenQuota && (
    <div className="shrink-0">
      <SessionQuotaSection
        sessionQuota={sessionQuota}
        onOpenQuota={onOpenQuota}
        onExpand={() => onDetailAction?.("limits_expanded")}
      />
    </div>
  )

  return (
    <div
      ref={(node) => {
        if (embedded && node && document.activeElement === node.closest("[data-detail-pane]"))
          node.focus()
      }}
      data-detail-focus-target={embedded ? "" : undefined}
      data-session-detail-region
      tabIndex={embedded ? -1 : undefined}
      onKeyDown={embedded ? handleAdjacentKey : undefined}
      className={cn(
        "flex h-full flex-col overflow-hidden text-label select-none",
        !embedded && "bg-surface",
        "session-detail-wide type-body",
      )}
    >
      <div
        ref={bindModifiers}
        className="session-detail-toolbar flex shrink-0 flex-wrap items-center gap-4 border-b border-separator bg-surface/80 px-10 py-3"
      >
        {onBack && (
          <button
            type="button"
            onClick={onBack}
            aria-label="Back"
            className="inline-flex h-6 shrink-0 items-center rounded-control px-1 text-label hover:bg-surface-hover"
          >
            <ChevronLeft size={14} aria-hidden="true" />
          </button>
        )}
        {sessionSummary}
        {hostActions}
      </div>

      <div key={sessionIdentityKey(session)} className="relative flex min-h-0 flex-1 flex-col">
        {ready && !error && refreshFailed && (
          <p role="status" className="type-callout text-system-orange px-10 py-3">
            Refresh failed. Showing the last saved analysis.
          </p>
        )}
        {(showSkeleton || (ready && (error || empty))) && (
          <div className="min-h-0 flex-1 overflow-y-auto py-3">
            {showSkeleton && <SessionDetailSkeleton />}
            {ready && error && (
              <p className="type-callout text-system-orange px-10 pb-10">
                Couldn't read this session.
              </p>
            )}

            {showEmptyState && (
              <div className="flex flex-col items-center justify-center px-8 py-12 text-center">
                <Moon size={28} aria-hidden="true" className="mb-3 text-label-tertiary" />
                {analysisPending ? (
                  <>
                    <p className="type-body text-label">Analyzing this session…</p>
                    <p className="mt-1 type-callout text-label-tertiary">
                      Indexing is in progress. This view updates on its own once it finishes.
                    </p>
                  </>
                ) : !supportsAnalysis ? (
                  <p className="type-body text-label">
                    Session analysis for {agentDisplayName(session.agent)} sessions isn&apos;t
                    available yet
                  </p>
                ) : (
                  <>
                    <p className="type-body text-label">No session analysis available</p>
                    <p className="mt-1 type-callout text-label-tertiary">
                      {relations?.parent
                        ? "This fork has no analyzable child activity yet."
                        : "This session has no analyzable messages in its local transcript."}
                    </p>
                  </>
                )}
                {costBadge && (
                  <div className="mt-3">
                    <SessionCostBadge {...costBadge} />
                  </div>
                )}
              </div>
            )}
          </div>
        )}

        {ready && !error && !empty && summary && (
          <>
            {subagent && (
              <SubagentBadge
                parentAgent={session.agent}
                {...(subagent.parentTitle ? { parentTitle: subagent.parentTitle } : {})}
                onOpenOrchestrator={() => {
                  onDetailAction?.("open_orchestrator")
                  onOpenOrchestrator()
                }}
                renderAgentIcon={renderAgentIcon}
              />
            )}

            <div
              id="session-detail-tabs-panel"
              role="tabpanel"
              aria-labelledby={`session-detail-tabs-${tab}`}
              className="min-h-0 flex-1 overflow-y-auto py-4 px-10 pb-20"
            >
              {/* The chart fills the remaining space around its fixed summaries. */}
              {tab === "overview" && tokensCard && (
                <div className="flex h-full flex-col gap-y-5">
                  <TabSectionHeading>Context over time</TabSectionHeading>
                  <div className="min-h-48 flex-1">
                    <ContextTokensChart
                      buckets={summary.buckets}
                      contextWindow={summary.contextAvailable ? summary.contextWindow : null}
                      activeSecs={summary.avgActiveSecs}
                      highlight={highlight}
                    />
                  </div>
                  <ChartKey
                    stats={chartKeyStats}
                    pinned={pinned}
                    onHighlight={setHovered}
                    onPin={togglePin}
                    swatchClass={SERIES_SWATCH_CLASS}
                  />
                  {compositionSection}
                </div>
              )}

              {tab === "cost" && (
                <div className="session-detail-cost flex min-h-full flex-col gap-6">
                  {costSection}
                  <NativeAccountingDetails
                    accounting={summary.sessions[0]?.accounting}
                    modelRuns={modelRuns}
                    tokenReconciliation={summary.sessions[0]?.tokenReconciliation}
                    costReconciliation={summary.sessions[0]?.costReconciliation}
                  />
                  <section className="flex min-h-48 flex-1 flex-col gap-y-5">
                    <TabSectionHeading>Cost over time</TabSectionHeading>
                    {/* The column has a minimum height, not a fixed one, so the
                        chart's percentage height cannot resolve against the
                        wrapper. The absolute inner box gives it a definite
                        height and keeps the key tight under the time axis. */}
                    <div className="relative min-h-48 flex-1">
                      <div className="absolute inset-0">
                        <CostBurnupChart
                          buckets={summary.buckets}
                          activeSecs={summary.avgActiveSecs}
                          highlight={costHighlight}
                        />
                      </div>
                    </div>
                    <ChartKey
                      stats={costKeyStats}
                      pinned={costPinned}
                      onHighlight={setCostHovered}
                      onPin={(series) => {
                        if (series !== costPinned) onDetailAction?.("pin_cost_series")
                        toggleCostPin(series)
                      }}
                      swatchClass={COST_SERIES_SWATCH_CLASS}
                    />
                  </section>

                  {hasAssessedHygieneChecks && (
                    <section className="shrink-0">
                      <TabSectionHeading>Checks</TabSectionHeading>
                      <HygieneBreakdown
                        checks={costHygieneChecks}
                        collapsePassing={false}
                        inlineGuidance
                      />
                    </section>
                  )}

                  {snoozes.status === "error" && (
                    <section className="shrink-0">
                      <TabSectionHeading>Checks</TabSectionHeading>
                      <p role="status" className="type-callout text-label-secondary">
                        Session checks are unavailable.
                      </p>
                    </section>
                  )}

                  {unusedContextRows.length > 0 && (
                    <section className="shrink-0">
                      <TabSectionHeading>
                        Unused skills, MCP servers, and built-in tools
                      </TabSectionHeading>
                      <UnusedContext
                        rows={unusedContextRows}
                        sessionTotalUsd={cost?.totalCostUsd ?? null}
                      />
                    </section>
                  )}

                  {quotaSection}
                  {efficiencySection}
                </div>
              )}

              {tab === "tools" && (
                <div className="flex flex-col gap-y-4">
                  {firstSession?.initialContext &&
                  (firstSession.initialContext.sources.length > 0 || !calledTools?.length) ? (
                    <>
                      {/* The wasted tokens are the finding of this tab, so they
                          head the table they summarize. The figure has no
                          ceiling, so it is a headline and not a meter. */}
                      {toolsUsage != null && toolsUsage.wastedTokens > 0 && (
                        <p className="flex items-center gap-x-4 my-2 py-3">
                          <span
                            data-testid="tools-wasted-figure"
                            className={cn(
                              "font-semibold! tabular-nums type-display",
                              wastedTokensInk(toolsUsage),
                            )}
                          >
                            {formatCompact(toolsUsage.wastedTokens)}
                          </span>
                          <span className="flex flex-col type-callout leading-tight">
                            <span className="font-semibold text-label">tokens burned</span>
                            <span className="text-label-secondary">
                              by items loaded but never called in this session
                            </span>
                          </span>
                        </p>
                      )}
                      <SkillsMcpChart breakdown={firstSession.initialContext} columns={2} />
                    </>
                  ) : calledTools != null && calledTools.length > 0 ? (
                    <CalledTools tools={calledTools} />
                  ) : (
                    <p className="type-callout text-label-tertiary">
                      No startup context has been recorded for this session.
                    </p>
                  )}
                  <SessionMemories
                    sessionMemories={sessionMemories}
                    onOpenMemory={onOpenMemory}
                  />
                </div>
              )}
            </div>

            {/* The wide pane floats its section picker over the bottom of the
                content, in reach of the reading it switches, instead of in
                the toolbar beside the title. The wrapper lets pointer events
                through to the content on either side of the pill. */}
            <div className="pointer-events-none absolute inset-x-0 bottom-0 flex justify-center pb-6">
              <SegmentedControl
                className="ui-segmented-solid session-detail-tabs session-detail-floating-tabs pointer-events-auto type-callout shrink-0 rounded-full! bg-surface/80! shadow-raised [&_button]:rounded-full!"
                options={DETAIL_TABS}
                value={tab}
                onChange={(next) => {
                  if (next === tab) return
                  onDetailTab?.(next === "overview" ? "context" : next)
                  setTab(next)
                }}
                ariaLabel="Session detail sections"
                semantics="tabs"
                variant="native-tabs"
                equalWidth={false}
                idPrefix="session-detail-tabs"
              />
            </div>
          </>
        )}
      </div>
    </div>
  )
}

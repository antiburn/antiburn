import {
  sessionCheckBadge,
  type SessionContext,
  type SessionDetailAction,
  type SessionDetailTab,
} from "../../lib/sessionAnalytics"
import { environmentKey } from "../../lib/presentation/localIdentity"
import { confirm } from "@tauri-apps/plugin-dialog"
import { useCallback } from "react"

import { SessionDetailPresentation } from "../../components/session/SessionDetailPresentation"
import type { SessionMemoriesPayload } from "../../lib/memoriesIpc"
import type { SessionQuotaOpenTarget } from "../../components/session/SessionQuotaSection"
import type { TokensCostSplit } from "../../components/session/tokensCard"
import { renderAgentIcon } from "../../lib/agentIcon"
import { writeClipboardText } from "../../lib/clipboard"
import {
  deleteSessionData,
  revealSource,
  withPopoverHold,
  type SessionAnalysisPayload,
  type SessionQuotaPayload,
} from "../../lib/ipc"
import { performProjectFolderAction } from "../../lib/projectFolder"
import { agentSupportsAnalysis } from "../../lib/presentation/agents"
import { sessionDiscussionPrompt } from "../../lib/presentation/sessionDiscussionPrompt"
import { snoozedDetectorIds, useSnoozedBurnChecks } from "../../lib/snoozedBurnChecks"
import type { SessionSubject } from "../../lib/sessionSubject"
import {
  inclusiveCostSubject,
  subagentsCostSubject,
  topLevelCostSubject,
  type LocalSessionCost,
} from "../../lib/presentation/sessionCosts"
import { sessionHygieneFor, useSessionHygiene } from "../../lib/useSessionHygiene"
import type {
  BillableTokens,
  LocalSessionRelation,
  LocalSessionRelations,
} from "../../lib/types/session"

/**
 * One session's analysis, loaded and wired to the actions a reader can take.
 *
 * The presentation component owns every pixel; this owns the data it renders,
 * the navigation between sessions, and the destructive delete action, spelled
 * out below because it is easy to get subtly wrong.
 */

export type { SessionSubject } from "../../lib/sessionSubject"

export interface SessionPaneProps {
  subject: SessionSubject
  /** The subject's loaded analysis, or null while loading or on failure. */
  payload: SessionAnalysisPayload | null
  /** Whether `payload` belongs to a load still in flight for this subject. */
  loading: boolean
  /** Whether a re-load is in flight while `payload` is still on screen. */
  refreshing: boolean
  /** Whether the load for this subject failed. */
  error: boolean
  /** Leave the pane; omitted when the host owns navigation. */
  onBack?: (() => void) | undefined
  /** Newer adjacent session; omitted when there is none. */
  onPrev?: (() => void) | undefined
  /** Older adjacent session; omitted when there is none. */
  onNext?: (() => void) | undefined
  /** Navigate to another session (a fork, a sub-agent, an orchestrator). */
  onOpenSession: (subject: SessionSubject) => void
  /** The subject's quota contributions, when the host loads them. */
  sessionQuota?: SessionQuotaPayload | null
  /** Open one quota window on the Quota screen. Omitted where there is no
   *  Quota screen to open, such as the popover. */
  onOpenQuota?: (target: SessionQuotaOpenTarget) => void
  sessionMemories?: SessionMemoriesPayload | null
  onOpenMemory?: (target: { slug: string; path: string }) => void
  /** The session's local records were deleted, so it can no longer be shown. */
  onDeleted: () => void
  /** Report an explicit action from the main-window detail visit. */
  onDetailInteraction?: (
    interaction:
      | { kind: "sessionDetailTabSelected"; tab: SessionDetailTab }
      | { kind: "sessionDetailInteraction"; action: SessionDetailAction },
    badge?: SessionContext["checkBadge"],
  ) => void
  /** Remove popover-only chrome when the pane sits in another window. */
  embedded?: boolean
  /** Pause hidden hygiene work while keeping the pane mounted. */
  active?: boolean
}

/** All-zero token counts. Use this value when a subject has no billable-token summary. */
const ZERO_TOKENS: BillableTokens = {
  inputTokens: 0,
  outputTokens: 0,
  cacheReadTokens: 0,
  cacheCreationTokens: 0,
}

/** One priced result for a cost subject. The function returns null when nothing priced the subject. */
function localCost(
  subject: LocalSessionCost["subject"],
  cost: SessionAnalysisPayload["cost"],
  tokens: BillableTokens,
  model: string | null,
  isActive: boolean,
): LocalSessionCost | null {
  if (!cost) return null
  return {
    subject,
    ...tokens,
    totalTokens:
      tokens.inputTokens +
      tokens.outputTokens +
      tokens.cacheReadTokens +
      tokens.cacheCreationTokens,
    inputCostUsd: cost.inputUsd,
    outputCostUsd: cost.outputUsd,
    cacheReadCostUsd: cost.cacheReadUsd,
    cacheWriteCostUsd: cost.cacheWriteUsd,
    totalCostUsd: cost.totalUsd,
    model,
    isActive,
  }
}

/**
 * The cost result the breakdown card describes. The function also returns
 * the parent/sub-agent split alongside it.
 *
 * A sub-agent launches no sub-agent of its own. Its own transcript is the
 * whole story. The headline shows its own (`topLevel`) cost. The headline
 * pairs that cost with its own tokens.
 *
 * An orchestrator's headline is `inclusive`. It covers every sub-agent the
 * session launched. The headline pairs the inclusive dollar total with the
 * inclusive token total.
 *
 * The split below the headline shows two rows. The parent row pairs the
 * parent's own tokens with the parent's own dollars. The sub-agents row
 * pairs the sub-agents' tokens with the sub-agents' dollars.
 */
function toLocalCost(
  subject: SessionSubject,
  payload: SessionAnalysisPayload,
): { cost: LocalSessionCost | null; costSplit: TokensCostSplit | null } {
  const metrics = payload.summary?.sessions[0]
  const parentTokens: BillableTokens = {
    inputTokens: metrics?.billableInputTokens ?? 0,
    outputTokens: metrics?.billableOutputTokens ?? 0,
    cacheReadTokens: metrics?.billableCacheReadTokens ?? 0,
    cacheCreationTokens: metrics?.billableCacheCreationTokens ?? 0,
  }
  const model = metrics?.model ?? null

  if (subject.subagent) {
    const cost = localCost(
      topLevelCostSubject(
        subject.agent,
        subject.sessionId,
        subject.wslDistro,
        subject.remoteHostId,
      ),
      payload.cost,
      parentTokens,
      model,
      payload.isActive,
    )
    return { cost, costSplit: null }
  }

  const cost = localCost(
    inclusiveCostSubject(
      subject.agent,
      subject.sessionId,
      subject.wslDistro,
      subject.remoteHostId,
    ),
    payload.cost,
    payload.inclusiveTokens ?? ZERO_TOKENS,
    model,
    payload.isActive,
  )

  const subagentCount = payload.orchestration?.subagentCount ?? 0
  const parent =
    subagentCount > 0
      ? localCost(
          topLevelCostSubject(
            subject.agent,
            subject.sessionId,
            subject.wslDistro,
            subject.remoteHostId,
          ),
          payload.topLevelCost,
          parentTokens,
          model,
          payload.isActive,
        )
      : null
  const subagents =
    subagentCount > 0
      ? localCost(
          subagentsCostSubject(
            subject.agent,
            subject.sessionId,
            subject.wslDistro,
            subject.remoteHostId,
          ),
          payload.subagentsCost,
          payload.subagentsTokens ?? ZERO_TOKENS,
          null,
          payload.isActive,
        )
      : null

  return {
    cost,
    costSplit:
      parent && subagents
        ? {
            parent,
            subagents,
            subagentCount,
            members: payload.orchestration?.members ?? [],
            sessionStartedAtEpoch: payload.startedAtEpoch,
          }
        : null,
  }
}

export function SessionPane({
  subject,
  payload,
  loading,
  refreshing,
  error,
  onBack,
  onPrev,
  onNext,
  onOpenSession,
  sessionQuota = null,
  onOpenQuota,
  sessionMemories = null,
  onOpenMemory,
  onDeleted,
  onDetailInteraction,
  embedded = false,
  active = true,
}: SessionPaneProps) {
  /**
   * Delete: antiburn's own records only.
   *
   * The copy says so explicitly, because "delete session" in an app that reads
   * someone else's files could reasonably be read as deleting the conversation.
   * It does not: the agent's transcript is the agent's.
   */
  const handleDelete = useCallback(async () => {
    const requestConfirmation = () =>
      confirm(
        "This removes antiburn’s stored analysis for the session. The agent’s own transcript file is not touched, and a later scan will find the session again.",
        { title: "Remove this session from antiburn?", kind: "warning", okLabel: "Remove" },
      )
    const proceed = embedded
      ? await requestConfirmation()
      : await withPopoverHold(requestConfirmation)
    if (!proceed) return
    await deleteSessionData(
      subject.agent,
      subject.sessionId,
      subject.wslDistro,
      subject.remoteHostId,
    )
    onDeleted()
  }, [subject, onDeleted, embedded])

  const projectPath = payload?.projectPath ?? null

  const sourcePath = payload?.sourcePath ?? null
  const handleReveal = useCallback(() => {
    if (!sourcePath) return
    void revealSource(sourcePath)
  }, [sourcePath])

  const handleCopyPath = useCallback(async () => {
    if (!sourcePath) throw new Error("No source path")
    await writeClipboardText(sourcePath)
  }, [sourcePath])

  const hygieneIdentity = {
    agent: subject.agent,
    sessionId: subject.sessionId,
    wslDistro: subject.wslDistro ?? null,
    remoteHostId: subject.remoteHostId ?? null,
  }
  const hygieneBySession = useSessionHygiene(active ? [hygieneIdentity] : [])
  const hygiene = sessionHygieneFor(hygieneBySession, hygieneIdentity)
  const snoozes = useSnoozedBurnChecks()
  const snoozedDetectors = snoozedDetectorIds(snoozes.records)
  const handleCopyDiscussionPrompt = useCallback(async () => {
    if (!sourcePath) throw new Error("No source path")
    const prompt = sessionDiscussionPrompt({
      subject,
      payload,
      hygiene,
      loading,
      refreshing,
      error,
      snoozedDetectors,
    })
    await writeClipboardText(prompt)
  }, [sourcePath, subject, payload, hygiene, loading, refreshing, error, snoozedDetectors])
  const { cost, costSplit } = payload
    ? toLocalCost(subject, payload)
    : { cost: null, costSplit: null }
  const relations: LocalSessionRelations | null = payload?.relations ?? null
  // The stored title is the authority once it arrives; the one the list handed
  // over is what keeps the header from being blank in the meantime.
  const title = payload?.title ?? subject.title ?? undefined

  const openRelated = useCallback(
    (target: LocalSessionRelation, title: string) => {
      onOpenSession({
        agent: target.identity.agent,
        sessionId: target.identity.sessionId,
        wslDistro: target.identity.wslDistro ?? null,
        remoteHostId: target.identity.remoteHostId ?? subject.remoteHostId ?? null,
        title,
      })
    },
    [onOpenSession, subject.remoteHostId],
  )

  const openSubagent = useCallback(
    (subagentId: string, label: string) => {
      onOpenSession({
        agent: subject.agent,
        sessionId: subagentId,
        ...(subject.repo ? { repo: subject.repo } : {}),
        ...(subject.timestamp ? { timestamp: subject.timestamp } : {}),
        wslDistro: subject.wslDistro ?? null,
        remoteHostId: subject.remoteHostId ?? null,
        title: label,
        subagent: {
          parentSessionId: subject.sessionId,
          subagentId,
          ...(subject.title ? { parentTitle: subject.title } : {}),
        },
      })
    },
    [
      onOpenSession,
      subject.agent,
      subject.repo,
      subject.sessionId,
      subject.timestamp,
      subject.title,
      subject.wslDistro,
      subject.remoteHostId,
    ],
  )

  const openOrchestrator = useCallback(() => {
    if (!subject.subagent) return
    onOpenSession({
      agent: subject.agent,
      sessionId: subject.subagent.parentSessionId,
      ...(subject.repo ? { repo: subject.repo } : {}),
      ...(subject.timestamp ? { timestamp: subject.timestamp } : {}),
      wslDistro: subject.wslDistro ?? null,
      remoteHostId: subject.remoteHostId ?? null,
      ...(subject.subagent.parentTitle ? { title: subject.subagent.parentTitle } : {}),
    })
  }, [onOpenSession, subject])

  function noteAction(action: SessionDetailAction) {
    onDetailInteraction?.(
      { kind: "sessionDetailInteraction", action },
      sessionCheckBadge(snoozes.status === "ready" ? hygiene : undefined, snoozedDetectors),
    )
  }

  return (
    <SessionDetailPresentation
      summary={payload?.summary ?? null}
      loading={loading}
      hygiene={hygiene}
      refreshing={
        !payload?.analysisRefreshFailed &&
        (refreshing || (payload?.analysisStale === true && !error))
      }
      refreshFailed={payload?.analysisRefreshFailed ?? false}
      error={error}
      session={{
        agent: subject.agent,
        sessionId: subject.sessionId,
        ...(subject.repo ? { repo: subject.repo } : {}),
        ...(subject.timestamp ? { timestamp: subject.timestamp } : {}),
        ...(title ? { title } : {}),
        wslDistro: subject.wslDistro ?? null,
        remoteHostId: subject.remoteHostId ?? null,
        ...(subject.subagent
          ? {
              subagent: subject.subagent.parentTitle
                ? { parentTitle: subject.subagent.parentTitle }
                : {},
            }
          : {}),
      }}
      supportsAnalysis={payload?.supportsAnalysis ?? agentSupportsAnalysis(subject.agent)}
      analysisPending={payload?.analysisPending ?? false}
      cost={cost}
      costSplit={costSplit}
      efficiency={payload?.efficiency ?? null}
      subagentCount={payload?.orchestration?.subagentCount ?? 0}
      modelRuns={payload?.modelRuns ?? []}
      relations={relations}
      calledTools={payload?.calledTools ?? null}
      sessionQuota={subject.remoteHostId ? null : sessionQuota}
      {...(onOpenQuota
        ? {
            onOpenQuota: (target) => {
              noteAction("open_quota")
              onOpenQuota(target)
            },
          }
        : {})}
      sessionMemories={subject.remoteHostId ? null : sessionMemories}
      {...(onOpenMemory
        ? {
            onOpenMemory: (target) => {
              noteAction("open_memory")
              onOpenMemory(target)
            },
          }
        : {})}
      {...(onBack ? { onBack } : {})}
      {...(onPrev ? { onPrev } : {})}
      {...(onNext ? { onNext } : {})}
      onOpenSubagent={openSubagent}
      onOpenOrchestrator={openOrchestrator}
      onOpenRelatedSession={openRelated}
      onDeleteSession={() => {
        noteAction("request_removal")
        void handleDelete()
      }}
      {...(onDetailInteraction
        ? {
            onDetailAction: noteAction,
            onDetailTab: (tab) =>
              onDetailInteraction(
                { kind: "sessionDetailTabSelected", tab },
                sessionCheckBadge(
                  snoozes.status === "ready" ? hygiene : undefined,
                  snoozedDetectors,
                ),
              ),
          }
        : {})}
      {...(sourcePath && !subject.remoteHostId
        ? {
            onRevealSource: () => {
              noteAction("reveal_transcript")
              handleReveal()
            },
            onCopySourcePath: () => {
              noteAction("copy_path")
              return handleCopyPath()
            },
            ...(snoozes.status === "ready"
              ? {
                  onCopyDiscussionPrompt: () => {
                    noteAction("copy_discussion_prompt")
                    return handleCopyDiscussionPrompt()
                  },
                }
              : {}),
          }
        : {})}
      {...(projectPath && !subject.remoteHostId
        ? {
            projectFolder: {
              path: projectPath,
              onOpen: () => {
                noteAction("open_project_folder")
                return performProjectFolderAction(projectPath, "open", {
                  kind: "session",
                  environmentKey: environmentKey(subject.wslDistro, subject.remoteHostId),
                  agent: subject.agent,
                  sessionId: subject.sessionId,
                })
              },
              onCopy: () => {
                noteAction("copy_project_path")
                return performProjectFolderAction(projectPath, "copy", {
                  kind: "session",
                  environmentKey: environmentKey(subject.wslDistro, subject.remoteHostId),
                  agent: subject.agent,
                  sessionId: subject.sessionId,
                })
              },
            },
          }
        : {})}
      renderAgentIcon={renderAgentIcon}
      embedded={embedded}
      active={active}
    />
  )
}

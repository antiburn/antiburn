import type { SidebarSignInState } from "./SidebarSignInSession"
import { groupActivityByDay } from "../../components/activity/activityFeedGrouping"
import type { SessionListEntry } from "../../components/session/SessionList"
import type { SessionCloudSyncStatus } from "../../lib/cloud"
import {
  DEFAULT_SETTINGS,
  EMPTY_LIVE_USAGE,
  EMPTY_SESSION_LIMIT_ALLOCATIONS,
  type ActivityEntryPayload,
  type AppSettings,
  type LiveUsageSummaryPayload,
  type SessionAnalysisPayload,
  type SessionLimitAllocationSummaryPayload,
  type SessionQuotaPayload,
} from "../../lib/ipc"
import type { SessionMemoriesPayload } from "../../lib/memoriesIpc"
import { localSessionKey } from "../../lib/presentation/localIdentity"
import { parseSessionFilters, type SessionFilters } from "../../lib/sessionFilters"
import { sessionKey, type SessionSubject } from "../../lib/sessionSubject"

/** The shared activity list and selected detail published by one main window. */
export interface MainActivitySnapshot {
  active: boolean
  /** The collection applies filters to all rows received from the stream. */
  entries: SessionListEntry[] | null
  /** The last total for the current date range and enabled agents. */
  sessionTotal: number | null
  localEntries: SessionListEntry[] | null
  localEntriesError: boolean
  availableAgents: readonly string[]
  listError: boolean
  hasMoreSessions: boolean
  loadingMoreSessions: boolean
  loadMoreSessionsError: boolean
  settings: AppSettings
  settingsError: boolean
  subject: SessionSubject | null
  history: SessionSubject[]
  analysis: { key: string; payload: SessionAnalysisPayload | null; error: boolean } | null
  loading: boolean
  refreshing: boolean
  now: number
  liveUsage: LiveUsageSummaryPayload
  allocations: SessionLimitAllocationSummaryPayload
  /** The open subject's quota contributions, loaded alongside its analysis. */
  sessionQuota: SessionQuotaPayload | null
  /** The memories the open subject read or wrote, loaded beside its quota. */
  sessionMemories: SessionMemoriesPayload | null
  filters: SessionFilters
  cloudSignIn: SidebarSignInState
  cloudSyncAvailable: boolean
  cloudSyncStatuses: ReadonlyMap<string, SessionCloudSyncStatus>
  cloudSyncReading: boolean
  cloudSyncError: boolean
  /** A newer shell target must reveal the compact detail pane, even for the same session. */
  detailRevealRevision: number
}

/** Give each window its own history and status cache before the first read. */
export function initialActivitySnapshot(): MainActivitySnapshot {
  return {
    active: false,
    entries: null,
    localEntries: null,
    localEntriesError: false,
    availableAgents: [],
    listError: false,
    sessionTotal: null,
    hasMoreSessions: false,
    loadingMoreSessions: false,
    loadMoreSessionsError: false,
    settings: DEFAULT_SETTINGS,
    settingsError: false,
    subject: null,
    history: [],
    analysis: null,
    loading: false,
    refreshing: false,
    now: Date.now(),
    liveUsage: EMPTY_LIVE_USAGE,
    allocations: EMPTY_SESSION_LIMIT_ALLOCATIONS,
    sessionQuota: null,
    sessionMemories: null,
    filters: parseSessionFilters(DEFAULT_SETTINGS.sessionFilter),
    cloudSignIn: null,
    cloudSyncAvailable: false,
    cloudSyncStatuses: new Map(),
    cloudSyncReading: false,
    cloudSyncError: false,
    detailRevealRevision: 0,
  }
}

/** Carry the row's environment and display fields into detail navigation. */
export function subjectForEntry(entry: SessionListEntry): SessionSubject {
  return {
    agent: entry.agent,
    sessionId: entry.sessionId ?? "",
    repo: entry.repo,
    timestamp: entry.timestamp,
    wslDistro: entry.wslDistro ?? null,
    ...(entry.remoteHostId ? { remoteHostId: entry.remoteHostId } : {}),
    title: entry.title,
  }
}

/** Match a row and its patches within the same local or remote environment. */
export function activityEntryKey(entry: SessionListEntry | ActivityEntryPayload): string {
  return localSessionKey(
    entry.agent,
    entry.sessionId ?? "",
    entry.wslDistro,
    entry.remoteHostId,
  )
}

/** Before the first page arrives, only the reply can tell which updates need another page. */
export function hasUnlistedPatch(
  rows: ActivityEntryPayload[],
  patches: ReadonlyMap<string, ActivityEntryPayload>,
): boolean {
  if (!patches.size) return false
  const loaded = new Set(rows.map(activityEntryKey))
  return [...patches.keys()].some((key) => !loaded.has(key))
}

/** Keep Cloud evidence tied to the current local source for a stable list identity. */
export function cloudStatusKey(entry: SessionListEntry): string {
  const key = activityEntryKey(entry)
  return entry.sourceRevision ? JSON.stringify([key, entry.sourceRevision]) : key
}

export function cloudSyncSubject(entry: SessionListEntry) {
  return {
    agent: entry.agent,
    sessionId: entry.sessionId ?? "",
    wslDistro: entry.wslDistro ?? null,
    remoteHostId: entry.remoteHostId ?? null,
    ...(entry.sourceRevision ? { sourceRevision: entry.sourceRevision } : {}),
  }
}

/** The list can change while the desktop reads a page of sync results. */
export function cloudSyncRows(
  entries: readonly SessionListEntry[],
  known: ReadonlyMap<string, SessionCloudSyncStatus>,
) {
  const statuses = new Map<string, SessionCloudSyncStatus>()
  let missing = false
  let checkPending = false
  for (const entry of entries) {
    if (!entry.sessionId) continue
    const key = cloudStatusKey(entry)
    const status = known.get(key)
    if (status) {
      statuses.set(key, status)
      checkPending ||= !!status.workspaceCheckPending
    } else {
      missing = true
    }
  }
  return { statuses, missing, checkPending }
}

/** Use the displayed day groups for default selection and adjacent navigation. */
export function orderedActivityEntries(
  snapshot: Pick<MainActivitySnapshot, "entries" | "settings" | "now">,
): SessionListEntry[] {
  return groupActivityByDay(
    (snapshot.entries ?? []).map((entry) => ({
      entry,
      key: activityEntryKey(entry),
      at: entry.timestamp,
      isActive: entry.isActive,
    })),
    { days: snapshot.settings.activityWindowDays, now: new Date(snapshot.now) },
  ).flatMap((group) => group.items.map((item) => item.entry))
}

/** Report a detail outcome only for the selected subject and a settled analysis. */
export function analysisSurfaceState(
  subject: SessionSubject,
  analysis: MainActivitySnapshot["analysis"],
): "ready" | "empty" | "error" | null {
  if (!analysis || analysis.key !== sessionKey(subject)) return null
  if (analysis.error) return "error"
  const payload = analysis.payload
  if (!payload) return "empty"
  if (payload.analysisPending) return null
  const hasData =
    (payload.summary?.sessions.length ?? 0) > 0 ||
    payload.cost !== null ||
    payload.topLevelCost !== null ||
    payload.efficiency !== null ||
    (payload.orchestration?.members.length ?? 0) > 0 ||
    (payload.relations?.parent ?? null) !== null ||
    (payload.relations?.children.length ?? 0) > 0 ||
    payload.models.length > 0
  return hasData ? "ready" : "empty"
}

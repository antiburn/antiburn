import { useCallback, useMemo, useState, useSyncExternalStore } from "react"

import type { SessionListEntry } from "../components/session/SessionList"
import { onCheckAvailabilityChanged } from "./checkAvailability"
import {
  getSessionHygiene,
  onChecksReportChanged,
  type SessionHygienePayload,
} from "./insightsIpc"
import { onSessionIndexChanged, onSessionUpdated } from "./ipc"
import { localSessionKey } from "./presentation/localIdentity"
import { INITIAL_SESSION_HYGIENE } from "./presentation/sessionHygiene"
import type { LocalSessionIdentity } from "./types/session"

export type SessionHygieneSnapshot = ReadonlyMap<string, SessionHygienePayload>

const FAILED_HYGIENE_READ: SessionHygienePayload = {
  ...INITIAL_SESSION_HYGIENE,
  evidenceState: "failed",
}

/** A missing reply can recover on retry. A backend failure is a result. */
export function isSessionHygieneReadFailure(payload: SessionHygienePayload | undefined) {
  return payload === FAILED_HYGIENE_READ
}

// Events carry normal updates. Limit recovery after a missed event to one small read per interval.
const RECHECK_INTERVAL_MS = 15_000
const RECHECK_BATCH_SIZE = 32

function needsRecheck(payload: SessionHygienePayload) {
  const state = payload.evidenceState
  return (
    state === "pending" ||
    state === "processing" ||
    state === "stale" ||
    state === "activelyGrowing" ||
    payload.waitReason === "retry"
  )
}

/** Share badge reads and the latest cache with actions that outlive one render. */
export interface SessionHygieneResource {
  snapshot: SessionHygieneSnapshot
  getSnapshot: () => SessionHygieneSnapshot
  /** The virtual list reports visible rows separately from the full filter inventory. */
  setVisibleSessions?: (sessions: readonly LocalSessionIdentity[]) => void
  /** Report missing replies that can change membership in the active result filter. */
  setFilterReadFailures?: (keys: readonly string[]) => void
  /** Publish retained results, mark missing reads as failed, and report whether the read was complete. */
  resolve: (
    identities: readonly LocalSessionIdentity[],
    signal: AbortSignal,
    retained: () => readonly LocalSessionIdentity[] | null,
  ) => Promise<boolean>
}

/**
 * Every entry with a transcript id, as the identity a hygiene fetch needs.
 *
 * A caller that lifts `useSessionHygiene` above a filtered or grouped view
 * uses this over its full, unfiltered entry list, so the request key does not
 * change when a filter or day-window grouping changes what actually renders.
 */
export function sessionHygieneIdentities(
  entries: readonly SessionListEntry[],
): LocalSessionIdentity[] {
  return entries.flatMap((entry) =>
    entry.sessionId
      ? [
          {
            agent: entry.agent,
            sessionId: entry.sessionId,
            wslDistro: entry.wslDistro ?? null,
            remoteHostId: entry.remoteHostId ?? null,
          },
        ]
      : [],
  )
}

type IdentityTuple = [
  agent: string,
  sessionId: string,
  wslDistro: string | null,
  remoteHostId: string | null,
]

function identitiesFromKey(requestKey: string): LocalSessionIdentity[] {
  return (JSON.parse(requestKey) as IdentityTuple[]).map(
    ([agent, sessionId, wslDistro, remoteHostId]) => ({
      agent,
      sessionId,
      wslDistro,
      remoteHostId,
    }),
  )
}

function identityKey(session: LocalSessionIdentity): string {
  return localSessionKey(
    session.agent,
    session.sessionId,
    session.wslDistro,
    session.remoteHostId,
  )
}

/** Own one subscription set and one bounded-to-request cache per hook instance. */
function createSessionHygieneStore() {
  let snapshot: SessionHygieneSnapshot = new Map()
  const unfinished = new Set<string>()
  const awaitingResults = new Set<string>()
  const publishedReads = new Map<string, number>()
  let readSequence = 0
  let notifyLatest: (() => void) | undefined
  let scheduleLatest: (() => void) | undefined
  let visibleKeys = new Set<string>()
  let filterReadFailures = new Set<string>()

  function publish(
    batch: readonly LocalSessionIdentity[],
    payloads: readonly SessionHygienePayload[] | null,
    sequence: number,
    retained: ReadonlyMap<string, LocalSessionIdentity>,
  ) {
    let next: Map<string, SessionHygienePayload> | undefined
    batch.forEach((session, index) => {
      const key = identityKey(session)
      if (!retained.has(key)) return
      const payload = payloads?.[index]
      // A background read and a navigation read can finish in either order.
      if (sequence <= (publishedReads.get(key) ?? 0)) return
      publishedReads.set(key, sequence)
      // Only the backend can confirm that a previous result still applies.
      const result = payload ?? FAILED_HYGIENE_READ
      // Retry missing results even when the first read fails.
      if (!payload || needsRecheck(payload)) awaitingResults.add(key)
      else awaitingResults.delete(key)
      const previous = snapshot.get(key)
      if (previous === result) return
      // Keep transport failures distinct. A later subscription retries those reads.
      if (
        previous &&
        previous !== FAILED_HYGIENE_READ &&
        result !== FAILED_HYGIENE_READ &&
        previous.evidenceState === result.evidenceState &&
        JSON.stringify(previous) === JSON.stringify(result)
      )
        return
      next ??= new Map(snapshot)
      next.set(key, result)
    })
    if (!next) return
    snapshot = next
    notifyLatest?.()
  }

  return {
    getSnapshot: () => snapshot,
    setVisibleSessions(sessions: readonly LocalSessionIdentity[]) {
      visibleKeys = new Set(sessions.map(identityKey))
      // React detaches the old ref before attaching the new range in the same commit.
      // Check the final range so rerenders cannot keep resetting a pending timer.
      queueMicrotask(() => scheduleLatest?.())
    },
    setFilterReadFailures(keys: readonly string[]) {
      filterReadFailures = new Set(keys)
      queueMicrotask(() => scheduleLatest?.())
    },
    async resolve(
      identities: readonly LocalSessionIdentity[],
      signal: AbortSignal,
      retained: () => readonly LocalSessionIdentity[] | null,
    ): Promise<boolean> {
      if (signal.aborted) return false
      const sequence = ++readSequence
      const payloads = await getSessionHygiene(identities, signal).catch(() => null)
      const current = retained()
      if (signal.aborted || !current) return false
      publish(
        identities,
        payloads,
        sequence,
        new Map(current.map((session) => [identityKey(session), session])),
      )
      return payloads?.length === identities.length
    },
    subscribe(requestKey: string | null, notify: () => void, visibleOnly: boolean) {
      if (requestKey === null) {
        // Keep the badges on screen. Recheck them after missed events on resume.
        for (const key of snapshot.keys()) unfinished.add(key)
        return () => {
          // Paused views do not register listeners or start requests.
        }
      }
      const sessions = identitiesFromKey(requestKey)
      const identities = new Map(sessions.map((session) => [identityKey(session), session]))
      const missing = sessions.filter((session) => {
        const key = identityKey(session)
        const cached = snapshot.get(key)
        // A missed event can change which rows match the filter. Refresh once
        // on resume, then retry visible rows and missing filter results.
        return unfinished.has(key) || !cached || cached === FAILED_HYGIENE_READ
      })
      for (const key of unfinished) if (!identities.has(key)) unfinished.delete(key)
      for (const key of awaitingResults) if (!identities.has(key)) awaitingResults.delete(key)
      for (const key of publishedReads.keys())
        if (!identities.has(key)) publishedReads.delete(key)
      const retained = new Map([...snapshot].filter(([key]) => identities.has(key)))
      if (retained.size !== snapshot.size) snapshot = retained
      if (sessions.length === 0)
        return () => {
          notifyLatest = undefined
        }

      const controller = new AbortController()
      const { signal } = controller
      let refreshing = false
      let timer: ReturnType<typeof setTimeout> | undefined
      function needsFilterRetry(key: string) {
        return filterReadFailures.has(key) && isSessionHygieneReadFailure(snapshot.get(key))
      }
      function hasRecheckWork() {
        if (!visibleOnly) return awaitingResults.size > 0
        for (const key of visibleKeys) if (awaitingResults.has(key)) return true
        for (const key of filterReadFailures) if (needsFilterRetry(key)) return true
        return false
      }
      function scheduleRecheck() {
        if (signal.aborted || document.hidden || !hasRecheckWork()) {
          clearTimeout(timer)
          timer = undefined
        } else if (!refreshing && timer === undefined) {
          timer = setTimeout(recheck, RECHECK_INTERVAL_MS)
        }
      }

      function recheck() {
        clearTimeout(timer)
        timer = undefined
        if (document.hidden || signal.aborted || refreshing) return
        const batch: LocalSessionIdentity[] = []
        for (const key of awaitingResults) {
          if (visibleOnly && !visibleKeys.has(key) && !needsFilterRetry(key)) continue
          const session = identities.get(key)
          if (session) batch.push(session)
          if (batch.length === RECHECK_BATCH_SIZE) break
        }
        // Rotate the batch so long-running sessions do not block later rows.
        for (const session of batch) {
          const key = identityKey(session)
          awaitingResults.delete(key)
          awaitingResults.add(key)
        }
        if (batch.length) void refresh(batch)
      }
      scheduleLatest = scheduleRecheck
      notifyLatest = () => {
        scheduleRecheck()
        notify()
      }
      document.addEventListener("visibilitychange", recheck)
      const queued = new Map<string, LocalSessionIdentity>()
      async function refresh(requested: readonly LocalSessionIdentity[]) {
        if (signal.aborted) return
        for (const session of requested) {
          const key = identityKey(session)
          queued.set(key, session)
          unfinished.add(key)
        }
        if (refreshing) return
        refreshing = true
        while (!signal.aborted && queued.size > 0) {
          const batch = [...queued.values()]
          queued.clear()
          const sequence = ++readSequence
          const payloads = await getSessionHygiene(batch, signal).catch(() => null)
          if (signal.aborted) break
          for (const session of batch) {
            const key = identityKey(session)
            if (!queued.has(key)) unfinished.delete(key)
          }
          publish(batch, payloads, sequence, identities)
        }
        refreshing = false
        scheduleRecheck()
      }

      const stops = [
        onSessionIndexChanged((change) => {
          if (change.cause !== "scan_pass") void refresh(sessions)
        }),
        onSessionUpdated((update) => {
          if (!update.facets.analysis && !update.facets.checks) return
          const identity = identities.get(identityKey(update.entry))
          if (identity) void refresh([identity])
        }),
        onChecksReportChanged((change) => {
          if (change !== "summaryOnly") void refresh(sessions)
        }),
        onCheckAvailabilityChanged((event) => {
          if (event.status === "updated") void refresh(sessions)
        }),
      ]
      const unlisten: (() => void)[] = []
      void Promise.all(
        stops.map(async (pending) => {
          const stop = await pending.catch(() => null)
          if (stop && !signal.aborted) unlisten.push(stop)
          else stop?.()
        }),
      ).then(() => refresh(missing))
      return () => {
        notifyLatest = undefined
        scheduleLatest = undefined
        controller.abort()
        clearTimeout(timer)
        document.removeEventListener("visibilitychange", recheck)
        for (const stop of unlisten) stop()
      }
    },
  }
}

/**
 * Keep the full inventory for filters and navigation. A virtual list supplies the
 * viewport through setVisibleSessions. Small views request only the rows they show.
 */
export function useSessionHygieneResource(
  requestedSessions: readonly LocalSessionIdentity[],
  active = true,
  recheckScope: "requested" | "viewport" = "viewport",
): SessionHygieneResource {
  const requestKey = useMemo(
    () =>
      !active
        ? null
        : JSON.stringify([
            ...new Map(
              requestedSessions.map((session) => [
                identityKey(session),
                [
                  session.agent,
                  session.sessionId,
                  session.wslDistro ?? null,
                  session.remoteHostId ?? null,
                ] satisfies IdentityTuple,
              ]),
            ).values(),
          ]),
    [requestedSessions, active],
  )
  const [store] = useState(createSessionHygieneStore)
  const subscribe = useCallback(
    (notify: () => void) => store.subscribe(requestKey, notify, recheckScope === "viewport"),
    [requestKey, store, recheckScope],
  )
  const snapshot = useSyncExternalStore(subscribe, store.getSnapshot, store.getSnapshot)
  return {
    snapshot,
    getSnapshot: store.getSnapshot,
    resolve: store.resolve,
    setVisibleSessions: store.setVisibleSessions,
    setFilterReadFailures: store.setFilterReadFailures,
  }
}

/** Reuse resolved hygiene for identities retained when the requested set changes. */
export function useSessionHygiene(
  requestedSessions: readonly LocalSessionIdentity[],
  active = true,
): SessionHygieneSnapshot {
  return useSessionHygieneResource(requestedSessions, active, "requested").snapshot
}

/** Select one payload from a batched hygiene snapshot. */
export function sessionHygieneFor(
  snapshot: SessionHygieneSnapshot,
  identity: LocalSessionIdentity,
): SessionHygienePayload {
  return (
    snapshot.get(
      localSessionKey(
        identity.agent,
        identity.sessionId,
        identity.wslDistro,
        identity.remoteHostId,
      ),
    ) ?? INITIAL_SESSION_HYGIENE
  )
}

import { act, cleanup, renderHook, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { getSessionHygiene, type SessionHygienePayload } from "./insightsIpc"
import type * as Ipc from "./ipc"
import * as InsightsIpc from "./insightsIpc"
import type { LocalSessionIdentity } from "./types/session"
import {
  sessionHygieneFor,
  useSessionHygiene,
  useSessionHygieneResource,
} from "./useSessionHygiene"

const ipcMocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  onSessionIndexChanged: vi.fn(),
  onSessionUpdated: vi.fn(),
  onChecksReportChanged: vi.fn(),
  onCheckAvailabilityChanged: vi.fn(),
}))

vi.mock("@tauri-apps/api/core", () => ({
  invoke: ipcMocks.invoke,
  isTauri: () => true,
}))

vi.mock("./ipc", async (importOriginal) => ({
  ...(await importOriginal<typeof Ipc>()),
  onSessionIndexChanged: ipcMocks.onSessionIndexChanged,
  onSessionUpdated: ipcMocks.onSessionUpdated,
}))

vi.mock("./insightsIpc", async (importOriginal) => ({
  ...(await importOriginal<typeof InsightsIpc>()),
  onChecksReportChanged: ipcMocks.onChecksReportChanged,
}))

vi.mock("./checkAvailability", () => ({
  onCheckAvailabilityChanged: ipcMocks.onCheckAvailabilityChanged,
}))

const FIRST: LocalSessionIdentity = {
  agent: "claude-code",
  sessionId: "synthetic-first",
  wslDistro: null,
}
const SECOND: LocalSessionIdentity = {
  agent: "claude-code",
  sessionId: "synthetic-second",
  wslDistro: "Synthetic-Linux",
}

function facets(overrides: Partial<Ipc.UpdateFacetsPayload> = {}): Ipc.UpdateFacetsPayload {
  return {
    metadata: false,
    title: false,
    analysis: false,
    usage: false,
    checks: false,
    limits: false,
    ...overrides,
  }
}

function updateFor(
  identity: LocalSessionIdentity,
  facetOverrides: Partial<Ipc.UpdateFacetsPayload>,
): {
  seq: number
  session: Ipc.SessionRefPayload
  facets: Ipc.UpdateFacetsPayload
  entry: { agent: string; sessionId: string; wslDistro: string | null }
} {
  return {
    seq: 1,
    session: {
      environmentKey: identity.wslDistro ? `wsl:${identity.wslDistro}` : "native",
      agent: identity.agent,
      sessionId: identity.sessionId,
    },
    facets: facets(facetOverrides),
    entry: {
      agent: identity.agent,
      sessionId: identity.sessionId,
      wslDistro: identity.wslDistro ?? null,
    },
  }
}

function payload(status: "finding" | "clean" | "notAssessed"): SessionHygienePayload {
  return {
    evidenceState: status === "notAssessed" ? "processing" : "ready",
    unusedResources: null,
    badges: [
      {
        id: "sessionOverdepth",
        status,
        notAssessedReason: status === "notAssessed" ? "incompleteEvidence" : null,
      },
      {
        id: "modelOverthinking",
        status: "clean",
        notAssessedReason: null,
      },
      {
        id: "overpoweredSubagents",
        status: "clean",
        notAssessedReason: null,
      },
      {
        id: "obsoleteModel",
        status: "clean",
        notAssessedReason: null,
      },
      {
        id: "fastModeOveruse",
        status: "clean",
        notAssessedReason: null,
      },
      {
        id: "excessCacheRehydration",
        status: "clean",
        notAssessedReason: null,
      },
    ],
  }
}

beforeEach(() => {
  ipcMocks.invoke.mockReset()
  ipcMocks.onSessionIndexChanged.mockReset()
  ipcMocks.onSessionUpdated.mockReset()
  ipcMocks.onChecksReportChanged.mockReset()
  ipcMocks.onCheckAvailabilityChanged.mockReset()
  ipcMocks.invoke.mockResolvedValue(null)
  ipcMocks.onSessionIndexChanged.mockResolvedValue(vi.fn())
  ipcMocks.onSessionUpdated.mockResolvedValue(vi.fn())
  ipcMocks.onChecksReportChanged.mockResolvedValue(vi.fn())
  ipcMocks.onCheckAvailabilityChanged.mockResolvedValue(vi.fn())
})

afterEach(() => {
  cleanup()
  vi.useRealTimers()
  vi.restoreAllMocks()
})

async function advanceClock(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })
}

describe("useSessionHygiene", () => {
  it("retries only visible rows after the first transport read fails", async () => {
    vi.useFakeTimers()
    ipcMocks.invoke
      .mockRejectedValueOnce(new Error("Transport unavailable"))
      .mockResolvedValueOnce([payload("finding")])
    const { result } = renderHook(() => useSessionHygieneResource([FIRST, SECOND]))
    result.current.setVisibleSessions!([SECOND])
    await advanceClock(0)
    expect(sessionHygieneFor(result.current.snapshot, SECOND).evidenceState).toBe("failed")
    await advanceClock(14_999)
    expect(ipcMocks.invoke).toHaveBeenCalledOnce()
    await advanceClock(1)
    expect(ipcMocks.invoke).toHaveBeenLastCalledWith("get_session_hygiene", {
      sessions: [SECOND],
    })
    expect(sessionHygieneFor(result.current.snapshot, SECOND).badges[0]?.status).toBe("finding")
    await advanceClock(60_000)
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(2)
  })

  it("limits filter retries to failed reads and stops while hidden or paused", async () => {
    vi.useFakeTimers()
    const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false)
    const sessions = Array.from({ length: 33 }, (_, index) => ({
      ...FIRST,
      sessionId: `synthetic-${index}`,
    }))
    ipcMocks.invoke
      .mockRejectedValueOnce(new Error("Transport unavailable"))
      .mockResolvedValueOnce(sessions.slice(0, 32).map(() => payload("notAssessed")))
      .mockRejectedValueOnce(new Error("Transport unavailable"))
    const { result, rerender } = renderHook(
      (active) => useSessionHygieneResource(sessions, active),
      { initialProps: true },
    )
    await advanceClock(0)
    result.current.setFilterReadFailures!([...result.current.snapshot.keys()])
    await advanceClock(15_000)
    expect(ipcMocks.invoke).toHaveBeenLastCalledWith("get_session_hygiene", {
      sessions: sessions.slice(0, 32),
    })
    hidden.mockReturnValue(true)
    document.dispatchEvent(new Event("visibilitychange"))
    await advanceClock(60_000)
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(2)
    hidden.mockReturnValue(false)
    document.dispatchEvent(new Event("visibilitychange"))
    await advanceClock(0)
    expect(ipcMocks.invoke).toHaveBeenLastCalledWith("get_session_hygiene", {
      sessions: sessions.slice(32),
    })
    result.current.setFilterReadFailures!([])
    await advanceClock(60_000)
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(3)
    result.current.setFilterReadFailures!([...result.current.snapshot.keys()])
    await advanceClock(0)
    rerender(false)
    await advanceClock(60_000)
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(3)
  })

  it("retries a failed transport read for unfinished work but stops on a backend failure", async () => {
    vi.useFakeTimers()
    ipcMocks.invoke
      .mockResolvedValueOnce([payload("notAssessed")])
      .mockRejectedValueOnce(new Error("Transport unavailable"))
      .mockResolvedValueOnce([{ ...payload("notAssessed"), evidenceState: "failed" }])
    const { result } = renderHook(() => useSessionHygiene([FIRST]))
    await advanceClock(0)
    await advanceClock(15_000)
    expect(sessionHygieneFor(result.current, FIRST)).toMatchObject({
      evidenceState: "failed",
      badges: [],
    })
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(2)
    await advanceClock(14_999)
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(2)
    await advanceClock(1)
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(3)
    await advanceClock(60_000)
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(3)
  })

  it("rechecks the visible row first in a filtered inventory of 500 unfinished sessions", async () => {
    vi.useFakeTimers()
    const sessions = Array.from({ length: 500 }, (_, index) => ({
      ...FIRST,
      sessionId: `synthetic-${index}`,
    }))
    const waiting = { ...payload("notAssessed"), evidenceState: "pending" as const }
    ipcMocks.invoke.mockImplementation(async (_, request) =>
      request.sessions.map(() => waiting),
    )
    const { result, rerender } = renderHook(
      (active) => useSessionHygieneResource(sessions, active, "viewport"),
      { initialProps: true },
    )
    const show = result.current.setVisibleSessions!
    show([sessions[499]!])
    await advanceClock(0)
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(1)
    expect(ipcMocks.invoke.mock.calls[0]?.[1].sessions).toHaveLength(500)
    await advanceClock(15_000)
    expect(ipcMocks.invoke).toHaveBeenLastCalledWith("get_session_hygiene", {
      sessions: [sessions[499]],
    })
    show([])
    await advanceClock(60_000)
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(2)
    show([sessions[123]!])
    await advanceClock(0)
    await advanceClock(15_000)
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(3)
    expect(ipcMocks.invoke).toHaveBeenLastCalledWith("get_session_hygiene", {
      sessions: [sessions[123]],
    })
    rerender(false)
    await advanceClock(60_000)
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(3)
    rerender(true)
    await advanceClock(0)
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(4)
    expect(ipcMocks.invoke).toHaveBeenLastCalledWith("get_session_hygiene", {
      sessions,
    })
    await advanceClock(15_000)
    expect(ipcMocks.invoke).toHaveBeenLastCalledWith("get_session_hygiene", {
      sessions: [sessions[123]],
    })
  })

  it("recovers a result excluded by the activity filter while paused", async () => {
    vi.useFakeTimers()
    ipcMocks.invoke
      .mockResolvedValueOnce([{ ...payload("notAssessed"), evidenceState: "pending" }])
      .mockResolvedValueOnce([payload("finding")])
    const { result, rerender } = renderHook(
      (active) => useSessionHygieneResource([FIRST], active, "viewport"),
      { initialProps: true },
    )
    result.current.setVisibleSessions!([])
    await advanceClock(0)
    rerender(false)
    await advanceClock(60_000)
    expect(ipcMocks.invoke).toHaveBeenCalledOnce()
    rerender(true)
    await advanceClock(0)
    expect(sessionHygieneFor(result.current.snapshot, FIRST).badges[0]?.status).toBe("finding")
    await advanceClock(60_000)
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(2)
  })

  it("recovers a missed event on resume and stops after resolution", async () => {
    vi.useFakeTimers()
    const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false)
    ipcMocks.invoke
      .mockResolvedValueOnce([payload("notAssessed"), payload("clean")])
      .mockResolvedValueOnce([payload("finding")])
    const { result } = renderHook(() => useSessionHygiene([FIRST, SECOND]))
    await advanceClock(0)
    hidden.mockReturnValue(true)
    document.dispatchEvent(new Event("visibilitychange"))
    await advanceClock(60_000)
    expect(ipcMocks.invoke).toHaveBeenCalledOnce()
    hidden.mockReturnValue(false)
    await act(async () => {
      document.dispatchEvent(new Event("visibilitychange"))
    })
    expect(ipcMocks.invoke).toHaveBeenLastCalledWith("get_session_hygiene", {
      sessions: [FIRST],
    })
    expect(sessionHygieneFor(result.current, FIRST).badges[0]?.status).toBe("finding")
    await advanceClock(60_000)
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(2)
  })

  it("rotates bounded batches of unfinished sessions and stops on pause", async () => {
    vi.useFakeTimers()
    const sessions = Array.from({ length: 33 }, (_, index) => ({
      ...FIRST,
      sessionId: `synthetic-${index}`,
    }))
    const waiting = { ...payload("notAssessed"), evidenceState: "pending" as const }
    ipcMocks.invoke.mockImplementation(async (_, request) =>
      request.sessions.map(() => waiting),
    )
    const { rerender } = renderHook((active) => useSessionHygiene(sessions, active), {
      initialProps: true,
    })
    await advanceClock(0)
    await advanceClock(15_000)
    expect(ipcMocks.invoke).toHaveBeenLastCalledWith("get_session_hygiene", {
      sessions: sessions.slice(0, 32),
    })
    await advanceClock(15_000)
    expect(ipcMocks.invoke.mock.calls[2]?.[1].sessions[0]).toEqual(sessions[32])
    rerender(false)
    await advanceClock(60_000)
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(3)
  })

  it("keeps badges during a pause and rechecks them on resume", async () => {
    ipcMocks.invoke
      .mockResolvedValueOnce([payload("clean")])
      .mockResolvedValueOnce([payload("finding")])
    const { result, rerender } = renderHook(
      (active) => useSessionHygiene(active ? [FIRST] : [], active),
      { initialProps: true },
    )
    await waitFor(() => expect(result.current.size).toBe(1))
    const saved = result.current
    rerender(false)
    expect(result.current).toBe(saved)
    expect(ipcMocks.invoke).toHaveBeenCalledOnce()
    rerender(true)
    expect(result.current).toBe(saved)
    await waitFor(() =>
      expect(sessionHygieneFor(result.current, FIRST).badges[0]?.status).toBe("finding"),
    )
  })

  it("keeps the same snapshot when a fresh read returns identical badges", async () => {
    const sessions = [FIRST]
    ipcMocks.invoke
      .mockResolvedValueOnce([payload("clean")])
      .mockResolvedValueOnce([payload("clean")])
    const { result } = renderHook(() => useSessionHygieneResource(sessions))
    await waitFor(() => expect(result.current.snapshot.size).toBe(1))
    const original = result.current.snapshot
    await act(async () => {
      expect(
        await result.current.resolve(sessions, new AbortController().signal, () => sessions),
      ).toBe(true)
    })
    expect(result.current.snapshot).toBe(original)
  })

  it.each(["failed", "short", "canceled"] as const)(
    "handles a %s navigation read without keeping unverified passes",
    async (outcome) => {
      const sessions = [FIRST, SECOND]
      ipcMocks.invoke.mockResolvedValueOnce([payload("clean"), payload("clean")])
      const { result } = renderHook(() => useSessionHygieneResource(sessions))
      await waitFor(() => expect(result.current.snapshot.size).toBe(2))
      const read = vi.spyOn(InsightsIpc, "getSessionHygiene")
      if (outcome === "short") read.mockResolvedValueOnce([payload("finding")])
      else read.mockRejectedValueOnce(new Error("Unavailable"))
      const controller = new AbortController()
      const removed = { ...FIRST, sessionId: "synthetic-removed" }
      await act(async () => {
        const pending = result.current.resolve(
          [...sessions, removed],
          controller.signal,
          () => sessions,
        )
        if (outcome === "canceled") controller.abort()
        expect(await pending).toBe(false)
      })
      const snapshot = result.current.snapshot
      expect(snapshot.size).toBe(2)
      expect(sessionHygieneFor(snapshot, SECOND).evidenceState).toBe(
        outcome === "canceled" ? "ready" : "failed",
      )
      const first = sessionHygieneFor(snapshot, FIRST)
      if (outcome === "failed") expect(first.evidenceState).toBe("failed")
      else expect(first.badges[0]?.status).toBe(outcome === "short" ? "finding" : "clean")
    },
  )

  it("shares a targeted recovery with subscribers and ignores an older background reply", async () => {
    let finishBackground!: (value: SessionHygienePayload[]) => void
    ipcMocks.invoke
      .mockReturnValueOnce(
        new Promise((resolve) => {
          finishBackground = resolve
        }),
      )
      .mockResolvedValueOnce([payload("finding")])
    const { result } = renderHook(() => useSessionHygieneResource([FIRST]))
    await waitFor(() => expect(ipcMocks.invoke).toHaveBeenCalledTimes(1))

    await act(async () => {
      expect(
        await result.current.resolve([FIRST], new AbortController().signal, () => [FIRST]),
      ).toBe(true)
    })
    expect(sessionHygieneFor(result.current.snapshot, FIRST).badges[0]?.status).toBe("finding")

    await act(async () => finishBackground([payload("clean")]))
    expect(sessionHygieneFor(result.current.snapshot, FIRST).badges[0]?.status).toBe("finding")
  })

  it("loads multiple sessions through one IPC request", async () => {
    ipcMocks.invoke.mockResolvedValueOnce([payload("finding"), payload("clean")])

    const { result } = renderHook(() => useSessionHygiene([FIRST, SECOND]))

    await waitFor(() => {
      expect(sessionHygieneFor(result.current, FIRST).badges[0]?.status).toBe("finding")
    })
    expect(sessionHygieneFor(result.current, SECOND).badges[0]?.status).toBe("clean")
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(1)
    expect(ipcMocks.invoke).toHaveBeenCalledWith("get_session_hygiene", {
      sessions: [FIRST, SECOND],
    })
    expect(ipcMocks.onSessionIndexChanged).toHaveBeenCalledTimes(1)
    expect(ipcMocks.onSessionUpdated).toHaveBeenCalledTimes(1)
  })

  it("keeps resolved hygiene when more sessions are appended", async () => {
    ipcMocks.invoke
      .mockResolvedValueOnce([payload("finding")])
      .mockReturnValueOnce(new Promise(() => {}))
    const { result, rerender } = renderHook(({ sessions }) => useSessionHygiene(sessions), {
      initialProps: { sessions: [FIRST] },
    })
    await waitFor(() =>
      expect(sessionHygieneFor(result.current, FIRST).badges[0]?.status).toBe("finding"),
    )

    rerender({ sessions: [FIRST, SECOND] })

    await waitFor(() => expect(ipcMocks.invoke).toHaveBeenCalledTimes(2))
    expect(ipcMocks.invoke).toHaveBeenLastCalledWith("get_session_hygiene", {
      sessions: [SECOND],
    })
    expect(result.current.size).toBe(1)
    expect(sessionHygieneFor(result.current, FIRST).badges[0]?.status).toBe("finding")
  })

  it("keeps completed chunks and retries only missing badges when the inventory grows", async () => {
    const sessions = Array.from({ length: 501 }, (_, index) => ({
      ...FIRST,
      sessionId: `synthetic-${index}`,
    }))
    const unread = sessions[500]!
    ipcMocks.invoke
      .mockResolvedValueOnce(Array.from({ length: 500 }, () => payload("finding")))
      .mockRejectedValueOnce(new Error("Unavailable"))
      .mockResolvedValueOnce([payload("clean"), payload("clean")])
    const { result, rerender } = renderHook(({ requested }) => useSessionHygiene(requested), {
      initialProps: { requested: sessions },
    })
    await waitFor(() => expect(result.current.size).toBe(501))
    expect(sessionHygieneFor(result.current, sessions[0]!).badges[0]?.status).toBe("finding")
    expect(sessionHygieneFor(result.current, unread).evidenceState).toBe("failed")
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(2)

    rerender({ requested: [...sessions, SECOND] })

    await waitFor(() =>
      expect(sessionHygieneFor(result.current, unread).evidenceState).toBe("ready"),
    )
    expect(ipcMocks.invoke).toHaveBeenLastCalledWith("get_session_hygiene", {
      sessions: [unread, SECOND],
    })
    expect(sessionHygieneFor(result.current, sessions[0]!).badges[0]?.status).toBe("finding")
  })

  it("stops obsolete chunks when an append replaces a subscription", async () => {
    const sessions = Array.from({ length: 501 }, (_, index) => ({
      ...FIRST,
      sessionId: `synthetic-${index}`,
    }))
    let finishOldChunk!: (rows: SessionHygienePayload[]) => void
    ipcMocks.invoke.mockReturnValueOnce(
      new Promise((resolve) => {
        finishOldChunk = resolve
      }),
    )
    ipcMocks.invoke.mockReturnValueOnce(new Promise(() => {}))
    const { rerender } = renderHook(({ requested }) => useSessionHygiene(requested), {
      initialProps: { requested: sessions },
    })
    await waitFor(() => expect(ipcMocks.invoke).toHaveBeenCalledTimes(1))
    rerender({ requested: [...sessions, SECOND] })
    await waitFor(() => expect(ipcMocks.invoke).toHaveBeenCalledTimes(2))

    await act(async () => finishOldChunk(Array(500).fill(payload("finding"))))

    expect(ipcMocks.invoke).toHaveBeenCalledTimes(2)
  })

  it("discards a complete final hygiene chunk that arrives after cancellation", async () => {
    let finish!: (rows: SessionHygienePayload[]) => void
    ipcMocks.invoke.mockReturnValueOnce(
      new Promise((resolve) => {
        finish = resolve
      }),
    )
    const controller = new AbortController()
    const pending = getSessionHygiene([FIRST], controller.signal)
    controller.abort()
    finish([payload("finding")])
    await expect(pending).resolves.toBeNull()
    expect(ipcMocks.invoke).toHaveBeenCalledOnce()
  })

  it("uses the analysis update to refresh one session after a summary-only report change", async () => {
    ipcMocks.invoke
      .mockResolvedValueOnce([payload("clean"), payload("clean")])
      .mockResolvedValueOnce([payload("finding")])
    const { result } = renderHook(() => useSessionHygiene([FIRST, SECOND]))
    await waitFor(() => expect(ipcMocks.onSessionUpdated).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(result.current.size).toBe(2))

    await act(async () => ipcMocks.onChecksReportChanged.mock.calls[0]?.[0]("summaryOnly"))
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(1)

    const onUpdate = ipcMocks.onSessionUpdated.mock.calls[0]?.[0]
    await act(async () => {
      onUpdate(updateFor(FIRST, { analysis: true }))
    })

    await waitFor(() => expect(ipcMocks.invoke).toHaveBeenCalledTimes(2))
    expect(ipcMocks.invoke).toHaveBeenLastCalledWith("get_session_hygiene", {
      sessions: [FIRST],
    })
    expect(sessionHygieneFor(result.current, FIRST).badges[0]?.status).toBe("finding")
    expect(sessionHygieneFor(result.current, SECOND).badges[0]?.status).toBe("clean")
  })

  it("refreshes requested sessions when a remote check result publishes", async () => {
    ipcMocks.invoke.mockResolvedValueOnce([payload("clean")]).mockResolvedValueOnce([
      {
        ...payload("clean"),
        badges: [
          ...payload("clean").badges,
          { id: "modelOverthinking", status: "finding", notAssessedReason: null },
        ],
      },
    ])
    const { result } = renderHook(() => useSessionHygiene([FIRST]))
    await waitFor(() => expect(ipcMocks.onChecksReportChanged).toHaveBeenCalledTimes(1))
    await act(async () => ipcMocks.onChecksReportChanged.mock.calls[0]?.[0](null))
    await waitFor(() => expect(sessionHygieneFor(result.current, FIRST).badges).toHaveLength(7))
  })

  it("clears a cached pass when the new check selection cannot be read", async () => {
    ipcMocks.invoke
      .mockResolvedValueOnce([payload("clean")])
      .mockRejectedValueOnce(new Error("offline"))
    const { result } = renderHook(() => useSessionHygiene([FIRST]))
    await waitFor(() =>
      expect(sessionHygieneFor(result.current, FIRST).evidenceState).toBe("ready"),
    )
    await act(async () =>
      ipcMocks.onCheckAvailabilityChanged.mock.calls[0]?.[0]({ status: "updated" }),
    )
    await waitFor(() =>
      expect(sessionHygieneFor(result.current, FIRST).evidenceState).toBe("failed"),
    )
    expect(
      sessionHygieneFor(result.current, FIRST).badges.some((badge) => badge.status === "clean"),
    ).toBe(false)
  })

  it("removes disabled check badges when availability changes", async () => {
    ipcMocks.invoke
      .mockResolvedValueOnce([payload("clean")])
      .mockResolvedValueOnce([{ ...payload("clean"), badges: [] }])
    const { result } = renderHook(() => useSessionHygiene([FIRST]))
    await waitFor(() => expect(ipcMocks.onCheckAvailabilityChanged).toHaveBeenCalledOnce())
    expect(sessionHygieneFor(result.current, FIRST).badges).not.toHaveLength(0)

    await act(async () =>
      ipcMocks.onCheckAvailabilityChanged.mock.calls[0]?.[0]({ status: "updated" }),
    )

    await waitFor(() => expect(sessionHygieneFor(result.current, FIRST).badges).toHaveLength(0))
  })

  it("ignores an update whose facets cannot move hygiene", async () => {
    ipcMocks.invoke.mockResolvedValueOnce([payload("clean")])
    renderHook(() => useSessionHygiene([FIRST]))
    await waitFor(() => expect(ipcMocks.onSessionUpdated).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(ipcMocks.invoke).toHaveBeenCalledTimes(1))

    const onUpdate = ipcMocks.onSessionUpdated.mock.calls[0]?.[0]
    await act(async () => {
      onUpdate(updateFor(FIRST, { title: true, metadata: true, usage: true }))
    })

    expect(ipcMocks.invoke).toHaveBeenCalledTimes(1)
  })

  it("queues one follow-up refresh while a batch is in flight", async () => {
    let resolveRefresh!: (value: SessionHygienePayload[]) => void
    const pendingRefresh = new Promise<SessionHygienePayload[]>((resolve) => {
      resolveRefresh = resolve
    })
    ipcMocks.invoke
      .mockResolvedValueOnce([payload("clean")])
      .mockReturnValueOnce(pendingRefresh)
      .mockResolvedValueOnce([payload("finding")])
    renderHook(() => useSessionHygiene([FIRST]))
    await waitFor(() => expect(ipcMocks.onSessionIndexChanged).toHaveBeenCalledTimes(1))

    const onIndexChanged = ipcMocks.onSessionIndexChanged.mock.calls[0]?.[0]
    act(() => {
      onIndexChanged({ seq: 2, cause: "scan_pass" })
    })
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(1)
    act(() => {
      onIndexChanged({ seq: 3, cause: "invalidated" })
      onIndexChanged({ seq: 4, cause: "resync" })
    })
    expect(ipcMocks.invoke).toHaveBeenCalledTimes(2)

    await act(async () => {
      resolveRefresh([payload("clean")])
      await pendingRefresh
    })
    await waitFor(() => expect(ipcMocks.invoke).toHaveBeenCalledTimes(3))
  })

  it("replaces subscriptions when the requested identity changes", async () => {
    const stopFirst = vi.fn()
    const stopSecond = vi.fn()
    ipcMocks.invoke
      .mockResolvedValueOnce([payload("clean")])
      .mockResolvedValueOnce([payload("finding")])
    ipcMocks.onSessionIndexChanged
      .mockResolvedValueOnce(stopFirst)
      .mockResolvedValueOnce(stopSecond)
    const { result, rerender, unmount } = renderHook(
      ({ sessions }: { sessions: LocalSessionIdentity[] }) => useSessionHygiene(sessions),
      { initialProps: { sessions: [FIRST] } },
    )
    await waitFor(() => expect(ipcMocks.onSessionIndexChanged).toHaveBeenCalledTimes(1))

    rerender({ sessions: [SECOND] })
    await waitFor(() => expect(ipcMocks.invoke).toHaveBeenCalledTimes(2))
    expect(stopFirst).toHaveBeenCalledTimes(1)
    expect(sessionHygieneFor(result.current, SECOND).badges[0]?.status).toBe("finding")

    unmount()
    expect(stopSecond).toHaveBeenCalledTimes(1)
  })

  it("tears down every listener", async () => {
    const stopIndexChange = vi.fn()
    const stopUpdate = vi.fn()
    const stopAvailabilityChange = vi.fn()
    ipcMocks.onSessionIndexChanged.mockResolvedValueOnce(stopIndexChange)
    ipcMocks.onSessionUpdated.mockResolvedValueOnce(stopUpdate)
    ipcMocks.onCheckAvailabilityChanged.mockResolvedValueOnce(stopAvailabilityChange)
    const { unmount } = renderHook(() => useSessionHygiene([FIRST]))
    await waitFor(() => expect(ipcMocks.onSessionUpdated).toHaveBeenCalledTimes(1))

    unmount()

    expect(stopIndexChange).toHaveBeenCalledTimes(1)
    expect(stopUpdate).toHaveBeenCalledTimes(1)
    expect(stopAvailabilityChange).toHaveBeenCalledTimes(1)
  })
})

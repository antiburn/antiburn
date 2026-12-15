import { afterEach, describe, expect, it, vi } from "vitest"

import type {
  AggregateWinsPayload,
  BurnCheckTargetListPayload,
  ChecksReportPayload,
} from "../../../lib/insightsIpc"
import type * as IpcModule from "../../../lib/ipc"
import { BurnChecksController, type BurnChecksControllerAdapter } from "./BurnChecksController"

const noteInteraction = vi.hoisted(() => vi.fn())

vi.mock("../../../lib/ipc", async (importOriginal) => ({
  ...(await importOriginal<typeof IpcModule>()),
  noteInteraction,
}))

const report = (burn: number): ChecksReportPayload => ({
  evidenceSettled: true,
  windowSessions: 0,
  pendingEvidence: 0,
  deferredEvidence: 0,
  estimatedTokenBurnBasisPoints: burn,
  estimatedTokenBurnBasisPointsByDetectorMask: [],
  categories: [],
})

const passingReport = (detector: "oldModelUsage" = "oldModelUsage"): ChecksReportPayload => ({
  ...report(100),
  categories: [
    {
      id: detector,
      lifecycle: "passing",
      finding: 0,
      clean: 1,
      unavailable: 0,
      estimatedTokenBurnBasisPoints: null,
    },
  ],
})

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason: unknown) => void
  const promise = new Promise<T>((done, fail) => {
    resolve = done
    reject = fail
  })
  return { promise, resolve, reject }
}

function setup(visibleInitially = true, overrides: Partial<BurnChecksControllerAdapter> = {}) {
  let visible: (value: boolean) => void = () => undefined
  let changed: (change?: "summaryOnly" | null) => void = () => undefined
  let snoozesChanged: () => void = () => undefined
  const adapter: BurnChecksControllerAdapter = {
    getReport: vi.fn().mockResolvedValue(report(100)),
    getAggregateWins: vi.fn().mockResolvedValue({ wins: [] }),
    getTargets: vi.fn().mockResolvedValue({ targets: [], samples: [], truncated: false }),
    cancelReport: vi.fn().mockResolvedValue(undefined),
    getVisible: vi.fn().mockResolvedValue(visibleInitially),
    onVisible: vi.fn(async (handler) => {
      visible = handler
      return vi.fn()
    }),
    onChanged: vi.fn(async (handler) => {
      changed = handler
      return vi.fn()
    }),
    onSnoozesChanged: vi.fn(async (handler) => {
      snoozesChanged = handler
      return vi.fn()
    }),
    ...overrides,
  }
  const session = new BurnChecksController(adapter)
  const stop = session.subscribe(() => undefined)
  return {
    adapter,
    session,
    stop,
    setVisible: (value: boolean) => visible(value),
    changed: (change?: "summaryOnly" | null) => changed(change),
    snoozesChanged: () => snoozesChanged(),
  }
}

const sessions: BurnChecksController[] = []
afterEach(() => {
  sessions.splice(0).forEach((session) => session.dispose())
  vi.useRealTimers()
})

describe("BurnChecksController", () => {
  it("batches progress after a slow read and lets an explicit refresh take priority", async () => {
    vi.useFakeTimers()
    const first = deferred<ChecksReportPayload>()
    const { adapter, session, changed, setVisible } = setup(true, {
      getReport: vi.fn().mockResolvedValue(report(200)).mockReturnValueOnce(first.promise),
    })
    sessions.push(session)
    await vi.advanceTimersByTimeAsync(0)
    changed("summaryOnly")
    await vi.advanceTimersByTimeAsync(10_000)
    first.resolve(report(100))
    await vi.advanceTimersByTimeAsync(1_000)
    changed("summaryOnly")
    expect(adapter.getReport).toHaveBeenCalledOnce()
    await vi.advanceTimersByTimeAsync(1_000)
    expect(adapter.getReport).toHaveBeenCalledTimes(2)
    changed("summaryOnly")
    session.refresh()
    expect(adapter.getReport).toHaveBeenCalledTimes(3)
    await vi.advanceTimersByTimeAsync(3_000)
    expect(adapter.getReport).toHaveBeenCalledTimes(3)
    changed("summaryOnly")
    setVisible(false)
    await vi.advanceTimersByTimeAsync(3_000)
    expect(adapter.getReport).toHaveBeenCalledTimes(3)
    setVisible(true)
    expect(adapter.getReport).toHaveBeenCalledTimes(4)
  })

  it("backs off repeated failed invalidations without postponing the last change", async () => {
    vi.useFakeTimers()
    const { adapter, session, changed } = setup(true, {
      getReport: vi.fn().mockRejectedValue(new Error("busy")),
    })
    sessions.push(session)
    await vi.advanceTimersByTimeAsync(0)
    changed("summaryOnly")
    changed()
    await vi.advanceTimersByTimeAsync(2_000)
    expect(adapter.getReport).toHaveBeenCalledTimes(2)
    changed()
    await vi.advanceTimersByTimeAsync(3_000)
    changed()
    expect(adapter.getReport).toHaveBeenCalledTimes(2)
    vi.mocked(adapter.getReport).mockResolvedValue(report(300))
    await vi.advanceTimersByTimeAsync(1_000)
    expect(session.getSnapshot().error).toBe(false)
    expect(adapter.getReport).toHaveBeenCalledTimes(3)
  })

  it("promotes pending progress to a full read and keeps changes after that read", async () => {
    vi.useFakeTimers()
    const { adapter, session, changed } = setup()
    sessions.push(session)
    await vi.advanceTimersByTimeAsync(0)
    changed("summaryOnly")
    changed()
    expect(adapter.getReport).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(0)
    changed()
    changed("summaryOnly")
    expect(adapter.getReport).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(250)
    expect(adapter.getReport).toHaveBeenCalledTimes(3)
    await vi.advanceTimersByTimeAsync(2_000)
    expect(adapter.getReport).toHaveBeenCalledTimes(3)
  })

  it("retains successful data throughout event refreshes and replaces it with an empty result", async () => {
    const { adapter, session, changed } = setup()
    sessions.push(session)
    await vi.waitFor(() => expect(session.getSnapshot().aggregate).not.toBeNull())
    session.setTargetsVisible("sessionsOverDepth", true)
    await vi.waitFor(() =>
      expect(session.getSnapshot().targets.sessionsOverDepth?.loading).toBe(false),
    )
    const previous = session.getSnapshot()
    const nextReport = deferred<ChecksReportPayload | null>()
    const nextAggregate = deferred<AggregateWinsPayload | null>()
    const nextTargets = deferred<BurnCheckTargetListPayload | null>()
    vi.mocked(adapter.getReport).mockReturnValueOnce(nextReport.promise)
    vi.mocked(adapter.getAggregateWins).mockReturnValueOnce(nextAggregate.promise)
    vi.mocked(adapter.getTargets).mockReturnValueOnce(nextTargets.promise)

    changed()
    expect(session.getSnapshot()).toMatchObject({ loading: false, refreshing: true })
    expect(session.getSnapshot().report).toBe(previous.report)
    expect(session.getSnapshot().aggregate).toBe(previous.aggregate)
    expect(session.getSnapshot().targets.sessionsOverDepth?.data).toBe(
      previous.targets.sessionsOverDepth?.data,
    )

    nextReport.resolve(report(200))
    await vi.waitFor(() => expect(adapter.getTargets).toHaveBeenCalledTimes(2))
    expect(session.getSnapshot().aggregate).toBe(previous.aggregate)
    expect(session.getSnapshot().targets.sessionsOverDepth).toMatchObject({ loading: true })
    expect(session.getSnapshot().targets.sessionsOverDepth?.data).toBe(
      previous.targets.sessionsOverDepth?.data,
    )

    const empty = { targets: [], samples: [], truncated: false }
    nextTargets.resolve(empty)
    const emptyAggregate = { wins: [] }
    nextAggregate.resolve(emptyAggregate)
    await vi.waitFor(() =>
      expect(session.getSnapshot().targets.sessionsOverDepth).toEqual({
        data: empty,
        loading: false,
        error: false,
      }),
    )
    expect(session.getSnapshot().aggregate).toBe(emptyAggregate)
    expect(adapter.getTargets).toHaveBeenCalledTimes(2)
  })

  it("retains aggregate data on failure and rejects older aggregate responses", async () => {
    const { adapter, session } = setup()
    sessions.push(session)
    await vi.waitFor(() => expect(session.getSnapshot().aggregate).not.toBeNull())
    const previous = session.getSnapshot().aggregate
    const older = deferred<AggregateWinsPayload | null>()
    const newer = deferred<AggregateWinsPayload | null>()
    vi.mocked(adapter.getAggregateWins)
      .mockReturnValueOnce(older.promise)
      .mockReturnValueOnce(newer.promise)
    session.refresh()
    await vi.waitFor(() => expect(adapter.getAggregateWins).toHaveBeenCalledTimes(2))
    session.refresh()
    await vi.waitFor(() => expect(adapter.getAggregateWins).toHaveBeenCalledTimes(3))
    newer.reject(new Error("Unavailable"))
    older.resolve({ wins: [] })
    await Promise.resolve()
    await Promise.resolve()
    expect(session.getSnapshot().aggregate).toBe(previous)
    expect(session.getSnapshot().error).toBe(false)
  })

  it("does not let an old target task delete resumed work or publish stale data", async () => {
    const { adapter, session, setVisible } = setup()
    sessions.push(session)
    await vi.waitFor(() => expect(session.getSnapshot().report).not.toBeNull())
    const older = deferred<BurnCheckTargetListPayload | null>()
    const newer = deferred<BurnCheckTargetListPayload | null>()
    const final = deferred<BurnCheckTargetListPayload | null>()
    vi.mocked(adapter.getTargets)
      .mockReturnValueOnce(older.promise)
      .mockReturnValueOnce(newer.promise)
      .mockReturnValueOnce(final.promise)
    session.setTargetsVisible("sessionsOverDepth", true)
    setVisible(false)
    setVisible(true)
    await vi.waitFor(() => expect(adapter.getReport).toHaveBeenCalledTimes(2))
    expect(adapter.getTargets).toHaveBeenCalledTimes(2)

    older.resolve({ targets: [], samples: [], truncated: true })
    await older.promise
    await Promise.resolve()
    expect(session.getSnapshot().targets.sessionsOverDepth?.data).toBeNull()
    expect(adapter.getTargets).toHaveBeenCalledTimes(2)

    newer.resolve({ targets: [], samples: [], truncated: true })
    await vi.waitFor(() => expect(adapter.getTargets).toHaveBeenCalledTimes(3))
    const empty = { targets: [], samples: [], truncated: false }
    final.resolve(empty)
    await vi.waitFor(() =>
      expect(session.getSnapshot().targets.sessionsOverDepth?.data).toBe(empty),
    )
    expect(session.getSnapshot().targets.sessionsOverDepth?.loading).toBe(false)
  })

  it("resumes report reads without waiting for hidden work and ignores its cleanup", async () => {
    const older = deferred<ChecksReportPayload | null>()
    const newer = deferred<ChecksReportPayload | null>()
    const final = deferred<ChecksReportPayload | null>()
    const { adapter, session, setVisible, changed } = setup(true, {
      getReport: vi
        .fn()
        .mockReturnValueOnce(older.promise)
        .mockReturnValueOnce(newer.promise)
        .mockReturnValueOnce(final.promise),
    })
    sessions.push(session)
    await vi.waitFor(() => expect(adapter.getReport).toHaveBeenCalledOnce())
    setVisible(false)
    setVisible(true)
    expect(adapter.getReport).toHaveBeenCalledTimes(2)
    older.reject(new Error("Cancelled"))
    await older.promise.catch(() => undefined)
    await Promise.resolve()
    changed()
    expect(adapter.getReport).toHaveBeenCalledTimes(2)
    expect(session.getSnapshot()).toMatchObject({ report: null, loading: true, error: false })
    newer.resolve(report(200))
    await vi.waitFor(() => expect(adapter.getReport).toHaveBeenCalledTimes(3))
    expect(session.getSnapshot().report?.estimatedTokenBurnBasisPoints).toBe(200)
    final.resolve(report(300))
    await vi.waitFor(() =>
      expect(session.getSnapshot().report?.estimatedTokenBurnBasisPoints).toBe(300),
    )
  })

  it("keeps initial failures distinct from a successful empty target list and allows retry", async () => {
    const { adapter, session } = setup(true, {
      getTargets: vi.fn().mockResolvedValueOnce(null),
    })
    sessions.push(session)
    await vi.waitFor(() => expect(session.getSnapshot().report).not.toBeNull())
    session.setTargetsVisible("sessionsOverDepth", true)
    await vi.waitFor(() =>
      expect(session.getSnapshot().targets.sessionsOverDepth).toEqual({
        data: null,
        loading: false,
        error: true,
      }),
    )
    const pending = deferred<BurnCheckTargetListPayload | null>()
    vi.mocked(adapter.getTargets).mockReturnValueOnce(pending.promise)
    session.loadTargets("sessionsOverDepth", true)
    expect(session.getSnapshot().targets.sessionsOverDepth).toEqual({
      data: null,
      loading: true,
      error: false,
    })
    const empty = { targets: [], samples: [], truncated: false }
    pending.resolve(empty)
    await vi.waitFor(() =>
      expect(session.getSnapshot().targets.sessionsOverDepth).toEqual({
        data: empty,
        loading: false,
        error: false,
      }),
    )
  })

  it("suspends hidden and inactive work and cancels only its own consumer", async () => {
    const { adapter, session, stop, setVisible, changed } = setup(false)
    sessions.push(session)
    await vi.waitFor(() => expect(adapter.getVisible).toHaveBeenCalled())
    expect(adapter.getReport).not.toHaveBeenCalled()
    setVisible(true)
    await vi.waitFor(() => expect(adapter.getReport).toHaveBeenCalledOnce())
    setVisible(false)
    changed()
    expect(adapter.getReport).toHaveBeenCalledOnce()
    stop()
    expect(adapter.cancelReport).toHaveBeenCalledWith(
      expect.stringMatching(/^main-burn-checks-/),
    )
  })

  it("coalesces refreshes, rejects stale hidden results, and reconciles on resume", async () => {
    const pending = deferred<ChecksReportPayload | null>()
    const { adapter, session, setVisible } = setup()
    sessions.push(session)
    await vi.waitFor(() => expect(session.getSnapshot().report).not.toBeNull())
    vi.mocked(adapter.getReport).mockReturnValueOnce(pending.promise)
    session.refresh()
    session.refresh()
    session.refresh()
    expect(adapter.getReport).toHaveBeenCalledTimes(2)
    setVisible(false)
    pending.resolve(report(900))
    await Promise.resolve()
    expect(session.getSnapshot().report?.estimatedTokenBurnBasisPoints).toBe(100)
    setVisible(true)
    await vi.waitFor(() => expect(adapter.getReport).toHaveBeenCalledTimes(3))
    expect(vi.mocked(adapter.getReport).mock.calls[2]?.[0]).not.toBe(
      vi.mocked(adapter.getReport).mock.calls[0]?.[0],
    )
  })

  it("publishes the first report while one changed event waits for a follow-up", async () => {
    const first = deferred<ChecksReportPayload | null>()
    const second = deferred<ChecksReportPayload | null>()
    const { adapter, session, changed } = setup(true, {
      getReport: vi.fn().mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise),
    })
    sessions.push(session)
    await vi.waitFor(() => expect(adapter.getReport).toHaveBeenCalledOnce())

    changed()
    changed()
    first.resolve(report(100))

    await vi.waitFor(() =>
      expect(session.getSnapshot()).toMatchObject({
        report: { estimatedTokenBurnBasisPoints: 100 },
        loading: false,
      }),
    )
    await vi.waitFor(() => expect(adapter.getReport).toHaveBeenCalledTimes(2))

    second.resolve(report(200))
    await vi.waitFor(() =>
      expect(session.getSnapshot().report?.estimatedTokenBurnBasisPoints).toBe(200),
    )
    expect(adapter.getReport).toHaveBeenCalledTimes(2)
  })

  it("retains report and target data after refresh failures", async () => {
    const { adapter, session } = setup()
    sessions.push(session)
    await vi.waitFor(() => expect(session.getSnapshot().report).not.toBeNull())
    session.loadTargets("oldModelUsage")
    await vi.waitFor(() =>
      expect(session.getSnapshot().targets.oldModelUsage?.data).not.toBeNull(),
    )
    vi.mocked(adapter.getReport).mockRejectedValueOnce(new Error("Unavailable"))
    vi.mocked(adapter.getTargets).mockRejectedValueOnce(new Error("Unavailable"))
    session.refresh()
    session.loadTargets("oldModelUsage", true)
    await vi.waitFor(() => expect(session.getSnapshot().error).toBe(true))
    await vi.waitFor(() =>
      expect(session.getSnapshot().targets.oldModelUsage?.error).toBe(true),
    )
    expect(session.getSnapshot().report?.estimatedTokenBurnBasisPoints).toBe(100)
    expect(session.getSnapshot().targets.oldModelUsage?.data).not.toBeNull()
  })

  it("loads targets only after a detector is requested", async () => {
    const { adapter, session } = setup()
    sessions.push(session)
    await vi.waitFor(() => expect(session.getSnapshot().report).not.toBeNull())
    expect(adapter.getTargets).not.toHaveBeenCalled()
    session.loadTargets("unusedSkills")
    await vi.waitFor(() => expect(adapter.getTargets).toHaveBeenCalledWith("unusedSkills"))
  })

  it("publishes the report before aggregate savings resolve", async () => {
    const pending =
      deferred<Awaited<ReturnType<BurnChecksControllerAdapter["getAggregateWins"]>>>()
    const { session } = setup(true, { getAggregateWins: vi.fn(() => pending.promise) })
    sessions.push(session)

    await vi.waitFor(() => expect(session.getSnapshot().report).not.toBeNull())
    expect(session.getSnapshot()).toMatchObject({
      aggregate: null,
      loading: false,
      error: false,
    })

    pending.resolve({ wins: [] })
    await vi.waitFor(() => expect(session.getSnapshot().aggregate).toEqual({ wins: [] }))
  })

  it("keeps the report available when aggregate savings fail", async () => {
    const { session } = setup(true, {
      getAggregateWins: vi.fn().mockRejectedValue(new Error("Unavailable")),
    })
    sessions.push(session)

    await vi.waitFor(() => expect(session.getSnapshot().report).not.toBeNull())
    expect(session.getSnapshot()).toMatchObject({
      aggregate: null,
      loading: false,
      error: false,
    })
  })

  it("relists targets when a check comes back into view", async () => {
    const { adapter, session } = setup()
    sessions.push(session)
    await vi.waitFor(() => expect(session.getSnapshot().report).not.toBeNull())
    session.setTargetsVisible("oldModelUsage", true)
    await vi.waitFor(() => expect(adapter.getTargets).toHaveBeenCalledOnce())
    await vi.waitFor(() =>
      expect(session.getSnapshot().targets.oldModelUsage?.data).not.toBeNull(),
    )

    session.setTargetsVisible("oldModelUsage", false)
    session.setTargetsVisible("oldModelUsage", true)

    await vi.waitFor(() => expect(adapter.getTargets).toHaveBeenCalledTimes(2))
    // The earlier list stays on screen while the fresh one loads.
    expect(session.getSnapshot().targets.oldModelUsage?.data).not.toBeNull()
  })

  it("does not refresh targets after their check is collapsed", async () => {
    const { adapter, session } = setup()
    sessions.push(session)
    await vi.waitFor(() => expect(session.getSnapshot().report).not.toBeNull())
    session.setTargetsVisible("oldModelUsage", true)
    await vi.waitFor(() => expect(adapter.getTargets).toHaveBeenCalledOnce())
    session.setTargetsVisible("oldModelUsage", false)

    session.refresh()
    await vi.waitFor(() => expect(adapter.getReport).toHaveBeenCalledTimes(2))
    expect(adapter.getTargets).toHaveBeenCalledOnce()
  })

  it("does not publish a target result that completes after collapse", async () => {
    const pending = deferred<Awaited<ReturnType<BurnChecksControllerAdapter["getTargets"]>>>()
    const { adapter, session } = setup()
    sessions.push(session)
    await vi.waitFor(() => expect(session.getSnapshot().report).not.toBeNull())
    vi.mocked(adapter.getTargets).mockReturnValueOnce(pending.promise)

    session.setTargetsVisible("oldModelUsage", true)
    await vi.waitFor(() => expect(adapter.getTargets).toHaveBeenCalledOnce())
    session.setTargetsVisible("oldModelUsage", false)
    pending.resolve({ targets: [], samples: [], truncated: false })
    await pending.promise
    await Promise.resolve()

    expect(session.getSnapshot().targets.oldModelUsage?.data).toBeNull()
    expect(session.getSnapshot().targets.oldModelUsage?.loading).toBe(false)
  })

  it("does not record recurrence from automatic initial expansion", async () => {
    noteInteraction.mockClear()
    const { adapter, session } = setup()
    sessions.push(session)
    vi.mocked(adapter.getTargets).mockResolvedValue({
      targets: [
        {
          findingId: "finding",
          actionId: "action",
          finding: {
            detector: "oldModelUsage",
            agent: "claude-code",
            sourceFormat: "claudeJsonl",
            observation: "A finding recurred.",
            labels: [],
            omitted: 0,
          },
          display: {
            resourceKind: "model",
            resourceIdentity: "old-model",
            currentValue: "old-model",
            replacementValue: "new-model",
            scopeKind: "global",
            quantity: 1,
            quantityUnit: "turns",
            observationCount: 1,
            firstObservedAtMs: 1,
            lastObservedAtMs: 2,
            estimateMethod: "oldModelPriceDifference",
            estimatedOpportunity: null,
            estimatedTokenBurnBasisPoints: null,
            verificationLimit: "freshEvidenceFromSameSourceAndTarget",
          },
          occurrenceCount: 1,
          autoFix: { status: "available" },
          promptFix: { status: "available" },
          watch: {
            watchId: "watch",
            origin: "action",
            lifecycle: "recurred",
            verification: { status: "recurred", methodRevision: 1, evidenceRevision: "e2" },
            savings: { status: "pending" },
          },
          evidenceAvailable: false,
          coverageLimits: ["currentPublishedEvidenceOnly"],
          samples: [],
          expiresAtEpoch: 100,
        },
      ],
      samples: [],
      truncated: false,
    })
    await vi.waitFor(() => expect(session.getSnapshot().report).not.toBeNull())

    session.setTargetsVisible("oldModelUsage", true, false)
    await vi.waitFor(() => expect(adapter.getTargets).toHaveBeenCalledOnce())
    expect(noteInteraction).not.toHaveBeenCalledWith({
      kind: "burnCheckOutcomeObserved",
      outcome: "recurred",
      origin: "action",
    })

    session.setTargetsVisible("oldModelUsage", false)
    session.setTargetsVisible("oldModelUsage", true)
    expect(noteInteraction).toHaveBeenCalledWith({
      kind: "burnCheckOutcomeObserved",
      outcome: "recurred",
      origin: "action",
    })
  })

  it("does not record verified outcomes from retained target watches", async () => {
    noteInteraction.mockClear()
    const { adapter, session } = setup(true, {
      getReport: vi.fn().mockResolvedValue(passingReport()),
      getTargets: vi.fn().mockResolvedValue({
        targets: [
          {
            findingId: "historical-finding",
            watch: {
              origin: "action",
              verification: { status: "fixed" },
            },
          } as never,
        ],
        samples: [],
        truncated: false,
      }),
    })
    sessions.push(session)
    await vi.waitFor(() => expect(session.getSnapshot().report).not.toBeNull())

    session.setTargetsVisible("oldModelUsage", true)
    await vi.waitFor(() => expect(adapter.getTargets).toHaveBeenCalledOnce())

    expect(noteInteraction).not.toHaveBeenCalledWith(
      expect.objectContaining({ outcome: "verified" }),
    )
  })

  it("records only visible Burn Checks outcomes and deduplicates coarse results", async () => {
    noteInteraction.mockClear()
    const { adapter, session, setVisible } = setup(false, {
      getReport: vi.fn().mockResolvedValue(passingReport()),
    })
    sessions.push(session)
    vi.mocked(adapter.getAggregateWins).mockResolvedValue({
      wins: [
        {
          findingId: "private-win",
          remediationCycleId: "private-cycle",
          detector: "oldModelUsage",
          origin: "passive",
          display: {
            resourceKind: "model",
            resourceIdentity: null,
            currentValue: null,
            replacementValue: null,
            scopeKind: "global",
            quantity: 1,
            quantityUnit: "turns",
            observationCount: 1,
            firstObservedAtMs: 1,
            lastObservedAtMs: 2,
            estimateMethod: null,
            estimatedOpportunity: null,
            estimatedTokenBurnBasisPoints: null,
            verificationLimit: "freshEvidenceFromSameSourceAndTarget",
          },
          savings: {
            status: { status: "unavailable" },
            tokenSavings: null,
            apiEquivalentCostAvoidedUsd: null,
            improvementCount: 1,
            method: null,
          },
          verifiedBoundaryMs: 2,
          startsAtMs: 1,
          endsAtMs: 2,
        },
      ],
    })
    await vi.waitFor(() => expect(adapter.getVisible).toHaveBeenCalled())
    expect(noteInteraction).not.toHaveBeenCalled()

    setVisible(true)
    await vi.waitFor(() =>
      expect(noteInteraction).toHaveBeenCalledWith({
        kind: "burnCheckOutcomeObserved",
        outcome: "verified",
        origin: "passive",
      }),
    )
    session.refresh()
    await vi.waitFor(() => expect(adapter.getReport).toHaveBeenCalledTimes(2))
    expect(
      noteInteraction.mock.calls.filter(
        ([interaction]) => interaction.kind === "burnCheckOutcomeObserved",
      ),
    ).toHaveLength(1)
    expect(
      noteInteraction.mock.calls.flatMap(([interaction]) => Object.keys(interaction)),
    ).not.toContain("findingId")
  })

  it("records verified outcomes only for visible active unsnoozed Passed checks", async () => {
    noteInteraction.mockClear()
    const { session } = setup(true, {
      getReport: vi.fn().mockResolvedValue(passingReport()),
      getSnoozedDetectors: vi.fn().mockResolvedValue(new Set(["modelOverthinking"])),
      getAggregateWins: vi.fn().mockResolvedValue({
        wins: [
          {
            findingId: "active-finding",
            remediationCycleId: "active-cycle",
            detector: "oldModelUsage",
            origin: "action",
            display: {} as never,
            savings: {
              status: { status: "unavailable" },
              tokenSavings: null,
              apiEquivalentCostAvoidedUsd: null,
              improvementCount: null,
              method: null,
            },
            verifiedBoundaryMs: 2,
            startsAtMs: 1,
            endsAtMs: 2,
          },
          {
            findingId: "active-finding",
            remediationCycleId: "active-cycle",
            detector: "oldModelUsage",
            origin: "passive",
            display: {} as never,
            savings: {} as never,
            verifiedBoundaryMs: 3,
            startsAtMs: 1,
            endsAtMs: 3,
          },
          {
            findingId: "snoozed-finding",
            remediationCycleId: "snoozed-cycle",
            detector: "modelOverthinking",
            origin: "passive",
            display: {} as never,
            savings: {
              status: { status: "unavailable" },
              tokenSavings: null,
              apiEquivalentCostAvoidedUsd: null,
              improvementCount: null,
              method: null,
            },
            verifiedBoundaryMs: 2,
            startsAtMs: 1,
            endsAtMs: 2,
          },
        ],
      }),
    })
    sessions.push(session)

    await vi.waitFor(() => expect(session.getSnapshot().report).not.toBeNull())
    await vi.waitFor(() =>
      expect(noteInteraction).toHaveBeenCalledWith({
        kind: "burnCheckOutcomeObserved",
        outcome: "verified",
        origin: "action",
      }),
    )
    expect(
      noteInteraction.mock.calls.filter(
        ([interaction]) => interaction.kind === "burnCheckOutcomeObserved",
      ),
    ).toHaveLength(1)
    expect(noteInteraction).not.toHaveBeenCalledWith(
      expect.objectContaining({ outcome: "verified", origin: "passive" }),
    )
  })

  it("does not let an older snooze read expose a newly snoozed outcome", async () => {
    noteInteraction.mockClear()
    const older = deferred<ReadonlySet<"oldModelUsage">>()
    const newer = deferred<ReadonlySet<"oldModelUsage">>()
    const getSnoozedDetectors = vi
      .fn()
      .mockReturnValueOnce(older.promise)
      .mockReturnValueOnce(newer.promise)
    const { session, snoozesChanged } = setup(true, {
      getReport: vi.fn().mockResolvedValue(passingReport()),
      getSnoozedDetectors,
      getAggregateWins: vi.fn().mockResolvedValue({
        wins: [
          {
            findingId: "finding",
            remediationCycleId: "cycle",
            detector: "oldModelUsage",
            origin: "action",
            display: {} as never,
            savings: {} as never,
            verifiedBoundaryMs: 2,
            startsAtMs: 1,
            endsAtMs: 2,
          },
        ],
      }),
    })
    sessions.push(session)
    await vi.waitFor(() => expect(getSnoozedDetectors).toHaveBeenCalledOnce())
    snoozesChanged()
    newer.resolve(new Set(["oldModelUsage"]))
    await newer.promise
    older.resolve(new Set())
    await older.promise
    await Promise.resolve()

    expect(noteInteraction).not.toHaveBeenCalledWith(
      expect.objectContaining({ kind: "burnCheckOutcomeObserved" }),
    )
  })

  it("does not report outcomes when the latest snooze read fails", async () => {
    noteInteraction.mockClear()
    const { session } = setup(true, {
      getReport: vi.fn().mockResolvedValue(passingReport()),
      getSnoozedDetectors: vi.fn().mockRejectedValue(new Error("Unavailable")),
      getAggregateWins: vi.fn().mockResolvedValue({
        wins: [
          {
            findingId: "finding",
            remediationCycleId: "cycle",
            detector: "oldModelUsage",
            origin: "action",
            display: {} as never,
            savings: {} as never,
            verifiedBoundaryMs: 2,
            startsAtMs: 1,
            endsAtMs: 2,
          },
        ],
      }),
    })
    sessions.push(session)
    await vi.waitFor(() => expect(session.getSnapshot().report).not.toBeNull())
    await Promise.resolve()

    expect(noteInteraction).not.toHaveBeenCalledWith(
      expect.objectContaining({ kind: "burnCheckOutcomeObserved" }),
    )
  })

  it("does not report a Passed pair from a hidden or non-passing check", async () => {
    noteInteraction.mockClear()
    const { session } = setup(true, {
      getReport: vi.fn().mockResolvedValue(report(100)),
      getAggregateWins: vi.fn().mockResolvedValue({
        wins: [
          {
            findingId: "finding",
            remediationCycleId: "cycle",
            detector: "oldModelUsage",
            origin: "passive",
            display: {} as never,
            savings: {
              tokenSavings: null,
              apiEquivalentCostAvoidedUsd: null,
              improvementCount: null,
              method: null,
            },
            verifiedBoundaryMs: 2,
            startsAtMs: 1,
            endsAtMs: 2,
          },
        ],
      }),
    })
    sessions.push(session)

    await vi.waitFor(() => expect(session.getSnapshot().report).not.toBeNull())
    await Promise.resolve()
    expect(noteInteraction).not.toHaveBeenCalledWith(
      expect.objectContaining({ kind: "burnCheckOutcomeObserved" }),
    )
  })
})

import { expect, it, vi } from "vitest"
import type { CloudOngoingPort, DesktopCloudProjectGroup } from "../lib/cloud"
import { CloudSession } from "./CloudSession"
import { projectPagesByPort } from "./cloudProjectPages"
import {
  cloudProjectFixture,
  ongoingStatus,
  projectGroup,
} from "./__tests__/cloudProjectFixtures"

type ProjectPage = Awaited<ReturnType<CloudOngoingPort["groups"]>>

const firstCursor = { environment: "native", cwd: "/Example/First" }
const secondCursor = { environment: "native", cwd: "/Example/Second" }
const sourceRoot = {
  sourceKind: "claude_jsonl" as const,
  path: "/Example/claude/projects/studio",
}

function projectPage(
  groups: DesktopCloudProjectGroup[],
  nextCursor: ProjectPage["nextCursor"] = null,
): ProjectPage {
  return { groups, sourceRoots: [sourceRoot], nextCursor, partial: false }
}

it("waits for all five onboarding pages before showing repository totals", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.ongoing!.indexedGroups = vi.fn()
  const linked = projectGroup({ sessionCount: 30, repositoryWide: true })
  const other = projectGroup({ id: "other", sessionCount: 0 })
  const cursors = Array.from({ length: 4 }, (_, index) => ({
    environment: "native",
    cwd: `/Example/Page-${index + 2}`,
  }))
  let finish!: (page: ProjectPage) => void
  port.ongoing!.previewGroups = vi.fn(async () => ({
    ...projectPage([linked, other]),
    indexedCountsComplete: false,
  }))
  const indexedPage = (page: ProjectPage) => ({ ...page, indexedCountsComplete: true })
  ongoing.groups
    .mockResolvedValueOnce(indexedPage(projectPage([linked, other], cursors[0])))
    .mockResolvedValueOnce(indexedPage(projectPage([], cursors[1])))
    .mockResolvedValueOnce(indexedPage(projectPage([], cursors[2])))
    .mockResolvedValueOnce(
      indexedPage(projectPage([{ ...other, sessionCount: 24 }], cursors[3])),
    )
    .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))

  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(ongoing.groups).toHaveBeenCalledTimes(5))
    expect(session.getSnapshot().projects?.groups).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ id: linked.id, sessionCount: null }),
        expect.objectContaining({ id: other.id, sessionCount: null }),
      ]),
    )
    finish(indexedPage(projectPage([{ ...linked, sessionCount: 75 }])))
    await vi.waitFor(() => {
      expect(session.getSnapshot().projects?.groups).toEqual(
        expect.arrayContaining([
          expect.objectContaining({ id: linked.id, sessionCount: 105 }),
          expect.objectContaining({ id: other.id, sessionCount: 24 }),
        ]),
      )
    })
    expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([null, ...cursors])
    expect(port.ongoing!.indexedGroups).not.toHaveBeenCalled()
    expect(ongoing.enable).not.toHaveBeenCalled()
  } finally {
    stop()
  }
})

it("resumes stalled indexed counts without waiting for provider discovery", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.status.mockResolvedValue(
    ongoingStatus({ storageKnown: false, status: "storage_unavailable" }),
  )
  const linked = projectGroup({ sessionCount: 30, repositoryWide: true })
  const resolved = {
    ...projectPage([linked], firstCursor),
    indexedCountsComplete: true,
    policyGeneration: "1",
  }
  const deferred = { ...resolved, partial: true, retrySamePage: true }
  ongoing.groups.mockResolvedValue(deferred)
  port.ongoing!.previewGroups = vi.fn(async () => ({
    ...projectPage([linked]),
    indexedCountsComplete: false,
  }))
  const indexed = vi.fn<NonNullable<CloudOngoingPort["indexedGroups"]>>()
  indexed
    .mockResolvedValueOnce({
      ...projectPage([], secondCursor),
      indexedCountsComplete: true,
      policyGeneration: "1",
    })
    .mockResolvedValueOnce({ ...deferred, indexedCountsComplete: false })
    .mockResolvedValueOnce({
      ...projectPage([{ ...linked, sessionCount: 75 }]),
      indexedCountsComplete: true,
      policyGeneration: "1",
    })
  port.ongoing!.indexedGroups = indexed
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() =>
      expect(session.getSnapshot().projects?.groups[0]).toMatchObject({
        sessionCount: null,
        sessionCountStatus: "unavailable",
      }),
    )
    expect(session.folderInventoryPaused).toBe(true)
    expect(session.getSnapshot().ongoing?.storageKnown).toBe(false)
    session.selectProject(linked.id, false)
    ongoing.status.mockResolvedValue(ongoingStatus())
    window.dispatchEvent(new Event("focus"))
    await vi.waitFor(() =>
      expect(indexed.mock.calls.map(([, cursor]) => cursor)).toEqual([
        firstCursor,
        secondCursor,
        secondCursor,
      ]),
    )
    expect(ongoing.groups.mock.calls.every(([, cursor]) => cursor === null)).toBe(true)
    expect(session.getSnapshot().ongoing?.storageKnown).toBe(true)
    expect(session.getSnapshot().projects).toMatchObject({
      hasMore: true,
      choices: { [linked.id]: false },
      groups: [{ sessionCount: 105, sessionCountStatus: "verified" }],
    })
    expect(ongoing.enable).not.toHaveBeenCalled()
  } finally {
    stop()
  }
})

it.each([true, false])(
  "rechecks a verified total when an ordinary page changes (complete: %s)",
  async (indexedCountsComplete) => {
    const { port, ongoing } = cloudProjectFixture()
    const group = projectGroup({ sessionCount: 30 })
    const deferred = {
      ...projectPage([group], firstCursor),
      indexedCountsComplete: true,
      policyGeneration: "1",
      partial: true,
      retrySamePage: true,
    }
    ongoing.groups.mockResolvedValue(deferred)
    port.ongoing!.previewGroups = vi.fn(async () => projectPage([group]))
    const finalIndexPage = {
      ...projectPage([{ ...group, sessionCount: 75 }]),
      indexedCountsComplete: true,
      policyGeneration: "1",
    }
    let finish!: (page: ProjectPage) => void
    const indexed = vi
      .fn<NonNullable<CloudOngoingPort["indexedGroups"]>>()
      .mockResolvedValueOnce(finalIndexPage)
      .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
      .mockResolvedValueOnce(finalIndexPage)
    port.ongoing!.indexedGroups = indexed
    const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
    const stop = session.subscribe(vi.fn())
    try {
      await vi.waitFor(() => expect(session.folderInventoryPaused).toBe(true))
      expect(session.getSnapshot().projects?.groups[0]).toMatchObject({
        sessionCount: 105,
        sessionCountStatus: "verified",
      })
      ongoing.groups.mockResolvedValue({
        ...deferred,
        groups: [{ ...group, captureSessionCount: 99 }],
      })
      await session.retryFolderScope()
      expect(indexed).toHaveBeenCalledTimes(1)
      ongoing.groups.mockResolvedValue({
        ...deferred,
        indexedCountsComplete,
        groups: [{ ...group, sessionCount: 31 }],
      })
      const retry = session.retryFolderScope()
      await vi.waitFor(() => expect(finish).toBeTypeOf("function"))
      expect(session.getSnapshot().projects?.groups[0]).toMatchObject({
        sessionCount: 105,
        sessionCountStatus: "last-checked",
      })
      finish(
        indexedCountsComplete
          ? finalIndexPage
          : { ...deferred, groups: [{ ...group, sessionCount: 31 }] },
      )
      await retry
      expect(session.getSnapshot().projects?.groups[0]).toMatchObject({
        sessionCount: 106,
        sessionCountStatus: "verified",
      })
    } finally {
      stop()
    }
  },
)

it("restarts onboarding at page one when the indexed continuation resets its policy", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup({ sessionCount: 30 })
  const deferred = {
    ...projectPage([group], firstCursor),
    indexedCountsComplete: true,
    policyGeneration: "1",
    partial: true,
    retrySamePage: true,
  }
  let policyReset = false
  ongoing.groups.mockImplementation(async () =>
    policyReset
      ? {
          ...projectPage([{ ...group, sessionCount: 42 }]),
          indexedCountsComplete: true,
          policyGeneration: "2",
        }
      : deferred,
  )
  port.ongoing!.previewGroups = vi.fn(async () => projectPage([group]))
  const indexed = vi.fn<NonNullable<CloudOngoingPort["indexedGroups"]>>(async () => {
    policyReset = true
    return {
      ...projectPage([]),
      indexedCountsComplete: false,
      policyGeneration: null,
      partial: true,
    }
  })
  port.ongoing!.indexedGroups = indexed
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() =>
      expect(session.getSnapshot().projects?.groups[0]).toMatchObject({
        sessionCount: 42,
        sessionCountStatus: "verified",
      }),
    )
    expect(indexed.mock.calls.map(([, cursor]) => cursor)).toEqual([firstCursor])
    expect(ongoing.groups.mock.calls.every(([, cursor]) => cursor === null)).toBe(true)
  } finally {
    stop()
  }
})

it("recounts when a later incomplete provider reply changes a count during the same read", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup({ sessionCount: 30 })
  const deferred = {
    ...projectPage([group], firstCursor),
    indexedCountsComplete: true,
    partial: true,
    retrySamePage: true,
  }
  const later = {
    ...projectPage([{ ...group, sessionCount: 75 }]),
    indexedCountsComplete: true,
  }
  const changed = { ...deferred, groups: [{ ...group, sessionCount: 31 }] }
  ongoing.groups
    .mockResolvedValueOnce(deferred)
    .mockResolvedValueOnce(deferred)
    .mockResolvedValue({ ...changed, indexedCountsComplete: false })
  port.ongoing!.previewGroups = vi.fn(async () => projectPage([group]))
  let finish!: (page: ProjectPage) => void
  port.ongoing!.indexedGroups = vi
    .fn<NonNullable<CloudOngoingPort["indexedGroups"]>>()
    .mockResolvedValueOnce(later)
    .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
    .mockResolvedValue(later)
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(finish).toBeTypeOf("function"))
    expect(session.getSnapshot().projects?.groups[0]).toMatchObject({
      sessionCount: 105,
      sessionCountStatus: "last-checked",
    })
    finish(changed)
    await vi.waitFor(() =>
      expect(session.getSnapshot().projects?.groups[0]).toMatchObject({
        sessionCount: 106,
        sessionCountStatus: "verified",
      }),
    )
  } finally {
    stop()
  }
})

it("retains a folder row while honoring a complete empty count reply", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup({ sessionCount: 30 })
  const deferred = {
    ...projectPage([group]),
    indexedCountsComplete: true,
    partial: true,
    retrySamePage: true,
  }
  ongoing.groups.mockResolvedValueOnce(deferred).mockResolvedValue({ ...deferred, groups: [] })
  port.ongoing!.previewGroups = vi.fn(async () => projectPage([group]))
  port.ongoing!.indexedGroups = vi.fn()
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() =>
      expect(session.getSnapshot().projects?.groups[0]).toMatchObject({
        id: group.id,
        sessionCount: 0,
        sessionCountStatus: "verified",
      }),
    )
    expect(port.ongoing!.indexedGroups).not.toHaveBeenCalled()
  } finally {
    stop()
  }
})

it("invalidates the picker when index-only discovery loses account authority", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup()
  ongoing.groups.mockResolvedValue({
    ...projectPage([group], firstCursor),
    indexedCountsComplete: true,
    partial: true,
    retrySamePage: true,
  })
  port.ongoing!.previewGroups = vi.fn(async () => projectPage([group]))
  port.ongoing!.indexedGroups = vi.fn().mockRejectedValue("Cloud account changed.")
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() =>
      expect(session.getSnapshot().projects).toMatchObject({
        scopeInvalid: true,
        error: "Cloud access changed. Check your sign-in or workspace access.",
      }),
    )
  } finally {
    stop()
  }
})

it("bounds repeated attempts on a single indexed page and resumes it on retry", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup({ sessionCount: 30 })
  ongoing.groups.mockResolvedValue({
    ...projectPage([group], firstCursor),
    indexedCountsComplete: true,
    policyGeneration: "1",
    partial: true,
    retrySamePage: true,
  })
  port.ongoing!.previewGroups = vi.fn(async () => projectPage([group]))
  let attempts = 0
  const indexed = vi.fn<NonNullable<CloudOngoingPort["indexedGroups"]>>(async () => {
    const finished = ++attempts > 32
    return {
      ...projectPage(finished ? [{ ...group, sessionCount: 75 }] : []),
      indexedCountsComplete: finished,
      policyGeneration: "1",
      retrySamePage: !finished,
      scanAdvanced: !finished,
    }
  })
  port.ongoing!.indexedGroups = indexed
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(session.folderInventoryPaused).toBe(true))
    expect(indexed).toHaveBeenCalledTimes(32)
    expect(session.getSnapshot().projects?.groups[0]).toMatchObject({
      sessionCount: null,
      sessionCountStatus: "unavailable",
    })
    const retry = session.retryFolderScope()
    expect(session.retryFolderScope()).toBe(retry)
    await retry
    expect(indexed).toHaveBeenCalledTimes(33)
    expect(session.getSnapshot().projects?.groups[0]).toMatchObject({
      sessionCount: 105,
      sessionCountStatus: "verified",
    })
  } finally {
    stop()
  }
})

it.each(["ordinary", "index-only", "stalled"] as const)(
  "handles a first-load %s continuation after the foreground timer",
  async (mode) => {
    const { port, ongoing } = cloudProjectFixture()
    const linked = projectGroup({ sessionCount: 30, repositoryWide: true })
    const main = { ...linked, sessionCount: 75 }
    const other = projectGroup({ id: "later", sessionCount: 24 })
    const indexedPage = (page: ProjectPage) => ({ ...page, indexedCountsComplete: true })
    let finish!: (page: ProjectPage) => void
    ongoing.groups
      .mockResolvedValueOnce(indexedPage(projectPage([linked], firstCursor)))
      .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
      .mockResolvedValue(indexedPage(projectPage([main])))
    port.ongoing!.previewGroups = vi.fn(async () => projectPage([linked]))
    let indexPages = 0
    const indexed = vi.fn<NonNullable<CloudOngoingPort["indexedGroups"]>>(async () => {
      if (mode === "stalled") return { ...projectPage([]), indexedCountsComplete: false }
      if (++indexPages > 33) return indexedPage(projectPage([main]))
      return indexedPage(
        projectPage(indexPages === 1 ? [other] : [], {
          environment: "native",
          cwd: `/Example/Count-${indexPages}`,
        }),
      )
    })
    port.ongoing!.indexedGroups = indexed
    vi.useFakeTimers()
    const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
    const stop = session.subscribe(vi.fn())
    try {
      await vi.advanceTimersByTimeAsync(7_000)
      expect(session.getSnapshot().projects).toMatchObject({
        foregroundElapsed: true,
        groups: [{ id: linked.id, sessionCountStatus: "checking" }],
      })
      expect(session.folderInventoryPaused).toBe(false)
      finish({
        ...projectPage([other], secondCursor),
        indexedCountsComplete: mode === "ordinary",
        partial: mode !== "ordinary",
        retrySamePage: mode !== "ordinary",
      })
      await vi.advanceTimersByTimeAsync(0)
      expect(session.getSnapshot().projects?.groups).toMatchObject([
        {
          id: linked.id,
          sessionCount: mode === "stalled" ? null : 105,
          sessionCountStatus: mode === "stalled" ? "unavailable" : "verified",
        },
        {
          id: other.id,
          sessionCount: mode === "stalled" ? null : 24,
          sessionCountStatus: mode === "stalled" ? "unavailable" : "verified",
        },
      ])
      expect(indexed).toHaveBeenCalledTimes(
        mode === "ordinary" ? 0 : mode === "stalled" ? 1 : 34,
      )
      expect(session.folderInventoryPaused).toBe(mode !== "ordinary")
      expect(ongoing.enable).not.toHaveBeenCalled()
    } finally {
      stop()
      vi.useRealTimers()
    }
  },
)

it("finishes the independent count when an incomplete last page has no retry flag", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup({ sessionCount: 30 })
  const complete = {
    ...projectPage([{ ...group, sessionCount: 105 }]),
    indexedCountsComplete: true,
  }
  const indexed = vi.fn(async () => complete)
  port.ongoing!.indexedGroups = indexed
  port.ongoing!.previewGroups = vi.fn(async () => projectPage([group]))
  ongoing.groups.mockResolvedValue({ ...projectPage([group]), indexedCountsComplete: false })
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() =>
      expect(session.getSnapshot().projects?.groups[0]).toMatchObject({
        sessionCount: 105,
        sessionCountStatus: "verified",
      }),
    )
    expect(indexed).toHaveBeenCalledOnce()
  } finally {
    stop()
  }
})

it("reverifies scope before retrying a speculative onboarding cursor", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup()
  const complete = { ...projectPage([group]), indexedCountsComplete: true }
  port.ongoing!.indexedGroups = vi.fn()
  port.ongoing!.previewGroups = vi.fn(async () => projectPage([group]))
  ongoing.groups
    .mockResolvedValueOnce(complete)
    .mockResolvedValueOnce({ ...complete, nextCursor: firstCursor })
    .mockResolvedValueOnce(complete)
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() =>
      expect(session.getSnapshot().projects?.groups[0]?.sessionCountStatus).toBe("verified"),
    )
    vi.mocked(port.workspaces!).mockRejectedValueOnce(new Error("Synthetic workspace outage"))
    await session.loadProjects(false, false)
    expect(session.getSnapshot().projects?.refreshError).toBeTruthy()
    await session.retryFolderScope()
    expect(port.workspaces).toHaveBeenCalledTimes(3)
    expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([null, null, null])
    expect(session.getSnapshot().projects?.groups[0]?.sessionCountStatus).toBe("verified")
  } finally {
    stop()
  }
})

it("shows the last verified count during refresh and clears it on a policy change", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.ongoing!.indexedGroups = vi.fn()
  const group = projectGroup({ sessionCount: 105 })
  const page = (
    sessionCount: number,
    policyGeneration: string,
    cursor = null as ProjectPage["nextCursor"],
  ) => ({
    ...projectPage([{ ...group, sessionCount }], cursor),
    indexedCountsComplete: true,
    policyGeneration,
  })
  let changePolicy!: (page: ProjectPage) => void
  let finish!: (page: ProjectPage) => void
  port.ongoing!.previewGroups = vi.fn(async () => ({
    ...projectPage([group]),
    indexedCountsComplete: false,
  }))
  ongoing.groups
    .mockResolvedValueOnce(page(105, "1"))
    .mockResolvedValueOnce(page(30, "1", firstCursor))
    .mockImplementationOnce(() => new Promise((resolve) => (changePolicy = resolve)))
    .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() =>
      expect(session.getSnapshot().projects?.groups[0]).toMatchObject({
        sessionCount: 105,
        sessionCountStatus: "verified",
      }),
    )
    const refresh = session.loadProjects()
    await vi.waitFor(() => expect(changePolicy).toBeTypeOf("function"))
    expect(session.getSnapshot().projects?.groups[0]).toMatchObject({
      sessionCount: 105,
      sessionCountStatus: "last-checked",
    })
    changePolicy(page(12, "2"))
    await vi.waitFor(() => expect(finish).toBeTypeOf("function"))
    expect(session.getSnapshot().projects?.groups[0]).toMatchObject({
      sessionCount: null,
      sessionCountStatus: "checking",
    })
    finish(page(12, "2"))
    await refresh
    expect(session.getSnapshot().projects?.groups[0]).toMatchObject({
      sessionCount: 12,
      sessionCountStatus: "verified",
    })
    expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
      null,
      null,
      firstCursor,
      null,
    ])
  } finally {
    stop()
  }
})

it("loads every Settings page in cursor order without saving folder choices", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const first = projectGroup({ sessionCount: 3, captureSessionCount: 99 })
  const later = projectGroup({ id: "later", sessionCount: 8 })
  ongoing.groups
    .mockResolvedValueOnce(projectPage([first], firstCursor))
    .mockResolvedValueOnce(projectPage([later], secondCursor))
    .mockResolvedValueOnce(projectPage([{ ...first, sessionCount: 4 }]))
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(0)
    expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
      null,
      firstCursor,
      secondCursor,
    ])
    expect(ongoing.status).toHaveBeenCalledOnce()
    expect(port.workspaces).toHaveBeenCalledOnce()
    expect(session.getSnapshot().projects).toMatchObject({
      loaded: true,
      loading: false,
      hasMore: false,
      paging: undefined,
      groups: [
        { id: "studio", sessionCount: 7 },
        { id: "later", sessionCount: 8 },
      ],
    })
    expect(ongoing.enable).not.toHaveBeenCalled()
    expect(ongoing.setProject).not.toHaveBeenCalled()
    expect(ongoing.backfill).not.toHaveBeenCalled()
    expect(port.save).not.toHaveBeenCalled()
  } finally {
    stop()
    vi.useRealTimers()
  }
})

it.each([null, "2"])(
  "restarts at page one when page two reports policy %s",
  async (policyGeneration) => {
    const { port, ongoing } = cloudProjectFixture()
    const stale = projectGroup()
    const replacement = projectGroup({ id: "replacement" })
    let finish!: (page: ProjectPage) => void
    ongoing.groups
      .mockResolvedValueOnce({ ...projectPage([stale], firstCursor), policyGeneration: "1" })
      .mockResolvedValueOnce({
        ...projectPage(policyGeneration ? [replacement] : []),
        partial: !policyGeneration,
        policyGeneration,
      })
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            finish = resolve
          }),
      )
    const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
    const stop = session.subscribe(vi.fn())
    try {
      await vi.waitFor(() => expect(ongoing.groups).toHaveBeenCalledTimes(3))
      expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
        null,
        firstCursor,
        null,
      ])
      const display = session.getSnapshot()
      expect(display.projects?.groups).toMatchObject([
        {
          id: stale.id,
          previouslyEligible: true,
          captureSupported: false,
          discoveryStale: true,
        },
      ])
      expect(await session.changeSettingsFolder(display, stale.id, "synthetic-personal")).toBe(
        false,
      )
      await session.startSync(display)
      expect(ongoing.enable).not.toHaveBeenCalled()
      expect(ongoing.setProject).not.toHaveBeenCalled()
      finish({ ...projectPage([replacement]), policyGeneration: "2" })
      await vi.waitFor(() =>
        expect(session.getSnapshot().projects?.groups).toMatchObject([
          { id: replacement.id, captureSupported: true },
        ]),
      )
    } finally {
      stop()
    }
  },
)

it("records the empty first page's policy and restarts when the retry changes policy", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const cached = projectGroup()
  const replacement = projectGroup({ id: "replacement" })
  ongoing.groups.mockResolvedValue({ ...projectPage([cached]), policyGeneration: "1" })
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() =>
      expect(session.getSnapshot().projects?.groups).toMatchObject([
        { id: cached.id, captureSupported: true },
      ]),
    )
    ongoing.groups.mockClear()
    let recordedGeneration: string | null | undefined
    ongoing.groups
      .mockResolvedValueOnce({
        ...projectPage([]),
        partial: true,
        retrySamePage: true,
        policyGeneration: "2",
      })
      .mockImplementationOnce(async () => {
        recordedGeneration = projectPagesByPort
          .get(port)
          ?.pages.pages.get("null")?.policyGeneration
        return { ...projectPage([cached]), policyGeneration: "3" }
      })
      .mockResolvedValue({ ...projectPage([replacement]), policyGeneration: "3" })

    await session.loadProjects()
    expect(recordedGeneration).toBe("2")
    expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([null, null, null])
    expect(session.getSnapshot().projects?.groups).toMatchObject([
      { id: replacement.id, captureSupported: true },
    ])
    expect(ongoing.enable).not.toHaveBeenCalled()
  } finally {
    stop()
  }
})

it("keeps Settings choices unselected when the port supports onboarding previews", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup({ githubOrganization: "example-org" })
  const page = projectPage([group])
  const previewGroups = vi.fn(async () => page)
  port.ongoing!.previewGroups = previewGroups
  port.workspaces = vi.fn(async () => [
    { id: "synthetic-personal", name: "Personal", kind: "personal" as const },
    {
      id: "example-team",
      name: "Example Team",
      kind: "team" as const,
      githubOrganization: { subject: "42", login: "example-org" },
    },
  ])
  ongoing.groups.mockResolvedValue(page)
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() =>
      expect(session.getSnapshot().projects).toMatchObject({
        loaded: true,
        choices: { studio: false },
        targets: {},
      }),
    )
    expect(session.getSnapshot().projects?.suggestedProjectIds?.size).toBe(0)
    expect(previewGroups).not.toHaveBeenCalled()
    expect(port.save).not.toHaveBeenCalled()
  } finally {
    stop()
  }
})

it("keeps Team suggestions until a folder check is complete", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup({ githubOrganization: "example-org" })
  const otherPath = "/Example/Other"
  const other = projectGroup({
    id: "other",
    label: "Other",
    path: otherPath,
    folderPaths: [otherPath],
    projects: [{ ...group.projects[0]!, projectPath: otherPath }],
  })
  const page = projectPage([group])
  port.ongoing!.previewGroups = vi.fn(async () => page)
  port.workspaces = vi.fn(async () => [
    { id: "synthetic-personal", name: "Personal", kind: "personal" as const },
    {
      id: "example-team",
      name: "Example Team",
      kind: "team" as const,
      githubOrganization: { subject: "42", login: "example-org" },
    },
  ])
  ongoing.groups.mockResolvedValue(page)
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() =>
      expect(session.getSnapshot().projects?.suggestedProjectIds).toEqual(new Set([group.id])),
    )
    const missing = projectPage([])
    ongoing.groups.mockResolvedValue({ ...projectPage([other]), partial: true })
    await session.loadProjects()
    expect(session.getSnapshot().projects).toMatchObject({
      partial: true,
      suggestedProjectIds: new Set([group.id]),
      choices: { [group.id]: true },
      targets: { [group.id]: "example-team" },
    })
    session.selectProject(other.id, true, "synthetic-personal")
    expect(session.getSnapshot().projects?.targets?.[group.id]).toBe("example-team")
    await session.startSync()
    expect(ongoing.enable).not.toHaveBeenCalled()
    session.selectProject(other.id, false)

    ongoing.groups.mockResolvedValue(projectPage([{ ...group, groupingComplete: false }]))
    await session.loadProjects()
    expect(session.getSnapshot().projects).toMatchObject({
      partial: false,
      hasMore: false,
      groups: expect.arrayContaining([
        expect.objectContaining({
          id: group.id,
          discoveryStale: true,
          confirmationPending: true,
        }),
      ]),
      suggestedProjectIds: new Set([group.id]),
      choices: { [group.id]: true },
      targets: { [group.id]: "example-team" },
    })
    expect(session.onboardingSelectionNeedsReview).toBe(true)
    await session.startSync()
    expect(ongoing.enable).not.toHaveBeenCalled()
    expect(ongoing.setProject).not.toHaveBeenCalled()

    ongoing.groups.mockResolvedValue({ ...page, partial: true })
    await session.loadProjects()
    expect(session.getSnapshot().projects?.suggestedProjectIds).toEqual(new Set([group.id]))
    expect(session.onboardingSelectionNeedsReview).toBe(false)

    ongoing.groups.mockResolvedValue(missing)
    await session.loadProjects()
    expect(session.getSnapshot().projects?.suggestedProjectIds).toEqual(new Set())
  } finally {
    stop()
  }
})

it("keeps verified Settings choices usable while later folders load", async () => {
  const { port, ongoing } = cloudProjectFixture()
  let finish!: (page: ProjectPage) => void
  ongoing.groups
    .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
    .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(0)
    expect(session.getSnapshot().projects).toMatchObject({
      loaded: true,
      loading: false,
      paging: "loading",
      groups: [{ id: "studio", sessionCount: null }],
    })
    session.selectProject("studio", false)
    finish(projectPage([projectGroup({ id: "later" })]))
    await vi.advanceTimersByTimeAsync(0)
    expect(session.getSnapshot().projects).toMatchObject({
      hasMore: false,
      paging: undefined,
      choices: { studio: false, later: true },
    })
    expect(ongoing.enable).not.toHaveBeenCalled()
  } finally {
    stop()
    vi.useRealTimers()
  }
})

it.each(["same", "changed"] as const)(
  "refreshes the full Settings chain with %s page boundaries without a smaller intermediate count",
  async (boundary) => {
    const { port, ongoing } = cloudProjectFixture()
    const first = projectGroup({ sessionCount: 3 })
    const oldWorktree = "/Example/old-worktree"
    const oldContribution = {
      ...first,
      sessionCount: 4,
      folderPaths: [...first.folderPaths, oldWorktree],
      projects: [...first.projects, { ...first.projects[0]!, projectPath: oldWorktree }],
    }
    const later = projectGroup({ id: "later", sessionCount: 8 })
    let finish!: (page: ProjectPage) => void
    ongoing.groups
      .mockResolvedValueOnce(projectPage([first], firstCursor))
      .mockResolvedValueOnce(projectPage([oldContribution, later]))
      .mockResolvedValueOnce(
        projectPage([{ ...first, sessionCount: 5 }], {
          ...firstCursor,
          cwd: boundary === "changed" ? "/Example/NewBoundary" : firstCursor.cwd,
        }),
      )
      .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
    vi.useFakeTimers()
    const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
    const counts: (number | null | undefined)[] = []
    const stop = session.subscribe(() =>
      counts.push(
        session.getSnapshot().projects?.groups.find(({ id }) => id === "studio")?.sessionCount,
      ),
    )
    try {
      await vi.advanceTimersByTimeAsync(0)
      expect(session.getSnapshot().projects?.groups[0]?.sessionCount).toBe(7)
      const previousRevision = session.getSnapshot().contextRevision
      counts.length = 0
      const refresh = session.loadProjects()
      await vi.advanceTimersByTimeAsync(0)
      expect(session.getSnapshot().projects).toMatchObject({
        paging: "loading",
        groups: [
          { id: "studio", sessionCount: 7 },
          {
            id: "later",
            discoveryStale: true,
            captureSupported: false,
          },
        ],
      })
      expect(
        session.getSnapshot().projects?.groups[0]?.memberPaths?.includes(oldWorktree),
      ).toBe(true)
      expect(session.getSnapshot().contextRevision).toBeGreaterThan(previousRevision)
      expect(
        await session.changeSettingsFolder(
          session.getSnapshot(),
          "later",
          "synthetic-personal",
        ),
      ).toBe(false)
      expect(ongoing.enable).not.toHaveBeenCalled()
      finish(projectPage([{ ...first, sessionCount: 6 }, later]))
      await refresh
      expect(ongoing.groups).toHaveBeenCalledTimes(4)
      expect(session.getSnapshot().projects).toMatchObject({
        hasMore: false,
        groups: [
          { id: "studio", sessionCount: 11 },
          { id: "later", sessionCount: 8, discoveryStale: false },
        ],
      })
      expect(counts.every((count) => count === 7 || count === 11)).toBe(true)
    } finally {
      stop()
      vi.useRealTimers()
    }
  },
)

it.each([true, false])(
  "continues through an empty partial Settings page (first: %s)",
  async (first) => {
    const { port, ongoing } = cloudProjectFixture()
    const empty = (next: ProjectPage["nextCursor"]) => ({
      ...projectPage([], next),
      sourceRoots: [],
      partial: true,
    })
    ongoing.groups
      .mockResolvedValueOnce(
        first ? empty(firstCursor) : projectPage([projectGroup()], firstCursor),
      )
      .mockResolvedValueOnce(
        first ? projectPage([projectGroup()], secondCursor) : empty(secondCursor),
      )
      .mockResolvedValueOnce(projectPage([projectGroup({ id: "later" })]))
    vi.useFakeTimers()
    const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
    const stop = session.subscribe(vi.fn())
    try {
      await vi.advanceTimersByTimeAsync(0)
      expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
        null,
        firstCursor,
        secondCursor,
      ])
      expect(session.getSnapshot().projects).toMatchObject({
        hasMore: false,
        partial: true,
        groups: [{ id: "studio" }, { id: "later" }],
      })
    } finally {
      stop()
      vi.useRealTimers()
    }
  },
)

it("bounds a listing across different cursors and keeps the unfinished page available", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup()
  let turns = 0
  ongoing.groups.mockImplementation(async () => {
    const cursor = { ...firstCursor, cwd: `/Example/Page-${++turns}` }
    await new Promise((resolve) => setTimeout(resolve, 5_000))
    return projectPage([group], cursor)
  })
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(119_999)
    expect(turns).toBe(24)
    expect(session.getSnapshot().projects?.refreshError).toBeUndefined()
    await vi.advanceTimersByTimeAsync(30_001)
    expect(turns).toBe(24)
    expect(session.getSnapshot().projects).toMatchObject({
      hasMore: true,
      refreshError: "Could not check session folders.",
    })
  } finally {
    stop()
    vi.useRealTimers()
  }
})

it("stops Settings paging after the bounded same-page recheck and exposes recovery", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups.mockResolvedValue({
    ...projectPage([projectGroup()]),
    partial: true,
    retrySamePage: true,
  })
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(150)
    expect(ongoing.groups).toHaveBeenCalledTimes(2)
    expect(session.getSnapshot().projects).toMatchObject({
      loaded: true,
      hasMore: true,
      paging: undefined,
      error: null,
      refreshError: "Could not check session folders.",
    })
    await vi.advanceTimersByTimeAsync(30_000)
    expect(ongoing.groups).toHaveBeenCalledTimes(2)
    session.selectProject("studio", false)
    expect(session.getSnapshot().projects?.choices.studio).toBe(false)
  } finally {
    stop()
    vi.useRealTimers()
  }
})

it("retries a failed Settings page without skipping or duplicating its cursor", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups
    .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
    .mockRejectedValueOnce(new Error("Synthetic folder read failure"))
    .mockResolvedValueOnce(projectPage([projectGroup({ id: "later" })]))
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(150)
    expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
      null,
      firstCursor,
      firstCursor,
    ])
    expect(session.getSnapshot().projects).toMatchObject({
      hasMore: false,
      error: null,
      groups: [{ id: "studio" }, { id: "later" }],
    })
    expect(session.getSnapshot().projects?.refreshError).toBeUndefined()
  } finally {
    stop()
    vi.useRealTimers()
  }
})

it("rechecks a cached deferred later page when Settings retries folder discovery", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const first = projectPage([projectGroup()], firstCursor)
  const deferred = {
    ...projectPage([projectGroup({ id: "later" })]),
    partial: true,
    retrySamePage: true,
  }
  ongoing.groups
    .mockResolvedValueOnce(first)
    .mockResolvedValueOnce(deferred)
    .mockResolvedValueOnce(deferred)
    .mockResolvedValueOnce(first)
    .mockResolvedValueOnce({ ...deferred, retrySamePage: false, partial: false })
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(150)
    expect(session.getSnapshot().projects?.refreshError).toBe(
      "Could not check session folders.",
    )
    await session.retryFolderScope()
    expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
      null,
      firstCursor,
      firstCursor,
      null,
      firstCursor,
    ])
    expect(session.getSnapshot().projects).toMatchObject({
      hasMore: false,
      paging: undefined,
      groups: [{ id: "studio" }, { id: "later" }],
    })
    expect(session.getSnapshot().projects?.refreshError).toBeUndefined()
  } finally {
    stop()
    vi.useRealTimers()
  }
})

it("keeps loaded Settings folders and reports a failed later page after retries stop", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups
    .mockRejectedValue(new Error("Synthetic folder read failure"))
    .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(3_550)
    expect(ongoing.groups).toHaveBeenCalledTimes(6)
    expect(session.getSnapshot().projects).toMatchObject({
      loaded: true,
      hasMore: true,
      paging: undefined,
      error: null,
      refreshError: "Could not check session folders.",
      groups: [{ id: "studio" }],
    })
    await vi.advanceTimersByTimeAsync(30_000)
    expect(ongoing.groups).toHaveBeenCalledTimes(6)
    session.selectProject("studio", false)
    expect(session.getSnapshot().projects?.choices.studio).toBe(false)
  } finally {
    stop()
    vi.useRealTimers()
  }
})

it("resumes Settings after a hidden pending page releases without overlapping reads", async () => {
  const { port, ongoing } = cloudProjectFixture()
  let finish!: (page: ProjectPage) => void
  ongoing.groups
    .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
    .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
    .mockResolvedValueOnce(projectPage([projectGroup({ id: "later" })], secondCursor))
    .mockResolvedValueOnce(projectPage([projectGroup({ id: "last" })]))
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(0)
    session.setVisible(false)
    await vi.advanceTimersByTimeAsync(0)
    session.setVisible(true)
    await vi.advanceTimersByTimeAsync(0)
    expect(ongoing.groups).toHaveBeenCalledTimes(2)
    finish(projectPage([projectGroup({ id: "ignored" })], secondCursor))
    await vi.advanceTimersByTimeAsync(0)
    expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
      null,
      firstCursor,
      firstCursor,
      secondCursor,
    ])
    expect(session.getSnapshot().projects).toMatchObject({
      hasMore: false,
      paging: undefined,
      groups: [{ id: "studio" }, { id: "later" }, { id: "last" }],
    })
  } finally {
    stop()
    vi.useRealTimers()
  }
})

it.each(["same", "changed"] as const)(
  "keeps Settings paging scoped to the %s account during a save",
  async (account) => {
    const { port, ongoing, emit } = cloudProjectFixture()
    const savedPolicy = ongoingStatus({
      status: "ready",
      consentVersion: "desktop-project-sync-v1",
      projectChoices: { studio: false },
    })
    ongoing.status.mockResolvedValue(savedPolicy)
    let finishPage!: (page: ProjectPage) => void
    let finishRetry!: (page: ProjectPage) => void
    let finishSave!: (status: typeof savedPolicy) => void
    ongoing.groups
      .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
      .mockImplementationOnce(() => new Promise((resolve) => (finishPage = resolve)))
      .mockImplementationOnce(() => new Promise((resolve) => (finishRetry = resolve)))
      .mockResolvedValueOnce(projectPage([projectGroup({ id: "second-account-folder" })]))
    ongoing.setProject.mockImplementationOnce(
      () => new Promise((resolve) => (finishSave = resolve)),
    )
    vi.useFakeTimers()
    const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
    const stop = session.subscribe(vi.fn())
    try {
      await vi.advanceTimersByTimeAsync(0)
      const save = session.setSavedProject(session.getSnapshot(), "studio", true)
      await vi.advanceTimersByTimeAsync(0)
      expect(ongoing.setProject).toHaveBeenCalledOnce()
      expect(session.getSnapshot().busy).toBe(true)
      finishPage(projectPage([projectGroup({ id: "ignored" })], secondCursor))
      await vi.advanceTimersByTimeAsync(0)
      expect(session.getSnapshot().busy).toBe(true)
      expect(session.getSnapshot().projects?.paging).toBe("loading")
      expect(ongoing.groups).toHaveBeenCalledTimes(3)
      if (account === "changed")
        emit({
          identity: { id: "second-account", login: "Second" },
          destination: { id: "second-personal", kind: "personal", name: "Personal" },
        })
      finishSave({
        ...savedPolicy,
        projects: projectGroup().projects,
        projectChoices: { studio: true },
      })
      finishRetry(projectPage([projectGroup({ id: "later" })]))
      await save
      await vi.advanceTimersByTimeAsync(0)
      expect(session.getSnapshot().busy).toBe(false)
      if (account === "changed") {
        expect(ongoing.groups).toHaveBeenCalledTimes(4)
        expect(ongoing.groups).toHaveBeenLastCalledWith(
          { accountId: "second-account", destinationId: "second-personal" },
          null,
        )
        expect(session.getSnapshot().projects?.groups.map(({ id }) => id)).toEqual([
          "second-account-folder",
        ])
        expect(session.getSnapshot().ongoing).toBeNull()
      } else {
        expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
          null,
          firstCursor,
          firstCursor,
        ])
        expect(session.getSnapshot().projects).toMatchObject({
          hasMore: false,
          paging: undefined,
          groups: [{ id: "studio" }, { id: "later" }],
        })
      }
    } finally {
      stop()
      vi.useRealTimers()
    }
  },
)

it("does not restart an errored Settings page when a save finishes", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const savedPolicy = ongoingStatus({
    status: "ready",
    consentVersion: "desktop-project-sync-v1",
    projectChoices: { studio: false },
  })
  ongoing.status.mockResolvedValue(savedPolicy)
  ongoing.groups
    .mockRejectedValue(new Error("Synthetic folder read failure"))
    .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(3_550)
    expect(ongoing.groups).toHaveBeenCalledTimes(6)
    expect(session.getSnapshot().projects?.refreshError).toBe(
      "Could not check session folders.",
    )
    await session.setSavedProject(session.getSnapshot(), "studio", true)
    await vi.advanceTimersByTimeAsync(30_000)
    expect(ongoing.setProject).toHaveBeenCalledOnce()
    expect(session.getSnapshot().busy).toBe(false)
    expect(ongoing.groups).toHaveBeenCalledTimes(6)
    expect(session.getSnapshot().projects?.refreshError).toBe(
      "Could not check session folders.",
    )
  } finally {
    stop()
    vi.useRealTimers()
  }
})

it.each(["more pages", "a page error", "another account"] as const)(
  "keeps Settings paging safe when a deferred removal ends with %s",
  async (outcome) => {
    const { port, ongoing, emit } = cloudProjectFixture()
    const savedPolicy = ongoingStatus({
      status: "ready",
      consentVersion: "desktop-project-sync-v1",
      projects: projectGroup().projects,
      projectChoices: { studio: true },
    })
    ongoing.status.mockResolvedValue(savedPolicy)
    const later = projectPage([projectGroup({ id: "later" })], secondCursor)
    const deferred = { ...later, partial: true, retrySamePage: true }
    let finishPage!: (page: ProjectPage) => void
    let finishRemoval!: (status: typeof savedPolicy) => void
    ongoing.groups
      .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
      .mockImplementationOnce(() => new Promise((resolve) => (finishPage = resolve)))
      .mockResolvedValueOnce(
        outcome === "a page error" ? deferred : projectPage([projectGroup({ id: "last" })]),
      )
      .mockResolvedValueOnce(projectPage([projectGroup({ id: "second-account-folder" })]))
    ongoing.setProject.mockImplementationOnce(
      () => new Promise((resolve) => (finishRemoval = resolve)),
    )
    vi.useFakeTimers()
    const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
    const stop = session.subscribe(vi.fn())
    try {
      await vi.advanceTimersByTimeAsync(0)
      const removal = session.setSavedProject(session.getSnapshot(), "studio", false)
      await vi.advanceTimersByTimeAsync(0)
      expect(ongoing.setProject).toHaveBeenCalledExactlyOnceWith(
        expect.objectContaining({ groupId: "studio", selected: false }),
      )
      finishPage(outcome === "a page error" ? deferred : later)
      await vi.advanceTimersByTimeAsync(150)
      expect(session.getSnapshot().busy).toBe(true)
      expect(session.getSnapshot().projects?.groups.map(({ id }) => id)).toContain("later")
      expect(ongoing.groups).toHaveBeenCalledTimes(3)
      if (outcome === "another account")
        emit({
          identity: { id: "second-account", login: "Second" },
          destination: { id: "second-personal", kind: "personal", name: "Personal" },
        })
      finishRemoval({ ...savedPolicy, projects: [], projectChoices: { studio: false } })
      await removal
      await vi.advanceTimersByTimeAsync(30_000)
      expect(session.getSnapshot().busy).toBe(false)
      if (outcome === "another account") {
        expect(ongoing.groups).toHaveBeenCalledTimes(4)
        expect(session.getSnapshot().projects?.groups.map(({ id }) => id)).toEqual([
          "second-account-folder",
        ])
        expect(session.getSnapshot().ongoing).toBeNull()
      } else if (outcome === "a page error") {
        expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
          null,
          firstCursor,
          firstCursor,
        ])
        expect(session.getSnapshot().projects?.refreshError).toBe(
          "Could not check session folders.",
        )
      } else {
        expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
          null,
          firstCursor,
          secondCursor,
        ])
        expect(session.getSnapshot().projects).toMatchObject({
          hasMore: false,
          paging: undefined,
          groups: [{ id: "studio" }, { id: "later" }, { id: "last" }],
          choices: { studio: false },
        })
      }
    } finally {
      stop()
      vi.useRealTimers()
    }
  },
)

it("verifies Settings scope again after resubscribe instead of treating the load as a save", async () => {
  const { port, ongoing } = cloudProjectFixture()
  let finish!: (page: ProjectPage) => void
  ongoing.groups
    .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
    .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
    .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
    .mockResolvedValueOnce(projectPage([projectGroup({ id: "later" })]))
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  let stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(0)
    stop()
    finish(projectPage([projectGroup({ id: "ignored" })], secondCursor))
    await vi.advanceTimersByTimeAsync(0)
    stop = session.subscribe(vi.fn())
    await vi.advanceTimersByTimeAsync(0)
    expect(ongoing.status).toHaveBeenCalledTimes(2)
    expect(port.workspaces).toHaveBeenCalledTimes(2)
    expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
      null,
      firstCursor,
      null,
      firstCursor,
    ])
    expect(session.getSnapshot().projects).toMatchObject({
      hasMore: false,
      paging: undefined,
      groups: [{ id: "studio" }, { id: "later" }],
    })
  } finally {
    stop()
    vi.useRealTimers()
  }
})

it("keeps a timed-out Settings page stopped until an explicit retry", async () => {
  const { port, ongoing } = cloudProjectFixture()
  let finish!: (page: ProjectPage) => void
  ongoing.groups
    .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
    .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
    .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
    .mockResolvedValueOnce(projectPage([projectGroup({ id: "later" })]))
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(30_000)
    expect(session.getSnapshot().projects).toMatchObject({
      loaded: true,
      hasMore: true,
      paging: "pending",
      error: null,
      refreshError: "Could not check session folders.",
    })
    finish(projectPage([projectGroup({ id: "ignored" })], secondCursor))
    await vi.advanceTimersByTimeAsync(0)
    expect(ongoing.groups).toHaveBeenCalledTimes(2)
    expect(session.getSnapshot().projects?.paging).toBeUndefined()
    await session.retryFolderScope()
    expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
      null,
      firstCursor,
      null,
      firstCursor,
    ])
    expect(session.getSnapshot().projects).toMatchObject({
      hasMore: false,
      paging: undefined,
      groups: [{ id: "studio" }, { id: "later" }],
    })
    expect(session.getSnapshot().projects?.refreshError).toBeUndefined()
  } finally {
    stop()
    vi.useRealTimers()
  }
})

it.each([7_000, 30_000])(
  "rechecks a failed Settings page after focus at %i ms and worker release",
  async (focusTime) => {
    const { port, ongoing } = cloudProjectFixture()
    let finish!: (page: ProjectPage) => void
    ongoing.groups
      .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
      .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
      .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
      .mockResolvedValueOnce(projectPage([projectGroup({ id: "later" })]))
    vi.useFakeTimers()
    const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
    const stop = session.subscribe(vi.fn())
    try {
      await vi.advanceTimersByTimeAsync(focusTime)
      expect(session.getSnapshot().projects).toMatchObject({
        paging: "pending",
        refreshError: "Could not check session folders.",
      })
      window.dispatchEvent(new Event("focus"))
      window.dispatchEvent(new Event("focus"))
      await vi.advanceTimersByTimeAsync(30_000 - focusTime)
      expect(ongoing.groups).toHaveBeenCalledTimes(2)
      expect(port.workspaces).toHaveBeenCalledOnce()

      finish(projectPage([projectGroup({ id: "ignored" })], secondCursor))
      await vi.advanceTimersByTimeAsync(0)
      expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
        null,
        firstCursor,
        null,
        firstCursor,
      ])
      expect(session.getSnapshot().projects).toMatchObject({
        hasMore: false,
        paging: undefined,
        groups: [{ id: "studio" }, { id: "later" }],
      })
      expect(session.getSnapshot().projects?.refreshError).toBeUndefined()
    } finally {
      stop()
      vi.useRealTimers()
    }
  },
)

it("does not recheck a slow Settings page that succeeds after focus", async () => {
  const { port, ongoing } = cloudProjectFixture()
  let finish!: (page: ProjectPage) => void
  ongoing.groups
    .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
    .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(7_000)
    expect(session.getSnapshot().projects?.refreshError).toBe(
      "Could not check session folders.",
    )
    window.dispatchEvent(new Event("focus"))
    finish(projectPage([projectGroup({ id: "later" })]))
    await vi.advanceTimersByTimeAsync(0)

    expect(ongoing.groups).toHaveBeenCalledTimes(2)
    expect(port.workspaces).toHaveBeenCalledOnce()
    expect(session.getSnapshot().projects).toMatchObject({
      hasMore: false,
      groups: [{ id: "studio" }, { id: "later" }],
    })
    expect(session.getSnapshot().projects?.refreshError).toBeUndefined()
  } finally {
    stop()
    vi.useRealTimers()
  }
})

it("stops Settings paging when workspace verification denies access", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups.mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
  vi.mocked(port.workspaces!).mockRejectedValueOnce("Cloud workspace access denied.")
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(0)
    expect(ongoing.groups).toHaveBeenCalledOnce()
    expect(session.getSnapshot().projects).toMatchObject({
      loaded: false,
      scopeInvalid: true,
      error: "You do not have access to the selected Cloud workspace.",
    })
    expect(ongoing.enable).not.toHaveBeenCalled()
  } finally {
    stop()
    vi.useRealTimers()
  }
})

it("drops a pending Settings page when the account signs out", async () => {
  const { port, ongoing, emit } = cloudProjectFixture()
  let finish!: (page: ProjectPage) => void
  ongoing.groups
    .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
    .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(0)
    emit({ status: "signed_out", identity: null, destination: null })
    finish(projectPage([projectGroup({ id: "ignored" })], secondCursor))
    await vi.advanceTimersByTimeAsync(0)
    expect(ongoing.groups).toHaveBeenCalledTimes(2)
    expect(session.getSnapshot().projects).toBeNull()
  } finally {
    stop()
    vi.useRealTimers()
  }
})

it("does not reuse the former account's cursor when a pending Settings read releases", async () => {
  const { port, ongoing, emit } = cloudProjectFixture()
  const newCursor = { environment: "native", cwd: "/Example/NewAccount" }
  const newBinding = { accountId: "second-account", destinationId: "second-personal" }
  let finish!: (page: ProjectPage) => void
  ongoing.groups
    .mockResolvedValueOnce(projectPage([projectGroup()], firstCursor))
    .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
    .mockResolvedValueOnce(projectPage([projectGroup({ id: "new-first" })], newCursor))
    .mockResolvedValueOnce(projectPage([projectGroup({ id: "new-last" })]))
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(0)
    ongoing.status.mockResolvedValue(ongoingStatus(newBinding))
    emit({
      identity: { id: newBinding.accountId, login: "Second" },
      destination: { id: newBinding.destinationId, kind: "personal", name: "Personal" },
    })
    await vi.advanceTimersByTimeAsync(0)
    expect(ongoing.groups).toHaveBeenCalledTimes(2)
    finish(projectPage([projectGroup({ id: "ignored" })], secondCursor))
    await vi.advanceTimersByTimeAsync(0)
    expect(ongoing.groups.mock.calls.slice(2)).toEqual([
      [newBinding, null],
      [newBinding, newCursor],
    ])
    expect(session.getSnapshot().projects).toMatchObject({
      hasMore: false,
      paging: undefined,
      groups: [{ id: "new-first" }, { id: "new-last" }],
    })
  } finally {
    stop()
    vi.useRealTimers()
  }
})

it("does not reload Settings folders when upload and automatic-recovery events alternate", async () => {
  const { port, ongoing, emitSync } = cloudProjectFixture()
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(0)
    for (const automaticRecoveryCount of [0, 1, 0, 1]) {
      emitSync(
        ongoingStatus({
          status: "syncing",
          consentVersion: "desktop-project-sync-v1",
          projects: projectGroup().projects,
          automaticRecoveryCount,
        }),
      )
    }
    await vi.advanceTimersByTimeAsync(0)
    expect(ongoing.groups).toHaveBeenCalledOnce()
    expect(session.getSnapshot().projects?.groups[0]?.sessionCount).toBe(12)
    expect(ongoing.retry).not.toHaveBeenCalled()
    expect(ongoing.backfill).not.toHaveBeenCalled()
  } finally {
    stop()
    vi.useRealTimers()
  }
})

import { sessionContext } from "../../lib/sessionAnalytics"
import type * as MemoriesIpcModule from "../../lib/memoriesIpc"
import type * as IpcModule from "../../lib/ipc"
import type * as SubjectModule from "../../lib/sessionSubject"
import type { CloudSnapshot, SessionCloudSyncStatus } from "../../lib/cloud"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import { MainActivitySession, orderedActivityEntries } from "./MainActivitySession"
import {
  DEFAULT_SETTINGS,
  SessionActivityTimeout,
  type ActivityEntryPayload,
  type SessionAnalysisPayload,
  type SessionUpdatedPayload,
} from "../../lib/ipc"
import { sessionKey } from "../../lib/sessionSubject"
import { liveSessions } from "../../lib/sessionLifecycle"
import { toActivityEntry } from "../../lib/activityEntries"
import { MainWindowNavigationSession } from "./MainWindowNavigationSession"
import { MainOverviewSession, type MainOverviewAdapter } from "./MainOverviewSession"
import { parseSessionFilters, serializeSessionFilters } from "../../lib/sessionFilters"

const mocks = vi.hoisted(() => ({
  appInfo: vi.fn(),
  getSettings: vi.fn(),
  setSettings: vi.fn(),
  listRecentSessions: vi.fn(),
  openSessionActivityStream: vi.fn(),
  listOverviewSessions: vi.fn().mockResolvedValue([]),
  getMainWindowVisible: vi.fn(),
  peekMainWindowNavigationTarget: vi.fn(),
  existingMainWindowSessionTargets: vi.fn(),
  getLiveUsage: vi.fn(),
  getSessionLimitAllocations: vi.fn(),
  getSessionQuota: vi.fn(),
  getSessionMemories: vi.fn(),
  loadSessionAnalysis: vi.fn(),
  noteInteraction: vi.fn(),
  beginCloud: vi.fn(),
  cancelCloud: vi.fn(),
  readCloudAccount: vi.fn(),
  watchCloudAccount: vi.fn(),
  readSessionCloudSync: vi.fn(),
  watchSessionCloudSync: vi.fn(),
  stops: [] as ReturnType<typeof vi.fn>[],
  events: new Map<string, (...args: unknown[]) => void>(),
}))
vi.mock("../../lib/ipc", async (importOriginal) => {
  const actual = await importOriginal<typeof IpcModule>()
  const subscribe = (name: string) => async (handler: (...args: unknown[]) => void) => {
    mocks.events.set(name, handler)
    const stop = vi.fn(() => mocks.events.delete(name))
    mocks.stops.push(stop)
    return stop
  }
  return {
    ...actual,
    ...mocks,
    onMainWindowVisibilityChanged: subscribe("visibility"),
    onMainWindowNavigationTarget: subscribe("navigationTarget"),
    onSettingsChanged: subscribe("settings"),
    onSessionIndexChanged: subscribe("index"),
    onSessionUpdated: subscribe("update"),
    onLiveUsageChanged: subscribe("usage"),
  }
})
vi.mock("../../lib/memoriesIpc", async (importOriginal) => ({
  ...(await importOriginal<typeof MemoriesIpcModule>()),
  getSessionMemories: mocks.getSessionMemories,
}))
vi.mock("../../lib/cloud", () => ({
  desktopCloudPort: {
    begin: mocks.beginCloud,
    cancel: mocks.cancelCloud,
    read: mocks.readCloudAccount,
    watch: mocks.watchCloudAccount,
  },
  readSessionCloudSync: mocks.readSessionCloudSync,
  watchSessionCloudSync: mocks.watchSessionCloudSync,
}))
vi.mock("../../lib/sessionSubject", async (importOriginal) => ({
  ...(await importOriginal<typeof SubjectModule>()),
  loadSessionAnalysis: mocks.loadSessionAnalysis,
}))
const entry = (id: string, extra = {}): ActivityEntryPayload =>
  ({
    agent: "claude",
    surface: "cli",
    title: null,
    sessionId: id,
    repo: "example",
    timestamp: new Date().toISOString(),
    isActive: true,
    cost: null,
    models: [],
    modelRuns: [],
    totalTokens: 0,
    hasForkParent: false,
    forkChildCount: 0,
    wslDistro: null,
    ...extra,
  }) as ActivityEntryPayload
const payload = (title: string) => ({ title }) as SessionAnalysisPayload
const update = (
  changed: ActivityEntryPayload,
  facets: Partial<SessionUpdatedPayload["facets"]> = { metadata: true },
): SessionUpdatedPayload => ({
  seq: 1,
  session: {
    environmentKey: changed.wslDistro ? `wsl:${changed.wslDistro}` : "native",
    agent: changed.agent,
    sessionId: changed.sessionId,
  },
  facets: {
    metadata: false,
    title: false,
    analysis: false,
    usage: false,
    checks: false,
    limits: false,
    ...facets,
  },
  entry: changed,
})
function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (error: Error) => void
  const promise = new Promise<T>((done, fail) => {
    resolve = done
    reject = fail
  })
  return { promise, resolve, reject }
}
let sessions: MainActivitySession[]
function start(active = true) {
  const session = new MainActivitySession()
  sessions.push(session)
  const stop = (active ? session.subscribe : session.subscribeInactive)(() => {})
  return { session, stop }
}
function startList() {
  const session = new MainActivitySession()
  sessions.push(session)
  const stop = session.subscribeList(() => {})
  return { session, stop }
}
async function ready(session: MainActivitySession) {
  await vi.waitFor(() => expect(session.getSnapshot().entries).not.toBeNull())
}
beforeEach(() => {
  vi.clearAllMocks()
  mocks.appInfo.mockReset().mockResolvedValue(null)
  mocks.readCloudAccount.mockReset().mockResolvedValue(null)
  mocks.watchCloudAccount.mockReset().mockResolvedValue(undefined)
  mocks.readSessionCloudSync.mockReset()
  mocks.watchSessionCloudSync.mockReset().mockResolvedValue(undefined)
  mocks.openSessionActivityStream.mockImplementation((days: number) => ({
    read: async () => ({ entries: await mocks.listRecentSessions(days), exhausted: true }),
    close: () => {},
  }))
  mocks.listOverviewSessions.mockResolvedValue([])
  mocks.events.clear()
  mocks.stops.length = 0
  sessions = []
  mocks.getSettings.mockResolvedValue(DEFAULT_SETTINGS)
  mocks.setSettings.mockImplementation(async (settings) => settings)
  mocks.getMainWindowVisible.mockResolvedValue(true)
  mocks.peekMainWindowNavigationTarget.mockReset().mockResolvedValue(null)
  mocks.existingMainWindowSessionTargets.mockImplementation(async (targets) => targets)
  const now = Date.now()
  mocks.listRecentSessions.mockResolvedValue([
    entry("one", { timestamp: new Date(now).toISOString() }),
    entry("two", { timestamp: new Date(now - 1).toISOString() }),
  ])
  mocks.loadSessionAnalysis.mockResolvedValue(payload("Loaded"))
  mocks.getLiveUsage.mockResolvedValue(null)
  mocks.getSessionLimitAllocations.mockResolvedValue(null)
  mocks.getSessionQuota.mockResolvedValue({ entries: [], generatedAt: "g" })
  mocks.getSessionMemories.mockReset()
  mocks.getSessionMemories.mockResolvedValue({ entries: [] })
})
afterEach(() => sessions.forEach((session) => session.dispose()))

describe("MainActivitySession", () => {
  const receiptScope = { key: "grant-one", expiresAt: 2_000_000_000, live: true }

  it("restores sign-in attention without a receipt scope and clears it on sign-out", async () => {
    mocks.readCloudAccount.mockResolvedValue({ authEnabled: true, status: "reauth_required" })
    mocks.watchCloudAccount.mockImplementation(async (handler) => {
      mocks.events.set("cloudAccount", handler)
    })
    const { session } = start(false)
    await vi.waitFor(() => expect(session.getSnapshot().cloudSignIn).toBe("required"))
    mocks.events.get("cloudAccount")?.({ authEnabled: true, status: "signed_out" })
    expect(session.getSnapshot().cloudSignIn).toBeNull()
  })

  it("keeps the newest account status when the first read returns late", async () => {
    const initial = deferred<CloudSnapshot>()
    mocks.readCloudAccount.mockReturnValue(initial.promise)
    mocks.watchCloudAccount.mockImplementation(async (handler) => {
      mocks.events.set("cloudAccount", handler)
    })
    const { session } = start(false)
    await vi.waitFor(() => expect(mocks.readCloudAccount).toHaveBeenCalledOnce())
    const emit = mocks.events.get("cloudAccount")!
    const account = { authEnabled: true, identity: null, draft: { screen: "handoff" as const } }
    emit({ ...account, status: "reauth_required" })
    initial.resolve({ ...account, status: "signed_out" })
    await initial.promise
    await Promise.resolve()
    expect(session.getSnapshot().cloudSignIn).toBe("required")
    for (const status of ["offline", "waiting", "credential_failed", "signed_in"]) {
      emit({ ...account, status })
      expect(session.getSnapshot().cloudSignIn).toBeNull()
      emit({ ...account, status: "reauth_required" })
      expect(session.getSnapshot().cloudSignIn).toBe("required")
    }
    emit({ ...account, authEnabled: false, status: "reauth_required" })
    expect(session.getSnapshot().cloudSignIn).toBeNull()
  })

  async function startRecovery() {
    mocks.readCloudAccount.mockResolvedValue({ authEnabled: true, status: "reauth_required" })
    mocks.watchCloudAccount.mockImplementation(async (handler) => {
      mocks.events.set("cloudAccount", handler)
    })
    const { session } = start(false)
    await vi.waitFor(() => expect(session.getSnapshot().cloudSignIn).toBe("required"))
    const recover = vi.fn()
    const emit = (status: CloudSnapshot["status"], reconnecting = false) =>
      mocks.events.get("cloudAccount")!({ authEnabled: true, status, reconnecting })
    return { session, recover, emit }
  }

  function sidebarSteps() {
    return mocks.noteInteraction.mock.calls
      .map(([event]) => event)
      .filter((event) => event.kind === "sidebarReauth")
      .map((event) => event.step)
  }

  it("counts the first visible prompt once per requirement, including a restored window", async () => {
    const { session, emit } = await startRecovery()
    const visibility = mocks.events.get("visibility")!
    expect(sidebarSteps()).toEqual([])
    visibility(false)
    session.setSignInButtonVisible(true)
    expect(sidebarSteps()).toEqual([])
    visibility(true)
    emit("reauth_required")
    session.setSignInButtonVisible(false)
    session.setSignInButtonVisible(true)
    visibility(false)
    visibility(true)
    expect(sidebarSteps()).toEqual(["prompt_viewed"])
    emit("signed_in")
    session.setSignInButtonVisible(false)
    emit("reauth_required")
    session.setSignInButtonVisible(true)
    expect(sidebarSteps()).toEqual(["prompt_viewed", "prompt_viewed"])
  })

  it("drops attribution on opt-out and does not replay a pending sign-in after opt-in", async () => {
    const { session, recover, emit } = await startRecovery()
    const settings = mocks.events.get("settings")!
    const waiting = { authEnabled: true, status: "waiting" }
    mocks.beginCloud.mockResolvedValueOnce(waiting).mockResolvedValueOnce(waiting)
    settings({ ...DEFAULT_SETTINGS, analyticsEnabled: false })
    session.setSignInButtonVisible(true)
    await session.beginSignIn(recover)
    settings(DEFAULT_SETTINGS)
    emit("signed_in")
    expect(sidebarSteps()).toEqual([])
    emit("reauth_required")
    await session.beginSignIn(recover)
    settings({ ...DEFAULT_SETTINGS, analyticsEnabled: false })
    settings(DEFAULT_SETTINGS)
    emit("rejected")
    expect(recover).toHaveBeenCalledOnce()
    expect(sidebarSteps()).toEqual(["prompt_viewed", "sign_in"])
  })

  it("counts the visible prompt after opt-in without attributing the earlier attempt", async () => {
    const { session, recover, emit } = await startRecovery()
    const settings = mocks.events.get("settings")!
    settings({ ...DEFAULT_SETTINGS, analyticsEnabled: false })
    session.setSignInButtonVisible(true)
    mocks.beginCloud.mockResolvedValueOnce({ authEnabled: true, status: "waiting" })
    await session.beginSignIn(recover)
    settings(DEFAULT_SETTINGS)
    expect(sidebarSteps()).toEqual([])
    emit("cancelled")
    expect(sidebarSteps()).toEqual(["prompt_viewed"])
  })

  it("keeps the current launch when another account read repeats the sign-in requirement", async () => {
    const { session, recover, emit } = await startRecovery()
    const launch = deferred<CloudSnapshot>()
    mocks.beginCloud.mockReturnValueOnce(launch.promise)
    const pending = session.beginSignIn(recover)
    emit("reauth_required")
    expect(session.getSnapshot().cloudSignIn).toBe("opening")
    await session.beginSignIn(recover)
    expect(mocks.beginCloud).toHaveBeenCalledOnce()
    launch.resolve({
      authEnabled: true,
      status: "waiting",
      identity: null,
      draft: { screen: "handoff" },
    })
    await pending
    expect(session.getSnapshot().cloudSignIn).toBe("waiting")
    expect(recover).not.toHaveBeenCalled()
    emit("rejected")
    expect(recover).toHaveBeenCalledOnce()
  })

  it("handles a launch reply that still requires sign-in", async () => {
    const { session, recover, emit } = await startRecovery()
    mocks.beginCloud.mockResolvedValueOnce({ authEnabled: true, status: "reauth_required" })
    await session.beginSignIn(recover)
    emit("reauth_required")
    expect(session.getSnapshot().cloudSignIn).toBe("required")
    expect(recover).toHaveBeenCalledOnce()
  })

  it("keeps the pending approval and its outcome when a cancel command fails", async () => {
    const { session, recover, emit } = await startRecovery()
    mocks.beginCloud.mockResolvedValueOnce({ authEnabled: true, status: "waiting" })
    await session.beginSignIn(recover)
    mocks.cancelCloud.mockRejectedValueOnce(new Error("command unavailable"))
    await session.cancelSignIn()
    expect(session.getSnapshot().cloudSignIn).toBe("waiting")
    expect(sidebarSteps()).toEqual(["prompt_viewed", "sign_in", "cancel"])
    expect(recover).not.toHaveBeenCalled()
    emit("signed_in")
    expect(session.getSnapshot().cloudSignIn).toBe("confirmed")
    expect(sidebarSteps()).toEqual(["prompt_viewed", "sign_in", "cancel", "success"])
  })

  it("allows a second cancellation and ignores a late command error", async () => {
    const { session, recover, emit } = await startRecovery()
    mocks.beginCloud.mockResolvedValueOnce({ authEnabled: true, status: "waiting" })
    await session.beginSignIn(recover)
    mocks.cancelCloud.mockRejectedValueOnce(new Error("command unavailable"))
    await session.cancelSignIn()
    const cancellation = deferred<CloudSnapshot>()
    mocks.cancelCloud.mockReturnValueOnce(cancellation.promise)
    const pending = session.cancelSignIn()
    emit("cancelled")
    cancellation.reject(new Error("late"))
    await pending
    expect(session.getSnapshot().cloudSignIn).toBe("required")
    expect(sidebarSteps()).toEqual([
      "prompt_viewed",
      "sign_in",
      "cancel",
      "cancel",
      "cancelled",
    ])
    expect(recover).not.toHaveBeenCalled()
  })

  it.each(["cancelled", "expired", "browser_failed"] as const)(
    "restores only a prior requirement after Settings reports %s",
    async (status) => {
      const { session, emit } = await startRecovery()
      session.setSignInButtonVisible(true)
      emit("waiting")
      expect(session.getSnapshot().cloudSignIn).toBeNull()
      session.setSignInButtonVisible(false)
      emit(status)
      emit(status)
      expect(session.getSnapshot().cloudSignIn).toBe("required")
      session.setSignInButtonVisible(true)
      expect(sidebarSteps()).toEqual(["prompt_viewed"])
      emit("signed_out")
      emit("waiting")
      emit(status)
      expect(session.getSnapshot().cloudSignIn).toBeNull()
      expect(sidebarSteps()).toEqual(["prompt_viewed"])
    },
  )

  it("counts a new requirement after Settings completes sign-in with the prompt hidden", async () => {
    const { session, emit } = await startRecovery()
    session.setSignInButtonVisible(true)
    emit("waiting")
    session.setSignInButtonVisible(false)
    emit("signed_in")
    emit("reauth_required")
    session.setSignInButtonVisible(true)
    expect(sidebarSteps()).toEqual(["prompt_viewed", "prompt_viewed"])
  })

  it("starts once, allows cancellation and ignores late launch replies", async () => {
    const { session, recover, emit } = await startRecovery()
    const launch = deferred<CloudSnapshot>()
    mocks.beginCloud.mockReturnValueOnce(launch.promise)
    const pending = session.beginSignIn(recover)
    expect(session.getSnapshot().cloudSignIn).toBe("opening")
    await session.beginSignIn(recover)
    emit("waiting")
    await session.beginSignIn(recover)
    expect(mocks.beginCloud).toHaveBeenCalledExactlyOnceWith()
    expect(session.getSnapshot().cloudSignIn).toBe("waiting")
    mocks.cancelCloud.mockResolvedValueOnce({ authEnabled: true, status: "cancelled" })
    await Promise.all([session.cancelSignIn(), session.cancelSignIn()])
    expect(mocks.cancelCloud).toHaveBeenCalledOnce()
    launch.reject(new Error("late"))
    await pending
    expect(sidebarSteps()).toEqual(["prompt_viewed", "sign_in", "cancel", "cancelled"])
    expect(session.getSnapshot().cloudSignIn).toBe("required")
    expect(recover).not.toHaveBeenCalled()
  })

  it.each([
    "browser_failed",
    "expired",
    "credential_failed",
    "rejected",
    "invalid_response",
    "offline",
    "reauth_required",
  ] as const)("opens recovery once for %s after a sidebar launch", async (status) => {
    const { session, recover, emit } = await startRecovery()
    mocks.beginCloud.mockResolvedValueOnce({ authEnabled: true, status: "waiting" })
    await session.beginSignIn(recover)
    emit(status)
    emit(status)
    if (status === "expired" || status === "browser_failed")
      expect(session.getSnapshot().cloudSignIn).toBe("required")
    expect(recover).toHaveBeenCalledOnce()
    expect(sidebarSteps()).toEqual(["prompt_viewed", "sign_in", "failure", "open_recovery"])
  })

  it("offers recovery when the browser command fails and does not expose the error", async () => {
    const { session, recover } = await startRecovery()
    mocks.beginCloud.mockRejectedValueOnce(new Error("private"))
    await session.beginSignIn(recover)
    expect(recover).toHaveBeenCalledExactlyOnceWith()
    expect(sidebarSteps()).toEqual(["prompt_viewed", "sign_in", "failure", "open_recovery"])
    expect(session.getSnapshot().cloudSignIn).toBe("required")
  })

  it("confirms a sidebar sign-in once after the window regains focus", async () => {
    const { session, recover, emit } = await startRecovery()
    const focused = vi.spyOn(document, "hasFocus").mockReturnValue(false)
    vi.useFakeTimers()
    try {
      const launch = deferred<CloudSnapshot>()
      mocks.beginCloud.mockReturnValueOnce(launch.promise)
      const pending = session.beginSignIn(recover)
      emit("signed_in")
      launch.reject(new Error("late"))
      await pending
      vi.advanceTimersByTime(5000)
      expect(session.getSnapshot().cloudSignIn).toBe("confirmed")
      window.dispatchEvent(new Event("focus"))
      vi.advanceTimersByTime(1000)
      emit("signed_in")
      expect(session.getSnapshot().cloudSignIn).toBe("confirmed")
      vi.advanceTimersByTime(500)
      expect(session.getSnapshot().cloudSignIn).toBeNull()
      emit("signed_in")
      expect(session.getSnapshot().cloudSignIn).toBeNull()
      expect(sidebarSteps()).toEqual(["prompt_viewed", "sign_in", "success"])
      expect(recover).not.toHaveBeenCalled()
    } finally {
      vi.useRealTimers()
      focused.mockRestore()
    }
  })

  it("never dismisses a new sign-in request with an old confirmation timer", async () => {
    const { session, recover, emit } = await startRecovery()
    const focused = vi.spyOn(document, "hasFocus").mockReturnValue(true)
    vi.useFakeTimers()
    try {
      mocks.beginCloud.mockResolvedValueOnce({ authEnabled: true, status: "signed_in" })
      await session.beginSignIn(recover)
      expect(session.getSnapshot().cloudSignIn).toBe("confirmed")
      emit("reauth_required")
      vi.advanceTimersByTime(2000)
      expect(session.getSnapshot().cloudSignIn).toBe("required")
    } finally {
      vi.useRealTimers()
      focused.mockRestore()
    }
  })

  it.each(["offline", "signed_out"] as const)(
    "clears the action on %s and ignores a late failure",
    async (status) => {
      const { session, recover, emit } = await startRecovery()
      const launch = deferred<CloudSnapshot>()
      mocks.beginCloud.mockReturnValueOnce(launch.promise)
      const pending = session.beginSignIn(recover)
      emit(status, status === "offline")
      launch.reject(new Error("late"))
      await pending
      expect(sidebarSteps()).toEqual(["prompt_viewed", "sign_in"])
      expect(session.getSnapshot().cloudSignIn).toBeNull()
      expect(recover).not.toHaveBeenCalled()
    },
  )

  it("reads only the new page and refreshes later rows without reopening or leaking a stale grant", async () => {
    const account: CloudSnapshot = {
      authEnabled: true,
      status: "signed_in",
      identity: { id: "test-account", login: "fixture" },
      grantId: "grant-one",
      sessionReceiptScope: receiptScope,
      draft: { screen: "complete" },
    }
    const saved = { agents: [], result: "all", spend: "all", cloudSync: "synced" } as const
    mocks.getSettings.mockResolvedValueOnce({
      ...DEFAULT_SETTINGS,
      sessionFilter: serializeSessionFilters({ ...saved, agents: [] }),
    })
    mocks.readCloudAccount.mockResolvedValue(account)
    mocks.watchCloudAccount.mockImplementation(async (handler) => {
      mocks.events.set("cloudAccount", handler)
    })
    mocks.watchSessionCloudSync.mockImplementation(async (handler) => {
      mocks.events.set("cloudSync", handler)
    })
    let accepted = false
    mocks.readSessionCloudSync.mockImplementation(async (rows: { sessionId: string }[]) =>
      rows.map(({ sessionId }) => ({
        copy: accepted && sessionId === "later" ? "synced" : "local",
        uploading: sessionId === "later" && !accepted,
      })),
    )
    const read = vi
      .fn()
      .mockResolvedValueOnce({ entries: [entry("first")], exhausted: false })
      .mockResolvedValueOnce({ entries: [entry("later")], exhausted: true })
    mocks.openSessionActivityStream.mockReturnValueOnce({ read, close: vi.fn() })
    const { session } = start()
    const statuses = () => [...session.getSnapshot().cloudSyncStatuses.values()]
    await vi.waitFor(() => expect(statuses()).toEqual([{ copy: "local", uploading: false }]))
    expect(session.getSnapshot().filters.cloudSync).toBe("synced")
    await session.loadMoreSessions()
    await session.waitForCloudSync()
    expect(mocks.readSessionCloudSync).toHaveBeenLastCalledWith([
      expect.objectContaining({ sessionId: "later" }),
    ])
    expect(statuses()).toContainEqual({ copy: "local", uploading: true })
    accepted = true
    mocks.events.get("cloudSync")?.()
    await session.waitForCloudSync()
    expect(statuses()).toContainEqual({ copy: "synced", uploading: false })
    expect(mocks.openSessionActivityStream).toHaveBeenCalledOnce()
    expect(read).toHaveBeenCalledTimes(2)

    const stale = deferred<SessionCloudSyncStatus[]>()
    mocks.readSessionCloudSync.mockReturnValueOnce(stale.promise)
    mocks.events.get("cloudSync")?.()
    mocks.events.get("cloudAccount")?.({
      ...account,
      status: "idle",
      identity: null,
      sessionReceiptScope: null,
    })
    stale.resolve([
      { copy: "synced", uploading: true },
      { copy: "synced", uploading: true },
    ])
    await session.waitForCloudSync()
    expect(session.getSnapshot().cloudSyncAvailable).toBe(false)
    expect(statuses()).toEqual([])
    expect(session.getSnapshot().filters.cloudSync).toBe("synced")
  })

  it("drops an invalidated Cloud answer, clears stale evidence on failure, and reads later rows", async () => {
    mocks.readCloudAccount.mockResolvedValue({
      status: "signed_in",
      identity: { id: "test-account", login: "fixture" },
      grantId: "grant-one",
      sessionReceiptScope: receiptScope,
    })
    const stale = deferred<SessionCloudSyncStatus[]>()
    const replacement = deferred<SessionCloudSyncStatus[]>()
    const accepted = { copy: "synced", uploading: false } as const
    const local = { copy: "local", uploading: false } as const
    mocks.readSessionCloudSync
      .mockResolvedValueOnce([accepted])
      .mockReturnValueOnce(stale.promise)
      .mockReturnValueOnce(replacement.promise)
      .mockRejectedValueOnce(new Error("Cloud unavailable"))
      .mockResolvedValueOnce([local, accepted])
    const firstPage = { entries: [entry("same-id")], exhausted: false }
    const read = vi
      .fn()
      .mockResolvedValueOnce(firstPage)
      .mockResolvedValueOnce({ entries: [entry("older")], exhausted: true })
    mocks.openSessionActivityStream
      .mockReturnValueOnce({ read: vi.fn().mockResolvedValueOnce(firstPage), close: vi.fn() })
      .mockReturnValueOnce({ read, close: vi.fn() })
    const { session } = start()
    const status = () => session.getSnapshot().cloudSyncStatuses
    await vi.waitFor(() => expect([...status().values()]).toEqual([accepted]))

    session.refreshCloudSync()
    mocks.events.get("index")?.({ cause: "removed" })
    expect(status().size).toBe(0)
    await vi.waitFor(() => expect(read).toHaveBeenCalledTimes(1))
    stale.resolve([accepted])
    await vi.waitFor(() => expect(mocks.readSessionCloudSync).toHaveBeenCalledTimes(3))
    expect(status().size).toBe(0)
    replacement.resolve([local])
    await session.waitForCloudSync()
    expect([...status().values()]).toEqual([local])

    session.refreshCloudSync()
    await session.waitForCloudSync()
    expect(session.getSnapshot().cloudSyncError).toBe(true)
    expect(status().size).toBe(0)
    await session.loadMoreSessions()
    await session.waitForCloudSync()
    expect([...status().values()]).toEqual([local, accepted])
    expect(session.getSnapshot().cloudSyncError).toBe(false)
  })

  it("discards in-flight Team answers when verified workspace access changes", async () => {
    mocks.readCloudAccount.mockResolvedValue({
      status: "signed_in",
      sessionReceiptScope: receiptScope,
    })
    mocks.watchSessionCloudSync.mockImplementation(async (handler) => {
      mocks.events.set("cloudSync", handler)
    })
    mocks.listRecentSessions.mockResolvedValue([entry("team")])
    const stale = deferred<SessionCloudSyncStatus[]>()
    const afterDenial = deferred<SessionCloudSyncStatus[]>()
    mocks.readSessionCloudSync
      .mockReturnValueOnce(stale.promise)
      .mockReturnValueOnce(afterDenial.promise)
    const { session } = start()
    await vi.waitFor(() => expect(mocks.readSessionCloudSync).toHaveBeenCalledOnce())
    mocks.events.get("cloudSync")?.(true)
    stale.resolve([
      {
        copy: "synced",
        uploading: false,
        syncedWorkspaces: [{ kind: "team", name: "Studio" }],
      },
    ])
    await vi.waitFor(() => expect(mocks.readSessionCloudSync).toHaveBeenCalledTimes(2))
    expect(session.getSnapshot().cloudSyncStatuses.size).toBe(0)
    afterDenial.resolve([{ copy: "local", uploading: false }])
    await session.waitForCloudSync()
    expect([...session.getSnapshot().cloudSyncStatuses.values()]).toEqual([
      { copy: "local", uploading: false },
    ])
    expect(mocks.openSessionActivityStream).toHaveBeenCalledOnce()
  })

  it("rechecks Team access while Sessions stays open without Cloud events", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] })
    try {
      mocks.readCloudAccount.mockResolvedValue({
        status: "signed_in",
        identity: { id: "test-account", login: "fixture" },
        grantId: "grant-one",
        sessionReceiptScope: receiptScope,
      })
      mocks.listRecentSessions.mockResolvedValue([entry("team-session")])
      mocks.readSessionCloudSync
        .mockResolvedValueOnce([
          { copy: "synced", uploading: false, workspaceCheckRequired: true },
        ])
        .mockResolvedValueOnce([
          { copy: "local", uploading: false, workspaceCheckRequired: true },
        ])
      const { session } = start()
      const copies = () =>
        [...session.getSnapshot().cloudSyncStatuses.values()].map((status) => status.copy)
      await vi.waitFor(() => expect(copies()).toEqual(["synced"]))

      await vi.advanceTimersByTimeAsync(30_000)
      await session.waitForCloudSync()
      expect(copies()).toEqual(["local"])
      expect(mocks.openSessionActivityStream).toHaveBeenCalledOnce()
    } finally {
      vi.useRealTimers()
    }
  })

  it("drops cached and in-flight evidence when a row keeps its ID but changes source", async () => {
    mocks.readCloudAccount.mockResolvedValue({
      status: "signed_in",
      sessionReceiptScope: receiptScope,
    })
    const oldRevision = "aaaaaaaaaaaaaaaa"
    const newRevision = "bbbbbbbbbbbbbbbb"
    mocks.listRecentSessions.mockResolvedValue([entry("same", { sourceRevision: oldRevision })])
    const stale = deferred<SessionCloudSyncStatus[]>()
    const replacement = deferred<SessionCloudSyncStatus[]>()
    const accepted = { copy: "synced", uploading: false } as const
    const local = { copy: "local", uploading: false } as const
    mocks.readSessionCloudSync
      .mockResolvedValueOnce([accepted])
      .mockReturnValueOnce(stale.promise)
      .mockReturnValueOnce(replacement.promise)
    const { session } = start()
    const statuses = () => [...session.getSnapshot().cloudSyncStatuses.values()]
    await vi.waitFor(() => expect(statuses()).toEqual([accepted]))

    session.refreshCloudSync()
    mocks.events.get("update")?.(update(entry("same", { sourceRevision: newRevision })))
    expect(statuses()).toEqual([])
    stale.resolve([accepted])
    await vi.waitFor(() => expect(mocks.readSessionCloudSync).toHaveBeenCalledTimes(3))
    expect(mocks.readSessionCloudSync).toHaveBeenLastCalledWith([
      expect.objectContaining({ sessionId: "same", sourceRevision: newRevision }),
    ])
    expect(statuses()).toEqual([])
    replacement.resolve([local])
    await session.waitForCloudSync()
    expect(statuses()).toEqual([local])
    expect(mocks.openSessionActivityStream).toHaveBeenCalledOnce()
  })

  it("publishes verified Cloud counts while the next status batch is pending", async () => {
    mocks.readCloudAccount.mockResolvedValue({
      status: "signed_in",
      sessionReceiptScope: receiptScope,
    })
    mocks.listRecentSessions.mockResolvedValue(
      Array.from({ length: 51 }, (_, i) => entry(`row-${i}`)),
    )
    const last = deferred<SessionCloudSyncStatus[]>()
    const accepted = { copy: "synced", uploading: false } as const
    mocks.readSessionCloudSync
      .mockResolvedValueOnce(Array.from({ length: 50 }, () => accepted))
      .mockReturnValueOnce(last.promise)
    const { session } = start()
    await vi.waitFor(() => expect(mocks.readSessionCloudSync).toHaveBeenCalledTimes(2))
    expect(session.getSnapshot().cloudSyncStatuses.size).toBe(50)
    expect(session.getSnapshot().cloudSyncReading).toBe(true)
    last.resolve([accepted])
    await session.waitForCloudSync()
    expect(session.getSnapshot().cloudSyncStatuses.size).toBe(51)
    expect(session.getSnapshot().cloudSyncReading).toBe(false)
  })

  it("keeps later verified Cloud matches when an earlier batch fails", async () => {
    mocks.readCloudAccount.mockResolvedValue({
      status: "signed_in",
      sessionReceiptScope: receiptScope,
    })
    mocks.listRecentSessions.mockResolvedValue(
      Array.from({ length: 51 }, (_, i) => entry(`row-${i}`)),
    )
    const accepted = { copy: "synced", uploading: false } as const
    mocks.readSessionCloudSync
      .mockRejectedValueOnce(new Error("Cloud unavailable"))
      .mockResolvedValueOnce([accepted])
    const { session } = start()
    await vi.waitFor(() => expect(mocks.readSessionCloudSync).toHaveBeenCalledTimes(2))
    await session.waitForCloudSync()
    expect([...session.getSnapshot().cloudSyncStatuses.values()]).toEqual([accepted])
    expect(session.getSnapshot().cloudSyncError).toBe(true)
    expect(session.getSnapshot().cloudSyncReading).toBe(false)
  })

  it("clears a previous Cloud error when the new date range has no rows", async () => {
    mocks.readCloudAccount.mockResolvedValue({
      status: "signed_in",
      sessionReceiptScope: receiptScope,
    })
    mocks.readSessionCloudSync.mockRejectedValue(new Error("Cloud unavailable"))
    const { session } = start()
    await vi.waitFor(() => expect(session.getSnapshot().cloudSyncError).toBe(true))
    mocks.listRecentSessions.mockResolvedValue([])
    mocks.events.get("settings")!({ ...DEFAULT_SETTINGS, activityWindowDays: 1 })
    await vi.waitFor(() => expect(session.getSnapshot().entries).toEqual([]))
    expect(session.getSnapshot().cloudSyncError).toBe(false)
  })

  it("publishes the first stream batch independently and retries demand without losing rows", async () => {
    const read = vi
      .fn()
      .mockResolvedValueOnce({ entries: [entry("first")], exhausted: false })
      .mockRejectedValueOnce(new Error("Unavailable"))
      .mockResolvedValueOnce({ entries: [entry("first"), entry("older")], exhausted: true })
    const close = vi.fn()
    mocks.openSessionActivityStream.mockReturnValueOnce({ read, close })
    const { session, stop } = start()
    await ready(session)
    expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toEqual(["first"])
    expect(session.getSnapshot().localEntries).toBeNull()
    expect(mocks.listOverviewSessions).not.toHaveBeenCalled()
    expect(read).toHaveBeenCalledTimes(1)

    await Promise.all([session.loadMoreSessions(), session.loadMoreSessions()])
    expect(read).toHaveBeenCalledTimes(2)
    expect(session.getSnapshot().loadMoreSessionsError).toBe(true)
    expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toEqual(["first"])

    await session.loadMoreSessions()
    expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toEqual([
      "first",
      "older",
    ])
    expect(session.getSnapshot().hasMoreSessions).toBe(false)
    await session.loadMoreSessions()
    expect(read).toHaveBeenCalledTimes(3)
    stop()
    expect(close).toHaveBeenCalledOnce()
  })

  it("fetches the local projection only while it has a consumer", async () => {
    const pending = deferred<IpcModule.ActivityEntryPayload[]>()
    mocks.listOverviewSessions
      .mockReturnValueOnce(pending.promise)
      .mockResolvedValueOnce([entry("current-local")])
    const { session } = startList()
    await ready(session)
    expect(mocks.listOverviewSessions).not.toHaveBeenCalled()

    const stopLocal = session.subscribeLocalEntries(() => {})
    expect(mocks.listOverviewSessions).toHaveBeenCalledOnce()
    stopLocal()
    pending.resolve([entry("stale-local")])
    mocks.events.get("index")!({ seq: 1, cause: "scan_pass" })
    await vi.waitFor(() => expect(mocks.openSessionActivityStream).toHaveBeenCalledTimes(2))
    expect(mocks.listOverviewSessions).toHaveBeenCalledOnce()
    expect(session.getSnapshot().localEntries).toBeNull()

    const stopReopened = session.subscribeLocalEntries(() => {})
    await vi.waitFor(() =>
      expect(session.getSnapshot().localEntries?.[0]?.sessionId).toBe("current-local"),
    )
    stopReopened()
  })

  it.each([false, true])(
    "refreshes the exact total when a live row enters the range (already loaded: %s)",
    async (alreadyLoaded) => {
      const now = new Date()
      mocks.getSettings.mockResolvedValue({ ...DEFAULT_SETTINGS, activityWindowDays: 1 })
      const outside = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1, 23)
      const first = entry("first", { timestamp: now.toISOString() })
      const tail = entry("tail", { timestamp: outside.toISOString() })
      const moved = entry("moved", { timestamp: now.toISOString() })
      const read = vi
        .fn()
        .mockResolvedValueOnce({ entries: [first], exhausted: false, total: 1 })
        .mockResolvedValueOnce({
          entries: alreadyLoaded
            ? [{ ...moved, timestamp: outside.toISOString() }, tail]
            : [tail],
          exhausted: false,
        })
      const refresh = vi.fn().mockResolvedValue({
        entries: [moved, first],
        exhausted: false,
        total: 2,
      })
      mocks.openSessionActivityStream.mockReturnValueOnce({ read, refresh, close: vi.fn() })
      const { session } = start()
      await ready(session)
      await session.loadMoreSessions()
      expect(session.getSnapshot().sessionTotal).toBe(1)

      mocks.events.get("update")!(update(moved))

      await vi.waitFor(() => expect(session.getSnapshot().sessionTotal).toBe(2))
      expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toEqual(
        expect.arrayContaining(["first", "moved", "tail"]),
      )
      expect(read).toHaveBeenCalledTimes(2)
      expect(refresh).toHaveBeenCalledOnce()
      expect(mocks.listOverviewSessions).not.toHaveBeenCalled()
    },
  )

  it("keeps a failed append retryable when the current stream refreshes its head", async () => {
    const first = entry("first")
    const read = vi
      .fn()
      .mockResolvedValueOnce({ entries: [first], exhausted: false })
      .mockRejectedValueOnce(new Error("Append failed"))
      .mockResolvedValueOnce({ entries: [entry("older")], exhausted: true })
    const refresh = vi.fn().mockResolvedValue({ entries: [first], exhausted: true })
    mocks.openSessionActivityStream.mockReturnValueOnce({ read, refresh, close: vi.fn() })
    const { session } = start()
    await ready(session)
    await session.loadMoreSessions()
    session.refreshList()
    await vi.waitFor(() => expect(refresh).toHaveBeenCalledOnce())
    expect(session.getSnapshot()).toMatchObject({
      hasMoreSessions: true,
      loadMoreSessionsError: true,
    })
    await session.loadMoreSessions()
    expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toEqual([
      "first",
      "older",
    ])
    expect(session.getSnapshot().hasMoreSessions).toBe(false)
  })

  it("refreshes the total when an append finishes after midnight", async () => {
    vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] })
    vi.setSystemTime(new Date(2026, 10, 23, 23, 59, 50))
    const first = entry("first", { timestamp: new Date().toISOString() })
    const older = entry("older", { timestamp: new Date(2026, 10, 22).toISOString() })
    const pending = deferred<IpcModule.SessionActivityBatch>()
    const read = vi
      .fn()
      .mockResolvedValueOnce({ entries: [first], exhausted: false, total: 102 })
      .mockReturnValueOnce(pending.promise)
    const refresh = vi
      .fn()
      .mockResolvedValue({ entries: [first], exhausted: false, total: 100 })
    mocks.openSessionActivityStream.mockReturnValueOnce({ read, refresh, close: vi.fn() })
    const { session, stop } = start()
    try {
      await ready(session)
      expect(session.getSnapshot().sessionTotal).toBe(102)
      const append = session.loadMoreSessions()
      expect(read).toHaveBeenCalledTimes(2)
      await vi.advanceTimersByTimeAsync(12_000)
      pending.resolve({ entries: [older], exhausted: false })
      await append
      expect(session.getSnapshot().sessionTotal).toBe(102)

      await vi.advanceTimersByTimeAsync(30_000)
      expect(session.getSnapshot().sessionTotal).toBe(100)
      expect(refresh).toHaveBeenCalledOnce()
      expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toEqual([
        "first",
        "older",
      ])
    } finally {
      stop()
      vi.useRealTimers()
    }
  })

  it("refreshes only the head and keeps the loaded history", async () => {
    const read = vi
      .fn()
      .mockResolvedValueOnce({ entries: [entry("first")], exhausted: false })
      .mockResolvedValueOnce({ entries: [entry("older")], exhausted: false })
    const refresh = vi.fn().mockResolvedValue({
      entries: [entry("first", { title: "Refreshed" })],
      exhausted: false,
      agents: ["codex", "claude-code"],
    })
    mocks.openSessionActivityStream.mockReturnValueOnce({ read, refresh, close: vi.fn() })
    const { session } = start()
    await ready(session)
    await session.loadMoreSessions()
    mocks.events.get("index")!({ seq: 9, cause: "scan_pass" })
    await vi.waitFor(() => expect(session.getSnapshot().entries?.[0]?.title).toBe("Refreshed"))
    expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toEqual([
      "first",
      "older",
    ])
    expect(session.getSnapshot().availableAgents).toEqual(["codex", "claude-code"])
    expect(session.getSnapshot().hasMoreSessions).toBe(true)
    expect(mocks.openSessionActivityStream).toHaveBeenCalledOnce()
    expect(read).toHaveBeenCalledTimes(2)
    expect(refresh).toHaveBeenCalledOnce()
  })

  it("retries a timed-out head refresh before appending without discarding loaded history", async () => {
    const first = entry("first")
    const read = vi
      .fn()
      .mockResolvedValueOnce({ entries: [first], exhausted: false })
      .mockResolvedValueOnce({ entries: [entry("second")], exhausted: false })
      .mockResolvedValueOnce({ entries: [entry("third")], exhausted: true })
    const refresh = vi
      .fn()
      .mockRejectedValueOnce(new SessionActivityTimeout("Refresh timed out"))
      .mockResolvedValueOnce({ entries: [first], exhausted: false })
    const close = vi.fn()
    mocks.openSessionActivityStream.mockReturnValueOnce({ read, refresh, close })
    const { session } = start()
    await ready(session)
    await session.loadMoreSessions()
    session.refreshList()
    await vi.waitFor(() => expect(session.getSnapshot().listError).toBe(true))
    await session.loadMoreSessions()
    expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toEqual([
      "first",
      "second",
      "third",
    ])
    expect(session.getSnapshot().listError).toBe(false)
    expect(refresh).toHaveBeenCalledTimes(2)
    expect(close).not.toHaveBeenCalled()
  })

  it("includes an unloaded session that moves into an in-flight append", async () => {
    const pending = deferred<IpcModule.SessionActivityBatch>()
    const first = entry("first", { timestamp: "2026-01-01T03:00:00Z" })
    const tail = entry("tail", { timestamp: "2026-01-01T02:00:00Z" })
    const moved = entry("moved", { timestamp: "2026-01-01T01:30:00Z" })
    const nextTail = entry("next-tail", { timestamp: "2026-01-01T01:00:00Z" })
    const read = vi
      .fn()
      .mockResolvedValueOnce({ entries: [first], exhausted: false })
      .mockResolvedValueOnce({ entries: [tail], exhausted: false })
      .mockReturnValueOnce(pending.promise)
    const refresh = vi.fn().mockResolvedValue({ entries: [first], exhausted: false })
    mocks.openSessionActivityStream.mockReturnValueOnce({ read, refresh, close: vi.fn() })
    const { session } = start()
    await ready(session)
    await session.loadMoreSessions()
    const append = session.loadMoreSessions()
    mocks.events.get("update")!(update(moved, { metadata: true }))
    pending.resolve({ entries: [nextTail], exhausted: false })
    await append
    await vi.waitFor(() => expect(refresh).toHaveBeenCalledOnce())
    expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toContain("moved")
  })

  it("keeps live edits to an unseen row across a failed append and its manual retry", async () => {
    const first = entry("first", { timestamp: "2026-01-01T03:00:00Z" })
    const old = entry("older", { title: "Old title", timestamp: "2026-01-01T02:00:00Z" })
    const read = vi
      .fn()
      .mockResolvedValueOnce({ entries: [first], exhausted: false })
      .mockRejectedValueOnce(new Error("Append failed"))
      .mockResolvedValueOnce({ entries: [old], exhausted: true })
    const refresh = vi.fn().mockResolvedValue({ entries: [first], exhausted: false })
    mocks.openSessionActivityStream.mockReturnValueOnce({ read, refresh, close: vi.fn() })
    const { session } = start()
    await ready(session)
    await session.loadMoreSessions()
    expect(session.getSnapshot().loadMoreSessionsError).toBe(true)

    mocks.events.get("update")!(update({ ...old, title: "New title" }, { title: true }))
    await session.loadMoreSessions()
    expect(session.getSnapshot().entries?.find((row) => row.sessionId === "older")?.title).toBe(
      "New title",
    )
    expect(mocks.openSessionActivityStream).toHaveBeenCalledOnce()
  })

  it("reads a fresh head before publishing after replaying a timed-out reset", async () => {
    const first = entry("first", { timestamp: "2026-01-01T03:00:00Z" })
    const older = entry("older", { timestamp: "2026-01-01T02:00:00Z" })
    const admitted = entry("admitted", { timestamp: "2026-01-01T04:00:00Z" })
    const read = vi
      .fn()
      .mockResolvedValueOnce({ entries: [first], exhausted: false })
      .mockResolvedValueOnce({ entries: [older], exhausted: false })
    const replay = deferred<IpcModule.SessionActivityBatch>()
    const refresh = vi
      .fn()
      .mockRejectedValueOnce(new SessionActivityTimeout("Refresh timed out"))
      .mockReturnValueOnce(replay.promise)
    const close = vi.fn()
    const fresh = deferred<IpcModule.SessionActivityBatch>()
    mocks.openSessionActivityStream
      .mockReturnValueOnce({ read, refresh, close })
      .mockReturnValueOnce({ read: () => fresh.promise, close: vi.fn() })
    const { session } = start()
    await ready(session)
    await session.loadMoreSessions()
    session.refreshList()
    await vi.waitFor(() => expect(session.getSnapshot().listError).toBe(true))

    mocks.events.get("update")!(update(admitted, { metadata: true }))
    session.refreshList()
    await vi.waitFor(() => expect(refresh).toHaveBeenCalledTimes(2))
    expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toContain("admitted")
    replay.resolve({ entries: [first], exhausted: false, reset: true, replayedRefresh: true })
    await vi.waitFor(() => expect(mocks.openSessionActivityStream).toHaveBeenCalledTimes(2))
    expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toContain("admitted")
    expect(close).toHaveBeenCalledOnce()

    fresh.resolve({ entries: [admitted, first], exhausted: false })
    await vi.waitFor(() => expect(session.getSnapshot().listError).toBe(false))
    expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toEqual([
      "admitted",
      "first",
    ])
  })

  it("refreshes the head after replaying an ordinary refresh without dropping appended history", async () => {
    const first = entry("first", { title: "Original title" })
    const older = entry("older")
    const read = vi
      .fn()
      .mockResolvedValueOnce({ entries: [first], exhausted: false })
      .mockResolvedValueOnce({ entries: [older], exhausted: true })
    const fresh = deferred<IpcModule.SessionActivityBatch>()
    const refresh = vi
      .fn()
      .mockResolvedValueOnce({
        entries: [{ ...first, title: "Replayed title" }],
        exhausted: false,
        replayedRefresh: true,
      })
      .mockReturnValueOnce(fresh.promise)
    const close = vi.fn()
    mocks.openSessionActivityStream.mockReturnValueOnce({ read, refresh, close })
    const { session } = start()
    await ready(session)
    await session.loadMoreSessions()

    session.refreshList()
    await vi.waitFor(() => expect(refresh).toHaveBeenCalledTimes(2))
    expect(session.getSnapshot().entries?.find((row) => row.sessionId === "first")?.title).toBe(
      "Original title",
    )
    fresh.resolve({ entries: [{ ...first, title: "Fresh title" }], exhausted: true })
    await vi.waitFor(() =>
      expect(
        session.getSnapshot().entries?.find((row) => row.sessionId === "first")?.title,
      ).toBe("Fresh title"),
    )
    expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toEqual([
      "first",
      "older",
    ])
    expect(close).not.toHaveBeenCalled()
  })

  it.each(["success", "failure"])(
    "rejects an invalidated append %s before a replacement arrives",
    async (outcome) => {
      const pending = deferred<IpcModule.SessionActivityBatch>()
      const replacement = deferred<IpcModule.SessionActivityBatch>()
      const read = vi
        .fn()
        .mockResolvedValueOnce({ entries: [entry("first")], exhausted: false })
        .mockReturnValueOnce(pending.promise)
      mocks.openSessionActivityStream
        .mockReturnValueOnce({ read, close: vi.fn() })
        .mockReturnValueOnce({ read: () => replacement.promise, close: vi.fn() })
      const { session } = start()
      await ready(session)
      const append = session.loadMoreSessions()
      mocks.events.get("index")!({ seq: 2, cause: "removed", removal: "deleted" })
      if (outcome === "failure") pending.reject(new Error("Obsolete cursor"))
      else pending.resolve({ entries: [entry("deleted")], exhausted: true })
      await append
      expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toEqual(["first"])
      expect(session.getSnapshot().loadMoreSessionsError).toBe(false)
      expect(session.getSnapshot().loadingMoreSessions).toBe(false)
      replacement.resolve({ entries: [entry("current")], exhausted: true })
      await vi.waitFor(() =>
        expect(session.getSnapshot().entries?.[0]?.sessionId).toBe("current"),
      )
    },
  )

  it("keeps a valid append that finishes hidden and reconciles its cursor on resume", async () => {
    const pending = deferred<IpcModule.SessionActivityBatch>()
    const read = vi
      .fn()
      .mockResolvedValueOnce({ entries: [entry("first")], exhausted: false })
      .mockReturnValueOnce(pending.promise)
    const refresh = vi.fn().mockResolvedValue({ entries: [entry("first")], exhausted: true })
    mocks.openSessionActivityStream.mockReturnValueOnce({ read, refresh, close: vi.fn() })
    const { session } = start()
    await ready(session)
    const append = session.loadMoreSessions()
    mocks.events.get("visibility")!(false)
    pending.resolve({ entries: [entry("older")], exhausted: true })
    await append
    mocks.events.get("visibility")!(true)
    await vi.waitFor(() => expect(refresh).toHaveBeenCalledExactlyOnceWith(true))
    expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toEqual([
      "first",
      "older",
    ])
  })

  it("reconciles retained rows after a hidden window missed a session update", async () => {
    const read = vi
      .fn()
      .mockResolvedValueOnce({ entries: [entry("first")], exhausted: false })
      .mockResolvedValueOnce({ entries: [entry("older")], exhausted: false })
      .mockResolvedValueOnce({ entries: [entry("moved")], exhausted: true })
    const refresh = vi.fn().mockResolvedValue({
      entries: [entry("first")],
      exhausted: false,
      reset: true,
    })
    mocks.openSessionActivityStream.mockReturnValueOnce({ read, refresh, close: vi.fn() })
    const { session } = start()
    await ready(session)
    await session.loadMoreSessions()
    mocks.events.get("visibility")!(false)
    mocks.events.get("update")!(update(entry("moved"), { metadata: true }))
    mocks.events.get("visibility")!(true)
    await vi.waitFor(() =>
      expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toEqual(["first"]),
    )
    expect(refresh).toHaveBeenCalledExactlyOnceWith(true)

    await session.loadMoreSessions()
    expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toEqual([
      "first",
      "moved",
    ])
  })

  it.each([
    { activityWindowDays: DEFAULT_SETTINGS.activityWindowDays === 1 ? 7 : 1 },
    { disabledAgents: ["claude"] },
  ])("discards an append when session settings change to %j", async (scope) => {
    const obsolete = deferred<IpcModule.SessionActivityBatch>()
    const read = vi
      .fn()
      .mockResolvedValueOnce({ entries: [entry("first")], exhausted: false })
      .mockReturnValueOnce(obsolete.promise)
    const close = vi.fn()
    const replacement = vi.fn().mockRejectedValueOnce(new Error("Unavailable"))
    mocks.openSessionActivityStream
      .mockReturnValueOnce({ read, close })
      .mockReturnValueOnce({ read: replacement, close: vi.fn() })
    const { session } = start()
    await ready(session)
    const append = session.loadMoreSessions()
    expect(read).toHaveBeenCalledTimes(2)

    mocks.events.get("settings")!({ ...DEFAULT_SETTINGS, ...scope })
    expect(close).toHaveBeenCalledOnce()
    expect(session.getSnapshot().entries).toBeNull()
    expect(session.getSnapshot().hasMoreSessions).toBe(false)
    obsolete.resolve({ entries: [entry("previous-scope")], exhausted: false })
    await append
    await vi.waitFor(() => expect(session.getSnapshot().listError).toBe(true))
    expect(session.getSnapshot().entries).toBeNull()
  })

  it("reports and retries a local list failure independently of the stream", async () => {
    mocks.listOverviewSessions
      .mockRejectedValueOnce(new Error("Read failed"))
      .mockResolvedValueOnce([entry("local")])
    const { session } = start()
    const stopLocal = session.subscribeLocalEntries(() => {})
    await ready(session)
    await vi.waitFor(() => expect(session.getSnapshot().localEntriesError).toBe(true))
    expect(session.getSnapshot().listError).toBe(false)
    session.retryLocalEntries()
    await vi.waitFor(() =>
      expect(session.getSnapshot().localEntries?.[0]?.sessionId).toBe("local"),
    )
    expect(session.getSnapshot().localEntriesError).toBe(false)
    expect(mocks.openSessionActivityStream).toHaveBeenCalledOnce()
    stopLocal()
  })

  it("keeps the real Overview local across crowded remote refreshes and visibility changes", async () => {
    const now = Date.now()
    const remoteRows = Array.from({ length: 500 }, (_, i) =>
      entry(`remote-${i}`, {
        remoteHostId: "host",
        timestamp: new Date(now - i).toISOString(),
      }),
    )
    const local = entry("local", { timestamp: new Date(now - 1000).toISOString() })
    const wsl = entry("wsl", {
      wslDistro: "Ubuntu",
      timestamp: new Date(now - 2000).toISOString(),
    })
    mocks.listRecentSessions.mockResolvedValue(remoteRows)
    mocks.listOverviewSessions.mockResolvedValue([local, wsl])
    let overviewVisible: (visible: boolean) => void = () => undefined
    const adapter: MainOverviewAdapter = {
      getUsage: async () => ({
        providers: [],
        days: [],
        previousDays: [],
        generatedAt: "test",
      }),
      getAllowanceUsage: async () => ({
        utilizationSpanDays: 28,
        accounts: [],
        rangeStartEpoch: 0,
        rangeEndEpoch: 1,
        generatedAt: "test",
      }),
      getLiveUsage: async () => ({
        providers: [],
        errors: [],
        meters: [],
        generatedAt: "test",
      }),
      getSessionLimitAllocations: async () => ({ allocations: [], generatedAt: "test" }),
      getVisible: async () => true,
      onVisible: async (handler) => {
        overviewVisible = handler
        return () => undefined
      },
      onLiveUsageChanged: async () => () => undefined,
      onLimitEstimatesChanged: async () => () => undefined,
      onSessionIndexChanged: async () => () => undefined,
      onSessionUpdated: async () => () => undefined,
    }
    const activity = new MainActivitySession()
    sessions.push(activity)
    const overview = new MainOverviewSession(activity, adapter, {
      scanSource: { getSnapshot: () => ({ running: false }), subscribe: () => () => undefined },
      backlogSource: {
        getSnapshot: () => ({ active: false }),
        subscribe: () => () => undefined,
      },
      rememberPlan: () => undefined,
    })
    const observed: string[][] = []
    const stopOverview = overview.subscribe(() => {
      observed.push(
        (overview.getSnapshot().recentSessions ?? []).map((row) => row.sessionId ?? ""),
      )
    })
    const stopLocal = activity.subscribeLocalEntries(() => undefined)
    try {
      await vi.waitFor(() =>
        expect(overview.getSnapshot().recentSessions?.map((row) => row.sessionId)).toEqual([
          "local",
          "wsl",
        ]),
      )
      expect(activity.getSnapshot().entries).toHaveLength(500)
      expect(activity.getSnapshot().entries?.every((row) => row.remoteHostId === "host")).toBe(
        true,
      )

      const refreshed = [
        entry("new-remote", { remoteHostId: "host" }),
        ...remoteRows.slice(0, 499),
      ]
      mocks.listRecentSessions.mockResolvedValue(refreshed)
      mocks.events.get("index")!({ seq: 1, cause: "invalidated" })
      await vi.waitFor(() =>
        expect(activity.getSnapshot().entries?.[0]?.sessionId).toBe("new-remote"),
      )
      expect(overview.getSnapshot().recentSessions?.map((row) => row.sessionId)).toEqual([
        "local",
        "wsl",
      ])

      mocks.events.get("visibility")!(false)
      overviewVisible(false)
      const readsWhileVisible = mocks.listOverviewSessions.mock.calls.length
      mocks.listOverviewSessions.mockResolvedValue([entry("local-after-resume"), wsl])
      mocks.events.get("index")!({ seq: 2, cause: "invalidated" })
      expect(mocks.listOverviewSessions).toHaveBeenCalledTimes(readsWhileVisible)
      expect(overview.getSnapshot().recentSessions?.map((row) => row.sessionId)).toEqual([
        "local",
        "wsl",
      ])

      mocks.events.get("visibility")!(true)
      overviewVisible(true)
      await vi.waitFor(() =>
        expect(overview.getSnapshot().recentSessions?.map((row) => row.sessionId)).toEqual([
          "local-after-resume",
          "wsl",
        ]),
      )
      expect(observed.flat().some((id) => id.includes("remote"))).toBe(false)

      const stopSessions = activity.subscribe(() => undefined)
      try {
        const remote = activity.getSnapshot().entries?.[0]
        expect(remote?.remoteHostId).toBe("host")
        activity.selectEntry(remote!)
        expect(activity.getSnapshot().subject).toMatchObject({
          sessionId: "new-remote",
          remoteHostId: "host",
        })
        expect(activity.getSnapshot().entries).toHaveLength(500)
      } finally {
        stopSessions()
      }
    } finally {
      stopLocal()
      stopOverview()
      overview.dispose()
    }
  })

  it("reopens the same detail only on a deliberate reveal without reloading analysis", async () => {
    const { session } = start()
    await ready(session)
    const before = session.getSnapshot()
    const reads = mocks.loadSessionAnalysis.mock.calls.length
    session.revealDetail()
    session.revealDetail()
    expect(session.getSnapshot().detailRevealRevision).toBe(before.detailRevealRevision + 2)
    expect(session.getSnapshot().subject).toBe(before.subject)
    expect(mocks.loadSessionAnalysis).toHaveBeenCalledTimes(reads)
    session.clearSelection()
    session.revealDetail()
    expect(session.getSnapshot().detailRevealRevision).toBe(before.detailRevealRevision + 2)
  })

  it("loads the shared list for a visible window without starting detail work", async () => {
    const { session } = startList()

    await ready(session)

    expect(session.getSnapshot().active).toBe(false)
    expect(session.getSnapshot().entries?.map((item) => item.sessionId)).toEqual(["one", "two"])
    expect(mocks.loadSessionAnalysis).not.toHaveBeenCalled()
    expect(mocks.getLiveUsage).not.toHaveBeenCalled()
    expect(mocks.getSessionQuota).not.toHaveBeenCalled()
    expect(mocks.noteInteraction).not.toHaveBeenCalled()
  })

  it("keeps one list request when the detail pane is added while it is pending", async () => {
    const pending = deferred<ActivityEntryPayload[]>()
    mocks.listRecentSessions.mockReturnValueOnce(pending.promise)
    const { session } = startList()
    await vi.waitFor(() => expect(mocks.listRecentSessions).toHaveBeenCalledOnce())

    session.subscribe(() => {})
    expect(mocks.listRecentSessions).toHaveBeenCalledOnce()
    pending.resolve([entry("shared")])

    await vi.waitFor(() => expect(session.getSnapshot().entries?.[0]?.sessionId).toBe("shared"))
    expect(mocks.loadSessionAnalysis).toHaveBeenCalledOnce()
  })

  it("loads default detail data once when the detail pane joins a loaded list", async () => {
    const { session } = startList()
    await ready(session)
    mocks.loadSessionAnalysis.mockClear()
    mocks.getSessionQuota.mockClear()

    session.subscribe(() => {})

    await vi.waitFor(() => expect(mocks.loadSessionAnalysis).toHaveBeenCalledOnce())
    await vi.waitFor(() => expect(mocks.getSessionQuota).toHaveBeenCalledOnce())
  })

  it.each(["pending", "empty"] as const)(
    "keeps explicit agent navigation unselected when the initial list is %s",
    async (initialList) => {
      const pending = deferred<ActivityEntryPayload[]>()
      mocks.listRecentSessions.mockReturnValueOnce(
        initialList === "pending" ? pending.promise : Promise.resolve([]),
      )
      const { session } = start()
      await vi.waitFor(() => expect(mocks.listRecentSessions).toHaveBeenCalledOnce())
      if (initialList === "empty") await ready(session)

      const navigation = new MainWindowNavigationSession(session)
      navigation.navigate({
        section: "activity",
        filters: { agents: ["codex"], result: "all", spend: "all" },
        subject: null,
      })
      const now = Date.now()
      const entries = [
        entry("newer-claude", { agent: "claude-code", timestamp: new Date(now).toISOString() }),
        entry("older-codex", { agent: "codex", timestamp: new Date(now - 1000).toISOString() }),
      ]
      if (initialList === "pending") pending.resolve(entries)
      else {
        mocks.listRecentSessions.mockResolvedValueOnce(entries)
        session.refreshList()
      }

      await vi.waitFor(() => expect(session.getSnapshot().entries).toHaveLength(2))
      expect(session.getSnapshot().filters.agents).toEqual(["codex"])
      expect(session.getSnapshot().subject).toBeNull()
      expect(mocks.loadSessionAnalysis).not.toHaveBeenCalled()
      expect(mocks.getSessionQuota).not.toHaveBeenCalled()

      session.selectEntry(
        session.getSnapshot().entries!.find((item) => item.agent === "codex")!,
      )
      expect(session.getSnapshot().subject).toMatchObject({
        agent: "codex",
        sessionId: "older-codex",
      })
    },
  )

  it("selects a default after ordinary Sessions opening with a pending list", async () => {
    const pending = deferred<ActivityEntryPayload[]>()
    mocks.listRecentSessions.mockReturnValueOnce(pending.promise)
    const { session } = start()
    await vi.waitFor(() => expect(mocks.listRecentSessions).toHaveBeenCalledOnce())
    const navigation = new MainWindowNavigationSession(session)
    navigation.select("agents")
    navigation.select("activity")
    pending.resolve([entry("default")])

    await vi.waitFor(() =>
      expect(session.getSnapshot().subject).toMatchObject({ sessionId: "default" }),
    )
    expect(mocks.loadSessionAnalysis).toHaveBeenCalledOnce()
  })

  it("keeps explicit empty selection when agent navigation matches the current destination", async () => {
    const pending = deferred<ActivityEntryPayload[]>()
    mocks.listRecentSessions.mockReturnValueOnce(pending.promise)
    const { session } = start()
    await vi.waitFor(() => expect(mocks.listRecentSessions).toHaveBeenCalledOnce())
    const filters = { agents: ["codex"], result: "all", spend: "all" } as const
    session.restoreNavigation({ ...filters, agents: [...filters.agents] }, null)
    const navigation = new MainWindowNavigationSession(session)
    navigation.navigate({
      section: "activity",
      filters: { ...filters, agents: [...filters.agents] },
      subject: null,
    })
    pending.resolve([entry("newer-claude"), entry("older-codex", { agent: "codex" })])

    await vi.waitFor(() => expect(session.getSnapshot().entries).toHaveLength(2))
    expect(session.getSnapshot().subject).toBeNull()
    expect(mocks.loadSessionAnalysis).not.toHaveBeenCalled()
  })

  it("pauses and rejects a pending list while hidden, then reloads on resume", async () => {
    const pending = deferred<ActivityEntryPayload[]>()
    mocks.listRecentSessions.mockReturnValueOnce(pending.promise)
    const { session } = startList()
    await vi.waitFor(() => expect(mocks.listRecentSessions).toHaveBeenCalledOnce())

    mocks.events.get("visibility")!(false)
    pending.resolve([entry("stale")])
    await Promise.resolve()
    expect(session.getSnapshot().entries).toBeNull()

    mocks.listRecentSessions.mockResolvedValueOnce([entry("fresh")])
    mocks.events.get("visibility")!(true)
    await vi.waitFor(() => expect(session.getSnapshot().entries?.[0]?.sessionId).toBe("fresh"))
    expect(mocks.listRecentSessions).toHaveBeenCalledTimes(2)
    expect(mocks.loadSessionAnalysis).not.toHaveBeenCalled()
  })

  it("rejects a pending list after its last subscriber is disposed", async () => {
    const pending = deferred<ActivityEntryPayload[]>()
    mocks.listRecentSessions.mockReturnValueOnce(pending.promise)
    const { session, stop } = startList()
    await vi.waitFor(() => expect(mocks.listRecentSessions).toHaveBeenCalledOnce())

    stop()
    pending.resolve([entry("disposed")])
    await Promise.resolve()
    expect(session.getSnapshot().entries).toBeNull()
  })

  it("patches a list row without analyzing it when detail is not active", async () => {
    const { session } = startList()
    await ready(session)
    mocks.events.get("update")!(update(entry("one", { title: "Updated" })))

    await vi.waitFor(() => expect(session.getSnapshot().entries?.[0]?.title).toBe("Updated"))
    expect(mocks.loadSessionAnalysis).not.toHaveBeenCalled()
  })

  it("keeps a pending list response across a filter-only settings update", async () => {
    const pending = deferred<ActivityEntryPayload[]>()
    mocks.listRecentSessions.mockReturnValueOnce(pending.promise)
    const { session } = startList()
    await vi.waitFor(() => expect(mocks.listRecentSessions).toHaveBeenCalledOnce())

    mocks.events.get("settings")!({ ...DEFAULT_SETTINGS, sessionFilter: "failing" })
    pending.resolve([entry("after-filter")])

    await vi.waitFor(() =>
      expect(session.getSnapshot().entries?.[0]?.sessionId).toBe("after-filter"),
    )
    expect(mocks.listRecentSessions).toHaveBeenCalledOnce()
  })

  it("keeps list refreshes alive when the detail subscriber leaves", async () => {
    const { session } = startList()
    await ready(session)
    const detailStop = session.subscribe(() => {})
    await vi.waitFor(() => expect(mocks.loadSessionAnalysis).toHaveBeenCalledOnce())
    const usageCalls = mocks.getLiveUsage.mock.calls.length
    detailStop()
    mocks.listRecentSessions.mockResolvedValueOnce([entry("refreshed")])
    mocks.events.get("index")!({ seq: 2, cause: "invalidated" })

    await vi.waitFor(() =>
      expect(session.getSnapshot().entries?.[0]?.sessionId).toBe("refreshed"),
    )
    expect(mocks.getLiveUsage).toHaveBeenCalledTimes(usageCalls)
  })

  function commitDetail(session: MainActivitySession) {
    const subject = session.getSnapshot().subject
    if (!subject) throw new Error("Expected a subject")
    const key = sessionKey(subject)
    session.presentDetail(
      key,
      sessionContext(subject, {
        route: "return",
        isActive: undefined,
        snoozed: new Set(),
        now: Date.now(),
      }),
    )
    return key
  }

  it("records automatic default-session exposure without sending identity", async () => {
    const { session } = start()
    await ready(session)
    await vi.waitFor(() => expect(session.getSnapshot().analysis).not.toBeNull())
    commitDetail(session)
    await vi.waitFor(() =>
      expect(mocks.noteInteraction).toHaveBeenCalledWith({
        kind: "sessionDetailStateObserved",
        visit: expect.any(String),
        state: "ready",
        origin: "automatic",
      }),
    )
    expect(mocks.noteInteraction).toHaveBeenCalledWith({
      kind: "surfaceViewed",
      surface: "session_detail",
      origin: "automatic",
    })
    expect(
      mocks.noteInteraction.mock.calls.some(([interaction]) =>
        Object.keys(interaction as object).some((key) =>
          ["identity", "agent", "sessionId", "wslDistro"].includes(key),
        ),
      ),
    ).toBe(false)
  })

  it("records a restored external session as user exposure only after activation", async () => {
    const { session } = start(false)
    session.restoreNavigation(
      parseSessionFilters("all"),
      { agent: "codex", sessionId: "linked", wslDistro: null },
      "user",
    )
    expect(mocks.noteInteraction).not.toHaveBeenCalledWith(
      expect.objectContaining({ surface: "session_detail" }),
    )

    session.subscribe(() => {})
    await vi.waitFor(() => expect(session.getSnapshot().active).toBe(true))
    commitDetail(session)
    await vi.waitFor(() =>
      expect(mocks.noteInteraction).toHaveBeenCalledWith({
        kind: "surfaceViewed",
        surface: "session_detail",
        origin: "user",
      }),
    )
  })

  it("records list and related-session navigation as user exposure", async () => {
    const { session } = start()
    await ready(session)
    await vi.waitFor(() => expect(session.getSnapshot().analysis).not.toBeNull())
    session.clearSelection()
    mocks.noteInteraction.mockClear()

    session.selectEntry(session.getSnapshot().entries![1]!)
    commitDetail(session)
    session.openRelated({ agent: "claude", sessionId: "related", wslDistro: null })
    commitDetail(session)

    expect(
      mocks.noteInteraction.mock.calls.filter(
        ([interaction]) =>
          interaction.kind === "surfaceViewed" &&
          interaction.surface === "session_detail" &&
          interaction.origin === "user",
      ),
    ).toHaveLength(2)
  })

  it.each([
    ["empty", null],
    ["error", new Error("Unavailable")],
  ] as const)("records the %s session-detail state", async (state, result) => {
    if (result instanceof Error) mocks.loadSessionAnalysis.mockRejectedValue(result)
    else mocks.loadSessionAnalysis.mockResolvedValue(result)
    const { session } = start()
    await ready(session)
    await vi.waitFor(() => expect(session.getSnapshot().analysis).not.toBeNull())
    commitDetail(session)

    await vi.waitFor(() =>
      expect(mocks.noteInteraction).toHaveBeenCalledWith({
        kind: "sessionDetailStateObserved",
        visit: expect.any(String),
        state,
        origin: "automatic",
      }),
    )
  })

  it("starts a new exposure after selection is cleared", async () => {
    const { session } = start()
    await ready(session)
    await vi.waitFor(() => expect(session.getSnapshot().analysis).not.toBeNull())
    mocks.noteInteraction.mockClear()
    const selected = session.getSnapshot().entries![0]!

    session.clearSelection()
    session.selectEntry(selected)
    commitDetail(session)

    expect(mocks.noteInteraction).toHaveBeenCalledWith({
      kind: "surfaceViewed",
      surface: "session_detail",
      origin: "user",
    })
  })

  it("links a popover request to one visible visit and replaces the ID on return", async () => {
    const visit = "44444444-4444-4444-8444-444444444444"
    const { session } = start()
    await ready(session)
    session.restoreNavigation(
      parseSessionFilters("all"),
      { agent: "codex", sessionId: "linked", wslDistro: null },
      "user",
      false,
      false,
      { route: "popover", visit },
    )
    expect(mocks.noteInteraction).not.toHaveBeenCalledWith(
      expect.objectContaining({ kind: "sessionDetailViewed", visit }),
    )

    const key = commitDetail(session)
    commitDetail(session)
    session.noteDetailAction(key, { kind: "sessionDetailTabSelected", tab: "cost" })
    session.noteDetailAction(key, {
      kind: "sessionDetailInteraction",
      action: "limits_expanded",
    })
    session.noteDetailAction(key, {
      kind: "sessionDetailInteraction",
      action: "limits_expanded",
    })
    session.presentDetail(null)
    session.noteDetailAction(key, { kind: "sessionDetailTabSelected", tab: "tools" })
    commitDetail(session)

    const payloads = mocks.noteInteraction.mock.calls.map(([payload]) => payload)
    const views = payloads.filter(({ kind }) => kind === "sessionDetailViewed")
    expect(views).toEqual([
      expect.objectContaining({
        visit,
        context: expect.objectContaining({ entryRoute: "popover" }),
      }),
      expect.objectContaining({
        visit: expect.not.stringMatching(visit),
        context: expect.objectContaining({ entryRoute: "return" }),
      }),
    ])
    expect(payloads.filter(({ kind }) => kind === "sessionDetailTabSelected")).toEqual([
      expect.objectContaining({ visit, tab: "cost" }),
    ])
    expect(payloads.filter(({ kind }) => kind === "sessionDetailInteraction")).toEqual([
      expect.objectContaining({ visit, action: "limits_expanded" }),
    ])
  })

  it("waits for a pending popover target when window visibility arrives first", async () => {
    vi.stubGlobal("__ANTIBURN_WINDOW_GENERATION__", 7)
    const { session } = start()
    const navigation = new MainWindowNavigationSession(session)
    const stop = navigation.subscribe(() => {})
    try {
      await ready(session)
      commitDetail(session)
      mocks.events.get("visibility")!(false)
      mocks.noteInteraction.mockClear()
      const visit = "44444444-4444-4444-8444-444444444444"
      const target = { agent: "codex", sessionId: "target", wslDistro: null }
      const request = {
        revision: 1,
        destination: { section: "activity", target },
        sessionEntry: "popover",
        sessionVisit: visit,
      }
      const pending = deferred<typeof request>()
      mocks.peekMainWindowNavigationTarget.mockReturnValueOnce(pending.promise)
      mocks.events.get("visibility")!(true)
      commitDetail(session)
      expect(mocks.noteInteraction).not.toHaveBeenCalled()

      pending.resolve(request)
      await vi.waitFor(() => expect(session.getSnapshot().active).toBe(true))
      expect(session.getSnapshot().subject).toEqual(target)
      commitDetail(session)
      mocks.events.get("navigationTarget")!(request)
      commitDetail(session)
      expect(
        mocks.noteInteraction.mock.calls
          .map(([event]) => event)
          .filter(({ kind }) => kind === "sessionDetailViewed"),
      ).toEqual([
        expect.objectContaining({
          visit,
          context: expect.objectContaining({ entryRoute: "popover" }),
        }),
      ])
    } finally {
      stop()
      vi.unstubAllGlobals()
    }
  })

  it.each([true, false])(
    "tracks detail visits only during the Cloud session when signed-out analytics is off (environment disabled: %s)",
    async (analyticsEnvironmentDisabled) => {
      mocks.appInfo.mockResolvedValue({
        analyticsSupported: true,
        analyticsEnvironmentDisabled,
      })
      mocks.watchCloudAccount.mockImplementation(async (handler) => {
        mocks.events.set("cloudAccount", handler)
      })
      const { session } = start()
      await ready(session)
      mocks.events.get("settings")!({
        ...DEFAULT_SETTINGS,
        analyticsEnabled: analyticsEnvironmentDisabled,
      })
      const account = mocks.events.get("cloudAccount")!
      commitDetail(session)
      account({
        status: "offline",
        analyticsRequired: true,
      })
      const key = commitDetail(session)
      session.noteDetailAction(key, { kind: "sessionDetailTabSelected", tab: "tools" })
      account({ status: "signed_out", identity: null, analyticsRequired: false })
      commitDetail(session)
      session.noteDetailAction(key, { kind: "sessionDetailTabSelected", tab: "cost" })
      const events = mocks.noteInteraction.mock.calls.map(([event]) => event)
      expect(events.filter(({ kind }) => kind === "sessionDetailViewed")).toHaveLength(1)
      expect(events.filter(({ kind }) => kind === "sessionDetailTabSelected")).toEqual([
        expect.objectContaining({ tab: "tools" }),
      ])
    },
  )

  it("keeps an enabled visit during initial account binding and isolates logout or identity changes", async () => {
    mocks.watchCloudAccount.mockImplementation(async (handler) => {
      mocks.events.set("cloudAccount", handler)
    })
    const { session } = start()
    await ready(session)
    const key = commitDetail(session)
    const account = mocks.events.get("cloudAccount")!
    const views = () =>
      mocks.noteInteraction.mock.calls
        .map(([event]) => event)
        .filter(({ kind }) => kind === "sessionDetailViewed")

    account({
      status: "signed_in",
      identity: { id: "first", login: "fixture" },
      analyticsRequired: true,
    })
    commitDetail(session)
    expect(views()).toHaveLength(1)
    session.noteDetailAction(key, { kind: "sessionDetailTabSelected", tab: "tools" })
    expect(mocks.noteInteraction).toHaveBeenCalledWith(
      expect.objectContaining({ kind: "sessionDetailTabSelected", visit: views()[0].visit }),
    )

    account({
      status: "signed_in",
      identity: { id: "second", login: "fixture" },
      analyticsRequired: true,
    })
    commitDetail(session)
    expect(views()).toHaveLength(2)
    expect(views()[1].visit).not.toBe(views()[0].visit)

    account({ status: "signed_out", identity: null, analyticsRequired: false })
    commitDetail(session)
    expect(views()).toHaveLength(3)
    expect(views()[2].visit).not.toBe(views()[1].visit)
  })

  it("ends an offline account visit on logout without a visible identity", async () => {
    mocks.watchCloudAccount.mockImplementation(async (handler) => {
      mocks.events.set("cloudAccount", handler)
    })
    const { session } = start()
    await ready(session)
    const account = mocks.events.get("cloudAccount")!
    account({ status: "offline", identity: null, analyticsRequired: true })
    commitDetail(session)
    account({ status: "signed_out", identity: null, analyticsRequired: false })
    commitDetail(session)
    const views = mocks.noteInteraction.mock.calls
      .map(([event]) => event)
      .filter(({ kind }) => kind === "sessionDetailViewed")
    expect(views).toHaveLength(2)
    expect(views[1].visit).not.toBe(views[0].visit)
  })

  it("retires the visible visit and any pending visit ID across consent changes", async () => {
    const { session } = start()
    await ready(session)
    const key = commitDetail(session)
    const pendingId = "44444444-4444-4444-8444-444444444444"
    const subject = session.getSnapshot().subject!
    const settings = mocks.events.get("settings")!

    settings({ ...DEFAULT_SETTINGS, analyticsEnabled: false })
    session.restoreNavigation(parseSessionFilters("all"), subject, "user", false, false, {
      route: "popover",
      visit: pendingId,
    })
    commitDetail(session)
    session.noteDetailAction(key, { kind: "sessionDetailTabSelected", tab: "tools" })
    settings(DEFAULT_SETTINGS)
    commitDetail(session)
    session.noteDetailAction(key, { kind: "sessionDetailTabSelected", tab: "cost" })

    const events = mocks.noteInteraction.mock.calls.map(([event]) => event)
    const views = events.filter(({ kind }) => kind === "sessionDetailViewed")
    expect(views).toHaveLength(2)
    expect(views[1].visit).toEqual(expect.any(String))
    expect(views[1].visit).not.toBe(views[0].visit)
    expect(views[1].visit).not.toBe(pendingId)
    expect(events.filter(({ kind }) => kind === "sessionDetailTabSelected")).toEqual([
      expect.objectContaining({ tab: "cost", visit: views[1].visit }),
    ])
  })

  it.each([
    { filtered: false, route: "session_list" },
    { filtered: true, route: "filtered_list" },
  ])(
    "attributes reopening the same concealed session to $route",
    async ({ filtered, route }) => {
      const { session } = start()
      await ready(session)
      const entry = session.getSnapshot().entries![0]!
      commitDetail(session)
      if (filtered) session.setSpendFilter("notable")
      session.selectEntry(entry)
      commitDetail(session)
      session.presentDetail(null)
      session.selectEntry(entry)
      commitDetail(session)

      const views = mocks.noteInteraction.mock.calls
        .map(([payload]) => payload)
        .filter(({ kind }) => kind === "sessionDetailViewed")
      expect(views).toEqual([
        expect.objectContaining({
          origin: "automatic",
          context: expect.objectContaining({ entryRoute: "automatic" }),
        }),
        expect.objectContaining({
          origin: "user",
          context: expect.objectContaining({ entryRoute: route }),
        }),
      ])
      expect(views[1]?.visit).not.toBe(views[0]?.visit)
    },
  )

  it("leaves older sessions unselected", async () => {
    const yesterday = new Date()
    yesterday.setDate(yesterday.getDate() - 1)
    mocks.listRecentSessions.mockResolvedValue([
      entry("old", { isActive: false, timestamp: yesterday.toISOString() }),
    ])
    const { session } = start()
    await ready(session)
    expect(session.getSnapshot().subject).toBeNull()
    expect(mocks.loadSessionAnalysis).not.toHaveBeenCalled()
    expect(mocks.listRecentSessions).toHaveBeenCalledWith(DEFAULT_SETTINGS.activityWindowDays)
  })

  it("opens the newest active session before today's inactive sessions", async () => {
    mocks.listRecentSessions.mockResolvedValue([
      entry("today", { isActive: false }),
      entry("older-active", { timestamp: "2020-01-01T00:00:00Z" }),
      entry("newer-active", { timestamp: "2020-01-02T00:00:00Z" }),
    ])
    const { session } = start()
    await ready(session)
    expect(session.getSnapshot().subject?.sessionId).toBe("newer-active")
    expect(mocks.loadSessionAnalysis).toHaveBeenCalledWith(
      expect.objectContaining({ sessionId: "newer-active" }),
    )
  })

  it("opens today's newest session and preserves later user selection on refresh", async () => {
    const today = new Date()
    today.setHours(0, 0, 0, 0)
    mocks.listRecentSessions.mockResolvedValue([
      entry("earlier", { isActive: false, timestamp: today.toISOString() }),
      entry("latest", { isActive: false }),
    ])
    const { session } = start()
    await ready(session)
    expect(session.getSnapshot().subject?.sessionId).toBe("latest")
    session.selectEntry(session.getSnapshot().entries![0]!)
    session.refreshList()
    await vi.waitFor(() => expect(mocks.listRecentSessions).toHaveBeenCalledTimes(2))
    expect(session.getSnapshot().subject?.sessionId).toBe("earlier")
    session.clearSelection()
    session.refreshList()
    await vi.waitFor(() => expect(mocks.listRecentSessions).toHaveBeenCalledTimes(3))
    expect(session.getSnapshot().subject).toBeNull()
  })

  it("selects a session discovered after an empty initial list", async () => {
    mocks.listRecentSessions.mockResolvedValueOnce([])
    const { session } = start()
    await ready(session)
    expect(session.getSnapshot().subject).toBeNull()
    session.refreshList()
    await vi.waitFor(() => expect(session.getSnapshot().subject).not.toBeNull())
  })

  it("keeps hidden and inactive sections idle, then reconciles on return", async () => {
    mocks.getMainWindowVisible.mockResolvedValue(false)
    const { session } = start()
    await vi.waitFor(() => expect(mocks.getMainWindowVisible).toHaveBeenCalled())
    expect(mocks.listRecentSessions).not.toHaveBeenCalled()
    mocks.events.get("visibility")!(true)
    await ready(session)
    mocks.events.get("visibility")!(false)
    const count = mocks.listRecentSessions.mock.calls.length
    mocks.events.get("index")!({ seq: 3, cause: "scan_pass" })
    mocks.events.get("update")!(update(entry("three")))
    expect(mocks.listRecentSessions).toHaveBeenCalledTimes(count)
    expect(session.getSnapshot().active).toBe(false)
    mocks.events.get("visibility")!(true)
    await vi.waitFor(() => expect(mocks.listRecentSessions).toHaveBeenCalledTimes(count + 1))
  })

  it("does not load an unselected section even when the window is visible", async () => {
    const { session } = start(false)
    await vi.waitFor(() => expect(mocks.getMainWindowVisible).toHaveBeenCalled())
    expect(session.getSnapshot().active).toBe(false)
    expect(mocks.listRecentSessions).not.toHaveBeenCalled()
    session.subscribe(() => {})
    await ready(session)
  })

  it("preserves a visibility event over a stale initial snapshot", async () => {
    const pending = deferred<boolean>()
    mocks.getMainWindowVisible.mockReturnValue(pending.promise)
    const { session } = start()
    await vi.waitFor(() => expect(mocks.getMainWindowVisible).toHaveBeenCalled())
    mocks.events.get("visibility")!(true)
    pending.resolve(false)
    await ready(session)
    expect(session.getSnapshot().active).toBe(true)
  })

  it("ignores stale analysis after rapid selection and distinguishes environments", async () => {
    const first = deferred<SessionAnalysisPayload>()
    mocks.loadSessionAnalysis
      .mockReturnValueOnce(first.promise)
      .mockResolvedValue(payload("Second"))
    const { session } = start()
    await ready(session)
    const initial = session.getSnapshot().entries![0]!
    session.selectEntry(initial)
    session.selectEntry({ ...initial, wslDistro: "Ubuntu" })
    first.resolve(payload("Stale"))
    await vi.waitFor(() =>
      expect(session.getSnapshot().analysis?.payload?.title).toBe("Second"),
    )
    expect(session.getSnapshot().analysis?.key).toBe(
      sessionKey({ agent: initial.agent, sessionId: initial.sessionId!, wslDistro: "Ubuntu" }),
    )
  })

  it("keeps related-session history independent of list selection", async () => {
    const { session } = start()
    await ready(session)
    session.selectEntry(session.getSnapshot().entries![0]!)
    session.openRelated({
      agent: "claude",
      sessionId: "child",
      subagent: { parentSessionId: "one", subagentId: "child" },
    })
    expect(session.getSnapshot().history).toHaveLength(1)
    session.goBack()
    expect(session.getSnapshot().subject?.sessionId).toBe("one")
    expect(session.getSnapshot().history).toHaveLength(0)
    session.selectEntry(session.getSnapshot().entries![1]!)
    expect(session.getSnapshot().history).toHaveLength(0)
  })

  it("reports deliberate session and filter navigation to the window history", async () => {
    const { session } = start()
    await ready(session)
    const onNavigation = vi.fn()
    session.onNavigation = onNavigation
    session.clearSelection()

    session.selectEntry(session.getSnapshot().entries![0]!)
    session.openRelated({ agent: "claude", sessionId: "related", wslDistro: null })
    session.goBack()
    session.setSpendFilter("notable")

    expect(onNavigation.mock.calls).toEqual([["user"], ["user"], ["user"], ["user"]])
  })

  it("reports explicit filter navigation but suppresses history restoration analytics", async () => {
    const { session } = start()
    await ready(session)
    const navigation = new MainWindowNavigationSession(session)
    navigation.navigate({
      section: "activity",
      filters: parseSessionFilters("all"),
      subject: session.getSnapshot().subject,
    })
    mocks.noteInteraction.mockClear()

    navigation.navigate({
      section: "activity",
      filters: parseSessionFilters("notable"),
      subject: session.getSnapshot().subject,
    })

    expect(mocks.noteInteraction).toHaveBeenCalledWith({
      kind: "sessionFiltersChanged",
      action: "spend_notable",
    })
    mocks.noteInteraction.mockClear()

    navigation.back()

    expect(mocks.noteInteraction).not.toHaveBeenCalledWith(
      expect.objectContaining({ kind: "sessionFiltersChanged" }),
    )
  })

  it.each([
    { next: { agents: ["codex"], result: "failing", spend: "all" }, action: "result_failing" },
    { next: { agents: ["codex"], result: "all", spend: "material" }, action: "spend_material" },
    {
      next: { agents: ["codex", "claude-code"], result: "all", spend: "all" },
      action: "agent_added",
      agent: "claude-code",
    },
    { next: { agents: [], result: "all", spend: "all" }, action: "cleared_all" },
  ] as const)(
    "classifies navigation by changed facet: $action",
    async ({ next, action, ...detail }) => {
      const { session } = start()
      await ready(session)
      session.restoreNavigation({ agents: ["codex"], result: "all", spend: "all" }, null)
      mocks.noteInteraction.mockClear()

      session.restoreNavigation({ ...next, agents: [...next.agents] }, null, "user", true)

      expect(mocks.noteInteraction).toHaveBeenCalledExactlyOnceWith({
        kind: "sessionFiltersChanged",
        action,
        ...detail,
      })
    },
  )

  it("reports automatic selection for replacement and suppresses restored navigation", async () => {
    const session = new MainActivitySession()
    sessions.push(session)
    const onNavigation = vi.fn()
    session.onNavigation = onNavigation
    session.subscribe(() => undefined)
    await ready(session)

    expect(onNavigation).toHaveBeenCalledExactlyOnceWith("automatic")
    onNavigation.mockClear()
    session.restoreNavigation(
      parseSessionFilters("notable"),
      { agent: "codex", sessionId: "restored", wslDistro: null },
      "user",
    )

    expect(onNavigation).not.toHaveBeenCalled()
    expect(session.getSnapshot()).toEqual(
      expect.objectContaining({
        filters: parseSessionFilters("notable"),
        subject: { agent: "codex", sessionId: "restored", wslDistro: null },
      }),
    )
  })

  it("reports a persisted filter as an automatic navigation replacement", async () => {
    mocks.getSettings.mockResolvedValue({ ...DEFAULT_SETTINGS, sessionFilter: "failing" })
    const session = new MainActivitySession()
    sessions.push(session)
    const onNavigation = vi.fn()
    session.onNavigation = onNavigation
    session.subscribe(() => undefined)
    await ready(session)

    expect(onNavigation).toHaveBeenCalledWith("automatic")
    expect(session.getSnapshot().filters).toEqual(parseSessionFilters("failing"))
  })

  it("keeps selection outside a changed range but clears confirmed removal", async () => {
    const { session } = start()
    await ready(session)
    session.selectEntry(session.getSnapshot().entries![0]!)
    mocks.listRecentSessions.mockResolvedValue([])
    mocks.events.get("settings")!({ ...DEFAULT_SETTINGS, activityWindowDays: 1 })
    await vi.waitFor(() => expect(session.getSnapshot().entries).toHaveLength(0))
    expect(session.getSnapshot().subject?.sessionId).toBe("one")
    new MainWindowNavigationSession(session)
    const onDeleted = vi.fn()
    session.onDeleted = onDeleted
    mocks.existingMainWindowSessionTargets.mockResolvedValue([])
    mocks.events.get("index")!({ seq: 4, cause: "removed", removal: "deleted" })
    await vi.waitFor(() => expect(session.getSnapshot().subject).toBeNull())
    expect(onDeleted).toHaveBeenCalledWith(expect.objectContaining({ sessionId: "one" }))
  })

  it("prunes all deleted history destinations after a complete invalidation", async () => {
    const { session } = start()
    await ready(session)
    session.clearSelection()
    const navigation = new MainWindowNavigationSession(session)
    session.selectEntry(session.getSnapshot().entries![0]!)
    session.selectEntry(session.getSnapshot().entries![1]!)
    mocks.existingMainWindowSessionTargets.mockResolvedValue([])
    mocks.listRecentSessions.mockResolvedValue([])

    mocks.events.get("index")!({ seq: 4, cause: "removed", removal: "deleted" })

    await vi.waitFor(() => expect(session.getSnapshot().subject).toBeNull())
    expect(navigation.getSnapshot()).toEqual(
      expect.objectContaining({ selected: "activity", canBack: false, canForward: false }),
    )
  })

  it("does not infer deletion from absence in a capped activity response", async () => {
    const { session } = start()
    await ready(session)
    session.selectEntry(session.getSnapshot().entries![0]!)
    new MainWindowNavigationSession(session)
    mocks.listRecentSessions.mockResolvedValue(
      Array.from({ length: 500 }, (_, index) => entry(`capped-${index}`)),
    )

    mocks.events.get("index")!({ seq: 4, cause: "removed", removal: "deleted" })

    await vi.waitFor(() => expect(session.getSnapshot().entries).toHaveLength(500))
    expect(session.getSnapshot().subject?.sessionId).toBe("one")
    expect(mocks.existingMainWindowSessionTargets).toHaveBeenCalledWith([
      { agent: "claude", sessionId: "one", wslDistro: null },
    ])
  })

  it("retains an older history subject when the authoritative index still has it", async () => {
    const { session } = start()
    await ready(session)
    session.selectEntry(session.getSnapshot().entries![0]!)
    new MainWindowNavigationSession(session)
    mocks.listRecentSessions.mockResolvedValue([])
    mocks.events.get("settings")!({ ...DEFAULT_SETTINGS, activityWindowDays: 1 })
    await vi.waitFor(() => expect(session.getSnapshot().entries).toHaveLength(0))

    mocks.events.get("index")!({ seq: 4, cause: "removed", removal: "deleted" })

    await vi.waitFor(() =>
      expect(mocks.existingMainWindowSessionTargets).toHaveBeenCalledWith([
        { agent: "claude", sessionId: "one", wslDistro: null },
      ]),
    )
    expect(session.getSnapshot().subject?.sessionId).toBe("one")
  })

  it("coalesces refresh requests and never publishes a hidden response", async () => {
    const { session } = start()
    await ready(session)
    const pending = deferred<ActivityEntryPayload[]>()
    mocks.listRecentSessions.mockReturnValueOnce(pending.promise)
    session.refreshList()
    session.refreshList()
    session.refreshList()
    expect(mocks.listRecentSessions).toHaveBeenCalledTimes(2)
    mocks.events.get("visibility")!(false)
    pending.resolve([entry("stale")])
    await Promise.resolve()
    await Promise.resolve()
    expect(session.getSnapshot().entries![0]!.sessionId).toBe("one")
    expect(mocks.listRecentSessions).toHaveBeenCalledTimes(2)
  })

  it("exposes a list failure with an explicit retry", async () => {
    mocks.listRecentSessions.mockRejectedValueOnce(new Error("Unavailable"))
    const { session } = start()
    await vi.waitFor(() => expect(session.getSnapshot().listError).toBe(true))
    expect(session.getSnapshot().entries).toBeNull()
    session.refreshList()
    await ready(session)
    expect(session.getSnapshot().listError).toBe(false)
  })

  it("keeps successful analysis visible while refreshing and after refresh failure", async () => {
    const { session } = start()
    await ready(session)
    session.selectEntry(session.getSnapshot().entries![0]!)
    await vi.waitFor(() =>
      expect(session.getSnapshot().analysis?.payload?.title).toBe("Loaded"),
    )
    mocks.loadSessionAnalysis.mockRejectedValueOnce(new Error("Unavailable"))
    session.refreshAnalysis()
    expect(session.getSnapshot().analysis?.payload?.title).toBe("Loaded")
    await vi.waitFor(() => expect(session.getSnapshot().analysis?.error).toBe(true))
    expect(session.getSnapshot().analysis?.payload?.title).toBe("Loaded")
  })

  it("preserves unrelated settings when changing the badge metric", async () => {
    const { session } = start()
    await ready(session)
    mocks.getSettings.mockResolvedValue({ ...DEFAULT_SETTINGS, activityWindowDays: 2 })
    await session.setBadgeMetric("weeklyPercent")
    expect(mocks.setSettings).toHaveBeenCalledWith(
      expect.objectContaining({ activityWindowDays: 2, sessionBadgeMetric: "weeklyPercent" }),
    )
  })

  it.each(["filter-first", "metric-first"])(
    "preserves both preferences when writes overlap (%s)",
    async (order) => {
      const { session } = start()
      await ready(session)
      let stored = { ...DEFAULT_SETTINGS }
      const gate = deferred<void>()
      let first = true
      mocks.getSettings.mockImplementation(async () => ({ ...stored }))
      mocks.setSettings.mockImplementation(async (settings) => {
        if (first) {
          first = false
          await gate.promise
        }
        stored = settings
        mocks.events.get("settings")!(stored)
        return stored
      })
      let metricWrite: Promise<void>
      if (order === "filter-first") {
        session.setResultFilter("failing")
        await vi.waitFor(() => expect(mocks.setSettings).toHaveBeenCalledTimes(1))
        metricWrite = session.setBadgeMetric("weeklyPercent")
      } else {
        metricWrite = session.setBadgeMetric("weeklyPercent")
        await vi.waitFor(() => expect(mocks.setSettings).toHaveBeenCalledTimes(1))
        session.setResultFilter("failing")
      }
      gate.resolve()
      await metricWrite
      await vi.waitFor(() => expect(mocks.setSettings).toHaveBeenCalledTimes(2))
      await vi.waitFor(() => {
        expect(parseSessionFilters(stored.sessionFilter).result).toBe("failing")
        expect(stored.sessionBadgeMetric).toBe("weeklyPercent")
        expect(session.getSnapshot().filters.result).toBe("failing")
        expect(session.getSnapshot().settings.sessionBadgeMetric).toBe("weeklyPercent")
      })
    },
  )

  it("selects a filter optimistically, persists it, and reports the change", async () => {
    const { session } = start()
    await ready(session)

    session.setSpendFilter("notable")

    const filters = { agents: [], result: "all" as const, spend: "notable" as const }
    expect(session.getSnapshot().filters).toEqual(filters)
    expect(session.getSnapshot().settings.sessionFilter).toBe(serializeSessionFilters(filters))
    await vi.waitFor(() => expect(mocks.setSettings).toHaveBeenCalledTimes(1))
    expect(mocks.setSettings).toHaveBeenCalledWith(
      expect.objectContaining({ sessionFilter: serializeSessionFilters(filters) }),
    )
    expect(mocks.noteInteraction).toHaveBeenCalledWith({
      kind: "sessionFiltersChanged",
      action: "spend_notable",
    })
  })

  it.each(["response-first", "event-first"])(
    "keeps optimistic filter history stable when settings arrive %s",
    async (order) => {
      const { session } = start()
      await ready(session)
      const navigation = new MainWindowNavigationSession(session)
      navigation.select("activity")
      const pending = deferred<typeof DEFAULT_SETTINGS>()
      mocks.setSettings.mockReturnValueOnce(pending.promise)
      session.setSpendFilter("notable")
      const snapshot = navigation.getSnapshot()
      const saved = { ...session.getSnapshot().settings }
      expect(session.getSnapshot().filters).toEqual(parseSessionFilters("notable"))
      if (order === "event-first") mocks.events.get("settings")!(saved)
      pending.resolve(saved)
      await pending.promise
      if (order === "response-first") mocks.events.get("settings")!(saved)
      expect(navigation.getSnapshot()).toBe(snapshot)
      expect(session.getSnapshot().filters).toEqual(parseSessionFilters("notable"))
      navigation.back()
      expect(navigation.getSnapshot().destination.filters).toEqual(parseSessionFilters("all"))
      navigation.forward()
      expect(navigation.getSnapshot().destination.filters).toEqual(
        parseSessionFilters("notable"),
      )
    },
  )

  it("ignores a rejected filter write after a newer filter succeeds", async () => {
    const { session } = start()
    await ready(session)
    let reject!: (error: Error) => void
    const pending = new Promise<typeof DEFAULT_SETTINGS>((_, fail) => {
      reject = fail
    })
    mocks.setSettings.mockReturnValueOnce(pending)
    session.setSpendFilter("notable")
    session.setResultFilter("failing")
    await Promise.resolve()
    reject(new Error("stale save failed"))
    await pending.catch(() => undefined)
    await Promise.resolve()
    expect(session.getSnapshot().filters).toEqual({
      agents: [],
      result: "failing",
      spend: "notable",
    })
    expect(session.getSnapshot().settingsError).toBe(false)
  })

  it("does nothing when the requested filter already matches", async () => {
    const { session } = start()
    await ready(session)
    mocks.noteInteraction.mockClear()

    session.clearFilters()
    session.resetAgents()
    session.setResultFilter("all")
    session.setSpendFilter("all")

    expect(mocks.setSettings).not.toHaveBeenCalled()
    expect(mocks.noteInteraction).not.toHaveBeenCalled()
  })

  it("never reports a selection while restoring the persisted filter on load", async () => {
    mocks.getSettings.mockResolvedValue({ ...DEFAULT_SETTINGS, sessionFilter: "failing" })
    const { session } = start()
    await ready(session)

    expect(session.getSnapshot().filters).toEqual({
      agents: [],
      result: "failing",
      spend: "all",
    })
    session.setResultFilter("failing")
    expect(mocks.setSettings).not.toHaveBeenCalled()
    expect(mocks.noteInteraction).not.toHaveBeenCalledWith(
      expect.objectContaining({ kind: "sessionFiltersChanged" }),
    )
  })

  it("reports an agent filter's slug only when the harness is recognized", async () => {
    const { session } = start()
    await ready(session)

    session.toggleAgent("codex")
    expect(mocks.noteInteraction).toHaveBeenCalledWith({
      kind: "sessionFiltersChanged",
      action: "agent_added",
      agent: "codex",
    })

    mocks.noteInteraction.mockClear()
    session.toggleAgent("some-future-harness")
    expect(mocks.noteInteraction).toHaveBeenCalledWith({
      kind: "sessionFiltersChanged",
      action: "agent_added",
    })
  })

  it("falls back to all when persisted settings carry an unrecognized filter id", async () => {
    mocks.getSettings.mockResolvedValue({ ...DEFAULT_SETTINGS, sessionFilter: "bogus" })
    const { session } = start()
    await ready(session)
    expect(session.getSnapshot().filters).toEqual(parseSessionFilters("all"))
  })

  it("restores versioned filters in canonical order without writing or reporting", async () => {
    mocks.getSettings.mockResolvedValue({
      ...DEFAULT_SETTINGS,
      sessionFilter:
        'v1:{"agents":["codex","claude-code","codex"],"result":"passing","spend":"material"}',
    })
    const { session } = start()
    await ready(session)
    expect(session.getSnapshot().filters).toEqual({
      agents: ["claude-code", "codex"],
      result: "passing",
      spend: "material",
    })
    session.setSpendFilter("material")
    expect(mocks.setSettings).not.toHaveBeenCalled()
    expect(mocks.noteInteraction).not.toHaveBeenCalledWith(
      expect.objectContaining({ kind: "sessionFiltersChanged" }),
    )
  })

  it("keeps rapid changes optimistic and saves them in gesture order", async () => {
    const { session } = start()
    await ready(session)
    const first = deferred<IpcModule.AppSettings>()
    mocks.setSettings.mockImplementationOnce(() => first.promise)
    session.toggleAgent("codex")
    session.toggleAgent("claude-code")
    session.setResultFilter("failing")
    const latest = {
      agents: ["claude-code", "codex"],
      result: "failing" as const,
      spend: "all" as const,
    }
    expect(session.getSnapshot().filters).toEqual(latest)
    await vi.waitFor(() => expect(mocks.setSettings).toHaveBeenCalledTimes(1))
    const firstSaved = {
      ...DEFAULT_SETTINGS,
      sessionFilter: serializeSessionFilters({
        agents: ["codex"],
        result: "all",
        spend: "all",
      }),
    }
    mocks.events.get("settings")!(firstSaved)
    expect(session.getSnapshot().filters).toEqual(latest)
    first.resolve(firstSaved)
    await vi.waitFor(() => expect(mocks.setSettings).toHaveBeenCalledTimes(3))
    expect(
      mocks.setSettings.mock.calls.map(([settings]) =>
        parseSessionFilters(settings.sessionFilter),
      ),
    ).toEqual([
      { agents: ["codex"], result: "all", spend: "all" },
      { agents: ["claude-code", "codex"], result: "all", spend: "all" },
      latest,
    ])
    expect(session.getSnapshot().filters).toEqual(latest)
  })

  it("reports one gesture per actual facet reset and retains the other facets", async () => {
    mocks.getSettings.mockResolvedValue({
      ...DEFAULT_SETTINGS,
      sessionFilter: serializeSessionFilters({
        agents: ["codex", "claude-code"],
        result: "failing",
        spend: "material",
      }),
    })
    const { session } = start()
    await ready(session)
    mocks.noteInteraction.mockClear()
    session.toggleAgent("codex")
    session.resetAgents()
    expect(session.getSnapshot().filters).toEqual({
      agents: [],
      result: "failing",
      spend: "material",
    })
    session.resetAgents()
    session.setResultFilter("all")
    session.setSpendFilter("all")
    session.clearFilters()
    expect(mocks.noteInteraction.mock.calls.map(([interaction]) => interaction)).toEqual([
      { kind: "sessionFiltersChanged", action: "agent_removed", agent: "codex" },
      { kind: "sessionFiltersChanged", action: "agents_all" },
      { kind: "sessionFiltersChanged", action: "result_all" },
      { kind: "sessionFiltersChanged", action: "spend_all" },
    ])
    session.toggleAgent("cursor")
    session.setResultFilter("passing")
    mocks.noteInteraction.mockClear()
    session.clearFilters()
    expect(mocks.noteInteraction).toHaveBeenCalledExactlyOnceWith({
      kind: "sessionFiltersChanged",
      action: "cleared_all",
    })
    await vi.waitFor(() => expect(mocks.setSettings).toHaveBeenCalledTimes(7))
  })

  it("reports a saved-settings notification failure and recovers on the next save", async () => {
    const { session } = start()
    await ready(session)
    let failOnce = true
    const unsubscribe = session.subscribeInactive(() => {
      if (session.getSnapshot().settings.sessionBadgeMetric === "weeklyPercent" && failOnce) {
        failOnce = false
        throw new Error("Listener failed")
      }
    })
    await session.setBadgeMetric("weeklyPercent")
    expect(session.getSnapshot().settingsError).toBe(true)
    await session.setBadgeMetric("cost")
    expect(session.getSnapshot().settingsError).toBe(false)
    unsubscribe()
  })

  it("retains an optimistic filter on save failure and recovers on the next change", async () => {
    const { session } = start()
    await ready(session)
    mocks.setSettings.mockRejectedValueOnce(new Error("Unavailable"))
    session.setResultFilter("passing")
    await vi.waitFor(() => expect(session.getSnapshot().settingsError).toBe(true))
    expect(session.getSnapshot().filters.result).toBe("passing")
    session.setSpendFilter("material")
    await vi.waitFor(() => expect(session.getSnapshot().settingsError).toBe(false))
    expect(session.getSnapshot().filters).toEqual({
      agents: [],
      result: "passing",
      spend: "material",
    })
  })

  it("orders navigation like the list and excludes non-opening rows", async () => {
    mocks.listRecentSessions.mockResolvedValue([
      entry("one", { timestamp: "2026-01-01T00:00:02.000Z" }),
      entry("two", { timestamp: "2026-01-01T00:00:01.000Z" }),
    ])
    const { session } = start()
    await ready(session)
    expect(orderedActivityEntries(session.getSnapshot()).map((item) => item.sessionId)).toEqual(
      ["one", "two"],
    )
  })

  it("loads quota contributions alongside the analysis for the open subject", async () => {
    mocks.getSessionQuota.mockResolvedValue({
      entries: [
        {
          provider: "anthropic",
          displayName: "Claude",
          accountKey: "acct-1",
          lane: "weekly",
          laneLabel: "Weekly",
          period: {
            periodId: 1,
            startsAtEpoch: 1,
            resetsAtEpoch: 2,
            startSource: "reported",
            resetSource: "reported",
          },
          usd: 1.5,
          percent: 5,
          confidence: "learned",
        },
      ],
      generatedAt: "q1",
    })
    const { session } = start()
    await ready(session)
    await vi.waitFor(() => expect(session.getSnapshot().sessionQuota?.generatedAt).toBe("q1"))
    expect(mocks.getSessionQuota).toHaveBeenCalledWith(
      expect.objectContaining({ agent: "claude", sessionId: "one", wslDistro: null }),
    )
  })

  it("loads the memories the open subject touched and resets them on a new selection", async () => {
    const touch = {
      slug: "-work",
      path: "/h/.claude/projects/-work/memory/a.md",
      fileName: "a.md",
      title: "Alpha",
      action: "referenced" as const,
      count: 2,
      lastMs: 5,
      exists: true,
    }
    mocks.getSessionMemories.mockResolvedValueOnce({ entries: [touch] })
    const { session } = start()
    await ready(session)
    await vi.waitFor(() =>
      expect(session.getSnapshot().sessionMemories?.entries[0]?.title).toBe("Alpha"),
    )
    expect(mocks.getSessionMemories).toHaveBeenCalledWith(
      expect.objectContaining({ agent: "claude", sessionId: "one", wslDistro: null }),
    )
    mocks.getSessionMemories.mockResolvedValueOnce({ entries: [] })
    session.selectEntry(session.getSnapshot().entries![1]!)
    await vi.waitFor(() =>
      expect(mocks.getSessionMemories).toHaveBeenLastCalledWith(
        expect.objectContaining({ sessionId: "two" }),
      ),
    )
    await vi.waitFor(() => expect(session.getSnapshot().sessionMemories?.entries).toEqual([]))
  })

  it("keeps the last memories payload when a later load fails", async () => {
    mocks.getSessionMemories.mockResolvedValueOnce({ entries: [] })
    const { session } = start()
    await ready(session)
    await vi.waitFor(() => expect(session.getSnapshot().sessionMemories).not.toBeNull())
    mocks.getSessionMemories.mockRejectedValueOnce(new Error("no"))
    mocks.events.get("update")!(update(entry("one"), { analysis: true }))
    await vi.waitFor(() => expect(mocks.getSessionMemories).toHaveBeenCalledTimes(2))
    expect(session.getSnapshot().sessionMemories).toEqual({ entries: [] })
  })

  it("keeps the last quota payload and leaves the analysis untouched when a later quota load fails", async () => {
    const { session } = start()
    await ready(session)
    await vi.waitFor(() => expect(session.getSnapshot().sessionQuota?.generatedAt).toBe("g"))

    mocks.getSessionQuota.mockRejectedValueOnce(new Error("no"))
    mocks.events.get("update")!(update(entry("one"), { limits: true }))
    await vi.waitFor(() => expect(mocks.getSessionQuota).toHaveBeenCalledTimes(2))

    expect(session.getSnapshot().sessionQuota?.generatedAt).toBe("g")
    expect(session.getSnapshot().analysis?.payload?.title).toBe("Loaded")
    expect(session.getSnapshot().analysis?.error).toBe(false)
  })

  it("clears quota when the selection changes and reloads for the new subject", async () => {
    mocks.getSessionQuota.mockResolvedValueOnce({
      entries: [],
      generatedAt: "q-one",
    })
    const { session } = start()
    await ready(session)
    await vi.waitFor(() =>
      expect(session.getSnapshot().sessionQuota?.generatedAt).toBe("q-one"),
    )
    mocks.getSessionQuota.mockResolvedValueOnce({ entries: [], generatedAt: "q-two" })
    session.selectEntry(session.getSnapshot().entries![1]!)
    await vi.waitFor(() =>
      expect(session.getSnapshot().sessionQuota?.generatedAt).toBe("q-two"),
    )
    expect(mocks.getSessionQuota).toHaveBeenLastCalledWith(
      expect.objectContaining({ sessionId: "two" }),
    )
  })

  it("refreshes quota when the open subject's entry changes and on a live-usage push", async () => {
    mocks.listRecentSessions.mockResolvedValue([entry("one")])
    const { session } = start()
    await ready(session)
    expect(session.getSnapshot().subject?.sessionId).toBe("one")
    await vi.waitFor(() => expect(mocks.getSessionQuota).toHaveBeenCalledTimes(1))
    mocks.events.get("update")!(update(entry("one"), { usage: true }))
    await vi.waitFor(() => expect(mocks.getSessionQuota).toHaveBeenCalledTimes(2))
    const reads = mocks.getLiveUsage.mock.calls.length
    vi.useFakeTimers()
    try {
      mocks.events.get("usage")!(null)
      await vi.advanceTimersByTimeAsync(1_000)
      expect(mocks.getSessionQuota).toHaveBeenCalledTimes(3)
    } finally {
      vi.useRealTimers()
    }
    expect(mocks.getLiveUsage).toHaveBeenCalledTimes(reads)
  })

  it("releases listeners and ignores late results after disposal", async () => {
    const pending = deferred<ActivityEntryPayload[]>()
    mocks.listRecentSessions.mockReturnValue(pending.promise)
    const { session, stop } = start()
    await vi.waitFor(() => expect(mocks.listRecentSessions).toHaveBeenCalled())
    stop()
    expect(mocks.stops.every((unlisten) => unlisten.mock.calls.length === 1)).toBe(true)
    pending.resolve([entry("late")])
    await Promise.resolve()
    expect(session.getSnapshot().entries).toBeNull()
  })
})

describe("MainActivitySession incremental cost classification", () => {
  function cost(totalUsd: number): NonNullable<ActivityEntryPayload["cost"]> {
    return {
      totalUsd,
      inputUsd: totalUsd / 4,
      outputUsd: totalUsd / 4,
      cacheReadUsd: totalUsd / 4,
      cacheWriteUsd: totalUsd / 4,
    }
  }

  it.each([
    {
      name: "clears changed and peer flags when the median rises",
      costs: [1, 1, 1, 1, 10, 10, 10, 20],
      nextCost: 20,
      beforeFlags: [false, false, false, false, false, false, false, true],
      afterFlags: [false, false, false, false, false, false, false, false],
    },
    {
      name: "flags a peer again when the median falls",
      costs: [20, 1, 1, 1, 10, 10, 10, 20],
      nextCost: 1,
      beforeFlags: [false, false, false, false, false, false, false, false],
      afterFlags: [false, false, false, false, false, false, false, true],
    },
    {
      name: "classifies the cohort when priced rows grow from seven to eight",
      costs: [null, 1, 1, 1, 1, 1, 1, 20],
      nextCost: 20,
      beforeFlags: [null, false, false, false, false, false, false, false],
      afterFlags: [true, false, false, false, false, false, false, true],
    },
    {
      name: "clears peer flags when eight priced rows become seven",
      costs: [20, 1, 1, 1, 1, 1, 1, 20],
      nextCost: null,
      beforeFlags: [true, false, false, false, false, false, false, true],
      afterFlags: [null, false, false, false, false, false, false, false],
    },
  ])(
    "$name without reloading the list",
    async ({ costs, nextCost, beforeFlags, afterFlags }) => {
      const rows = costs.map((usd, index) =>
        entry(`row-${index}`, {
          title: `Session ${index}`,
          timestamp: `2026-01-01T00:00:0${index}.000Z`,
          repo: "widgets",
          wslDistro: "Ubuntu",
          hasForkParent: true,
          forkChildCount: 2,
          models: ["claude-fable-5"],
          modelRuns: [{ model: "claude-fable-5", thinkingMode: "low" }],
          cost: usd === null ? null : cost(usd),
        }),
      )
      rows.push(entry("unpriced"))
      mocks.listRecentSessions.mockResolvedValue(rows)
      mocks.getSettings.mockResolvedValue({ ...DEFAULT_SETTINGS, sessionFilter: "notable" })
      const { session } = start()
      await ready(session)
      await vi.waitFor(() => expect(session.getSnapshot().analysis).not.toBeNull())
      const before = session.getSnapshot()
      expect(before.entries!.map((row) => row.cost?.isHighCost ?? null)).toEqual([
        ...beforeFlags,
        null,
      ])
      const analysisCalls = mocks.loadSessionAnalysis.mock.calls.length
      const usageCalls = mocks.getLiveUsage.mock.calls.length
      const changed = {
        ...rows[0]!,
        title: "Updated title",
        cost: nextCost === null ? null : cost(nextCost),
      }

      mocks.events.get("update")!(update(changed, { title: true }))

      const after = session.getSnapshot()
      expect(after.entries!.map((row) => row.cost?.isHighCost ?? null)).toEqual([
        ...afterFlags,
        null,
      ])
      expect(after.entries!.map((row) => row.sessionId)).toEqual(
        rows.map((row) => row.sessionId),
      )
      const expectedChanged = toActivityEntry(changed)
      expect(after.entries![0]).toEqual({
        ...expectedChanged,
        cost: expectedChanged.cost
          ? { ...expectedChanged.cost, isHighCost: afterFlags[0] }
          : null,
      })
      for (let index = 1; index < before.entries!.length; index += 1) {
        const previous = before.entries![index]!
        if (previous.cost && beforeFlags[index] !== afterFlags[index]) {
          expect(after.entries![index]).toEqual({
            ...previous,
            cost: { ...previous.cost, isHighCost: afterFlags[index] },
          })
          expect(after.entries![index]!.cost!.breakdownRows).toBe(previous.cost.breakdownRows)
          expect(after.entries![index]!.cost!.models).toBe(previous.cost.models)
          expect(after.entries![index]!.modelRuns).toBe(previous.modelRuns)
        } else expect(after.entries![index]).toBe(previous)
      }
      expect(after.subject).toBe(before.subject)
      expect(after.history).toBe(before.history)
      expect(after.analysis).toBe(before.analysis)
      expect(after.filters).toBe(before.filters)
      expect(after.settings).toBe(before.settings)
      expect(mocks.listRecentSessions).toHaveBeenCalledTimes(1)
      expect(mocks.loadSessionAnalysis).toHaveBeenCalledTimes(analysisCalls)
      expect(mocks.getLiveUsage).toHaveBeenCalledTimes(usageCalls)
    },
  )
})

describe("MainActivitySession event ordering", () => {
  it("applies a first-page patch without reopening the stream", async () => {
    const pending = deferred<ActivityEntryPayload[]>()
    mocks.listRecentSessions.mockReturnValueOnce(pending.promise)
    const { session } = startList()
    await vi.waitFor(() => expect(mocks.listRecentSessions).toHaveBeenCalledOnce())
    mocks.events.get("update")!(update(entry("one", { title: "Updated" }), { title: true }))
    pending.resolve([entry("one")])
    await ready(session)
    expect(session.getSnapshot().entries?.[0]?.title).toBe("Updated")
    expect(mocks.listRecentSessions).toHaveBeenCalledOnce()
  })

  it("serves a waiting append before another routine head refresh", async () => {
    const first = deferred<IpcModule.SessionActivityBatch>()
    const read = vi
      .fn()
      .mockReturnValueOnce(first.promise)
      .mockResolvedValueOnce({ entries: [entry("older")], exhausted: true })
    const refresh = vi.fn().mockResolvedValue({ entries: [entry("one")], exhausted: true })
    mocks.openSessionActivityStream.mockReturnValueOnce({ read, refresh, close: vi.fn() })
    const { session } = start()
    await vi.waitFor(() => expect(read).toHaveBeenCalledOnce())
    const append = session.loadMoreSessions()
    mocks.events.get("index")!({ seq: 1, cause: "scan_pass" })
    first.resolve({ entries: [entry("one")], exhausted: false })
    await append
    expect(read).toHaveBeenCalledTimes(2)
    expect(refresh).toHaveBeenCalledOnce()
    expect(session.getSnapshot().entries?.map((row) => row.sessionId)).toEqual(["one", "older"])
  })

  it("publishes patched pages while the next scan waits for both lists", async () => {
    const first = deferred<ActivityEntryPayload[]>()
    const next = deferred<ActivityEntryPayload[]>()
    mocks.listRecentSessions
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(next.promise)
    mocks.listOverviewSessions
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(next.promise)
    const { session } = startList()
    const stop = session.subscribeLocalEntries(() => {})
    await vi.waitFor(() => expect(mocks.listRecentSessions).toHaveBeenCalledOnce())
    mocks.events.get("update")!(update(entry("one", { title: "Updated" }), { title: true }))
    mocks.events.get("index")!({ seq: 2, cause: "scan_pass" })
    first.resolve([entry("one")])
    await vi.waitFor(() => expect(mocks.listRecentSessions).toHaveBeenCalledTimes(2))
    expect(session.getSnapshot().entries?.[0]?.title).toBe("Updated")
    expect(session.getSnapshot().localEntries?.[0]?.title).toBe("Updated")
    next.resolve([entry("two")])
    await vi.waitFor(() => expect(session.getSnapshot().entries?.[0]?.sessionId).toBe("two"))
    stop()
  })

  it("bounds repeated list misses and cancels a queued read while hidden", async () => {
    vi.useFakeTimers()
    try {
      startList()
      await vi.advanceTimersByTimeAsync(0)
      for (let i = 0; i < 10; i++) {
        mocks.events.get("update")!(update(entry("unknown")))
        await vi.advanceTimersByTimeAsync(99)
      }
      expect(mocks.listRecentSessions).toHaveBeenCalledTimes(2)
      await vi.advanceTimersByTimeAsync(10)
      expect(mocks.listRecentSessions).toHaveBeenCalledTimes(3)
      mocks.events.get("update")!(update(entry("unknown")))
      mocks.events.get("visibility")!(false)
      await vi.advanceTimersByTimeAsync(1_000)
      expect(mocks.listRecentSessions).toHaveBeenCalledTimes(3)
    } finally {
      vi.useRealTimers()
    }
  })

  it("reads metadata promptly, merges trailing detail changes and resets on selection", async () => {
    vi.useFakeTimers()
    try {
      const { session } = start()
      await vi.advanceTimersByTimeAsync(0)
      mocks.loadSessionAnalysis.mockResolvedValueOnce({
        ...payload("Renamed"),
        isActive: false,
      })
      mocks.events.get("update")!(update(entry("one", { title: "Renamed", isActive: false })))
      await vi.advanceTimersByTimeAsync(0)
      expect(session.getSnapshot().analysis?.payload).toMatchObject({
        title: "Renamed",
        isActive: false,
      })
      expect(mocks.getSessionQuota).toHaveBeenCalledOnce()
      expect(mocks.getSessionMemories).toHaveBeenCalledOnce()
      for (let i = 0; i < 10; i++) {
        mocks.events.get("update")!(update(entry("one"), { analysis: true }))
        await vi.advanceTimersByTimeAsync(99)
      }
      expect(mocks.loadSessionAnalysis).toHaveBeenCalledTimes(2)
      await vi.advanceTimersByTimeAsync(10)
      expect(mocks.loadSessionAnalysis).toHaveBeenCalledTimes(3)
      expect(mocks.getSessionQuota).toHaveBeenCalledTimes(2)
      expect(mocks.getSessionMemories).toHaveBeenCalledTimes(2)
      mocks.events.get("update")!(update(entry("one"), { analysis: true }))
      session.selectEntry(session.getSnapshot().entries![1]!)
      await vi.advanceTimersByTimeAsync(0)
      mocks.events.get("update")!(update(entry("two")))
      expect(mocks.loadSessionAnalysis).toHaveBeenCalledTimes(5)
      await vi.advanceTimersByTimeAsync(1_000)
      expect(mocks.loadSessionAnalysis).toHaveBeenCalledTimes(5)
      expect(mocks.getSessionMemories).toHaveBeenCalledTimes(3)
    } finally {
      vi.useRealTimers()
    }
  })

  it.each(["loadSessionAnalysis", "getSessionQuota", "getSessionMemories"] as const)(
    "spaces successors from the actual start of a queued %s read",
    async (name) => {
      vi.useFakeTimers()
      try {
        const slow = deferred<void>()
        const read = mocks[name]
        read.mockReturnValueOnce(
          slow.promise.then(() =>
            name === "loadSessionAnalysis"
              ? payload("Saved")
              : { entries: [], generatedAt: "g" },
          ),
        )
        start()
        await vi.advanceTimersByTimeAsync(0)
        const changed = () =>
          mocks.events.get("update")!(update(entry("one"), { analysis: true }))
        changed()
        await vi.advanceTimersByTimeAsync(1_800)
        expect(read).toHaveBeenCalledOnce()
        slow.resolve()
        await vi.advanceTimersByTimeAsync(0)
        expect(read).toHaveBeenCalledTimes(2)
        changed()
        await vi.advanceTimersByTimeAsync(999)
        expect(read).toHaveBeenCalledTimes(2)
        await vi.advanceTimersByTimeAsync(1)
        expect(read).toHaveBeenCalledTimes(3)
      } finally {
        vi.useRealTimers()
      }
    },
  )

  it("limits allocation reads and skips unrelated detail work", async () => {
    vi.useFakeTimers()
    try {
      const { session } = start()
      await vi.advanceTimersByTimeAsync(0)
      expect(session.getSnapshot().subject?.sessionId).toBe("one")
      mocks.events.get("update")!(update(entry("one"), { checks: true }))
      mocks.events.get("update")!(update(entry("two"), { analysis: true }))
      await vi.advanceTimersByTimeAsync(29_999)
      expect(mocks.getSessionLimitAllocations).toHaveBeenCalledOnce()
      expect(mocks.getSessionMemories).toHaveBeenCalledOnce()
      expect(mocks.getSessionQuota).toHaveBeenCalledOnce()
      expect(mocks.loadSessionAnalysis).toHaveBeenCalledOnce()
      mocks.events.get("update")!(update(entry("two"), { limits: true }))
      await vi.advanceTimersByTimeAsync(1)
      expect(mocks.getSessionLimitAllocations).toHaveBeenCalledTimes(2)
      expect(mocks.getLiveUsage).toHaveBeenCalledOnce()
      mocks.events.get("update")!(update(entry("two"), { usage: true }))
      mocks.events.get("visibility")!(false)
      await vi.advanceTimersByTimeAsync(30_000)
      expect(mocks.getSessionLimitAllocations).toHaveBeenCalledTimes(2)
    } finally {
      vi.useRealTimers()
    }
  })

  it("keeps a newer entry event when an older list response arrives", async () => {
    const pending = deferred<IpcModule.SessionActivityBatch>()
    const read = vi
      .fn()
      .mockResolvedValueOnce({ entries: [entry("one")], exhausted: false })
      .mockReturnValueOnce(pending.promise)
    mocks.openSessionActivityStream.mockReturnValue({ read, close: vi.fn() })
    const { session } = start()
    await ready(session)
    session.refreshList()
    await vi.waitFor(() => expect(read).toHaveBeenCalledTimes(2))
    mocks.events.get("update")!(update(entry("one", { title: "New title" }), { title: true }))
    pending.resolve({
      entries: [entry("one", { title: "Old title" }), entry("new")],
      exhausted: false,
    })
    await vi.waitFor(() => expect(session.getSnapshot().entries).toHaveLength(2))
    expect(session.getSnapshot().entries![0]!.title).toBe("New title")
    expect(session.getSnapshot().hasMoreSessions).toBe(true)
  })

  it("publishes analysis while repeated row updates queue one follow-up", async () => {
    const first = deferred<SessionAnalysisPayload>()
    const second = deferred<SessionAnalysisPayload>()
    mocks.listRecentSessions.mockResolvedValue([entry("one")])
    mocks.loadSessionAnalysis
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise)
    const { session } = start()
    await ready(session)
    for (let i = 0; i < 5; i++)
      mocks.events.get("update")!(update(entry("one"), { analysis: true }))
    first.resolve(payload("First"))
    await vi.waitFor(() => expect(mocks.loadSessionAnalysis).toHaveBeenCalledTimes(2))
    expect(session.getSnapshot().analysis?.payload?.title).toBe("First")
    second.resolve(payload("Second"))
    await vi.waitFor(() =>
      expect(session.getSnapshot().analysis?.payload?.title).toBe("Second"),
    )
    expect(mocks.loadSessionAnalysis).toHaveBeenCalledTimes(2)
  })

  it("discards analysis superseded by invalidation before publishing its replacement", async () => {
    const { session } = start()
    await ready(session)
    session.clearSelection()
    mocks.loadSessionAnalysis.mockClear()
    const first = deferred<SessionAnalysisPayload>()
    const second = deferred<SessionAnalysisPayload>()
    mocks.loadSessionAnalysis
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise)
    session.selectEntry(session.getSnapshot().entries![0]!)
    mocks.events.get("index")!({ seq: 9, cause: "invalidated" })
    first.resolve(payload("Old analysis"))
    await vi.waitFor(() => expect(mocks.loadSessionAnalysis).toHaveBeenCalledTimes(2))
    expect(session.getSnapshot().analysis).toBeNull()
    second.resolve(payload("New analysis"))
    await vi.waitFor(() =>
      expect(session.getSnapshot().analysis?.payload?.title).toBe("New analysis"),
    )
  })

  it("starts a newly selected session without waiting for the previous request", async () => {
    const { session } = start()
    await ready(session)
    session.clearSelection()
    const first = deferred<SessionAnalysisPayload>()
    mocks.loadSessionAnalysis
      .mockReturnValueOnce(first.promise)
      .mockResolvedValue(payload("Second"))
    session.selectEntry(session.getSnapshot().entries![0]!)
    session.selectEntry(session.getSnapshot().entries![1]!)
    await vi.waitFor(() =>
      expect(session.getSnapshot().analysis?.payload?.title).toBe("Second"),
    )
    first.resolve(payload("Old"))
  })
})

it.each(["hidden", "inactive"])(
  "suspends Sessions lifecycle overlays while %s and reconciles on resume",
  async (mode) => {
    let changed: (() => void) | null = null
    const subscribe = vi.spyOn(liveSessions, "subscribe").mockImplementation((listener) => {
      changed = listener
      return () => {
        changed = null
      }
    })
    const snapshot = vi.spyOn(liveSessions, "getSnapshot").mockReturnValue({
      seq: 1,
      ready: true,
      complete: true,
      sessions: new Map(),
      absent: new Set(),
      keylessAgents: new Set(),
      working: 0,
      total: 0,
      anonymous: 0,
      sweep: [],
    })
    const interests = new Set<object>()
    const setInterest = vi.spyOn(liveSessions, "setInterest").mockImplementation((owner) => {
      interests.add(owner)
    })
    const clearInterest = vi
      .spyOn(liveSessions, "clearInterest")
      .mockImplementation((owner) => {
        interests.delete(owner)
      })
    try {
      const { session, stop } = start()
      const listener = vi.fn()
      session.subscribeInactive(listener)
      await ready(session)
      expect(interests.has(session)).toBe(true)
      if (mode === "hidden") mocks.events.get("visibility")!(false)
      else stop()
      expect(session.getSnapshot().active).toBe(false)
      const before = session.getSnapshot()
      listener.mockClear()
      snapshot.mockReturnValue({
        ...liveSessions.getSnapshot(),
        seq: 2,
        working: 1,
        total: 1,
        sessions: new Map([
          ['["native","claude","one"]', { agent: "claude", lastActivityAt: 100, quiet: false }],
        ]),
      })
      const publish = changed as (() => void) | null
      publish?.()
      expect(session.getSnapshot()).toBe(before)
      expect(listener).not.toHaveBeenCalled()
      expect(interests.has(session)).toBe(false)
      if (mode === "hidden") mocks.events.get("visibility")!(true)
      else session.subscribe(() => undefined)
      expect(interests.has(session)).toBe(true)
      expect(
        session.getSnapshot().entries?.find((row) => row.sessionId === "one")?.isActive,
      ).toBe(true)
      session.dispose()
    } finally {
      subscribe.mockRestore()
      snapshot.mockRestore()
      setInterest.mockRestore()
      clearInterest.mockRestore()
    }
  },
)

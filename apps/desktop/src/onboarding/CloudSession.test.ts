import { afterEach, beforeEach, expect, it, vi } from "vitest"
import { CloudSession } from "./CloudSession"
import { emptyCloudSnapshot, type CloudSnapshot } from "../lib/cloud"
import { cloudAccountFixture } from "./__tests__/cloudAccountFixture"

const analytics = vi.hoisted(() => ({ view: vi.fn(), action: vi.fn() }))
vi.mock("../lib/onboardingAnalytics", () => ({
  noteCloudScreenViewed: analytics.view,
  noteCloudAction: analytics.action,
}))

const signedIn: CloudSnapshot = {
  ...emptyCloudSnapshot,
  authEnabled: true,
  grantId: "synthetic-grant",
  grantExpiresAt: 10_000,
  status: "signed_in",
  identity: { id: "synthetic-account", login: "example" },
  destination: { id: "synthetic-personal", name: "Personal", kind: "personal" },
  draft: { screen: "folders" },
}

function fixture(initial = emptyCloudSnapshot) {
  const { port, emit } = cloudAccountFixture()
  emit(initial)
  const stop = vi.fn()
  const watch = port.watch
  port.watch = async (listener) => {
    const unsubscribe = await watch(listener)
    return () => {
      unsubscribe()
      stop()
    }
  }
  const read = port.read
  port.read = vi.fn(read)
  port.begin = vi.fn(async (): Promise<CloudSnapshot> => ({
    ...initial,
    status: initial.authEnabled ? "waiting" : "idle",
  }))
  port.cancel = vi.fn(async (): Promise<CloudSnapshot> => ({ ...initial, status: "cancelled" }))
  return { port, stop, emit }
}

const settle = async () => {
  for (let i = 0; i < 24; i++) await Promise.resolve()
}

beforeEach(() => {
  vi.clearAllMocks()
  Object.defineProperty(document, "hidden", { configurable: true, value: false })
})
afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

it("restores the current account when sign-out fails", async () => {
  const { port } = fixture(signedIn)
  port.signOut = vi.fn().mockRejectedValue(new Error("command failed"))
  const session = new CloudSession(port)
  const stop = session.subscribe(vi.fn())
  await vi.waitFor(() => expect(session.getSnapshot().loaded).toBe(true))
  await session.signOut()
  expect(session.getSnapshot().cloud).toMatchObject({
    identity: signedIn.identity,
    status: "signed_in",
  })
  await vi.waitFor(() => expect(session.getSnapshot().loaded).toBe(true))
  stop()
})

it("does not restore a reconnecting editor during sign-out", async () => {
  const { port, emit } = fixture(signedIn)
  const session = new CloudSession(port)
  const stop = session.subscribe(vi.fn())
  await settle()
  expect(session.getSnapshot().folderEditorBinding?.grantId).toBe(signedIn.grantId)
  emit({ ...emptyCloudSnapshot, authEnabled: true, status: "offline", reconnecting: true })
  expect(session.getSnapshot().folderEditorBinding?.grantId).toBe(signedIn.grantId)

  let finish!: (account: CloudSnapshot) => void
  vi.mocked(port.signOut).mockReturnValueOnce(new Promise((resolve) => (finish = resolve)))
  const signedOut = session.signOut()
  emit(signedIn)
  expect(session.getSnapshot().folderEditorBinding).toBeNull()
  expect(session.getSnapshot().cloud.identity).toBeNull()
  finish({ ...emptyCloudSnapshot, authEnabled: true, status: "signed_out" })
  expect(await signedOut).toBe(true)
  stop()
})

it("releases account actions when the failed sign-out recovery read stalls", async () => {
  const { port } = fixture(signedIn)
  port.signOut = vi.fn().mockRejectedValue(new Error("Synthetic sign-out failure"))
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(0)
    let finish!: (account: CloudSnapshot) => void
    vi.mocked(port.read).mockReturnValueOnce(new Promise((resolve) => (finish = resolve)))
    const signedOut = session.signOut()
    await vi.advanceTimersByTimeAsync(29_999)
    expect(session.getSnapshot().accountBusy).toBe(true)
    await vi.advanceTimersByTimeAsync(1)
    expect(await signedOut).toBe(false)
    expect(session.getSnapshot()).toMatchObject({
      accountBusy: false,
      cloud: { identity: null, status: "credential_failed" },
    })
    finish(signedIn)
    await vi.advanceTimersByTimeAsync(0)
    expect(session.getSnapshot().cloud.identity).toBeNull()
  } finally {
    stop()
  }
})

it("shows marketing by default and never polls the browser or infers authentication", async () => {
  vi.useFakeTimers()
  const { port } = fixture()
  const session = new CloudSession(port)
  const stop = session.subscribe(vi.fn())
  await settle()
  await session.begin()
  await vi.advanceTimersByTimeAsync(60_000)
  expect(port.read).toHaveBeenCalledOnce()
  expect(session.getSnapshot()).toMatchObject({
    screen: "handoff",
    cloud: { identity: null, status: "idle" },
  })
  stop()
})

it("deduplicates visible entries and resumes the actual draft without phantom identity views", async () => {
  const { port, stop: stopWatch } = fixture(signedIn)
  const session = new CloudSession(port)
  session.setVisible(false)
  const stop = session.subscribe(vi.fn())
  await settle()
  expect(analytics.view).not.toHaveBeenCalled()
  session.setVisible(true)
  session.setVisible(true)
  expect(analytics.view.mock.calls).toEqual([["folders"]])
  session.setVisible(false)
  session.setVisible(true)
  expect(analytics.view.mock.calls).toEqual([["folders"], ["folders"]])
  stop()
  expect(stopWatch).toHaveBeenCalledOnce()
})

it("stops an account watch returned to a superseded load", async () => {
  const { port } = fixture()
  let attachFirst!: (stop: () => void) => void
  const stopFirst = vi.fn()
  const stopCurrent = vi.fn()
  const watch = vi
    .fn<typeof port.watch>()
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          attachFirst = resolve
        }),
    )
    .mockResolvedValueOnce(stopCurrent)
  port.watch = watch
  const session = new CloudSession(port)
  const stop = session.subscribe(vi.fn())
  await session.load()
  attachFirst(stopFirst)
  await settle()
  expect(watch).toHaveBeenCalledTimes(2)
  expect(stopFirst).toHaveBeenCalledOnce()
  expect(stopCurrent).not.toHaveBeenCalled()
  stop()
  expect(stopCurrent).toHaveBeenCalledOnce()
})

it("continues to receive verified account events after the first read times out", async () => {
  vi.useFakeTimers()
  const { port, emit } = fixture()
  vi.mocked(port.read).mockImplementationOnce(() => new Promise(() => {}))
  const session = new CloudSession(port)
  const stop = session.subscribe(vi.fn())
  await vi.advanceTimersByTimeAsync(30_000)
  expect(session.getSnapshot().accountReadFailed).toBe(true)
  emit(signedIn)
  expect(session.getSnapshot()).toMatchObject({ accountReadFailed: false, screen: "folders" })
  stop()
})

it("skips the reconnect delay once when an explicit account check needs follow-up reads", async () => {
  vi.useFakeTimers()
  const { port } = fixture(signedIn)
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.advanceTimersByTimeAsync(0)
    const read = vi.mocked(port.read)
    read.mockResolvedValueOnce({ ...signedIn, destination: null })
    const check = session.load({ retryNow: true })
    await vi.advanceTimersByTimeAsync(150)
    await check
    expect(read.mock.calls).toEqual([[], [{ retryNow: true }], []])
  } finally {
    stop()
  }
})

it("does not replace a newer verified event with a late browser launch response", async () => {
  const { port, emit } = fixture()
  let resolve!: (value: CloudSnapshot) => void
  port.begin = () =>
    new Promise<CloudSnapshot>((done) => {
      resolve = done
    })
  const session = new CloudSession(port)
  const stop = session.subscribe(vi.fn())
  await settle()
  const pending = session.begin()
  emit(signedIn)
  resolve({ ...emptyCloudSnapshot, status: "waiting" })
  await pending
  expect(session.getSnapshot()).toMatchObject({
    screen: "folders",
    cloud: { status: "signed_in" },
  })
  stop()
})

it("starts sign-in while an account reload is pending and keeps the newer browser state", async () => {
  const signedOut = { ...emptyCloudSnapshot, authEnabled: true, status: "signed_out" } as const
  const { port } = fixture(signedOut)
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  await settle()

  let finishRead!: (value: CloudSnapshot) => void
  let finishSignIn!: (value: CloudSnapshot) => void
  vi.mocked(port.read).mockReturnValueOnce(new Promise((resolve) => (finishRead = resolve)))
  vi.mocked(port.begin).mockReturnValueOnce(new Promise((resolve) => (finishSignIn = resolve)))
  const reload = session.load()
  expect(session.getSnapshot()).toMatchObject({ accountLoading: true, accountBusy: false })
  const signIn = session.begin()
  expect(port.begin).toHaveBeenCalledOnce()

  finishRead(signedOut)
  await reload
  expect(session.getSnapshot()).toMatchObject({ accountLoading: false, accountBusy: true })
  finishSignIn({ ...signedOut, status: "waiting" })
  expect(await signIn).toBe(true)
  expect(session.getSnapshot()).toMatchObject({
    accountBusy: false,
    cloud: { status: "waiting" },
  })
  stop()
})

it("keeps a newer sign-out when an older folder navigation finishes", async () => {
  const { port, emit } = fixture(signedIn)
  let resolve!: (value: CloudSnapshot) => void
  port.save = () =>
    new Promise<CloudSnapshot>((done) => {
      resolve = done
    })
  const session = new CloudSession(port)
  const stop = session.subscribe(vi.fn())
  await settle()
  const pending = session.goBackToIdentity()
  emit({ ...emptyCloudSnapshot, status: "signed_out" })
  resolve({ ...signedIn, draft: { ...signedIn.draft, screen: "identity" } })
  expect(await pending).toBe(true)
  expect(session.getSnapshot()).toMatchObject({
    screen: "handoff",
    cloud: { identity: null },
  })
  stop()
})

it.each([
  { status: "signed_out", identity: null },
  { status: "reauth_required", identity: null },
  { status: "signed_in", grantId: "replacement" },
] satisfies Partial<CloudSnapshot>[])(
  "does not keep the folder route for an account change: %j",
  async (change) => {
    const { port, emit } = fixture(signedIn)
    const session = new CloudSession(port)
    const stop = session.subscribe(vi.fn())
    await settle()
    emit({
      ...signedIn,
      ...change,
      setupError: "Could not read Cloud setup.",
      draft: { screen: "handoff" },
    })
    expect(session.getSnapshot().screen).toBe(
      change.status === "signed_in" ? "identity" : "handoff",
    )
    stop()
  },
)

it.each(["browser_failed", "reauth_required"] as const)(
  "retries %s without cancelling browser approval",
  async (status) => {
    const { port } = fixture({
      ...emptyCloudSnapshot,
      status,
      authEnabled: status === "reauth_required",
    })
    const session = new CloudSession(port)
    const stop = session.subscribe(vi.fn())
    await settle()
    await session.retry()
    expect(port.begin).toHaveBeenCalledOnce()
    expect(port.cancel).not.toHaveBeenCalled()
    stop()
  },
)

it("ignores marketing expiry when authentication is disabled", async () => {
  vi.useFakeTimers()
  vi.setSystemTime(0)
  const { port } = fixture({ ...emptyCloudSnapshot, status: "waiting", expiresAt: 1 })
  const session = new CloudSession(port)
  const stop = session.subscribe(vi.fn())
  await settle()
  await vi.advanceTimersByTimeAsync(60_000)
  expect(port.read).toHaveBeenCalledOnce()
  expect(port.cancel).not.toHaveBeenCalled()
  stop()
})

it.each([0, 2_000])(
  "does not poll an elapsed browser deadline after a failed status read from clock %i",
  async (clock) => {
    vi.useFakeTimers()
    vi.setSystemTime(clock)
    const waiting: CloudSnapshot = {
      ...emptyCloudSnapshot,
      authEnabled: true,
      status: "waiting",
      expiresAt: 1,
    }
    const { port, emit } = fixture(waiting)
    vi.mocked(port.read)
      .mockResolvedValueOnce(waiting)
      .mockRejectedValue(new Error("Synthetic read failure"))
    const session = new CloudSession(port, { analytics: false })
    const stop = session.subscribe(vi.fn())
    await settle()
    await vi.advanceTimersByTimeAsync(5_000)
    const expectedReads = clock === 0 ? 2 : 1
    expect(port.read).toHaveBeenCalledTimes(expectedReads)
    session.setVisible(false)
    session.setVisible(true)
    emit(waiting)
    await vi.advanceTimersByTimeAsync(5_000)
    expect(port.read).toHaveBeenCalledTimes(expectedReads)
    stop()
  },
)

it("keeps verified identity visible until the user continues", async () => {
  vi.useFakeTimers()
  const identity = { ...signedIn, draft: { ...signedIn.draft, screen: "identity" as const } }
  const { port, emit } = fixture(identity)
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  await settle()
  await vi.advanceTimersByTimeAsync(2_000)
  emit(identity)
  await vi.advanceTimersByTimeAsync(5_000)
  expect(session.getSnapshot().screen).toBe("identity")
  expect(port.save).not.toHaveBeenCalled()
  stop()
})

it("keeps authority and folder choices when a draft save fails", async () => {
  const { port, emit } = fixture(signedIn)
  port.save = vi.fn(async () => {
    throw new Error("Synthetic private provider detail")
  })
  const message = "Antiburn could not complete that action. Try again."
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  await settle()
  await session.goBackToIdentity()
  expect(session.getSnapshot()).toMatchObject({ error: message, cloud: signedIn })
  emit(signedIn)
  expect(session.getSnapshot().error).toBe(message)
  stop()
})

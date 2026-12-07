import { expect, it, vi } from "vitest"
import type { LocalToolsStatus } from "../lib/ipcPayloads"
import { CloudSession, cloudFolderSessionOptions } from "./CloudSession"
import { cloudProjectFixture, localToolsStatus } from "./__tests__/cloudProjectFixtures"

it("keeps automatic folder sessions out of tool observation, including after an account retry", async () => {
  const { port, emit } = cloudProjectFixture()
  emit({ draft: { screen: "complete", folders: [] } })
  vi.mocked(port.read).mockRejectedValueOnce(new Error("Synthetic account read failure"))
  const session = new CloudSession(port, cloudFolderSessionOptions)
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(session.getSnapshot().accountReadFailed).toBe(true))
    await session.load()
    expect(session.getSnapshot().screen).toBe("complete")
    expect(session.getSnapshot().projects?.loaded).toBe(true)
    window.dispatchEvent(new Event("focus"))
    expect(port.localTools.watch).not.toHaveBeenCalled()
    expect(port.localTools.read).not.toHaveBeenCalled()
  } finally {
    stop()
  }
})

it("observes tools before reading without blocking folders on a pending status read", async () => {
  const { port, ongoing, emitLocalTools } = cloudProjectFixture()
  let finish!: (status: LocalToolsStatus) => void
  const query = new Promise<LocalToolsStatus>((resolve) => {
    finish = resolve
  })
  vi.mocked(port.localTools.read).mockReturnValueOnce(query)
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(session.getSnapshot().projects?.loaded).toBe(true))
    expect(vi.mocked(port.localTools.watch).mock.invocationCallOrder[0]).toBeLessThan(
      vi.mocked(port.localTools.read).mock.invocationCallOrder[0]!,
    )
    expect(session.getSnapshot()).toMatchObject({ busy: false, error: null, localTools: null })
    const rendered = session.getSnapshot()
    emitLocalTools(localToolsStatus("pending", 1))
    emitLocalTools(localToolsStatus("unavailable", 2))
    await session.startSync(rendered)
    expect(ongoing.enable).toHaveBeenCalledOnce()
    finish(localToolsStatus("ready"))
    await query
    expect(session.getSnapshot().localTools?.phase).toBe("unavailable")
    expect(ongoing.groups).toHaveBeenCalledOnce()
  } finally {
    stop()
  }
})

it("does not block folder recovery while tool observation is pending", async () => {
  const { port, ongoing, emit } = cloudProjectFixture()
  let finishWatch!: (stop: () => void) => void
  vi.mocked(port.localTools.watch).mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finishWatch = resolve
      }),
  )
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(session.getSnapshot().projects?.loaded).toBe(true))
    emit({ setupError: "Synthetic setup failure" })
    emit({ setupError: null })
    await vi.waitFor(() => expect(ongoing.groups).toHaveBeenCalledTimes(2))
    await vi.waitFor(() => expect(session.getSnapshot().projects?.loading).toBe(false))
    expect(port.localTools.watch).toHaveBeenCalledOnce()
    expect(port.localTools.read).not.toHaveBeenCalled()
    finishWatch(vi.fn())
    await vi.waitFor(() => expect(session.getSnapshot().localTools?.phase).toBe("unavailable"))
    expect(session.getSnapshot().error).toBeNull()
  } finally {
    stop()
  }
})

it.each([
  { events: ["ready"], reply: "pending", expected: "ready" },
  { events: ["ready", "pending"], reply: "ready", expected: "pending" },
  { events: ["failed"], reply: "ready", expected: "failed" },
  { events: ["ready", "failed"], reply: "ready", expected: "failed" },
] as const)(
  "keeps newer tool events ahead of a lower-revision query: %j",
  async ({ events, reply, expected }) => {
    const { port, emitLocalTools } = cloudProjectFixture()
    let finish!: (status: LocalToolsStatus) => void
    const query = new Promise<LocalToolsStatus>((resolve) => {
      finish = resolve
    })
    vi.mocked(port.localTools.read).mockReturnValueOnce(query)
    const session = new CloudSession(port, { analytics: false })
    const stop = session.subscribe(vi.fn())
    try {
      await vi.waitFor(() => expect(port.localTools.read).toHaveBeenCalledOnce())
      for (const [index, phase] of events.entries())
        emitLocalTools(localToolsStatus(phase, index + 1))
      finish(localToolsStatus(reply))
      await query
      expect(session.getSnapshot().localTools).toEqual(
        localToolsStatus(expected, events.length),
      )
      expect(session.getSnapshot().error).toBeNull()
    } finally {
      stop()
    }
  },
)

it.each([
  { phase: "pending", revision: 4, expected: "ready", expectedRevision: 5 },
  { phase: "ready", revision: 5, expected: "ready", expectedRevision: 5 },
  { phase: "failed", revision: 6, expected: "failed", expectedRevision: 6 },
] as const)(
  "orders a successful query by revision after a ready event: %j",
  async ({ phase, revision, expected, expectedRevision }) => {
    const { port, emitLocalTools } = cloudProjectFixture()
    let finish!: (status: LocalToolsStatus) => void
    const query = new Promise<LocalToolsStatus>((resolve) => {
      finish = resolve
    })
    vi.mocked(port.localTools.read).mockReturnValueOnce(query)
    const session = new CloudSession(port, { analytics: false })
    const stop = session.subscribe(vi.fn())
    try {
      await vi.waitFor(() => expect(port.localTools.read).toHaveBeenCalledOnce())
      emitLocalTools(localToolsStatus("ready", 5))
      const reply = localToolsStatus(phase, revision)
      finish(reply)
      await query
      expect(session.getSnapshot().localTools).toEqual(
        localToolsStatus(expected, expectedRevision),
      )
      if (revision >= 5) expect(session.getSnapshot().localTools).toBe(reply)
    } finally {
      stop()
    }
  },
)

it("does not replace a newer tool event with an older query failure", async () => {
  const { port, emitLocalTools } = cloudProjectFixture()
  let fail!: (error: Error) => void
  vi.mocked(port.localTools.read).mockImplementationOnce(
    () =>
      new Promise((_, reject) => {
        fail = reject
      }),
  )
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(port.localTools.read).toHaveBeenCalledOnce())
    emitLocalTools(localToolsStatus("ready", 1))
    fail(new Error("Synthetic status read failure"))
    await Promise.resolve()
    expect(session.getSnapshot().localTools?.phase).toBe("ready")
  } finally {
    stop()
  }
})

it("keeps a tool event delivered during registration without retrying the failed read on completion", async () => {
  const { port, emit } = cloudProjectFixture()
  emit({ draft: { screen: "complete", folders: [] } })
  const installed = localToolsStatus("installed", 5)
  vi.mocked(port.localTools.watch).mockImplementationOnce(async (listener) => {
    listener(installed)
    return vi.fn<() => void>()
  })
  vi.mocked(port.localTools.read).mockRejectedValueOnce(new Error("Synthetic read failure"))
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(session.getSnapshot().projects?.loaded).toBe(true))
    expect(session.getSnapshot().screen).toBe("complete")
    expect(port.localTools.read).toHaveBeenCalledOnce()
    expect(session.getSnapshot().localTools).toBe(installed)
  } finally {
    stop()
  }
})

it("ignores older native events after a newer status query or event", async () => {
  const { port, emitLocalTools } = cloudProjectFixture()
  vi.mocked(port.localTools.read).mockResolvedValue(localToolsStatus("ready", 5))
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(session.getSnapshot().localTools?.revision).toBe(5))
    emitLocalTools(localToolsStatus("failed", 4))
    expect(session.getSnapshot().localTools).toEqual(localToolsStatus("ready", 5))
    emitLocalTools(localToolsStatus("pending", 6))
    emitLocalTools(localToolsStatus("ready", 5))
    expect(session.getSnapshot().localTools).toEqual(localToolsStatus("pending", 6))
    emitLocalTools(localToolsStatus("failed", 7))
    emitLocalTools(localToolsStatus("ready", 6))
    expect(session.getSnapshot().localTools).toEqual(localToolsStatus("failed", 7))
  } finally {
    stop()
  }
})

it("ignores a lower-revision query even when no event arrives during that query", async () => {
  const { port } = cloudProjectFixture()
  vi.mocked(port.localTools.read).mockResolvedValueOnce(localToolsStatus("ready", 5))
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(session.getSnapshot().localTools?.revision).toBe(5))
    vi.mocked(port.localTools.read).mockResolvedValueOnce(localToolsStatus("pending", 4))
    await session.load()
    expect(port.localTools.read).toHaveBeenCalledTimes(2)
    expect(session.getSnapshot().localTools).toEqual(localToolsStatus("ready", 5))
  } finally {
    stop()
  }
})

it("does not let an ignored old event cancel a newer status read", async () => {
  const { port, emitLocalTools } = cloudProjectFixture()
  vi.mocked(port.localTools.read).mockResolvedValueOnce(localToolsStatus("ready", 5))
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(session.getSnapshot().localTools?.revision).toBe(5))
    let finish!: (status: LocalToolsStatus) => void
    const query = new Promise<LocalToolsStatus>((resolve) => {
      finish = resolve
    })
    vi.mocked(port.localTools.read).mockReturnValueOnce(query)
    const loading = session.load()
    await vi.waitFor(() => expect(port.localTools.read).toHaveBeenCalledTimes(2))
    emitLocalTools(localToolsStatus("pending", 4))
    finish(localToolsStatus("failed", 6))
    await query
    await loading
    expect(session.getSnapshot().localTools).toEqual(localToolsStatus("failed", 6))
  } finally {
    stop()
  }
})

it("keeps tool read failures separate from folders and accepts later recovery events", async () => {
  const { port, emitLocalTools } = cloudProjectFixture()
  vi.mocked(port.localTools.read).mockRejectedValueOnce(
    new Error("Synthetic status read failure"),
  )
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(port.localTools.read).toHaveBeenCalledOnce())
    await vi.waitFor(() => expect(session.getSnapshot().projects?.loaded).toBe(true))
    expect(session.getSnapshot()).toMatchObject({ localTools: null, error: null })
    emitLocalTools(localToolsStatus("ready", 1))
    expect(session.getSnapshot().localTools).toEqual(localToolsStatus("ready", 1))
  } finally {
    stop()
  }
})

it("keeps the last confirmed tool status when a new subscription cannot read it", async () => {
  const { port, emitLocalTools } = cloudProjectFixture()
  const installed = localToolsStatus("installed", 5)
  vi.mocked(port.localTools.read)
    .mockResolvedValueOnce(installed)
    .mockRejectedValueOnce(new Error("Synthetic read failure"))
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  await vi.waitFor(() => expect(session.getSnapshot().localTools).toBe(installed))
  stop()
  const stopAgain = session.subscribe(vi.fn())
  try {
    expect(session.getSnapshot().localTools).toBe(installed)
    await vi.waitFor(() => expect(port.localTools.read).toHaveBeenCalledTimes(2))
    expect(session.getSnapshot().localTools).toBe(installed)
    const missing = { ...localToolsStatus("failed", 6), reason: "cli_unavailable" }
    emitLocalTools(missing)
    expect(session.getSnapshot().localTools).toBe(missing)
  } finally {
    stopAgain()
  }
})

it.each(["folders", "complete"] as const)(
  "rechecks a CLI repaired between subscriptions after reopening the %s screen",
  async (screen) => {
    const { port, emit, emitLocalTools } = cloudProjectFixture()
    const missing = { ...localToolsStatus("failed", 5), reason: "cli_unavailable" }
    const installed = localToolsStatus("installed", 6)
    emitLocalTools(missing)
    emit({ draft: { screen, folders: [] } })
    const session = new CloudSession(port, { analytics: false })
    const stop = session.subscribe(vi.fn())
    await vi.waitFor(() => {
      expect(session.getSnapshot().screen).toBe(screen)
      expect(session.getSnapshot().localTools).toBe(missing)
    })
    stop()
    emitLocalTools(installed)
    vi.mocked(port.localTools.read).mockRejectedValueOnce(new Error("Synthetic read failure"))
    const stopAgain = session.subscribe(vi.fn())
    try {
      expect(session.getSnapshot().localTools).toBe(missing)
      if (screen === "folders") {
        await vi.waitFor(() => expect(port.localTools.read).toHaveBeenCalledTimes(2))
        expect(session.getSnapshot().localTools).toBe(missing)
        emit({ draft: { screen: "complete", folders: [] } })
      }
      await vi.waitFor(() => expect(session.getSnapshot().localTools).toBe(installed))
      expect(port.localTools.watch).toHaveBeenCalledTimes(2)
      expect(port.localTools.read).toHaveBeenCalledTimes(3)
      expect(port.read).toHaveBeenCalledTimes(2)
    } finally {
      stopAgain()
    }
  },
)

it.each(["pending", "unreadable"])(
  "reads without a listener and rechecks a %s tool status when completion opens",
  async (initial) => {
    const { port, ongoing, emit } = cloudProjectFixture()
    vi.mocked(port.localTools.watch).mockRejectedValue(new Error("Synthetic event failure"))
    const pending = localToolsStatus("pending", 1)
    const installed = localToolsStatus("installed", 2)
    const read = vi.mocked(port.localTools.read).mockResolvedValue(installed)
    if (initial === "pending") read.mockResolvedValueOnce(pending)
    else read.mockRejectedValueOnce(new Error("Synthetic read failure"))
    const session = new CloudSession(port, { analytics: false })
    const stop = session.subscribe(vi.fn())
    try {
      await vi.waitFor(() => expect(session.getSnapshot().projects?.loaded).toBe(true))
      expect(read).toHaveBeenCalledOnce()
      expect(session.getSnapshot().localTools).toBe(initial === "pending" ? pending : null)
      await session.startSync()
      await vi.waitFor(() => expect(session.getSnapshot().localTools).toBe(installed))
      emit({})
      expect(session.getSnapshot().screen).toBe("complete")
      expect(port.localTools.watch).toHaveBeenCalledTimes(2)
      expect(port.localTools.read).toHaveBeenCalledTimes(2)
      expect(port.read).toHaveBeenCalledOnce()
      expect(ongoing.groups).toHaveBeenCalledOnce()
    } finally {
      stop()
    }
  },
)

it("rechecks an unreadable status on completion with the existing listener", async () => {
  const { port, ongoing, emit } = cloudProjectFixture()
  const installed = localToolsStatus("installed", 2)
  vi.mocked(port.localTools.read)
    .mockRejectedValueOnce(new Error("Synthetic read failure"))
    .mockResolvedValueOnce(installed)
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(session.getSnapshot().projects?.loaded).toBe(true))
    expect(port.localTools.read).toHaveBeenCalledOnce()
    expect(session.getSnapshot().localTools).toBeNull()
    emit({ draft: { screen: "complete", folders: [] } })
    await vi.waitFor(() => expect(session.getSnapshot().localTools).toBe(installed))
    expect(port.localTools.watch).toHaveBeenCalledOnce()
    expect(port.localTools.read).toHaveBeenCalledTimes(2)
    expect(port.read).toHaveBeenCalledOnce()
    expect(ongoing.groups).toHaveBeenCalledOnce()
  } finally {
    stop()
  }
})

it("reads a CLI repair on completion focus when it could not attach a listener", async () => {
  const { port, ongoing, emit, emitLocalTools } = cloudProjectFixture()
  const missing = { ...localToolsStatus("failed", 1), reason: "cli_unavailable" }
  const installed = localToolsStatus("installed", 2)
  emit({ draft: { screen: "complete", folders: [] } })
  emitLocalTools(missing)
  const watchError = new Error("Synthetic event failure")
  vi.mocked(port.localTools.watch)
    .mockRejectedValueOnce(watchError)
    .mockRejectedValueOnce(watchError)
  let finishEarlierRead!: (status: LocalToolsStatus) => void
  const beforeRepair = new Promise<LocalToolsStatus>((resolve) => {
    finishEarlierRead = resolve
  })
  vi.mocked(port.localTools.read)
    .mockResolvedValueOnce(missing)
    .mockReturnValueOnce(beforeRepair)
  ongoing.groups.mockResolvedValue({
    groups: [],
    sourceRoots: [],
    nextCursor: null,
    partial: false,
  })
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => {
      expect(port.localTools.read).toHaveBeenCalledTimes(2)
      expect(session.getSnapshot().projects?.loaded).toBe(true)
    })
    emitLocalTools(installed)
    expect(session.getSnapshot().localTools).toBe(missing)
    window.dispatchEvent(new Event("focus"))
    window.dispatchEvent(new Event("focus"))
    await vi.waitFor(() => expect(session.getSnapshot().localTools).toBe(installed))
    finishEarlierRead(missing)
    await beforeRepair
    window.dispatchEvent(new Event("focus"))
    expect(session.getSnapshot().localTools).toBe(installed)
    expect(port.localTools.watch).toHaveBeenCalledTimes(3)
    expect(port.localTools.read).toHaveBeenCalledTimes(3)
    expect(port.read).toHaveBeenCalledOnce()
    expect(ongoing.groups).toHaveBeenCalledOnce()
  } finally {
    stop()
  }
})

it("rechecks on completion when only a read before listener registration succeeded", async () => {
  const { port, emit } = cloudProjectFixture()
  const missing = { ...localToolsStatus("failed", 1), reason: "cli_unavailable" }
  const installed = localToolsStatus("installed", 2)
  vi.mocked(port.localTools.watch).mockRejectedValueOnce(new Error("Synthetic event failure"))
  vi.mocked(port.localTools.read)
    .mockResolvedValueOnce(missing)
    .mockRejectedValueOnce(new Error("Synthetic read failure"))
    .mockResolvedValueOnce(installed)
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(session.getSnapshot().localTools).toBe(missing))
    await session.load()
    expect(port.localTools.watch).toHaveBeenCalledTimes(2)
    expect(port.localTools.read).toHaveBeenCalledTimes(2)
    expect(session.getSnapshot().localTools).toBe(missing)
    emit({ draft: { screen: "complete", folders: [] } })
    await vi.waitFor(() => expect(session.getSnapshot().localTools).toBe(installed))
    expect(port.localTools.read).toHaveBeenCalledTimes(3)
    expect(port.localTools.watch).toHaveBeenCalledTimes(2)
  } finally {
    stop()
  }
})

it("keeps the completion retry when an earlier read returns after the listener attaches", async () => {
  const { port, emit } = cloudProjectFixture()
  vi.mocked(port.localTools.watch).mockRejectedValueOnce(new Error("Synthetic event failure"))
  const missing = { ...localToolsStatus("failed", 1), reason: "cli_unavailable" }
  const installed = localToolsStatus("installed", 2)
  let finishEarlierRead!: (status: LocalToolsStatus) => void
  let failListenerRead!: () => void
  vi.mocked(port.localTools.read)
    .mockReturnValueOnce(
      new Promise((resolve) => {
        finishEarlierRead = resolve
      }),
    )
    .mockReturnValueOnce(
      new Promise((_, reject) => {
        failListenerRead = () => reject(new Error("Synthetic read failure"))
      }),
    )
    .mockResolvedValueOnce(installed)
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(port.localTools.read).toHaveBeenCalledOnce())
    emit({ draft: { screen: "complete", folders: [] } })
    await vi.waitFor(() => expect(port.localTools.read).toHaveBeenCalledTimes(2))
    finishEarlierRead(missing)
    await vi.waitFor(() => expect(session.getSnapshot().localTools).toBe(missing))
    failListenerRead()
    await vi.waitFor(() => expect(session.getSnapshot().localTools).toBe(installed))
    expect(port.localTools.read).toHaveBeenCalledTimes(3)
    expect(port.localTools.watch).toHaveBeenCalledTimes(2)
  } finally {
    stop()
  }
})

it.each(["before", "after"])(
  "restores tool events during a pending read when registration fails %s completion opens",
  async (timing) => {
    const { port, ongoing, emit, emitLocalTools } = cloudProjectFixture()
    let failWatch!: () => void
    vi.mocked(port.localTools.watch).mockReturnValueOnce(
      new Promise((_, reject) => {
        failWatch = () => reject(new Error("Synthetic event failure"))
      }),
    )
    let finish!: (status: LocalToolsStatus) => void
    const firstRead = new Promise<LocalToolsStatus>((resolve) => {
      finish = resolve
    })
    const installed = localToolsStatus("installed", 2)
    vi.mocked(port.localTools.read)
      .mockReturnValueOnce(firstRead)
      .mockResolvedValueOnce(installed)
    const session = new CloudSession(port, { analytics: false })
    const stop = session.subscribe(vi.fn())
    try {
      await vi.waitFor(() => expect(session.getSnapshot().projects?.loaded).toBe(true))
      if (timing === "before") {
        failWatch()
        await vi.waitFor(() => expect(port.localTools.read).toHaveBeenCalledOnce())
      }
      emit({ draft: { screen: "complete", folders: [] } })
      if (timing === "after") failWatch()
      await vi.waitFor(() => expect(session.getSnapshot().localTools).toBe(installed))
      const missing = { ...localToolsStatus("failed", 3), reason: "cli_unavailable" }
      emitLocalTools(missing)
      finish(localToolsStatus("ready", 1))
      await firstRead
      expect(session.getSnapshot().localTools).toBe(missing)
      expect(port.localTools.watch).toHaveBeenCalledTimes(2)
      expect(port.localTools.read).toHaveBeenCalledTimes(2)
      expect(port.read).toHaveBeenCalledOnce()
      expect(ongoing.groups).toHaveBeenCalledOnce()
    } finally {
      stop()
    }
  },
)

it("rejects old tool reads and callbacks after observation restarts", async () => {
  const { port } = cloudProjectFixture()
  const oldStop = vi.fn()
  vi.mocked(port.localTools.watch).mockResolvedValueOnce(oldStop)
  let finish!: (status: LocalToolsStatus) => void
  const query = new Promise<LocalToolsStatus>((resolve) => {
    finish = resolve
  })
  vi.mocked(port.localTools.read)
    .mockReturnValueOnce(query)
    .mockResolvedValueOnce(localToolsStatus("failed", 2))
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  await vi.waitFor(() => expect(port.localTools.read).toHaveBeenCalledOnce())
  const oldListener = vi.mocked(port.localTools.watch).mock.calls[0]![0]
  stop()
  expect(oldStop).toHaveBeenCalledOnce()
  const stopAgain = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(session.getSnapshot().localTools?.phase).toBe("failed"))
    oldListener(localToolsStatus("ready", 3))
    finish(localToolsStatus("ready", 3))
    await query
    expect(session.getSnapshot().localTools?.phase).toBe("failed")
    expect(port.localTools.watch).toHaveBeenCalledTimes(2)
  } finally {
    stopAgain()
  }
})

it("releases a late tool subscription after disposal without reading its status", async () => {
  const { port, emit } = cloudProjectFixture()
  emit({ draft: { screen: "complete", folders: [] } })
  let finish!: (stop: () => void) => void
  const subscribed = new Promise<() => void>((resolve) => {
    finish = resolve
  })
  vi.mocked(port.localTools.watch).mockReturnValueOnce(subscribed)
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  await vi.waitFor(() => expect(session.getSnapshot().projects?.loaded).toBe(true))
  stop()
  const release = vi.fn()
  finish(release)
  await subscribed
  expect(release).toHaveBeenCalledOnce()
  expect(port.localTools.watch).toHaveBeenCalledOnce()
  expect(port.localTools.read).not.toHaveBeenCalled()
})

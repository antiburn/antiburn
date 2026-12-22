import { expect, it, onTestFinished, vi } from "vitest"
import type { CloudFolderSyncStatus } from "../lib/cloudFolderSync"
import {
  CloudUploadStatusReader,
  cloudSyncCheckMessage,
  cloudUploadMessage,
} from "./CloudUploadStatus"

const initial: CloudFolderSyncStatus = {
  sequence: 1,
  savedRevision: 1,
  hasApprovals: true,
  hasHeldRecovery: false,
  hasHeldUpload: false,
  paused: false,
  workerReady: true,
  deviceAccess: true,
  coverageComplete: false,
  coveragePending: false,
  coverageGaps: [],
  syncing: false,
  discovering: false,
  preparing: false,
  waitingForCloud: false,
  awaitingConfirmation: 0,
  retrying: false,
  sessionsUploaded: 0,
  uploading: 0,
  lastCheckedAt: null,
  check: null,
  sessionsLeft: 0,
  measuredBytesLeft: null,
  bytesComplete: false,
  onboardingComplete: true,
}

it("distinguishes more work to check from a verified empty upload list", () => {
  const checked = { ...initial, lastCheckedAt: 100, coveragePending: true }
  expect(cloudUploadMessage(initial, false, null).text).toBe("Ready to check for sessions")
  expect(cloudUploadMessage(checked, false, null).text).toBe("More sessions to check")
  expect(
    cloudUploadMessage(
      { ...checked, coverageComplete: true, coveragePending: false },
      false,
      null,
    ).text,
  ).toBe("Up to date")
})

it.each([
  ["SourceAccess", "Will check again"],
  ["UnsupportedSource", "Some session formats aren't supported for sync"],
  ["IncompleteEvidence", "Some sessions could not be checked"],
  ["UnknownActivity", "Check complete"],
  ["WorkspaceAccess", "Some workspaces need access"],
  ["StorageUnavailable", "Sync storage is unavailable"],
] as const)("explains the %s gap without claiming the queue is complete", (gap, phase) => {
  expect(
    cloudUploadMessage(
      { ...initial, lastCheckedAt: 100, coverageComplete: true, coverageGaps: [gap] },
      false,
      null,
    ),
  ).toEqual({ text: phase, announcement: phase })
})

it.each([
  ["WorkspaceAccess", "Some workspaces need access"],
  ["StorageUnavailable", "Sync storage is unavailable"],
] as const)("keeps %s visible when the check also skips a session", (gap, notice) => {
  const result = {
    coveragePending: false,
    coverageGaps: ["IncompleteEvidence", "SourceAccess", gap, "UnknownActivity"],
    sessionsLeft: 0,
  } as const
  const status: CloudFolderSyncStatus = {
    ...initial,
    ...result,
    check: { id: 1, phase: "finished", acceptedAt: 1, startedAt: 2, finishedAt: 3, result },
  }
  expect(cloudUploadMessage(status, false, null)).toEqual({
    text: notice,
    announcement: notice,
  })
  expect(cloudSyncCheckMessage(status, 1)).toBe(`${notice}.`)
})

it("keeps checking after the source scan while routing is active", () => {
  const status: CloudFolderSyncStatus = {
    ...initial,
    syncing: true,
    check: {
      id: 1,
      phase: "finished",
      acceptedAt: 98,
      startedAt: 99,
      finishedAt: 100,
      result: { coveragePending: true, coverageGaps: [], sessionsLeft: 0 },
    },
    lastCheckedAt: 100,
    discovering: true,
  }
  expect(cloudUploadMessage(status, false, null).text).toBe("Syncing")
  expect(cloudUploadMessage({ ...status, paused: true }, false, null).text).toBe(
    "Pausing sync…",
  )
  expect(cloudUploadMessage({ ...status, deviceAccess: false }, false, null).text).toBe(
    "Update device access to sync",
  )
})

it("reports the matching request's partial result even after the queue changes", () => {
  const check = {
    id: 2,
    phase: "finished",
    acceptedAt: 98,
    startedAt: 99,
    finishedAt: 100,
    result: { coveragePending: false, coverageGaps: ["UnknownActivity"], sessionsLeft: 2 },
  } as const
  const status = { ...initial, coverageComplete: true, check }
  expect(cloudSyncCheckMessage(status, 1)).toBeUndefined()
  expect(cloudSyncCheckMessage(status, 2)).toBe("At least 2 sessions left after the check.")
  expect(
    cloudSyncCheckMessage(
      {
        ...status,
        check: {
          ...check,
          result: { coveragePending: true, coverageGaps: ["SourceAccess"], sessionsLeft: 0 },
        },
      },
      2,
    ),
  ).toBe("Some session sources could not be read.")
  expect(cloudUploadMessage(status, false, null).text).toBe("Up to date")
})

it("distinguishes an interrupted request from a completed check with no sessions left", () => {
  const check = { id: 1, acceptedAt: 98, startedAt: 99, finishedAt: 100 }
  expect(
    cloudSyncCheckMessage(
      { ...initial, check: { ...check, phase: "failed", result: null } },
      1,
    ),
  ).toBe("This check was interrupted. Automatic checks will continue.")
  expect(
    cloudSyncCheckMessage(
      { ...initial, paused: true, check: { ...check, phase: "failed", result: null } },
      1,
    ),
  ).toBe("This check was interrupted. Turn uploads back on to resume sync.")
  expect(
    cloudSyncCheckMessage(
      { ...initial, check: { ...check, phase: "cancelled", startedAt: null, result: null } },
      1,
    ),
  ).toBe("This check stopped when sync was paused.")
  expect(
    cloudSyncCheckMessage(
      {
        ...initial,
        check: {
          ...check,
          phase: "finished",
          result: { coveragePending: false, coverageGaps: [], sessionsLeft: 0 },
        },
      },
      1,
    ),
  ).toBe("No sessions left after the check.")
})

it("states when a session count is only a lower bound", () => {
  const status = { ...initial, sessionsLeft: 1 }
  expect(cloudUploadMessage(status, false, null).text).toBe("At least 1 session left")
  expect(cloudUploadMessage({ ...status, coverageComplete: true }, false, null).text).toBe(
    "1 session left",
  )
  expect(cloudUploadMessage({ ...status, discovering: true }, false, null).text).toBe(
    "At least 1 session left",
  )
  expect(cloudUploadMessage(status, true, null).text).toBe(
    "0 sessions uploaded · at least 1 left",
  )
  expect(cloudUploadMessage({ ...status, paused: true }, false, null).text).toBe(
    "Sync paused · at least 1 session left",
  )
  expect(cloudUploadMessage({ ...status, paused: true, syncing: true }, false, null).text).toBe(
    "Pausing sync… · 0 sessions uploaded · at least 1 left",
  )
})

it("keeps the measured byte subtotal when discovery and transfer activity change", () => {
  const active = {
    ...initial,
    uploading: 2,
    sessionsLeft: 4,
    sessionsUploaded: 42,
  }
  expect(
    cloudUploadMessage(
      { ...active, coverageComplete: true, bytesComplete: true },
      false,
      5_099_999,
    ).text,
  ).toBe("42 sessions uploaded · 4 left · 5 MB remaining")
  expect(
    cloudUploadMessage({ ...active, discovering: true, uploading: 0 }, false, 5_099_999).text,
  ).toBe("42 sessions uploaded · at least 4 left · at least 5 MB remaining")
  expect(
    cloudUploadMessage(
      {
        ...active,
        syncing: true,
        uploading: 0,
        preparing: true,
        coverageGaps: ["UnknownActivity"],
      },
      false,
      350,
    ).text,
  ).toBe("42 sessions uploaded · at least 4 left · at least 350 B remaining")
  expect(
    cloudUploadMessage({ ...active, uploading: 0, waitingForCloud: true }, false, null).text,
  ).toBe("42 sessions uploaded · at least 4 left")
})

it.each([
  { awaitingConfirmation: 2 },
  { retrying: true },
  { waitingForCloud: true },
  { preparing: true },
  { uploading: 1 },
  { coveragePending: true },
])("keeps counts and announcements stable during %j", (activity) => {
  const status = { ...initial, sessionsUploaded: 42, sessionsLeft: 1, ...activity }
  expect(cloudUploadMessage(status, false, null)).toEqual({
    text: "42 sessions uploaded · at least 1 left",
    announcement: "Sessions left",
  })
})

it("shows only confirmed uploads while discovery has no known work left", () => {
  const status = { ...initial, sessionsUploaded: 42, coveragePending: true }
  expect(cloudUploadMessage(status, false, null).text).toBe("42 sessions uploaded")
  expect(cloudUploadMessage(status, true, null).text).toBe("42 sessions uploaded")
  expect(
    cloudUploadMessage(
      { ...status, coveragePending: false, coverageGaps: ["SourceAccess"] },
      false,
      null,
    ).text,
  ).toBe("42 sessions uploaded")
})

it("keeps the uploaded and remaining counts through confirmation and completion", () => {
  const status = { ...initial, coverageComplete: true, sessionsLeft: 3, sessionsUploaded: 356 }
  expect(cloudUploadMessage({ ...status, syncing: true }, false, null).text).toBe(
    "356 sessions uploaded · 3 left",
  )
  expect(cloudUploadMessage(status, false, null).text).toBe("356 sessions uploaded · 3 left")
  expect(
    cloudUploadMessage({ ...status, sessionsLeft: 0, sessionsUploaded: 359 }, false, null).text,
  ).toBe("Up to date · 359 sessions uploaded")
})

it("keeps a confirmed workspace blocker visible beside the upload count", () => {
  expect(
    cloudUploadMessage(
      { ...initial, sessionsLeft: 1, coverageGaps: ["WorkspaceAccess"] },
      false,
      null,
    ),
  ).toMatchObject({
    text: "At least 1 session left · some workspaces need access",
    announcement: "Some workspaces need access",
  })
})

async function readUploadProgress() {
  vi.useFakeTimers({
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "performance"],
  })
  const status = { ...initial, sessionsLeft: 3, measuredBytesLeft: 4_000_000 }
  const readStatus = vi.fn<() => Promise<CloudFolderSyncStatus>>(async () => status)
  const reader = new CloudUploadStatusReader(
    { readStatus, watchStatus: async () => () => {} },
    { accountId: "account", destinationId: "workspace", grantId: "grant", grantExpiresAt: 1 },
  )
  const stop = reader.subscribe(() => {})
  onTestFinished(() => {
    stop()
    vi.useRealTimers()
  })
  await vi.advanceTimersByTimeAsync(0)
  return {
    reader,
    readStatus,
    async publish(patch: Partial<CloudFolderSyncStatus>) {
      readStatus.mockResolvedValue({ ...status, ...patch })
      reader.refresh()
      await vi.advanceTimersByTimeAsync(0)
    },
    async fail() {
      readStatus.mockRejectedValue(new Error("status unavailable"))
      reader.refresh()
      await vi.advanceTimersByTimeAsync(0)
    },
  }
}

it("does not flash a byte measurement that disappears before it settles", async () => {
  const { reader, publish } = await readUploadProgress()
  await publish({ measuredBytesLeft: 0 })
  await publish({ measuredBytesLeft: 350 })
  await vi.advanceTimersByTimeAsync(1_750)
  expect(reader.getSnapshot().measuredBytesLeft).toBeNull()
  await publish({ measuredBytesLeft: 0 })
  await vi.advanceTimersByTimeAsync(250)
  expect(reader.getSnapshot().measuredBytesLeft).toBeNull()

  await publish({ measuredBytesLeft: 350 })
  await vi.advanceTimersByTimeAsync(1_999)
  await publish({ measuredBytesLeft: 300, preparing: true })
  expect(reader.getSnapshot().measuredBytesLeft).toBeNull()
  await vi.advanceTimersByTimeAsync(1)
  expect(reader.getSnapshot().measuredBytesLeft).toBe(300)
  await publish({ measuredBytesLeft: 250, uploading: 1 })
  expect(reader.getSnapshot().measuredBytesLeft).toBe(250)
})

it("clears unknown bytes even when another upload keeps the same totals", async () => {
  const { reader, publish } = await readUploadProgress()
  await vi.advanceTimersByTimeAsync(2_000)
  expect(reader.getSnapshot().measuredBytesLeft).toBe(4_000_000)
  await publish({ measuredBytesLeft: null })
  expect(reader.getSnapshot().measuredBytesLeft).toBeNull()
})

it("does not show bytes if the confirming read is still pending", async () => {
  const { reader, readStatus } = await readUploadProgress()
  readStatus.mockImplementation(() => new Promise(() => {}))
  await vi.advanceTimersByTimeAsync(2_000)
  expect(reader.getSnapshot().measuredBytesLeft).toBeNull()
  await vi.advanceTimersByTimeAsync(4_000)
  expect(reader.getSnapshot()).toMatchObject({ failed: true, measuredBytesLeft: null })
})

it("does not count a late reply to a read started before the two-second mark", async () => {
  const { reader, readStatus } = await readUploadProgress()
  const status = reader.getSnapshot().status!
  let deliverEarly!: (status: CloudFolderSyncStatus) => void
  let deliverFresh!: (status: CloudFolderSyncStatus) => void
  readStatus
    .mockImplementationOnce(() => new Promise((resolve) => (deliverEarly = resolve)))
    .mockImplementationOnce(() => new Promise((resolve) => (deliverFresh = resolve)))
  await vi.advanceTimersByTimeAsync(1_000)
  reader.refresh()
  await vi.advanceTimersByTimeAsync(1_500)
  deliverEarly(status)
  await vi.advanceTimersByTimeAsync(0)
  expect(reader.getSnapshot().measuredBytesLeft).toBeNull()

  deliverFresh({ ...status, measuredBytesLeft: 2_000_000 })
  await vi.advanceTimersByTimeAsync(0)
  expect(reader.getSnapshot().measuredBytesLeft).toBe(2_000_000)
})

it("does not reuse an idle status when a hidden editor subscribes again", async () => {
  const readStatus = vi.fn<() => Promise<CloudFolderSyncStatus>>().mockResolvedValue(initial)
  const reader = new CloudUploadStatusReader(
    { readStatus, watchStatus: async () => () => {} },
    { accountId: "account", destinationId: "workspace", grantId: "grant", grantExpiresAt: 1 },
  )
  const stop = reader.subscribe(() => {})
  await vi.waitFor(() => expect(reader.getSnapshot().status).toBe(initial))
  stop()
  readStatus.mockImplementation(() => new Promise(() => {}))
  onTestFinished(reader.subscribe(() => {}))
  expect(reader.getSnapshot().status).toBeUndefined()
})

it.each([
  { savedRevision: 2, measuredBytesLeft: null },
  { savedRevision: 2, measuredBytesLeft: 4_000_000 },
  { paused: true },
  { deviceAccess: false },
  { sessionsLeft: 0 },
  { sessionsLeft: 2, measuredBytesLeft: null },
  { measuredBytesLeft: 0 },
])("clears old byte data immediately after %j", async (patch) => {
  const { reader, publish } = await readUploadProgress()
  await vi.advanceTimersByTimeAsync(2_000)
  await publish(patch)
  expect(reader.getSnapshot().measuredBytesLeft).toBeNull()
})

it("keeps a saved pause when an older read returns", async () => {
  const { reader, readStatus } = await readUploadProgress()
  await vi.advanceTimersByTimeAsync(2_000)
  const previous = reader.getSnapshot().status!
  let reply!: (status: CloudFolderSyncStatus) => void
  readStatus.mockImplementationOnce(() => new Promise((resolve) => (reply = resolve)))
  reader.refresh()
  reader.applyPause(previous.savedRevision, true)
  reply({ ...previous, sequence: previous.sequence + 1, uploading: 2 })
  await vi.advanceTimersByTimeAsync(0)
  expect(reader.getSnapshot().status).toMatchObject({ paused: true })
  expect(reader.getSnapshot().measuredBytesLeft).toBeNull()
})

it("does not keep a clean status when a later read fails", async () => {
  const { reader, publish, fail } = await readUploadProgress()
  await publish({ sessionsLeft: 0, coverageComplete: true })
  await fail()
  expect(reader.getSnapshot()).toMatchObject({ failed: true, recovering: false })
})

it("waits for a new queue read before showing a clean status after resume", async () => {
  const { reader, publish, fail } = await readUploadProgress()
  await publish({ paused: true, sessionsLeft: 0, coverageComplete: true })
  await fail()
  reader.applyPause(initial.savedRevision, false)
  expect(reader.getSnapshot()).toMatchObject({
    status: { paused: false, coverageComplete: false },
    failed: true,
    recovering: false,
  })
})

it("keeps a recent snapshot through failed reads until the last success is too old", async () => {
  const { reader, fail } = await readUploadProgress()
  await vi.advanceTimersByTimeAsync(2_000)
  await fail()
  expect(reader.getSnapshot()).toMatchObject({
    failed: true,
    recovering: true,
    measuredBytesLeft: 4_000_000,
  })
  await vi.advanceTimersByTimeAsync(3_000)
  await fail()
  await vi.advanceTimersByTimeAsync(2_999)
  expect(reader.getSnapshot().recovering).toBe(true)
  await vi.advanceTimersByTimeAsync(1)
  expect(reader.getSnapshot()).toMatchObject({
    failed: true,
    recovering: false,
    measuredBytesLeft: null,
  })
})

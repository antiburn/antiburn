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
  paused: false,
  workerReady: true,
  deviceAccess: true,
  coverageComplete: false,
  coveragePending: false,
  coverageGaps: [],
  discovering: false,
  uploading: 0,
  lastCheckedAt: null,
  check: null,
  sessionsLeft: 0,
  uploadsLeft: 0,
  awaitingConfirmation: 0,
  measuredBytesLeft: null,
  bytesComplete: false,
  onboardingComplete: true,
}

it("distinguishes more work to check from a verified empty upload list", () => {
  const checked = { ...initial, lastCheckedAt: 100, coveragePending: true }
  expect(cloudUploadMessage(initial, false).phase).toBe("Waiting to check for sessions")
  expect(cloudUploadMessage(checked, false).phase).toBe("More sessions to check")
  expect(
    cloudUploadMessage({ ...checked, coverageComplete: true, coveragePending: false }, false)
      .phase,
  ).toBe("Up to date")
})

it.each([
  ["SourceAccess", "Retrying soon."],
  ["UnsupportedSource", "Some session formats aren't supported for sync."],
  ["IncompleteEvidence", "Some sessions are missing details needed to sync."],
  ["UnknownActivity", "Some sessions don't have a verified activity date."],
  ["WorkspaceAccess", "Some workspaces need access."],
  ["StorageUnavailable", "Some uploads need another check."],
] as const)("explains the %s gap without claiming the queue is complete", (gap, phase) => {
  expect(
    cloudUploadMessage({ ...initial, lastCheckedAt: 100, coverageGaps: [gap] }, false).phase,
  ).toBe(phase)
})

it("keeps checking after the source scan while routing is active", () => {
  const status: CloudFolderSyncStatus = {
    ...initial,
    check: {
      id: 1,
      phase: "finished",
      acceptedAt: 98,
      startedAt: 99,
      finishedAt: 100,
      result: { coveragePending: true, coverageGaps: [], uploadsLeft: 0 },
    },
    lastCheckedAt: 100,
    discovering: true,
  }
  expect(cloudUploadMessage(status, false).phase).toBe("Checking for sessions…")
  expect(cloudUploadMessage({ ...status, paused: true }, false).phase).toBe("Uploads paused.")
  expect(cloudUploadMessage({ ...status, deviceAccess: false }, false).phase).toBe(
    "Update device access to sync.",
  )
})

it("reports the matching request's partial result even after the queue changes", () => {
  const check = {
    id: 2,
    phase: "finished",
    acceptedAt: 98,
    startedAt: 99,
    finishedAt: 100,
    result: { coveragePending: false, coverageGaps: ["UnknownActivity"], uploadsLeft: 2 },
  } as const
  const status = { ...initial, coverageComplete: true, check }
  expect(cloudSyncCheckMessage(status, 1)).toBeUndefined()
  expect(cloudSyncCheckMessage(status, 2)).toBe(
    "At least 2 uploads left after the check. Some sessions don't have a verified activity date.",
  )
  expect(
    cloudSyncCheckMessage(
      {
        ...status,
        check: {
          ...check,
          result: { coveragePending: true, coverageGaps: ["SourceAccess"], uploadsLeft: 0 },
        },
      },
      2,
    ),
  ).toBe("Retrying soon.")
  expect(cloudUploadMessage(status, false).phase).toBe("Up to date")
})

it("distinguishes an interrupted request from a completed check with no uploads", () => {
  const check = { id: 1, acceptedAt: 98, startedAt: 99, finishedAt: 100 }
  expect(
    cloudSyncCheckMessage(
      { ...initial, check: { ...check, phase: "failed", result: null } },
      1,
    ),
  ).toBe("This check was interrupted. Automatic checks will continue.")
  expect(
    cloudSyncCheckMessage(
      {
        ...initial,
        check: {
          ...check,
          phase: "finished",
          result: { coveragePending: false, coverageGaps: [], uploadsLeft: 0 },
        },
      },
      1,
    ),
  ).toBe("No uploads left after the check.")
})

it("states when an upload count is only a lower bound", () => {
  const status = { ...initial, uploadsLeft: 3, sessionsLeft: 1 }
  expect(cloudUploadMessage(status, false).phase).toBe("At least 3 uploads left")
  expect(cloudUploadMessage({ ...status, coverageComplete: true }, false).phase).toBe(
    "3 uploads left",
  )
  expect(cloudUploadMessage({ ...status, discovering: true }, false).phase).toBe(
    "At least 3 uploads left",
  )
  expect(cloudUploadMessage(status, true).detail).toBe("Check requested")
  expect(cloudUploadMessage({ ...status, paused: true }, false)).toEqual({
    phase: "Uploads paused.",
    detail: "At least 3 uploads left",
  })
})

it("keeps the measured byte subtotal when discovery and transfer activity change", () => {
  const active = {
    ...initial,
    uploading: 2,
    uploadsLeft: 4,
    measuredBytesLeft: 5_099_999,
  }
  expect(
    cloudUploadMessage({ ...active, coverageComplete: true, bytesComplete: true }, false),
  ).toMatchObject({
    phase: "4 uploads left",
    detail: "2 uploading",
    amount: "5 MB remaining",
  })
  expect(
    cloudUploadMessage({ ...active, discovering: true, uploading: 0 }, false),
  ).toMatchObject({
    phase: "At least 4 uploads left",
    amount: "at least 5 MB remaining",
  })
  expect(
    cloudUploadMessage({ ...active, uploading: 0, measuredBytesLeft: 350 }, false).amount,
  ).toBe("at least 350 B remaining")
  expect(
    cloudUploadMessage({ ...active, uploading: 0, measuredBytesLeft: 0 }, false).amount,
  ).toBeUndefined()
})

it("keeps the total while Cloud confirms an upload", () => {
  const status = { ...initial, coverageComplete: true, uploadsLeft: 3, sessionsLeft: 1 }
  expect(
    cloudUploadMessage({ ...status, measuredBytesLeft: 0, awaitingConfirmation: 1 }, false),
  ).toMatchObject({
    phase: "3 uploads left",
    detail: "1 upload awaiting Cloud confirmation",
  })
})

it("keeps a confirmed workspace blocker visible beside the upload count", () => {
  expect(
    cloudUploadMessage(
      { ...initial, uploadsLeft: 1, coverageGaps: ["WorkspaceAccess"] },
      false,
    ),
  ).toMatchObject({
    phase: "At least 1 upload left",
    detail: "Some workspaces need access.",
    announcement: "Some workspaces need access.",
  })
})

async function readUploadProgress() {
  vi.useFakeTimers({
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "performance"],
  })
  const status = { ...initial, uploadsLeft: 4, sessionsLeft: 3, measuredBytesLeft: 4_000_000 }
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
  await vi.advanceTimersByTimeAsync(500)
  return {
    reader,
    readStatus,
    async publish(patch: Partial<CloudFolderSyncStatus>) {
      readStatus.mockResolvedValueOnce({ ...status, ...patch })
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
  await vi.advanceTimersByTimeAsync(250)
  expect(reader.getSnapshot().measuredBytesLeft).toBeNull()
  await publish({ measuredBytesLeft: 0 })
  await vi.advanceTimersByTimeAsync(250)
  expect(reader.getSnapshot().measuredBytesLeft).toBe(0)

  await publish({ measuredBytesLeft: 350 })
  await vi.advanceTimersByTimeAsync(250)
  await publish({ measuredBytesLeft: 300 })
  await vi.advanceTimersByTimeAsync(250)
  expect(reader.getSnapshot().measuredBytesLeft).toBe(300)
})

it("clears unknown bytes even when another upload keeps the same totals", async () => {
  const { reader, publish } = await readUploadProgress()
  expect(reader.getSnapshot().measuredBytesLeft).toBe(4_000_000)
  await publish({ measuredBytesLeft: null })
  expect(reader.getSnapshot().measuredBytesLeft).toBeNull()
})

it.each([
  { savedRevision: 2, measuredBytesLeft: null },
  { paused: true },
  { deviceAccess: false },
  { uploadsLeft: 0 },
  { uploadsLeft: 2, measuredBytesLeft: null },
  { sessionsLeft: 2, measuredBytesLeft: null },
  { measuredBytesLeft: 0 },
])("clears old byte data immediately after %j", async (patch) => {
  const { reader, publish } = await readUploadProgress()
  await publish(patch)
  expect(reader.getSnapshot().measuredBytesLeft).toBe(patch.measuredBytesLeft === 0 ? 0 : null)
})

it("keeps a saved pause when an older read returns", async () => {
  const { reader, readStatus } = await readUploadProgress()
  const previous = reader.getSnapshot().status!
  let reply!: (status: CloudFolderSyncStatus) => void
  readStatus.mockImplementationOnce(() => new Promise((resolve) => (reply = resolve)))
  reader.refresh()
  reader.applyPause(previous.savedRevision, true)
  reply({ ...previous, sequence: previous.sequence + 1, uploading: 2 })
  await vi.advanceTimersByTimeAsync(0)
  expect(reader.getSnapshot().status).toMatchObject({ paused: true, uploading: 0 })
  expect(reader.getSnapshot().measuredBytesLeft).toBeNull()
})

it("does not keep a clean status when a later read fails", async () => {
  const { reader, publish, fail } = await readUploadProgress()
  await publish({ uploadsLeft: 0, coverageComplete: true })
  await fail()
  expect(reader.getSnapshot()).toMatchObject({ failed: true, recovering: false })
})

it("waits for a new queue read before showing a clean status after resume", async () => {
  const { reader, publish, fail } = await readUploadProgress()
  await publish({ paused: true, uploadsLeft: 0, coverageComplete: true })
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
  await fail()
  expect(reader.getSnapshot()).toMatchObject({
    failed: true,
    recovering: true,
    measuredBytesLeft: 4_000_000,
  })
  await vi.advanceTimersByTimeAsync(2_500)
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

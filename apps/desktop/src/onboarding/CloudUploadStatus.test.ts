import { expect, it } from "vitest"
import type { CloudFolderSyncStatus } from "../lib/cloudFolderSync"
import { cloudUploadMessage } from "./CloudUploadStatus"

const initial: CloudFolderSyncStatus = {
  sequence: 1,
  savedRevision: 1,
  hasApprovals: true,
  paused: false,
  workerReady: true,
  deviceAccess: true,
  coverageComplete: false,
  discovering: false,
  uploading: false,
  preparing: false,
  lastCheckedAt: null,
  check: null,
  sessionsLeft: 0,
  uploadsLeft: 0,
  awaitingConfirmation: 0,
  retrying: 0,
  bytesLeft: null,
  onboardingComplete: true,
}

it("distinguishes an incomplete check from a verified empty upload list", () => {
  const checked = { ...initial, lastCheckedAt: 100 }
  expect(cloudUploadMessage(initial, false).phase).toBe("Waiting to check for sessions")
  expect(cloudUploadMessage(checked, false).phase).toBe(
    "Could not check all sessions for upload.",
  )
  expect(cloudUploadMessage({ ...checked, coverageComplete: true }, false).phase).toBe(
    "Up to date",
  )
})

it("keeps checking after the source scan while routing is active", () => {
  const status: CloudFolderSyncStatus = {
    ...initial,
    check: { id: 1, phase: "finished", acceptedAt: 98, startedAt: 99, finishedAt: 100 },
    lastCheckedAt: 100,
    discovering: true,
  }
  expect(cloudUploadMessage(status, false).phase).toBe("Checking for sessions…")
  expect(cloudUploadMessage({ ...status, paused: true }, false).phase).toBe(
    "New uploads are paused.",
  )
  expect(cloudUploadMessage({ ...status, deviceAccess: false }, false).phase).toBe(
    "Update device access to upload sessions.",
  )
})

it("states when an upload count is only a lower bound", () => {
  const status = { ...initial, uploadsLeft: 3, sessionsLeft: 1 }
  expect(cloudUploadMessage(status, false).phase).toBe("At least 3 uploads left")
  expect(cloudUploadMessage({ ...status, coverageComplete: true }, false).phase).toBe(
    "3 uploads left",
  )
  expect(cloudUploadMessage({ ...status, discovering: true }, false)).toEqual({
    phase: "Checking for sessions",
    detail: "at least 3 uploads left",
  })
})

it("distinguishes waiting to retry and waiting for Cloud confirmation", () => {
  const status = { ...initial, coverageComplete: true, uploadsLeft: 1, sessionsLeft: 1 }
  expect(cloudUploadMessage({ ...status, retrying: 1 }, false).phase).toBe(
    "1 upload waiting to retry",
  )
  expect(
    cloudUploadMessage({ ...status, bytesLeft: 0, awaitingConfirmation: 1 }, false).phase,
  ).toBe("Waiting for Cloud to confirm 1 upload")
})

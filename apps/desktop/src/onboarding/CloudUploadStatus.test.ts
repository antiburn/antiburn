import { expect, it } from "vitest"
import type { CloudFolderSyncStatus } from "../lib/cloudFolderSync"
import { cloudSyncCheckMessage, cloudUploadMessage } from "./CloudUploadStatus"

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
  preparingSessions: 0,
  uploadingSessions: 0,
  lastCheckedAt: null,
  check: null,
  sessionsLeft: 0,
  uploadsLeft: 0,
  awaitingConfirmation: 0,
  retrying: 0,
  bytesLeft: null,
  minimumBytesLeft: null,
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
  ["UnsupportedSource", "Retrying soon."],
  ["IncompleteEvidence", "Retrying soon."],
  ["UnknownActivity", "Retrying soon."],
  ["WorkspaceAccess", "Some workspaces need access."],
  ["StorageUnavailable", "Retrying soon."],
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
    "Checking for sessions…",
  )
})

it("shows both active stages and labels a positive byte lower bound", () => {
  const active = {
    ...initial,
    preparingSessions: 1,
    uploadingSessions: 2,
    uploadsLeft: 4,
    bytesLeft: 5_000_000,
  }
  expect(cloudUploadMessage({ ...active, coverageComplete: true }, false)).toEqual({
    phase: "1 preparing · 2 uploading",
    detail: "5 MB left",
  })
  expect(cloudUploadMessage(active, false).detail).toBeUndefined()
  expect(
    cloudUploadMessage({ ...active, bytesLeft: null, minimumBytesLeft: 5_099_999 }, false)
      .detail,
  ).toBe("at least 5 MB left")
  expect(
    cloudUploadMessage(
      { ...active, coverageComplete: true, bytesLeft: 0, minimumBytesLeft: 0 },
      false,
    ).detail,
  ).toBeUndefined()
})

it("shows a retry backlog when other uploads are preparing or waiting", () => {
  const status = { ...initial, preparingSessions: 1, uploadsLeft: 181, retrying: 180 }
  expect(cloudUploadMessage(status, false).phase).toBe(
    "1 preparing · 180 uploads waiting to retry",
  )
  expect(cloudUploadMessage({ ...status, preparingSessions: 0 }, false).phase).toBe(
    "180 uploads waiting to retry",
  )
  expect(
    cloudUploadMessage({ ...status, preparingSessions: 0, discovering: true }, false),
  ).toEqual({
    phase: "Checking for sessions…",
    detail: "180 uploads waiting to retry",
  })
})

it("distinguishes waiting to retry and waiting for Cloud confirmation", () => {
  const status = { ...initial, coverageComplete: true, uploadsLeft: 1, sessionsLeft: 1 }
  expect(cloudUploadMessage({ ...status, retrying: 1 }, false).phase).toBe(
    "1 upload waiting to retry",
  )
  expect(
    cloudUploadMessage({ ...status, bytesLeft: 0, awaitingConfirmation: 1 }, false).phase,
  ).toBe("1 upload awaiting Cloud confirmation")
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

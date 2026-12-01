import { expect, it, vi } from "vitest"
import { CloudSession } from "./CloudSession"
import {
  cloudProjectFixture,
  ongoingStatus,
  projectGroup,
} from "./__tests__/cloudProjectFixtures"

it("stops the scan batch and preserves the error when Pause fails", async () => {
  const { port, ongoing, emitSync } = cloudProjectFixture()
  const personal = ongoingStatus({
    status: "ready",
    consentVersion: "desktop-project-sync-v1",
    deviceUploadEnabled: true,
    projects: projectGroup().projects,
  })
  const team = { ...personal, destinationId: "synthetic-team", policyRevision: "team-policy" }
  port.workspaces = vi.fn(async () => [
    { id: "synthetic-personal", name: "Personal", kind: "personal" as const },
    { id: "synthetic-team", name: "Team", kind: "team" as const },
  ])
  ongoing.status.mockResolvedValue(personal)
  let rejectScan!: (error: Error) => void
  ongoing.backfill.mockImplementationOnce(
    () => new Promise((_, reject) => (rejectScan = reject)),
  )
  ongoing.setEnabled.mockRejectedValueOnce(new Error("Synthetic Pause failure"))
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(session.getSnapshot().projects?.workspaces).toHaveLength(2))
    emitSync(team)
    const scan = session.syncNow(session.getSnapshot())
    expect(session.getSnapshot().canPauseBackfill).toBe(true)

    expect(await session.controlSync(true)).toBe(false)
    rejectScan(new Error("Synthetic scan failure"))
    expect(await scan).toBe(false)
    expect(ongoing.backfill).toHaveBeenCalledTimes(1)
    expect(session.getSnapshot().uploadActionError).toBe(
      "Could not change Cloud uploads. Try again.",
    )
  } finally {
    stop()
  }
})

it("applies repeated device upload choices in order without blocking workspace reads", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const enabled = ongoingStatus({ deviceUploadEnabled: true })
  ongoing.status.mockResolvedValue(enabled)
  let finishPause!: () => void
  ongoing.setEnabled
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finishPause = () => resolve({ ...enabled, deviceUploadEnabled: false })
        }),
    )
    .mockResolvedValueOnce(enabled)
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  try {
    await vi.waitFor(() => expect(session.getSnapshot().projects?.loaded).toBe(true))
    const pause = session.controlSync(true)
    const resume = session.controlSync(false)
    expect(ongoing.setEnabled).toHaveBeenCalledExactlyOnceWith(false)

    const initialReads = vi.mocked(port.workspaces!).mock.calls.length
    await session.retryFolderScope()
    expect(port.workspaces).toHaveBeenCalledTimes(initialReads + 1)

    finishPause()
    expect(await pause).toBe(true)
    expect(await resume).toBe(true)
    expect(ongoing.setEnabled).toHaveBeenNthCalledWith(2, true, {
      accountId: "synthetic-account",
      destinationId: "synthetic-personal",
    })
    expect(session.getSnapshot().deviceUploadEnabled).toBe(true)
  } finally {
    stop()
  }
})

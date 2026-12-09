import { afterEach, describe, expect, it, vi } from "vitest"
import { cloudFolderSyncBinding } from "../lib/cloudFolderSync"
import { cloudDevScenarios, createCloudDevPort } from "./cloudDevPort"
describe("Cloud Dev simulation", () => {
  afterEach(() => vi.useRealTimers())
  it("loads every menu scenario without selecting local folders", async () => {
    for (const scenario of cloudDevScenarios) {
      const port = createCloudDevPort(scenario)
      const value = await port.read()
      const binding = cloudFolderSyncBinding(value)
      if (binding) expect((await port.folderSync!.read(binding)).saved.roots).toEqual([])
      if (scenario.startsWith("complete-"))
        expect((await port.localTools.read()).phase).toBe(scenario.slice(9))
    }
  })
  it("previews a confirmed missing CLI on the failed completion screen", async () => {
    const port = createCloudDevPort("complete-failed")
    expect(await port.localTools.read()).toMatchObject({
      phase: "failed",
      reason: "cli_unavailable",
      cliInstalled: false,
    })
  })
  it("cancels a simulated callback and disposes delayed work", async () => {
    vi.useFakeTimers()
    const port = createCloudDevPort("walkthrough")
    const listener = vi.fn()
    const stop = await port.watch(listener)
    expect((await port.begin()).status).toBe("waiting")
    await port.cancel()
    await vi.runAllTimersAsync()
    expect(listener).not.toHaveBeenCalled()
    expect((await port.read()).identity).toBeNull()
    await port.begin()
    stop()
    await vi.runAllTimersAsync()
    expect(listener).not.toHaveBeenCalled()
  })
  it("simulates auth, progress, cancellation and recovery without persistence", async () => {
    vi.useFakeTimers()
    const port = createCloudDevPort("walkthrough")
    const stop = await port.watch(() => {})
    await port.begin()
    await vi.advanceTimersByTimeAsync(1800)
    expect((await port.read()).identity?.login).toBe("example")
    const binding = cloudFolderSyncBinding(await port.read())!
    const editor = port.folderSync!
    const checked = await editor.inspect(binding, "/Example/Studio")
    const assignment = { folderId: checked.folderId, workspaceId: binding.destinationId }
    const saved = await editor.save(binding, {
      mode: "onboarding",
      expectedRevision: checked.snapshot.revision,
      selection: { roots: [assignment], reviewedIds: [checked.folderId] },
      assignments: [{ ...assignment, assignment: "explicit", blockedBy: null }],
      approveFolderIds: [checked.folderId],
    })
    expect(saved.outcome).toBe("saved")
    expect((await port.read()).draft.screen).toBe("complete")
    expect((await editor.read(binding)).status.state).toBe("discovering")
    expect((await editor.setPaused(binding, true)).status.state).toBe("paused")
    expect((await editor.setPaused(binding, false)).deviceUploadEnabled).toBe(true)
    expect((await editor.syncNow(binding)).status.state).toBe("discovering")
    stop()
    expect((await createCloudDevPort("walkthrough").read()).identity).toBeNull()
  })
})

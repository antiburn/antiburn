import { afterEach, describe, expect, it, vi } from "vitest"
import { cloudFolderSyncBinding } from "../lib/cloudFolderSync"
import { cloudDevScenarios, createCloudDevPort } from "./cloudDevPort"

vi.mock("@tauri-apps/api/path", () => ({ homeDir: async () => "/Users/fixture" }))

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
    const port = createCloudDevPort("walkthrough", async () => "/Example/Studio")
    const stop = await port.watch(() => {})
    await port.begin()
    await vi.advanceTimersByTimeAsync(1800)
    expect((await port.read()).identity?.login).toBe("example")
    const binding = cloudFolderSyncBinding(await port.read())!
    const editor = port.folderSync!
    const checked = (await editor.pick(binding))!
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
    const status = await editor.readStatus(binding)
    expect(status).toMatchObject({ hasApprovals: true, onboardingComplete: true })
    await editor.setPaused(binding, status.savedRevision, true)
    expect((await editor.readStatus(binding)).paused).toBe(true)
    await editor.setPaused(binding, status.savedRevision, false)
    expect((await editor.readStatus(binding)).paused).toBe(false)
    const id = await editor.syncNow(binding, status.savedRevision)
    expect((await editor.readStatus(binding)).check).toMatchObject({ id, phase: "finished" })
    stop()
    expect((await createCloudDevPort("walkthrough").read()).identity).toBeNull()
  })
})

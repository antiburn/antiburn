import { afterEach, describe, expect, it, vi } from "vitest"
import { cloudDevScenarios, createCloudDevPort } from "./cloudDevPort"
describe("Cloud Dev simulation", () => {
  afterEach(() => vi.useRealTimers())
  it("loads every menu scenario without selecting local folders", async () => {
    vi.useFakeTimers()
    for (const scenario of cloudDevScenarios) {
      const port = createCloudDevPort(scenario)
      const value = await port.read()
      expect(value.draft.folders.every((folder) => folder.path.startsWith("/Example/"))).toBe(
        true,
      )
      const binding = { accountId: "cloud-dev-account", destinationId: "cloud-dev-personal" }
      if (scenario === "folders-retry-empty")
        await expect(port.ongoing!.groups(binding, null)).rejects.toThrow(
          "Example folder check failed",
        )
      const pending = port.ongoing!.groups(binding, null)
      await vi.runAllTimersAsync()
      const projects = await pending
      expect(
        projects.groups.every((group) =>
          group.folderPaths.every((path) => path.startsWith("/Example/")),
        ),
      ).toBe(true)
      if (scenario.startsWith("complete-"))
        expect((await port.localTools.read()).phase).toBe(scenario.slice(9))
    }
  })
  it.each([
    ["invitation-check", { kind: "list", listing: { state: "check_required" } }],
    ["invitation-check-waiting", { kind: "attempt", state: "waiting", join: false }],
    ["invitation-verify", { kind: "list", listing: { state: "checked" } }],
    ["invitation-waiting", { kind: "attempt", state: "waiting" }],
    ["invitation-join", { kind: "attempt", state: "ready" }],
    ["invitation-joined", { kind: "attempt", state: "joined" }],
  ] as const)("opens %s directly on Signed In", async (scenario, expected) => {
    const port = createCloudDevPort(scenario)
    expect(await port.read()).toMatchObject({
      status: "signed_in",
      invitationEnabled: true,
      draft: { screen: "identity" },
    })
    expect(await port.invitations("cloud-dev-account", { action: "list" })).toMatchObject(
      expected,
    )
  })

  it("simulates invitation acceptance only after an explicit join and resets on reopening", async () => {
    const port = createCloudDevPort("invitation-verify")
    const account = "cloud-dev-account"
    const binding = { accountId: account, destinationId: "cloud-dev-personal" }
    const listing = await port.invitations(account, { action: "list" })
    expect(listing).toMatchObject({
      kind: "list",
      listing: {
        invitations: [{ id: "cloud-dev-invite", workspace_name: "Acme Engineering" }],
      },
    })
    const start = { action: "start", invitation_id: "cloud-dev-invite" } as const
    expect(await port.invitations(account, start)).toMatchObject({ state: "waiting" })
    const id = "cloud-dev-invitation-attempt"
    const finish = { action: "finish", id } as const
    await expect(port.invitations(account, finish)).rejects.toThrow()
    expect(await port.invitations(account, { action: "status", id })).toMatchObject({
      state: "ready",
    })
    expect(await port.workspaces!(binding)).toHaveLength(1)
    expect(await port.invitations(account, finish)).toMatchObject({ state: "joined" })
    expect(await port.workspaces!(binding)).toEqual([
      expect.objectContaining({ kind: "personal" }),
      expect.objectContaining({ kind: "team", name: "Acme Engineering" }),
    ])
    expect(
      await createCloudDevPort("invitation-verify").invitations(account, { action: "list" }),
    ).toEqual(listing)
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
  it("reports simulated Team consent under the requested Team and keeps Personal unapproved", async () => {
    vi.useFakeTimers()
    const port = createCloudDevPort("folders")
    const accountId = "cloud-dev-account"
    const destinationId = "cloud-dev-team"
    const personalId = "cloud-dev-personal"
    const sync = port.ongoing!
    const { groups, sourceRoots } = await sync.groups(
      { accountId, destinationId: personalId },
      null,
    )
    const studio = groups.find(({ id }) => id === "cloud-dev-Studio")!
    const observed = vi.fn()
    const stop = await sync.watch(observed)
    const pending = sync.enable({
      accountId,
      destinationId,
      version: "desktop-project-sync-v1",
      selectedSources: sourceRoots.filter(({ path }) => path === "/Example/Sources/Studio"),
      projects: studio.projects,
      projectChoices: { [studio.id]: true },
      fullContent: true,
      ongoing: true,
      attachments: false,
    })
    await vi.advanceTimersByTimeAsync(2_500)
    await expect(pending).resolves.toMatchObject({ destinationId, projects: studio.projects })
    await vi.runAllTimersAsync()
    expect(observed.mock.calls.map(([status]) => status.destinationId)).toEqual([
      destinationId,
      destinationId,
      destinationId,
    ])
    expect(await sync.status()).toMatchObject({
      destinationId: personalId,
      consentVersion: null,
      projects: [],
      teamStatuses: [{ destinationId, projects: studio.projects }],
    })
    stop()
  })

  it("simulates auth, progress, cancellation and recovery without persistence", async () => {
    vi.useFakeTimers()
    const port = createCloudDevPort("walkthrough")
    const stop = await port.watch(() => {})
    await port.begin()
    await vi.advanceTimersByTimeAsync(1800)
    expect((await port.read()).identity?.login).toBe("example")
    const groups = await port.ongoing!.groups(
      { accountId: "cloud-dev-account", destinationId: "cloud-dev-personal" },
      null,
    )
    await port.ongoing!.enable({
      version: "desktop-project-sync-v1",
      accountId: "cloud-dev-account",
      destinationId: "cloud-dev-personal",
      fullContent: true,
      attachments: false,
      ongoing: true,
      selectedSources: groups.sourceRoots,
      projects: groups.groups.flatMap((group) => group.projects),
      projectChoices: Object.fromEntries(groups.groups.map((group) => [group.id, true])),
    })
    await vi.advanceTimersByTimeAsync(1500)
    expect((await port.ongoing!.status())?.status).toBe("syncing")
    await port.ongoing!.setEnabled(false)
    await vi.runAllTimersAsync()
    expect((await port.ongoing!.status())?.status).toBe("paused")
    await port.ongoing!.setEnabled(true)
    await vi.runAllTimersAsync()
    expect((await port.ongoing!.status())?.status).toBe("syncing")
    stop()
    expect((await createCloudDevPort("walkthrough").read()).identity).toBeNull()
  })
})

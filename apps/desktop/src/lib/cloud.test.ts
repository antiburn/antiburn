import { beforeEach, expect, it, vi } from "vitest"
import { desktopCloudPort, emptyCloudSnapshot } from "./cloud"
import type { AppInfo, LocalToolsStatus } from "./ipcPayloads"

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  hasShell: vi.fn(() => true),
  currentWindow: vi.fn(() => ({ label: "onboarding" })),
  appInfo: vi.fn(async (): Promise<Pick<AppInfo, "cloudEnabled" | "homeDirectory">> => ({
    cloudEnabled: true,
  })),
  listen: vi.fn(async (_event: string, _listener: (event: { payload: unknown }) => void) =>
    vi.fn(),
  ),
}))
vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }))
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: mocks.currentWindow }))
vi.mock("./ipc", () => ({ hasShell: mocks.hasShell, appInfo: mocks.appInfo }))
vi.mock("./tauriEvents", () => ({ listen: mocks.listen }))

beforeEach(() => {
  vi.clearAllMocks()
  mocks.hasShell.mockReturnValue(true)
  mocks.appInfo.mockResolvedValue({ cloudEnabled: true })
  mocks.invoke.mockResolvedValue({ status: "unavailable" })
})

it.each(["onboarding", "settings"])(
  "reads local tools and listens only for %s",
  async (label) => {
    mocks.currentWindow.mockReturnValue({ label })
    const status: LocalToolsStatus = {
      revision: 3,
      phase: "failed",
      cliInstalled: true,
      cliTested: true,
      skillInstalled: false,
      terminal: { command: "antiburn-dev", availability: "path_unverified" },
      reason: "ownership_conflict",
    }
    mocks.appInfo.mockResolvedValue({ cloudEnabled: false })
    mocks.invoke.mockResolvedValue(status)
    expect(await desktopCloudPort.localTools.read()).toEqual(status)
    expect(mocks.invoke).toHaveBeenCalledExactlyOnceWith("get_local_tools_status")
    const listener = vi.fn()
    const stop = await desktopCloudPort.localTools.watch(listener)
    expect(mocks.listen).toHaveBeenCalledWith("local-tools:changed", expect.any(Function), {
      target: label,
    })
    mocks.listen.mock.calls[0]![1]({ payload: status })
    expect(listener).toHaveBeenCalledExactlyOnceWith(status)
    stop()
  },
)

it("does not read or observe desktop tools in a browser preview", async () => {
  mocks.hasShell.mockReturnValue(false)
  expect(await desktopCloudPort.localTools.read()).toMatchObject({
    phase: "unavailable",
    cliInstalled: false,
    cliTested: false,
    skillInstalled: false,
    terminal: null,
  })
  const stop = await desktopCloudPort.localTools.watch(vi.fn())
  stop()
  expect(mocks.invoke).not.toHaveBeenCalled()
  expect(mocks.listen).not.toHaveBeenCalled()
})

it("opens the dashboard without passing a URL or account proof", async () => {
  await desktopCloudPort.openDashboard?.()
  expect(mocks.invoke).toHaveBeenCalledExactlyOnceWith("cloud_open_dashboard")
})

it("saves the onboarding screen with the exact grant", async () => {
  const binding = { accountId: "synthetic-account", destinationId: "synthetic-personal" }
  const value = { screen: "folders" as const }
  const expectedGrant = { grantId: "synthetic-grant", grantExpiresAt: 10_000 }
  await desktopCloudPort.save(value, binding, expectedGrant)
  expect(mocks.invoke).toHaveBeenLastCalledWith("cloud_save_draft", {
    value,
    binding,
    expectedGrant,
  })
  const back = { ...value, screen: "identity" as const }
  await desktopCloudPort.save(back, binding, expectedGrant)
  expect(mocks.invoke).toHaveBeenLastCalledWith("cloud_save_draft", {
    value: back,
    binding,
    expectedGrant,
  })
})

it("passes an access update only when starting a scoped reapproval", async () => {
  await desktopCloudPort.begin()
  expect(mocks.invoke).toHaveBeenLastCalledWith("cloud_begin")
  await desktopCloudPort.begin("required")
  expect(mocks.invoke).toHaveBeenLastCalledWith("cloud_begin", {
    accessUpdate: "required",
  })
})

it("uses the exact folder commands and passes the grant binding to every operation", async () => {
  const binding = {
    accountId: "synthetic-account",
    destinationId: "synthetic-personal",
    grantId: "synthetic-grant",
    grantExpiresAt: 10_000,
  }
  const confirmation = {
    mode: "settings",
    expectedRevision: "1:reviewed",
    selection: { roots: [], reviewedIds: [] },
    assignments: [],
    approveFolderIds: [],
  } as const
  const folderSync = desktopCloudPort.folderSync!
  await folderSync.watch(vi.fn())
  await folderSync.watchStatus(vi.fn())
  await folderSync.read(binding, true)
  await folderSync.refreshWorkspaces(binding)
  await folderSync.readStatus(binding)
  await folderSync.inspect(binding, "/Example/Studio")
  await folderSync.requestAccess(binding, "studio")
  await folderSync.save(binding, confirmation)
  await folderSync.setPaused(binding, 1, true)
  await folderSync.syncNow(binding, 1)
  expect(mocks.listen).toHaveBeenNthCalledWith(
    1,
    "cloud:folder-sync-changed",
    expect.any(Function),
  )
  expect(mocks.listen).toHaveBeenNthCalledWith(
    2,
    "cloud:folder-sync-status-changed",
    expect.any(Function),
  )
  expect(mocks.invoke.mock.calls).toEqual([
    ["cloud_folder_sync_read", { binding, refresh: true }],
    ["cloud_folder_sync_refresh_workspaces", { binding }],
    ["cloud_folder_sync_status", { binding }],
    ["cloud_folder_sync_inspect", { binding, path: "/Example/Studio" }],
    ["cloud_folder_sync_request_access", { binding, folderId: "studio" }],
    ["cloud_folder_sync_save", { binding, confirmation }],
    ["cloud_folder_sync_set_paused", { binding, revision: 1, paused: true }],
    ["cloud_folder_sync_now", { binding, revision: 1 }],
  ])
})

it.each(["browser", "ordinary build"])(
  "does not invoke capture or dashboard commands in %s",
  async (build) => {
    if (build === "browser") mocks.hasShell.mockReturnValue(false)
    else mocks.appInfo.mockResolvedValue({ cloudEnabled: false })
    expect(await desktopCloudPort.read()).toEqual(emptyCloudSnapshot)
    await expect(
      desktopCloudPort.folderSync!.read({
        accountId: "synthetic-account",
        destinationId: "synthetic-personal",
        grantId: "synthetic-grant",
        grantExpiresAt: 10_000,
      }),
    ).rejects.toThrow("Cloud is unavailable")
    await expect(desktopCloudPort.openDashboard?.()).rejects.toThrow("Cloud is unavailable.")
    expect(mocks.invoke).not.toHaveBeenCalled()
  },
)

import { beforeEach, describe, expect, it, vi } from "vitest"

import { listScanRoots, listSessionFolders, type RepositoryItemPayload } from "./ipc"

const { invoke, isTauri } = vi.hoisted(() => ({ invoke: vi.fn(), isTauri: vi.fn() }))

vi.mock("@tauri-apps/api/core", () => ({ invoke, isTauri }))

const folder: RepositoryItemPayload = {
  key: "studio",
  repoName: "Studio",
  fullName: "example/Studio",
  status: "not_cloned",
  repoRoot: null,
  suspectedPath: "/Example/Studio",
  worktreeCount: 0,
  sessionCount: 0,
  wslDistro: null,
  enabled: false,
  isRepository: true,
}

const root = { path: "/Example/Projects", enabled: false }

beforeEach(() => {
  invoke.mockReset()
  isTauri.mockReturnValue(true)
})

describe.each([
  ["list_session_folders", listSessionFolders, "Could not read session folders."],
  ["list_scan_roots", listScanRoots, "Could not read scan roots."],
] as const)("%s", (command, read, error) => {
  it.each([[null], [undefined], [{}], [[null]]])(
    "rejects a malformed reply: %j",
    async (payload) => {
      invoke.mockResolvedValue(payload)
      await expect(read()).rejects.toThrow(error)
      expect(invoke).toHaveBeenCalledWith(command)
    },
  )

  it("accepts an empty list", async () => {
    invoke.mockResolvedValue([])
    await expect(read()).resolves.toEqual([])
  })

  it("returns an empty list without invoking the shell in a browser", async () => {
    isTauri.mockReturnValue(false)
    await expect(read()).resolves.toEqual([])
    expect(invoke).not.toHaveBeenCalled()
  })
})

it("preserves valid native folder and scan root entries", async () => {
  invoke.mockResolvedValueOnce([folder]).mockResolvedValueOnce([root])
  await expect(listSessionFolders()).resolves.toEqual([folder])
  await expect(listScanRoots()).resolves.toEqual([root])
})

it("rejects a folder with a non-string path even when the rest of the list is valid", async () => {
  invoke.mockResolvedValue([folder, { ...folder, repoRoot: {} }])
  await expect(listSessionFolders()).rejects.toThrow("Could not read session folders.")
})

it("rejects a scan root without a path", async () => {
  invoke.mockResolvedValue([root, { enabled: true }])
  await expect(listScanRoots()).rejects.toThrow("Could not read scan roots.")
})

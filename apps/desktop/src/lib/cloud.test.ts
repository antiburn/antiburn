import { beforeEach, expect, it, vi } from "vitest"
import {
  cloudProjectSelectionKey,
  cloudProjectChoices,
  cloudDisplayPath,
  cloudFolderLocalOnlyReason,
  cloudUncapturedAgents,
  mergeCloudProjectGroups,
  cloudGroupHasDecision,
  cloudSavedChoices,
  cloudStagedChoices,
  cloudGroupSelected,
  cloudGroupTarget,
  selectedCloudProjectPaths,
  desktopCloudPort,
  type CloudProjectGroup,
  type DesktopCloudProjectGroup,
} from "./cloud"
import type { AppInfo, LocalToolsStatus } from "./ipcPayloads"

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  hasShell: vi.fn(() => true),
  appInfo: vi.fn(async (): Promise<Pick<AppInfo, "cloudEnabled" | "homeDirectory">> => ({
    cloudEnabled: true,
  })),
  listen: vi.fn(async (_event: string, _listener: (event: { payload: unknown }) => void) =>
    vi.fn(),
  ),
}))
vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }))
vi.mock("./ipc", () => ({ hasShell: mocks.hasShell, appInfo: mocks.appInfo }))
vi.mock("./tauriEvents", () => ({ listen: mocks.listen }))

beforeEach(() => {
  vi.clearAllMocks()
  mocks.hasShell.mockReturnValue(true)
  mocks.appInfo.mockResolvedValue({ cloudEnabled: true })
  mocks.invoke.mockResolvedValue({ status: "unavailable" })
})

it.each([
  ["/Users/avery/dev/Studio", "/Users/avery", "~/dev/Studio"],
  ["/Users/avery", "/Users/avery/", "~"],
  ["/Users/avery-other/dev/Studio", "/Users/avery", "/Users/avery-other/dev/Studio"],
  ["/Users/jordan/dev/Studio", "/Users/avery", "/Users/jordan/dev/Studio"],
  ["/Users/avery/dev/Studio", null, "/Users/avery/dev/Studio"],
  ["C:\\Users\\Avery\\dev\\Studio", "C:\\Users\\Avery\\", "~\\dev\\Studio"],
])("abbreviates only the current proved home in %s", (path, home, expected) => {
  expect(cloudDisplayPath(path, home)).toBe(expected)
})

it("reads the display home from the shared desktop AppInfo contract", async () => {
  expect(await desktopCloudPort.displayHome?.()).toBeNull()
  mocks.appInfo.mockResolvedValue({
    cloudEnabled: true,
    homeDirectory: "/Users/avery",
  })
  expect(await desktopCloudPort.displayHome?.()).toBe("/Users/avery")
  mocks.hasShell.mockReturnValue(false)
  expect(await desktopCloudPort.displayHome?.()).toBeNull()
})

it("reads and observes local tools without using vendor integration status", async () => {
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
  expect(mocks.listen).toHaveBeenCalledWith("local-tools:changed", expect.any(Function))
  mocks.listen.mock.calls[0]![1]({ payload: status })
  expect(listener).toHaveBeenCalledExactlyOnceWith(status)
  stop()
})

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

it("sends the exact grant only for the folder continuation draft", async () => {
  const binding = { accountId: "synthetic-account", destinationId: "synthetic-personal" }
  const value = { screen: "folders" as const, folders: [] }
  const expectedGrant = { grantId: "synthetic-grant", grantExpiresAt: 10_000 }
  await desktopCloudPort.save(value, binding, false, expectedGrant)
  expect(mocks.invoke).toHaveBeenLastCalledWith("cloud_save_draft", {
    value,
    binding,
    foldersEdited: false,
    expectedGrant,
  })
  const back = { ...value, screen: "identity" as const }
  await desktopCloudPort.save(back, binding, false)
  expect(mocks.invoke).toHaveBeenLastCalledWith("cloud_save_draft", {
    value: back,
    binding,
    foldersEdited: false,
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

it.each(["browser", "ordinary build"])(
  "does not invoke capture or dashboard commands in %s",
  async (build) => {
    if (build === "browser") mocks.hasShell.mockReturnValue(false)
    else mocks.appInfo.mockResolvedValue({ cloudEnabled: false })
    expect(await desktopCloudPort.ongoing.status()).toBeNull()
    await expect(desktopCloudPort.ongoing.setEnabled(true)).rejects.toThrow(
      "Cloud is unavailable",
    )
    await expect(
      desktopCloudPort.ongoing.groups(
        {
          accountId: "synthetic-account",
          destinationId: "synthetic-personal",
        },
        null,
      ),
    ).resolves.toMatchObject({
      groups: [],
    })
    await expect(desktopCloudPort.openDashboard?.()).rejects.toThrow("Cloud is unavailable.")
    expect(mocks.invoke).not.toHaveBeenCalled()
  },
)

const projects: readonly CloudProjectGroup[] = [
  {
    id: "studio",
    name: "Studio",
    path: "/Example/Studio",
    memberPaths: ["/Example/Studio", "/Example/worktrees/studio-fix"],
    sessionCount: 8,
    worktreeCount: 1,
  },
  {
    id: "website",
    name: "Website",
    path: "/Example/Website",
    memberPaths: ["/Example/Website"],
    sessionCount: 3,
    worktreeCount: 0,
  },
]

it("caps merged repository paths in page order and keeps verified selection anchors", () => {
  const path = "/Example/Studio"
  const firstAnchor = {
    sourceKind: "codex_jsonl" as const,
    sourcePath: "/Example/codex/sessions",
    projectPath: path,
  }
  const firstPaths = Array.from({ length: 511 }, (_, index) => `/worktrees/studio-${index}`)
  const firstPage: DesktopCloudProjectGroup = {
    id: "studio",
    environment: "native",
    path,
    label: "Studio",
    folderPaths: [...firstPaths, path],
    worktreeCount: 511,
    repositoryWide: true,
    agents: ["codex"],
    sessionCount: 1,
    captureSessionCount: 1,
    captureSupported: true,
    groupingComplete: true,
    projects: [firstAnchor],
  }
  const laterAnchor = {
    ...firstAnchor,
    sourcePath: "/Example/other-codex/sessions",
    projectPath: "/elsewhere/studio",
  }
  const unverifiedAnchor = {
    ...firstAnchor,
    sourcePath: "/Example/unverified-codex/sessions",
    projectPath: "/ignored/studio",
  }
  const laterPage = {
    ...firstPage,
    path: laterAnchor.projectPath,
    folderPaths: [
      ...firstPaths.slice(0, 510),
      "/worktrees/studio-later",
      laterAnchor.projectPath,
    ],
    projects: [laterAnchor, unverifiedAnchor],
  }

  const [merged] = mergeCloudProjectGroups([firstPage], [laterPage])

  expect(merged?.path).toBe(path)
  expect(merged?.folderPaths).toEqual([
    ...firstPaths.slice(0, 510),
    path,
    laterAnchor.projectPath,
  ])
  expect(merged?.projects).toEqual([firstAnchor, laterAnchor, unverifiedAnchor])
})

const allSelected = { studio: true, website: true }

it("leaves undecided project groups out of the selected paths", () => {
  expect(selectedCloudProjectPaths(projects, {})).toEqual([])
  expect(cloudGroupSelected({}, "unknown-group")).toBe(false)
  expect(cloudGroupSelected({}, "constructor")).toBe(false)
  expect(cloudGroupSelected({ studio: true }, "studio")).toBe(true)
})

it("reads a saved destination only from the group's own key", () => {
  expect(cloudGroupTarget({}, "constructor")).toBeUndefined()
  expect(cloudGroupTarget(undefined, "studio")).toBeUndefined()
  expect(cloudGroupTarget({ studio: "ws-team" }, "studio")).toBe("ws-team")
})

it("selects chosen project groups in memory without saving or granting consent", () => {
  const choices = Object.freeze({ ...allSelected })
  expect(selectedCloudProjectPaths(projects, choices)).toEqual([
    "/Example/Studio",
    "/Example/Website",
    "/Example/worktrees/studio-fix",
  ])
  expect(choices).toEqual(allSelected)
  expect(mocks.invoke).not.toHaveBeenCalled()
})

it("excludes a whole project and its worktrees after an explicit local opt-out", () => {
  expect(selectedCloudProjectPaths(projects, { ...allSelected, studio: false })).toEqual([
    "/Example/Website",
  ])
})

it("keeps a confirmed group exclusion ahead of defaults until it is explicitly selected", () => {
  const saved = { studio: false }
  expect(cloudProjectChoices(projects, saved, {}).studio).toBe(false)
  expect(cloudProjectChoices(projects, saved, { studio: true }).studio).toBe(true)
})

it("leaves undecided groups off and keeps saved choices", () => {
  expect(cloudProjectChoices(projects, {}, {})).toEqual({ website: false, studio: false })
  expect(cloudProjectChoices(projects, { website: true }, {}).website).toBe(true)
})

it("ignores an old group ID for selection and keeps the current choice", () => {
  const updated = projects.map((project) => ({ ...project, legacyOptOutId: "old-id" }))
  // Undecided groups stay off, so an old opt-in does not select the group.
  expect(cloudProjectChoices(updated, { "old-id": true }, {})).toEqual({
    website: false,
    studio: false,
  })
  expect(cloudProjectChoices(updated, { "old-id": false, studio: true }, {}).studio).toBe(true)
})

it("reads only an opt-out under the group's older ID", () => {
  const legacy = { id: "studio", legacyOptOutId: "old-id" }
  expect(cloudGroupHasDecision(legacy, {}, { "old-id": false })).toBe(true)
  expect(cloudGroupHasDecision(legacy, { "old-id": true })).toBe(false)
  expect(cloudGroupHasDecision({ id: "studio" }, { "old-id": false })).toBe(false)
})

it("counts a group as decided when any choice set records it", () => {
  expect(cloudGroupHasDecision({ id: "studio" }, { studio: false }, {})).toBe(true)
  expect(cloudGroupHasDecision({ id: "studio" }, {}, { studio: true })).toBe(true)
  expect(cloudGroupHasDecision({ id: "studio" }, {}, { website: true })).toBe(false)
  expect(cloudGroupHasDecision({ id: "constructor" }, {})).toBe(false)
})

it("keeps saved choices, saves a staged off as an opt-out, and drops an opt-in sent elsewhere", () => {
  const saved = { studio: true, website: false, docs: true, notes: true, api: true }
  const savedPersonal = { constructor: true }
  const targets: Record<string, string> = { docs: "team" }
  const staged = {
    // Studio goes to the default destination, notes is turned off, and api has no staged
    // choice. Docs and api keep their saved opt-ins, and notes becomes an opt-out.
    // "constructor" must not read an Object prototype key as a target.
    ...cloudStagedChoices(
      { studio: true, docs: true, notes: false, website: true, constructor: true },
      targets,
      "personal",
    ),
  }
  expect(staged.destinationFor("constructor")).toBe("personal")
  expect(cloudSavedChoices(saved, "team")).toEqual(saved)
  expect(cloudSavedChoices(saved, "team", staged)).toEqual({
    website: false,
    docs: true,
    notes: false,
    api: true,
  })
  expect(cloudSavedChoices(savedPersonal, "personal", staged)).toEqual(savedPersonal)
  expect(cloudSavedChoices(undefined, "team", staged)).toEqual({})
})

it("freezes only current member paths and requires a new key for an external worktree", () => {
  const selected = selectedCloudProjectPaths(projects, allSelected)
  const key = cloudProjectSelectionKey(projects, allSelected)
  const expanded = projects.map((project) =>
    project.id === "studio"
      ? {
          ...project,
          memberPaths: [...project.memberPaths, "/Example/external/studio-review"],
          worktreeCount: 2,
        }
      : project,
  )
  expect(selected).not.toContain("/Example/external/studio-review")
  expect(cloudProjectSelectionKey(expanded, allSelected)).not.toBe(key)
  expect(selectedCloudProjectPaths(expanded, allSelected)).toContain(
    "/Example/external/studio-review",
  )
})

it("keeps confirmation keys stable when counts or display order change", () => {
  const reordered = projects
    .map((project) => ({
      ...project,
      sessionCount: 20,
      memberPaths: [...project.memberPaths].reverse(),
    }))
    .reverse()
  expect(cloudProjectSelectionKey(reordered, allSelected)).toBe(
    cloudProjectSelectionKey(projects, allSelected),
  )
})

it("includes multiple source-owned CWD paths without inferring files or sibling folders", () => {
  const group: CloudProjectGroup = {
    ...projects[0]!,
    memberPaths: ["/Example/Studio", "/Example/Studio/packages/web"],
  }
  const studio = { [group.id]: true }
  const before = cloudProjectSelectionKey([group], studio)
  const changedCwd = {
    ...group,
    memberPaths: [...group.memberPaths, "/Example/another-cwd"],
  }
  expect(selectedCloudProjectPaths([changedCwd], studio)).toEqual([
    "/Example/Studio",
    "/Example/Studio/packages/web",
    "/Example/another-cwd",
  ])
  expect(cloudProjectSelectionKey([changedCwd], studio)).not.toBe(before)
  expect(selectedCloudProjectPaths([{ ...group, memberPaths: [] }], studio)).toEqual([])
})

it("uses one agent rule for can't-sync reasons and the Antigravity line", () => {
  const folder = (indexedAgents: string[]): CloudProjectGroup => ({
    id: "app",
    name: "app",
    path: "/code/app",
    memberPaths: ["/code/app"],
    sessionCount: 1,
    worktreeCount: 0,
    groupingComplete: true,
    captureSupported: false,
    indexedAgents,
  })
  expect(cloudUncapturedAgents(folder(["gemini"]))).toEqual(["gemini"])
  expect(cloudUncapturedAgents(folder(["gemini", "claude-code"]))).toBeUndefined()
  expect(cloudUncapturedAgents(folder([]))).toBeUndefined()
  expect(cloudFolderLocalOnlyReason(folder(["antigravity"]))).toMatch(/Antigravity/)
  expect(cloudFolderLocalOnlyReason(folder(["antigravity", "claude-code"]))).toBeUndefined()
  // The current folder list keeps the Antigravity line for a WSL folder.
  expect(
    cloudFolderLocalOnlyReason({ ...folder(["antigravity"]), environment: "wsl:ubuntu" }),
  ).toMatch(/Antigravity/)
})

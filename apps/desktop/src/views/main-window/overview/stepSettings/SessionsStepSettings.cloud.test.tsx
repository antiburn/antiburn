import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react"
import { confirm } from "@tauri-apps/plugin-dialog"
import { beforeEach, expect, it, vi } from "vitest"
import { emptyCloudSnapshot, type CloudOngoingStatus } from "../../../../lib/cloud"
import { DEFAULT_SETTINGS, type RepositoryItemPayload } from "../../../../lib/ipc"
import { CloudSession } from "../../../../onboarding/CloudSession"
import {
  cloudProjectFixture,
  ongoingStatus,
  projectGroup,
  localToolsStatus,
} from "../../../../onboarding/__tests__/cloudProjectFixtures"
import { SessionsStepSettings } from "./SessionsStepSettings"

const invoke = vi.hoisted(() => vi.fn())
const uploadLabel = "Upload sessions to Antiburn Cloud"
const studioLabel = "Sync destination for Studio: /Example/Studio"
const personalBinding = { accountId: "synthetic-account", destinationId: "synthetic-personal" }
const localStudio: RepositoryItemPayload = {
  key: "local-studio",
  repoName: "Studio",
  fullName: "example/Studio",
  status: "accessible",
  repoRoot: "/Example/Studio",
  suspectedPath: null,
  worktreeCount: 0,
  sessionCount: 3,
  wslDistro: null,
  enabled: true,
}
vi.mock("@tauri-apps/api/core", () => ({ invoke, isTauri: () => true }))
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }))
vi.mock("@tauri-apps/plugin-dialog", () => ({ confirm: vi.fn(), open: vi.fn() }))

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((finish) => {
    resolve = finish
  })
  return { promise, resolve }
}

function mockCloud(
  consented: boolean,
  legacyPreference: boolean,
  statusPatch: Partial<CloudOngoingStatus> = {},
  currentTeamRevision?: string,
  groups = [projectGroup()],
  localFolders: RepositoryItemPayload[] = [],
) {
  let status = ongoingStatus({
    deviceUploadEnabled: true,
    ...(consented
      ? {
          status: "ready",
          consentVersion: "desktop-project-sync-v1",
          projects: projectGroup().projects,
          projectChoices: { studio: true },
        }
      : {}),
    ...statusPatch,
  })
  invoke.mockImplementation(
    async (
      command: string,
      args?: {
        enabled?: boolean
        key?: string
        binding?: { accountId: string; destinationId: string }
        expectedPolicyRevision?: string
        confirmation?: {
          accountId: string
          destinationId: string
          expectedPolicyRevision: string
          folderPaths: string[]
        }
      },
    ) => {
      switch (command) {
        case "app_info":
          return {
            appVersion: "0.1.0",
            cloudEnabled: true,
            indexedSessions: 0,
            databaseBytes: 0,
          }
        case "get_settings":
          return {
            ...DEFAULT_SETTINGS,
            cloudUploadEnabled: legacyPreference,
            includeNonRepoFolders: false,
          }
        case "cloud_status":
          return {
            ...emptyCloudSnapshot,
            authEnabled: true,
            captureEnabled: true,
            syncEnabled: consented,
            status: "signed_in",
            identity: { id: "synthetic-account", login: "Example" },
            destination: { id: "synthetic-personal", name: "Personal", kind: "personal" },
          }
        case "get_local_tools_status":
          return localToolsStatus()
        case "cloud_sync_status":
          return status
        case "cloud_workspaces":
          return [
            { id: "synthetic-personal", kind: "personal", name: "Personal" },
            ...(status.teamStatuses?.map((team) => ({
              id: team.destinationId,
              kind: "team",
              name: team.workspaceName,
            })) ?? []),
          ]
        case "cloud_project_groups":
          return {
            groups,
            sourceRoots: [
              { sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" },
            ],
            nextCursor: null,
            partial: false,
          }
        case "cloud_set_sync_enabled": {
          const enabled = args?.enabled
          if (enabled === undefined) throw new Error("Expected a device upload setting")
          if (
            enabled &&
            (args?.binding?.accountId !== personalBinding.accountId ||
              args?.binding?.destinationId !== personalBinding.destinationId)
          )
            throw new Error("Expected the Personal account binding to resume uploads")
          status = { ...status, deviceUploadEnabled: enabled }
          return status
        }
        case "cloud_reapprove_team_sync": {
          const confirmation = args?.confirmation
          const teams = status.teamStatuses ?? []
          const team = teams.find((item) => item.destinationId === confirmation?.destinationId)
          if (
            !team ||
            confirmation?.expectedPolicyRevision !==
              (currentTeamRevision ?? team.policyRevision)
          )
            throw new Error("Synthetic policy revision changed.")
          const saved = {
            ...team,
            status: "ready" as const,
            storageKnown: true,
            folderConfirmationRequired: false,
            policyRevision: "renewed-policy",
          }
          status = {
            ...status,
            teamStatuses: teams.map((item) => (item === team ? saved : item)),
          }
          return saved
        }
        case "cloud_backfill_sync":
          return (
            status.teamStatuses?.find(
              (team) => team.destinationId === args?.binding?.destinationId,
            ) ?? status
          )
        case "cloud_retry_sync": {
          const teams = status.teamStatuses ?? []
          const team = teams.find((item) => item.destinationId === args?.binding?.destinationId)
          if (team) {
            if (args?.expectedPolicyRevision !== (currentTeamRevision ?? team.policyRevision))
              throw new Error(
                "Cloud folder choices changed. Reload before retrying saved work.",
              )
            const retried = { ...team, status: "ready" as const, retryAvailable: false }
            status = {
              ...status,
              teamStatuses: teams.map((item) => (item === team ? retried : item)),
            }
            return retried
          }
          status = { ...status, status: "ready", paused: false }
          return status
        }
        case "get_scan_status":
          return {
            running: false,
            completedAgents: 0,
            totalAgents: 0,
            sessions: 0,
            finishedAt: null,
            cancelled: false,
            error: null,
            agents: [],
          }
        case "get_folder_permissions":
          return { supported: false, deferred: [], granted: [] }
        case "set_repository_enabled":
          localFolders = localFolders.map((folder) =>
            folder.key === args?.key ? { ...folder, enabled: !!args.enabled } : folder,
          )
          return null
        case "list_session_folders":
          return localFolders
        case "list_scan_roots":
        case "list_repositories":
        case "refresh_repositories":
        case "get_agent_integrations":
          return []
        default:
          return null
      }
    },
  )
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(confirm).mockReset()
})

it("shows placeholders instead of upload controls while checking Cloud availability", async () => {
  mockCloud(true, false)
  const invokeCloud = invoke.getMockImplementation()!
  let finishCloudRead!: () => void
  invoke.mockImplementation((...args) => {
    if (args[0] !== "cloud_status") return invokeCloud(...args)
    return new Promise((resolve) => {
      finishCloudRead = () => resolve(invokeCloud(...args))
    })
  })
  render(<SessionsStepSettings />)
  expect(await screen.findByText("Loading Cloud settings…")).toBeVisible()
  expect(screen.queryByRole("switch", { name: uploadLabel })).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Choose folders" })).not.toBeInTheDocument()

  await act(async () => finishCloudRead())
  expect(await screen.findByRole("switch", { name: uploadLabel })).toBeChecked()
})

it("focuses the first folder with an upload choice without saving or enabling uploads", async () => {
  mockCloud(false, true, {}, undefined, [
    projectGroup({
      id: "inaccessible",
      label: "Inaccessible",
      path: "/Example/Inaccessible",
      folderPaths: [],
      projects: [],
      captureSupported: false,
      groupingComplete: false,
    }),
    projectGroup({
      id: "local-only",
      label: "Local only",
      path: "/Example/Local",
      folderPaths: ["/Example/Local"],
      projects: [],
      captureSupported: false,
    }),
    projectGroup(),
    projectGroup({
      id: "website",
      label: "Website",
      path: "/Example/Website",
      folderPaths: ["/Example/Website"],
      projects: [
        {
          sourceKind: "claude_jsonl",
          sourcePath: "/Example/claude/projects/studio",
          projectPath: "/Example/Website",
        },
      ],
    }),
  ])
  render(<SessionsStepSettings />)
  const folder = await screen.findByRole("combobox", { name: studioLabel })
  const folders = within(screen.getByRole("group", { name: "Session folders" }))
  expect(folders.queryByText("Inaccessible")).not.toBeInTheDocument()
  expect(folders.queryByText("/Example/Inaccessible")).not.toBeInTheDocument()
  expect(folders.queryByText("Local only")).not.toBeInTheDocument()
  expect(folders.getAllByRole("combobox")).toEqual([
    folder,
    folders.getByRole("combobox", { name: "Sync destination for Website: /Example/Website" }),
  ])
  expect(screen.queryByRole("switch", { name: uploadLabel })).not.toBeInTheDocument()
  expect(screen.getByText("Uploads have not started on this device.")).toBeVisible()
  expect(screen.queryByRole("checkbox")).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Choose folders" })).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Start syncing" })).not.toBeInTheDocument()
  expect(screen.queryByRole("switch", { name: uploadLabel })).not.toBeInTheDocument()
  expect(
    invoke.mock.calls.filter(([command]) =>
      [
        "cloud_enable_sync",
        "cloud_set_sync_enabled",
        "cloud_set_sync_project",
        "set_settings",
      ].includes(command),
    ),
  ).toEqual([])
  expect(screen.getByRole("switch", { name: "Include folders without Git" })).not.toBeChecked()
})

it.each([
  { discoveryStale: true, groupingComplete: true },
  { discoveryStale: false, groupingComplete: false },
])("hides unqualified Cloud-only folders from sync choices", async (qualification) => {
  mockCloud(false, false, {}, undefined, [projectGroup(qualification)])
  render(<SessionsStepSettings />)

  const folders = within(await screen.findByRole("group", { name: "Session folders" }))
  expect(folders.queryByRole("combobox", { name: studioLabel })).not.toBeInTheDocument()
  expect(folders.queryByText("Studio")).not.toBeInTheDocument()
})

it.each(["pause", "scan"])(
  "keeps pause available during manual sync when %s settles first",
  async (first) => {
    const saved = ongoingStatus({
      status: "ready",
      deviceUploadEnabled: true,
      consentVersion: "desktop-project-sync-v1",
      projects: projectGroup().projects,
      projectChoices: { studio: true },
    })
    mockCloud(true, false, saved)
    const invokeCloud = invoke.getMockImplementation()!
    let finishBackfill!: () => void
    let finishPause!: () => void
    invoke.mockImplementation((...args) => {
      const [command, options] = args
      if (command === "cloud_backfill_sync")
        return new Promise((resolve, reject) => {
          finishBackfill = () =>
            first === "pause"
              ? resolve({ ...saved, backfillInProgress: true })
              : reject(new Error("Cloud account changed. Saved work is kept."))
        })
      if (command === "cloud_set_sync_enabled" && options?.enabled === false)
        return new Promise((resolve) => {
          finishPause = () => resolve(invokeCloud(...args))
        })
      return invokeCloud(...args)
    })

    render(<SessionsStepSettings />)
    await screen.findByRole("switch", { name: uploadLabel })
    const sync = await screen.findByRole("button", { name: "Sync now" })
    const upload = () => screen.getByRole("switch", { name: uploadLabel })
    const folder = screen.getByRole("combobox", { name: studioLabel })
    const expectAvailableFolderPicker = () => {
      expect(screen.getByRole("combobox", { name: studioLabel })).toBe(folder)
      expect(folder).toHaveValue(personalBinding.destinationId)
      expect(folder).toBeEnabled()
    }
    fireEvent.click(sync)
    expect(within(sync.closest("footer")!).getByRole("status")).toHaveTextContent(
      /^Starting sync$/,
    )
    expect(screen.getByRole("button", { name: "Syncing" })).toBeDisabled()
    expect(upload()).toBeChecked()
    expect(upload()).toBeEnabled()
    expectAvailableFolderPicker()
    expect(screen.queryByText("Updating…")).not.toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Sign out" })).toBeEnabled()

    const uploadSwitch = upload()
    uploadSwitch.focus()
    fireEvent.click(uploadSwitch)
    expect(invoke).toHaveBeenCalledWith("cloud_set_sync_enabled", { enabled: false })
    const expectPausedSwitch = () => {
      expect(upload()).toBe(uploadSwitch)
      expect(uploadSwitch).not.toBeChecked()
      expect(uploadSwitch).toBeEnabled()
      expect(uploadSwitch).toHaveFocus()
    }
    expectPausedSwitch()
    expect(screen.getByText("Updating uploads…")).toBeVisible()
    const [finishFirst, finishLast] =
      first === "pause" ? [finishPause, finishBackfill] : [finishBackfill, finishPause]
    await act(async () => finishFirst())
    expectPausedSwitch()
    expectAvailableFolderPicker()
    await act(async () => finishLast())

    expect(upload()).not.toBeChecked()
    expect(upload()).toBeEnabled()
    expect(screen.getByRole("combobox", { name: studioLabel })).toBe(folder)
    expect(folder).toHaveValue(personalBinding.destinationId)
    expect(folder).toBeEnabled()
    expect(screen.queryByText("Scanning folders…")).not.toBeInTheDocument()
    expect(screen.queryByText(/Could not start sync/)).not.toBeInTheDocument()
    expect(screen.getByText("Uploads are paused on this device.")).toBeVisible()
  },
)

it("pauses and resumes Team uploads without requiring Personal folders", async () => {
  mockCloud(false, false, {
    teamStatuses: [
      ongoingStatus({
        destinationId: "synthetic-team",
        workspaceName: "Example Team",
        consentVersion: "desktop-project-sync-v1",
        projects: projectGroup().projects,
        status: "ready",
      }),
    ],
  })
  const { container } = render(<SessionsStepSettings />)
  const upload = () => screen.getByRole("switch", { name: uploadLabel })
  const teamFolder = await screen.findByRole("combobox", {
    name: "Sync destination for Studio: /Example/Studio",
  })
  const sync = screen.getByRole("button", { name: "Sync now" })
  await waitFor(() => expect(upload()).toBeChecked())
  expect(teamFolder).toHaveValue("synthetic-team")
  expect(sync).toBeEnabled()
  expect(screen.getByText("2 workspaces")).toBeVisible()
  expect(screen.queryByRole("button", { name: "Start syncing" })).not.toBeInTheDocument()
  expect(
    screen.queryByText(
      "Upload existing and new sessions from the approved projects. Pausing keeps saved uploads.",
    ),
  ).not.toBeInTheDocument()
  expect(
    screen.queryByText(
      "Cloud sync is optional. Local sessions and Checks use their own settings.",
    ),
  ).not.toBeInTheDocument()
  fireEvent.click(upload())
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("cloud_set_sync_enabled", { enabled: false }),
  )
  await waitFor(() => expect(upload()).not.toBeChecked())
  expect(screen.getByText("Uploads are paused on this device.")).toBeVisible()
  expect(teamFolder).toHaveValue("synthetic-team")
  expect(sync).toBeVisible()
  expect(sync).toBeDisabled()
  await waitFor(() => expect(upload()).not.toHaveAttribute("aria-disabled", "true"))
  fireEvent.click(upload())
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("cloud_set_sync_enabled", {
      enabled: true,
      binding: personalBinding,
    }),
  )
  await waitFor(() => expect(upload()).toBeChecked())
  expect(teamFolder).toHaveValue("synthetic-team")
  expect(sync).toBeEnabled()
  expect(screen.queryByRole("button", { name: "Start syncing" })).not.toBeInTheDocument()
  expect(
    invoke.mock.calls.some(
      ([command]) =>
        command === "set_settings" ||
        command === "cloud_enable_sync" ||
        command === "cloud_retry_sync",
    ),
  ).toBe(false)
  const controls = [...container.querySelectorAll("[data-settings-control]")].map((node) =>
    node.getAttribute("data-settings-control"),
  )
  expect(controls.indexOf("cloudUpload")).toBeLessThan(controls.indexOf("sessionFolders"))
})

it("shows local scan and Cloud sync on the same folder row without changing upload consent", async () => {
  mockCloud(false, false, {}, undefined, [projectGroup()], [localStudio])
  render(<SessionsStepSettings />)

  await screen.findByRole("combobox", { name: studioLabel })
  const folders = within(screen.getByRole("group", { name: "Session folders" }))
  const scan = await folders.findByRole("switch", { name: "Scan Studio locally" })
  expect(folders.getByRole("combobox", { name: studioLabel })).toBeInTheDocument()
  expect(screen.getAllByRole("switch", { name: "Scan Studio locally" })).toEqual([scan])
  expect(scan).toBeChecked()
  fireEvent.click(scan)
  await waitFor(() => expect(scan).not.toBeChecked())
  expect(invoke).toHaveBeenCalledWith("set_repository_enabled", {
    key: "local-studio",
    enabled: false,
  })
  expect(invoke.mock.calls.some(([command]) => command === "cloud_enable_sync")).toBe(false)
})

it("uses current sync counts for saved rows and falls back to the index when counts are withheld", async () => {
  const indexed = {
    ...localStudio,
    key: "local-indexed",
    repoName: "Indexed",
    repoRoot: "/Example/Indexed",
    sessionCount: 4,
  }
  mockCloud(false, false, {}, undefined, [], [localStudio, indexed])
  const { port, ongoing, emitSync } = cloudProjectFixture()
  const studio = projectGroup()
  const archived = "/Example/Archived"
  const saved = ongoingStatus({
    status: "route_denied",
    consentVersion: "desktop-project-sync-v1",
    deviceUploadEnabled: true,
    projects: [
      ...studio.projects,
      { ...studio.projects[0]!, projectPath: indexed.repoRoot },
      { ...studio.projects[0]!, projectPath: archived },
    ],
    savedFolders: [
      { groupId: "studio-main", path: studio.path },
      { groupId: "studio-worktree", path: studio.folderPaths[1]! },
      { groupId: "indexed", path: indexed.repoRoot },
      { groupId: "archived", path: archived },
    ],
    uploadProgress: {
      uploaded: 1,
      total: 23,
      folderFound: { "studio-main": 12, "studio-worktree": 3, indexed: 6, archived: 2 },
    },
  })
  ongoing.status.mockResolvedValue(saved)
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  try {
    const destination = await screen.findByRole("combobox", { name: studioLabel })
    const studioRow = within(destination.closest("li")!)
    const indexedRow = within(
      screen.getByRole("combobox", { name: /Sync destination for Indexed:/ }).closest("li")!,
    )
    const archivedRow = within(
      screen
        .getByRole("button", { name: `Stop syncing ${archived} to Personal` })
        .closest("li")!,
    )
    const expectReportedCounts = () => {
      expect(studioRow.getByText("15 sessions found")).toBeVisible()
      expect(indexedRow.getByText("6 sessions found")).toBeVisible()
      expect(archivedRow.getByText("2 sessions found")).toBeVisible()
    }
    expectReportedCounts()
    act(() => emitSync({ ...saved, status: "upload_unavailable" }))
    expectReportedCounts()

    const expectIndexedFallback = () => {
      expect(studioRow.getByText("12 sessions")).toBeVisible()
      expect(indexedRow.getByText("4 sessions")).toBeVisible()
      expect(archivedRow.queryByText(/sessions found/)).toBeNull()
      expect(destination).toHaveValue(personalBinding.destinationId)
    }
    const { uploadProgress: _withheld, ...offline } = saved
    act(() => emitSync({ ...offline, status: "offline" }))
    expectIndexedFallback()
    act(() => emitSync({ ...saved, status: "reauth_required" }))
    expectIndexedFallback()

    const sweep = {
      ...saved,
      status: "syncing" as const,
      backgroundSyncInProgress: true,
      queuedCount: 1,
    }
    act(() => emitSync(sweep))
    expectIndexedFallback()

    act(() =>
      emitSync({
        ...sweep,
        backgroundProgress: { uploaded: 0, total: null, folderFound: { "studio-main": 7 } },
      }),
    )
    expect(studioRow.getByText("7 sessions found")).toBeVisible()
  } finally {
    unmount()
    stop()
  }
})

it("uses a saved Team's counts only while its workspace and folder approval are verified", async () => {
  mockCloud(false, false)
  const { port, ongoing, emitSync } = cloudProjectFixture()
  const studio = projectGroup()
  const personal = {
    id: personalBinding.destinationId,
    kind: "personal",
    name: "Personal",
  } as const
  const team = { id: "synthetic-team", kind: "team", name: "Example Team" } as const
  const workspaces = vi.fn<NonNullable<typeof port.workspaces>>().mockResolvedValue([personal])
  port.workspaces = workspaces
  const saved = ongoingStatus({
    status: "ready",
    destinationId: team.id,
    workspaceName: team.name,
    consentVersion: "desktop-project-sync-v1",
    deviceUploadEnabled: true,
    projects: studio.projects,
    savedFolders: [{ groupId: "studio-main", path: studio.path }],
    uploadProgress: { uploaded: 1, total: 8, folderFound: { "studio-main": 8 } },
  })
  ongoing.status.mockResolvedValue(ongoingStatus({ teamStatuses: [saved] }))
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  try {
    await screen.findByText("1 workspace")
    const destination = await screen.findByRole("combobox", { name: studioLabel })
    const row = within(destination.closest("li")!)
    expect(destination).toHaveValue(team.id)
    expect(row.getByText("12 sessions")).toBeVisible()

    workspaces.mockResolvedValue([personal, team])
    fireEvent.click(screen.getByRole("button", { name: "Refresh workspaces" }))
    expect(await row.findByText("8 sessions found")).toBeVisible()

    act(() =>
      emitSync({
        ...saved,
        accountId: "other-account",
        uploadProgress: { uploaded: 1, total: 20, folderFound: { "studio-main": 20 } },
      }),
    )
    expect(row.getByText("8 sessions found")).toBeVisible()

    act(() => emitSync({ ...saved, folderConfirmationRequired: true }))
    expect(destination).toHaveValue(team.id)
    expect(row.getByText("12 sessions")).toBeVisible()
  } finally {
    unmount()
    stop()
  }
})

it("rechecks folder access after a local scan toggle supersedes a pending page", async () => {
  mockCloud(false, false, {}, undefined, [], [localStudio])
  const { port, ongoing } = cloudProjectFixture()
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  const picker = await screen.findByRole("combobox", { name: studioLabel })
  const listing = await ongoing.groups.getMockImplementation()!(personalBinding, null)
  const older = deferred<typeof listing>()
  const newer = deferred<typeof listing>()
  ongoing.groups.mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise)
  vi.mocked(confirm).mockResolvedValueOnce(true)
  act(() => {
    void session.retryFolderScope()
  })
  await waitFor(() => expect(ongoing.groups.mock.results.at(-1)?.value).toBe(older.promise))
  expect(within(picker).getByRole("option", { name: "Personal" })).toBeEnabled()
  picker.focus()
  fireEvent.change(picker, { target: { value: personalBinding.destinationId } })
  expect(confirm).toHaveBeenCalledOnce()
  expect(picker).toHaveValue(personalBinding.destinationId)
  expect(picker).toHaveFocus()
  expect(ongoing.enable).not.toHaveBeenCalled()
  const scan = screen.getByRole("switch", { name: "Scan Studio locally" })
  fireEvent.click(scan)
  await waitFor(() => expect(scan).not.toBeChecked())
  await act(async () => older.resolve(listing))
  await waitFor(() => expect(ongoing.groups.mock.results.at(-1)?.value).toBe(newer.promise))
  expect(within(picker).getByRole("option", { name: "Personal" })).toBeEnabled()
  expect(picker).toHaveValue(personalBinding.destinationId)
  expect(ongoing.enable).not.toHaveBeenCalled()
  await act(async () => newer.resolve({ ...listing, groups: [], sourceRoots: [] }))
  await screen.findByText("Sync unavailable")
  expect(screen.queryByRole("combobox", { name: studioLabel })).toBeNull()
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(ongoing.setProject).not.toHaveBeenCalled()
  unmount()
  stop()
})

it.each(["success", "failure"])(
  "keeps keyboard focus during an empty folder retry: %s",
  async (outcome) => {
    mockCloud(false, false)
    const { port, ongoing } = cloudProjectFixture()
    const listing = await ongoing.groups.getMockImplementation()!(personalBinding, null)
    const empty = { ...listing, groups: [], sourceRoots: [] }
    ongoing.groups.mockResolvedValue({ ...empty, partial: true })
    const session = new CloudSession(port, { analytics: false })
    const stop = session.subscribe(() => {})
    const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
    try {
      const retry = await screen.findByRole("button", { name: "Retry folder check" })
      const pending = deferred<typeof listing>()
      ongoing.groups.mockReturnValueOnce(pending.promise)
      retry.focus()
      fireEvent.click(retry)
      expect(screen.getByRole("group", { name: "Session folders" })).toHaveFocus()
      expect(screen.queryByRole("button", { name: "Retry folder check" })).toBeNull()
      await act(async () =>
        pending.resolve(outcome === "success" ? listing : { ...empty, partial: true }),
      )
      const target =
        outcome === "success"
          ? await screen.findByRole("combobox", { name: studioLabel })
          : await screen.findByRole("button", { name: "Retry folder check" })
      await waitFor(() => expect(target).toHaveFocus())
    } finally {
      unmount()
      stop()
    }
  },
)

it("shows a quiet folder failure and retries from the list without changing local scanning", async () => {
  mockCloud(false, false, {}, undefined, [], [localStudio])
  const { port, ongoing } = cloudProjectFixture()
  const listing = await ongoing.groups.getMockImplementation()!(personalBinding, null)
  const first = deferred<typeof listing>()
  ongoing.groups.mockReturnValueOnce(first.promise)
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  await screen.findByText("Checking…")
  const scan = screen.getByRole("switch", { name: "Scan Studio locally" })
  const row = within(scan.closest("li")!)
  expect(await row.findByText("Checking…")).toBeVisible()
  expect(row.getByText("3 sessions")).toBeVisible()
  expect(row.queryByRole("combobox", { name: studioLabel })).toBeNull()
  await act(async () =>
    first.resolve({
      ...listing,
      partial: false,
      groups: [projectGroup({ groupingComplete: false })],
    }),
  )
  expect(await row.findByText("Sync unavailable")).toBeVisible()
  expect(row.queryByRole("combobox", { name: studioLabel })).toBeNull()
  expect(row.queryByText("Checking…")).toBeNull()
  expect(scan).toBeEnabled()
  expect(row.queryByRole("button", { name: "Retry" })).toBeNull()
  const retry = screen.getByRole("button", { name: "Retry folder check" })
  const recheck = deferred<typeof listing>()
  ongoing.groups.mockReturnValueOnce(recheck.promise)
  retry.focus()
  fireEvent.click(retry)
  expect(screen.getByRole("group", { name: "Session folders" })).toHaveFocus()
  expect(row.getByText("Checking…")).toBeVisible()
  expect(row.queryByRole("combobox", { name: studioLabel })).toBeNull()
  await act(async () => recheck.resolve(listing))
  const picker = row.getByRole("combobox", { name: studioLabel })
  await waitFor(() => expect(picker).toHaveFocus())
  expect(picker).toBeEnabled()
  expect(picker).toHaveValue("")
  expect(row.queryByText("Checking…")).toBeNull()
  expect(row.getByText("12 sessions")).toBeVisible()
  expect(row.getByRole("switch", { name: "Scan Studio locally" })).toBe(scan)
  expect(scan).toBeChecked()
  expect(ongoing.enable).not.toHaveBeenCalled()
  unmount()
  stop()
})

it.each([false, true])(
  "keeps a verified folder picker across a partial refresh (saved: %s)",
  async (saved) => {
    mockCloud(false, false, {}, undefined, [], [localStudio])
    const { port, ongoing } = cloudProjectFixture()
    if (saved)
      ongoing.status.mockResolvedValue(ongoingStatus({ projects: projectGroup().projects }))
    const session = new CloudSession(port, { analytics: false })
    const stop = session.subscribe(() => {})
    const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
    const menu = await screen.findByRole("combobox", { name: studioLabel })
    const selected = saved ? personalBinding.destinationId : ""
    await waitFor(() => expect(menu).toHaveValue(selected))
    const row = within(menu.closest("li")!)
    const scan = row.getByRole("switch", { name: "Scan Studio locally" })
    menu.focus()
    const listing = await ongoing.groups.getMockImplementation()!(personalBinding, null)
    const next = deferred<typeof listing>()
    ongoing.groups.mockReturnValueOnce(next.promise)
    let refresh!: Promise<void>
    act(() => {
      refresh = session.retryFolderScope()
    })
    await waitFor(() => expect(session.getSnapshot().projects?.retrying).toBe(true))
    expect(menu).toHaveFocus()
    expect(menu).toHaveValue(selected)
    expect(row.queryByText("Checking…")).toBeNull()
    await act(async () => {
      next.resolve({ ...listing, groups: [], sourceRoots: [], partial: true })
      await refresh
    })
    expect(screen.getByRole("combobox", { name: studioLabel })).toBe(menu)
    expect(menu).toHaveFocus()
    expect(menu).toHaveValue(selected)
    expect(row.queryByText("Checking…")).toBeNull()
    expect(row.getByText("Sync unavailable")).toBeVisible()
    expect(row.queryByRole("button", { name: "Retry" })).toBeNull()
    expect(row.getByText("12 sessions")).toBeVisible()
    expect(scan).toBeChecked()
    expect(within(menu).getByRole("option", { name: "Personal" })).toBeEnabled()
    expect(ongoing.enable).not.toHaveBeenCalled()
    unmount()
    stop()
  },
)

it("keeps the verified repository picker focused when the display path changes", async () => {
  mockCloud(false, false, {}, undefined, [], [localStudio])
  const { port, ongoing } = cloudProjectFixture()
  const listing = await ongoing.groups.getMockImplementation()!(personalBinding, null)
  const studio = projectGroup({ repositoryWide: true })
  const initial = deferred<typeof listing>()
  ongoing.groups.mockReturnValueOnce(initial.promise)
  ongoing.status.mockResolvedValue(
    ongoingStatus({
      status: "ready",
      consentVersion: "desktop-project-sync-v1",
      deviceUploadEnabled: true,
      projects: studio.projects,
      exactProjects: [],
      repositoryGroupIds: [studio.id],
      repositoryFolders: [{ groupId: studio.id, projects: studio.projects }],
      savedFolders: [{ groupId: studio.id, path: studio.path }],
      uploadProgress: { uploaded: 1, total: 7, folderFound: { [studio.id]: 7 } },
    }),
  )
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  try {
    await screen.findByText("Signed in as Example")
    const scan = await screen.findByRole("switch", { name: "Scan Studio locally" })
    scan.focus()
    await act(async () => initial.resolve({ ...listing, groups: [studio] }))
    const picker = await screen.findByRole("combobox", { name: studioLabel })
    const row = within(picker.closest("li")!)
    expect(scan).toHaveFocus()
    expect(picker).toHaveValue(personalBinding.destinationId)
    expect(screen.getAllByText("7 sessions found")).toEqual([row.getByText("7 sessions found")])
    picker.focus()

    const clonePath = "/Example/Another clone"
    ongoing.groups.mockResolvedValueOnce({
      ...listing,
      groups: [
        {
          ...studio,
          path: clonePath,
          folderPaths: [clonePath],
          projects: [{ ...studio.projects[0]!, projectPath: clonePath }],
        },
      ],
    })
    await act(() => session.retryFolderScope())
    expect(
      screen.getByRole("combobox", { name: `Sync destination for Studio: ${clonePath}` }),
    ).toBe(picker)
    expect(picker).toHaveValue(personalBinding.destinationId)
    expect(picker).toHaveFocus()
    expect(screen.getAllByText("7 sessions found")).toEqual([row.getByText("7 sessions found")])
    expect(screen.queryByRole("combobox", { name: studioLabel })).toBeNull()
    expect(
      screen.getByRole("switch", { name: "Scan Studio locally", checked: true }),
    ).toBeEnabled()
    expect(screen.getByText("Sync unavailable")).toBeVisible()
    expect(ongoing.enable).not.toHaveBeenCalled()
    expect(ongoing.setProject).not.toHaveBeenCalled()
  } finally {
    unmount()
    stop()
  }
})

it("keeps stop controls for separate rules at the same path and in other workspaces", async () => {
  mockCloud(false, false)
  const { port, ongoing, emitSync } = cloudProjectFixture()
  const studio = projectGroup({ repositoryWide: true })
  const repository = { groupId: studio.id, path: studio.path }
  const exact = { groupId: "studio-exact", path: studio.path }
  const personal = ongoingStatus({
    status: "ready",
    consentVersion: "desktop-project-sync-v1",
    deviceUploadEnabled: true,
    projects: studio.projects,
    exactProjects: [studio.projects[0]!],
    repositoryGroupIds: [studio.id],
    repositoryFolders: [{ groupId: studio.id, projects: studio.projects }],
    savedFolders: [repository, exact],
    uploadProgress: {
      uploaded: 1,
      total: 10,
      folderFound: { [studio.id]: 7, [exact.groupId]: 3 },
    },
  })
  const listing = await ongoing.groups.getMockImplementation()!(personalBinding, null)
  ongoing.groups.mockResolvedValue({ ...listing, groups: [studio] })
  ongoing.status.mockResolvedValue(personal)
  const teamId = "synthetic-team"
  port.workspaces = vi.fn<NonNullable<typeof port.workspaces>>(async () => [
    { id: personalBinding.destinationId, kind: "personal", name: "Personal" },
    { id: teamId, kind: "team", name: "Example Team" },
  ])
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  try {
    await screen.findByText("2 workspaces")
    const picker = await screen.findByRole("combobox", { name: studioLabel })
    expect(within(picker.closest("li")!).getByText("7 sessions found")).toBeVisible()
    const stopPersonal = `Stop syncing ${studio.path} to Personal`
    const stopExact = screen.getByRole("button", { name: stopPersonal })
    expect(stopExact).toBeEnabled()
    expect(within(stopExact.closest("li")!).getByText("3 sessions found")).toBeVisible()

    act(() =>
      emitSync({
        ...personal,
        destinationId: teamId,
        workspaceName: "Example Team",
        exactProjects: [],
        savedFolders: [repository],
        uploadProgress: { uploaded: 1, total: 9, folderFound: { [studio.id]: 9 } },
      }),
    )
    expect(screen.queryByRole("combobox", { name: studioLabel })).toBeNull()
    expect(screen.getAllByRole("button", { name: stopPersonal })).toHaveLength(2)
    for (const [count, name] of [
      [7, stopPersonal],
      [9, `Stop syncing ${studio.path} to Team: Example Team`],
    ] as const) {
      const countRow = within(screen.getByText(`${count} sessions found`).closest("li")!)
      expect(countRow.getByRole("button", { name })).toBeEnabled()
    }
  } finally {
    unmount()
    stop()
  }
})

it("keeps a provisional folder read in Checking until Cloud verifies the workspace", async () => {
  mockCloud(false, false, {}, undefined, [], [localStudio])
  const { port, ongoing } = cloudProjectFixture()
  const personal = (await port.read()).destination!
  const workspaces = deferred<[typeof personal]>()
  port.workspaces = vi.fn(() => workspaces.promise)
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  try {
    await waitFor(() =>
      expect(session.getSnapshot().projects?.groups[0]?.captureSupported).toBe(true),
    )
    const scan = screen.getByRole("switch", { name: "Scan Studio locally" })
    const row = within(scan.closest("li")!)
    expect(row.getByText("Checking…")).toBeVisible()
    expect(row.queryByRole("combobox")).toBeNull()
    scan.focus()
    await act(async () => workspaces.resolve([personal]))
    expect(await row.findByRole("combobox", { name: studioLabel })).toHaveValue("")
    expect(row.queryByText("Checking…")).toBeNull()
    expect(scan).toHaveFocus()
    expect(ongoing.enable).not.toHaveBeenCalled()
  } finally {
    unmount()
    stop()
  }
})

it("does not save a destination when incomplete Git metadata invalidates an open confirmation", async () => {
  mockCloud(false, false)
  const { port, ongoing } = cloudProjectFixture()
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  const menu = await screen.findByRole("combobox", { name: studioLabel })
  const approval = deferred<boolean>()
  vi.mocked(confirm).mockReturnValueOnce(approval.promise)
  fireEvent.change(menu, { target: { value: personalBinding.destinationId } })
  await screen.findByText("Confirming…")
  const listing = await ongoing.groups.getMockImplementation()!(personalBinding, null)
  ongoing.groups.mockResolvedValueOnce({
    ...listing,
    groups: [projectGroup({ groupingComplete: false })],
    partial: false,
  })
  await act(async () => session.retryFolderScope())
  await act(async () => approval.resolve(true))
  expect(await screen.findByText("Could not save. Try again.")).toBeVisible()
  const retained = screen.getByRole("combobox", { name: studioLabel })
  expect(within(retained).getByRole("option", { name: "Personal" })).toBeEnabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(ongoing.setProject).not.toHaveBeenCalled()
  unmount()
  stop()
})

it("discards a folder reply that arrives after the grant is revoked", async () => {
  mockCloud(false, false)
  const { port, ongoing, emit } = cloudProjectFixture()
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  await screen.findByRole("combobox", { name: studioLabel })
  const listing = await ongoing.groups.getMockImplementation()!(personalBinding, null)
  const next = deferred<typeof listing>()
  ongoing.groups.mockReturnValueOnce(next.promise)
  act(() => {
    void session.retryFolderScope()
  })
  await waitFor(() => expect(ongoing.groups.mock.results.at(-1)?.value).toBe(next.promise))
  act(() => emit({ ...emptyCloudSnapshot, status: "signed_out" }))
  await act(async () => next.resolve(listing))
  expect(screen.queryByRole("combobox", { name: studioLabel })).toBeNull()
  expect(session.getSnapshot().projects).toBeNull()
  expect(ongoing.enable).not.toHaveBeenCalled()
  unmount()
  stop()
})

it("finds and saves a Pi folder after more than 30 seconds of active discovery", async () => {
  mockCloud(false, false)
  const { port, ongoing } = cloudProjectFixture()
  const source = { sourceKind: "pi_jsonl" as const, path: "/Example/Pi/sessions" }
  const project = {
    sourceKind: source.sourceKind,
    sourcePath: source.path,
    projectPath: "/Example/Studio",
  }
  const studio = projectGroup({ folderPaths: [project.projectPath], projects: [project] })
  const page = {
    groups: [studio],
    sourceRoots: [source],
    nextCursor: null,
    partial: true,
    retrySamePage: true,
    scanAdvanced: true,
  }
  const late = projectGroup({
    ...studio,
    id: "late",
    label: "Late",
    path: "/Example/Late",
    folderPaths: ["/Example/Late"],
    projects: [{ ...project, projectPath: "/Example/Late" }],
  })
  port.ongoing!.previewGroups = vi.fn(async () => page)
  let turns = 0
  ongoing.groups.mockImplementation(async () => {
    if (++turns > 8)
      return {
        ...page,
        groups: [studio, late],
        partial: false,
        retrySamePage: false,
        scanAdvanced: false,
      }
    await new Promise((resolve) => setTimeout(resolve, 5_000))
    return page
  })
  vi.mocked(confirm).mockResolvedValue(true)
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  try {
    await act(() => vi.advanceTimersByTimeAsync(7_000))
    expect(screen.getByRole("combobox", { name: studioLabel })).toBeEnabled()
    await act(() => vi.advanceTimersByTimeAsync(35_000))
    expect(turns).toBe(9)
    expect(session.getSnapshot().projects?.hasMore).toBe(false)
    const picker = screen.getByRole("combobox", { name: /Sync destination for Late/ })
    expect(picker).toBeEnabled()
    await act(async () =>
      fireEvent.change(picker, { target: { value: personalBinding.destinationId } }),
    )
    expect(ongoing.enable.mock.calls[0]?.[0]).toMatchObject({
      projects: late.projects,
      projectChoices: { late: true },
    })
  } finally {
    unmount()
    stop()
    vi.useRealTimers()
  }
})

it("stops an advancing folder listing at two minutes and offers retry", async () => {
  mockCloud(false, false)
  const { port, ongoing } = cloudProjectFixture()
  const complete = await ongoing.groups.getMockImplementation()!(personalBinding, null)
  const page = { ...complete, partial: true, retrySamePage: true, scanAdvanced: true }
  port.ongoing!.previewGroups = vi.fn(async () => page)
  let turns = 0
  ongoing.groups.mockImplementation(async () => {
    turns++
    await new Promise((resolve) => setTimeout(resolve, 5_000))
    return page
  })
  vi.useFakeTimers()
  const session = new CloudSession(port, { analytics: false, projectMode: "automatic" })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  try {
    await act(() => vi.advanceTimersByTimeAsync(119_999))
    expect(session.getSnapshot().projects?.refreshError).toBeUndefined()
    expect(turns).toBeGreaterThanOrEqual(23)
    expect(turns).toBeLessThanOrEqual(25)
    const picker = screen.getByRole("combobox", { name: studioLabel })
    const row = within(picker.closest("li")!)
    expect(row.getByText("Checking sessions…")).toBeVisible()
    picker.focus()
    await act(() => vi.advanceTimersByTimeAsync(1))
    const retry = screen.getByRole("button", { name: "Retry folder check" })
    expect(retry).toBeEnabled()
    expect(session.getSnapshot().projects?.hasMore).toBe(true)
    expect(picker).toHaveFocus()
    expect(picker).toBeEnabled()
    const stoppedAt = turns
    await act(() => vi.advanceTimersByTimeAsync(30_000))
    expect(turns).toBe(stoppedAt)

    ongoing.groups.mockResolvedValue(complete)
    await act(async () => fireEvent.click(retry))
    expect(session.getSnapshot().projects?.hasMore).toBe(false)
    expect(screen.queryByRole("button", { name: "Retry folder check" })).toBeNull()
    expect(screen.getByRole("combobox", { name: studioLabel })).toBe(picker)
    expect(row.queryByText("Checking sessions…")).toBeNull()
    expect(row.getByText("12 sessions")).toBeVisible()
  } finally {
    unmount()
    stop()
    vi.useRealTimers()
  }
})

it("shows each confirmed folder choice while saving and only rolls back the failed folder", async () => {
  mockCloud(false, false)
  const { port, ongoing, emitSync } = cloudProjectFixture()
  const studio = projectGroup()
  const other = projectGroup({
    id: "other",
    label: "Other",
    path: "/Example/Other",
    folderPaths: ["/Example/Other"],
    projects: [{ ...studio.projects[0]!, projectPath: "/Example/Other" }],
  })
  const initialListing = await ongoing.groups.getMockImplementation()!(personalBinding, null)
  const nextCursor = { environment: "native", cwd: other.path }
  const nextPage = deferred<typeof initialListing>()
  ongoing.groups.mockImplementation(async (_, cursor) =>
    cursor ? nextPage.promise : { ...initialListing, groups: [studio, other], nextCursor },
  )
  const studioApproval = deferred<boolean>()
  const studioWrite = deferred<void>()
  const otherWrite = deferred<void>()
  vi.mocked(confirm).mockReturnValueOnce(studioApproval.promise).mockResolvedValueOnce(true)
  const session = new CloudSession(port, { analytics: false })
  const save = vi
    .spyOn(session, "changeSettingsFolder")
    .mockImplementation(async (_context, groupId) => {
      if (groupId === "studio") {
        await studioWrite.promise
        return false
      }
      await otherWrite.promise
      emitSync(
        ongoingStatus({
          status: "ready",
          consentVersion: "desktop-project-sync-v1",
          projects: other.projects,
          projectChoices: { other: true },
        }),
      )
      return true
    })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  try {
    const studioPicker = await screen.findByRole("combobox", { name: studioLabel })
    const otherPicker = screen.getByRole("combobox", {
      name: "Sync destination for Other: /Example/Other",
    })
    const studioRow = within(studioPicker.closest("li")!)
    const otherRow = within(otherPicker.closest("li")!)
    await waitFor(() => expect(studioPicker).toBeEnabled())
    const selectPersonal = (picker: HTMLElement) =>
      fireEvent.change(picker, { target: { value: personalBinding.destinationId } })
    const studioOptions = within(studioPicker)
    const stopStudio = studioOptions.getByRole("option", { name: "Don't sync" })
    studioPicker.focus()
    selectPersonal(studioPicker)
    expect(studioRow.getByRole("status")).toHaveTextContent("Confirming…")
    expect(studioRow.getByRole("combobox")).toBe(studioPicker)
    expect(studioPicker).toHaveValue(personalBinding.destinationId)
    expect(studioPicker).toHaveFocus()
    expect(studioPicker).toBeEnabled()
    expect(stopStudio).toBeDisabled()
    expect(studioOptions.getByRole("option", { name: "Personal" })).toBeEnabled()
    expect(save).not.toHaveBeenCalled()
    expect(otherPicker).toBeEnabled()

    await act(async () => studioApproval.resolve(true))
    expect(studioRow.getByRole("status")).toHaveTextContent("Saving…")
    expect(studioRow.getByRole("combobox")).toBe(studioPicker)
    expect(stopStudio).toBeDisabled()
    expect(studioPicker).toHaveFocus()
    expect(within(otherPicker).getByRole("option", { name: "Personal" })).toBeEnabled()
    const more = screen.getByRole("button", { name: "Load more folders" })
    expect(more).toBeEnabled()
    fireEvent.click(more)
    await waitFor(() =>
      expect(ongoing.groups).toHaveBeenCalledWith(personalBinding, nextCursor),
    )
    selectPersonal(otherPicker)
    await waitFor(() => expect(otherRow.getByRole("status")).toHaveTextContent("Saving…"))
    expect(otherRow.getByRole("combobox")).toBe(otherPicker)
    expect(save).toHaveBeenCalledTimes(2)

    await act(async () => otherWrite.resolve())
    expect(otherRow.getByRole("combobox")).toBeEnabled()
    expect(otherRow.getByRole("combobox")).toHaveValue(personalBinding.destinationId)
    expect(studioRow.getByRole("combobox")).toBe(studioPicker)
    await act(async () => nextPage.resolve({ ...initialListing, groups: [] }))
    expect(studioRow.getByRole("status")).toHaveTextContent("Saving…")

    await act(async () => studioWrite.resolve())
    expect(studioRow.getByRole("combobox")).toHaveValue("")
    expect(studioRow.getByRole("combobox")).toBeEnabled()
    expect(stopStudio).toBeEnabled()
    expect(otherRow.getByRole("combobox")).toHaveValue(personalBinding.destinationId)
    expect(screen.getByText("Could not save. Try again.")).toBeVisible()
  } finally {
    unmount()
    stop()
  }
})

it("discards a pending confirmation when the device grant changes", async () => {
  mockCloud(false, false)
  const { port, ongoing, emit } = cloudProjectFixture()
  const approval = deferred<boolean>()
  vi.mocked(confirm).mockReturnValueOnce(approval.promise)
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  try {
    const picker = await screen.findByRole("combobox", { name: studioLabel })
    await waitFor(() => expect(picker).toBeEnabled())
    fireEvent.change(picker, { target: { value: personalBinding.destinationId } })
    expect(confirm).toHaveBeenCalledTimes(1)

    act(() => emit({ grantId: "new-grant" }))
    await act(async () => approval.resolve(true))
    const newPicker = await screen.findByRole("combobox", { name: studioLabel })
    await waitFor(() => expect(newPicker).toBeEnabled())
    expect(newPicker).toHaveValue("")
    expect(ongoing.enable).not.toHaveBeenCalled()
    expect(ongoing.setProject).not.toHaveBeenCalled()
  } finally {
    unmount()
    stop()
  }
})

it("shows the folder is off when a move stops the old rule but cannot save the new one", async () => {
  mockCloud(false, false)
  const { port, ongoing, emitSync } = cloudProjectFixture()
  const team = { id: "synthetic-team", name: "Example Team", kind: "team" as const }
  const saved = ongoingStatus({
    status: "ready",
    consentVersion: "desktop-project-sync-v1",
    projects: projectGroup().projects,
  })
  ongoing.status.mockResolvedValue(saved)
  port.workspaces = vi.fn(async () => [
    { id: personalBinding.destinationId, name: "Personal", kind: "personal" as const },
    team,
  ])
  const move = deferred<void>()
  vi.mocked(confirm).mockResolvedValueOnce(true)
  const session = new CloudSession(port, { analytics: false })
  vi.spyOn(session, "changeSettingsFolder").mockImplementation(async () => {
    await move.promise
    emitSync({ ...saved, projects: [], projectChoices: { studio: false } })
    return false
  })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  try {
    const picker = await screen.findByRole("combobox", { name: studioLabel })
    const row = within(picker.closest("li")!)
    await waitFor(() => expect(picker).toHaveValue(personalBinding.destinationId))
    fireEvent.change(picker, { target: { value: team.id } })
    await waitFor(() => expect(row.getByRole("status")).toHaveTextContent("Saving…"))
    expect(row.getByRole("combobox")).toBe(picker)
    expect(picker).toHaveValue(team.id)
    expect(confirm).toHaveBeenCalledWith(
      expect.stringMatching(
        /Sync to Personal will stop\. Existing uploads stay there\.[\s\S]*Upload full sessions[\s\S]*Teammates can read these sessions if your team's privacy settings allow it\./,
      ),
      expect.objectContaining({ title: "Change sync destination?" }),
    )
    await act(async () => move.resolve())
    expect(row.getByRole("combobox", { name: studioLabel })).toHaveValue("")
    expect(screen.getByText("Sync stopped. Choose a destination to restart.")).toBeVisible()
  } finally {
    unmount()
    stop()
  }
})

it("keeps other saved-folder stop buttons available while a revocation is pending", async () => {
  mockCloud(false, false)
  const { port, ongoing } = cloudProjectFixture()
  const savedFolders = [
    { groupId: "first-saved", path: "/Example/First" },
    { groupId: "second-saved", path: "/Example/Second" },
  ]
  ongoing.status.mockResolvedValue(
    ongoingStatus({
      status: "ready",
      consentVersion: "desktop-project-sync-v1",
      savedFolders,
    }),
  )
  const write = deferred<void>()
  ongoing.setProject.mockImplementationOnce(async () => {
    await write.promise
    throw new Error("Synthetic saved-folder update failure")
  })
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  try {
    const first = await screen.findByRole("button", {
      name: "Stop syncing /Example/First to Personal",
    })
    const second = screen.getByRole("button", {
      name: "Stop syncing /Example/Second to Personal",
    })
    fireEvent.click(first)
    expect(await screen.findByText("Stopping sync…")).toBeVisible()
    expect(first).toBeDisabled()
    expect(second).toBeEnabled()
    await act(async () => write.resolve())
    expect(first).toBeEnabled()
    expect(screen.getByText("Could not stop sync. Try again.")).toBeVisible()
    expect(session.getSnapshot().uploadActionError).toBeNull()
    expect(ongoing.setProject).toHaveBeenCalledWith(
      expect.objectContaining({ groupId: "first-saved", selected: false }),
    )
    expect(confirm).not.toHaveBeenCalled()
  } finally {
    unmount()
    stop()
  }
})

it("can pause and revoke during a setup error but cannot resume or approve new folders", async () => {
  mockCloud(false, false)
  const { port, ongoing, emit } = cloudProjectFixture()
  const saved = ongoingStatus({
    status: "ready",
    consentVersion: "desktop-project-sync-v1",
    deviceUploadEnabled: true,
    projects: projectGroup().projects,
  })
  port.workspaces = vi.fn(async () => [
    { id: "synthetic-personal", name: "Personal", kind: "personal" as const },
    { id: "synthetic-team", name: "Example Team", kind: "team" as const },
  ])
  ongoing.status.mockResolvedValue(saved)
  const paused = deferred<void>()
  ongoing.setEnabled.mockImplementation(async () => {
    await paused.promise
    return { ...saved, status: "paused", paused: true, deviceUploadEnabled: false }
  })
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(() => {})
  const { unmount } = render(<SessionsStepSettings sharedCloudSession={session} />)
  await screen.findByRole("combobox", { name: studioLabel })
  act(() => emit({ setupError: "Could not read Cloud setup." }))

  const pause = screen.getByRole("switch", { name: uploadLabel })
  expect(pause).toBeChecked()
  const savedDestination = screen.getByRole("combobox", { name: studioLabel })
  expect(savedDestination).toHaveValue(personalBinding.destinationId)
  expect(within(savedDestination).getByRole("option", { name: "Example Team" })).toBeDisabled()
  fireEvent.click(pause)
  expect(pause).not.toBeChecked()
  expect(pause).toBeDisabled()
  fireEvent.click(pause)
  await act(async () => paused.resolve())
  await waitFor(() => expect(session.getSnapshot().deviceUploadEnabled).toBe(false))
  expect(screen.queryByRole("switch", { name: uploadLabel })).not.toBeInTheDocument()
  expect(ongoing.setEnabled).toHaveBeenCalledExactlyOnceWith(false)

  const currentDestination = screen.getByRole("combobox", { name: studioLabel })
  expect(currentDestination).toBeEnabled()
  fireEvent.change(currentDestination, { target: { value: "" } })
  await waitFor(() => expect(ongoing.setProject).toHaveBeenCalledOnce())
  expect(ongoing.setProject).toHaveBeenCalledWith(expect.objectContaining({ selected: false }))
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(ongoing.backfill).not.toHaveBeenCalled()
  unmount()
  stop()
})

it.each([
  { fails: false, enabled: true },
  { fails: true, enabled: true },
  { fails: false, enabled: false },
])(
  "confirms all saved Team folders in one action (save fails: $fails, uploads on: $enabled)",
  async ({ fails, enabled }) => {
    const folderPaths = ["/Example/Studio", "/Example/Unavailable"]
    const team = ongoingStatus({
      destinationId: "synthetic-team",
      workspaceName: "Example Team",
      consentVersion: "desktop-project-sync-v1",
      folderConfirmationRequired: true,
      policyRevision: "saved-revision",
      storageKnown: false,
      status: "reauth_required",
      savedFolders: folderPaths.map((path, index) => ({
        groupId: `saved-folder-${index}`,
        path,
      })),
      projects: folderPaths.map((projectPath) => ({
        ...projectGroup().projects[0]!,
        projectPath,
      })),
    })
    mockCloud(
      false,
      false,
      { teamStatuses: [team], deviceUploadEnabled: enabled },
      fails ? "new-revision" : undefined,
    )
    render(<SessionsStepSettings />)
    expect(await screen.findByText("Sync now approves the listed Team folders.")).toBeVisible()
    const confirmation = await screen.findByRole("button", {
      name: "Sync now",
    })
    const upload = () => screen.getByRole("switch", { name: uploadLabel })
    expect(upload()).toHaveAttribute("aria-checked", String(enabled))
    const studio = screen.getByRole("combobox", { name: studioLabel })
    expect(studio).toHaveValue("synthetic-team")
    expect(
      screen.getByRole("button", {
        name: "Stop syncing /Example/Unavailable to Team: Example Team",
      }),
    ).toBeEnabled()
    const writes = () =>
      invoke.mock.calls.filter(([command]) =>
        [
          "cloud_enable_sync",
          "cloud_backfill_sync",
          "cloud_reapprove_team_sync",
          "cloud_retry_sync",
          "cloud_set_sync_enabled",
          "cloud_set_sync_project",
        ].includes(command),
      )
    expect(writes()).toEqual([])

    confirmation.focus()
    fireEvent.click(confirmation)
    await waitFor(() =>
      expect(writes()).toEqual([
        [
          "cloud_reapprove_team_sync",
          {
            confirmation: {
              accountId: "synthetic-account",
              destinationId: team.destinationId,
              expectedPolicyRevision: team.policyRevision,
              folderPaths,
            },
          },
        ],
        ...(!fails && enabled
          ? [
              [
                "cloud_backfill_sync",
                {
                  binding: {
                    accountId: "synthetic-account",
                    destinationId: team.destinationId,
                  },
                  expectedPolicyRevision: "renewed-policy",
                },
              ],
            ]
          : []),
      ]),
    )
    if (fails) {
      expect(await screen.findByRole("alert")).toHaveTextContent(
        "Could not save folders. Try again.",
      )
      expect(confirmation).toHaveFocus()
      expect(confirmation).toBeEnabled()
      expect(screen.getByRole("combobox", { name: studioLabel })).toHaveValue("synthetic-team")
      expect(
        screen.getByRole("button", {
          name: "Stop syncing /Example/Unavailable to Team: Example Team",
        }),
      ).toBeEnabled()
    } else {
      if (enabled) {
        await waitFor(() => expect(confirmation).toBeEnabled())
        expect(confirmation).toHaveFocus()
      } else {
        await waitFor(() => expect(confirmation).toBeDisabled())
        await waitFor(() =>
          expect(screen.getByRole("combobox", { name: studioLabel })).toHaveFocus(),
        )
      }
    }
    expect(upload()).toHaveAttribute("aria-checked", String(enabled))
    expect(screen.getByText("Signed in as Example").closest("div")).not.toHaveTextContent(
      /could not/i,
    )
  },
)

it("retries only the chosen verified Team and only on explicit activation", async () => {
  mockCloud(false, false, {
    teamStatuses: [
      ongoingStatus({
        destinationId: "synthetic-team",
        workspaceName: "Example Team",
        consentVersion: "desktop-project-sync-v1",
        projects: projectGroup().projects,
        status: "interrupted",
        retryAvailable: true,
      }),
      ongoingStatus({
        destinationId: "other-team",
        workspaceName: "Other Team",
        consentVersion: "desktop-project-sync-v1",
        projects: [{ ...projectGroup().projects[0]!, projectPath: "/Example/Other" }],
        status: "fenced",
        retryAvailable: true,
      }),
    ],
  })
  const invokeCloud = invoke.getMockImplementation()!
  const pending = deferred<void>()
  invoke.mockImplementation(async (...args) => {
    if (args[0] === "cloud_retry_sync") await pending.promise
    return invokeCloud(...args)
  })
  render(<SessionsStepSettings />)
  const retry = await screen.findByRole("button", {
    name: "Retry saved uploads to Example Team",
  })
  const other = screen.getByRole("button", { name: "Retry saved uploads to Other Team" })
  const retryCalls = () =>
    invoke.mock.calls.filter(([command]) => command === "cloud_retry_sync")
  expect(retryCalls()).toEqual([])
  retry.focus()
  fireEvent.click(retry)
  expect(retry).toHaveFocus()
  expect(retry).toHaveAttribute("aria-disabled", "true")
  expect(retry).toHaveAttribute("aria-busy", "true")
  expect(retry).toHaveTextContent("Retrying uploads…")
  expect(other).toHaveAttribute("aria-disabled", "true")
  expect(other).not.toHaveAttribute("aria-busy")
  expect(other).toHaveTextContent("Retry saved uploads")
  fireEvent.click(other)
  expect(retryCalls()).toHaveLength(1)
  await act(async () => pending.resolve())
  await waitFor(() => expect(retry).not.toBeInTheDocument())
  await waitFor(() => expect(screen.getByRole("combobox", { name: studioLabel })).toHaveFocus())
  expect(other).not.toHaveAttribute("aria-disabled")
  expect(retryCalls()).toEqual([
    [
      "cloud_retry_sync",
      {
        binding: { accountId: "synthetic-account", destinationId: "synthetic-team" },
        expectedPolicyRevision: "synthetic-policy",
      },
    ],
  ])
  expect(invoke.mock.calls.some(([command]) => command === "cloud_set_sync_enabled")).toBe(
    false,
  )
})

it("shows a stale Team retry error without retrying the new revision", async () => {
  mockCloud(
    false,
    false,
    {
      teamStatuses: [
        ongoingStatus({
          destinationId: "synthetic-team",
          workspaceName: "Example Team",
          consentVersion: "desktop-project-sync-v1",
          projects: projectGroup().projects,
          policyRevision: "shown-team-policy",
          status: "interrupted",
          retryAvailable: true,
        }),
      ],
    },
    "new-team-policy",
  )
  render(<SessionsStepSettings />)
  fireEvent.click(
    await screen.findByRole("button", { name: "Retry saved uploads to Example Team" }),
  )
  const error = await screen.findByText(
    "Cloud folder choices changed. Reopen Settings before retrying.",
  )
  expect(error.closest('[role="alert"]')).not.toBeNull()
  expect(invoke.mock.calls.filter(([command]) => command === "cloud_retry_sync")).toEqual([
    [
      "cloud_retry_sync",
      {
        binding: { accountId: "synthetic-account", destinationId: "synthetic-team" },
        expectedPolicyRevision: "shown-team-policy",
      },
    ],
  ])
})

it.each([
  { retryAvailable: false, paused: false, deviceUploadEnabled: true },
  { retryAvailable: true, paused: true, deviceUploadEnabled: true },
  { retryAvailable: true, paused: false, deviceUploadEnabled: false },
  { retryAvailable: true, paused: false, deviceUploadEnabled: true, policyRevision: null },
])("does not offer blocked Team retry: %o", async ({ deviceUploadEnabled, ...team }) => {
  mockCloud(false, false, {
    deviceUploadEnabled,
    teamStatuses: [
      ongoingStatus({
        destinationId: "synthetic-team",
        workspaceName: "Example Team",
        consentVersion: "desktop-project-sync-v1",
        projects: projectGroup().projects,
        status: "interrupted",
        ...team,
      }),
    ],
  })
  render(<SessionsStepSettings />)
  expect(await screen.findByText("2 workspaces")).toBeVisible()
  expect(screen.queryByRole("button", { name: /Retry saved uploads/ })).not.toBeInTheDocument()
  expect(invoke.mock.calls.some(([command]) => command === "cloud_retry_sync")).toBe(false)
})

it("keeps unreadable saved-upload state visible without extra status paragraphs", async () => {
  mockCloud(true, false, {
    status: "storage_unavailable",
    storageKnown: false,
    acceptedCount: 5,
    fencedCount: 2,
  })
  render(<SessionsStepSettings />)
  expect(
    await screen.findByText("Could not read saved uploads. Saved files are kept."),
  ).toBeVisible()
  expect(screen.getByText("Could not check saved uploads on this device.")).toBeVisible()
  const folders = within(screen.getByRole("group", { name: "Session folders" }))
  expect(folders.getByText("Sync status unavailable")).toBeVisible()
  expect(folders.queryByRole("switch", { name: /sync/i })).not.toBeInTheDocument()
  expect(screen.queryByRole("switch", { name: uploadLabel })).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Choose folders" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Sign out" })).toBeEnabled()
  expect(screen.queryByRole("button", { name: "Check saved uploads" })).not.toBeInTheDocument()
  expect(screen.queryByText("Last known setting.")).not.toBeInTheDocument()
  expect(
    screen.queryByText(
      "Cloud sync is optional. Local sessions and Checks use their own settings.",
    ),
  ).not.toBeInTheDocument()
  expect(screen.queryByText(/uploaded ·|Transferred/)).not.toBeInTheDocument()
  expect(
    invoke.mock.calls.some(
      ([command]) =>
        command === "cloud_enable_sync" ||
        command === "cloud_set_sync_enabled" ||
        command === "cloud_set_sync_project" ||
        command === "cloud_retry_sync" ||
        command === "set_settings",
    ),
  ).toBe(false)
})

it("keeps blocked saved work visible after Retry without claiming acceptance", async () => {
  mockCloud(true, false, { status: "syncing", fencedCount: 2, retryAvailable: true })
  render(<SessionsStepSettings />)
  expect(await screen.findByText("Some saved uploads are blocked.")).toBeVisible()
  await screen.findByRole("combobox", { name: studioLabel })
  fireEvent.click(screen.getByRole("button", { name: "Retry saved uploads" }))
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("cloud_retry_sync", {
      binding: { accountId: "synthetic-account", destinationId: "synthetic-personal" },
      expectedPolicyRevision: "synthetic-policy",
    }),
  )
  await waitFor(() =>
    expect(screen.getByRole("button", { name: "Retry saved uploads" })).toBeEnabled(),
  )
  expect(screen.getAllByText("Some saved uploads are blocked.")).toHaveLength(1)
  expect(
    screen.queryByText(/uploaded ·|Transferred|All sessions uploaded/),
  ).not.toBeInTheDocument()
  expect(
    invoke.mock.calls.some(
      ([command]) => command === "cloud_enable_sync" || command === "set_settings",
    ),
  ).toBe(false)
})

it("focuses the paused upload switch and resumes only when activated", async () => {
  mockCloud(true, false, {
    status: "paused",
    paused: true,
    fencedCount: 2,
    retryAvailable: false,
    deviceUploadEnabled: false,
  })
  const invokeCloud = invoke.getMockImplementation()!
  let finishResume!: () => void
  invoke.mockImplementation((...args) => {
    if (args[0] !== "cloud_set_sync_enabled") return invokeCloud(...args)
    return new Promise((resolve) => {
      finishResume = () => resolve(invokeCloud(...args))
    })
  })
  render(<SessionsStepSettings />)
  fireEvent.click(await screen.findByRole("button", { name: "Go to upload switch" }))
  const upload = screen.getByRole("switch", { name: uploadLabel })
  expect(upload).toHaveFocus()
  expect(upload).not.toBeChecked()
  expect(screen.queryByRole("button", { name: "Retry saved uploads" })).not.toBeInTheDocument()
  expect(
    invoke.mock.calls.some(
      ([command]) => command === "cloud_retry_sync" || command === "cloud_set_sync_enabled",
    ),
  ).toBe(false)
  fireEvent.click(upload)
  expect(screen.getByText("Updating uploads…")).toBeVisible()
  expect(screen.getByRole("switch", { name: uploadLabel })).toBe(upload)
  expect(upload).toBeChecked()
  expect(upload).toBeEnabled()
  expect(upload).toHaveFocus()
  await act(async () => finishResume())
  await waitFor(() => {
    const resumed = screen.getByRole("switch", { name: uploadLabel })
    expect(resumed).toBeChecked()
    expect(resumed).toHaveFocus()
  })
  expect(invoke).toHaveBeenCalledWith("cloud_set_sync_enabled", {
    enabled: true,
    binding: personalBinding,
  })
  expect(invoke.mock.calls.some(([command]) => command === "cloud_retry_sync")).toBe(false)
})

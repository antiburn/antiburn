import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { beforeEach, expect, it, vi } from "vitest"
import { emptyCloudSnapshot, type CloudOngoingStatus } from "../../../../lib/cloud"
import { DEFAULT_SETTINGS } from "../../../../lib/ipc"
import {
  ongoingStatus,
  projectGroup,
  localToolsStatus,
} from "../../../../onboarding/__tests__/cloudProjectFixtures"
import { SessionsStepSettings } from "./SessionsStepSettings"

const { invoke, confirmDialog } = vi.hoisted(() => ({
  invoke: vi.fn(),
  confirmDialog: vi.fn(),
}))
vi.mock("@tauri-apps/api/core", () => ({ invoke, isTauri: () => true }))
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }))
vi.mock("@tauri-apps/plugin-dialog", () => ({ confirm: confirmDialog, open: vi.fn() }))

function mockCloud(
  consented: boolean,
  legacyPreference: boolean,
  statusPatch: Partial<CloudOngoingStatus> = {},
  currentTeamRevision?: string,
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
        consent?: { destinationId: string; projects: CloudOngoingStatus["projects"] }
        change?: {
          destinationId: string
          selected: boolean
          folderPaths: string[]
          projects: CloudOngoingStatus["projects"]
        }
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
            groups: [projectGroup()],
            sourceRoots: [
              { sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" },
            ],
            nextCursor: null,
            partial: false,
          }
        case "cloud_enable_sync":
        case "cloud_set_sync_project": {
          const choice = args?.consent ?? args?.change
          if (!choice) throw new Error("Expected an explicit folder choice")
          const personal = choice.destinationId === status.destinationId
          const previous = personal
            ? status
            : status.teamStatuses?.find((team) => team.destinationId === choice.destinationId)
          if (!previous) throw new Error("Workspace unavailable")
          const saved = {
            ...previous,
            consentVersion: "desktop-project-sync-v1",
            status: "ready" as const,
            projects: args?.change
              ? [
                  ...previous.projects.filter(
                    (project) => !args.change?.folderPaths.includes(project.projectPath),
                  ),
                  ...(args.change.selected ? args.change.projects : []),
                ]
              : choice.projects,
            policyRevision: "next-policy",
          }
          status = personal
            ? saved
            : {
                ...status,
                teamStatuses: (status.teamStatuses ?? []).map((team) =>
                  team === previous ? saved : team,
                ),
              }
          return saved
        }
        case "cloud_set_sync_enabled": {
          const enabled = args?.enabled
          if (enabled === undefined) throw new Error("Expected a device upload setting")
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
            folderConfirmationRequired: false,
            policyRevision: "renewed-policy",
          }
          status = {
            ...status,
            teamStatuses: teams.map((item) => (item === team ? saved : item)),
          }
          return saved
        }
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
        case "list_scan_roots":
        case "list_session_folders":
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
  confirmDialog.mockResolvedValue(true)
})

it.each([false, true])(
  "reports a failed dropdown save once on its row (already saved: %s)",
  async (saved) => {
    mockCloud(saved, false, { deviceUploadEnabled: false })
    const invokeCloud = invoke.getMockImplementation()!
    let fail = true
    invoke.mockImplementation((command, args) => {
      if (fail && ["cloud_enable_sync", "cloud_set_sync_project"].includes(command))
        return Promise.reject(new Error("Fixture rejected the folder choice"))
      return invokeCloud(command, args)
    })
    render(<SessionsStepSettings />)
    const picker = await screen.findByRole("combobox", { name: "Sync destination for Studio" })
    const nextValue = saved ? "" : "synthetic-personal"
    fireEvent.change(picker, { target: { value: nextValue } })
    const error = await screen.findByRole("alert")
    expect(error).toHaveTextContent(
      "Could not update the sync destination for Studio. Try again.",
    )
    expect(error.closest("li")).toContainElement(picker)
    expect(picker).toHaveAccessibleDescription(
      /Could not update the sync destination for Studio/,
    )
    expect(screen.getAllByRole("alert")).toEqual([error])
    expect(picker).toHaveValue(saved ? "synthetic-personal" : "")

    fail = false
    fireEvent.change(picker, { target: { value: nextValue } })
    await waitFor(() => expect(picker).toHaveValue(nextValue))
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
    expect(
      screen.getByRole("switch", { name: "Upload sessions to Antiburn Cloud" }),
    ).not.toBeChecked()
    expect(invoke).not.toHaveBeenCalledWith("cloud_set_sync_enabled", expect.anything())
  },
)

it("does not turn an old true upload preference into ongoing content consent", async () => {
  mockCloud(false, true)
  render(<SessionsStepSettings />)
  const folder = await screen.findByRole("combobox", { name: "Sync destination for Studio" })
  const upload = screen.getByRole("switch", { name: "Upload sessions to Antiburn Cloud" })
  expect(upload).not.toBeChecked()
  expect(upload).toBeEnabled()
  expect(upload).toHaveAccessibleDescription("Choose folders and confirm before uploading.")
  expect(screen.queryByRole("checkbox")).not.toBeInTheDocument()
  expect(
    screen.queryByText(
      "Choose projects and confirm full-content sync before enabling uploads.",
    ),
  ).not.toBeInTheDocument()
  expect(
    screen.queryByText(
      "Cloud sync is optional. Local sessions and Checks use their own settings.",
    ),
  ).not.toBeInTheDocument()
  fireEvent.click(upload)
  expect(folder).toHaveFocus()
  expect(upload).not.toBeChecked()
  expect(
    invoke.mock.calls.some(
      ([command]) => command === "cloud_enable_sync" || command === "set_settings",
    ),
  ).toBe(false)
  expect(screen.getByRole("switch", { name: "Include folders without Git" })).not.toBeChecked()
})

it.each(["pause", "backfill"])(
  "keeps pause available during backfill when %s settles first",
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
    const backfill = await screen.findByRole("button", { name: "Backfill sessions" })
    const upload = screen.getByRole("switch", { name: "Upload sessions to Antiburn Cloud" })
    const folder = screen.getByRole("combobox", { name: "Sync destination for Studio" })
    fireEvent.click(backfill)
    expect(screen.getByText("Waiting for backfill to start…")).toBeVisible()
    expect(upload).toBeChecked()
    expect(upload).toBeEnabled()
    expect(folder).toBeDisabled()
    expect(screen.getByRole("button", { name: "Sign out" })).toBeDisabled()

    fireEvent.click(upload)
    expect(invoke).toHaveBeenCalledWith("cloud_set_sync_enabled", { enabled: false })
    expect(upload).toBeDisabled()
    const [finishFirst, finishLast] =
      first === "pause" ? [finishPause, finishBackfill] : [finishBackfill, finishPause]
    await act(async () => finishFirst())
    expect(upload).toBeDisabled()
    expect(folder).toBeDisabled()
    await act(async () => finishLast())

    expect(upload).not.toBeChecked()
    expect(upload).toBeEnabled()
    expect(folder).toHaveValue("synthetic-personal")
    expect(folder).toBeEnabled()
    expect(screen.queryByText("Scanning folders…")).not.toBeInTheDocument()
    expect(screen.queryByText("Could not start backfill. Try again.")).not.toBeInTheDocument()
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
  const upload = () => screen.getByRole("switch", { name: "Upload sessions to Antiburn Cloud" })
  const teamFolder = await screen.findByRole("combobox", {
    name: "Sync destination for Studio",
  })
  await waitFor(() => expect(upload()).toBeChecked())
  expect(screen.getByText("Personal and Example Team")).toBeVisible()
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
  await waitFor(() => expect(upload()).not.toHaveAttribute("aria-disabled", "true"))
  fireEvent.click(upload())
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("cloud_set_sync_enabled", { enabled: true }),
  )
  await waitFor(() => expect(upload()).toBeChecked())
  expect(teamFolder).toHaveValue("synthetic-team")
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
    const confirmation = await screen.findByRole("button", {
      name: "Confirm Team folders",
    })
    const upload = screen.getByRole("switch", { name: "Upload sessions to Antiburn Cloud" })
    expect(upload).toHaveAttribute("aria-checked", String(enabled))
    expect(screen.getByText("Confirm the saved Team folders to resume uploads.")).toBeVisible()
    expect(screen.getByRole("combobox", { name: "Sync destination for Studio" })).toHaveValue(
      "synthetic-team",
    )
    expect(
      screen.getByRole("button", {
        name: "Stop syncing /Example/Unavailable to Team: Example Team",
      }),
    ).toBeEnabled()
    const writes = () =>
      invoke.mock.calls.filter(([command]) =>
        [
          "cloud_enable_sync",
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
      ]),
    )
    if (fails) {
      expect(await screen.findByRole("alert")).toHaveTextContent(
        "Could not save folders. Try again.",
      )
      expect(confirmation).toHaveFocus()
      expect(confirmation).toBeEnabled()
      expect(screen.getByRole("combobox", { name: "Sync destination for Studio" })).toHaveValue(
        "synthetic-team",
      )
      expect(
        screen.getByRole("button", {
          name: "Stop syncing /Example/Unavailable to Team: Example Team",
        }),
      ).toBeEnabled()
    } else {
      await waitFor(() => expect(confirmation).not.toBeInTheDocument())
      await waitFor(() =>
        expect(screen.getByRole("region", { name: "Session folders" })).toHaveFocus(),
      )
    }
    expect(upload).toHaveAttribute("aria-checked", String(enabled))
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
  render(<SessionsStepSettings />)
  const retry = await screen.findByRole("button", {
    name: "Retry saved uploads to Example Team",
  })
  const retryCalls = () =>
    invoke.mock.calls.filter(([command]) => command === "cloud_retry_sync")
  expect(retryCalls()).toEqual([])
  retry.focus()
  fireEvent.click(retry)
  await waitFor(() => expect(retry).not.toBeInTheDocument())
  await waitFor(() =>
    expect(screen.getByRole("region", { name: "Session folders" })).toHaveFocus(),
  )
  expect(
    screen.getByRole("button", { name: "Retry saved uploads to Other Team" }),
  ).toBeEnabled()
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
  expect(await screen.findByText("Personal and Example Team")).toBeVisible()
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
  expect(await screen.findByText("Could not read saved uploads.")).toBeVisible()
  await screen.findByRole("combobox", { name: "Sync destination for Studio" })
  const upload = screen.getByRole("switch", { name: "Upload sessions to Antiburn Cloud" })
  expect(upload).toBeChecked()
  expect(upload).toHaveAttribute("aria-disabled", "true")
  expect(screen.getByRole("button", { name: "Sign out" })).toBeEnabled()
  expect(screen.getByRole("button", { name: "Check saved uploads" })).toBeEnabled()
  expect(screen.queryByText("Last known setting.")).not.toBeInTheDocument()
  expect(
    screen.queryByText(
      "Cloud sync is optional. Local sessions and Checks use their own settings.",
    ),
  ).not.toBeInTheDocument()
  expect(screen.queryByText(/uploaded ·|Transferred/)).not.toBeInTheDocument()
  fireEvent.click(upload)
  expect(
    invoke.mock.calls.some(
      ([command]) =>
        command === "cloud_enable_sync" ||
        command === "cloud_retry_sync" ||
        command === "set_settings",
    ),
  ).toBe(false)
})

it("keeps blocked saved work visible after Retry without claiming acceptance", async () => {
  mockCloud(true, false, { status: "syncing", fencedCount: 2, retryAvailable: true })
  render(<SessionsStepSettings />)
  expect(await screen.findByText("Some saved uploads are blocked.")).toBeVisible()
  await screen.findByRole("combobox", { name: "Sync destination for Studio" })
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

it("focuses the device upload switch instead of sending a Retry while uploads are off", async () => {
  mockCloud(true, false, {
    status: "paused",
    paused: true,
    fencedCount: 2,
    retryAvailable: false,
    deviceUploadEnabled: false,
  })
  render(<SessionsStepSettings />)
  fireEvent.click(await screen.findByRole("button", { name: "Go to upload switch" }))
  const upload = screen.getByRole("switch", { name: "Upload sessions to Antiburn Cloud" })
  expect(upload).toHaveFocus()
  expect(upload).not.toBeChecked()
  expect(screen.queryByRole("button", { name: "Retry saved uploads" })).not.toBeInTheDocument()
  expect(
    invoke.mock.calls.some(
      ([command]) => command === "cloud_retry_sync" || command === "cloud_set_sync_enabled",
    ),
  ).toBe(false)
})

it("confirms an individual Personal choice, applies it without Save, and turns it off immediately", async () => {
  mockCloud(false, false)
  render(<SessionsStepSettings />)
  const folder = await screen.findByRole("combobox", { name: "Sync destination for Studio" })
  expect(folder).toHaveValue("")
  expect(screen.queryByRole("button", { name: "Save" })).not.toBeInTheDocument()
  confirmDialog.mockResolvedValueOnce(false)
  fireEvent.change(folder, { target: { value: "synthetic-personal" } })
  await waitFor(() => expect(folder).toBeEnabled())
  expect(folder).toHaveValue("")
  expect(invoke.mock.calls.some(([command]) => command === "cloud_enable_sync")).toBe(false)
  fireEvent.change(folder, { target: { value: "synthetic-personal" } })
  await waitFor(() => expect(folder).toHaveValue("synthetic-personal"))
  expect(confirmDialog).toHaveBeenLastCalledWith(
    expect.stringContaining("linked worktrees to Personal"),
    expect.any(Object),
  )
  fireEvent.change(folder, { target: { value: "" } })
  await waitFor(() => expect(folder).toHaveValue(""))
  expect(confirmDialog).toHaveBeenCalledTimes(2)
  expect(invoke).toHaveBeenCalledWith("cloud_set_sync_project", {
    change: expect.objectContaining({ selected: false, destinationId: "synthetic-personal" }),
  })
})

it("grants only the confirmed folder and preserves other approvals during later edits", async () => {
  mockCloud(false, false)
  const studio = projectGroup()
  const archive = projectGroup({
    id: "archive",
    path: "/Example/Archive",
    label: "Archive",
    folderPaths: ["/Example/Archive"],
    worktreeCount: 0,
    projects: [{ ...studio.projects[0]!, projectPath: "/Example/Archive" }],
  })
  const invokeCloud = invoke.getMockImplementation()!
  invoke.mockImplementation(async (command, args) => {
    const result = await invokeCloud(command, args)
    return command === "cloud_project_groups"
      ? { ...result, groups: [studio, archive] }
      : result
  })

  render(<SessionsStepSettings />)
  const studioPicker = await screen.findByRole("combobox", {
    name: "Sync destination for Studio",
  })
  const archivePicker = screen.getByRole("combobox", { name: "Sync destination for Archive" })
  fireEvent.change(studioPicker, { target: { value: "synthetic-personal" } })
  await waitFor(() => expect(studioPicker).toHaveValue("synthetic-personal"))
  expect(invoke).toHaveBeenCalledWith("cloud_enable_sync", {
    consent: expect.objectContaining({ projects: studio.projects }),
  })
  expect(archivePicker).toHaveValue("")

  fireEvent.change(archivePicker, { target: { value: "synthetic-personal" } })
  await waitFor(() => expect(archivePicker).toHaveValue("synthetic-personal"))
  expect(studioPicker).toHaveValue("synthetic-personal")

  fireEvent.change(studioPicker, { target: { value: "" } })
  await waitFor(() => expect(studioPicker).toHaveValue(""))
  expect(archivePicker).toHaveValue("synthetic-personal")
})

it("shows saved Team upload warnings while device uploads are paused", async () => {
  mockCloud(false, false, {
    deviceUploadEnabled: false,
    teamStatuses: [
      ongoingStatus({
        destinationId: "synthetic-team",
        workspaceName: "Example Team",
        status: "offline",
        consentVersion: "desktop-project-sync-v1",
        projects: projectGroup().projects,
      }),
    ],
  })

  render(<SessionsStepSettings />)
  expect(await screen.findByText(/Example Team: Cloud is offline/)).toBeInTheDocument()
})

it.each([
  {
    kind: "unexpected failure",
    error: new Error("Fixture refused"),
    message: "Could not update scan folders. Try again.",
  },
  {
    kind: "folder policy failure",
    error: {
      code: "scan_folder_policy",
      message: "This exclusion also covers /projects/studio/nested.",
    },
    message: "This exclusion also covers /projects/studio/nested.",
  },
])(
  "retries only the still-enabled folder after a partial scan change with a $kind",
  async ({ error, message }) => {
    mockCloud(false, false)
    const invokeCloud = invoke.getMockImplementation()!
    const folders = projectGroup().folderPaths.map((repoRoot, index) => ({
      key: `synthetic-${index}`,
      repoRoot,
      repoName: "Studio",
      fullName: "Studio",
      enabled: true,
      status: "accessible",
    }))
    let failFirst = true
    invoke.mockImplementation(async (command, args) => {
      if (command === "list_session_folders") return folders.map((folder) => ({ ...folder }))
      if (command === "set_repository_enabled") {
        const folder = folders.find(({ key }) => key === args?.key)
        if (!folder || (folder === folders[0] && failFirst)) throw error
        folder.enabled = args.enabled
        return []
      }
      return invokeCloud(command, args)
    })

    render(<SessionsStepSettings />)
    const scan = await screen.findByRole("switch", {
      name: "Scan Studio locally",
      checked: true,
    })
    fireEvent.click(scan)
    expect(await screen.findByText(message)).toBeVisible()
    expect(scan).toBeChecked()
    expect(scan).toHaveAccessibleDescription(/Some folders scanned/)

    failFirst = false
    fireEvent.click(scan)
    await waitFor(() => expect(scan).not.toBeChecked())
    expect(
      invoke.mock.calls.filter(([command]) => command === "set_repository_enabled"),
    ).toEqual([
      ["set_repository_enabled", { key: "synthetic-0", enabled: false }],
      ["set_repository_enabled", { key: "synthetic-1", enabled: false }],
      ["set_repository_enabled", { key: "synthetic-0", enabled: false }],
    ])
  },
)

it("moves a folder from Personal to Team while uploads are paused", async () => {
  mockCloud(true, false, {
    deviceUploadEnabled: false,
    teamStatuses: [
      ongoingStatus({ destinationId: "synthetic-team", workspaceName: "Example Team" }),
    ],
  })
  render(<SessionsStepSettings />)
  const folder = await screen.findByRole("combobox", { name: "Sync destination for Studio" })
  await waitFor(() => expect(folder).toHaveValue("synthetic-personal"))
  fireEvent.change(folder, { target: { value: "synthetic-team" } })
  await waitFor(() => expect(folder).toHaveValue("synthetic-team"))
  const writes = invoke.mock.calls.filter(([command]) =>
    ["cloud_set_sync_project", "cloud_enable_sync", "cloud_set_sync_enabled"].includes(command),
  )
  expect(writes).toEqual([
    [
      "cloud_set_sync_project",
      {
        change: expect.objectContaining({
          destinationId: "synthetic-personal",
          selected: false,
        }),
      },
    ],
    [
      "cloud_enable_sync",
      { consent: expect.objectContaining({ destinationId: "synthetic-team" }) },
    ],
  ])
  expect(
    screen.getByRole("switch", { name: "Upload sessions to Antiburn Cloud" }),
  ).not.toBeChecked()
})

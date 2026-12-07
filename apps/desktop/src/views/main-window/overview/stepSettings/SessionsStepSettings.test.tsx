import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { emptyCloudSnapshot } from "../../../../lib/cloud"
import { DEFAULT_SETTINGS } from "../../../../lib/ipc"
import { SessionsStepSettings } from "./SessionsStepSettings"
import { localToolsStatus } from "../../../../onboarding/__tests__/cloudProjectFixtures"

/**
 * The Sessions step owns the activity window, monitoring, scanning, folders,
 * repositories, indexed sessions, and
 * retention now that the General, Privacy, and Sources panes are gone: this
 * file keeps the coverage those panes' tests used to hold, plus the coverage
 * `AgentsStepSettings.test.tsx` held for the sections that moved here.
 */

const invoke = vi.hoisted(() => vi.fn())
const openDialog = vi.hoisted(() => vi.fn())

vi.mock("@tauri-apps/api/core", () => ({ invoke, isTauri: () => true }))
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
}))
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: openDialog }))

const SCAN_STATUS = {
  running: false,
  completedAgents: 11,
  totalAgents: 11,
  sessions: 42,
  finishedAt: new Date(Date.now() - 5 * 60_000).toISOString(),
  cancelled: false,
  error: null,
  agents: [],
}

const INFO = {
  appVersion: "0.1.0",
  debugBuild: false,
  arch: "aarch64",
  pricingCatalogVersion: "2026-08-12",
  schemaVersion: 1,
  dataDir: "/home/avery/Library/Application Support/ai.antiburn.desktop",
  indexedSessions: 42,
  databaseBytes: 3_670_016,
  updatesSupported: false,
  analyticsSupported: true,
  analyticsEnvironmentDisabled: false,
  analyticsOperator: "Cadence AI (Vic) Pty Ltd",
}

function mockCommands(overrides: Record<string, unknown> = {}) {
  invoke.mockImplementation((command: string, args?: Record<string, unknown>) => {
    if (command in overrides) {
      const override = overrides[command]
      return Promise.resolve(typeof override === "function" ? override(args) : override)
    }
    switch (command) {
      case "cloud_status":
        return Promise.resolve(emptyCloudSnapshot)
      case "get_local_tools_status":
        return Promise.resolve(localToolsStatus())
      case "get_settings":
        return Promise.resolve(DEFAULT_SETTINGS)
      case "get_scan_status":
        return Promise.resolve(SCAN_STATUS)
      case "app_info":
        return Promise.resolve(INFO)
      case "list_scan_roots":
      case "list_session_folders":
      case "list_repositories":
      case "refresh_repositories":
        return Promise.resolve([])
      case "get_folder_permissions":
        return Promise.resolve({ supported: false, deferred: [], granted: [] })
      default:
        return Promise.resolve(null)
    }
  })
}

beforeEach(() => {
  vi.clearAllMocks()
  openDialog.mockReset()
  mockCommands()
})

describe("SessionsStepSettings scanning and indexing", () => {
  it("reports what the index holds and offers only a recent rescan", async () => {
    render(<SessionsStepSettings />)

    expect(await screen.findByText("42 sessions · 3.5 MB")).toBeInTheDocument()
    expect(await screen.findByText("Scanned 5m ago")).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Rescan" })).toBeInTheDocument()
    expect(screen.queryByText("Older sessions")).not.toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Scan now" })).not.toBeInTheDocument()
  })

  it("persists the activity window", async () => {
    render(<SessionsStepSettings />)

    const slider = await screen.findByRole("slider", { name: "Days of activity to show" })
    expect(screen.getByText(/See Session retention for how long/)).toBeInTheDocument()
    fireEvent.change(slider, { target: { value: "14" } })

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_settings", {
        settings: expect.objectContaining({ activityWindowDays: 14 }),
      }),
    )
  })

  it("does not let an older failed write replace a newer saved value", async () => {
    let rejectFirst: (error: Error) => void = () => {}
    let resolveSecond: (settings: typeof DEFAULT_SETTINGS) => void = () => {}
    let write = 0
    mockCommands({
      set_settings: () => {
        write += 1
        if (write === 1) {
          return new Promise((_, reject) => {
            rejectFirst = reject
          })
        }
        return new Promise((resolve) => {
          resolveSecond = resolve
        })
      },
    })
    render(<SessionsStepSettings />)

    const slider = await screen.findByRole("slider", { name: "Days of activity to show" })
    fireEvent.change(slider, { target: { value: "14" } })
    fireEvent.change(slider, { target: { value: "12" } })
    await waitFor(() => expect(write).toBe(2))

    await act(async () => {
      resolveSecond({
        ...DEFAULT_SETTINGS,
        activityWindowDays: 12,
      })
    })
    await act(async () => {
      rejectFirst(new Error("disk full"))
    })

    expect(slider).toHaveValue("12")
  })
})

describe("SessionsStepSettings retention", () => {
  it("shows the fixed policy and opens the waitlist in a standard build", async () => {
    render(<SessionsStepSettings />)

    expect(screen.getByText("Session retention")).toBeInTheDocument()
    expect(screen.getByText(/30 days after their last activity/)).toBeInTheDocument()
    expect(screen.getByText(/Unlimited session history is planned/)).toBeInTheDocument()
    expect(
      screen.queryByRole("radiogroup", { name: "Session data retention" }),
    ).not.toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: "Join the Cloud waitlist" }))
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("open_cloud_waitlist"))
    expect(invoke).not.toHaveBeenCalledWith("set_settings", expect.anything())
  })

  it("blocks repeat clicks during the handoff and lets the focused button retry", async () => {
    let rejectOpen!: (error: Error) => void
    const pending = new Promise<void>((_, reject) => {
      rejectOpen = reject
    })
    const open = vi.fn().mockReturnValueOnce(pending).mockResolvedValueOnce(null)
    mockCommands({ open_cloud_waitlist: open })
    render(<SessionsStepSettings />)

    const button = screen.getByRole("button", { name: "Join the Cloud waitlist" })
    button.focus()
    fireEvent.click(button)
    fireEvent.click(button)
    expect(open).toHaveBeenCalledOnce()
    await act(async () => rejectOpen(new Error("No browser")))
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Couldn’t open your browser. Try again.",
    )
    expect(button).toHaveFocus()

    fireEvent.click(button)
    await waitFor(() => expect(open).toHaveBeenCalledTimes(2))
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
    expect(button).toHaveFocus()
  })
})

describe("SessionsStepSettings scanning", () => {
  it("shows when the index was last refreshed and can rescan on demand", async () => {
    mockCommands({
      get_scan_status: {
        ...SCAN_STATUS,
        finishedAt: new Date(Date.now() - 120_000).toISOString(),
      },
      get_folder_permissions: {
        supported: true,
        deferred: [{ dir: "Documents", pathCount: 1 }],
        granted: [],
      },
    })
    render(<SessionsStepSettings />)

    expect(await screen.findByText("Scanned 2m ago")).toBeInTheDocument()
    // Show folder access guidance before the repository settings.
    const warning = await screen.findByText("antiburn can’t read Documents yet.")
    const folders = screen.getByRole("heading", { name: "Session folders" })
    expect(
      warning.compareDocumentPosition(folders) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).not.toBe(0)

    fireEvent.click(screen.getByRole("button", { name: "Rescan" }))
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("scan_now"))
  })

  it("says so plainly while discovery is paused", async () => {
    mockCommands({ get_settings: { ...DEFAULT_SETTINGS, discoveryPaused: true } })
    render(<SessionsStepSettings />)

    expect(await screen.findByText("Scanning paused")).toBeInTheDocument()
    // Pausing background work never removes the way to ask for a pass.
    expect(screen.getByRole("button", { name: "Rescan" })).toBeInTheDocument()
  })

  it("disables the rescan affordance while a scan is running", async () => {
    mockCommands({
      get_scan_status: { ...SCAN_STATUS, running: true, finishedAt: null },
    })
    render(<SessionsStepSettings />)

    const button = await screen.findByRole("button", { name: /scanning/i })
    expect(button).toBeDisabled()
  })
})

describe("SessionsStepSettings folders without Git", () => {
  it("saves the switch and defaults on and persists an explicit opt-out", async () => {
    let stored = { ...DEFAULT_SETTINGS }
    invoke.mockImplementation((command: string, args?: { settings?: typeof stored }) => {
      switch (command) {
        case "get_settings":
          return Promise.resolve(stored)
        case "set_settings":
          stored = args?.settings ?? stored
          return Promise.resolve(stored)
        case "get_scan_status":
          return Promise.resolve(SCAN_STATUS)
        case "app_info":
          return Promise.resolve(INFO)
        case "list_scan_roots":
        case "list_session_folders":
        case "list_repositories":
          return Promise.resolve([])
        case "get_folder_permissions":
          return Promise.resolve({ supported: false, deferred: [], granted: [] })
        default:
          return Promise.resolve(null)
      }
    })
    render(<SessionsStepSettings />)

    const toggle = await screen.findByRole("switch", { name: "Include folders without Git" })
    expect(toggle).toBeChecked()

    fireEvent.click(toggle)
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_settings", {
        settings: expect.objectContaining({ includeNonRepoFolders: false }),
      }),
    )
    await waitFor(() => expect(toggle).not.toBeChecked())
  })
})

describe("SessionsStepSettings monitoring", () => {
  it("persists the monitoring switch as the same preference the popover pauses", async () => {
    let stored = { ...DEFAULT_SETTINGS }
    invoke.mockImplementation((command: string, args?: { settings?: typeof stored }) => {
      switch (command) {
        case "get_settings":
          return Promise.resolve(stored)
        case "set_settings":
          stored = args?.settings ?? stored
          return Promise.resolve(stored)
        case "get_scan_status":
          return Promise.resolve(SCAN_STATUS)
        case "app_info":
          return Promise.resolve(INFO)
        case "list_scan_roots":
        case "list_session_folders":
        case "list_repositories":
          return Promise.resolve([])
        case "get_folder_permissions":
          return Promise.resolve({ supported: false, deferred: [], granted: [] })
        default:
          return Promise.resolve(null)
      }
    })
    render(<SessionsStepSettings />)

    const toggle = await screen.findByRole("switch", {
      name: "Keep looking for new sessions",
    })
    // On by default: the stored preference is `discoveryPaused`, and this
    // control is its inverse, so a reader is never asked to reason about a
    // double negative.
    expect(toggle).toBeChecked()

    fireEvent.click(toggle)
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_settings", {
        settings: expect.objectContaining({ discoveryPaused: true }),
      }),
    )
  })
})

describe("SessionsStepSettings scan folders", () => {
  it("keeps a folder-add error visible without refreshing", async () => {
    mockCommands({
      add_scan_root: () => Promise.reject(new Error("Could not add folder")),
    })
    openDialog.mockResolvedValue("/home/avery/work")
    render(<SessionsStepSettings />)

    fireEvent.click(await screen.findByRole("button", { name: "Add a folder…" }))

    expect(await screen.findByText("Could not update scan folders. Try again.")).toBeVisible()
    expect(invoke).not.toHaveBeenCalledWith("refresh_repositories")
  })

  it("adds a scan folder through the directory picker", async () => {
    let roots: { path: string; enabled: boolean }[] = []
    invoke.mockImplementation(
      (command: string, args?: { path?: string; enabled?: boolean }) => {
        switch (command) {
          case "get_settings":
            return Promise.resolve(DEFAULT_SETTINGS)
          case "get_scan_status":
            return Promise.resolve(SCAN_STATUS)
          case "app_info":
            return Promise.resolve(INFO)
          case "list_session_folders":
          case "list_repositories":
          case "refresh_repositories":
            return Promise.resolve([])
          case "list_scan_roots":
            return Promise.resolve(roots)
          case "add_scan_root":
            roots = [...roots, { path: args!.path!, enabled: true }]
            return Promise.resolve(roots)
          case "set_scan_root_enabled":
            roots = roots.map((root) =>
              root.path === args?.path ? { ...root, enabled: args.enabled! } : root,
            )
            return Promise.resolve(roots)
          case "remove_scan_root":
            roots = roots.filter((root) => root.path !== args?.path)
            return Promise.resolve(roots)
          case "get_folder_permissions":
            return Promise.resolve({ supported: false, deferred: [], granted: [] })
          default:
            return Promise.resolve(null)
        }
      },
    )
    openDialog.mockResolvedValue("/home/avery/work")
    render(<SessionsStepSettings />)

    fireEvent.click(await screen.findByRole("button", { name: "Add a folder…" }))

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("add_scan_root", { path: "/home/avery/work" }),
    )
    expect(await screen.findByTitle("/home/avery/work")).toHaveTextContent("/home/avery/work")
    expect(screen.getByText("Added by you")).toBeInTheDocument()
    const toggle = screen.getByRole("switch", { name: "Scan search location /home/avery/work" })
    expect(toggle).toBeChecked()
    fireEvent.click(toggle)
    await waitFor(() => expect(toggle).not.toBeChecked())
    const remove = screen.getByRole("button", { name: "Remove folder /home/avery/work" })
    fireEvent.focus(remove)
    expect(await screen.findByRole("tooltip")).toHaveTextContent("Remove folder")
    fireEvent.click(remove)
    await waitFor(() => expect(remove).not.toBeInTheDocument())
    expect(invoke).toHaveBeenCalledWith("remove_scan_root", { path: "/home/avery/work" })
    expect(screen.getByRole("button", { name: "Add a folder…" })).toBeVisible()
    expect(
      screen.queryByRole("combobox", { name: /sync destination/i }),
    ).not.toBeInTheDocument()
  })
})

describe("SessionsStepSettings Cloud preference", () => {
  it("omits Cloud controls and commands in ordinary builds", async () => {
    mockCommands({ app_info: { ...INFO, cloudEnabled: false } })
    render(<SessionsStepSettings />)
    await screen.findByText("42 sessions · 3.5 MB")
    expect(screen.queryByText("Antiburn Cloud")).not.toBeInTheDocument()
    expect(invoke.mock.calls.some(([command]) => String(command).startsWith("cloud_"))).toBe(
      false,
    )
  })

  it("shows unavailable uploads without a switch and opens Learn more", async () => {
    mockCommands({
      app_info: { ...INFO, cloudEnabled: true },
      get_settings: { ...DEFAULT_SETTINGS, cloudUploadEnabled: true },
      cloud_begin: emptyCloudSnapshot,
    })
    render(<SessionsStepSettings />)
    const learnMore = await screen.findByRole("button", { name: "Learn more" })
    await waitFor(() => expect(learnMore).toBeEnabled())
    expect(await screen.findByText("Uploads are unavailable on this device.")).toBeVisible()
    expect(
      screen.queryByRole("switch", { name: "Upload sessions to Antiburn Cloud" }),
    ).not.toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Choose folders" })).not.toBeInTheDocument()
    expect(
      screen.queryByText("Your sessions stay on this device. No sessions are uploaded."),
    ).not.toBeInTheDocument()
    expect(
      screen.queryByText("Available when Antiburn Cloud launches."),
    ).not.toBeInTheDocument()
    expect(screen.queryByText(/Saved preference only/)).not.toBeInTheDocument()
    fireEvent.click(learnMore)
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("cloud_begin"))
    expect(invoke.mock.calls.some(([command]) => command === "cloud_enable_sync")).toBe(false)
    expect(invoke.mock.calls.some(([command]) => command === "set_settings")).toBe(false)
  })

  it("preserves configured account controls", async () => {
    mockCommands({
      app_info: { ...INFO, cloudEnabled: true },
      cloud_status: { ...emptyCloudSnapshot, authEnabled: true, status: "signed_out" },
      cloud_begin: { ...emptyCloudSnapshot, authEnabled: true, status: "waiting" },
    })
    render(<SessionsStepSettings />)
    const signIn = await screen.findByRole("button", { name: "Sign in with GitHub" })
    expect(screen.queryByRole("button", { name: "Learn more" })).not.toBeInTheDocument()
    expect(screen.getByText("Not signed in")).toBeVisible()
    expect(screen.queryByText("You’re signed out on this device.")).not.toBeInTheDocument()
    fireEvent.click(signIn)
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("cloud_begin"))
    expect(await screen.findByRole("button", { name: "Cancel sign-in" })).toBeVisible()
  })
})

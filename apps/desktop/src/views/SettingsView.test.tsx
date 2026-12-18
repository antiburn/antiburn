import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react"
import { StrictMode } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { NOTICE_TEXT, THIRD_PARTY_NOTICES_TEXT } from "../lib/legalNotices"
import { SettingsView } from "./SettingsView"
import { searchApp, resolveSettingsSearchTarget } from "../lib/appSearch"
import { SETTINGS_PANES } from "../lib/settingsPanes"
import { defaultConnection } from "../lib/smartCheckProviders"

/**
 * The settings window's persistence, through the mocked command layer.
 *
 * The window has no Save button, so "did it persist" is not something a reader
 * can check — these tests are what checks it.
 */

const invoke = vi.hoisted(() => vi.fn())
const openDialog = vi.hoisted(() => vi.fn())
const confirmDialog = vi.hoisted(() => vi.fn())
const saveDialog = vi.hoisted(() => vi.fn())
const closeWindow = vi.hoisted(() => vi.fn())
/** Mutable so a test can render the macOS chrome; jsdom itself has no OS. */
const platform = vi.hoisted(() => ({ mac: false, other: "windows" as "windows" | "linux" }))
/** Shell event handlers the view subscribed to, by event name. */
const listeners = vi.hoisted(() => new Map<string, (event: { payload: unknown }) => void>())

vi.mock("@tauri-apps/api/core", () => ({ invoke, isTauri: () => true }))
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    listeners.set(name, handler)
    return () => listeners.delete(name)
  }),
}))
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({ close: closeWindow, isVisible: async () => true }),
}))
vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: openDialog,
  confirm: confirmDialog,
  save: saveDialog,
}))
vi.mock("../lib/platform", async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>()
  return {
    ...actual,
    isMacOS: () => platform.mac,
    detectPlatform: () => (platform.mac ? "macos" : platform.other),
  }
})

/** Push a shell event at whatever subscribed to it. */
function emit(name: string, payload: unknown) {
  act(() => listeners.get(name)?.({ payload }))
}

const SETTINGS = {
  theme: "system" as const,
  activityWindowDays: 7,
  sessionDataRetentionDays: 30,
  launchAtLogin: false,
  trayIconVisible: true,
  dockIconVisible: true,
  autoUpdate: true,
  discoveryPaused: false,
  notificationsEnabled: true,
  notifyUpdateAvailable: true,
  nudgePlacement: "menuBar" as const,
  nudgeAutoDismissSecs: 10,
  notificationSound: true,
  nudgesRespectDnd: false,
  diskSpaceDisplay: "whenLow" as const,
  diskSpaceThresholdGb: 50,
  notifyDiskSpaceLow: true,
  milestones5h: [10, 20, 30, 40, 50, 60, 70, 80, 90, 100],
  milestonesWeekly: [10, 20, 30, 40, 50, 60, 70, 80, 90, 100],
  liveUsageEnabled: false,
  liveUsageHiddenProviders: [],
  analyticsEnabled: true,
  overviewLimitsExpanded: true,
  disabledAgents: [] as string[],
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

let updateRevision = 0

beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () {
    this.open = true
    this.querySelector<HTMLElement>("input, select, button")?.focus()
  }
  HTMLDialogElement.prototype.close = function () {
    this.open = false
  }
})

function updateStatus(
  kind:
    | "unsupported"
    | "current"
    | "available"
    | "downloading"
    | "installing"
    | "installed"
    | "failed",
  overrides: Record<string, unknown> = {},
) {
  return {
    kind,
    version: null,
    message: null,
    checkedAt: new Date().toISOString(),
    automatic: false,
    downloadedBytes: null,
    totalBytes: null,
    failureOperation: null,
    revision: ++updateRevision,
    ...overrides,
  }
}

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

function mockCommands(overrides: Record<string, unknown> = {}) {
  invoke.mockImplementation((command: string, args?: Record<string, unknown>) => {
    if (command in overrides) {
      const override = overrides[command]
      if (override instanceof Error) return Promise.reject(override)
      return Promise.resolve(typeof override === "function" ? override(args) : override)
    }
    switch (command) {
      case "get_settings":
        return Promise.resolve(SETTINGS)
      case "get_system_one_settings":
        return Promise.resolve({
          activeId: "jev",
          profiles: { jev: defaultConnection("jev") },
          pendingOperation: null,
          displayNumbers: { jev: 1 },
        })
      case "set_settings":
        // The store answers with what it actually stored, and that is what the
        // panes must then render.
        return Promise.resolve(args?.["settings"])
      case "app_info":
        return Promise.resolve(INFO)
      case "check_for_updates":
        return Promise.resolve(updateStatus("current"))
      case "get_update_status":
        return Promise.resolve(null)
      case "get_scan_status":
      case "scan_now":
      case "scan_history":
      case "cancel_scan":
        return Promise.resolve(SCAN_STATUS)
      case "list_repositories":
      case "list_scan_roots":
      case "refresh_repositories":
      case "get_agent_integrations":
        return Promise.resolve([])
      default:
        return Promise.resolve(null)
    }
  })
}

describe("SettingsView", () => {
  beforeEach(() => {
    invoke.mockReset()
    openDialog.mockReset()
    confirmDialog.mockReset()
    saveDialog.mockReset()
    closeWindow.mockReset()
    listeners.clear()
    platform.mac = false
    platform.other = "windows"
    delete document.documentElement.dataset["theme"]
    mockCommands()
  })

  it("persists a theme choice and applies it to the document immediately", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "Appearance" }))
    fireEvent.click(await screen.findByRole("radio", { name: "Dark" }))

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_settings", {
        settings: { ...SETTINGS, theme: "dark" },
      }),
    )
    // The token layer resolves the palette from this attribute, so writing it
    // *is* applying the theme.
    expect(document.documentElement.dataset["theme"]).toBe("dark")
  })

  it('choosing "system" removes the override rather than writing a third value', async () => {
    mockCommands({ get_settings: { ...SETTINGS, theme: "dark" } })
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "Appearance" }))
    await waitFor(() => expect(document.documentElement.dataset["theme"]).toBe("dark"))

    fireEvent.click(await screen.findByRole("radio", { name: "System" }))

    await waitFor(() => expect(document.documentElement.dataset["theme"]).toBeUndefined())
  })

  it("persists the launch-at-login preference and describes the applied behavior", async () => {
    render(<SettingsView />)

    const toggle = await screen.findByRole("switch", { name: "Start at login" })
    expect(screen.getByText("Starts antiburn automatically at login.")).toBeInTheDocument()

    fireEvent.click(toggle)

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_settings", {
        settings: { ...SETTINGS, launchAtLogin: true },
      }),
    )
  })

  it("reflects the launch-at-login choice made during onboarding", async () => {
    render(<SettingsView />)

    const toggle = await screen.findByRole("switch", { name: "Start at login" })
    expect(toggle).not.toBeChecked()

    emit("settings:changed", {
      ...SETTINGS,
      launchAtLogin: true,
    })

    expect(toggle).toBeChecked()
  })

  it("shows cross-platform tray presence without a Dock control", async () => {
    render(<SettingsView />)

    expect(await screen.findByRole("heading", { name: "Application" })).toBeVisible()
    expect(screen.queryByRole("heading", { name: "Startup" })).toBeNull()
    const tray = await screen.findByRole("switch", { name: "Show system tray icon" })
    expect(tray).toBeChecked()
    expect(
      screen.getByText("When hidden, closing the main window quits antiburn."),
    ).toBeVisible()
    expect(screen.queryByRole("switch", { name: "Show in Dock" })).toBeNull()

    fireEvent.click(tray)

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_settings", {
        settings: { ...SETTINGS, trayIconVisible: false },
      }),
    )
  })

  it("blocks app-presence writes until stored settings load", () => {
    platform.mac = true
    mockCommands({ get_settings: () => new Promise(() => {}) })
    render(<SettingsView />)

    const menuBar = screen.getByRole("switch", { name: "Show in menubar" })
    const dock = screen.getByRole("switch", { name: "Show in Dock" })
    expect(menuBar).toBeDisabled()
    expect(dock).toBeDisabled()

    fireEvent.click(menuBar)
    fireEvent.click(dock)
    expect(invoke).not.toHaveBeenCalledWith("set_settings", expect.anything())
  })

  it("keeps one macOS app-presence entry point available", async () => {
    platform.mac = true
    render(<SettingsView />)

    const menuBar = await screen.findByRole("switch", { name: "Show in menubar" })
    const dock = screen.getByRole("switch", { name: "Show in Dock" })
    expect(
      screen.getByText("Keep antiburn in the menu bar when the main window is closed"),
    ).toBeVisible()
    expect(menuBar).toBeChecked()
    expect(dock).toBeChecked()

    fireEvent.click(menuBar)

    await waitFor(() =>
      expect(screen.getByRole("switch", { name: "Show in menubar" })).not.toBeChecked(),
    )
    expect(screen.getByRole("switch", { name: "Show in Dock" })).toHaveAttribute(
      "aria-disabled",
      "true",
    )
    expect(screen.getByText("Keep one icon visible so you can reopen antiburn.")).toBeVisible()

    const disabledDock = screen.getByRole("switch", { name: "Show in Dock" })
    fireEvent.pointerMove(disabledDock.closest("[data-disabled-tooltip-trigger]")!, {
      pointerType: "mouse",
    })
    expect(await screen.findByRole("tooltip")).toHaveTextContent(
      "Turn on Show in menubar first.",
    )
  })

  it("protects the menu-bar icon when the Dock icon is hidden", async () => {
    platform.mac = true
    mockCommands({ get_settings: { ...SETTINGS, dockIconVisible: false } })
    render(<SettingsView />)

    await screen.findByRole("switch", { name: "Show in menubar" })
    await waitFor(() =>
      expect(screen.getByRole("switch", { name: "Show in menubar" })).toHaveAttribute(
        "aria-disabled",
        "true",
      ),
    )
    expect(screen.getByRole("switch", { name: "Show in Dock" })).not.toBeChecked()
    expect(screen.getByText("Keep one icon visible so you can reopen antiburn.")).toBeVisible()

    const disabledMenuBar = screen.getByRole("switch", { name: "Show in menubar" })
    const tooltipTrigger = disabledMenuBar.closest("[data-disabled-tooltip-trigger]")!
    fireEvent.pointerMove(tooltipTrigger, { pointerType: "mouse" })
    expect(await screen.findByRole("tooltip")).toHaveTextContent("Turn on Show in Dock first.")
  })

  it("persists macOS Dock visibility changes", async () => {
    platform.mac = true
    render(<SettingsView />)

    const dock = await screen.findByRole("switch", { name: "Show in Dock" })
    fireEvent.click(dock)

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_settings", {
        settings: { ...SETTINGS, dockIconVisible: false },
      }),
    )
    expect(screen.getByRole("switch", { name: "Show in menubar" })).toHaveAttribute(
      "aria-disabled",
      "true",
    )
  })

  it("is honest that updates are unavailable in a build without the updater", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))

    const button = await screen.findByRole("button", { name: "Check for updates" })
    // The button exists as soon as the pane renders, but stays disabled until
    // `app_info` resolves; wait for the settled state rather than racing it.
    await waitFor(() => expect(button).toBeDisabled())
    expect(
      screen.getByText(/in-app updates are unavailable in this build/i),
    ).toBeInTheDocument()

    fireEvent.click(button)
    expect(invoke).not.toHaveBeenCalledWith("check_for_updates")
  })

  it("renders no automatic-update control at all in a build that cannot update", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))
    await screen.findByText(/in-app updates are unavailable in this build/i)

    // Not a disabled switch over a preference nothing reads — no switch.
    expect(
      screen.queryByRole("switch", { name: "Install updates automatically" }),
    ).not.toBeInTheDocument()
    expect(screen.getByText(/never contacts the release feed/i)).toBeInTheDocument()
  })

  it("runs the complete updater simulation in a debug build", async () => {
    let installAttempt = 0
    mockCommands({
      app_info: { ...INFO, debugBuild: true },
      start_update_simulation: () => updateStatus("available", { version: "99.0.0" }),
      install_update: () => {
        installAttempt += 1
        return installAttempt === 1
          ? updateStatus("failed", {
              version: "99.0.0",
              message: "The simulated download failed. Try the install again.",
              failureOperation: "install",
            })
          : updateStatus("installed", { version: "99.0.0" })
      },
    })
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))
    const start = await screen.findByRole("button", { name: "Start simulation" })
    fireEvent.click(start)

    await waitFor(() => expect(invoke).toHaveBeenCalledWith("start_update_simulation"))
    fireEvent.click(await screen.findByRole("button", { name: "Install" }))
    expect(await screen.findByText(/simulated download failed/i)).toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: "Try install again" }))
    expect(await screen.findByText(/Version 99.0.0 is installed/i)).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "Restart to update" }))
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("restart_to_update"))

    emit("update:status", updateStatus("unsupported"))
    expect(await screen.findByRole("button", { name: "Start simulation" })).toBeEnabled()
    expect(screen.getByRole("button", { name: "Check for updates" })).toBeDisabled()
  })

  it("runs a real check when the build carries the updater", async () => {
    mockCommands({ app_info: { ...INFO, updatesSupported: true } })
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))
    const button = await screen.findByRole("button", { name: "Check for updates" })
    // The button renders disabled and is enabled only once `app_info` resolves.
    // Clicking before that is swallowed, which is what used to make this test
    // fail on a cold run.
    await waitFor(() => expect(button).toBeEnabled())
    fireEvent.click(button)

    await waitFor(() => expect(invoke).toHaveBeenCalledWith("check_for_updates"))
    expect(await screen.findByText("Up to date")).toBeInTheDocument()
  })

  it("offers the automatic-install preference, and persists it, when updates work", async () => {
    mockCommands({ app_info: { ...INFO, updatesSupported: true } })
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))
    const toggle = await screen.findByRole("switch", {
      name: "Install updates automatically",
    })
    // The copy describes the complete scheduled update path.
    expect(screen.getByText(/every six hours/i)).toBeInTheDocument()
    expect(screen.getByText(/downloads, verifies, installs, and restarts/i)).toBeInTheDocument()

    fireEvent.click(toggle)
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_settings", {
        settings: { ...SETTINGS, autoUpdate: false },
      }),
    )
  })

  it("reflects what an automatic update found", async () => {
    mockCommands({ app_info: { ...INFO, updatesSupported: true } })
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))
    await screen.findByRole("switch", { name: "Install updates automatically" })

    emit(
      "update:status",
      updateStatus("available", {
        version: "0.2.0",
        automatic: true,
      }),
    )

    expect(await screen.findByText("Version 0.2.0 is available")).toBeInTheDocument()
    // The switch says when the scheduled update path last ran.
    expect(screen.getByText(/last checked/i)).toBeInTheDocument()
  })

  it("loads an automatic result that arrived before About mounted", async () => {
    mockCommands({
      app_info: { ...INFO, updatesSupported: true },
      get_update_status: updateStatus("available", {
        version: "0.2.0",
        automatic: true,
      }),
    })
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))

    expect(await screen.findByText("Version 0.2.0 is available")).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Install" })).toBeEnabled()
  })

  it("loads notification-started download progress after About mounts", async () => {
    mockCommands({
      app_info: { ...INFO, updatesSupported: true },
      get_update_status: updateStatus("downloading", {
        version: "0.2.0",
        downloadedBytes: 1_048_576,
        totalBytes: 2_097_152,
      }),
    })
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))

    expect(await screen.findByText(/Downloading version 0.2.0/i)).toBeInTheDocument()
    expect(screen.getByRole("progressbar", { name: "Downloading update" })).toHaveAttribute(
      "aria-valuetext",
      "1.0 MB of 2.0 MB",
    )
  })

  it("installs only the version the reader selected", async () => {
    mockCommands({
      app_info: { ...INFO, updatesSupported: true },
      check_for_updates: () => updateStatus("available", { version: "0.2.0" }),
      install_update: () => updateStatus("installed", { version: "0.2.0" }),
    })
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))
    emit("update:status", updateStatus("current"))
    const checkButton = await screen.findByRole("button", { name: "Check for updates" })
    const statusRegion = screen.getByRole("status")
    await waitFor(() => expect(checkButton).toBeEnabled())
    fireEvent.click(checkButton)
    const installButton = await screen.findByRole("button", { name: "Install" })
    installButton.focus()
    fireEvent.click(installButton)

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("install_update", { expectedVersion: "0.2.0" }),
    )
    expect(document.activeElement).toBe(installButton)
    expect(screen.getByRole("status")).toBe(statusRegion)
    expect(await screen.findByText(/Version 0.2.0 is installed/i)).toBeInTheDocument()
  })

  it("shows determinate and indeterminate download progress", async () => {
    let finishInstall!: (status: unknown) => void
    const installing = new Promise((resolve) => {
      finishInstall = resolve
    })
    mockCommands({
      app_info: { ...INFO, updatesSupported: true },
      check_for_updates: () => updateStatus("available", { version: "0.2.0" }),
      install_update: () => installing,
    })
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))
    emit("update:status", updateStatus("current"))
    const checkButton = await screen.findByRole("button", { name: "Check for updates" })
    await waitFor(() => expect(checkButton).toBeEnabled())
    fireEvent.click(checkButton)
    fireEvent.click(await screen.findByRole("button", { name: "Install" }))

    emit(
      "update:status",
      updateStatus("downloading", {
        version: "0.2.0",
        downloadedBytes: 1_048_576,
        totalBytes: 2_097_152,
      }),
    )
    const progress = await screen.findByRole("progressbar", { name: "Downloading update" })
    expect(progress).toHaveAttribute("aria-valuetext", "1.0 MB of 2.0 MB")

    emit(
      "update:status",
      updateStatus("available", {
        version: "0.2.0",
        revision: 0,
      }),
    )
    expect(progress).toBeInTheDocument()

    emit(
      "update:status",
      updateStatus("downloading", {
        version: "0.2.0",
        downloadedBytes: 1_048_576,
      }),
    )
    expect(progress).not.toHaveAttribute("aria-valuenow")
    expect(within(progress).getByRole("generic")).toHaveAttribute("data-state", "indeterminate")
    finishInstall(updateStatus("installed", { version: "0.2.0" }))
  })

  it("does not restore Install from an equal-revision status snapshot", async () => {
    let resolveStatus!: (status: unknown) => void
    const retainedStatus = new Promise((resolve) => {
      resolveStatus = resolve
    })
    let finishInstall!: (status: unknown) => void
    const installing = new Promise((resolve) => {
      finishInstall = resolve
    })
    mockCommands({
      app_info: { ...INFO, updatesSupported: true },
      get_update_status: () => retainedStatus,
      install_update: () => installing,
    })
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))
    const available = updateStatus("available", { version: "0.2.0" })
    emit("update:status", available)
    fireEvent.click(await screen.findByRole("button", { name: "Install" }))
    expect(await screen.findByText(/Downloading version 0.2.0/i)).toBeInTheDocument()

    await act(async () => resolveStatus(available))
    expect(screen.queryByRole("button", { name: "Install" })).not.toBeInTheDocument()
    expect(screen.getByText(/Downloading version 0.2.0/i)).toBeInTheDocument()

    await act(async () => finishInstall(updateStatus("installed", { version: "0.2.0" })))
  })

  it("surfaces install failures and restarts after a successful retry", async () => {
    mockCommands({
      app_info: { ...INFO, updatesSupported: true },
      check_for_updates: () => updateStatus("available", { version: "0.2.0" }),
      install_update: () =>
        updateStatus("failed", {
          version: "0.2.0",
          message: "The update signature is invalid",
          failureOperation: "install",
        }),
    })
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))
    emit("update:status", updateStatus("current"))
    const checkButton = await screen.findByRole("button", { name: "Check for updates" })
    await waitFor(() => expect(checkButton).toBeEnabled())
    fireEvent.click(checkButton)
    fireEvent.click(await screen.findByRole("button", { name: "Install" }))

    expect(await screen.findByText("The update signature is invalid")).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Try install again" })).toBeEnabled()

    emit("update:status", updateStatus("installed", { version: "0.2.0" }))
    fireEvent.click(await screen.findByRole("button", { name: "Restart to update" }))
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("restart_to_update"))
  })

  it("clears local session data after confirming, and says what went", async () => {
    confirmDialog.mockResolvedValue(true)
    mockCommands({ clear_local_index: 12 })
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "Privacy" }))
    fireEvent.click(await screen.findByRole("button", { name: "Clear index…" }))

    await waitFor(() => expect(confirmDialog).toHaveBeenCalledTimes(1))
    const [message] = confirmDialog.mock.calls[0] as [string]
    expect(message).toMatch(/original transcript files are unchanged/i)
    expect(message).toMatch(/rediscover sessions active in the last 30 days/i)
    expect(message).not.toMatch(/SSH/i)

    await waitFor(() => expect(invoke).toHaveBeenCalledWith("clear_local_index"))
    expect(await screen.findByText(/Cleared 12 sessions/)).toBeInTheDocument()
  })

  it("declining the clear confirmation removes nothing", async () => {
    confirmDialog.mockResolvedValue(false)
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "Privacy" }))
    fireEvent.click(await screen.findByRole("button", { name: "Clear index…" }))

    await waitFor(() => expect(confirmDialog).toHaveBeenCalledTimes(1))
    expect(invoke).not.toHaveBeenCalledWith("clear_local_index")
  })

  it("warns before exporting privacy-scoped diagnostics", async () => {
    confirmDialog.mockResolvedValue(true)
    saveDialog.mockResolvedValue("/tmp/antiburn-diagnostics.json")
    mockCommands({ export_diagnostics: "/tmp/antiburn-diagnostics.json" })
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "Privacy" }))
    fireEvent.click(await screen.findByRole("button", { name: "Export…" }))

    await waitFor(() => expect(confirmDialog).toHaveBeenCalledTimes(1))
    const [message] = confirmDialog.mock.calls[0] as [string]
    expect(message).toMatch(/excludes transcript bodies/i)
    expect(message).toMatch(/derived model, tool, skill, timing, evidence, and error data/i)
    await waitFor(() =>
      expect(saveDialog).toHaveBeenCalledWith({
        defaultPath: "antiburn-diagnostics.json",
        filters: [{ name: "JSON", extensions: ["json"] }],
      }),
    )
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("export_diagnostics", {
        destPath: "/tmp/antiburn-diagnostics.json",
      }),
    )
    expect(await screen.findByText("Diagnostics exported.")).toBeInTheDocument()
  })

  it("does not choose a diagnostics destination when export is declined", async () => {
    confirmDialog.mockResolvedValue(false)
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "Privacy" }))
    fireEvent.click(await screen.findByRole("button", { name: "Export…" }))

    await waitFor(() => expect(confirmDialog).toHaveBeenCalledTimes(1))
    expect(saveDialog).not.toHaveBeenCalled()
    expect(invoke).not.toHaveBeenCalledWith("export_diagnostics", expect.anything())
  })

  it("states the local data-handling contract", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "Privacy" }))

    // The contract's headlines are always on screen as disclosure labels…
    const stored = await screen.findByRole("button", {
      name: "The session index stays on this machine",
    })
    expect(
      screen.getByRole("button", { name: "When your work can leave this machine" }),
    ).toBeInTheDocument()

    // …and each opens into its receipts. Collapsed bodies are unmounted, so
    // the specifics genuinely appear on expansion rather than being hidden.
    fireEvent.click(stored)
    expect(
      await screen.findByText(/may keep session content and derived analysis/i),
    ).toBeInTheDocument()
    expect(
      screen.getByText(/optional Model-based Checks send selected public messages/i),
    ).toBeInTheDocument()
    // Deleting a provider's own files is named as a non-feature rather than
    // left as a silence a reader would have to test for.
    expect(screen.getByText(/antiburn cannot do this, by design/i)).toBeInTheDocument()
  })

  /// The analytics section is the one place this pane describes something
  /// leaving the machine, so it is the one place vagueness would cost the most.
  it("names every field the analytics channel sends, and what it never sends", async () => {
    render(<SettingsView />)
    fireEvent.click(screen.getByRole("tab", { name: "Privacy" }))

    expect(
      await screen.findByRole("switch", { name: "Share product analytics" }),
    ).toBeInTheDocument()
    expect(screen.getByText(/Sends app launches, first-run progress/i)).toHaveTextContent(
      "Never prompts, sessions, source code, filenames, or paths.",
    )

    // What a reader sees without clicking anything: four headlines and
    // nothing else. Collapsed disclosures are unmounted, so this is the
    // entire always-visible contract — worth an assertion of its own, because
    // a label quietly renamed or dropped would otherwise only show up as a
    // missing body far below.
    for (const headline of [
      "Exactly what is sent",
      "How identifiers link events",
      "How the starting default works",
      "What happens after it arrives",
    ]) {
      expect(screen.getByRole("button", { name: headline })).toBeInTheDocument()
    }

    // The complete enumeration, one assertion per field on the wire. The
    // earlier version of this test sampled two of them, which is how five
    // fields went unnamed in the pane while the copy claimed to list them all.
    // `analytics::event::Event` is the other half of this pair, and its
    // `the_wire_payload_is_exactly_these_thirty_one_fields` pins the same number
    // from the Rust side.
    const enumeration = screen.getByRole("button", { name: "Exactly what is sent" })
    fireEvent.click(enumeration)
    // The count sits beside the list it counts. The Rust guard
    // `every_document_that_counts_the_fields_counts_the_same_number` greps
    // this pane for that phrase, so it has to survive edits to this section.
    expect(
      screen.getByText(/schema has thirty-four fields, and these are all of them/i),
    ).toBeInTheDocument()
    for (const field of [
      /the word .desktop./i,
      /a random id for the message, so a retry/i,
      /a random installation id/i,
      /your Cloud user ID \(userId\) for events linked to your account/i,
      /a random id for a window of captured analytics events/i,
      /the event name/i,
      /when it happened/i,
      /when it was delivered/i,
      /your processor architecture/i,
      /a count rounded to a range/i,
      /a short label .* which surface, Settings pane, provider/i,
      /a second such label when an event has two things/i,
      /whether a visible state followed a user or automatic exposure/i,
      /a learned session-limit factor.s plan, mapped to a fixed list/i,
      /that factor.s dollars-per-percent value, reduced to a coarse band/i,
      /how far that factor.s estimate and the provider.s own meter disagree/i,
      /whether a dollars-only estimate landed above or below the provider.s own meter/i,
      /how much of that window.s meter rise no local session could explain/i,
      /whether a reading covered that window.s own end/i,
      /an hourly summary of antiburn’s own CPU, memory, process I\/O/i,
      /up to 16 unknown transcript record type names, sanitized/i,
      /the app version/i,
      /your operating system/i,
    ]) {
      expect(screen.getByText(field)).toBeInTheDocument()
    }
    // And the count itself, because the copy claims a number. A field added to
    // the payload without a line here leaves the pane saying "thirteen" over a
    // list of fourteen, which is the one way this enumeration can lie while
    // every individual assertion above still passes.
    //
    // Anchored on the disclosure's own `aria-controls` rather than on a
    // neighbouring paragraph: the body is a sibling of nothing predictable,
    // and the id is the component's actual contract.
    const body = document.getElementById(enumeration.getAttribute("aria-controls") ?? "")
    expect(body?.querySelectorAll("li")).toHaveLength(34)
    const link = screen.getByText(/only a separate account link/i)
    expect(link).toHaveTextContent(/display name, email address \(even if unverified\)/i)
    expect(link).toHaveTextContent(/email verification status and time, GitHub username/i)
    expect(link).toHaveTextContent(/account time zone and prior Desktop approval status/i)
    expect(link).toHaveTextContent(/restores your account or verifies a change/i)
    expect(link).toHaveTextContent(/only when sending the link for the current sign-in/i)
    expect(link).toHaveTextContent(
      /never saves them in the analytics queue or adds them to usage events/i,
    )
    // The exclusions live in the same body as the list, so a reader checking
    // one against the other does not have to open a second row to find them.
    expect(
      screen.getByText(/file paths, repository or branch names, token counts/i),
    ).toBeInTheDocument()
    expect(
      screen.getByText(/coarse app work intensity and local data volume/i),
    ).toBeInTheDocument()

    // The rest of the receipts, each behind its own label. Opening them is the
    // assertion as much as the text is — a body that failed to mount would
    // read here as missing copy.
    const open = (name: string) => fireEvent.click(screen.getByRole("button", { name }))

    // Keep persistent identity and session timeout disclosures together.
    open("How identifiers link events")
    expect(screen.getByText(/kept across restarts and upgrades/i)).toBeInTheDocument()
    expect(screen.getByText(/months or years/i)).toBeInTheDocument()
    expect(
      screen.getByText(
        /switching analytics off while signed out deletes the current installation ID and pending unlinked events/i,
      ),
    ).toBeInTheDocument()
    expect(
      screen.getByText(/background events do not extend that timeout/i),
    ).toBeInTheDocument()
    expect(
      screen.getByText(/a background-only session has no inactivity timeout/i),
    ).toBeInTheDocument()
    expect(screen.getByText(/roughly when analytics events were captured/i)).toBeInTheDocument()
    expect(
      screen.getByText(/each event waiting to be sent keeps a copy on disk/i),
    ).toBeInTheDocument()
    expect(
      screen.getByText(/after 30 minutes without a user-oriented analytics event/i),
    ).toBeInTheDocument()
    expect(screen.getByText(/when a new installation id is created/i)).toBeInTheDocument()
    expect(screen.getByText(/does not measure a visit or time spent/i)).toBeInTheDocument()
    open("How the starting default works")
    expect(
      screen.getByText(/official release builds start with analytics on/i),
    ).toBeInTheDocument()
    // Retention is the operator's, and the pane says so rather than promising
    // something this build cannot keep.
    open("What happens after it arrives")
    expect(
      screen.getByText(/raw events are retained until the operator deletes them/i),
    ).toBeInTheDocument()
  })

  it("omits analytics settings from a build without analytics", async () => {
    mockCommands({ app_info: { ...INFO, analyticsSupported: false } })
    render(<SettingsView />)
    fireEvent.click(screen.getByRole("tab", { name: "Privacy" }))

    await screen.findByRole("heading", { name: "Privacy" })
    expect(
      screen.queryByRole("switch", { name: "Share product analytics" }),
    ).not.toBeInTheDocument()
    expect(screen.queryByText("Analytics documentation")).not.toBeInTheDocument()
  })

  it("persists an analytics opt-out from Settings", async () => {
    render(<SettingsView />)
    fireEvent.click(screen.getByRole("tab", { name: "Privacy" }))

    const toggle = await screen.findByRole("switch", { name: "Share product analytics" })
    expect(toggle).toBeChecked()
    fireEvent.click(toggle)

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_settings", {
        settings: expect.objectContaining({ analyticsEnabled: false }),
      }),
    )
    expect(
      await screen.findByText(/Antiburn collects no new analytics while signed out/i),
    ).toBeInTheDocument()
  })

  it.each([false, true])(
    "restores the signed-out analytics choice after Cloud sign-out (environment disabled: %s)",
    async (analyticsEnvironmentDisabled) => {
      const signedOut = {
        authEnabled: true,
        status: "signed_out",
        analyticsRequired: false,
        identity: null,
        draft: { screen: "handoff" },
      }
      mockCommands({
        app_info: { ...INFO, cloudEnabled: true, analyticsEnvironmentDisabled },
        get_settings: { ...SETTINGS, analyticsEnabled: false },
        cloud_status: {
          ...signedOut,
          status: "offline",
          analyticsRequired: true,
        },
      })
      render(<SettingsView />)
      fireEvent.click(screen.getByRole("tab", { name: "Privacy" }))
      await screen.findByText("On · Required by your Cloud account")
      expect(
        screen.queryByRole("switch", { name: "Share product analytics" }),
      ).not.toBeInTheDocument()
      const disclosure = screen.getByText(/including events collected before sign-in/i)
      expect(disclosure).toHaveTextContent(/accounts connected before an upgrade/i)
      expect(disclosure).toHaveTextContent(
        /can still send pending linked events and account links/i,
      )
      expect(disclosure).toHaveTextContent(
        /original IDs, but without profile details, even when analytics is off/i,
      )
      emit("cloud:changed", {
        ...signedOut,
        status: "signed_in",
        analyticsRequired: true,
        identity: { id: "test", login: "test" },
      })
      expect(screen.getByText("On · Required by your Cloud account")).toBeInTheDocument()
      expect(
        screen.queryByRole("switch", { name: "Share product analytics" }),
      ).not.toBeInTheDocument()
      emit("cloud:changed", signedOut)
      const toggle = screen.getByRole("switch", { name: "Share product analytics" })
      expect(disclosure).toBeVisible()
      expect(toggle).not.toBeChecked()
      if (analyticsEnvironmentDisabled) expect(toggle).toBeDisabled()
      else expect(toggle).toBeEnabled()
      expect(invoke).not.toHaveBeenCalledWith("set_settings", expect.anything())
    },
  )

  it("offers a local retry when the analytics account check fails", async () => {
    let reads = 0
    mockCommands({
      app_info: { ...INFO, cloudEnabled: true },
      cloud_status: () => {
        if (++reads === 1) throw new Error("Account read failed")
        return {
          authEnabled: true,
          status: "signed_out",
          analyticsRequired: false,
          identity: null,
          draft: { screen: "handoff" },
        }
      },
    })
    render(<SettingsView />)
    fireEvent.click(screen.getByRole("tab", { name: "Privacy" }))

    const retry = await screen.findByRole("button", { name: "Check again" })
    expect(screen.getByText("Could not check your account.")).toBeInTheDocument()
    expect(screen.getByRole("switch", { name: "Share product analytics" })).toBeDisabled()
    fireEvent.click(retry)

    await waitFor(() => expect(invoke).toHaveBeenCalledWith("cloud_status", { retryNow: true }))
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Check again" })).not.toBeInTheDocument(),
    )
    expect(screen.getByRole("switch", { name: "Share product analytics" })).toBeEnabled()
    expect(invoke).not.toHaveBeenCalledWith("set_settings", expect.anything())
  })

  it("shows the process-level analytics opt-out", async () => {
    mockCommands({
      app_info: { ...INFO, analyticsEnvironmentDisabled: true },
    })
    render(<SettingsView />)
    fireEvent.click(screen.getByRole("tab", { name: "Privacy" }))

    const toggle = await screen.findByRole("switch", { name: "Share product analytics" })
    expect(toggle).toBeDisabled()
    expect(toggle).not.toBeChecked()
    expect(
      screen.getByText(/Off for this launch because ANTIBURN_ANALYTICS_ENABLED=false/i),
    ).toBeInTheDocument()
  })

  it("shows where the local database lives", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))

    expect(await screen.findByText(INFO.dataDir)).toBeInTheDocument()
    expect(screen.getByText(INFO.pricingCatalogVersion)).toBeInTheDocument()
  })

  it("states the licence in About without sending anyone to a browser", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))

    expect(await screen.findByText("MIT")).toBeInTheDocument()
    expect(screen.getByText(/free software under the MIT License/)).toBeInTheDocument()
    // This repository is not public yet, so About carries no external link at
    // all rather than links that would open a browser at a 404.
    expect(document.querySelectorAll("a")).toHaveLength(0)
  })

  it("makes the full licence text readable in About, still without links", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))
    fireEvent.click(await screen.findByRole("button", { name: "Open licence text" }))

    // A phrase from the licence body proper, not from any label or summary.
    expect(
      await screen.findByText(/Permission is hereby granted, free of charge/),
    ).toBeInTheDocument()
    // The licence text contains bare URLs; none may become an anchor.
    expect(document.querySelectorAll("a")).toHaveLength(0)
  })

  it("shows the notice in its own view under Legal notices", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))
    fireEvent.click(await screen.findByRole("button", { name: "Open legal notices" }))

    // The NOTICE body is asserted by containment rather than by quoting it
    // here: its text is exempt from the source-boundary scan, this file is
    // not.
    const notices = await screen.findByText(/Copyright \(c\) 2026/)
    expect(notices.textContent).toBe(NOTICE_TEXT.trim())
    expect(document.querySelectorAll("a")).toHaveLength(0)
  })

  it("shows complete third-party notices in its own view", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))
    fireEvent.click(
      await screen.findByRole("button", { name: "Open third-party attributions" }),
    )

    const notices = await screen.findByText(/antiburn third-party notices/)
    expect(notices.textContent).toBe(THIRD_PARTY_NOTICES_TEXT.trim())
    expect(notices).toHaveTextContent("Copyright 2024 The Bitcount Project Authors")
    expect(notices).toHaveTextContent("SIL OPEN FONT LICENSE Version 1.1")
    expect(notices).toHaveTextContent("simple-icons")
    expect(document.querySelectorAll("a")).toHaveLength(0)
  })

  it("lands the reader on the document heading and takes them back to About", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))
    const opener = await screen.findByRole("button", { name: "Open legal notices" })
    fireEvent.click(opener)

    // Focus follows the surface: the button that opened this view no longer
    // exists, so leaving it behind would drop a keyboard reader onto <body>.
    const heading = await screen.findByRole("heading", { name: "Legal notices" })
    expect(heading).toHaveFocus()

    fireEvent.click(screen.getByRole("button", { name: "Back to About" }))

    // Back to the card, with focus on the row that was pressed.
    expect(await screen.findByRole("button", { name: "Open licence text" })).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Open legal notices" })).toHaveFocus()
  })

  it("leaves a document behind when the reader changes section", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))
    fireEvent.click(await screen.findByRole("button", { name: "Open licence text" }))
    expect(await screen.findByRole("heading", { name: "Licence text" })).toBeInTheDocument()

    fireEvent.click(screen.getByRole("tab", { name: "General" }))
    fireEvent.click(screen.getByRole("tab", { name: "About" }))

    // About opens on itself, not on the document somebody read last time.
    expect(await screen.findByRole("heading", { name: "About" })).toBeInTheDocument()
    expect(screen.queryByRole("heading", { name: "Licence text" })).not.toBeInTheDocument()
  })

  it("links About to the privacy pane instead of a support URL", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))
    fireEvent.click(
      await screen.findByRole("button", { name: "Open privacy and data handling" }),
    )

    expect(
      await screen.findByRole("button", { name: "The session index stays on this machine" }),
    ).toBeInTheDocument()
    expect(screen.getByRole("tab", { name: "Privacy" })).toHaveAttribute(
      "aria-selected",
      "true",
    )
  })

  it("opens About on a masthead that names the build", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "About" }))

    expect(await screen.findByText("Version 0.1.0")).toBeInTheDocument()
    // The platform half of the line depends on the host's user agent, which
    // jsdom fakes; the architecture comes from the shell and is asserted.
    expect(screen.getByText(/· aarch64$/)).toBeInTheDocument()
  })

  it("keeps application Quit out of the Settings sidebar", () => {
    render(<SettingsView />)
    expect(screen.queryByRole("button", { name: /quit/i })).toBeNull()
  })

  it("opens on the pane the shell was asked for, when the window is new", async () => {
    let requests = 0
    mockCommands({
      take_settings_pane: () => {
        requests += 1
        return requests === 1 ? "privacy" : null
      },
    })
    render(
      <StrictMode>
        <SettingsView />
      </StrictMode>,
    )

    await waitFor(() =>
      expect(screen.getByRole("tab", { name: "Privacy" })).toHaveAttribute(
        "aria-selected",
        "true",
      ),
    )
    expect(requests).toBe(1)
  })

  it("reveals the exact search control without changing its value", async () => {
    HTMLElement.prototype.scrollIntoView = vi.fn()
    render(<SettingsView />)
    await screen.findByRole("switch", { name: "Start at login" })
    emit("settings:pane", "notifications#sound")
    const sound = await screen.findByRole("switch", { name: "Sound" })
    await waitFor(() => expect(sound).toHaveFocus())
    expect(sound).toHaveAttribute("aria-checked", "true")
    expect(invoke).not.toHaveBeenCalledWith("set_settings", expect.anything())
    fireEvent.click(screen.getByRole("tab", { name: "General" }))
    emit("settings:pane", "notifications#sound")
    await waitFor(() => expect(screen.getByRole("switch", { name: "Sound" })).toHaveFocus())
    expect(invoke).not.toHaveBeenCalledWith("set_settings", expect.anything())
  })

  it.each(
    (["macos", "windows", "linux"] as const).flatMap((os) =>
      SETTINGS_PANES.map((pane) => ({ os, ...pane })),
    ),
  )(
    "connects rendered $label Settings destinations to search on $os",
    async ({ os, id: expectedPane, label }) => {
      platform.mac = os === "macos"
      platform.other = os === "linux" ? "linux" : "windows"
      HTMLElement.prototype.scrollIntoView = vi.fn()
      mockCommands({ app_info: { ...INFO, updatesSupported: true } })
      const { container } = render(<SettingsView />)
      await screen.findByRole("switch", { name: "Start at login" })
      const catalog = searchApp("", os)
      const seen = new Set<string>()
      expect(screen.getAllByRole("tab").map((tab) => tab.textContent!.trim())).toEqual(
        SETTINGS_PANES.map((pane) => pane.label),
      )
      const tab = screen.getByRole("tab", { name: label })
      const result = searchApp(`${label} settings`, os)[0]!
      expect(result.target.kind, label).toBe("setting")
      if (result.target.kind !== "setting") throw new Error("Missing Settings destination")
      const { pane } = resolveSettingsSearchTarget(result.target)
      expect(pane).toBe(expectedPane)
      fireEvent.click(tab)
      expect(screen.getByRole("tabpanel")).toHaveAttribute("id", `${pane}-panel`)
      emit("settings:pane", pane)
      await waitFor(() => expect(tab).toHaveAttribute("aria-selected", "true"))
      for (const row of container.querySelectorAll<HTMLElement>("[data-settings-control]")) {
        const control = row.dataset.settingsControl!
        expect(seen.has(control), control).toBe(false)
        seen.add(control)
        const matches = catalog.filter(
          ({ target }) => target.kind === "setting" && target.control === control,
        )
        expect(matches, control).toHaveLength(1)
        const match = matches[0]!
        const visibleLabel =
          row.querySelector(":scope > button[aria-expanded]")?.getAttribute("aria-label") ??
          row.querySelector(
            ":scope > label, :scope > p, :scope > span, :scope > div > h2, :scope > div > h3, :scope > div > button[aria-expanded] > span",
          )?.textContent
        expect(match.label, control).toBe(visibleLabel)
        expect(searchApp(visibleLabel!, os).some(({ id }) => id === match.id)).toBe(true)
      }
      const controls = catalog.filter(
        ({ target }) =>
          target.kind === "setting" &&
          target.control &&
          resolveSettingsSearchTarget(target).pane === expectedPane,
      )
      fireEvent.click(
        screen.getByRole("tab", { name: expectedPane === "general" ? "About" : "General" }),
      )
      for (const { target } of controls) {
        if (target.kind !== "setting") throw new Error("Unexpected target")
        const { pane, control } = resolveSettingsSearchTarget(target)
        emit("settings:pane", `${pane}#${control}`)
        await waitFor(() => {
          const row = container.querySelector(`[data-settings-control="${control}"]`)
          expect(row, control).not.toBeNull()
          expect(row!.contains(document.activeElement), control).toBe(true)
        })
        const row = container.querySelector<HTMLElement>(
          `[data-settings-control="${control}"]`,
        )!
        const visibleLabel =
          row.querySelector(":scope > button[aria-expanded]")?.getAttribute("aria-label") ??
          row.querySelector(
            ":scope > label, :scope > p, :scope > span, :scope > div > h2, :scope > div > h3, :scope > div > button[aria-expanded] > span",
          )?.textContent
        const match = catalog.find(
          ({ target }) => target.kind === "setting" && target.control === control,
        )!
        if (row.hasAttribute("data-settings-focus-self")) {
          expect(control).toBe("checkModelUsage")
          expect(match.label).toBe("Model usage")
          expect(visibleLabel).toBe("Model-based checks")
          expect(row).toHaveFocus()
          expect(
            within(row).queryByRole("button", { name: "Model usage" }),
          ).not.toBeInTheDocument()
        } else expect(match.label, control).toBe(visibleLabel)
        seen.add(control!)
        const dialog = screen.queryByRole("dialog")
        if (dialog) {
          fireEvent.click(within(dialog).getByRole("button", { name: /^Cancel$/ }))
          await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument())
        }
      }
      expect([...seen].sort()).toEqual(
        controls.map(({ target }) => (target.kind === "setting" ? target.control! : "")).sort(),
      )
      expect(invoke).not.toHaveBeenCalledWith("set_settings", expect.anything())
      for (const command of [
        "save_system_one_connection",
        "switch_system_one_connection",
        "test_system_one_connection",
        "refresh_system_one_limits",
        "remove_system_one_credential",
        "remove_system_one_connection",
        "retry_system_one_connection_operation",
        "list_ollama_models",
      ])
        expect(invoke).not.toHaveBeenCalledWith(command, expect.anything())
      platform.other = "windows"
    },
  )

  it("focuses unavailable-build explanations without changing settings", async () => {
    HTMLElement.prototype.scrollIntoView = vi.fn()
    mockCommands({ app_info: { ...INFO, analyticsSupported: false, updatesSupported: false } })
    const { container } = render(<SettingsView />)
    await screen.findByRole("switch", { name: "Start at login" })
    for (const [pane, control] of [
      ["privacy", "analytics"],
      ["about", "automaticUpdates"],
    ]) {
      emit("settings:pane", `${pane}#${control}`)
      await waitFor(() =>
        expect(container.querySelector(`[data-settings-control="${control}"]`)).toHaveFocus(),
      )
    }
    expect(invoke).not.toHaveBeenCalledWith("set_settings", expect.anything())
  })

  it("moves an already-open window to a requested pane", async () => {
    render(<SettingsView />)

    await screen.findByRole("switch", { name: "Start at login" })
    emit("settings:pane", "privacy")

    await waitFor(() =>
      expect(screen.getByRole("tab", { name: "Privacy" })).toHaveAttribute(
        "aria-selected",
        "true",
      ),
    )
  })

  it("resets the shared content viewport to the top when the pane changes", async () => {
    const { container } = render(<SettingsView />)

    await screen.findByRole("switch", { name: "Start at login" })
    const viewport = container.querySelector(".ui-scroll-viewport") as HTMLDivElement
    viewport.scrollTop = 240

    fireEvent.click(screen.getByRole("tab", { name: "About" }))

    expect(viewport.scrollTop).toBe(0)
  })

  it("ignores a pane id it does not recognize rather than rendering nothing", async () => {
    render(<SettingsView />)

    await screen.findByRole("switch", { name: "Start at login" })
    emit("settings:pane", "account")

    expect(screen.getByRole("tab", { name: "General" })).toHaveAttribute(
      "aria-selected",
      "true",
    )
  })
})

/**
 * Window chrome and shortcuts.
 *
 * On macOS the native title bar is hidden and a frontend strip is the window's
 * drag handle; everywhere else the native bar stays and no strip renders.
 * `isMacOS` is mocked mutably because jsdom has no operating system to ask.
 */
describe("SettingsView — window chrome", () => {
  beforeEach(() => {
    invoke.mockReset()
    openDialog.mockReset()
    confirmDialog.mockReset()
    closeWindow.mockReset()
    platform.mac = false
    listeners.clear()
    delete document.documentElement.dataset["theme"]
    mockCommands()
  })

  it("renders the drag strip on macOS, empty and inert", async () => {
    platform.mac = true
    const { container } = render(<SettingsView />)
    await screen.findByRole("switch", { name: "Start at login" })

    const strip = container.querySelector("[data-tauri-drag-region]")
    expect(strip).not.toBeNull()
    // A drag starts only when the mousedown lands on the strip itself, so it
    // must never grow children that would eat the drag.
    expect(strip).toBeEmptyDOMElement()
    expect(strip).toHaveAttribute("aria-hidden", "true")
  })

  it("renders no drag strip where the native title bar exists", async () => {
    const { container } = render(<SettingsView />)
    await screen.findByRole("switch", { name: "Start at login" })

    expect(container.querySelector("[data-tauri-drag-region]")).toBeNull()
  })

  it("closes the window on ⌘W so the shell can destroy it", async () => {
    render(<SettingsView />)
    await screen.findByRole("switch", { name: "Start at login" })

    fireEvent.keyDown(document, { key: "w", metaKey: true })

    await waitFor(() => expect(closeWindow).toHaveBeenCalledTimes(1))
  })

  it("does not close on Escape: a settings window is not a modal", async () => {
    render(<SettingsView />)
    await screen.findByRole("switch", { name: "Start at login" })

    fireEvent.keyDown(document, { key: "Escape" })

    expect(closeWindow).not.toHaveBeenCalled()
  })

  it("keeps CLI in its own release-visible pane and routes search to Details", async () => {
    render(<SettingsView />)
    await screen.findByRole("switch", { name: "Start at login" })
    expect(screen.queryByText("Antiburn CLI")).not.toBeInTheDocument()
    expect(INFO.debugBuild).toBe(false)
    fireEvent.click(screen.getByRole("tab", { name: "CLI" }))
    expect(await screen.findByRole("heading", { name: "CLI" })).toBeInTheDocument()
    expect(screen.getByText("Antiburn CLI")).toBeInTheDocument()
    expect(screen.queryByRole("switch", { name: "Start at login" })).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole("tab", { name: "General" }))
    emit("settings:pane", "cli#cliCommand")
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Technical details" })).toHaveFocus(),
    )
    expect(invoke).not.toHaveBeenCalledWith("test_cli_installation")
    expect(invoke).not.toHaveBeenCalledWith("repair_cli_installation")
  })

  it.each([false, true])(
    "checks the debug skill only when its profile supports it: %s",
    async (supported) => {
      platform.mac = true
      mockCommands({
        app_info: { ...INFO, debugBuild: true, debugSkillSupported: supported },
        take_settings_pane: "cli",
        get_cli_install_state: {
          runtime: {
            executable: "/example/cli",
            version: "1.0.0",
            sha256: "a".repeat(64),
            deliveryProtocols: ["delivery-v1"],
          },
          diagnostic: null,
          terminal: null,
        },
        get_local_tools_status: {
          revision: 1,
          phase: "ready",
          cliInstalled: true,
          cliTested: true,
          skillInstalled: true,
          reason: null,
          terminal: null,
        },
      })
      render(<SettingsView />)
      await screen.findByText("CLI installed")
      if (supported) {
        expect(await screen.findByText("Debug skill installed")).toBeVisible()
      } else {
        expect(invoke).not.toHaveBeenCalledWith("get_local_tools_status")
      }
    },
  )

  it("orders the sidebar with setup first and the explanatory panes last", async () => {
    render(<SettingsView />)
    await screen.findByRole("switch", { name: "Start at login" })

    expect(screen.getAllByRole("tab").map((tab) => tab.textContent)).toEqual([
      "General",
      "Agents",
      "Sessions",
      "Checks",
      "Notifications",
      "Usage",
      "Appearance",
      "CLI",
      "Privacy",
      "About",
    ])
  })
})

/**
 * Notifications.
 *
 * The pane's whole job is to let a reader decide what may interrupt them, so
 * these tests check the two-level gate and the same honesty rule the Updates
 * pane follows: no control over a notification this build could never post.
 */
describe("SettingsView — notifications", () => {
  beforeEach(() => {
    invoke.mockReset()
    openDialog.mockReset()
    confirmDialog.mockReset()
    listeners.clear()
    delete document.documentElement.dataset["theme"]
    mockCommands()
  })

  it("names the events that trigger automatic notifications", async () => {
    mockCommands({ app_info: { ...INFO, updatesSupported: true } })
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "Notifications" }))

    expect(await screen.findByRole("switch", { name: "Notify me" })).toBeChecked()
    expect(
      screen.getByText(/before automatic updates and when usage reaches a milestone/i),
    ).toBeInTheDocument()
    expect(screen.getByText(/on macOS.*when disk space is low/i)).toBeInTheDocument()
    const fiveHour = screen.getByRole("group", {
      name: "Five-hour milestone thresholds",
    })
    expect(within(fiveHour).getAllByRole("checkbox")).toHaveLength(20)
    const five = within(fiveHour).getByRole("checkbox", { name: "5%" })
    const ten = within(fiveHour).getByRole("checkbox", { name: "10%" })
    expect(five).toHaveAttribute("aria-checked", "false")
    expect(five.querySelector('[aria-hidden="true"]')).toHaveClass("bg-input-fill")
    expect(five.querySelector('[aria-hidden="true"]')).not.toHaveClass("bg-accent-fill")
    expect(ten).toHaveAttribute("aria-checked", "true")
    expect(ten.querySelector('[aria-hidden="true"]')).toHaveClass("bg-accent-fill")
    expect(ten.querySelector('[aria-hidden="true"]')).not.toHaveClass("bg-input-fill")
    expect(
      screen.getByRole("group", { name: "Weekly milestone thresholds" }),
    ).toBeInTheDocument()
    // The milestone rows state when live refresh permits notifications.
    expect(
      screen.getByText(/fire only while Settings → Usage is set to refresh/i),
    ).toBeInTheDocument()
  })

  it("shows a test notification through the shell", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "Notifications" }))
    fireEvent.click(await screen.findByRole("button", { name: "Show test" }))

    await waitFor(() => expect(invoke).toHaveBeenCalledWith("post_test_notification"))
  })

  it("posts a sample of one kind from the debug row", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "Notifications" }))
    fireEvent.click(await screen.findByRole("button", { name: "Milestone" }))

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("post_sample_notification", {
        kind: "usageMilestone",
      }),
    )
  })

  it("persists an individual five-percent milestone choice", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "Notifications" }))
    const group = await screen.findByRole("group", {
      name: "Five-hour milestone thresholds",
    })
    const five = within(group).getByRole("checkbox", { name: "5%" })
    expect(five).toHaveAttribute("aria-checked", "false")

    fireEvent.click(five)
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_settings", {
        settings: {
          ...SETTINGS,
          milestones5h: [5, ...SETTINGS.milestones5h],
        },
      }),
    )
    expect(five).toHaveAttribute("aria-checked", "true")
    expect(five.querySelector('[aria-hidden="true"]')).toHaveClass("bg-accent-fill")
  })

  it("selects and clears every milestone in one window class", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "Notifications" }))
    const group = await screen.findByRole("group", {
      name: "Weekly milestone thresholds",
    })

    fireEvent.click(within(group).getByRole("button", { name: "Select all" }))
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_settings", {
        settings: {
          ...SETTINGS,
          milestonesWeekly: [
            5, 10, 15, 20, 25, 30, 35, 40, 45, 50, 55, 60, 65, 70, 75, 80, 85, 90, 95, 100,
          ],
        },
      }),
    )

    fireEvent.click(within(group).getByRole("button", { name: "Clear all" }))
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_settings", {
        settings: {
          ...SETTINGS,
          milestonesWeekly: [],
        },
      }),
    )
  })

  it("persists the master switch", async () => {
    render(<SettingsView />)

    fireEvent.click(screen.getByRole("tab", { name: "Notifications" }))
    fireEvent.click(await screen.findByRole("switch", { name: "Notify me" }))

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_settings", {
        settings: { ...SETTINGS, notificationsEnabled: false },
      }),
    )
  })
})

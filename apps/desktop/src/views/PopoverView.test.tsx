import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { PopoverView } from "./PopoverView"
import type { StorageHealthPayload } from "../lib/ipc"
import * as SnoozedBurnChecks from "../lib/snoozedBurnChecks"

/**
 * The popover's flow, driven entirely through the mocked command layer.
 *
 * These are the tests that would catch a rename on either side of the IPC
 * boundary: every assertion names a command and the arguments it is called
 * with, so a shell-side signature change fails here rather than at runtime.
 */

const invoke = vi.hoisted(() => vi.fn())
const confirmDialog = vi.hoisted(() => vi.fn())
const saveDialog = vi.hoisted(() => vi.fn())
const openDialog = vi.hoisted(() => vi.fn())
/** Shell event handlers the view subscribed to, by event name. */
const listeners = vi.hoisted(() => new Map<string, ((event: { payload: unknown }) => void)[]>())

vi.mock("@tauri-apps/api/core", () => ({ invoke, isTauri: () => true }))
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    listeners.set(name, [...(listeners.get(name) ?? []), handler])
    return () => {
      listeners.set(
        name,
        (listeners.get(name) ?? []).filter((each) => each !== handler),
      )
    }
  }),
}))
vi.mock("@tauri-apps/plugin-dialog", () => ({
  confirm: confirmDialog,
  save: saveDialog,
  open: openDialog,
}))

const platform = vi.hoisted(() => ({ mac: false }))
vi.mock("../lib/platform", async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>()
  return { ...actual, isMacOS: () => platform.mac }
})

const hudPreference = vi.hoisted(() => ({
  enabled: false,
  overlayVisible: false,
  popoverVisible: false,
}))
const overlayVisibilityRead = vi.hoisted(() => vi.fn())
vi.mock("../lib/overlayWindow", async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>()
  return {
    ...actual,
    isCurrentWindowVisible: async () => hudPreference.popoverVisible,
    isFloatingHudEnabled: () => hudPreference.enabled,
    isOverlayWindowVisible: overlayVisibilityRead,
  }
})

/** Push a shell event at whatever subscribed to it. */
function emit(name: string, payload: unknown) {
  act(() => (listeners.get(name) ?? []).forEach((handler) => handler({ payload })))
}

const SETTINGS = {
  theme: "system" as const,
  activityWindowDays: 7,
  sessionDataRetentionDays: 30,
  launchAtLogin: false,
  autoUpdate: true,
  discoveryPaused: false,
  liveUsageEnabled: true,
  liveUsageStarted: true,
  liveUsageHiddenProviders: [],
  disabledAgents: [],
  // `UsageLimitsBar.test.tsx` covers the expanded state.
  overviewLimitsExpanded: false,
}

const SCAN_STATUS = {
  running: false,
  completedAgents: 11,
  totalAgents: 11,
  sessions: 4,
  finishedAt: new Date(Date.now() - 120_000).toISOString(),
  cancelled: false,
  error: null,
  agents: [],
}

/** Wrap one row as the projection bridge's `session:updated` payload. */
function sessionUpdate(
  entry: Record<string, unknown>,
  facets: Record<string, boolean> = { metadata: true },
) {
  return {
    seq: 1,
    session: {
      environmentKey: entry.wslDistro ? `wsl:${String(entry.wslDistro)}` : "native",
      agent: entry.agent,
      sessionId: entry.sessionId,
    },
    facets: {
      metadata: false,
      title: false,
      analysis: false,
      usage: false,
      checks: false,
      limits: false,
      ...facets,
    },
    entry,
  }
}

function activityEntry(overrides: Record<string, unknown> = {}) {
  return {
    agent: "claude-code",
    sessionId: "session-abc-123",
    repo: "widgets",
    timestamp: new Date(Date.now() - 60_000).toISOString(),
    isActive: false,
    surface: "cli",
    wslDistro: null,
    title: "Wire the tray popover",
    hasForkParent: false,
    forkChildCount: 0,
    cost: {
      totalUsd: 1.25,
      inputUsd: 0.5,
      outputUsd: 0.5,
      cacheReadUsd: 0.15,
      cacheWriteUsd: 0.1,
    },
    models: ["claude-opus-4-6"],
    ...overrides,
  }
}

const USAGE_WINDOW = {
  tokensIn: 1_000,
  tokensOut: 200,
  cacheRead: 50,
  estimatedUsd: 1.25,
  sessionCount: 1,
}

const PROVIDER_USAGE = {
  providers: [
    {
      provider: "anthropic",
      accountKey: null,
      displayName: "Anthropic",
      state: "estimated",
      staleness: "fresh",
      windows: {
        today: USAGE_WINDOW,
        week: USAGE_WINDOW,
        monthToDate: USAGE_WINDOW,
        last30Days: USAGE_WINDOW,
      },
      agents: [],
      lastActivityAt: "2027-01-15T07:59:00Z",
    },
  ],
  generatedAt: "2027-01-15T08:00:00Z",
}

const LIVE_FORECAST = {
  unavailableReason: "sparseHistory",
  confidence: null,
  consumptionRate: null,
  paceRatio: null,
  paceTrend: null,
  runwayAt: null,
  usedToday: null,
}

// Use a different provider from the local spend fixture. The limits bar uses
// live readings, so only Codex gets a pill. This verifies that a live reading
// does not require local spend.
const LIVE_USAGE = {
  providers: [
    {
      provider: "openai",
      accountKey: null,
      displayName: "Codex",
      support: "live",
      freshness: "fresh",
      sourceLabel: "Asked Codex directly",
      observedAt: "2027-01-15T07:58:00Z",
      windows: [
        {
          id: "seven-day",
          role: "primaryLong",
          kind: "weekly",
          scopeModel: null,
          usedPercent: 40,
          startsAt: null,
          resetsAt: null,
          elapsedFraction: null,
          hasNonzeroUsageInCurrentPeriod: false,
          forecast: LIVE_FORECAST,
        },
      ],
      extraUsage: null,
      resetCredits: null,
      plan: null,
    },
  ],
  errors: [],
  meters: [{ provider: "openai", displayName: "Codex", shown: true }],
  generatedAt: "2027-01-15T08:00:00Z",
}

const HEALTHY_STORAGE = { failing: false, message: null }

function repositoryPayload(overrides: Record<string, unknown> = {}) {
  return {
    key: "/home/avery/code/widgets",
    repoName: "widgets",
    fullName: "avery/widgets",
    status: "accessible",
    repoRoot: "/home/avery/code/widgets",
    suspectedPath: null,
    worktreeCount: 1,
    sessionCount: 3,
    wslDistro: null,
    enabled: true,
    ...overrides,
  }
}

function mockCommands(overrides: Record<string, unknown> = {}) {
  invoke.mockImplementation((command: string, args?: unknown) => {
    if (command in overrides) {
      const result = overrides[command]
      return result instanceof Error ? Promise.reject(result) : Promise.resolve(result)
    }
    switch (command) {
      case "app_info":
        return Promise.resolve({ appVersion: "0.1.0", debugBuild: true })
      case "get_settings":
        return Promise.resolve(SETTINGS)
      case "list_recent_sessions":
        return Promise.resolve([activityEntry()])
      case "get_provider_usage":
        return Promise.resolve(PROVIDER_USAGE)
      case "get_live_usage":
      case "refresh_live_usage":
        return Promise.resolve(LIVE_USAGE)
      case "get_session_limit_allocations":
        return Promise.resolve({ generatedAt: "2027-01-15T08:00:00Z", allocations: [] })
      case "get_scan_status":
      case "scan_now":
      case "cancel_scan":
        return Promise.resolve(SCAN_STATUS)
      case "set_settings":
        return Promise.resolve((args as Record<string, unknown> | undefined)?.["settings"])
      case "list_scan_roots":
      case "default_scan_roots":
      case "list_repositories":
      case "set_repository_enabled":
        return Promise.resolve([])
      case "get_storage_health":
        return Promise.resolve(HEALTHY_STORAGE)
      case "set_popover_height":
        return Promise.resolve(true)
      case "show_popover_peek":
        return Promise.resolve({
          generation: 1,
          target: (args as { target: unknown }).target,
        })
      default:
        return Promise.resolve(null)
    }
  })
}

describe("PopoverView", () => {
  beforeEach(() => {
    hudPreference.popoverVisible = true
    invoke.mockReset()
    confirmDialog.mockReset()
    saveDialog.mockReset()
    openDialog.mockReset()
    listeners.clear()
    Reflect.deleteProperty(window, "__ANTIBURN_WINDOW_GENERATION__")
    Object.defineProperty(HTMLElement.prototype, "scrollTo", {
      configurable: true,
      value(this: HTMLElement, options: ScrollToOptions | number, y?: number) {
        this.scrollTop = typeof options === "number" ? (y ?? 0) : (options.top ?? 0)
        this.dispatchEvent(new Event("scroll"))
      },
    })
    mockCommands()
  })

  it("reports content readiness after activity and cached usage settle", async () => {
    hudPreference.popoverVisible = false
    let resolveEntries: ((entries: unknown[]) => void) | null = null
    let resolveUsage: ((usage: unknown) => void) | null = null
    const entries = new Promise<unknown[]>((resolve) => {
      resolveEntries = resolve
    })
    const usage = new Promise<unknown>((resolve) => {
      resolveUsage = resolve
    })
    Object.defineProperty(window, "__ANTIBURN_WINDOW_GENERATION__", {
      configurable: true,
      value: 7,
    })
    mockCommands({ list_recent_sessions: entries, get_provider_usage: usage })

    render(<PopoverView />)

    await act(async () => {
      resolveEntries?.([])
      await Promise.resolve()
    })
    expect(invoke).not.toHaveBeenCalledWith("popover_content_ready", { generation: 7 })

    await act(async () => {
      resolveUsage?.(PROVIDER_USAGE)
      await Promise.resolve()
    })
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("popover_content_ready", { generation: 7 }),
    )
    expect(
      invoke.mock.calls.filter(([command]) => command === "popover_content_ready"),
    ).toHaveLength(1)

    emit("popover:shown", undefined)
    await act(async () => Promise.resolve())
    expect(
      invoke.mock.calls.filter(([command]) => command === "popover_content_ready"),
    ).toHaveLength(1)
  })

  it("does not flash stored session checks while snoozes are loading or unavailable", async () => {
    const hook = vi
      .spyOn(SnoozedBurnChecks, "useSnoozedBurnChecks")
      .mockReturnValue({ status: "loading", records: [] })
    const view = render(<PopoverView />)
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("list_recent_sessions", expect.anything()),
    )
    expect(screen.queryByText("Wire the tray popover")).toBeNull()
    expect(screen.queryByText(/7 checks found issues/)).toBeNull()

    hook.mockReturnValue({ status: "error", records: [] })
    view.rerender(<PopoverView />)
    expect(screen.getByText("Activity is unavailable.")).toBeVisible()
    hook.mockRestore()
  })

  it("renders the backend limit allocation for a session row", async () => {
    mockCommands({
      get_settings: { ...SETTINGS, sessionBadgeMetric: "weeklyPercent" },
      get_session_limit_allocations: {
        generatedAt: "2027-01-15T08:00:00Z",
        allocations: [
          {
            agent: "claude-code",
            sessionId: "session-abc-123",
            wslDistro: null,
            provider: "anthropic",
            displayName: "Claude",
            accountKey: "work",
            metric: "weekly",
            windowId: "weekly",
            percent: 12.345,
            confidence: "learned",
          },
        ],
      },
    })

    render(<PopoverView />)

    expect(await screen.findByText("12.3%")).toHaveAttribute(
      "data-session-limit-window",
      "weekly",
    )
    expect(invoke).toHaveBeenCalledWith("get_session_limit_allocations")
  })

  it("refreshes cached allocations after an offline cohort setting changes", async () => {
    const settings = {
      ...SETTINGS,
      liveUsageEnabled: false,
      disabledAgents: [],
    }
    mockCommands({ get_settings: settings })
    render(<PopoverView />)
    await screen.findByText("Wire the tray popover")
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("get_session_limit_allocations"))
    const allocationCallsBefore = invoke.mock.calls.filter(
      ([command]) => command === "get_session_limit_allocations",
    ).length
    const currentTime = Date.now()
    const now = vi.spyOn(Date, "now").mockReturnValue(currentTime + 30_001)

    try {
      emit("settings:changed", { ...settings, activityWindowDays: 30 })
      await waitFor(() =>
        expect(
          invoke.mock.calls.filter(([command]) => command === "get_session_limit_allocations"),
        ).toHaveLength(allocationCallsBefore + 1),
      )
    } finally {
      now.mockRestore()
    }
  })

  it("keeps the last allocation when a refresh fails", async () => {
    const allocationSummary = {
      generatedAt: "2027-01-15T08:00:00Z",
      allocations: [
        {
          agent: "claude-code",
          sessionId: "session-abc-123",
          wslDistro: null,
          provider: "anthropic",
          displayName: "Claude",
          accountKey: null,
          metric: "weekly",
          windowId: "weekly",
          percent: 12.5,
          confidence: "learned",
        },
      ],
    }
    mockCommands({
      get_settings: { ...SETTINGS, sessionBadgeMetric: "weeklyPercent" },
      get_session_limit_allocations: allocationSummary,
    })
    const baseInvoke = invoke.getMockImplementation()!
    let allocationRefreshFails = false
    invoke.mockImplementation((command: string, args?: unknown) => {
      if (command === "get_session_limit_allocations" && allocationRefreshFails) {
        return Promise.reject(new Error("temporary allocation failure"))
      }
      return baseInvoke(command, args)
    })
    render(<PopoverView />)
    expect(await screen.findByText("12.5%")).toBeInTheDocument()
    const allocationCallsBefore = invoke.mock.calls.filter(
      ([command]) => command === "get_session_limit_allocations",
    ).length

    allocationRefreshFails = true
    emit("popover:shown", undefined)

    await waitFor(() =>
      expect(
        invoke.mock.calls.filter(([command]) => command === "get_session_limit_allocations")
          .length,
      ).toBeGreaterThan(allocationCallsBefore),
    )
    expect(screen.getByText("12.5%")).toBeInTheDocument()
  })

  it("retries a failed hidden content report when the popover appears", async () => {
    hudPreference.popoverVisible = false
    Object.defineProperty(window, "__ANTIBURN_WINDOW_GENERATION__", {
      configurable: true,
      value: 7,
    })
    const baseInvoke = invoke.getMockImplementation()
    let contentReadyCalls = 0
    invoke.mockImplementation((command: string, args?: unknown) => {
      if (command === "popover_content_ready") {
        contentReadyCalls += 1
        return contentReadyCalls === 1
          ? Promise.reject(new Error("renderer not available"))
          : Promise.resolve(null)
      }
      return baseInvoke?.(command, args)
    })

    render(<PopoverView />)
    await waitFor(() => expect(contentReadyCalls).toBe(1))
    await act(async () => Promise.resolve())

    emit("popover:shown", undefined)
    await waitFor(() => expect(contentReadyCalls).toBe(2))
  })

  it("retries once when reveal arrives during a report that later fails", async () => {
    Object.defineProperty(window, "__ANTIBURN_WINDOW_GENERATION__", {
      configurable: true,
      value: 7,
    })
    const baseInvoke = invoke.getMockImplementation()
    let rejectFirstReport: ((error: Error) => void) | null = null
    let contentReadyCalls = 0
    invoke.mockImplementation((command: string, args?: unknown) => {
      if (command === "popover_content_ready") {
        contentReadyCalls += 1
        if (contentReadyCalls === 1) {
          return new Promise((_resolve, reject) => {
            rejectFirstReport = reject
          })
        }
        return Promise.resolve(null)
      }
      return baseInvoke?.(command, args)
    })

    render(<PopoverView />)
    await waitFor(() => expect(contentReadyCalls).toBe(1))
    emit("popover:shown", undefined)
    expect(contentReadyCalls).toBe(1)

    await act(async () => {
      rejectFirstReport?.(new Error("renderer not available"))
      await Promise.resolve()
    })
    await waitFor(() => expect(contentReadyCalls).toBe(2))
  })

  it("lists the sessions the shell reports for the stored window", async () => {
    render(<PopoverView />)

    expect(await screen.findByText("Wire the tray popover")).toBeInTheDocument()
    expect(invoke).toHaveBeenCalledWith("list_recent_sessions", { windowDays: 7 })
    // The cost pill's wording is derived here from the payload's components;
    // the shell sends values, never copy.
    expect(screen.getByLabelText("Estimated cost $1.25")).toBeInTheDocument()
  })

  it("reads hygiene only while visible and refreshes it on return", async () => {
    hudPreference.popoverVisible = false
    mockCommands({ list_recent_sessions: [activityEntry({ isActive: true })] })
    render(<PopoverView />)
    const card = () => screen.getByText("Active session").closest(".session-card")
    await screen.findByText("Active session")
    expect(card()).not.toHaveClass("activity-row-active")
    const reads = () =>
      invoke.mock.calls.filter(([command]) => command === "get_session_hygiene")
    expect(reads()).toHaveLength(0)
    emit("popover:shown", undefined)
    await waitFor(() => expect(reads()).toHaveLength(1))
    expect(card()).toHaveClass("activity-row-active")
    emit("popover:hidden", undefined)
    emit("checks:report-changed", null)
    await act(async () => Promise.resolve())
    expect(reads()).toHaveLength(1)
    expect(card()).not.toHaveClass("activity-row-active")
    emit("popover:shown", undefined)
    await waitFor(() => expect(reads()).toHaveLength(2))
  })

  it("keeps hygiene requests stable when a session ages out of the current list", async () => {
    const currentTime = Date.parse("2027-01-15T08:00:00Z")
    const now = vi.spyOn(Date, "now").mockReturnValue(currentTime)
    const agingEntry = activityEntry({
      sessionId: "session-aging-out",
      title: "Aging out soon",
      timestamp: new Date(currentTime - (3 * 60 * 60 * 1000 - 10_000)).toISOString(),
    })
    const recentEntry = activityEntry({
      sessionId: "session-stays-current",
      title: "Still current",
      timestamp: new Date(currentTime - 60_000).toISOString(),
    })
    mockCommands({ list_recent_sessions: [agingEntry, recentEntry] })
    const view = render(<PopoverView />)

    try {
      await screen.findByText("Aging out soon")
      await screen.findByText("Still current")
      await waitFor(() =>
        expect(
          invoke.mock.calls.filter(([command]) => command === "get_session_hygiene"),
        ).toHaveLength(1),
      )

      now.mockReturnValue(currentTime + 30_000)
      emit("popover:shown", undefined)

      await waitFor(() =>
        expect(
          invoke.mock.calls.filter(([command]) => command === "list_recent_sessions"),
        ).toHaveLength(2),
      )
      await waitFor(() => expect(screen.queryByText("Aging out soon")).not.toBeInTheDocument())

      expect(screen.getByText("Still current")).toBeInTheDocument()
      expect(
        invoke.mock.calls.filter(([command]) => command === "get_session_hygiene"),
      ).toHaveLength(1)
    } finally {
      view.unmount()
      now.mockRestore()
    }
  })

  it("opens the main window at the selected session without loading popover detail", async () => {
    render(<PopoverView />)

    fireEvent.click(await screen.findByText("Wire the tray popover"))

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("open_main_window_session", {
        sessionVisit: expect.any(String),
        target: {
          agent: "claude-code",
          sessionId: "session-abc-123",
          wslDistro: null,
        },
      }),
    )
    expect(screen.getByText("Wire the tray popover")).toBeInTheDocument()
    expect(screen.queryByRole("heading", { name: "Session Detail" })).not.toBeInTheDocument()
    expect(invoke).not.toHaveBeenCalledWith("get_session_analysis", expect.anything())
  })

  it("opens the full session list in the main window", async () => {
    render(<PopoverView />)

    fireEvent.click(
      await screen.findByRole("button", { name: "Open all sessions in main window" }),
    )

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("open_main_window_section", {
        section: "activity",
      }),
    )
  })

  it("preserves WSL identity when opening a session in the main window", async () => {
    mockCommands({
      list_recent_sessions: [activityEntry({ wslDistro: "Ubuntu-24.04" })],
    })
    render(<PopoverView />)

    fireEvent.click(await screen.findByText("Wire the tray popover"))

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("open_main_window_session", {
        sessionVisit: expect.any(String),
        target: {
          agent: "claude-code",
          sessionId: "session-abc-123",
          wslDistro: "Ubuntu-24.04",
        },
      }),
    )
  })

  it("updates the one row a session:updated event names, without re-listing", async () => {
    render(<PopoverView />)
    await screen.findByText("Wire the tray popover")

    const listCallsBefore = invoke.mock.calls.filter(
      ([command]) => command === "list_recent_sessions",
    ).length
    const allocationCallsBefore = invoke.mock.calls.filter(
      ([command]) => command === "get_session_limit_allocations",
    ).length

    emit(
      "session:updated",
      sessionUpdate({
        ...activityEntry(),
        modelRuns: [{ model: "claude-fable-5", thinkingMode: "high" }],
      }),
    )

    expect(await screen.findByLabelText(/Models: claude-fable-5\/high\./)).toBeInTheDocument()
    expect(
      invoke.mock.calls.filter(([command]) => command === "list_recent_sessions"),
    ).toHaveLength(listCallsBefore)
    await act(async () => Promise.resolve())
    expect(
      invoke.mock.calls.filter(([command]) => command === "get_session_limit_allocations"),
    ).toHaveLength(allocationCallsBefore)
  })

  it("keeps a row's high-cost flag after a session:updated event replaces it", async () => {
    const cheapEntries = Array.from({ length: 7 }, (_, i) =>
      activityEntry({
        sessionId: `session-cheap-${i}`,
        title: `Cheap session ${i}`,
        cost: {
          totalUsd: 0.1,
          inputUsd: 0.05,
          outputUsd: 0.03,
          cacheReadUsd: 0.01,
          cacheWriteUsd: 0.01,
        },
      }),
    )
    const expensiveEntry = activityEntry({
      cost: { totalUsd: 10, inputUsd: 5, outputUsd: 3, cacheReadUsd: 1, cacheWriteUsd: 1 },
    })
    mockCommands({ list_recent_sessions: [expensiveEntry, ...cheapEntries] })

    render(<PopoverView />)
    await screen.findByText("Wire the tray popover")
    expect(await screen.findByLabelText(/higher than usual/i)).toBeInTheDocument()

    emit(
      "session:updated",
      sessionUpdate({
        ...expensiveEntry,
        modelRuns: [{ model: "claude-fable-5", thinkingMode: "high" }],
      }),
    )

    expect(await screen.findByLabelText(/Models: claude-fable-5\/high\./)).toBeInTheDocument()
    // The row is rebuilt from the pushed payload alone, so its high-cost flag
    // must be recomputed against the cohort rather than defaulting to false.
    expect(screen.getByLabelText(/higher than usual/i)).toBeInTheDocument()
  })

  it("leaves the list unchanged when a session:updated event names an unknown session", async () => {
    render(<PopoverView />)
    await screen.findByText("Wire the tray popover")

    emit(
      "session:updated",
      sessionUpdate({
        ...activityEntry({ sessionId: "session-unknown" }),
        modelRuns: [{ model: "claude-fable-5", thinkingMode: "high" }],
      }),
    )

    expect(screen.queryByText("fable-5/high")).not.toBeInTheDocument()
    expect(screen.getByText("Wire the tray popover")).toBeInTheDocument()
  })

  it("folds Usage and limits together above the session viewport", async () => {
    render(<PopoverView />)

    const summary = await screen.findByRole("region", { name: "Usage and spend" })
    expect(summary).not.toHaveAttribute("title")
    const foldTarget = summary.parentElement
    expect(foldTarget).toContainElement(screen.getByTestId("usage-limits-bar"))
    expect(foldTarget?.firstElementChild).toContainElement(
      screen.getByTestId("usage-limits-bar"),
    )
    expect(foldTarget?.children[1]).toBe(summary)
    expect(foldTarget?.children).toHaveLength(2)
    const sessionViewport = foldTarget?.parentElement?.nextElementSibling
    expect(sessionViewport).not.toHaveClass("[&>section]:pt-1")
    expect(
      await screen.findByRole("button", { name: "Open all sessions in main window" }),
    ).toBeVisible()
    expect(foldTarget?.parentElement?.children).toHaveLength(1)
  })

  it("keeps spend figures visible when the provider row is absent", async () => {
    const emptyLiveUsage = {
      ...LIVE_USAGE,
      providers: [],
      errors: [],
      meters: [],
    }
    mockCommands({
      get_live_usage: emptyLiveUsage,
      refresh_live_usage: emptyLiveUsage,
    })
    render(<PopoverView />)

    expect(await screen.findByRole("region", { name: "Usage and spend" })).toBeInTheDocument()
    expect(screen.queryByTestId("usage-limits-bar")).not.toBeInTheDocument()
    expect(screen.queryByTestId("burn-check-headline")).toBeNull()
  })

  it("does not request Burn Checks reports in the popover", async () => {
    render(<PopoverView />)

    await screen.findByText("Wire the tray popover")

    expect(invoke).not.toHaveBeenCalledWith("get_checks_report", expect.anything())
    expect(invoke).not.toHaveBeenCalledWith("cancel_checks_report", expect.anything())
  })

  it("shows the API pricing caveat when a live account reports a subscription", async () => {
    mockCommands({
      get_live_usage: {
        ...LIVE_USAGE,
        providers: LIVE_USAGE.providers.map((provider) => ({
          ...provider,
          plan: { name: "plus", tier: null },
        })),
      },
    })
    render(<PopoverView />)

    expect(
      await screen.findByTitle(
        "You're on subscription, so these are just estimated dollar values.",
      ),
    ).toHaveAccessibleName("Usage and spend")
  })

  it("records coarse session context and passes the random visit to navigation", async () => {
    render(<PopoverView />)

    const row = await screen.findByText("Wire the tray popover")
    invoke.mockClear()
    fireEvent.click(row)

    const notes = invoke.mock.calls.filter(([name]) => name === "note_interaction")
    expect(notes).toHaveLength(1)
    const interaction = (notes[0]?.[1] as { interaction: { visit: string } }).interaction
    expect(interaction).toEqual({
      kind: "popoverSessionOpened",
      visit: expect.stringMatching(/^[0-9a-f-]{36}$/),
      context: {
        agent: "claude-code",
        environment: "native",
        activity: expect.stringMatching(/^(active|inactive)$/),
        sessionKind: "session",
        entryRoute: "popover",
        recency: expect.any(String),
        checkBadge: expect.any(String),
      },
    })
    expect(invoke).toHaveBeenCalledWith("open_main_window_session", {
      target: expect.objectContaining({ agent: "claude-code" }),
      sessionVisit: interaction.visit,
    })
  })

  it("asks for provider usage with the reader own offset and shows the usage-limits bar", async () => {
    render(<PopoverView />)

    expect(await screen.findByTestId("usage-limits-bar")).toBeInTheDocument()
    // "Today" and "this month" are the reader's calendar days, so the offset
    // travels with the request rather than being guessed shell-side.
    expect(invoke).toHaveBeenCalledWith("get_provider_usage", {
      utcOffsetMinutes: -new Date().getTimezoneOffset(),
    })
    expect(screen.getByRole("img", { name: /^Codex at 40 percent\b/ })).toBeInTheDocument()
  })

  it("conceals the provider preview when the Activity list scrolls", async () => {
    render(<PopoverView />)
    await screen.findByText("Wire the tray popover")
    fireEvent.mouseEnter(await screen.findByRole("img", { name: /^Codex at 40 percent\b/ }))
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("show_popover_peek", expect.anything()),
    )

    const viewport = screen
      .getByRole("region", { name: "Sessions" })
      .querySelector<HTMLElement>(".ui-scroll-viewport")!
    viewport.scrollTop = 20
    fireEvent.scroll(viewport)

    await waitFor(() => expect(invoke).toHaveBeenCalledWith("hide_popover_peek"))
  })

  it("requests a provider preview after the pointer rests on its trigger", async () => {
    render(<PopoverView />)

    const trigger = await screen.findByRole("img", { name: /^Codex at 40 percent\b/ })
    vi.useFakeTimers()
    try {
      fireEvent.mouseEnter(trigger)

      await act(() => vi.advanceTimersByTimeAsync(149))
      expect(invoke).not.toHaveBeenCalledWith("show_popover_peek", expect.anything())

      await act(() => vi.advanceTimersByTimeAsync(1))
      expect(invoke).toHaveBeenCalledWith("show_popover_peek", {
        target: {
          kind: "provider",
          provider: "openai",
          utcOffsetMinutes: -new Date().getTimezoneOffset(),
        },
        anchor: expect.any(Object),
        initialPresentation: {
          kind: "provider",
          summary: { ...PROVIDER_USAGE, providers: [] },
          live: LIVE_USAGE,
        },
      })
    } finally {
      vi.useRealTimers()
    }
  })

  it("does not navigate when a provider dial is clicked", async () => {
    render(<PopoverView />)

    const trigger = await screen.findByRole("img", { name: /^Codex at 40 percent\b/ })
    fireEvent.click(trigger)

    expect(screen.queryByRole("heading", { name: "Usage" })).not.toBeInTheDocument()
    expect(screen.getByRole("region", { name: "Sessions" })).toBeInTheDocument()
  })

  it("conceals an active provider preview before expanding the limits bar", async () => {
    render(<PopoverView />)

    const trigger = await screen.findByRole("img", { name: /^Codex at 40 percent\b/ })
    fireEvent.mouseEnter(trigger)
    fireEvent.click(screen.getByRole("button", { name: "Expand usage limits" }))

    expect(invoke).toHaveBeenCalledWith("hide_popover_peek")
    expect(screen.getByRole("button", { name: "Collapse usage limits" })).toBeInTheDocument()
  })

  it("shows cached limits and sessions while the provider refresh is still running", async () => {
    let finishRefresh: (() => void) | null = null
    const baseInvoke = invoke.getMockImplementation()!
    invoke.mockImplementation((command: string, args?: unknown) => {
      if (command !== "refresh_live_usage") return baseInvoke(command, args)
      return new Promise((resolve) => {
        finishRefresh = () => resolve(LIVE_USAGE)
      })
    })

    render(<PopoverView />)

    expect(await screen.findByTestId("usage-limits-bar")).toBeInTheDocument()
    expect(screen.getByText("Wire the tray popover")).toBeInTheDocument()
    expect(screen.getByRole("status")).toBeInTheDocument()

    await act(async () => {
      finishRefresh?.()
      await Promise.resolve()
    })
  })

  it("omits the legacy footer and keeps a programmatic activity heading", async () => {
    render(<PopoverView />)

    const heading = await screen.findByRole("heading", { name: "Activity" })
    expect(heading).toHaveClass("sr-only")
    expect(heading).toHaveFocus()
    expect(screen.queryByRole("button", { name: "Open settings" })).not.toBeInTheDocument()
    expect(screen.queryByText(/antiburn v0\.1\.0/)).not.toBeInTheDocument()
    expect(invoke).not.toHaveBeenCalledWith("app_info")
  })

  it("still shows a live-only pill on a fresh day with zero local spend anywhere", async () => {
    // The bug this fixes: the row used to be driven by local spend, so a
    // fresh day with none — even for a provider that never has any, like
    // Codex here — fell through to an empty-row fallback despite Codex's own
    // live reading sitting right there in `get_live_usage`.
    mockCommands({ get_provider_usage: { ...PROVIDER_USAGE, providers: [] } })
    render(<PopoverView />)

    await screen.findByText("Wire the tray popover")
    expect(screen.getByTestId("usage-limits-bar")).toBeInTheDocument()
    expect(screen.getByRole("img", { name: /^Codex at 40 percent\b/ })).toBeInTheDocument()
    expect(screen.queryByText("No live limits")).not.toBeInTheDocument()
  })

  it("withholds the usage-limits bar entirely when no provider has a limit to show", async () => {
    const noLiveUsage = { providers: [], errors: [], meters: [], generatedAt: "" }
    mockCommands({ get_live_usage: noLiveUsage, refresh_live_usage: noLiveUsage })
    render(<PopoverView />)

    await screen.findByText("Wire the tray popover")
    expect(screen.queryByTestId("usage-limits-bar")).not.toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Open settings" })).not.toBeInTheDocument()
  })

  it("persists the usage-limits toggle through set_settings, and opens the meters", async () => {
    render(<PopoverView />)
    await screen.findByTestId("usage-limits-bar")

    fireEvent.click(screen.getByRole("button", { name: "Expand usage limits" }))

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_settings", {
        settings: expect.objectContaining({ overviewLimitsExpanded: true }),
      }),
    )
    // The pill row stays put and the meters drop below it, so the bar keeps
    // its seat in both states.
    expect(
      await screen.findByRole("button", { name: "Collapse usage limits" }),
    ).toBeInTheDocument()
    expect(screen.getByTestId("usage-limits-bar")).toBeInTheDocument()
    expect(screen.getByRole("region", { name: "Usage limits" })).toBeInTheDocument()
    expect(screen.getByRole("group", { name: "Codex" })).toBeInTheDocument()
  })

  it("shows a spinner beside the toggle while a usage refresh is in flight", async () => {
    let resolveSecondLoad: (() => void) | null = null
    let liveCalls = 0
    invoke.mockImplementation((command: string, args?: unknown) => {
      if (command === "get_live_usage") return Promise.resolve(LIVE_USAGE)
      if (command === "refresh_live_usage") {
        liveCalls += 1
        // The first refresh settles so the view reaches its resting state.
        // The second refresh stays open so the test can observe the spinner.
        if (liveCalls === 1) return Promise.resolve(LIVE_USAGE)
        return new Promise((resolve) => {
          resolveSecondLoad = () => resolve(LIVE_USAGE)
        })
      }
      switch (command) {
        case "get_settings":
          return Promise.resolve(SETTINGS)
        case "list_recent_sessions":
          return Promise.resolve([activityEntry()])
        case "get_provider_usage":
          return Promise.resolve(PROVIDER_USAGE)
        case "get_storage_health":
          return Promise.resolve(HEALTHY_STORAGE)
        case "list_repositories":
          return Promise.resolve([])
        case "set_settings":
          return Promise.resolve((args as Record<string, unknown> | undefined)?.["settings"])
        default:
          return Promise.resolve(null)
      }
    })

    render(<PopoverView />)
    await screen.findByTestId("usage-limits-bar")
    expect(screen.queryByRole("status")).not.toBeInTheDocument()

    emit("popover:shown", undefined)
    await waitFor(() => expect(resolveSecondLoad).not.toBeNull())
    expect(screen.getByRole("status")).toBeInTheDocument()

    await act(async () => {
      resolveSecondLoad?.()
      await Promise.resolve()
    })
    await waitFor(() => expect(screen.queryByRole("status")).not.toBeInTheDocument())
  })

  it("refreshes usage on the shell’s popover-shown signal, independent of any scan", async () => {
    render(<PopoverView />)
    await screen.findByTestId("usage-limits-bar")

    const callsBeforeShown = invoke.mock.calls.filter(
      ([command]) => command === "refresh_live_usage",
    ).length
    const allocationCallsBeforeShown = invoke.mock.calls.filter(
      ([command]) => command === "get_session_limit_allocations",
    ).length

    // `popover:shown` carries no payload — it is a pure signal, unlike the
    // scan events, which carry a status.
    emit("popover:shown", undefined)

    await waitFor(() =>
      expect(
        invoke.mock.calls.filter(([command]) => command === "refresh_live_usage").length,
      ).toBeGreaterThan(callsBeforeShown),
    )
    await waitFor(() =>
      expect(
        invoke.mock.calls.filter(([command]) => command === "get_session_limit_allocations")
          .length,
      ).toBeGreaterThan(allocationCallsBeforeShown),
    )
    // Not riding the scan pipeline: no scan command was ever asked for.
    expect(invoke).not.toHaveBeenCalledWith("scan_now", expect.anything())
  })

  it("refetches the session list on the shell's popover-shown signal, as a defence against a missed scan event", async () => {
    render(<PopoverView />)
    await screen.findByText("Wire the tray popover")

    const listCallsBeforeShown = invoke.mock.calls.filter(
      ([command]) => command === "list_recent_sessions",
    ).length

    emit("popover:shown", undefined)

    await waitFor(() =>
      expect(
        invoke.mock.calls.filter(([command]) => command === "list_recent_sessions").length,
      ).toBeGreaterThan(listCallsBeforeShown),
    )
    expect(invoke).toHaveBeenCalledWith("list_recent_sessions", { windowDays: 7 })
  })

  it("never renders the first-run flow, whatever the flag says", async () => {
    // The first-run welcome card lives in the main window's Overview, and the
    // shell hides the menu-bar icon until the first run finishes. A popover
    // that could still draw it would be a second, unreachable copy.
    mockCommands({ get_settings: { ...SETTINGS } })
    render(<PopoverView />)

    await screen.findByText("Wire the tray popover")
    expect(
      screen.queryByRole("heading", { name: "Stop hitting your token limits." }),
    ).not.toBeInTheDocument()
  })
})

/**
 * Attention banners.
 *
 * Every case here starts from a signal the shell actually reports — a
 * repository the system refuses to open, a database that rejected a write.
 * There is no test for a speculative banner because there is no speculative
 * banner.
 */
describe("PopoverView — attention banners", () => {
  beforeEach(() => {
    hudPreference.popoverVisible = true
    invoke.mockReset()
    confirmDialog.mockReset()
    saveDialog.mockReset()
    openDialog.mockReset()
    listeners.clear()
    mockCommands()
  })

  it("says nothing when nothing is wrong", async () => {
    mockCommands({ list_repositories: [repositoryPayload()] })
    render(<PopoverView />)

    await screen.findByText("Wire the tray popover")
    expect(screen.queryByRole("status")).not.toBeInTheDocument()
  })

  it("surfaces a blocked repository, and Review opens Settings on Sessions", async () => {
    mockCommands({
      list_repositories: [repositoryPayload({ status: "permission_denied" })],
    })
    render(<PopoverView />)

    const banner = await screen.findByRole("status")
    expect(banner).toHaveTextContent(/blocking antiburn from reading widgets/i)

    fireEvent.click(screen.getByRole("button", { name: "Review" }))

    // Not just "open Settings": the banner lands the reader on the pane
    // that can do something about what it reported.
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("open_settings_window", { pane: "sessions" }),
    )
    expect(invoke).not.toHaveBeenCalledWith("open_main_window_section", expect.anything())
  })

  it("reads the repository list on first paint rather than waiting for a scan", async () => {
    // A blocked repository is precisely the case where a scan may never
    // complete, so the banner cannot depend on one finishing.
    mockCommands({
      list_repositories: [repositoryPayload({ status: "permission_denied" })],
    })
    render(<PopoverView />)

    await screen.findByRole("status")
    expect(invoke).toHaveBeenCalledWith("list_repositories")
  })

  it("stays dismissed once the reader waves it away", async () => {
    mockCommands({
      list_repositories: [repositoryPayload({ status: "permission_denied" })],
    })
    render(<PopoverView />)

    await screen.findByRole("status")
    fireEvent.click(screen.getByRole("button", { name: /^Dismiss the/ }))

    await waitFor(() => expect(screen.queryByRole("status")).not.toBeInTheDocument())

    // A membership change re-reads the repository list; the banner must not
    // come back from the dead because of it.
    emit("session:index-changed", { seq: 2, cause: "scan_pass" })
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("list_repositories"))
    expect(screen.queryByRole("status")).not.toBeInTheDocument()
  })

  it.each(["sessionIndex", "scanResults"] as const)(
    "retries a %s storage failure with a scan",
    async (operation) => {
      mockCommands({
        get_storage_health: {
          failing: true,
          operation,
          message: "The scan could not save data: disk full",
        },
      })
      render(<PopoverView />)

      const banner = await screen.findByRole("status")
      expect(banner).toHaveTextContent(/disk full/)
      if (operation === "sessionIndex") {
        expect(banner).toHaveTextContent(/Nothing already indexed is lost/)
      }

      fireEvent.click(screen.getByRole("button", { name: "Retry" }))
      await waitFor(() => expect(invoke).toHaveBeenCalledWith("scan_now"))
    },
  )

  it("keeps Retry after a provider fetch fails and clears the warning on shell recovery", async () => {
    const message = "Provider usage history could not be saved. Free some disk space and retry"
    mockCommands({
      get_storage_health: { failing: true, operation: "providerUsageHistory", message },
      refresh_live_usage: {
        ...LIVE_USAGE,
        providers: [],
        errors: [
          {
            source: "codex-usage-fetch",
            provider: "openai",
            displayName: "Codex",
            category: "unavailable",
          },
        ],
      },
    })
    render(<PopoverView />)

    expect(within(await screen.findByRole("status")).getByText(message)).toBeVisible()
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("refresh_live_usage", expect.anything()),
    )
    invoke.mockClear()

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Retry" }))
    })
    expect(invoke).toHaveBeenCalledWith("refresh_live_usage", expect.anything())
    expect(invoke).not.toHaveBeenCalledWith("scan_now")
    const banner = screen.getByRole("status")
    expect(banner).toHaveTextContent(message)
    expect(within(banner).getByRole("button", { name: "Retry" })).toBeVisible()

    emit("storage:health", HEALTHY_STORAGE)
    expect(screen.queryByText(message)).not.toBeInTheDocument()
  })

  it("opens Usage settings instead of offering Retry when live usage is disabled", async () => {
    const message = "Provider usage history could not be saved"
    mockCommands({
      get_settings: { ...SETTINGS, liveUsageEnabled: false },
      get_storage_health: { failing: true, operation: "providerUsageHistory", message },
    })
    render(<PopoverView />)

    const banner = await screen.findByRole("status")
    expect(banner).toHaveTextContent(message)
    expect(within(banner).queryByRole("button", { name: "Retry" })).not.toBeInTheDocument()
    fireEvent.click(within(banner).getByRole("button", { name: "Usage settings" }))
    expect(invoke).toHaveBeenCalledWith("open_settings_window", { pane: "usage" })

    emit("settings:changed", SETTINGS)
    expect(within(banner).getByRole("button", { name: "Retry" })).toBeVisible()
    expect(banner).toHaveTextContent(message)
  })

  it("offers only Dismiss when the only enabled provider needs a new sign-in", async () => {
    const message = "Provider usage history could not be saved"
    const liveUsage = {
      ...LIVE_USAGE,
      providers: [],
      meters: [{ ...LIVE_USAGE.meters[0], detection: "signInRequired" }],
    }
    mockCommands({
      get_live_usage: liveUsage,
      refresh_live_usage: liveUsage,
      get_storage_health: { failing: true, operation: "providerUsageHistory", message },
    })
    render(<PopoverView />)

    const banner = await screen.findByRole("status")
    expect(banner).toHaveTextContent(message)
    expect(within(banner).getAllByRole("button")).toEqual([
      within(banner).getByRole("button", { name: "Dismiss the storage warning" }),
    ])
    fireEvent.click(within(banner).getByRole("button", { name: "Dismiss the storage warning" }))
    expect(screen.queryByText(message)).not.toBeInTheDocument()
  })

  it("keeps Retry when the provider can save a cached reading", async () => {
    const message = "Provider usage history could not be saved"
    const [provider] = LIVE_USAGE.providers
    const liveUsage = {
      ...LIVE_USAGE,
      providers: [{ ...provider, accountKey: "opaque-account", freshness: "stale" }],
      meters: [{ ...LIVE_USAGE.meters[0], detection: "signInRequired" }],
      errors: [
        {
          source: "codex-usage-fetch",
          provider: "openai",
          displayName: "Codex",
          category: "authentication",
          detail: "signInRequired",
        },
      ],
    }
    mockCommands({
      get_live_usage: liveUsage,
      refresh_live_usage: liveUsage,
      get_storage_health: { failing: true, operation: "providerUsageHistory", message },
    })
    render(<PopoverView />)

    const banner = await screen.findByRole("status")
    expect(within(banner).getByRole("button", { name: "Retry" })).toBeVisible()
  })

  it("takes the storage banner away when the shell reports a recovery", async () => {
    mockCommands({
      get_storage_health: {
        failing: true,
        message: "The session index could not be written: disk full",
      },
    })
    render(<PopoverView />)

    await screen.findByRole("status")

    emit("storage:health", { failing: false, message: null })

    await waitFor(() => expect(screen.queryByRole("status")).not.toBeInTheDocument())
  })

  it("shows a recovered-then-failed store again, even after a dismissal", async () => {
    mockCommands({
      get_storage_health: {
        failing: true,
        message: "The session index could not be written: disk full",
      },
    })
    render(<PopoverView />)

    await screen.findByRole("status")
    fireEvent.click(screen.getByRole("button", { name: /^Dismiss the/ }))
    await waitFor(() => expect(screen.queryByRole("status")).not.toBeInTheDocument())

    // Recovery clears the dismissal, so the *next* failure is not silent.
    emit("storage:health", { failing: false, message: null })
    emit("storage:health", {
      failing: true,
      message: "The scan bookkeeping could not be written: database is locked",
    })

    expect(await screen.findByRole("status")).toHaveTextContent(/database is locked/)
  })

  it("keeps the same warning dismissed and shows a different active warning", async () => {
    const warning: StorageHealthPayload = {
      failing: true,
      operation: "sessionIndex",
      message: "The session index could not be saved",
      revision: 1,
    }
    mockCommands({ get_storage_health: warning })
    render(<PopoverView />)

    await screen.findByRole("status")
    fireEvent.click(screen.getByRole("button", { name: "Dismiss the storage warning" }))
    emit("storage:health", warning)
    expect(screen.queryByRole("status")).not.toBeInTheDocument()

    // A recovery can arrive out of order. A later revision is a new warning.
    emit("storage:health", { ...warning, revision: 3 })
    expect(screen.getByRole("status")).toHaveTextContent("The session index could not be saved")
    fireEvent.click(screen.getByRole("button", { name: "Dismiss the storage warning" }))

    emit("storage:health", {
      failing: true,
      operation: "providerUsageHistory",
      message: "Provider usage history could not be saved",
      revision: 4,
    })
    expect(screen.getByRole("status")).toHaveTextContent(
      "Provider usage history could not be saved",
    )
  })

  it("ignores older storage health reads and events", async () => {
    let resolveInitialHealth!: (storage: StorageHealthPayload) => void
    const initialHealth = new Promise<StorageHealthPayload>((resolve) => {
      resolveInitialHealth = resolve
    })
    mockCommands({ get_storage_health: initialHealth })
    render(<PopoverView />)

    const warning: StorageHealthPayload = {
      failing: true,
      operation: "providerUsageHistory",
      message: "Provider usage history could not be saved",
      revision: 3,
    }
    emit("storage:health", warning)
    await act(async () => {
      resolveInitialHealth({ ...HEALTHY_STORAGE, revision: 1 })
    })
    await screen.findByText("Wire the tray popover")
    expect(screen.getByRole("status")).toHaveTextContent(
      "Provider usage history could not be saved",
    )

    emit("storage:health", { ...HEALTHY_STORAGE, revision: 2 })
    emit("storage:health", HEALTHY_STORAGE)
    expect(screen.getByRole("status")).toHaveTextContent(
      "Provider usage history could not be saved",
    )
  })
})

describe("PopoverView — window behaviour", () => {
  beforeEach(() => {
    invoke.mockReset()
    confirmDialog.mockReset()
    saveDialog.mockReset()
    openDialog.mockReset()
    listeners.clear()
    mockCommands()
  })

  it("dismisses the popover on Escape", async () => {
    render(<PopoverView />)
    await screen.findByText("Wire the tray popover")

    fireEvent.keyDown(document, { key: "Escape" })

    await waitFor(() => expect(invoke).toHaveBeenCalledWith("hide_popover"))
  })

  it.each(["metaKey", "ctrlKey"])(
    "opens Settings with %s+comma from the popover",
    async (modifier) => {
      render(<PopoverView />)
      await screen.findByText("Wire the tray popover")

      fireEvent.keyDown(document, { key: ",", [modifier]: true })

      await waitFor(() =>
        expect(invoke).toHaveBeenCalledWith("open_settings_window", { pane: null }),
      )
    },
  )
})

describe("PopoverView — floating HUD restore", () => {
  beforeEach(() => {
    invoke.mockReset()
    confirmDialog.mockReset()
    saveDialog.mockReset()
    openDialog.mockReset()
    listeners.clear()
    mockCommands()
    platform.mac = false
    hudPreference.enabled = false
    hudPreference.overlayVisible = false
    hudPreference.popoverVisible = false
    overlayVisibilityRead.mockReset()
    overlayVisibilityRead.mockImplementation(async () => hudPreference.overlayVisible)
  })

  it("keeps the stored HUD hidden before the popover is shown", async () => {
    platform.mac = true
    hudPreference.enabled = true
    render(<PopoverView />)

    await screen.findByText("Wire the tray popover")
    expect(invoke).not.toHaveBeenCalledWith("open_overlay_window", { origin: "automatic" })
  })

  it("reopens the stored HUD when the hidden popover appears", async () => {
    platform.mac = true
    hudPreference.enabled = true
    render(<PopoverView />)
    await screen.findByText("Wire the tray popover")

    hudPreference.popoverVisible = true
    emit("popover:shown", null)

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("open_overlay_window", { origin: "automatic" }),
    )
  })

  it("restores the stored HUD when the popover opened before its listener attached", async () => {
    platform.mac = true
    hudPreference.enabled = true
    hudPreference.popoverVisible = true
    render(<PopoverView />)

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("open_overlay_window", { origin: "automatic" }),
    )
  })

  it("does not show a stored HUD that is already visible", async () => {
    platform.mac = true
    hudPreference.enabled = true
    hudPreference.overlayVisible = true
    hudPreference.popoverVisible = true
    render(<PopoverView />)

    await waitFor(() => expect(overlayVisibilityRead).toHaveBeenCalled())
    expect(invoke).not.toHaveBeenCalledWith("open_overlay_window", { origin: "automatic" })
  })

  it("does not restore an off preference", async () => {
    platform.mac = true
    render(<PopoverView />)
    await screen.findByText("Wire the tray popover")
    expect(invoke).not.toHaveBeenCalledWith("open_overlay_window", { origin: "automatic" })
  })

  it("does not restore the HUD outside macOS", async () => {
    hudPreference.enabled = true
    render(<PopoverView />)
    await screen.findByText("Wire the tray popover")
    expect(invoke).not.toHaveBeenCalledWith("open_overlay_window")
  })
})

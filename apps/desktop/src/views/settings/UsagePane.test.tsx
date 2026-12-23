import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import type * as HudIsland from "../../lib/hudIsland"
import type * as Ipc from "../../lib/ipc"
import type {
  AppSettings,
  LiveUsageMeterPayload,
  LiveUsageSourceErrorPayload,
  LiveUsageSummaryPayload,
  LiveUsageWindowPayload,
} from "../../lib/ipc"
import { HUD_ISLAND_OFF } from "../../lib/hudIsland"
import { UsagePane } from "./UsagePane"

const getLiveUsage = vi.hoisted(() => vi.fn())
const refreshLiveUsage = vi.hoisted(() => vi.fn())
const onLiveUsageChanged = vi.hoisted(() => vi.fn(async () => () => {}))
const startLiveUsage = vi.hoisted(() => vi.fn(async () => ({}) as AppSettings))

const platform = vi.hoisted(() => ({ mac: false }))
vi.mock("../../lib/platform", async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>()
  return { ...actual, isMacOS: () => platform.mac }
})

const openOverlayWindow = vi.hoisted(() => vi.fn(async () => {}))
const hideOverlayWindow = vi.hoisted(() => vi.fn(async () => {}))
const setFloatingHudEnabled = vi.hoisted(() => vi.fn())
const hudVisibility = vi.hoisted(() => ({
  visible: false,
  listeners: new Set<() => void>(),
}))
vi.mock("../../lib/overlayWindow", async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>()
  class HudVisibilitySession {
    getSnapshot = () => hudVisibility.visible
    subscribe = (listener: () => void) => {
      hudVisibility.listeners.add(listener)
      return () => hudVisibility.listeners.delete(listener)
    }
    set = (visible: boolean) => {
      emitHudVisibility(visible)
      setFloatingHudEnabled(visible)
      void (visible ? openOverlayWindow() : hideOverlayWindow())
    }
  }
  return {
    ...actual,
    HudVisibilitySession,
    openOverlayWindow,
    hideOverlayWindow,
    setFloatingHudEnabled,
  }
})

const hudIsland = vi.hoisted(() => ({
  isHudIslandAvailable: vi.fn(async () => false),
  getHudIslandState: vi.fn(),
  setHudIsland: vi.fn(),
  onHudIslandState: vi.fn(async () => () => {}),
}))
vi.mock("../../lib/hudIsland", async () => {
  const actual = await vi.importActual<typeof HudIsland>("../../lib/hudIsland")
  return { ...actual, ...hudIsland }
})

vi.mock("../../lib/ipc", async () => {
  const actual = await vi.importActual<typeof Ipc>("../../lib/ipc")
  return {
    ...actual,
    getLiveUsage,
    refreshLiveUsage,
    onLiveUsageChanged,
    startLiveUsage,
  }
})

const SETTINGS = { liveUsageEnabled: false } as unknown as AppSettings

function summary(overrides: Partial<LiveUsageSummaryPayload> = {}): LiveUsageSummaryPayload {
  return { providers: [], errors: [], meters: [], generatedAt: "", ...overrides }
}

function pane(settings: Partial<AppSettings> = {}, update = vi.fn()) {
  render(
    <UsagePane
      settings={{ ...SETTINGS, liveUsageStarted: true, ...settings } as AppSettings}
      update={update}
      loaded
    />,
  )
  return update
}

function emitHudVisibility(visible: boolean) {
  hudVisibility.visible = visible
  for (const listener of hudVisibility.listeners) listener()
}

describe("UsagePane", () => {
  beforeEach(() => {
    getLiveUsage.mockReset()
    getLiveUsage.mockResolvedValue(summary())
    refreshLiveUsage.mockReset()
    refreshLiveUsage.mockResolvedValue(summary())
    onLiveUsageChanged.mockClear()
    startLiveUsage.mockClear()
    startLiveUsage.mockResolvedValue({} as AppSettings)
    platform.mac = false
  })

  it("names both consequences of the one switch", async () => {
    // A switch with two effects has to say both, or turning it off for one
    // reason surprises the reader with the other: it makes readings possible
    // at all *and* it lets milestone notifications fire.
    pane()
    const row = screen.getByText("Keep my plan limits current").closest("div")!
    expect(row).toHaveTextContent(
      /asks providers directly, using your coding tools.? sign-ins/i,
    )
    expect(row).toHaveTextContent(/turning this off hides limits and stops milestone alerts/i)
  })

  it("keeps asking while on screen and stops when it leaves", async () => {
    vi.useFakeTimers()
    try {
      const { unmount } = render(
        <UsagePane settings={SETTINGS as AppSettings} update={vi.fn()} loaded />,
      )
      // The subscribe path awaits the event listener before its first ask.
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0)
      })
      expect(refreshLiveUsage).toHaveBeenCalledTimes(1)
      await act(async () => {
        await vi.advanceTimersByTimeAsync(60_000)
      })
      expect(refreshLiveUsage).toHaveBeenCalledTimes(2)
      unmount()
      await act(async () => {
        await vi.advanceTimersByTimeAsync(120_000)
      })
      expect(refreshLiveUsage).toHaveBeenCalledTimes(2)
    } finally {
      vi.useRealTimers()
    }
  })

  it("writes the preference through when the switch moves", async () => {
    const update = pane({ liveUsageStarted: true })
    fireEvent.click(screen.getByRole("switch", { name: /keep my plan limits current/i }))
    await waitFor(() => expect(update).toHaveBeenCalledWith({ liveUsageEnabled: true }))
    await waitFor(() => expect(refreshLiveUsage).toHaveBeenCalled())
  })

  it("shows the switch off when enabled but not yet started", () => {
    // `liveUsageEnabled` defaults to true, but nothing has run until a reader
    // passes the first-run gate (or skips it). The switch must read as off,
    // not on with nothing behind it.
    pane({ liveUsageEnabled: true, liveUsageStarted: false })
    expect(
      screen.getByRole("switch", { name: /keep my plan limits current/i }),
    ).not.toBeChecked()
  })

  it("keeps provider switches off until live usage has started", async () => {
    getLiveUsage.mockResolvedValue(
      summary({ meters: [{ provider: "anthropic", displayName: "Claude", shown: true }] }),
    )
    pane({ liveUsageEnabled: true, liveUsageStarted: false })

    expect(await screen.findByRole("switch", { name: "Show Claude meter" })).toBeDisabled()
  })

  it("starts live usage once when turning the switch on before it has started", async () => {
    const update = pane({ liveUsageEnabled: false, liveUsageStarted: false })
    fireEvent.click(screen.getByRole("switch", { name: /keep my plan limits current/i }))
    await waitFor(() => expect(startLiveUsage).toHaveBeenCalledTimes(1))
    expect(update).toHaveBeenCalledWith({ liveUsageEnabled: true })
  })

  it("does not start live usage again when turning the switch on after it has already started", async () => {
    const update = pane({ liveUsageEnabled: false, liveUsageStarted: true })
    fireEvent.click(screen.getByRole("switch", { name: /keep my plan limits current/i }))
    await waitFor(() => expect(update).toHaveBeenCalledWith({ liveUsageEnabled: true }))
    expect(startLiveUsage).not.toHaveBeenCalled()
  })

  it("says the switches show meters and that sign-in happens in the tool", () => {
    pane()
    expect(screen.getByRole("heading", { name: "Track Limits for" })).toBeInTheDocument()
    expect(
      screen.getByText("You need to sign in inside each tool to track its limits."),
    ).toBeInTheDocument()
  })

  it.each<{ meter: LiveUsageMeterPayload; note: string }>([
    {
      meter: {
        provider: "google",
        displayName: "Google",
        shown: true,
        detection: "notInstalled",
      },
      note: "Couldn't find Antigravity or Antigravity usage on this computer.",
    },
    {
      meter: {
        provider: "anthropic",
        displayName: "Claude",
        shown: true,
        detection: "installedNotSignedIn",
      },
      note: "Found Claude Code, but it isn't signed in.",
    },
    {
      meter: {
        provider: "anthropic",
        displayName: "Claude",
        shown: true,
        detection: "signedIn",
      },
      note: "Signed in.",
    },
    {
      meter: { provider: "anthropic", displayName: "Claude", shown: true },
      note: "Not checked yet.",
    },
  ])(
    "explains $meter.provider detection $meter.detection without a reading",
    async ({ meter, note }) => {
      getLiveUsage.mockResolvedValue(summary({ meters: [meter] }))
      pane({ liveUsageEnabled: true })
      expect(await screen.findByText(note)).toBeInTheDocument()
      expect(
        screen.getByRole("switch", { name: `Show ${meter.displayName} meter` }),
      ).toBeChecked()
    },
  )

  it("names the tool a found login came from", async () => {
    getLiveUsage.mockResolvedValue(
      summary({
        meters: [
          {
            provider: "anthropic",
            displayName: "Claude",
            shown: true,
            detection: "signedIn",
            carrier: "pi",
            carrierLabel: "Pi",
          },
        ],
      }),
    )
    pane({ liveUsageEnabled: true })
    expect(await screen.findByText("Signed in through Pi.")).toBeInTheDocument()
  })

  it.each<{ error: LiveUsageSourceErrorPayload; note: string }>([
    {
      error: {
        source: "claude-usage-fetch",
        provider: "anthropic",
        displayName: "Claude",
        category: "unavailable",
        detail: "keychainUnreadable",
      },
      note: "Couldn't read Claude Code's login from the Keychain. If a prompt appears, choose Always Allow.",
    },
    {
      error: {
        source: "antigravity-usage-fetch",
        provider: "google",
        displayName: "Google",
        category: "authentication",
        detail: "refreshUnsupported",
      },
      note: "Antigravity's login has expired. Sign in inside Antigravity again.",
    },
  ])("shows $error.detail guidance before the detection note", async ({ error, note }) => {
    getLiveUsage.mockResolvedValue(
      summary({
        meters: [
          {
            provider: error.provider,
            displayName: error.displayName,
            shown: true,
            detection: "signedIn",
          },
        ],
        errors: [error],
      }),
    )
    pane({ liveUsageEnabled: true })
    expect(await screen.findByText(note)).toBeInTheDocument()
    expect(screen.queryByText(/^Signed in/)).not.toBeInTheDocument()
  })

  it("links a Claude Desktop-only meter to the docs", async () => {
    getLiveUsage.mockResolvedValue(
      summary({
        meters: [
          {
            provider: "anthropic",
            displayName: "Claude",
            shown: true,
            detection: "installedNotSignedIn",
            desktopAppLabel: "Claude Desktop",
          },
        ],
        errors: [
          {
            source: "claude-usage-fetch",
            provider: "anthropic",
            displayName: "Claude",
            category: "authentication",
            detail: "desktopOnly",
          },
        ],
      }),
    )
    pane({ liveUsageEnabled: true })
    expect(
      await screen.findByText("Usage limits not available for Claude Desktop."),
    ).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Learn more" })).toBeInTheDocument()
  })

  it("keeps the off-switch guidance and disables provider switches despite detection", async () => {
    getLiveUsage.mockResolvedValue(
      summary({
        meters: [
          { provider: "anthropic", displayName: "Claude", shown: true, detection: "signedIn" },
        ],
      }),
    )
    pane({ liveUsageEnabled: false })
    const label = await screen.findByText("Claude")
    expect(label.closest("div")).toHaveTextContent(
      "Turn the switch above back on to ask for current plan limits.",
    )
    expect(screen.getByRole("switch", { name: "Show Claude meter" })).toBeDisabled()
    expect(screen.queryByText(/^Signed in/)).not.toBeInTheDocument()
  })

  it("always offers the Google meter without a live reading", async () => {
    getLiveUsage.mockResolvedValue(summary())
    const update = pane({ liveUsageEnabled: true })
    await waitFor(() => expect(screen.getByText("Google")).toBeInTheDocument())
    const toggle = screen.getByRole("switch", { name: "Show Google meter" })
    expect(toggle).toBeChecked()
    expect(screen.getByText("Not checked yet.")).toBeInTheDocument()

    fireEvent.click(toggle)

    expect(update).toHaveBeenCalledWith({ liveUsageHiddenProviders: ["google"] })
  })

  it("turns each failure into something a reader could act on", async () => {
    getLiveUsage.mockResolvedValue(
      summary({
        errors: [
          {
            source: "claude-usage-fetch",
            provider: "anthropic",
            displayName: "Claude",
            category: "authentication",
          },
        ],
      }),
    )
    pane()
    await waitFor(() =>
      expect(screen.getByText("Claude sign-in expired. Sign in again.")).toBeInTheDocument(),
    )
    // And it is not reported as "nothing found", which would send the reader
    // to use their coding tool when the problem is that they are signed out of it.
    expect(screen.getByText("Google")).toBeInTheDocument()
  })

  it.each([
    [
      "notSignedIn",
      "installedNotSignedIn",
      "Not signed in to Claude Code. Run claude and /login to see usage limits.",
    ],
    ["signInRequired", "signInRequired", "Need to sign in again. Run /login in Claude Code."],
    [
      "cliMissing",
      "signInRequired",
      "Need to sign in again. Install Claude Code and run /login.",
    ],
  ] as const)(
    "keeps the Claude row for a %s login and says what to do",
    async (detail, detection, note) => {
      getLiveUsage.mockResolvedValue(
        summary({
          errors: [
            {
              source: "claude",
              provider: "anthropic",
              displayName: "Claude",
              category: "authentication",
              detail,
            },
          ],
          meters: [{ provider: "anthropic", displayName: "Claude", shown: true, detection }],
        }),
      )
      pane({ liveUsageEnabled: true })
      await waitFor(() => expect(screen.getByText(note)).toBeInTheDocument())
      expect(screen.getByRole("switch", { name: "Show Claude meter" })).toBeChecked()
      expect(screen.queryByText(/^Signed in/)).not.toBeInTheDocument()
      // Opening the pane is a user action, so it asks for a check.
      expect(refreshLiveUsage).toHaveBeenCalled()
    },
  )

  it.each([true, false])("keeps Pi recovery guidance with an error: %s", async (withError) => {
    getLiveUsage.mockResolvedValue(
      summary({
        errors: withError
          ? [
              {
                source: "claude",
                provider: "anthropic",
                displayName: "Claude",
                category: "authentication",
                detail: "signInRequired",
              },
            ]
          : [],
        meters: [
          {
            provider: "anthropic",
            displayName: "Claude",
            shown: true,
            detection: "signInRequired",
            carrierLabel: "Pi",
          },
        ],
      }),
    )
    pane({ liveUsageEnabled: true })
    expect(
      await screen.findByText("Need to sign in again. Sign in inside Pi again."),
    ).toBeInTheDocument()
    expect(screen.queryByText(/Claude Code/)).not.toBeInTheDocument()
  })

  it("lists what each source can currently prove", async () => {
    getLiveUsage.mockResolvedValue(
      summary({
        providers: [
          {
            provider: "anthropic",
            accountKey: null,
            displayName: "Anthropic",
            support: "live",
            freshness: "fresh",
            sourceLabel: "Asked Claude directly",
            observedAt: new Date(Date.now() - 5 * 60_000).toISOString(),
            windows: [],
            extraUsage: null,
            resetCredits: null,
            plan: null,
            accountUuid: null,
            accountEmail: null,
          },
        ],
      }),
    )
    pane()
    await waitFor(() => expect(screen.getByText("Anthropic")).toBeInTheDocument())
    expect(screen.getByText("Signed in · 0 limits tracked 5m ago")).toBeInTheDocument()
    expect(screen.queryByText(/Asked Claude directly/)).not.toBeInTheDocument()
  })

  it("counts only the limits the reader can see", async () => {
    // Codex on a Pro plan: one weekly primary window plus supplemental
    // per-feature windows the HUD hides until they show usage. The count
    // must match the bars, not the payload.
    const window = (overrides: Partial<LiveUsageWindowPayload>): LiveUsageWindowPayload => ({
      id: "weekly",
      role: "primaryLong",
      kind: "weekly",
      scopeModel: null,
      usedPercent: 17,
      startsAt: null,
      resetsAt: "2027-01-15T14:30:00Z",
      elapsedFraction: null,
      hasNonzeroUsageInCurrentPeriod: true,
      forecast: {
        unavailableReason: "sparseHistory",
        confidence: null,
        consumptionRate: null,
        paceRatio: null,
        paceTrend: null,
        runwayAt: null,
        usedToday: null,
      },
      ...overrides,
    })
    getLiveUsage.mockResolvedValue(
      summary({
        providers: [
          {
            provider: "openai",
            accountKey: null,
            displayName: "Codex",
            support: "live",
            freshness: "fresh",
            sourceLabel: "Asked Codex directly",
            observedAt: new Date(Date.now() - 21_000).toISOString(),
            windows: [
              window({}),
              window({
                id: "weekly-code-review",
                role: "supplemental",
                scopeModel: "code-review",
                usedPercent: 0,
                elapsedFraction: null,
                hasNonzeroUsageInCurrentPeriod: false,
              }),
              window({
                id: "weekly-something",
                role: "supplemental",
                scopeModel: "something",
                usedPercent: 0,
                elapsedFraction: null,
                hasNonzeroUsageInCurrentPeriod: false,
              }),
            ],
            extraUsage: null,
            resetCredits: null,
            plan: null,
            accountUuid: null,
            accountEmail: null,
          },
        ],
      }),
    )
    pane()
    await waitFor(() => expect(screen.getByText("Codex")).toBeInTheDocument())
    expect(screen.getByText("Signed in · 1 limit tracked 21s ago")).toBeInTheDocument()
  })

  it("lists every provider it can meter, with nothing to report yet", async () => {
    // The roster, not the readings. A reader who has signed into neither tool
    // still sees what antiburn is able to meter.
    getLiveUsage.mockResolvedValue(
      summary({
        meters: [
          { provider: "anthropic", displayName: "Claude", shown: true },
          { provider: "openai", displayName: "Codex", shown: true },
        ],
      }),
    )
    pane({ liveUsageEnabled: true })
    await waitFor(() => expect(screen.getByText("Claude")).toBeInTheDocument())
    expect(screen.getByText("Codex")).toBeInTheDocument()
    expect(screen.getByText("Google")).toBeInTheDocument()
    const switches = screen.getAllByRole("switch", { name: /meter$/ })
    expect(switches.map((entry) => entry.getAttribute("aria-label"))).toEqual([
      "Show Claude meter",
      "Show Google meter",
      "Show Codex meter",
    ])
  })

  it("keeps a hidden provider's row, so the switch can be found again", async () => {
    // The regression the roster exists to prevent: hiding a meter stops the
    // request, so the provider reports nothing and a list built from readings
    // would lose the only control that turns it back on.
    getLiveUsage.mockResolvedValue(
      summary({
        meters: [{ provider: "openai", displayName: "Codex", shown: false }],
      }),
    )
    pane({ liveUsageEnabled: true, liveUsageHiddenProviders: ["openai"] })
    await waitFor(() => expect(screen.getByText("Codex")).toBeInTheDocument())
    expect(screen.getByRole("switch", { name: "Show Codex meter" })).not.toBeChecked()
  })

  it("names both consequences of hiding one provider", async () => {
    // Same rule as the master switch above it: a switch that stops the request
    // also stops that provider's milestones, and has to say so.
    getLiveUsage.mockResolvedValue(
      summary({
        meters: [{ provider: "openai", displayName: "Codex", shown: false }],
      }),
    )
    pane({ liveUsageEnabled: true, liveUsageHiddenProviders: ["openai"] })
    await waitFor(() => expect(screen.getByText("Codex")).toBeInTheDocument())
    const row = screen.getByText("Codex").closest("div")!
    expect(row).toHaveTextContent(/does not ask Codex for usage/i)
    expect(row).toHaveTextContent(/milestone notifications do not fire/i)
  })

  it("writes the hidden set when a meter switch moves", async () => {
    getLiveUsage.mockResolvedValue(
      summary({
        meters: [
          { provider: "anthropic", displayName: "Claude", shown: true },
          { provider: "openai", displayName: "Codex", shown: true },
        ],
      }),
    )
    const update = pane({ liveUsageEnabled: true, liveUsageHiddenProviders: ["anthropic"] })
    await waitFor(() => expect(screen.getByText("Codex")).toBeInTheDocument())

    fireEvent.click(screen.getByRole("switch", { name: "Show Codex meter" }))
    // The provider already hidden stays hidden: one switch moves one meter.
    expect(update).toHaveBeenCalledWith({
      liveUsageHiddenProviders: ["anthropic", "openai"],
    })

    fireEvent.click(screen.getByRole("switch", { name: "Show Claude meter" }))
    expect(update).toHaveBeenCalledWith({ liveUsageHiddenProviders: [] })
    await waitFor(() => expect(refreshLiveUsage).toHaveBeenCalled())
  })

  it("keeps Google available when the shell request fails", async () => {
    getLiveUsage.mockRejectedValue(new Error("no shell"))
    pane()
    await waitFor(() => expect(screen.getByText("Google")).toBeInTheDocument())
  })
})

describe("UsagePane — the grace period", () => {
  const GENERATED_AT = "2027-01-15T12:00:00Z"

  function withGracedReading(observedAt: string) {
    return summary({
      generatedAt: GENERATED_AT,
      providers: [
        {
          provider: "anthropic",
          accountKey: null,
          displayName: "Anthropic",
          support: "live",
          freshness: "fresh",
          sourceLabel: "Asked Claude directly",
          observedAt,
          windows: [],
          extraUsage: null,
          resetCredits: null,
          plan: null,
          accountUuid: null,
          accountEmail: null,
        },
      ],
      errors: [
        {
          source: "claude-usage-fetch",
          provider: "anthropic",
          displayName: "Claude",
          category: "rateLimited",
        },
      ],
    })
  }

  beforeEach(() => {
    getLiveUsage.mockReset()
    refreshLiveUsage.mockReset()
    refreshLiveUsage.mockResolvedValue(summary())
  })

  it("keeps the last reading beside a failed check, however old", async () => {
    // A rate limit is a provider answering: the sign-in worked. The row keeps
    // the figure from the earlier check, that check's own time, and the reason.
    for (const observedAt of ["2027-01-15T11:56:00Z", "2027-01-15T11:49:00Z"]) {
      getLiveUsage.mockResolvedValue(withGracedReading(observedAt))
      const { unmount } = render(
        <UsagePane
          settings={{ ...SETTINGS, liveUsageEnabled: true }}
          update={vi.fn()}
          loaded
        />,
      )
      await waitFor(() => expect(screen.getByText("Anthropic")).toBeInTheDocument())
      expect(
        screen.getByText(/^Signed in · 0 limits tracked .* · checking again soon$/),
      ).toBeInTheDocument()
      expect(screen.queryByText(/Wait, then retry/)).not.toBeInTheDocument()
      unmount()
    }
  })

  it("says signed in for a rate limit with no reading yet", async () => {
    getLiveUsage.mockResolvedValue(
      summary({
        generatedAt: GENERATED_AT,
        providers: [],
        errors: [
          {
            source: "claude-usage-fetch",
            provider: "anthropic",
            displayName: "Claude",
            category: "rateLimited",
          },
        ],
        meters: [{ provider: "anthropic", displayName: "Claude", shown: true }],
      }),
    )
    pane({ liveUsageEnabled: true })
    await waitFor(() => expect(screen.getByText("Claude")).toBeInTheDocument())
    expect(screen.getByText("Signed in · checking again soon")).toBeInTheDocument()
  })

  it.each([
    ["2027-01-15T11:56:00Z", true],
    ["2027-01-15T11:49:00Z", false],
  ] as const)(
    "matches meter grace for terminal authentication at %s",
    async (observedAt, visible) => {
      const snapshot = withGracedReading(observedAt)
      snapshot.errors = [
        {
          source: "claude-usage-fetch",
          provider: "anthropic",
          displayName: "Claude",
          category: "authentication",
          detail: "signInRequired",
        },
      ]
      getLiveUsage.mockResolvedValue(snapshot)
      pane({ liveUsageEnabled: true })
      await waitFor(() => expect(screen.getByText("Anthropic")).toBeInTheDocument())
      expect(screen.queryByText(/^Signed in · 0 limits tracked/) !== null).toBe(visible)
      if (!visible)
        expect(
          screen.getByText("Need to sign in again. Run /login in Claude Code."),
        ).toBeInTheDocument()
    },
  )

  it("keeps the reading at the grace boundary too", async () => {
    // Exactly 10 minutes before `GENERATED_AT` — LIVE_USAGE_GRACE_MS itself.
    getLiveUsage.mockResolvedValue(withGracedReading("2027-01-15T11:50:00Z"))
    pane()
    await waitFor(() => expect(screen.getByText("Anthropic")).toBeInTheDocument())
    expect(screen.getByText(/^Signed in · 0 limits tracked/)).toBeInTheDocument()
  })
})

describe("UsagePane — floating HUD", () => {
  beforeEach(() => {
    getLiveUsage.mockReset()
    getLiveUsage.mockResolvedValue(summary())
    refreshLiveUsage.mockResolvedValue(summary())
    platform.mac = true
    hudVisibility.visible = false
    hudVisibility.listeners.clear()
    setFloatingHudEnabled.mockClear()
    openOverlayWindow.mockClear()
    hideOverlayWindow.mockClear()
    hudIsland.isHudIslandAvailable.mockReset().mockResolvedValue(false)
    hudIsland.getHudIslandState.mockReset().mockResolvedValue(HUD_ISLAND_OFF)
    hudIsland.setHudIsland.mockReset().mockResolvedValue({})
  })

  it("shows the notch switch only while the HUD is on and a notch is available", async () => {
    hudVisibility.visible = true
    hudIsland.isHudIslandAvailable.mockResolvedValue(true)
    pane()
    expect(await screen.findByRole("switch", { name: "Show in notch" })).not.toBeChecked()

    act(() => emitHudVisibility(false))

    expect(screen.queryByRole("switch", { name: "Show in notch" })).not.toBeInTheDocument()
  })

  it("omits the notch switch on a display without a notch", async () => {
    hudVisibility.visible = true
    pane()
    await act(async () => {})
    expect(hudIsland.isHudIslandAvailable).toHaveBeenCalled()
    expect(screen.queryByRole("switch", { name: "Show in notch" })).not.toBeInTheDocument()
  })

  it("moves the HUD into the notch and shows the state that the shell reports", async () => {
    hudVisibility.visible = true
    hudIsland.isHudIslandAvailable.mockResolvedValue(true)
    pane()
    const toggle = await screen.findByRole("switch", { name: "Show in notch" })
    hudIsland.getHudIslandState.mockResolvedValue({ ...HUD_ISLAND_OFF, island: "collapsed" })
    fireEvent.click(toggle)
    await waitFor(() => expect(toggle).toBeChecked())
    expect(hudIsland.setHudIsland).toHaveBeenCalledExactlyOnceWith(true)
  })

  it("offers the HUD only on macOS", () => {
    platform.mac = false
    pane()
    expect(screen.queryByText("Floating HUD")).not.toBeInTheDocument()
  })

  it("opens the HUD and stores the preference", () => {
    pane()
    fireEvent.click(screen.getByRole("switch", { name: "Show floating usage HUD" }))
    expect(setFloatingHudEnabled).toHaveBeenCalledWith(true)
    expect(openOverlayWindow).toHaveBeenCalled()
  })

  it("reads the preference and hides the HUD", () => {
    hudVisibility.visible = true
    pane()
    const toggle = screen.getByRole("switch", { name: "Show floating usage HUD" })
    expect(toggle).toBeChecked()
    fireEvent.click(toggle)
    expect(setFloatingHudEnabled).toHaveBeenCalledWith(false)
    expect(hideOverlayWindow).toHaveBeenCalled()
  })

  it("turns off when the native HUD closes", () => {
    hudVisibility.visible = true
    pane()
    const toggle = screen.getByRole("switch", { name: "Show floating usage HUD" })
    expect(toggle).toBeChecked()

    act(() => emitHudVisibility(false))

    expect(toggle).not.toBeChecked()
  })
})

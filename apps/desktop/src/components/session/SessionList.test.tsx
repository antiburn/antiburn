import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { SessionHygienePayload } from "../../lib/insightsIpc"
import type { LiveUsageSummaryPayload, LiveUsageWindowPayload } from "../../lib/ipc"
import { localSessionKey } from "../../lib/presentation/localIdentity"
import { SessionList, type SessionListEntry, type SessionListProps } from "./SessionList"

/** A `hygieneBySession` snapshot keyed the way `SessionList` looks rows up. */
function hygieneSnapshot(
  pairs: Array<[SessionListEntry, SessionHygienePayload]>,
): Map<string, SessionHygienePayload> {
  return new Map(
    pairs.map(([session, payload]) => [
      localSessionKey(
        session.agent,
        session.sessionId ?? "",
        session.wslDistro ?? null,
        session.remoteHostId,
      ),
      payload,
    ]),
  )
}

beforeEach(() => {
  vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.classList.contains("ui-scroll-viewport") ? 356 : 340
  })
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (
    this: HTMLElement,
  ) {
    if (this.classList.contains("ui-scroll-viewport")) return 320
    if (this.dataset.virtualKind === "heading") {
      return this.querySelector(".sr-only") ? 0 : 28
    }
    if (this.dataset.virtualKind === "row") {
      return this.textContent?.includes("Tall fixture") ? 120 : 72
    }
    return 0
  })
  vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (
    this: Element,
  ) {
    const element = this as HTMLElement
    const viewport = element.classList.contains("ui-scroll-viewport")
      ? element
      : element.closest<HTMLElement>(".ui-scroll-viewport")
    const measuredItem = element.closest<HTMLElement>("[data-index]")
    const start = Number(measuredItem?.style.transform.match(/[-\d.]+/)?.[0] ?? 0)
    const top =
      viewport && !element.classList.contains("ui-scroll-viewport")
        ? start - viewport.scrollTop
        : 0
    const height = element.classList.contains("ui-scroll-viewport")
      ? element.offsetHeight
      : (measuredItem?.offsetHeight ?? element.offsetHeight)
    return {
      x: 0,
      y: top,
      top,
      left: 0,
      right: element.offsetWidth,
      bottom: top + height,
      width: element.offsetWidth,
      height,
      toJSON: () => ({}),
    }
  })
})

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

const NOW = new Date("2026-03-04T12:00:00.000Z")

function at(daysAgo: number, hour = 12): string {
  const date = new Date(NOW)
  date.setDate(date.getDate() - daysAgo)
  date.setHours(hour, 0, 0, 0)
  return date.toISOString()
}

function entry(over: Partial<SessionListEntry> = {}): SessionListEntry {
  return {
    agent: "claude-code",
    sessionId: "session-1",
    repo: "avery/widgets",
    timestamp: at(0),
    isActive: false,
    ...over,
  }
}

function list(over: Partial<SessionListProps> = {}) {
  const props: SessionListProps = {
    entries: [entry()],
    days: 7,
    now: NOW,
    ...over,
  }
  return render(<SessionList {...props} />)
}

function entries(count: number): SessionListEntry[] {
  return Array.from({ length: count }, (_, index) =>
    entry({
      sessionId: `session-${index}`,
      title: `Fixture session ${index}`,
      timestamp: new Date(NOW.getTime() - index * 1_000).toISOString(),
    }),
  )
}

/** A live usage summary reporting one provider with one window. */
function liveUsageWithWindow(
  provider: string,
  displayName: string,
  window: Partial<LiveUsageWindowPayload> = {},
): LiveUsageSummaryPayload {
  return {
    generatedAt: NOW.toISOString(),
    errors: [],
    meters: [],
    providers: [
      {
        provider,
        accountKey: null,
        displayName,
        support: "live",
        freshness: "fresh",
        sourceLabel: "test",
        observedAt: NOW.toISOString(),
        windows: [
          {
            id: "five-hour",
            role: "primaryShort",
            kind: "rolling",
            scopeModel: null,
            usedPercent: 0,
            startsAt: null,
            resetsAt: null,
            elapsedFraction: null,
            hasNonzeroUsageInCurrentPeriod: false,
            forecast: {
              unavailableReason: "sparseHistory",
              confidence: null,
              consumptionRate: null,
              paceRatio: null,
              paceTrend: null,
              runwayAt: null,
              usedToday: null,
            },
            ...window,
          },
        ],
        extraUsage: null,
        resetCredits: null,
        plan: null,
        accountUuid: null,
        accountEmail: null,
      },
    ],
  }
}

it("replaces Retry with a loading status and returns focus to the list", async () => {
  const onLoadMore = vi.fn().mockResolvedValue(undefined)
  const continuation = {
    loading: false,
    failed: false,
    autoLoad: false,
    filterKey: "",
    onLoadMore,
  }
  const props = { entries: [entry()], days: 7, now: NOW }
  const { container, rerender } = render(
    <SessionList {...props} continuation={{ ...continuation, failed: true }} />,
  )
  const button = screen.getByRole("button", { name: "Retry loading sessions" })
  button.focus()
  fireEvent.click(button)
  expect(onLoadMore).toHaveBeenCalledOnce()

  rerender(<SessionList {...props} continuation={{ ...continuation, loading: true }} />)
  expect(screen.getByText("Loading more sessions…")).toHaveAttribute("role", "status")
  expect(screen.queryByRole("button", { name: /loading sessions/i })).toBeNull()
  expect(onLoadMore).toHaveBeenCalledOnce()
  await waitFor(() => expect(container.querySelector(".ui-scroll-viewport")).toHaveFocus())
  rerender(<SessionList {...props} />)
  expect(screen.queryByText("Loading more sessions…")).toBeNull()
})

describe("SessionList — automatic continuation", () => {
  const ready = { loading: false, failed: false, autoLoad: true, filterKey: "" }

  async function settleDemand() {
    await act(async () => {
      await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()))
    })
  }

  it.each([
    { active: true, label: "on mount" },
    { active: false, label: "when continuation becomes eligible" },
  ])("loads a short stationary list $label", async ({ active }) => {
    let finishFirst!: () => void
    const first = new Promise<void>((resolve) => {
      finishFirst = resolve
    })
    const onLoadMore = vi
      .fn()
      .mockReturnValueOnce(first)
      .mockReturnValue(new Promise(() => {}))
    const props = { entries: entries(1), days: 7, now: NOW }
    const continuation = { ...ready, onLoadMore }
    const { rerender } = render(
      <SessionList {...props} active={active} continuation={continuation} />,
    )
    if (!active) {
      await settleDemand()
      expect(onLoadMore).not.toHaveBeenCalled()
      expect(screen.queryByRole("button", { name: "Find older matches" })).toBeNull()
      for (const blocked of [{ autoLoad: false }, { failed: true }]) {
        rerender(<SessionList {...props} continuation={{ ...continuation, ...blocked }} />)
        await settleDemand()
        expect(onLoadMore).not.toHaveBeenCalled()
      }
      rerender(<SessionList {...props} continuation={continuation} />)
    }
    await waitFor(() => expect(onLoadMore).toHaveBeenCalledOnce())

    rerender(<SessionList {...props} continuation={{ ...continuation, loading: true }} />)
    rerender(<SessionList {...props} entries={entries(2)} continuation={continuation} />)
    await act(async () => finishFirst())
    await waitFor(() => expect(onLoadMore).toHaveBeenCalledTimes(2))
  })

  it("searches three batches from an empty filtered list before offering more", async () => {
    let finishThird!: () => void
    const third = new Promise<void>((resolve) => {
      finishThird = resolve
    })
    const onLoadMore = vi
      .fn()
      .mockResolvedValueOnce(undefined)
      .mockResolvedValueOnce(undefined)
      .mockReturnValueOnce(third)
      .mockResolvedValue(undefined)
    list({
      entries: [],
      continuation: { ...ready, onLoadMore },
    })
    await waitFor(() => expect(onLoadMore).toHaveBeenCalledTimes(3))
    expect(screen.queryByRole("button", { name: "Find older matches" })).toBeNull()
    await act(async () => finishThird())
    const button = await screen.findByRole("button", { name: "Find older matches" })
    await settleDemand()
    expect(onLoadMore).toHaveBeenCalledTimes(3)
    fireEvent.click(button)
    await waitFor(() => expect(onLoadMore).toHaveBeenCalledTimes(6))
    expect(await screen.findByRole("button", { name: "Find older matches" })).toBeEnabled()
  })

  it("ignores a focused tail outside the viewport and rearms after scrolling away", async () => {
    const onLoadMore = vi
      .fn()
      .mockResolvedValueOnce(undefined)
      .mockResolvedValueOnce(undefined)
      .mockResolvedValueOnce(undefined)
      .mockReturnValue(new Promise(() => {}))
    const rows = entries(50)
    const tail = rows[49]!
    tail.timestamp = at(1)
    const props = {
      entries: rows,
      days: 7,
      now: NOW,
      onSelect: vi.fn(),
      selectedKey: localSessionKey(tail.agent, tail.sessionId!),
    }
    const continuation = { ...ready, onLoadMore }
    const { container } = render(<SessionList {...props} continuation={continuation} />)
    const viewport = container.querySelector<HTMLElement>(".ui-scroll-viewport")!
    const tailButton = screen.getByRole("button", { name: /Fixture session 49/ })
    tailButton.focus({ preventScroll: true })
    expect(tailButton).toHaveFocus()
    await settleDemand()
    expect(onLoadMore).not.toHaveBeenCalled()

    function scrollNearTail() {
      const row = tailButton.closest<HTMLElement>("[data-index]")!
      viewport.scrollTop = Number(row.style.transform.match(/[-\d.]+/)?.[0]) - 400
      fireEvent.scroll(viewport)
      expect(row.getBoundingClientRect().top).toBeGreaterThan(viewport.offsetHeight)
    }

    scrollNearTail()
    expect(await screen.findByRole("button", { name: "Find older matches" })).toBeEnabled()
    expect(onLoadMore).toHaveBeenCalledTimes(3)

    viewport.scrollTop = 0
    fireEvent.scroll(viewport)
    await settleDemand()
    expect(onLoadMore).toHaveBeenCalledTimes(3)
    expect(screen.queryByRole("button", { name: "Find older matches" })).toBeNull()
    scrollNearTail()
    await waitFor(() => expect(onLoadMore).toHaveBeenCalledTimes(4))
  })
})

describe("SessionList — rows", () => {
  it("dims an allocation based on an old reading and exposes its age", () => {
    const liveUsage = liveUsageWithWindow("anthropic", "Claude", {
      id: "weekly",
      kind: "weekly",
    })
    liveUsage.providers[0]!.observedAt = new Date(NOW.getTime() - 9 * 3_600_000).toISOString()
    liveUsage.errors = [
      {
        source: "claude",
        provider: "anthropic",
        displayName: "Claude",
        category: "rateLimited",
      },
    ]
    list({
      badgeMetric: "weeklyPercent",
      liveUsage,
      sessionLimitAllocations: {
        generatedAt: NOW.toISOString(),
        allocations: [
          {
            agent: "claude-code",
            sessionId: "session-1",
            wslDistro: null,
            provider: "anthropic",
            displayName: "Claude",
            accountKey: null,
            metric: "weekly",
            windowId: "weekly",
            percent: 12.345,
            confidence: "learned",
          },
        ],
      },
    })
    expect(screen.getByText("12.3%")).toHaveClass("opacity-60")
    expect(screen.getByText("12.3%")).toHaveAttribute(
      "aria-label",
      expect.stringContaining("Last updated 9 hr ago."),
    )
  })

  it("does not use stale evidence to confirm an absent window", () => {
    const liveUsage = liveUsageWithWindow("anthropic", "Claude")
    liveUsage.providers[0]!.freshness = "stale"
    list({ entries: [entry({ totalTokens: 1_200 })], badgeMetric: "weeklyPercent", liveUsage })
    expect(screen.getByText("unknown")).toBeInTheDocument()
    expect(screen.queryByText("no limit")).not.toBeInTheDocument()
  })

  it("shows the backend weekly allocation for the exact session identity", () => {
    list({
      badgeMetric: "weeklyPercent",
      sessionLimitAllocations: {
        generatedAt: NOW.toISOString(),
        allocations: [
          {
            agent: "claude-code",
            sessionId: "session-1",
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

    const badge = screen.getByText("12.3%")
    expect(badge.dataset.sessionLimitProvider).toBe("anthropic")
    expect(badge.dataset.sessionLimitWindow).toBe("weekly")
    expect(badge.dataset.sessionLimitPercent).toBe("12.3450")
    expect(badge).toHaveAttribute(
      "aria-label",
      "This session used about 12.3% of your Claude weekly limit, across all models. Estimated.",
    )
  })

  it("shows a percent above 100 for a long session as is", () => {
    list({
      badgeMetric: "weeklyPercent",
      sessionLimitAllocations: {
        generatedAt: NOW.toISOString(),
        allocations: [
          {
            agent: "claude-code",
            sessionId: "session-1",
            wslDistro: null,
            provider: "anthropic",
            displayName: "Claude",
            accountKey: "work",
            metric: "weekly",
            windowId: "weekly",
            percent: 102.5,
            confidence: "seeded",
          },
        ],
      },
    })

    const badge = screen.getByText("102.5%")
    expect(badge).toHaveAttribute(
      "aria-label",
      "This session used about 102.5% of your Claude weekly limit, across all models. Estimated.",
    )
  })

  it("keeps the shared high-cost flame while showing a limit percentage", () => {
    list({
      entries: [
        entry({
          cost: { totalUsd: 24, figureLabel: "Estimated cost", isHighCost: true },
        }),
      ],
      badgeMetric: "weeklyPercent",
      sessionLimitAllocations: {
        generatedAt: NOW.toISOString(),
        allocations: [
          {
            agent: "claude-code",
            sessionId: "session-1",
            wslDistro: null,
            provider: "anthropic",
            displayName: "Claude",
            accountKey: "work",
            metric: "weekly",
            windowId: "weekly",
            percent: 1,
            confidence: "learned",
          },
        ],
      },
    })

    expect(screen.queryByLabelText("Estimated cost $24.00")).toBeNull()
    const badge = screen.getByLabelText(
      "This session used about 1% of your Claude weekly limit, across all models. Estimated. Higher than usual cost.",
    )
    expect(badge.className).toContain("bg-brand-tint")
    expect(badge.querySelector(".lucide-flame")).not.toBeNull()
  })

  it("shows the weekly limit as unknown when live usage has not loaded", async () => {
    list({
      entries: [
        entry({
          cost: { totalUsd: 1, figureLabel: "Estimated cost", models: ["gpt-5.6-sol"] },
        }),
      ],
      badgeMetric: "weeklyPercent",
    })

    expect(screen.queryByLabelText("Estimated cost $1.00")).toBeNull()
    const badge = screen.getByLabelText(
      "Share of your weekly limit is not known for this session.",
    )
    expect(badge).toHaveTextContent("unknown")
    fireEvent.focus(badge)
    await waitFor(() => {
      expect(screen.getByRole("tooltip")).toHaveTextContent(
        "Share of your weekly limit is not known for this session.",
      )
    })
  })

  it("does not fall back to cost when a controlled five-hour metric is unavailable", () => {
    list({
      entries: [
        entry({
          cost: { totalUsd: 1, figureLabel: "Estimated cost", models: ["gpt-5.6-sol"] },
        }),
      ],
      badgeMetric: "fiveHourPercent",
      onBadgeMetricChange: vi.fn(),
    })

    expect(screen.getByRole("radio", { name: "Cost" })).toHaveAttribute("aria-checked", "false")
    expect(screen.getByRole("radio", { name: "5h %" })).toHaveAttribute("aria-checked", "true")
    expect(screen.queryByLabelText("Estimated cost $1.00")).toBeNull()
    expect(
      screen.getByLabelText("Share of your 5-hour limit is not known for this session."),
    ).toHaveTextContent("unknown")
  })

  it("shows no limit badge for a session with no usage", () => {
    list({
      entries: [entry()],
      badgeMetric: "fiveHourPercent",
      liveUsage: liveUsageWithWindow("anthropic", "Claude", {
        id: "five-hour",
        kind: "rolling",
      }),
    })

    expect(screen.queryByText("unknown")).toBeNull()
    expect(screen.queryByText("no limit")).toBeNull()
  })

  it("shows no limit when live usage confirms the provider reports none", () => {
    list({
      entries: [entry({ totalTokens: 1_200 })],
      badgeMetric: "weeklyPercent",
      // The only reported window is a five-hour one, so a weekly badge can
      // affirmatively say Claude has no weekly limit for this session.
      liveUsage: liveUsageWithWindow("anthropic", "Claude", {
        id: "five-hour",
        kind: "rolling",
      }),
    })

    expect(screen.getByLabelText("No weekly limit for this session.")).toHaveTextContent(
      "no limit",
    )
  })

  it("shows the five-hour limit as unknown when a live window exists but this session has no share", () => {
    list({
      entries: [entry({ totalTokens: 1_200 })],
      badgeMetric: "fiveHourPercent",
      liveUsage: liveUsageWithWindow("anthropic", "Claude", {
        id: "five-hour",
        kind: "rolling",
      }),
    })

    expect(
      screen.getByLabelText("Share of your 5-hour limit is not known for this session."),
    ).toHaveTextContent("unknown")
  })

  it("does not offer five-hour mode for another short rolling window", () => {
    list({
      entries: [entry()],
      onBadgeMetricChange: vi.fn(),
      liveUsage: {
        generatedAt: NOW.toISOString(),
        errors: [],
        meters: [],
        providers: [
          {
            provider: "openai",
            accountKey: null,
            displayName: "OpenAI",
            support: "live",
            freshness: "fresh",
            sourceLabel: "test",
            observedAt: NOW.toISOString(),
            windows: [
              {
                id: "burst-60m",
                role: "primaryShort",
                kind: "rolling",
                scopeModel: null,
                usedPercent: 20,
                startsAt: null,
                resetsAt: new Date(NOW.getTime() + 3_600_000).toISOString(),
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
              },
            ],
            extraUsage: null,
            resetCredits: null,
            plan: null,
            accountUuid: null,
            accountEmail: null,
          },
        ],
      },
    })

    expect(screen.queryByRole("radio", { name: "5h %" })).toBeNull()
  })

  it("offers five-hour mode when the usage panel shows an empty five-hour window", () => {
    list({
      onBadgeMetricChange: vi.fn(),
      liveUsage: {
        generatedAt: NOW.toISOString(),
        errors: [],
        meters: [],
        providers: [
          {
            provider: "anthropic",
            accountKey: null,
            displayName: "Claude",
            support: "live",
            freshness: "fresh",
            sourceLabel: "test",
            observedAt: NOW.toISOString(),
            windows: [
              {
                id: "five-hour",
                role: "primaryShort",
                kind: "rolling",
                scopeModel: null,
                usedPercent: 0,
                startsAt: null,
                resetsAt: null,
                elapsedFraction: null,
                hasNonzeroUsageInCurrentPeriod: false,
                forecast: {
                  unavailableReason: "sparseHistory",
                  confidence: null,
                  consumptionRate: null,
                  paceRatio: null,
                  paceTrend: null,
                  runwayAt: null,
                  usedToday: null,
                },
              },
            ],
            extraUsage: null,
            resetCredits: null,
            plan: null,
            accountUuid: null,
            accountEmail: null,
          },
        ],
      },
    })

    expect(screen.getByRole("radio", { name: "5h %" })).toBeInTheDocument()
  })

  it("keeps a five-hour allocation badge as time passes, since the factor never expires", () => {
    const props: SessionListProps = {
      entries: [entry()],
      days: 7,
      now: NOW,
      badgeMetric: "fiveHourPercent",
      onBadgeMetricChange: vi.fn(),
      sessionLimitAllocations: {
        generatedAt: NOW.toISOString(),
        allocations: [
          {
            agent: "claude-code",
            sessionId: "session-1",
            wslDistro: null,
            provider: "openai",
            displayName: "Codex",
            accountKey: null,
            metric: "fiveHour",
            windowId: "fiveHour",
            percent: 6.25,
            confidence: "learned",
          },
        ],
      },
    }
    const { rerender } = render(<SessionList {...props} />)

    expect(screen.getByRole("radio", { name: "5h %" })).toHaveAttribute("aria-checked", "true")
    expect(screen.getByText("6.3%")).toBeInTheDocument()

    rerender(<SessionList {...props} now={new Date(NOW.getTime() + 3_600_001)} />)
    expect(screen.getByRole("radio", { name: "5h %" })).toHaveAttribute("aria-checked", "true")
    expect(screen.getByRole("radio", { name: "Cost" })).toHaveAttribute("aria-checked", "false")
    expect(screen.getByText("6.3%")).toBeInTheDocument()
  })

  it("names a session by its title, then a short id, then its agent", () => {
    list({
      entries: [
        entry({ sessionId: "a", title: "Fix the flaky test" }),
        entry({ sessionId: "abcdef1234567", title: "  " }),
        entry({ sessionId: undefined, agent: "amp-code" }),
      ],
    })
    expect(screen.getByText("Fix the flaky test")).toBeTruthy()
    expect(screen.getByText("Session abcdef1")).toBeTruthy()
    expect(screen.getByText("Amp")).toBeTruthy()
  })

  it("keeps the primary text on one line and prepares overflow for hover reveal", () => {
    list({ entries: [entry({ title: "A long session title" })] })
    const title = screen.getByText("A long session title")
    expect(title).toHaveClass("truncate")
    expect(title.closest("[data-scroll-on-hover]")).not.toBeNull()
  })

  it("marks a hot spend with the brand pill, and a usual cost without one", () => {
    list({
      entries: [
        entry({
          sessionId: "hot",
          cost: { totalUsd: 24, figureLabel: "Estimated cost", isHighCost: true },
        }),
        entry({ sessionId: "usual", cost: { totalUsd: 2.4, figureLabel: "Estimated cost" } }),
      ],
    })
    expect(
      screen.getByLabelText("Estimated cost $24.00, higher than usual").className,
    ).toContain("bg-brand-tint")
    expect(screen.getByLabelText("Estimated cost $2.40").className).not.toContain(
      "bg-brand-tint",
    )
  })

  it("shows the repository, extra repositories, and branch", () => {
    list({
      entries: [
        entry({ repo: "avery/widgets", additionalRepos: ["avery/docs"], branch: "main" }),
      ],
    })
    expect(screen.getByText("avery/widgets +1")).toBeTruthy()
    expect(screen.getByText("main")).toBeTruthy()
  })

  it("omits the identity line entirely when there is nothing to say", () => {
    list({ entries: [entry({ repo: "", branch: undefined })] })
    expect(screen.queryByText("avery/widgets")).toBeNull()
  })

  it("marks a running session for both sighted and screen-reader users", () => {
    const { container } = list({ entries: [entry({ isActive: true, title: "Running" })] })
    expect(screen.getByText("Active session")).toBeTruthy()
    expect(container.querySelector(".activity-row-active")).toBeTruthy()
    expect(screen.getByText("Running").className).toContain("activity-row-title-shimmer")
  })

  it("marks fork relationships in both directions", () => {
    list({ entries: [entry({ hasForkParent: true, forkChildCount: 2 })] })
    expect(screen.getByLabelText("Forked from another session")).toBeTruthy()
    expect(screen.getByLabelText("2 direct forks")).toBeTruthy()
  })

  it("keeps the passive Cloud pill beside fork marks and explains it on row focus", async () => {
    const session = entry({
      title: "[#952] Fix Claude Mod announcement display for very long desktop titles",
      forkChildCount: 1,
      cost: { totalUsd: 22.99, figureLabel: "Estimated cost", isHighCost: true },
      cloudSync: {
        copy: "local",
        uploading: true,
        uploadWorkspace: { kind: "team", name: "Example Team" },
      },
    })
    const props = { entries: [session], days: 7, now: NOW, onSelect: vi.fn() }
    const { container, rerender } = render(<SessionList {...props} />)
    const badge = container.querySelector<HTMLElement>("[data-session-sync-badge]")!
    const row = badge.closest<HTMLElement>(".session-card")!
    const fork = within(row).getByLabelText("1 direct fork")
    expect(fork.compareDocumentPosition(badge) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(row).toHaveAccessibleDescription("Syncing to Team workspace: Example Team")
    expect(badge).not.toHaveAttribute("tabindex")
    const matches = row.matches.bind(row)
    vi.spyOn(row, "matches").mockImplementation((selector) =>
      selector === "[data-session-row]:focus-visible" ? true : matches(selector),
    )
    fireEvent.focus(row)
    expect(await screen.findByRole("tooltip")).toHaveTextContent(
      "Syncing to Team workspace: Example Team",
    )
    expect(screen.getByRole("tooltip").textContent).toBe(
      "Syncing to Team workspace:\nExample Team",
    )
    rerender(
      <SessionList
        {...props}
        entries={[
          {
            ...session,
            cloudSync: {
              copy: "synced",
              uploading: false,
              syncedWorkspaces: [{ kind: "personal" }, { kind: "team", name: "Example Team" }],
            },
          },
        ]}
      />,
    )
    expect(container.querySelector("[data-session-sync-badge]")).toBe(badge)
    expect(row).toHaveAccessibleDescription(
      "Synced to your Personal workspace. Synced to Team workspace: Example Team",
    )
    expect(await screen.findByRole("tooltip")).toHaveTextContent(
      "Synced to your Personal workspace. Synced to Team workspace: Example Team",
    )
    fireEvent.pointerOver(fork, { pointerType: "mouse" })
    await waitFor(() => expect(screen.getByRole("tooltip")).toHaveTextContent("1 direct fork"))
  })

  it("shows sync independently of price and burn checks while omitting local-only pills", () => {
    const long = entry({
      sessionId: "long",
      title: "Read these guides at https://antiburn.example/guides/desktop-sessions",
      cloudSync: { copy: "synced", uploading: false },
    })
    const failed = entry({ ...long, sessionId: "failed", title: "Fix session refresh" })
    const local = entry({
      sessionId: "local",
      title: "Verify keyboard focus",
      cloudSync: { copy: "local", uploading: false },
    })
    const { container } = list({
      entries: [long, failed, local],
      hygieneBySession: hygieneSnapshot([
        [
          failed,
          {
            evidenceState: "ready",
            badges: [{ id: "sessionOverdepth", status: "finding", notAssessedReason: null }],
            unusedResources: null,
          },
        ],
      ]),
    })
    expect(container.querySelectorAll("[data-session-sync-badge]")).toHaveLength(2)
    const failedRow = screen.getByText("Fix session refresh").closest(".session-card")!
    expect(
      within(failedRow as HTMLElement).getByLabelText(/session burn checks?.*1 failed/i),
    ).toBeVisible()
    expect(
      screen
        .getByText("Verify keyboard focus")
        .closest(".session-card")!
        .querySelector("[data-session-sync-badge]"),
    ).toBeNull()
  })

  it('says "fork" in the singular for one child', () => {
    list({ entries: [entry({ forkChildCount: 1 })] })
    expect(screen.getByLabelText("1 direct fork")).toBeTruthy()
  })

  it("marks a WSL origin", () => {
    list({ entries: [entry({ wslDistro: "Ubuntu-24.04" })] })
    expect(
      screen.getByLabelText("Found in Ubuntu-24.04 on Windows Subsystem for Linux"),
    ).toBeTruthy()
  })

  it("does not show local quota state on a remote row", () => {
    list({
      entries: [
        entry({
          remoteHostId: "host-a",
          modelRuns: [{ model: "claude-fable-5" }],
        }),
      ],
      badgeMetric: "weeklyPercent",
    })

    expect(screen.queryByLabelText(/weekly limit/i)).toBeNull()
    expect(screen.queryByText("unknown")).toBeNull()
  })

  it("shows the local cost pill it is given", () => {
    list({
      entries: [
        entry({
          cost: { totalUsd: 2.4, figureLabel: "Estimated cost" },
        }),
      ],
    })
    expect(screen.getByLabelText("Estimated cost $2.40")).toBeTruthy()
  })

  it("shows short model names in the supplied parent-first order", () => {
    const renderAgentIcon = vi.fn(() => <span data-testid="agent-icon" />)
    list({
      entries: [
        entry({
          modelRuns: [
            { model: "gpt-5.6-sol", thinkingMode: "xhigh" },
            { model: "claude-fable-5", thinkingMode: "high" },
          ],
        }),
      ],
      renderAgentIcon,
    })
    const context = screen.getByLabelText(
      "Session source: Claude Code. Models: gpt-5.6-sol/xhigh, claude-fable-5/high.",
    )
    expect(context).toHaveTextContent(/5\.6-sol xhigh\s*\+1/)
    expect(context).not.toHaveTextContent("· +1")
    expect(context.querySelector("[data-additional-model-count]")).toHaveClass(
      "h-4",
      "min-w-4",
      "rounded-full",
      "bg-surface-tertiary/40",
      "font-mono",
      "type-metadata",
      "font-medium!",
      "tabular-nums",
      "text-label-tertiary",
    )
    expect(screen.getByText("5.6-sol").parentElement).toHaveClass(
      "shrink-0",
      "whitespace-nowrap",
    )
    expect(context).not.toHaveTextContent("fable-5 high")
    expect(context).not.toHaveTextContent("avery/widgets")
    expect(context).toHaveAttribute("data-shared-tooltip-trigger")

    fireEvent.focus(context)
    const tooltip = screen.getByRole("tooltip")
    const tooltipContent = tooltip.querySelector<HTMLElement>("[data-session-context-tooltip]")!
    expect(within(tooltipContent).getByText("Claude Code")).toHaveClass(
      "type-callout",
      "font-medium!",
      "text-label",
    )
    expect(within(tooltipContent).getByText("Models")).toHaveClass(
      "type-caption",
      "text-label-tertiary",
    )
    expect(within(tooltipContent).getByText("gpt-5.6-sol/xhigh")).toHaveClass(
      "font-mono",
      "type-footnote",
      "text-label",
    )
    expect(within(tooltipContent).queryByText("Repository")).toBeNull()
    expect(within(tooltipContent).queryByText("avery/widgets")).toBeNull()
    expect(within(tooltipContent).queryByText("Source")).toBeNull()
    expect(tooltipContent.querySelector('[data-testid="agent-icon"]')).toBeTruthy()
    expect(renderAgentIcon).toHaveBeenCalledWith("claude-code", 16, undefined, "neutral")
    expect(renderAgentIcon).toHaveBeenCalledWith("claude-code", 40, undefined, "neutral")
    expect(renderAgentIcon).not.toHaveBeenCalledWith("claude-code", 12, undefined, "neutral")
  })

  it("makes the title primary and moves vendor identity into a subtle watermark", () => {
    const renderAgentIcon = vi.fn(() => <span data-testid="agent-icon" />)
    list({
      entries: [entry({ title: "Supporting identity", modelRuns: [{ model: "gpt-5" }] })],
      renderAgentIcon,
    })

    const title = screen.getByText("Supporting identity")
    const titleContainer = title.closest("[data-scroll-on-hover]")
    const card = title.closest(".session-card")
    expect(titleContainer).toHaveClass("type-body", "font-medium!", "text-label")
    expect(card).toHaveClass(
      "gap-y-0.5",
      "py-3",
      "isolate",
      "overflow-hidden",
      "bg-session-card",
    )
    expect(card).not.toHaveClass("bg-surface-card/50")
    expect(card).not.toHaveClass("gap-y-1")
    expect(titleContainer).not.toHaveClass("type-body-large", "text-label-secondary")
    expect(screen.getByLabelText(/Loading burn checks/)).toHaveClass("text-label-secondary")
    const watermark = screen
      .getByTestId("agent-icon")
      .closest("[data-session-vendor-watermark]")
    expect(watermark).toHaveClass(
      "pointer-events-none",
      "absolute",
      "-right-1.5",
      "-bottom-1.5",
      "h-10",
      "w-10",
      "session-vendor-watermark",
    )
    expect(watermark).toHaveAttribute("aria-hidden", "true")
    expect(
      screen
        .getByLabelText("Session source: Claude Code. Models: gpt-5.")
        .querySelector('[data-testid="agent-icon"]'),
    ).toBeNull()
    expect(screen.getByText("5")).toHaveClass("font-semibold!", "text-label-secondary")
    expect(screen.getByText("5")).not.toHaveClass("font-medium!")
    expect(screen.getByText("5")).not.toHaveClass("text-label")
    expect(
      screen.getByLabelText("Session source: Claude Code. Models: gpt-5."),
    ).toBeInTheDocument()
  })

  it("shows repositories only when they distinguish visible sessions", () => {
    const renderAgentIcon = () => <span data-testid="agent-icon" />
    const { rerender } = list({
      entries: [
        entry({ sessionId: "one", repo: "antiburn" }),
        entry({ sessionId: "two", repo: "antiburn" }),
      ],
      renderAgentIcon,
    })
    expect(screen.queryByText("antiburn")).toBeNull()

    rerender(
      <SessionList
        entries={[
          entry({
            sessionId: "one",
            repo: "antiburn",
            modelRuns: [{ model: "gpt-5.6-sol", thinkingMode: "medium" }],
          }),
          entry({
            sessionId: "two",
            repo: "another-repo",
            modelRuns: [{ model: "gpt-5.6-sol", thinkingMode: "medium" }],
          }),
        ]}
        days={7}
        now={NOW}
        renderAgentIcon={renderAgentIcon}
      />,
    )
    const firstRepository = screen.getByText("antiburn")
    const secondRepository = screen.getByText("another-repo")
    expect(firstRepository).toBeInTheDocument()
    expect(secondRepository).toBeInTheDocument()
    const firstMetadata = firstRepository.closest("[data-session-trailing-metadata]")
    const secondMetadata = secondRepository.closest("[data-session-trailing-metadata]")
    const firstContext = firstRepository.closest("[data-session-context-row]")
    expect(firstMetadata).toHaveClass(
      "font-mono",
      "type-metadata",
      "tabular-nums",
      "items-baseline",
      "gap-x-0.5",
      "ml-auto",
      "justify-end",
      "session-trailing-metadata",
    )
    expect(firstContext).toHaveClass("items-baseline", "gap-x-2")
    expect(secondMetadata).toHaveClass("font-mono", "type-metadata", "tabular-nums")
    expect(screen.getAllByText("medium")[0]).not.toHaveClass("type-caption")
    expect(within(firstMetadata as HTMLElement).getByText("·")).toBeInTheDocument()
    expect(firstContext?.textContent?.indexOf("5.6-sol")).toBeLessThan(
      firstContext?.textContent?.indexOf("antiburn") ?? -1,
    )
  })

  it("includes the relative-time suffix", () => {
    list({ entries: [entry({ timestamp: at(0, 9) })] })
    const time = screen.getByText(/ ago$/)
    expect(time).toHaveClass("shrink-0", "whitespace-nowrap")
    expect(time.closest("[data-session-trailing-metadata]")).toHaveClass(
      "font-mono",
      "type-metadata",
      "tabular-nums",
    )
  })

  it("compacts the timestamp beside a long repository name", () => {
    vi.useFakeTimers()
    vi.setSystemTime(NOW)
    list({
      entries: [
        entry({
          sessionId: "long-repo",
          repo: "what-does-this-do-basics",
          timestamp: at(0, 9),
        }),
        entry({ sessionId: "short-repo", repo: "antiburn", timestamp: at(0, 10) }),
      ],
    })

    const longMetadata = screen
      .getByText("what-does-this-do-basics")
      .closest("[data-session-trailing-metadata]") as HTMLElement
    const shortMetadata = screen
      .getByText("antiburn")
      .closest("[data-session-trailing-metadata]") as HTMLElement
    expect(within(longMetadata).getByText("3h")).toBeInTheDocument()
    expect(within(longMetadata).queryByText("3h ago")).toBeNull()
    expect(within(longMetadata).getByText("3h")).toHaveAttribute(
      "aria-label",
      "Last activity 3h ago",
    )
    expect(within(shortMetadata).getByText("2h ago")).toBeInTheDocument()
  })

  it("shows loading before the first session read", () => {
    list({ entries: [entry({ sessionId: "session-pending" })] })
    const verdict = screen.getByLabelText("Loading burn checks…")
    expect(verdict).toHaveTextContent("Loading burn checks…")
    expect(screen.queryByLabelText(/6 session burn checks. All passed/)).toBeNull()
  })

  it("renders finding and clean statuses from the hygiene snapshot prop", () => {
    const session = entry({ sessionId: "synthetic-hygiene-result" })
    list({
      entries: [session],
      hygieneBySession: hygieneSnapshot([
        [
          session,
          {
            evidenceState: "ready",
            unusedResources: null,
            badges: [
              { id: "sessionOverdepth", status: "finding", notAssessedReason: null },
              { id: "modelOverthinking", status: "clean", notAssessedReason: null },
              { id: "overpoweredSubagents", status: "clean", notAssessedReason: null },
              { id: "obsoleteModel", status: "clean", notAssessedReason: null },
              { id: "fastModeOveruse", status: "clean", notAssessedReason: null },
              { id: "excessCacheRehydration", status: "clean", notAssessedReason: null },
            ],
          },
        ],
      ]),
    })

    expect(screen.getByLabelText(/6 session burn checks. 1 failed/)).toHaveTextContent(
      "1/6 failed",
    )
  })

  it("keeps a cyan all-passed verdict above the session title", () => {
    const session = entry({ sessionId: "clean-session", title: "Primary clean title" })
    list({
      entries: [session],
      hygieneBySession: hygieneSnapshot([
        [
          session,
          {
            evidenceState: "ready",
            unusedResources: null,
            badges: [
              "sessionOverdepth",
              "modelOverthinking",
              "overpoweredSubagents",
              "obsoleteModel",
              "fastModeOveruse",
              "excessCacheRehydration",
            ].map((id) => ({
              id: id as SessionHygienePayload["badges"][number]["id"],
              status: "clean" as const,
              notAssessedReason: null,
            })),
          },
        ],
      ]),
    })

    const verdict = screen.getByLabelText(/6 session burn checks. All passed/)
    expect(verdict).toHaveTextContent("6/6 passed")
    expect(screen.getByText("6/6 passed")).toHaveClass("text-burn-check-pass-fill")
    expect(
      screen.getByText("Primary clean title").closest("[data-session-status-bar]"),
    ).toBeNull()
  })

  it("keeps the last completed counts when the session changes", () => {
    const session = entry({ sessionId: "synthetic-hygiene-stale" })
    list({
      entries: [session],
      hygieneBySession: hygieneSnapshot([
        [
          session,
          {
            evidenceState: "stale",
            waitReason: "snapshot",
            checkedAtEpoch: 3600,
            retryAtEpoch: 7200,
            unusedResources: null,
            badges: [
              { id: "sessionOverdepth", status: "finding", notAssessedReason: null },
              { id: "modelOverthinking", status: "clean", notAssessedReason: null },
              { id: "overpoweredSubagents", status: "clean", notAssessedReason: null },
              { id: "obsoleteModel", status: "clean", notAssessedReason: null },
              { id: "fastModeOveruse", status: "clean", notAssessedReason: null },
              { id: "excessCacheRehydration", status: "clean", notAssessedReason: null },
            ],
          },
        ],
      ]),
    })

    expect(screen.getByLabelText(/Last completed burn checks.*5 passed/)).toHaveTextContent(
      "1/6 failed",
    )
    expect(screen.queryByText(/Refreshing/)).toBeNull()
  })

  it("states the last-activity time", () => {
    list({ entries: [entry({ timestamp: at(0, 9) })] })
    expect(screen.getByLabelText(/^Last activity /)).toBeTruthy()
  })
})

describe("SessionList — navigation", () => {
  it("opens a session by click and by keyboard from the row itself", () => {
    const onOpenSession = vi.fn()
    list({ entries: [entry({ title: "Fix the flaky test" })], onOpenSession })
    const row = screen.getByRole("button", { name: /Fix the flaky test/ })

    fireEvent.click(row)
    fireEvent.keyDown(row, { key: "Enter" })
    fireEvent.keyDown(row, { key: " " })
    expect(onOpenSession).toHaveBeenCalledTimes(3)
    expect(onOpenSession).toHaveBeenLastCalledWith(
      expect.objectContaining({ sessionId: "session-1" }),
    )
  })

  it("leaves a row inert when there is nothing to open", () => {
    list({ entries: [entry({ title: "Fix the flaky test" })] })
    expect(screen.queryByRole("button", { name: /Fix the flaky test/ })).toBeNull()
  })

  it("leaves a session with no transcript id inert", () => {
    list({
      entries: [entry({ sessionId: undefined, title: "Untracked" })],
      onOpenSession: vi.fn(),
    })
    expect(screen.queryByRole("button", { name: /Untracked/ })).toBeNull()
  })

  it("renders a vendor watermark only from the injected renderer", () => {
    const renderAgentIcon = vi.fn(() => <span data-testid="agent-icon" />)
    list({ entries: [entry({ surface: "cli" })], renderAgentIcon })
    expect(renderAgentIcon).toHaveBeenCalledWith("claude-code", 40, "cli", "neutral")
    expect(screen.getByTestId("agent-icon")).toBeTruthy()
  })
})

describe("SessionList — grouping", () => {
  it("buckets rows by calendar day and pins the newest label", () => {
    list({
      entries: [
        entry({ sessionId: "a", title: "Today one", timestamp: at(0) }),
        entry({ sessionId: "b", title: "Yesterday one", timestamp: at(1) }),
        entry({ sessionId: "c", title: "Older one", timestamp: at(3) }),
      ],
    })
    expect(screen.getByTestId("activity-pinned-group-label").textContent).toBe("Today")
    expect(screen.getByTestId("activity-pinned-group-label")).not.toHaveClass(
      "uppercase",
      "tracking-wide",
    )
    // The first heading is announced but not painted twice.
    expect(screen.getByText("Yesterday")).toBeTruthy()
    expect(screen.getByText("3 days ago")).toBeTruthy()
  })

  it("keeps the badge metric control inline with the pinned date label", () => {
    list({
      entries: [entry()],
      onBadgeMetricChange: vi.fn(),
      toolbarTopPadding: "space-sm",
    })
    const toolbar = document.querySelector<HTMLElement>("[data-list-display-toolbar]")!
    const control = screen.getByRole("radiogroup", { name: "Session metric" })

    expect(toolbar).toContainElement(control)
    expect(toolbar).toHaveTextContent("Today")
    expect(screen.queryByTestId("activity-pinned-group-label")).not.toBeInTheDocument()
    expect(screen.queryByRole("heading", { name: "Sessions" })).not.toBeInTheDocument()
    expect(control).toHaveAttribute("data-variant", "text-tabs")
    expect(control).toHaveClass("inline-flex")
    expect(control).not.toHaveClass("bg-surface-secondary")
    expect(screen.getByRole("radio", { name: "Week %" })).toBeInTheDocument()
    expect(screen.getByRole("radio", { name: "Cost" })).toHaveClass("text-label")
    expect(screen.getByRole("radio", { name: "Cost" })).toHaveAttribute("aria-describedby")
    expect(screen.getByRole("radio", { name: "Week %" })).toHaveAttribute("aria-describedby")
    expect(toolbar.parentElement).toHaveClass("pt-[var(--space-sm)]")
    expect(toolbar).not.toHaveTextContent("Show")
  })

  it("orders the newest session first within a day", () => {
    list({
      entries: [
        entry({ sessionId: "early", title: "Morning", timestamp: at(0, 9) }),
        entry({ sessionId: "late", title: "Afternoon", timestamp: at(0, 11) }),
      ],
      onOpenSession: vi.fn(),
    })
    const rows = screen.getAllByRole("button", { name: /Morning|Afternoon/ })
    expect(within(rows[0] as HTMLElement).getByText("Afternoon")).toBeTruthy()
  })

  it("drops sessions outside the visible window", () => {
    list({
      entries: [
        entry({ sessionId: "inside", title: "Inside", timestamp: at(2) }),
        entry({ sessionId: "outside", title: "Outside", timestamp: at(9) }),
      ],
    })
    expect(screen.getByText("Inside")).toBeTruthy()
    expect(screen.queryByText("Outside")).toBeNull()
  })
})

describe("SessionList — virtualization", () => {
  it("reports only visible sessions for rechecks after scrolling, filtering and hiding", async () => {
    const setVisibleSessions = vi.fn<NonNullable<SessionListProps["setVisibleSessions"]>>()
    const rows = entries(500)
    const { container, rerender } = list({ entries: rows, setVisibleSessions })
    const visible = () => setVisibleSessions.mock.lastCall?.[0].map((row) => row.sessionId)
    await waitFor(() => expect(visible()).toContain("session-0"))
    expect(visible()!.length).toBeLessThan(
      container.querySelectorAll('[data-virtual-kind="row"]').length,
    )
    const viewport = container.querySelector<HTMLElement>(".ui-scroll-viewport")!
    viewport.scrollTop = 20_000
    fireEvent.scroll(viewport)
    await waitFor(() => {
      expect(visible()).not.toContain("session-0")
      expect(visible()!.length).toBeGreaterThan(0)
    })
    viewport.scrollTop = 0
    fireEvent.scroll(viewport)
    await waitFor(() => expect(visible()).toContain("session-0"))
    const filtered = { entries: rows.slice(-1), days: 7, now: NOW, setVisibleSessions }
    rerender(<SessionList {...filtered} />)
    expect(visible()).toEqual(["session-499"])
    rerender(<SessionList {...filtered} active={false} />)
    expect(visible()).toEqual([])
  })

  it("uses a 12px gap between cards in the same date group", async () => {
    const { container } = list({
      entries: [
        entry({ sessionId: "first", title: "First fixture", timestamp: at(0, 11) }),
        entry({ sessionId: "second", title: "Second fixture", timestamp: at(0, 10) }),
      ],
    })

    await waitFor(() => {
      const rows = [...container.querySelectorAll<HTMLElement>('[data-virtual-kind="row"]')]
      expect(rows).toHaveLength(2)
      expect(rows[0]).not.toHaveClass("pt-3")
      expect(rows[1]).toHaveClass("pt-3")
    })
  })

  it.each([225, 500])("bounds mounted rows for %i sessions", async (count) => {
    list({ entries: entries(count), onOpenSession: vi.fn() })

    await waitFor(() => {
      const mountedRows = screen.getAllByRole("button")
      expect(mountedRows.length).toBeGreaterThan(1)
      expect(mountedRows.length).toBeLessThan(20)
    })
    expect(screen.getByText("Fixture session 0")).toBeTruthy()
    expect(screen.queryByText(`Fixture session ${count - 1}`)).toBeNull()
  })

  it("measures variable row heights without overlap", async () => {
    const { container } = list({
      entries: [
        entry({ sessionId: "normal", title: "Normal fixture", timestamp: at(0, 11) }),
        entry({ sessionId: "tall", title: "Tall fixture", timestamp: at(0, 10) }),
        entry({ sessionId: "after", title: "After fixture", timestamp: at(0, 9) }),
      ],
    })

    await waitFor(() => {
      const rows = [...container.querySelectorAll<HTMLElement>('[data-virtual-kind="row"]')]
      expect(rows).toHaveLength(3)
      const tall = rows.find((row) => row.textContent?.includes("Tall fixture"))!
      const after = rows.find((row) => row.textContent?.includes("After fixture"))!
      const tallStart = Number(tall.style.transform.match(/[-\d.]+/)?.[0])
      const afterStart = Number(after.style.transform.match(/[-\d.]+/)?.[0])
      expect(afterStart).toBeGreaterThanOrEqual(tallStart + tall.offsetHeight)
    })
  })

  it("mounts the final row after scrolling to the end", async () => {
    const { container } = list({
      entries: entries(225),
      onOpenSession: vi.fn(),
      badgeMetric: "weeklyPercent",
      sessionLimitAllocations: {
        generatedAt: NOW.toISOString(),
        allocations: [
          {
            agent: "claude-code",
            sessionId: "session-224",
            wslDistro: null,
            provider: "anthropic",
            displayName: "Claude",
            accountKey: null,
            metric: "weekly",
            windowId: "weekly",
            percent: 7.25,
            confidence: "learned",
          },
        ],
      },
    })
    const viewport = container.querySelector<HTMLElement>(".ui-scroll-viewport")!

    viewport.scrollTop = 20_000
    fireEvent.scroll(viewport)

    await waitFor(() => {
      expect(screen.getByText("Fixture session 224")).toBeTruthy()
      expect(screen.getByText("7.3%")).toBeTruthy()
    })
    expect(screen.queryByText("Fixture session 0")).toBeNull()
    expect(screen.getAllByRole("button").length).toBeLessThan(20)
  })

  it("keeps the focused row mounted while the list scrolls", async () => {
    const { container } = list({ entries: entries(225), onOpenSession: vi.fn() })
    const firstRow = screen.getByRole("button", { name: /Fixture session 0/ })
    const viewport = container.querySelector<HTMLElement>(".ui-scroll-viewport")!

    firstRow.focus()
    viewport.scrollTop = 20_000
    fireEvent.scroll(viewport)

    await waitFor(() => {
      expect(screen.getByText("Fixture session 224")).toBeTruthy()
    })
    expect(firstRow).toBe(document.activeElement)
    expect(screen.getAllByRole("button").length).toBeLessThan(20)
  })

  it("moves Tab focus into the next virtual range", async () => {
    const { container } = list({ entries: entries(225), onOpenSession: vi.fn() })
    const viewport = container.querySelector<HTMLElement>(".ui-scroll-viewport")!
    Object.defineProperty(viewport, "scrollTo", {
      value: ({ top }: ScrollToOptions) => {
        viewport.scrollTop = top ?? 0
        fireEvent.scroll(viewport)
      },
    })
    const mountedRows = screen.getAllByRole("button")
    const lastMounted = mountedRows.at(-1)!
    const previousIndex = Number(
      lastMounted.closest<HTMLElement>("[data-index]")?.dataset.index,
    )
    expect(
      viewport.querySelector(`[data-virtual-kind="row"][data-index="${previousIndex + 1}"]`),
    ).toBeNull()
    lastMounted.focus()

    expect(fireEvent.keyDown(lastMounted, { key: "Tab" })).toBe(false)

    await waitFor(() => {
      const focusedRow = document.activeElement?.closest<HTMLElement>("[data-index]")
      expect(Number(focusedRow?.dataset.index)).toBeGreaterThan(previousIndex)
    })
  })

  it("updates the pinned label from measured group headings", async () => {
    const { container } = list({
      entries: [
        entry({ sessionId: "today", title: "Today fixture", timestamp: at(0) }),
        entry({ sessionId: "yesterday", title: "Yesterday fixture", timestamp: at(1) }),
      ],
    })
    const viewport = container.querySelector<HTMLElement>(".ui-scroll-viewport")!
    const yesterdayHeading = screen.getByRole("heading", { name: "Yesterday" })
    const headingItem = yesterdayHeading.closest<HTMLElement>("[data-index]")!

    viewport.scrollTop = Number(headingItem.style.transform.match(/[-\d.]+/)?.[0])
    fireEvent.scroll(viewport)

    await waitFor(() => {
      expect(screen.getByTestId("activity-pinned-group-label").textContent).toBe("Yesterday")
    })
  })

  it("preserves the viewport callback ref cleanup", () => {
    const cleanupRef = vi.fn()
    const viewportRef = vi.fn((node: HTMLDivElement | null) => (node ? cleanupRef : undefined))
    const { unmount } = list({ viewportRef })

    expect(viewportRef).toHaveBeenCalledWith(expect.any(HTMLDivElement))
    unmount()
    expect(cleanupRef).toHaveBeenCalledOnce()
  })
})

describe("SessionList — shared tooltips", () => {
  it("mounts one owner for every populated list size and none for an empty list", async () => {
    const { container, rerender } = list({ entries: entries(500) })

    await waitFor(() =>
      expect(container.querySelectorAll("[data-session-tooltip-owner]")).toHaveLength(1),
    )
    expect(container.querySelectorAll("[data-shared-tooltip-trigger]").length).toBeGreaterThan(
      1,
    )

    rerender(<SessionList entries={[]} days={7} now={NOW} />)
    expect(container.querySelectorAll("[data-session-tooltip-owner]")).toHaveLength(0)
  })

  it("shares rich status and cost content with fork, repository, and WSL labels", async () => {
    const session = entry({
      additionalRepos: ["avery/docs"],
      hasForkParent: true,
      forkChildCount: 2,
      wslDistro: "Ubuntu-24.04",
      cost: {
        totalUsd: 2.4,
        figureLabel: "Estimated cost",
        models: ["claude-fable-5"],
        breakdownRows: [{ label: "Output", usd: 1.25 }],
      },
    })
    const { container } = list({
      entries: [session],
      hygieneBySession: hygieneSnapshot([
        [
          session,
          {
            evidenceState: "ready",
            unusedResources: null,
            badges: [
              { id: "sessionOverdepth", status: "finding", notAssessedReason: null },
              { id: "modelOverthinking", status: "clean", notAssessedReason: null },
              { id: "overpoweredSubagents", status: "clean", notAssessedReason: null },
              { id: "obsoleteModel", status: "clean", notAssessedReason: null },
              { id: "fastModeOveruse", status: "clean", notAssessedReason: null },
              { id: "excessCacheRehydration", status: "clean", notAssessedReason: null },
            ],
          },
        ],
      ]),
    })
    const status = await screen.findByLabelText(/6 session burn checks. 1 failed/)
    const cost = screen.getByLabelText("Estimated cost $2.40")
    const fork = screen.getByLabelText("Forked from another session")
    const repository = screen.getByText("avery/widgets +1")
    const wsl = screen.getByLabelText("Found in Ubuntu-24.04 on Windows Subsystem for Linux")
    const row = status.closest(".group")!

    vi.useFakeTimers()

    fireEvent.pointerOver(status)
    act(() => vi.advanceTimersByTime(149))
    expect(document.querySelector(".ui-tooltip")).toBeNull()
    act(() => vi.advanceTimersByTime(1))
    expect(document.querySelector(".ui-tooltip")?.textContent).toContain("Burn checks")
    expect(status.dataset.state).toBe("delayed-open")
    expect(status.getAttribute("aria-describedby")).toBe(
      document.querySelector(".ui-tooltip")?.id,
    )
    expect(row.querySelector('[data-state="delayed-open"]')).toBe(status)

    fireEvent.pointerOut(status)
    fireEvent.pointerOver(cost)
    act(() => vi.advanceTimersByTime(150))
    const costTooltip = document.querySelector<HTMLElement>(".ui-tooltip")!
    expect(costTooltip.dataset.side).toBe("bottom")
    expect(costTooltip.textContent).toContain("claude-fable-5")
    expect(costTooltip.textContent).toContain("Output")

    fireEvent.pointerOut(cost)
    fireEvent.pointerOver(fork)
    act(() => vi.advanceTimersByTime(500))
    expect(document.querySelector(".ui-tooltip")?.textContent).toBe(
      "Forked from another session",
    )

    fireEvent.pointerOut(fork)
    fireEvent.pointerOver(repository)
    act(() => vi.advanceTimersByTime(600))
    expect(document.querySelector(".ui-tooltip")).toBeNull()
    expect(repository).not.toHaveAttribute("data-shared-tooltip-trigger")

    fireEvent.pointerOver(wsl)
    act(() => vi.advanceTimersByTime(600))
    expect(document.querySelector(".ui-tooltip")?.textContent).toBe(
      "Found in Ubuntu-24.04 on Windows Subsystem for Linux",
    )
    expect(container.querySelectorAll("[data-session-tooltip-owner]")).toHaveLength(1)
  })

  it("dismisses and clears superseded timers without leaving stale trigger state", () => {
    const { container, unmount } = list({
      entries: [entry({ hasForkParent: true, repo: "avery/widgets", wslDistro: "Ubuntu" })],
    })
    const status = screen.getByLabelText(/Loading burn checks/)
    const fork = screen.getByLabelText("Forked from another session")
    const repository = screen.getByText("avery/widgets")
    const wsl = screen.getByLabelText("Found in Ubuntu on Windows Subsystem for Linux")
    const viewport = container.querySelector<HTMLElement>(".ui-scroll-viewport")!
    vi.useFakeTimers()

    fireEvent.pointerOver(fork)
    act(() => vi.advanceTimersByTime(499))
    fireEvent.pointerOut(fork, { relatedTarget: repository })
    fireEvent.pointerOver(repository, { relatedTarget: fork })
    act(() => vi.advanceTimersByTime(101))
    expect(document.querySelector(".ui-tooltip")).toBeNull()
    expect(fork.dataset.state).toBe("closed")
    fireEvent.scroll(viewport)
    act(() => vi.advanceTimersByTime(499))
    expect(document.querySelector(".ui-tooltip")).toBeNull()

    fireEvent.scroll(viewport)
    expect(document.querySelector(".ui-tooltip")).toBeNull()
    expect(repository).not.toHaveAttribute("data-state")

    fireEvent.focus(status)
    expect(document.querySelector(".ui-tooltip")?.textContent).toContain("Loading burn checks…")
    expect(document.querySelector(".ui-tooltip")?.textContent).not.toContain("Not assessed")
    fireEvent.blur(status)
    expect(document.querySelector(".ui-tooltip")).toBeNull()

    fireEvent.pointerOver(wsl)
    act(() => vi.advanceTimersByTime(600))
    fireEvent.keyDown(document, { key: "Escape" })
    expect(document.querySelector(".ui-tooltip")).toBeNull()
    expect(wsl.dataset.state).toBe("closed")

    fireEvent.pointerOver(repository)
    unmount()
    act(() => vi.runAllTimers())
    expect(document.querySelector(".ui-tooltip")).toBeNull()
  })

  it("does not open a tooltip from a touch pointer", () => {
    list({ entries: [entry({ hasForkParent: true })] })
    const fork = screen.getByLabelText("Forked from another session")
    vi.useFakeTimers()

    fireEvent.pointerOver(fork, { pointerType: "touch" })
    act(() => vi.runAllTimers())

    expect(document.querySelector(".ui-tooltip")).toBeNull()
    expect(fork.dataset.state).toBe("closed")
  })

  it("keeps an open rich tooltip through a list rerender", () => {
    const props: SessionListProps = {
      entries: [
        entry({
          cost: {
            totalUsd: 2.4,
            figureLabel: "Estimated cost",
            models: ["claude-fable-5"],
          },
        }),
      ],
      days: 7,
      now: NOW,
    }
    const { rerender } = render(<SessionList {...props} />)
    const cost = screen.getByLabelText("Estimated cost $2.40")

    fireEvent.focus(cost)
    expect(document.querySelector(".ui-tooltip")?.textContent).toContain("claude-fable-5")
    rerender(<SessionList {...props} />)

    expect(document.querySelector(".ui-tooltip")?.textContent).toContain("claude-fable-5")
    expect(cost.dataset.state).toBe("instant-open")
  })
})

describe("SessionList — empty state", () => {
  it("explains an empty range and announces it once", () => {
    list({ entries: [] })
    expect(screen.getAllByText("No sessions in the last 7 days").length).toBe(2)
    expect(
      screen.getByText("Coding sessions appear here as they are discovered on this machine."),
    ).toBeTruthy()
  })

  it('says "today" for a one-day window', () => {
    list({ entries: [], days: 1 })
    expect(screen.getAllByText("No sessions today").length).toBe(2)
  })

  it("accepts caller-supplied empty copy", () => {
    list({ entries: [], emptyTitle: "Nothing here", emptyDescription: "Try a wider range." })
    expect(screen.getAllByText("Nothing here").length).toBe(2)
    expect(screen.getByText("Try a wider range.")).toBeTruthy()
  })

  it("renders a custom icon and recovery actions with one empty announcement", () => {
    const clearFilters = vi.fn()
    const changeFilters = vi.fn()
    const { container } = list({
      entries: [],
      emptyTitle: "No sessions match these filters",
      emptyDescription: "Try changing or clearing your filters.",
      emptyIcon: <span data-testid="filter-empty-icon" aria-hidden="true" />,
      emptyActions: (
        <>
          <button onClick={clearFilters}>Clear filters</button>
          <button onClick={changeFilters}>Change filters</button>
        </>
      ),
    })

    expect(screen.getByTestId("filter-empty-icon")).toBeInTheDocument()
    expect(container.querySelector(".lucide-square-terminal")).toBeNull()
    expect(container.querySelectorAll('[aria-live="polite"]')).toHaveLength(1)
    expect(container.querySelector('[aria-live="polite"]')).toHaveTextContent(
      "No sessions match these filters",
    )
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }))
    fireEvent.click(screen.getByRole("button", { name: "Change filters" }))
    expect(clearFilters).toHaveBeenCalledOnce()
    expect(changeFilters).toHaveBeenCalledOnce()
  })

  it("omits the icon circle and description for a compact filtered-empty state", () => {
    const clearFilters = vi.fn()
    const { container } = list({
      entries: [],
      emptyTitle: "No matching sessions",
      emptyIcon: null,
      emptyDescription: "",
      emptyActions: <button onClick={clearFilters}>Clear filters</button>,
    })

    const title = screen
      .getAllByText("No matching sessions")
      .find((element) => !element.hasAttribute("aria-live"))!
    expect(title.parentElement?.querySelectorAll("p")).toHaveLength(1)
    expect(title.parentElement?.querySelector(".rounded-full")).toBeNull()
    expect(container.querySelector(".lucide-square-terminal")).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }))
    expect(clearFilters).toHaveBeenCalledOnce()
  })

  it("hides empty metric controls and restores the controlled metric when rows return", () => {
    const onBadgeMetricChange = vi.fn()
    const props: SessionListProps = {
      entries: [entry({ timestamp: at(7) })],
      days: 7,
      now: NOW,
      badgeMetric: "fiveHourPercent",
      onBadgeMetricChange,
      hideEmptyToolbar: true,
    }
    const { rerender } = render(<SessionList {...props} />)

    expect(screen.queryByRole("radiogroup", { name: "Session metric" })).toBeNull()
    rerender(<SessionList {...props} entries={[entry()]} />)
    expect(screen.getByRole("radio", { name: "5h %" })).toHaveAttribute("aria-checked", "true")
    rerender(<SessionList {...props} entries={[]} />)
    expect(screen.queryByRole("radiogroup", { name: "Session metric" })).toBeNull()
    rerender(<SessionList {...props} entries={[entry()]} />)
    expect(screen.getByRole("radio", { name: "5h %" })).toHaveAttribute("aria-checked", "true")
    expect(onBadgeMetricChange).not.toHaveBeenCalled()
  })

  it("keeps the default popover empty presentation and metric controls", () => {
    const { container } = list({ entries: [], onBadgeMetricChange: vi.fn() })

    expect(container.querySelector(".lucide-square-terminal")).toBeInTheDocument()
    expect(
      screen.getByText("Coding sessions appear here as they are discovered on this machine."),
    ).toBeInTheDocument()
    expect(screen.getByRole("radiogroup", { name: "Session metric" })).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Clear filters" })).toBeNull()
    expect(screen.queryByRole("button", { name: "Change filters" })).toBeNull()
  })

  it("shows no day heading at all when the list is empty", () => {
    list({ entries: [] })
    expect(screen.queryByTestId("activity-pinned-group-label")).toBeNull()
  })
})

describe("SessionList — controlled main-window selection", () => {
  it("selects without invoking popover navigation and focuses detail on Enter", () => {
    const onSelect = vi.fn()
    const onOpenDetail = vi.fn()
    const onOpenSession = vi.fn()
    list({ entries: entries(3), selectedKey: null, onSelect, onOpenDetail, onOpenSession })
    const first = screen.getByRole("button", { name: /Fixture session 0/ })
    fireEvent.click(first)
    expect(first).toHaveFocus()
    expect(onSelect).toHaveBeenCalledWith(expect.objectContaining({ sessionId: "session-0" }))
    expect(onOpenSession).not.toHaveBeenCalled()
    fireEvent.keyDown(first, { key: "Enter" })
    expect(onOpenDetail).toHaveBeenCalledWith(
      expect.objectContaining({ sessionId: "session-0" }),
    )
  })

  it("moves selection across virtualized rows and lets Tab leave the collection", async () => {
    const onSelect = vi.fn()
    list({ entries: entries(225), selectedKey: null, onSelect })
    const first = screen.getByRole("button", { name: /Fixture session 0/ })
    first.focus()
    fireEvent.keyDown(first, { key: "End" })
    expect(onSelect).toHaveBeenLastCalledWith(
      expect.objectContaining({ sessionId: "session-224" }),
    )
    await waitFor(() =>
      expect(screen.getByRole("button", { name: /Fixture session 224/ })).toHaveFocus(),
    )
    fireEvent.keyDown(document.activeElement!, { key: "Home" })
    await waitFor(() =>
      expect(screen.getByRole("button", { name: /Fixture session 0/ })).toHaveFocus(),
    )
    expect(fireEvent.keyDown(document.activeElement!, { key: "Tab" })).toBe(true)
  })

  it("pauses active row motion while hidden", () => {
    const { container } = list({
      entries: [entry({ isActive: true })],
      active: false,
      onSelect: vi.fn(),
    })
    expect(container.querySelector(".activity-row-active")).toBeNull()
  })
})

describe("SessionList — virtualized tab entry", () => {
  it("retains one row tab stop after scrolling away while focus is elsewhere", async () => {
    const { container } = list({ entries: entries(225), selectedKey: null, onSelect: vi.fn() })
    const viewport = container.querySelector<HTMLElement>(".ui-scroll-viewport")!
    viewport.scrollTop = 20_000
    fireEvent.scroll(viewport)
    await waitFor(() => expect(screen.getByText("Fixture session 224")).toBeTruthy())
    expect(screen.getByRole("button", { name: /Fixture session 0/ })).toHaveAttribute(
      "tabindex",
      "0",
    )
    expect(container.querySelectorAll('[data-session-row][tabindex="0"]')).toHaveLength(1)
    expect(container.querySelectorAll("[data-session-row]").length).toBeLessThan(20)
  })
})

describe("SessionList — native drag header", () => {
  it("opts in without marking session rows or metric buttons draggable", () => {
    const props = {
      entries: [entry({ isActive: true })],
      days: 7,
      onBadgeMetricChange: vi.fn(),
    }
    const { container, rerender } = render(<SessionList {...props} />)
    expect(container.querySelector("[data-tauri-drag-region]")).toBeNull()
    rerender(<SessionList {...props} draggableHeader />)
    expect(container.querySelector("[data-list-display-toolbar]")).toHaveAttribute(
      "data-tauri-drag-region",
      "deep",
    )
    for (const control of container.querySelectorAll("button, [role=option]")) {
      expect(control).not.toHaveAttribute("data-tauri-drag-region")
    }
  })
})

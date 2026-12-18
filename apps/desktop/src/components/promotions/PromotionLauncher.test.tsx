import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import { noteInteraction, type AgentFoundCount } from "../../lib/ipc"
import type { LiveUsageMeterPayload, LiveUsageSummaryPayload } from "../../lib/providerUsageIpc"
import {
  PromotionSession,
  type PromotionEnvironment,
} from "../../lib/promotions/PromotionSession"
import type { PromotionDefinition } from "../../promotions/types"
import { PromotionLauncher } from "./PromotionLauncher"
import { parsePromotionYaml, validatePromotionDefinition } from "../../promotions/validate"
import { PromotionHost } from "./PromotionHost"

const detection = vi.hoisted(() => ({
  counts: [] as AgentFoundCount[],
  listeners: new Set<() => void>(),
  live: { providers: [], meters: [], errors: [], generatedAt: "" } as LiveUsageSummaryPayload,
  changed: (_live: LiveUsageSummaryPayload) => {},
  fail: false,
}))
vi.mock("../../views/main-window/overview/stepSettings/agentSessionCounts", () => ({
  agentSessionCounts: () => detection.counts,
  subscribeAgentSessionCounts: (listener: () => void) => {
    detection.listeners.add(listener)
    return () => detection.listeners.delete(listener)
  },
}))
vi.mock("../../lib/ipc", () => ({
  EMPTY_LIVE_USAGE: { providers: [], meters: [], errors: [], generatedAt: "" },
  getLiveUsage: async () => {
    if (detection.fail) throw new Error("unavailable")
    return detection.live
  },
  onLiveUsageChanged: async (listener: (live: LiveUsageSummaryPayload) => void) => {
    detection.changed = listener
    return () => {
      detection.changed = () => {}
    }
  },
  noteInteraction: vi.fn(),
}))
const promo: PromotionDefinition = {
  schema_version: 1,
  id: "claude-mod",
  revision: 1,
  title: "Claude Mod",
  sidebar: {
    title: "Claude Mod",
    description: "Usage, resets, and pace above your prompt.",
    link_label: "Find out more",
    badge: "NEW",
    icon: "claude-code",
    priority: 0,
    audience: { type: "detected_agents", agents: ["claude-code"] },
  },
  screens: { announcement: { title: "Claude Mod", description: "Description" } },
}
const claude = (fields: Partial<LiveUsageMeterPayload>): LiveUsageMeterPayload => ({
  provider: "anthropic",
  displayName: "Claude",
  shown: true,
  ...fields,
})
const environment = () => ({
  isManualReady: () => true,
  loadReady: async () => ({
    manual: true,
    automatic: false,
    seenPromotions: ["claude-mod@1"],
    retiredPromotions: [],
    cloudEnabled: false,
    claudeModInstalled: false,
  }),
  onReady: async () => () => {},
  loadVisible: async () => true,
  onVisible: async () => () => {},
  isForeground: () => true,
  restoreLegacySeen: () => [],
  writeSeen: vi.fn(),
  retire: async () => true,
  readLauncherOpened: () => null,
  writeLauncherOpened: vi.fn(),
})
async function mount(catalog = [promo], overrides: Partial<PromotionEnvironment> = {}) {
  const session = new PromotionSession(catalog, { ...environment(), ...overrides })
  const onOpen = vi.fn()
  const onDismissFocus = vi.fn()
  render(
    <PromotionLauncher session={session} onOpen={onOpen} onDismissFocus={onDismissFocus} />,
  )
  await act(async () => {
    for (let i = 0; i < 12; i++) await Promise.resolve()
  })
  return { session, onOpen, onDismissFocus }
}
beforeEach(() => {
  detection.counts = []
  detection.live = { providers: [], meters: [], errors: [], generatedAt: "" }
  detection.fail = false
})
afterEach(cleanup)

describe("promotion sidebar launcher", () => {
  it.each([
    ["Claude sessions", 2, undefined, true],
    ["installation", 0, claude({ detection: "installedNotSignedIn" }), true],
    ["sign-in", 0, claude({ detection: "signedIn" }), true],
    [
      "Claude Desktop",
      0,
      claude({ detection: "notInstalled", desktopAppLabel: "Claude Desktop" }),
      true,
    ],
    ["hidden meter", 0, claude({ detection: "signedIn", shown: false }), true],
    ["Pi-only login", 0, claude({ detection: "signedIn", carrierLabel: "Pi" }), false],
    ["unknown detection", 0, undefined, false],
    ["undetected", 0, claude({ detection: "notInstalled" }), false],
  ] as const)(
    "uses shared Agents detection for %s",
    async (_label, sessions, meter, visible) => {
      detection.counts = [{ agent: "claude-code", sessions, done: true }]
      detection.live = { ...detection.live, meters: meter ? [meter] : [] }
      await mount()
      expect(screen.queryByRole("button", { name: "Claude Mod, new" }) !== null).toBe(visible)
    },
  )
  it("keeps unknown and failed detection hidden without treating other agents as Claude", async () => {
    detection.counts = [{ agent: "codex", sessions: 10, done: true }]
    detection.fail = true
    await mount()
    expect(screen.queryByRole("button")).toBeNull()
  })
  it("updates from live detection events without starting a provider refresh", async () => {
    await mount()
    expect(screen.queryByRole("button")).toBeNull()
    act(() =>
      detection.changed({ ...detection.live, meters: [claude({ detection: "signedIn" })] }),
    )
    expect(screen.getByRole("button", { name: "Claude Mod, new" })).toBeVisible()
    act(() => detection.changed(detection.live))
    expect(screen.queryByRole("button")).toBeNull()
  })
  it("opens one named announcement, retains NEW, and keeps the launcher available", async () => {
    detection.counts = [{ agent: "claude-code", sessions: 1, done: true }]
    const { session, onOpen } = await mount()
    fireEvent.click(screen.getByRole("button", { name: "Claude Mod, new" }))
    expect(onOpen).toHaveBeenCalledOnce()
    expect(session.takeReveal()).toBe(false)
    expect(session.getSnapshot()).toMatchObject({
      selected: promo,
      screen: "announcement",
      manual: true,
    })
    expect(screen.getByRole("button", { name: "Claude Mod, new" })).toBeInTheDocument()
    expect(screen.getByText("NEW")).toBeVisible()
    act(() => session.close())
    fireEvent.click(screen.getByRole("button", { name: "Claude Mod, new" }), {
      detail: 1,
    })
    expect(onOpen).toHaveBeenCalledTimes(2)
    expect(session.takeReveal()).toBe(true)
  })
  it("hides the launcher if the shipped campaign is missing or development-only", async () => {
    detection.counts = [{ agent: "claude-code", sessions: 1, done: true }]
    await mount([{ ...promo, development_only: true }])
    expect(screen.queryByRole("button")).toBeNull()
  })
})

const generalPromo = (overrides: Record<string, unknown> = {}) =>
  validatePromotionDefinition({
    ...parsePromotionYaml(
      `schema_version: 1
id: general-feature
revision: 1
title: Feature announcement
sidebar:
  title: A different feature
  description: Available for every vendor.
  audience:
    type: all
screens:
  announcement:
    title: General feature announcement
    description: Details from the selected definition.
`,
      "synthetic-general-promo.yaml",
    ),
    ...overrides,
  })

describe("YAML-driven sidebar selection", () => {
  it.each([true, false])(
    "filters opt-in cards for the desktop build (Cloud: %s)",
    async (cloudEnabled) => {
      detection.counts = [{ agent: "claude-code", sessions: 1, done: true }]
      const general = generalPromo({ id: "z-general" })
      const restricted = generalPromo({
        local_only: true,
        sidebar: { ...general.sidebar, title: "Local-only feature" },
      })
      const ready = await environment().loadReady()
      const overrides = { loadReady: async () => ({ ...ready, cloudEnabled }) }
      await mount([promo, restricted, general], overrides)
      expect(screen.getByRole("button", { name: "Claude Mod, new" })).toBeVisible()
      await act(async () =>
        fireEvent.click(screen.getByRole("button", { name: "Hide Claude Mod promotion" })),
      )
      expect(
        screen.getByRole("button", {
          name: cloudEnabled ? "A different feature" : "Local-only feature",
        }),
      ).toBeVisible()
    },
  )

  it("waits for retirement history before showing a card", async () => {
    let resolve!: (value: Awaited<ReturnType<PromotionEnvironment["loadReady"]>>) => void
    const { loadReady } = environment()
    const { session } = await mount([generalPromo()], {
      loadReady: () =>
        new Promise((done) => {
          resolve = done
        }),
    })
    expect(screen.queryByRole("button")).toBeNull()
    await act(async () =>
      resolve({ ...(await loadReady()), retiredPromotions: ["general-feature"] }),
    )
    expect(session.getSnapshot().retiredPromotions).toEqual(new Set(["general-feature"]))
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("keeps the card on failure and moves focus when a retry retires it", async () => {
    detection.counts = [{ agent: "claude-code", sessions: 1, done: true }]
    const retire = vi
      .fn()
      .mockRejectedValueOnce(new Error("save failed"))
      .mockResolvedValue(true)
    const { session, onOpen, onDismissFocus } = await mount([promo], { retire })
    const hide = screen.getByRole("button", { name: "Hide Claude Mod promotion" })
    hide.focus()
    await act(async () => fireEvent.click(hide))
    expect(screen.getByRole("status")).toHaveTextContent("Could not hide this promotion.")
    expect(hide).toHaveFocus()
    await act(async () => fireEvent.click(hide))
    expect(screen.queryByRole("button")).toBeNull()
    expect(session.getSnapshot().selected).toBeNull()
    expect(onOpen).not.toHaveBeenCalled()
    expect(onDismissFocus).toHaveBeenCalledOnce()
    expect(retire.mock.calls).toEqual([["claude-mod"], ["claude-mod"]])
  })

  it("keeps onboarding and pending dismissals isolated from other cards", async () => {
    let changeReadiness!: Parameters<PromotionEnvironment["onReady"]>[0]
    let commitClaude!: (saved: boolean) => void
    let commitGeneral!: (saved: boolean) => void
    const retire = vi
      .fn()
      .mockReturnValueOnce(new Promise<boolean>((resolve) => (commitClaude = resolve)))
      .mockReturnValueOnce(new Promise<boolean>((resolve) => (commitGeneral = resolve)))
    const ready = await environment().loadReady()
    detection.live = { ...detection.live, meters: [claude({ detection: "signedIn" })] }
    const { session, onDismissFocus } = await mount(
      [promo, generalPromo({ id: "z-general" })],
      {
        loadReady: async () => ({ ...ready, manual: false }),
        onReady: async (listener) => {
          changeReadiness = listener
          return () => {}
        },
        retire,
      },
    )
    expect(screen.queryByRole("button")).toBeNull()
    await session.dismissFromLauncher("claude-mod", vi.fn())
    expect(retire).not.toHaveBeenCalled()
    act(() => changeReadiness(ready))
    fireEvent.click(screen.getByRole("button", { name: "Hide Claude Mod promotion" }))
    act(() => detection.changed({ ...detection.live, meters: [] }))
    const hide = screen.getByRole("button", { name: "Hide A different feature promotion" })
    hide.focus()
    fireEvent.click(hide)
    await act(async () => commitClaude(true))
    expect(hide).toHaveFocus()
    expect(hide).toHaveAttribute("aria-disabled", "true")
    expect(onDismissFocus).not.toHaveBeenCalled()
    await act(async () => commitGeneral(true))
    expect(screen.queryByRole("button")).toBeNull()
    expect(onDismissFocus).toHaveBeenCalledOnce()
  })

  it("offers the next eligible card after retiring a higher priority campaign", async () => {
    detection.counts = [{ agent: "claude-code", sessions: 1, done: true }]
    await mount([promo, generalPromo({ id: "z-general" })])
    await act(async () =>
      fireEvent.click(screen.getByRole("button", { name: "Hide Claude Mod promotion" })),
    )
    expect(screen.getByRole("button", { name: "A different feature" })).toBeVisible()
  })

  it("waits for one committed save before removing the card and reporting dismissal", async () => {
    detection.counts = [{ agent: "claude-code", sessions: 1, done: true }]
    vi.mocked(noteInteraction).mockClear()
    let commit!: (added: boolean) => void
    const retire = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          commit = resolve
        }),
    )
    await mount([{ ...promo, analytics: { campaign: "claude_mod" } }], { retire })
    const hide = screen.getByRole("button", { name: "Hide Claude Mod promotion" })
    fireEvent.click(hide)
    fireEvent.click(hide)
    expect(hide).toHaveAttribute("aria-disabled", "true")
    expect(retire).toHaveBeenCalledOnce()
    expect(noteInteraction).not.toHaveBeenCalled()
    await act(async () => commit(true))
    expect(hide).not.toBeInTheDocument()
    expect(noteInteraction).toHaveBeenCalledExactlyOnceWith({
      kind: "promotionInteraction",
      campaign: "claude_mod",
      origin: "user",
      action: "launcher_dismissed",
    })
  })

  it("renders a generic card without detection, badge, or link, and opens its own announcement", async () => {
    const general = generalPromo()
    const { session } = await mount([promo, general])
    render(<PromotionHost session={session} />)
    const launcher = screen.getByRole("button", { name: "A different feature" })
    expect(launcher).toHaveTextContent("Available for every vendor.")
    expect(launcher.querySelector(".lucide-megaphone")).not.toBeNull()
    expect(launcher.querySelector(".promotion-launcher-badge")).toBeNull()
    expect(launcher.querySelector(".lucide-arrow-right")).toBeNull()
    fireEvent.click(launcher)
    expect(session.getSnapshot().selected?.id).toBe("general-feature")
    expect(screen.getByRole("heading", { name: "General feature announcement" })).toBeVisible()
  })

  it("chooses higher priority and breaks ties by ascending ID without changing catalog order", async () => {
    const low = generalPromo({ id: "low" })
    const high = generalPromo({
      id: "z-high",
      sidebar: { ...low.sidebar, title: "High priority", priority: 10 },
    })
    const tie = generalPromo({
      id: "a-high",
      sidebar: { ...high.sidebar, title: "Tie winner" },
    })
    const { session } = await mount([low, high, tie])
    fireEvent.click(screen.getByRole("button", { name: "Tie winner" }))
    expect(session.getSnapshot().selected?.id).toBe("a-high")
    expect(session.getSnapshot().availableCatalog.map((entry) => entry.id)).toEqual([
      "low",
      "z-high",
      "a-high",
    ])
  })

  it("ignores high-priority promos without matching audiences, sidebar content, or production status", async () => {
    const general = generalPromo()
    const targeted = generalPromo({
      id: "targeted",
      sidebar: {
        ...general.sidebar,
        priority: 100,
        audience: { type: "detected_agents", agents: ["codex"] },
      },
    })
    const dev = generalPromo({
      id: "development",
      development_only: true,
      sidebar: { ...general.sidebar, priority: 200 },
    })
    const { sidebar: _sidebar, ...withoutSidebar } = promo
    await mount([withoutSidebar, targeted, dev, general])
    expect(screen.getAllByRole("button")).toHaveLength(2)
    expect(screen.getByRole("button", { name: "A different feature" })).toBeVisible()
  })

  it("matches any targeted agent and updates when session counts change", async () => {
    const general = generalPromo()
    const targeted = generalPromo({
      id: "targeted",
      sidebar: {
        ...general.sidebar,
        title: "For detected agents",
        priority: 10,
        icon: "codex",
        audience: { type: "detected_agents", agents: ["claude-code", "codex"] },
      },
    })
    const { session } = await mount([general, targeted])
    expect(screen.getByRole("button", { name: "A different feature" })).toBeVisible()
    act(() => {
      detection.counts = [{ agent: "codex", sessions: 2, done: true }]
      for (const listener of detection.listeners) listener()
    })
    fireEvent.click(screen.getByRole("button", { name: "For detected agents" }))
    expect(session.getSnapshot().selected?.id).toBe("targeted")
    act(() => {
      session.close()
      detection.counts = []
      for (const listener of detection.listeners) listener()
    })
    expect(screen.getByRole("button", { name: "A different feature" })).toBeVisible()
  })

  it("selects and retires an agent card as live detection changes", async () => {
    const general = generalPromo()
    const targeted = generalPromo({
      id: "targeted",
      sidebar: {
        ...general.sidebar,
        title: "Codex feature",
        priority: 10,
        audience: { type: "detected_agents", agents: ["codex"] },
      },
    })
    await mount([general, targeted])
    act(() =>
      detection.changed({
        ...detection.live,
        meters: [
          { provider: "openai", displayName: "Codex", shown: false, detection: "signedIn" },
        ],
      }),
    )
    expect(screen.getByRole("button", { name: "Codex feature" })).toBeVisible()
    act(() => detection.changed(detection.live))
    expect(screen.getByRole("button", { name: "A different feature" })).toBeVisible()
  })

  it("supports explicit generic and agent icons independently of audience", async () => {
    const general = generalPromo()
    await mount([
      generalPromo({
        sidebar: {
          ...general.sidebar,
          icon: "megaphone",
          badge: "BETA",
          link_label: "Explore",
        },
      }),
    ])
    const card = screen.getByRole("button", { name: "A different feature, beta" })
    expect(card.querySelector(".lucide-megaphone")).not.toBeNull()
    expect(card).toHaveTextContent("BETA")
    expect(card).toHaveTextContent("Explore")
    expect(card.querySelector(".lucide-arrow-right")).not.toBeNull()
    cleanup()
    await mount([generalPromo({ sidebar: { ...general.sidebar, icon: "claude-code" } })])
    expect(
      screen
        .getByRole("button", { name: "A different feature" })
        .querySelector(".lucide-megaphone"),
    ).toBeNull()
  })

  it("renders two decorative portraits for the team-avatars icon without agent detection", async () => {
    const general = generalPromo()
    await mount([generalPromo({ sidebar: { ...general.sidebar, icon: "team-avatars" } })])
    const card = screen.getByRole("button", { name: "A different feature" })
    const portraits = card.querySelectorAll('img[alt=""]')
    expect(portraits).toHaveLength(2)
    expect(portraits[0]?.getAttribute("src")).not.toBe(portraits[1]?.getAttribute("src"))
    expect(card.querySelector(".lucide-megaphone")).toBeNull()
  })

  it("renders no card when every definition omits sidebar metadata", async () => {
    const { sidebar: _sidebar, ...withoutSidebar } = promo
    await mount([withoutSidebar])
    expect(screen.queryByRole("button")).toBeNull()
  })
})

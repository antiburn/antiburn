import { createElement } from "react"
import { screen, waitFor } from "@testing-library/react"
import { describe, expect, it, vi } from "vitest"
import {
  APP_SEARCH_CATALOG,
  groupAppResults,
  resolveSettingsSearchTarget,
  searchApp,
} from "./appSearch"
import { SETTINGS_PANES } from "./settingsPanes"
import { CHECK_LABELS } from "./presentation/checkReport"
import { AGENT_SLUGS } from "./presentation/agents"
import { BurnChecksView } from "../views/main-window/BurnChecksView"
import {
  aggregate,
  report,
  setup,
} from "../views/main-window/burn-checks/tests/burnChecksTestSupport"
import {
  SETTINGS_SEARCH_TARGETS,
  parseSettingsSearchRequest,
  settingsSearchRequest,
} from "./settingsSearchTargets"

describe("static app search", () => {
  it.each(["retention", "keep session data", "older sessions", "historical scan"])(
    "routes %s to the Sessions retention row",
    (query) => {
      expect(searchApp(query)[0]).toMatchObject({
        label: "Session retention",
        target: { kind: "setting", control: "retention" },
      })
    },
  )

  it.each([
    "sessionsOverDepth",
    "unusedSkills",
    "overuseOfFastMode",
    "modelOverthinking",
  ] as const)("keeps local check %s available without a decision connection", (check) => {
    expect(
      searchApp("", "macos", false).some(
        (result) => result.target.kind === "check" && result.target.check === check,
      ),
    ).toBe(true)
    expect(
      searchApp("", "macos", true).some(
        (result) => result.target.kind === "check" && result.target.check === check,
      ),
    ).toBe(true)
  })
  it("resolves a local check key", () => {
    expect(searchApp("sessionsOverDepth")[0]?.target).toEqual({
      kind: "check",
      check: "sessionsOverDepth",
    })
  })
  it("searches installed check names and routes to their effective identity", () => {
    const result = searchApp("repeated failures", "macos", true, [
      {
        effectiveId: "installed:failed-retry-loop",
        name: "Failed retry loop",
        aliases: ["repeated failures"],
        availability: { status: "invalid", reason: "Invalid YAML" },
      },
    ])[0]
    expect(result).toMatchObject({
      id: "installed-check:installed:failed-retry-loop",
      label: "Failed retry loop",
      detail: "Checks",
      target: { kind: "installedCheck", check: "installed:failed-retry-loop" },
    })
  })
  it.each(["sessionsOverDepth", "sessionsoverdepth"])("resolves %s", (query) => {
    expect(searchApp(query)[0]?.target).toEqual({ kind: "check", check: "sessionsOverDepth" })
  })
  it.each(["macos", "windows", "linux"] as const)(
    "opens and focuses unassessed local checks on %s without changing values",
    async (platform) => {
      HTMLElement.prototype.scrollIntoView = vi.fn()
      const result = searchApp("sessionsOverDepth", platform)[0]!
      expect(result).toMatchObject({
        label: "Session overdepth",
        target: { kind: "check", check: "sessionsOverDepth" },
      })
      if (result.target.kind !== "check") throw new Error("Expected a check destination")
      const categories = [
        {
          ...report.categories[0]!,
          id: result.target.check,
          finding: 0,
          clean: 0,
          unavailable: 1,
          lifecycle: null,
          estimatedTokenBurnBasisPoints: null,
        },
      ]
      const before = structuredClone(categories)
      const { session, view, adapter } = setup(null, false, aggregate, {
        ...report,
        categories,
      })
      await screen.findByRole("button", { name: /Not assessed \(1\)/ })
      expect(
        screen.queryByRole("button", { name: /Session overdepth/ }),
      ).not.toBeInTheDocument()
      view.rerender(
        createElement(BurnChecksView, {
          active: true,
          session,
          focusedCheck: result.target.check,
          focusRevision: 1,
        }),
      )
      const row = await screen.findByRole("button", {
        name: /Session overdepth.*Not assessed/,
      })
      await waitFor(() => expect(row).toHaveFocus())
      expect(row).toHaveAttribute("aria-pressed", "true")
      expect(categories).toEqual(before)
      expect(adapter.getReport).toHaveBeenCalledOnce()
      expect(screen.queryByRole("button", { name: "Fix" })).not.toBeInTheDocument()
      expect(screen.queryByRole("button", { name: "Copy fix prompt" })).not.toBeInTheDocument()
    },
  )

  it("keeps the top-level Sessions destination searchable", () => {
    expect(searchApp("Sessions")[0]).toMatchObject({
      id: "activity",
      target: {
        kind: "view",
        section: "activity",
        filters: { agents: [], result: "all", spend: "all" },
      },
    })
  })
  it("resolves memory to the Memories view", () => {
    expect(searchApp("memory")[0]).toMatchObject({
      id: "memories",
      target: { kind: "view", section: "memories" },
    })
  })
  it.each(["macos", "windows", "linux"] as const)(
    "uses the visible tray label on %s",
    (platform) => {
      expect(searchApp("tray icon", platform)[0]?.label).toBe(
        platform === "macos" ? "Show in menubar" : "Show system tray icon",
      )
    },
  )
  it("covers every pane and check with unique canonical destinations", () => {
    expect(new Set(APP_SEARCH_CATALOG.map((result) => result.id)).size).toBe(
      APP_SEARCH_CATALOG.length,
    )
    for (const { id: pane } of SETTINGS_PANES)
      expect(
        APP_SEARCH_CATALOG.some(
          ({ target }) => target.kind === "setting" && target.pane === pane && !target.control,
        ),
      ).toBe(true)
    for (const check of Object.keys(CHECK_LABELS))
      expect(
        APP_SEARCH_CATALOG.some(
          ({ target }) => target.kind === "check" && target.check === check,
        ),
      ).toBe(true)
  })
  it("prioritizes exact labels and resolves aliases without duplicate results", () => {
    expect(searchApp("Limits")[0]?.target).toEqual({ kind: "view", section: "quota" })
    expect(searchApp("Theme")[0]?.target).toEqual({
      kind: "setting",
      control: "theme",
    })
    expect(searchApp("telemetry")[0]?.target).toEqual({
      kind: "setting",
      control: "analytics",
    })
    expect(searchApp("MCP").filter(({ id }) => id === "check:unusedMcpServers")).toHaveLength(1)
    expect(searchApp("cache misses")[0]?.target).toEqual({
      kind: "setting",
      control: "cacheChurnCheck",
    })
    expect(searchApp("unusedSkills")[0]?.target).toEqual({
      kind: "check",
      check: "unusedSkills",
    })
    expect(searchApp("  tHeMe  ")[0]?.label).toBe("Theme")
  })
  it("groups and bounds matches, with no session-data group in PR1", () => {
    for (const query of ["", "settings", "session", "check"]) {
      const groups = groupAppResults(query)
      expect(groups.every((group) => group.results.length <= 5)).toBe(true)
      expect(groups.some((group) => group.label === "Sessions")).toBe(false)
      const ids = groups.flatMap((group) => group.results.map(({ id }) => id))
      expect(new Set(ids).size).toBe(ids.length)
    }
    expect(groupAppResults("nonsense-no-match")).toEqual([])
  })
  it.each(["macos", "windows", "linux"] as const)(
    "keeps configured labels and aliases discoverable on %s",
    (platform) => {
      for (const result of APP_SEARCH_CATALOG) {
        for (const query of [result.label, ...result.aliases]) {
          const matches = searchApp(query, platform, true, [], true).map(({ id }) => id)
          if (!result.platform || result.platform === platform) {
            expect(matches, query).toContain(result.id)
          } else {
            expect(matches, query).not.toContain(result.id)
          }
        }
      }
      expect(searchApp("burn checks", platform)[0]).toMatchObject({
        id: "burnChecks",
        label: "Checks",
        target: { kind: "view", section: "burnChecks" },
      })
    },
  )
  it("retains settings controls and agent filter targets", () => {
    for (const [control, entry] of Object.entries(SETTINGS_SEARCH_TARGETS)) {
      expect(searchApp(entry.label, "macos", true, [], true)).toContainEqual(
        expect.objectContaining({
          target: { kind: "setting", control },
        }),
      )
    }
    for (const agent of AGENT_SLUGS) {
      expect(searchApp(agent)).toContainEqual(
        expect.objectContaining({
          target: {
            kind: "view",
            section: "activity",
            filters: { agents: [agent], result: "all", spend: "all" },
          },
        }),
      )
    }
  })
  it("excludes fixed session-filter shortcuts and aliases on every platform", () => {
    for (const platform of ["macos", "windows", "linux"] as const) {
      for (const label of ["Notable", "Material", "Failing", "Passing", "All"]) {
        expect(searchApp(`${label} Sessions`, platform)).toEqual([])
      }
      expect(
        searchApp("", platform).filter(
          ({ target }) =>
            target.kind === "view" &&
            target.filters &&
            (target.filters.result !== "all" || target.filters.spend !== "all"),
        ),
      ).toEqual([])
    }
  })
  it("roundtrips stable settings targets and rejects unknown or mismatched targets", () => {
    for (const [control, target] of Object.entries(SETTINGS_SEARCH_TARGETS)) {
      const key = control as keyof typeof SETTINGS_SEARCH_TARGETS
      expect(parseSettingsSearchRequest(settingsSearchRequest(target.pane, key))).toEqual({
        pane: target.pane,
        control,
      })
    }
    expect(parseSettingsSearchRequest("privacy")).toEqual({ pane: "privacy", control: null })
    for (const invalid of [
      "other",
      "usage#theme",
      "privacy#unknown",
      "privacy#analytics#extra",
      "privacy#__proto__",
    ])
      expect(parseSettingsSearchRequest(invalid)).toBeNull()
  })
  it("keeps links to retired panes working", () => {
    for (const [request, target] of [
      ["appearance", { pane: "general", control: null }],
      ["appearance#theme", { pane: "general", control: "theme" }],
      ["appearance#allResources", { pane: "general", control: null }],
      ["cli#cliCommand", { pane: "agents", control: "cliCommand" }],
    ] as const)
      expect(parseSettingsSearchRequest(request)).toEqual(target)
  })
  it("opens the Agents, Sessions, and Checks controls in their Settings panes", () => {
    for (const [control, pane] of [
      ["sourceAgents", "agents"],
      ["recentDays", "sessions"],
      ["typeSafeApiKey", "checks"],
    ] as const) {
      expect(resolveSettingsSearchTarget({ kind: "setting", control })).toEqual({
        pane,
        control,
      })
      expect(searchApp(SETTINGS_SEARCH_TARGETS[control].label, "macos")).toContainEqual(
        expect.objectContaining({ id: `settings:${pane}:${control}` }),
      )
    }
    const groups = groupAppResults("session retention", "macos")
    expect(groups.map((group) => group.label)).toEqual(["Best match"])
    expect(groups[0]!.results[0]!.detail).toBe("Settings · Privacy")
  })
})

it("routes connection management aliases to Agents settings", () => {
  for (const query of ["integrations", "connections", "hooks", "plugins", "extensions"]) {
    expect(
      searchApp(query).some(
        (result) =>
          result.target.kind === "setting" && result.target.control === "sourceAgents",
      ),
    ).toBe(true)
  }
})

it("excludes Cloud search controls unless the native feature is enabled", () => {
  expect(searchApp("workspace uploads")).toEqual([])
  expect(searchApp("workspace uploads", "macos", true, [], true)).toContainEqual(
    expect.objectContaining({ id: "settings:sessions:cloudUpload" }),
  )
  expect(searchApp("Cloud sources")).toEqual([])
  expect(searchApp("Cloud sources", "macos", true, [], true)).toContainEqual(
    expect.objectContaining({ id: "settings:sessions:cloudFolders" }),
  )
  expect(searchApp("session folders", "macos", true, [], true)).toEqual(
    expect.arrayContaining([
      expect.objectContaining({ id: "settings:sessions:cloudFolders" }),
      expect.objectContaining({ id: "settings:sessions:sourceScanning" }),
    ]),
  )
})

it.each(["scan folders", "session folders", "saved scan settings"])(
  "finds local scanning settings for %s without Cloud",
  (query) => {
    expect(searchApp(query)).toContainEqual(
      expect.objectContaining({ id: "settings:sessions:sourceScanning" }),
    )
  },
)

import { AGENT_SLUGS, agentSessionFilterLabel } from "./presentation/agents"
import { CHECK_DEFINITIONS, isCheckAvailable } from "./presentation/checkDefinitions"
import type { BurnCheckDetectorId, InstalledCheckId } from "./insightsIpc"
import type { CheckAvailability } from "./checkAvailability"
import { detectPlatform, type Platform } from "./platform"
import { MAIN_VIEWS, type MainViewId } from "./navigation/mainViews"

import type { SessionFilters } from "./sessionFilters"
import { SETTINGS_PANES, settingsPaneLabel, type SettingsPane } from "./settingsPanes"
import {
  settingsControlLabel,
  SETTINGS_SEARCH_TARGETS,
  type SettingsControlId,
} from "./settingsSearchTargets"

export type SettingsSearchTarget =
  | { kind: "setting"; pane: SettingsPane; control?: never }
  | { kind: "setting"; control: SettingsControlId; pane?: never }

export type AppSearchTarget =
  | { kind: "view"; section: Exclude<MainViewId, "activity">; filters?: never }
  | { kind: "view"; section: "activity"; filters?: SessionFilters }
  | SettingsSearchTarget
  | { kind: "check"; check: BurnCheckDetectorId }
  | { kind: "installedCheck"; check: InstalledCheckId }

export function resolveSettingsSearchTarget(target: SettingsSearchTarget): {
  pane: SettingsPane
  control: SettingsControlId | undefined
} {
  return target.control
    ? { pane: SETTINGS_SEARCH_TARGETS[target.control].pane, control: target.control }
    : { pane: target.pane, control: undefined }
}

function viewTarget(section: MainViewId): AppSearchTarget {
  return section === "activity"
    ? { kind: "view", section, filters: { agents: [], result: "all", spend: "all" } }
    : { kind: "view", section }
}

export type AppSearchResult = {
  id: string
  label: string
  detail: string
  aliases: readonly string[]
  target: AppSearchTarget
  platform?: "macos"
  feature?: "cloud"
}
export type AppSearchGroup = { label: string; results: AppSearchResult[] }

export const APP_SEARCH_CATALOG: readonly AppSearchResult[] = [
  ...MAIN_VIEWS.map(({ id: section, label, aliases }) => ({
    id: section,
    label,
    detail: "Features",
    aliases,
    target: viewTarget(section),
  })),
  ...AGENT_SLUGS.map((agent) => ({
    id: `filter:agent:${agent}`,
    label: agentSessionFilterLabel(agent).replace(/ Sessions$/, " sessions"),
    detail: "Features",
    aliases: [agent, "agent filter"],
    target: {
      kind: "view" as const,
      section: "activity" as const,
      filters: { agents: [agent], result: "all" as const, spend: "all" as const },
    },
  })),
  ...SETTINGS_PANES.map(({ id: pane, label }) => ({
    id: `settings:${pane}`,
    label: `${label} settings`,
    detail: "Settings",
    aliases: [pane],
    target: { kind: "setting" as const, pane },
  })),
  ...Object.entries(SETTINGS_SEARCH_TARGETS)
    .filter(([, entry]) => !("legacy" in entry))
    .map(([control, entry]) => ({
      id: `settings:${entry.pane}:${control}`,
      label: entry.label,
      detail: `Settings · ${settingsPaneLabel(entry.pane)}`,
      aliases: entry.aliases,
      target: {
        kind: "setting" as const,
        control: control as SettingsControlId,
      },
      ...("platform" in entry ? { platform: entry.platform } : {}),
      ...("feature" in entry ? { feature: entry.feature } : {}),
    })),
  ...Object.entries(CHECK_DEFINITIONS).map(([check, { label, aliases }]) => ({
    id: `check:${check}`,
    label,
    detail: "Checks",
    aliases: [check, ...aliases],
    target: { kind: "check" as const, check: check as BurnCheckDetectorId },
  })),
]

export function searchApp(
  query: string,
  platform: Platform = detectPlatform(),
  checksAvailable = true,
  installedChecks: CheckAvailability["installedChecks"] = [],
  cloudEnabled = false,
): AppSearchResult[] {
  const normalized = query.trim().toLocaleLowerCase().slice(0, 200)
  const words = normalized.split(/\s+/).filter(Boolean)
  const catalog = [
    ...APP_SEARCH_CATALOG,
    ...installedChecks.map((check) => ({
      id: `installed-check:${check.effectiveId}`,
      label: check.name,
      detail: "Checks",
      aliases: [check.effectiveId, ...check.aliases],
      target: { kind: "installedCheck" as const, check: check.effectiveId },
    })),
  ]
  return catalog
    .filter(
      (result) =>
        (!("platform" in result) || !result.platform || result.platform === platform) &&
        (!("feature" in result) || result.feature !== "cloud" || cloudEnabled) &&
        (result.target.kind !== "check" ||
          isCheckAvailable(result.target.check, checksAvailable)),
    )
    .map((result) => {
      if (result.target.kind !== "setting" || !result.target.control) return result
      const label = settingsControlLabel(result.target.control, platform)
      return label === result.label
        ? result
        : { ...result, label, aliases: [...result.aliases, result.label] }
    })
    .map((result, index) => {
      const label = result.label.toLocaleLowerCase()
      const text = [label, result.detail, ...result.aliases].join(" ").toLocaleLowerCase()
      const score =
        label === normalized
          ? 4
          : label.startsWith(normalized)
            ? 3
            : result.aliases.some((alias) => alias.toLocaleLowerCase() === normalized)
              ? 2
              : 1
      return { result, index, score, matches: words.every((word) => text.includes(word)) }
    })
    .filter((entry) => entry.matches)
    .sort((a, b) => b.score - a.score || a.index - b.index)
    .map((entry) => entry.result)
}

export function groupAppResults(
  query: string,
  platform?: Platform,
  checksAvailable = true,
  installedChecks: CheckAvailability["installedChecks"] = [],
  cloudEnabled = false,
): AppSearchGroup[] {
  const results = searchApp(query, platform, checksAvailable, installedChecks, cloudEnabled)
  const best = query.trim() ? results[0] : undefined
  const remaining = results.filter((result) => result !== best)
  const groups: AppSearchGroup[] = best ? [{ label: "Best match", results: [best] }] : []
  for (const [kind, label] of [
    ["view", "Features"],
    ["setting", "Settings"],
    ["check", "Checks"],
  ] as const) {
    const matches = remaining
      .filter(
        (result) =>
          result.target.kind === kind ||
          (kind === "check" && result.target.kind === "installedCheck"),
      )
      .slice(0, 5)
    if (matches.length) groups.push({ label, results: matches })
  }
  return groups
}

import { describe, expect, it } from "vitest"

import { isSettingsPane, resolveSettingsPane } from "./settingsPanes"

describe("isSettingsPane", () => {
  it("recognizes every registered pane", () => {
    for (const pane of [
      "general",
      "agents",
      "sessions",
      "checks",
      "notifications",
      "usage",
      "privacy",
      "about",
    ]) {
      expect(isSettingsPane(pane)).toBe(true)
    }
  })

  it("rejects unknown values and non-strings", () => {
    expect(isSettingsPane("insights")).toBe(false)
    expect(isSettingsPane("reports")).toBe(false)
    expect(isSettingsPane(undefined)).toBe(false)
    expect(isSettingsPane(7)).toBe(false)
  })

  it("opens the pane that now holds a retired pane's settings", () => {
    expect(isSettingsPane("appearance")).toBe(false)
    expect(isSettingsPane("cli")).toBe(false)
    expect(resolveSettingsPane("appearance")).toBe("general")
    expect(resolveSettingsPane("cli")).toBe("agents")
    expect(resolveSettingsPane("usage")).toBe("usage")
    expect(resolveSettingsPane("sources")).toBeNull()
    expect(resolveSettingsPane("constructor")).toBeNull()
  })

  it("rejects the retired Sources pane, split into Agents and Sessions", () => {
    expect(isSettingsPane("sources")).toBe(false)
  })
})

import { describe, expect, it } from "vitest"

import { attentionBanners, type AttentionInput } from "./attention"
import { HEALTHY_STORAGE, type LiveUsageMeterPayload } from "./ipc"

const repository = (repoName: string, status: string) => ({ repoName, status })
const noProviderUsage = {
  providerUsage: { settings: null, liveUsage: { meters: [], errors: [], providers: [] } },
}

const liveSettings = {
  liveUsageEnabled: true,
  liveUsageStarted: true,
  liveUsageHiddenProviders: [],
}

const codex: LiveUsageMeterPayload = { provider: "openai", displayName: "Codex", shown: true }

function providerUsageWarning(providerUsage: AttentionInput["providerUsage"]) {
  return attentionBanners({
    repositories: [],
    storage: {
      failing: true,
      operation: "providerUsageHistory",
      message: "Provider usage history could not be saved",
    },
    providerUsage,
  })[0]
}

describe("attentionBanners", () => {
  it("says nothing when nothing is wrong", () => {
    expect(
      attentionBanners({
        ...noProviderUsage,
        repositories: [repository("widgets", "accessible")],
        storage: HEALTHY_STORAGE,
      }),
    ).toEqual([])
  })

  it("raises a source-access banner that goes to the step which can fix it", () => {
    const [banner, ...rest] = attentionBanners({
      ...noProviderUsage,
      repositories: [repository("widgets", "permission_denied")],
      storage: HEALTHY_STORAGE,
    })

    expect(rest).toEqual([])
    expect(banner?.id).toBe("sourceAccess")
    expect(banner?.message).toContain("widgets")
    expect(banner?.action).toEqual({
      kind: "openSettingsPane",
      pane: "sessions",
      label: "Review",
    })
    // Short, so a screen-reader user is not read the whole sentence twice.
    expect(banner?.dismissLabel).toBe("Dismiss the repository-access warning")
  })

  it("counts blocked repositories rather than listing them", () => {
    const [banner] = attentionBanners({
      ...noProviderUsage,
      repositories: [
        repository("widgets", "permission_denied"),
        repository("gadgets", "permission_denied"),
        repository("sprockets", "accessible"),
      ],
      storage: HEALTHY_STORAGE,
    })

    expect(banner?.message).toContain("2 repositories")
  })

  it("ignores repositories that are simply not here, or turned off", () => {
    // `not_cloned` is a repository this machine does not have, and `disabled`
    // is one the reader chose to ignore. Neither is a problem to report.
    expect(
      attentionBanners({
        ...noProviderUsage,
        repositories: [repository("widgets", "not_cloned"), repository("gadgets", "disabled")],
        storage: HEALTHY_STORAGE,
      }),
    ).toEqual([])
  })

  it("raises a storage banner whose action retries the failed work", () => {
    const [banner] = attentionBanners({
      ...noProviderUsage,
      repositories: [],
      storage: {
        failing: true,
        message: "The session index could not be written: disk full",
      },
    })

    expect(banner?.id).toBe("storage")
    expect(banner?.message).toContain("disk full")
    // A storage failure must not read as data loss.
    expect(banner?.message).toContain("Nothing already indexed is lost")
    expect(banner?.action).toEqual({ kind: "rescan", label: "Retry" })
  })

  it.each([
    { ...liveSettings, liveUsageEnabled: false },
    { ...liveSettings, liveUsageStarted: false },
    { ...liveSettings, liveUsageHiddenProviders: ["openai"] },
  ])("opens Usage settings when collection is off", (settings) => {
    const banner = providerUsageWarning({
      settings,
      liveUsage: { meters: [codex], errors: [], providers: [] },
    })

    expect(banner?.message).toBe("Provider usage history could not be saved")
    expect(banner?.action).toEqual({
      kind: "openSettingsPane",
      pane: "usage",
      label: "Usage settings",
    })
  })

  it("keeps the warning dismissible when the enabled providers need setup", () => {
    const banner = providerUsageWarning({
      settings: { ...liveSettings, liveUsageHiddenProviders: ["google"] },
      liveUsage: {
        meters: [
          { ...codex, detection: "signInRequired" },
          {
            provider: "anthropic",
            displayName: "Claude",
            shown: true,
            detection: "notInstalled",
          },
          { provider: "google", displayName: "Google", shown: false, detection: "signedIn" },
        ],
        errors: [],
        providers: [],
      },
    })

    expect(banner?.action).toBeNull()
    expect(banner?.dismissLabel).toBe("Dismiss the storage warning")
  })

  it("offers Retry when an enabled provider has no reading and detection is inconclusive", () => {
    const banner = providerUsageWarning({
      settings: liveSettings,
      liveUsage: {
        meters: [{ ...codex, shown: false, detection: "unknown" }],
        errors: [],
        providers: [],
      },
    })

    expect(banner?.action).toEqual({ kind: "refreshUsage", label: "Retry" })
  })

  it("offers Retry after a transient fetch error even without a detected login", () => {
    const banner = providerUsageWarning({
      settings: liveSettings,
      liveUsage: {
        meters: [{ ...codex, detection: "installedNotSignedIn" }],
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

    expect(banner?.action).toEqual({ kind: "refreshUsage", label: "Retry" })
  })

  it("still says something useful when the shell reported no detail", () => {
    const [banner] = attentionBanners({
      ...noProviderUsage,
      repositories: [],
      storage: { failing: true, message: null },
    })

    expect(banner?.message).toContain("could not write to its local database")
  })

  it("shows the storage warning before the repository warning", () => {
    const banners = attentionBanners({
      ...noProviderUsage,
      repositories: [repository("widgets", "permission_denied")],
      storage: { failing: true, message: "The session index could not be written: disk full" },
    })

    expect(banners.map((banner) => banner.id)).toEqual(["storage", "sourceAccess"])
  })
})

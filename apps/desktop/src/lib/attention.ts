import type { AppSettings, LiveUsageSummaryPayload, StorageHealthPayload } from "./ipc"
import { isTerminalLiveSignIn } from "./presentation/liveUsage"
import type { SettingsPane } from "./settingsPanes"

/**
 * Derive popover warnings from failures the shell reports. Offer a recovery
 * action only when it can help. A storage warning can remain after settings
 * block the work that could clear it.
 */

/** Which problem a banner describes. Doubles as its dismissal key. */
export type AttentionKind = "storage" | "sourceAccess"

/** What pressing a banner's action does. */
type AttentionAction = { label: string } & (
  | { kind: "openSettingsPane"; pane: SettingsPane }
  | { kind: "rescan" }
  | { kind: "refreshUsage" }
)

export interface AttentionBanner {
  id: AttentionKind
  message: string
  action: AttentionAction | null
  /**
   * Accessible name for the dismissal. Short on purpose: the message is a whole
   * sentence, and a button whose name is a sentence is a button a screen-reader
   * user has to sit through twice.
   */
  dismissLabel: string
}

/** The subset of a repository row this derivation reads. */
interface AttentionRepository {
  repoName: string
  /** `accessible`, `permission_denied`, `not_cloned`, or `disabled`. */
  status: string
}

interface ProviderUsageAttention {
  settings: Pick<
    AppSettings,
    "liveUsageEnabled" | "liveUsageStarted" | "liveUsageHiddenProviders"
  > | null
  liveUsage: Pick<LiveUsageSummaryPayload, "meters" | "errors" | "providers">
}

export interface AttentionInput {
  repositories: readonly AttentionRepository[]
  storage: StorageHealthPayload
  providerUsage: ProviderUsageAttention
}

/** Choose an action for provider history without treating a missing reading as a setup failure. */
function providerUsageAction({
  settings,
  liveUsage,
}: ProviderUsageAttention): AttentionAction | null {
  if (!settings) return null

  const usageSettings: AttentionAction = {
    kind: "openSettingsPane",
    pane: "usage",
    label: "Usage settings",
  }
  if (!settings.liveUsageEnabled || !settings.liveUsageStarted) return usageSettings

  const retry: AttentionAction = { kind: "refreshUsage", label: "Retry" }
  // An older cached summary may not include the shell's list of registered providers.
  if (liveUsage.meters.length === 0) return retry

  // Settings may have changed since the summary reported which meters it showed.
  const enabled = liveUsage.meters.filter(
    (meter) => !settings.liveUsageHiddenProviders.includes(meter.provider),
  )
  if (enabled.length === 0) return usageSettings

  const canRefresh = enabled.some((meter) => {
    if (
      liveUsage.providers.some(
        (reading) =>
          reading.provider === meter.provider &&
          reading.accountKey &&
          reading.windows.length > 0,
      )
    ) {
      return true
    }
    const failure = liveUsage.errors.find((error) => error.provider === meter.provider)
    if (failure) {
      // A fetch can reach a provider that detection could not find.
      return failure.detail !== "desktopOnly" && !isTerminalLiveSignIn(failure.detail)
    }
    return (
      meter.detection !== "notInstalled" &&
      meter.detection !== "installedNotSignedIn" &&
      meter.detection !== "signInRequired"
    )
  })
  return canRefresh ? retry : null
}

/** Return warnings in display order. The shell owns storage recovery. */
export function attentionBanners({
  repositories,
  storage,
  providerUsage,
}: AttentionInput): AttentionBanner[] {
  const banners: AttentionBanner[] = []

  if (storage.failing) {
    const providerUsageFailed = storage.operation === "providerUsageHistory"
    const message = storage.message ?? "Antiburn could not write to its local database"
    const sessionIndexFailed = storage.operation == null || storage.operation === "sessionIndex"
    banners.push({
      id: "storage",
      message: sessionIndexFailed
        ? `${message}. Nothing already indexed is lost, but new sessions are not being recorded.`
        : message,
      action: providerUsageFailed
        ? providerUsageAction(providerUsage)
        : { kind: "rescan", label: "Retry" },
      dismissLabel: "Dismiss the storage warning",
    })
  }

  // A repository the reader turned off reports `disabled`, never
  // `permission_denied`, so an ignored folder can never raise this.
  const blocked = repositories.filter((repository) => repository.status === "permission_denied")
  if (blocked.length > 0) {
    const first = blocked[0]?.repoName ?? "a repository"
    banners.push({
      id: "sourceAccess",
      message:
        blocked.length === 1
          ? `The system is blocking antiburn from reading ${first}. Its sessions are missing from this list.`
          : `The system is blocking antiburn from reading ${blocked.length} repositories. Their sessions are missing from this list.`,
      action: { kind: "openSettingsPane", pane: "sessions", label: "Review" },
      dismissLabel: "Dismiss the repository-access warning",
    })
  }

  return banners
}

import type {
  SessionContext,
  SessionDetailAction,
  SessionDetailTab,
  SessionFilterControl,
  SessionFilterResult,
  SessionMetric,
  SessionMetricSurface,
} from "./sessionAnalytics"
import { settingsSearchRequest, type SettingsControlId } from "./settingsSearchTargets"
/**
 * Typed shell IPC edge, including re-exported feature edges.
 * Wrappers tolerate a browser without the shell and expose one test boundary.
 */

import { invoke, isTauri } from "@tauri-apps/api/core"
import { listen, type UnlistenFn } from "./tauriEvents"

import { nativePeekBridge } from "./nativePeekBridge"
import {
  DEFAULT_INTERFACE_SCALE_PERCENT,
  type InterfaceScaleChange,
  type InterfaceScaleSource,
} from "./interfaceScale"
import type { PromotionCampaign } from "../promotions/types"
import type { OnboardingInteraction } from "./onboardingAnalytics"
import type { SettingsPane } from "./settingsPanes"
import type { FolderAccessOutcome, FolderPermissions, ProbeRecord } from "./types/repository"
import type {
  AgentSessionLocations,
  AppInfo,
  AppSettings,
  InsightsBacklog,
  OnboardingState,
  RepositoryItemPayload,
  ScanStatus,
  StorageHealthPayload,
  UpdateStatusPayload,
} from "./ipcPayloads"
import type {
  AllowanceUsageSummaryPayload,
  LiveUsageSummaryPayload,
  ProviderUsageSummaryPayload,
  SessionLimitAllocationSummaryPayload,
} from "./providerUsageIpc"

export * from "./ipcPayloads"
export * from "./mainWindowIpc"
export * from "./nudgeIpc"
export { resizeOverlayWindow, setHudDetailSize } from "./hudSizingIpc"
export * from "./providerUsageIpc"
export * from "./sessionIpc"
export type { SettingsPane } from "./settingsPanes"

/* -------------------------------------------------------------------------
 * Presence
 * ---------------------------------------------------------------------- */

/** True when the bundle is running inside the antiburn shell. */
export function hasShell(): boolean {
  return isTauri()
}

/** What settings look like before anything has been stored, or without a shell. */
export const DEFAULT_SETTINGS: AppSettings = {
  sidebarUsagePins: null,
  sidebarUsageAppearance: "dials",
  interfaceScalePercent: DEFAULT_INTERFACE_SCALE_PERCENT,
  theme: "system",
  activityWindowDays: 7,
  sessionDataRetentionDays: 30,
  launchAtLogin: true,
  trayIconVisible: true,
  dockIconVisible: true,
  autoUpdate: true,
  discoveryPaused: false,
  cloudUploadEnabled: false,
  notificationsEnabled: true,
  notifyUpdateAvailable: true,
  nudgePlacement: "menuBar",
  nudgeAutoDismissSecs: 10,
  notificationSound: true,
  nudgesRespectDnd: false,
  diskSpaceDisplay: "whenLow",
  diskSpaceThresholdGb: 50,
  notifyDiskSpaceLow: true,
  milestones5h: [10, 20, 30, 40, 50, 60, 70, 80, 90, 100],
  milestonesWeekly: [10, 20, 30, 40, 50, 60, 70, 80, 90, 100],
  liveUsageEnabled: true,
  liveUsageStarted: true,
  liveUsageHiddenProviders: [],
  disabledAgents: [],
  analyticsEnabled: true,
  overviewLimitsExpanded: true,
  skillsMcpExpanded: false,
  sessionBadgeMetric: "cost",
  sessionFilter: "all",
  workingWeek: "seven",
}

/** Tell the shell that React committed this renderer generation. */
export async function windowReady(generation: number): Promise<void> {
  if (!hasShell()) return
  await invoke("window_ready", { generation })
}

/** Tell the shell that the retained main window committed this renderer generation. */
export async function mainWindowReady(generation: number): Promise<void> {
  if (!hasShell()) return
  await invoke("main_window_ready", { generation })
}

/** Whether the retained main renderer can present work. */
export async function getMainWindowVisible(): Promise<boolean> {
  if (!hasShell()) return true
  return invoke<boolean>("get_main_window_visible")
}

/** Tell the shell that the popover's initial activity and usage state settled. */
export async function popoverContentReady(generation: number): Promise<void> {
  if (!hasShell()) return
  await invoke("popover_content_ready", { generation })
}

/** Tell the shell that the main window's initial activity and usage state settled. */
export async function mainWindowContentReady(generation: number): Promise<void> {
  if (!hasShell()) return
  await invoke("main_window_content_ready", { generation })
}

/**
 * Opens (or refocuses) the standalone settings window.
 *
 * `pane` is a request for a section — an attention banner uses it to land a
 * reader on the pane that can fix what they were told about. Omitting it keeps
 * an open window on its current pane or opens a new window on General.
 */
export async function openSettingsWindow(
  pane?: SettingsPane,
  control?: SettingsControlId,
): Promise<void> {
  if (!hasShell()) return
  await invoke("open_settings_window", {
    pane: pane ? settingsSearchRequest(pane, control) : null,
  })
}

/**
 * The pane a caller asked for, taken once, as the settings window mounts.
 *
 * Taken rather than read: a window opened later must not jump to a pane
 * somebody asked for an hour ago.
 */
export async function takeSettingsPane(): Promise<string | null> {
  if (!hasShell()) return null
  return invoke<string | null>("take_settings_pane")
}

/**
 * Asks the shell to close whichever window is calling (⌘W).
 *
 * This takes the same path as the title-bar close button. The shell applies
 * each window's close policy; Settings closes and releases its renderer. Needs
 * `core:window:allow-close` in `capabilities/default.json` — the ACL's
 * `core:window:default` set is read-only.
 *
 * Used by the two windows that own Command-W: Settings and the first-run flow.
 * Their view handlers keep Command-W and Control-W available across platform
 * menu configurations.
 */
export async function closeCurrentWindow(): Promise<void> {
  if (!hasShell()) return
  const { getCurrentWindow } = await import("@tauri-apps/api/window")
  await getCurrentWindow().close()
}

/**
 * Post the settings pane's test notification.
 *
 * The one notification a view can cause, and only through this explicit
 * command: it takes the same delivery path as every real kind, bypassing only
 * the master preference — pressing the button is the permission.
 */
export async function postTestNotification(): Promise<void> {
  if (!hasShell()) return
  await invoke("post_test_notification")
}

/** The notification kinds the shell can post a sample of. */
export type SampleNotificationKind =
  "updateAvailable" | "diskSpaceLow" | "usageMilestone" | "test"

/**
 * Posts a sample notification of one kind, with fixed figures, so the copy
 * can be checked on the real card. The shell refuses outside a debug build.
 */
export async function postSampleNotification(kind: SampleNotificationKind): Promise<void> {
  if (!hasShell()) return
  await invoke("post_sample_notification", { kind })
}

/**
 * Dismisses the tray popover.
 *
 * A shell command rather than `getCurrentWindow().hide()`, because the shell
 * gates its background scan on the popover being visible and a window hidden
 * behind its back would leave that gate open.
 */
export async function hidePopover(): Promise<void> {
  if (!hasShell()) return
  await invoke("hide_popover")
}

/**
 * Run `action` (typically a native dialog) with the popover held on screen.
 *
 * The popover hides itself on focus loss, and a dialog it opens takes focus by
 * design. The hold tells the shell that this particular focus loss is part of
 * the popover's own flow; releasing it hands focus back. Released in a
 * `finally`, so a rejected dialog can never leave the window unhideable.
 */
export async function withPopoverHold<T>(action: () => Promise<T>): Promise<T> {
  if (!hasShell()) return action()
  await invoke("begin_popover_hold")
  try {
    return await action()
  } finally {
    await invoke("end_popover_hold").catch(() => undefined)
  }
}

/** Where the app came from and what it is running against. */
export async function appInfo(): Promise<AppInfo | null> {
  if (!hasShell()) return null
  return invoke<AppInfo>("app_info")
}

/** The folders antiburn watches for each agent's sessions. */
export async function agentSessionLocations(): Promise<AgentSessionLocations[]> {
  if (!hasShell()) return []
  return invoke<AgentSessionLocations[]>("agent_session_locations")
}

/** Ask the shell to check the signed release feed. */
export async function checkForUpdates(): Promise<UpdateStatusPayload> {
  if (!hasShell()) return unsupportedUpdateStatus()
  return invoke<UpdateStatusPayload>("check_for_updates")
}

/** Return the newest updater state retained by the shell. */
export async function getUpdateStatus(): Promise<UpdateStatusPayload | null> {
  if (!hasShell()) return null
  return invoke<UpdateStatusPayload | null>("get_update_status")
}

/** Start the fixed local updater lifecycle in a debug shell. */
export async function startUpdateSimulation(): Promise<UpdateStatusPayload> {
  if (!hasShell()) return unsupportedUpdateStatus()
  return invoke<UpdateStatusPayload>("start_update_simulation")
}

/** Download, verify, and install the version the reader selected. */
export async function installUpdate(expectedVersion: string): Promise<UpdateStatusPayload> {
  if (!hasShell()) return unsupportedUpdateStatus()
  return invoke<UpdateStatusPayload>("install_update", { expectedVersion })
}

/** Restart after the shell has installed an update. */
export async function restartToUpdate(): Promise<void> {
  if (!hasShell()) return
  await invoke("restart_to_update")
}

function unsupportedUpdateStatus(): UpdateStatusPayload {
  return {
    kind: "unsupported",
    version: null,
    message: null,
    checkedAt: new Date().toISOString(),
    automatic: false,
    downloadedBytes: null,
    totalBytes: null,
    failureOperation: null,
    revision: 0,
  }
}

/** Every persisted preference. */
export async function getSettings(): Promise<AppSettings> {
  if (!hasShell()) return DEFAULT_SETTINGS
  return invoke<AppSettings>("get_settings")
}

/** Replace every preference, returning what was actually stored. */
export async function setSettings(settings: AppSettings): Promise<AppSettings> {
  if (!hasShell()) return settings
  return invoke<AppSettings>("set_settings", { settings })
}

export type SidebarUsagePatch = {
  sidebarUsagePins?: NonNullable<AppSettings["sidebarUsagePins"]>
  sidebarUsageAppearance?: AppSettings["sidebarUsageAppearance"]
}

/** Patch sidebar preferences against the latest stored settings. */
export async function patchSidebarUsage(
  patch: SidebarUsagePatch,
  current: AppSettings = DEFAULT_SETTINGS,
): Promise<AppSettings> {
  if (!hasShell()) return { ...current, ...patch }
  return invoke<AppSettings>("patch_sidebar_usage", { patch })
}

/** Local inputs for selecting promotions. Null retirement history means the read is unavailable. */
export interface PromotionReadiness {
  manual: boolean
  automatic: boolean
  seenPromotions: readonly string[]
  retiredPromotions: readonly string[] | null
  cloudEnabled: boolean | null
  claudeModInstalled: boolean
}

export async function getPromotionReadiness(): Promise<PromotionReadiness> {
  if (!hasShell()) {
    return {
      manual: true,
      automatic: true,
      seenPromotions: [],
      retiredPromotions: [],
      cloudEnabled: false,
      claudeModInstalled: false,
    }
  }
  return invoke("get_promotion_readiness")
}

/** Resolve after the desktop store commits the seen revisions. */
export async function markPromotionsSeen(keys: readonly string[]): Promise<void> {
  await invoke("mark_promotions_seen", { keys })
}

/** Return true when the desktop commits a new campaign retirement. */
export async function retirePromotion(id: string): Promise<boolean> {
  return invoke("retire_promotion", { id })
}

export async function onOnboardingChanged(listener: () => void): Promise<UnlistenFn> {
  if (!hasShell()) return noShellUnlisten
  return listen("onboarding:changed", listener)
}

export async function getOnboardingState(): Promise<OnboardingState> {
  if (!hasShell()) return "completed"
  return invoke<OnboardingState>("get_onboarding_state")
}

export async function setOnboardingState(state: OnboardingState): Promise<OnboardingState> {
  if (!hasShell()) return state
  return invoke<OnboardingState>("set_onboarding_state", {
    state,
    generation: window.__ANTIBURN_WINDOW_GENERATION__,
  })
}

/** Change only interface size using the shell's atomic preference update. */
export async function setInterfaceScale(
  change: InterfaceScaleChange,
  source: InterfaceScaleSource,
): Promise<AppSettings> {
  if (!hasShell()) throw new Error("Interface size requires the desktop application.")
  return invoke<AppSettings>("set_interface_scale", { change, source })
}

/** Open the docs page on why Claude Desktop alone shows no usage limits. */
export async function openClaudeDesktopLimitsDocs(): Promise<void> {
  if (!hasShell()) return
  await invoke("open_claude_desktop_limits_docs")
}

/** Open the public workspace page in the system browser. */
export async function openCloudWaitlist(): Promise<void> {
  await invoke("open_cloud_waitlist")
}

/** Open the public analytics documentation in the system browser. */
export async function openAnalyticsDocumentation(): Promise<void> {
  if (!hasShell()) return
  await invoke("open_analytics_documentation")
}

/** Open the public privacy policy in the system browser. */
export async function openPrivacyPolicy(): Promise<void> {
  if (!hasShell()) return
  await invoke("open_privacy_policy")
}

/**
 * One interaction worth counting, in the shell's own closed vocabulary.
 *
 * Deliberately not `{ name: string; properties: Record<string, string> }`.
 * The shell deserialises this into a Rust enum and refuses anything outside
 * it, so the set of things that can ever be reported is fixed there rather
 * than here — no call site in this webview can widen it, and none can put a
 * path, a title, or a repository name into a payload. See
 * `src-tauri/src/analytics/event.rs`.
 */
export type Interaction =
  | { kind: "navigationHistoryMoved"; direction: "back" | "forward" }
  | { kind: "appSearchOpened" }
  | {
      kind: "sidebarReauth"
      step:
        | "prompt_viewed"
        | "sign_in"
        | "cancel"
        | "open_recovery"
        | "success"
        | "cancelled"
        | "failure"
    }
  | { kind: "appSearchResultOpened"; category: "view" | "setting" | "check" }
  | { kind: "projectFolderAction"; action: "open" | "copy"; outcome: "succeeded" | "failed" }
  | {
      kind: "memoryAction"
      action: "reveal" | "archive" | "restore" | "remove_index_line" | "open_from_session"
      outcome: "succeeded" | "failed" | "changed_on_disk" | "unsupported"
    }
  | {
      kind: "promotionInteraction"
      campaign: PromotionCampaign
      action:
        | "announcement_viewed"
        | "setup_viewed"
        | "primary_activated"
        | "learn_more_activated"
        | "command_copied"
        | "dismissed"
        | "launcher_dismissed"
      origin: SurfaceOrigin
    }
  | { kind: "sessionOpened"; agent: string; environment: "native" | "wsl" | "remote" }
  | { kind: "popoverSessionOpened"; context: SessionContext; visit?: string }
  | {
      kind: "sessionDetailViewed"
      context: SessionContext
      visit?: string
      origin: SurfaceOrigin
    }
  | {
      kind: "sessionDetailStateObserved"
      visit: string
      state: SurfaceState
      origin: SurfaceOrigin
    }
  | {
      kind: "sessionDetailTabSelected"
      tab: SessionDetailTab
      context: SessionContext
      visit?: string
    }
  | {
      kind: "sessionDetailInteraction"
      action: SessionDetailAction
      context: SessionContext
      visit?: string
    }
  | { kind: "sessionFilterInteraction"; action: SessionFilterControl }
  | { kind: "sessionFilterResultsObserved"; result: SessionFilterResult }
  | { kind: "sessionMetricSelected"; metric: SessionMetric; surface: SessionMetricSurface }
  | {
      kind: "burnCheckReminderCompleted"
      action: "week" | "month" | "forever" | "unsnooze"
      outcome: "succeeded" | "failed"
    }
  | { kind: "surfaceViewed"; surface: Surface; origin: SurfaceOrigin }
  | {
      kind: "surfaceStateObserved"
      surface: Surface
      state: SurfaceState
      origin: SurfaceOrigin
    }
  | { kind: "settingsPaneViewed"; pane: SettingsPane }
  | OnboardingInteraction
  | {
      kind: "liveUsageStateObserved"
      provider: LiveUsageProvider
      state: LiveUsageState
      origin: SurfaceOrigin
    }
  | {
      kind: "usageLimitsInteraction"
      action:
        | "opened"
        | "closed"
        | "pin_added"
        | "pin_removed"
        | "appearance_dials"
        | "appearance_bars"
        | "refresh_succeeded"
        | "refresh_failed"
        | "enable_succeeded"
        | "enable_failed"
        | "settings_opened"
        | "settings_open_failed"
    }
  | { kind: "burnCheckAutoFixReviewed"; outcome: AutoFixReviewAnalyticsOutcome }
  | { kind: "burnCheckAutoFixConfirmed" }
  | { kind: "burnCheckAutoFixCompleted"; outcome: AutoFixAnalyticsOutcome }
  | {
      kind: "burnCheckPromptPrepared"
      outcome: PromptPreparationAnalyticsOutcome
    }
  | { kind: "burnCheckPromptCopied" }
  | {
      kind: "burnCheckOutcomeObserved"
      outcome: "verified" | "recurred"
      origin: "passive" | "action"
    }
  | {
      kind: "sessionFiltersChanged"
      action: SessionFilterAction
      /** Include only a known agent for an agent add or removal. */
      agent?: string
    }
  | {
      kind: "sessionFilterSelected"
      filter: SessionFilterAnalyticsKind
      /**
       * Only when `filter` is `agent`, and only for a slug the shell's own
       * closed agent enum recognizes. Deserializes into that enum, so an
       * unrecognized slug is a rejected command rather than a new value
       * appearing in the data — omit the field instead of sending one.
       */
      agent?: string
    }

export type Surface =
  | "agents"
  | "activity"
  | "session_detail"
  | "provider_preview"
  | "checks_preview"
  | "hud"
  | "hud_detail"
  | "settings"
  | "burn_checks"
  | "quota"
  | "memories"

export type SurfaceOrigin = "user" | "automatic"
export type SurfaceState = "ready" | "empty" | "error" | "loading_timeout"
export type LiveUsageProvider = "anthropic" | "openai" | "google"
export type LiveUsageState =
  | "fresh"
  | "stale"
  | "authentication"
  | "login_recovering"
  | "rate_limited"
  | "unavailable"
  | "no_credentials"
  | "sign_in_required"
  | "not_signed_in"
export type AutoFixReviewAnalyticsOutcome =
  "ready" | "stale" | "expired" | "conflict" | "unavailable" | "failed"
export type AutoFixAnalyticsOutcome =
  | "applied_awaiting_verification"
  | "applied_verification_unavailable"
  | "recovery_needed"
  | "stale"
  | "expired"
  | "conflict"
  | "unavailable"
  | "failed"
export type PromptPreparationAnalyticsOutcome =
  "ready" | "stale" | "expired" | "unavailable" | "failed"
/** The closed vocabulary `sessionFilterSelected` reports its filter as. */
type SessionFilterAnalyticsKind =
  "notable" | "material" | "agent" | "failing" | "passing" | "all"

export type SessionFilterAction =
  | "agent_added"
  | "agent_removed"
  | "agents_all"
  | "result_failing"
  | "result_passing"
  | "result_all"
  | "spend_notable"
  | "spend_material"
  | "spend_all"
  | "cloud_sync_all"
  | "cloud_sync_local"
  | "cloud_sync_synced"
  | "cleared_all"

function isNativePeekInteraction(interaction: Interaction): boolean {
  switch (interaction.kind) {
    case "surfaceViewed":
    case "surfaceStateObserved":
      return (
        interaction.surface === "provider_preview" || interaction.surface === "checks_preview"
      )
    case "liveUsageStateObserved":
      return true
    default:
      return false
  }
}

/**
 * Report one interaction. Fire-and-forget, and silent on failure.
 *
 * The shell decides whether anything is actually recorded: this is inert
 * unless the build has an endpoint and the switch in Settings → Privacy is on.
 * Callers do not check, so there is
 * one gate rather than two that can drift apart.
 */
export function noteInteraction(interaction: Interaction): void {
  const native = nativePeekBridge()
  if (native) {
    if (!isNativePeekInteraction(interaction)) return
    void native.invoke("note_interaction", { interaction }).catch(() => {
      // Analytics errors must not interrupt the preview.
    })
    return
  }
  if (!hasShell()) return
  void invoke("note_interaction", { interaction }).catch(() => {
    // Analytics must never surface an error into something the reader asked
    // for. A dropped event is not worth a line of user-facing text.
  })
}

/**
 * Per-provider token and cost totals derived from the sessions on this machine.
 *
 * The reader's UTC offset travels with the request because "today" and "this
 * month" are *their* calendar days, and the shell cannot resolve a local offset
 * reliably from inside a multi-threaded process. `getTimezoneOffset` returns
 * minutes *behind* UTC, so it is negated on the way out.
 *
 * Without a shell the answer is an empty snapshot rather than null: the usage
 * surfaces have an honest empty state and no separate "no shell" state.
 */
export async function getProviderUsage(): Promise<ProviderUsageSummaryPayload> {
  if (!hasShell()) return EMPTY_PROVIDER_USAGE
  return invoke<ProviderUsageSummaryPayload>("get_provider_usage", {
    utcOffsetMinutes: -new Date().getTimezoneOffset(),
  })
}

/**
 * The allowance utilization and chart series for each provider account.
 *
 * Without a shell the answer is an empty snapshot: no account, rather than
 * an account with a zeroed figure.
 */
export async function getAllowanceUsage(): Promise<AllowanceUsageSummaryPayload> {
  if (!hasShell()) return EMPTY_ALLOWANCE_USAGE
  return invoke<AllowanceUsageSummaryPayload>("get_allowance_usage", {
    utcOffsetMinutes: -new Date().getTimezoneOffset(),
  })
}

const EMPTY_ALLOWANCE_USAGE: AllowanceUsageSummaryPayload = {
  accounts: [],
  utilizationSpanDays: 28,
  rangeStartEpoch: 0,
  rangeEndEpoch: 0,
  generatedAt: "",
}

export async function getSessionLimitAllocations(): Promise<SessionLimitAllocationSummaryPayload> {
  if (!hasShell()) return EMPTY_SESSION_LIMIT_ALLOCATIONS
  return invoke<SessionLimitAllocationSummaryPayload>("get_session_limit_allocations")
}

export const EMPTY_SESSION_LIMIT_ALLOCATIONS: SessionLimitAllocationSummaryPayload = {
  allocations: [],
  generatedAt: "",
}

/** What provider usage looks like with nothing to report. */
export const EMPTY_PROVIDER_USAGE: ProviderUsageSummaryPayload = {
  providers: [],
  totals: {
    today: {
      tokensIn: 0,
      tokensOut: 0,
      cacheRead: 0,
      estimatedUsd: null,
      costComplete: true,
      sessionCount: 0,
    },
    week: {
      tokensIn: 0,
      tokensOut: 0,
      cacheRead: 0,
      estimatedUsd: null,
      costComplete: true,
      sessionCount: 0,
    },
    monthToDate: {
      tokensIn: 0,
      tokensOut: 0,
      cacheRead: 0,
      estimatedUsd: null,
      costComplete: true,
      sessionCount: 0,
    },
    last30Days: {
      tokensIn: 0,
      tokensOut: 0,
      cacheRead: 0,
      estimatedUsd: null,
      costComplete: true,
      sessionCount: 0,
    },
  },
  agents: [],
  days: [],
  previousDays: [],
  generatedAt: "",
}

/**
 * The last provider limit snapshot. This command does not contact a provider.
 */
export async function getLiveUsage(
  utcOffsetMinutes = -new Date().getTimezoneOffset(),
): Promise<LiveUsageSummaryPayload> {
  if (!hasShell()) return EMPTY_LIVE_USAGE
  // Coerced rather than passed through: a shell that answered with nothing is
  // the same fact as a shell with no source, and the views should not each
  // carry a null branch for a state that has a perfectly good empty value.
  return (
    (await invoke<LiveUsageSummaryPayload | null>("get_live_usage", {
      utcOffsetMinutes,
    })) ?? EMPTY_LIVE_USAGE
  )
}

/**
 * Ask each provider for current limits and replace the cached snapshot.
 *
 * The offset makes "used today" use the reader's calendar day. Each call asks
 * for a new check. The shell serializes checks so calls after a settings change
 * or period reset do not reuse a check that started before that change.
 */
export function refreshLiveUsage(): Promise<LiveUsageSummaryPayload> {
  if (!hasShell()) return Promise.resolve(EMPTY_LIVE_USAGE)
  return invoke<LiveUsageSummaryPayload | null>("refresh_live_usage", {
    utcOffsetMinutes: -new Date().getTimezoneOffset(),
  }).then((summary) => summary ?? EMPTY_LIVE_USAGE)
}

/** Enable live usage after the user turns it off. */
export async function startLiveUsage(): Promise<AppSettings> {
  if (!hasShell()) return { ...DEFAULT_SETTINGS, liveUsageStarted: true }
  return invoke<AppSettings>("start_live_usage")
}

/** What live usage looks like with no source able to say anything. */
export const EMPTY_LIVE_USAGE: LiveUsageSummaryPayload = {
  providers: [],
  errors: [],
  meters: [],
  generatedAt: "",
}

/** Return whether the retained HUD renderer should run background work. */
export async function isOverlayWorkActive(): Promise<boolean> {
  if (!hasShell()) return false
  return invoke<boolean>("is_overlay_work_active")
}

/** One usage bar as the hover detail window renders it. */
interface HudDetailBar {
  key: string
  label: string
  percent: number
  stale?: boolean
  statusNote?: string | null
  /** ISO timestamp, or null when the reset time is unknown. */
  resetsAt: string | null
  color: string
  /** Elapsed share of the window's period, 0-1, or null when unknown. */
  expectedFraction: number | null
}

/** The payload the HUD pushes to the hover detail window. */
export interface HudDetailState {
  /** "show" restarts the enter animation; "refresh" repaints in place. */
  reason: "show" | "refresh"
  bars: HudDetailBar[]
  /** Epoch milliseconds the reset labels are computed against. */
  now: number
  /**
   * True when `bars` is empty because the reader turned every meter off.
   *
   * Separates a choice from a shortage: the card says which, instead of
   * reporting a reader's own setting as something antiburn cannot find.
   */
  noMeterSelected: boolean
}

/** Request the hover detail window with the newest usage payload. */
export async function showHudDetail(state: HudDetailState): Promise<void> {
  if (!hasShell()) return
  await invoke("show_hud_detail", { state })
}

/** Hide the hover detail window. */
export async function hideHudDetail(): Promise<void> {
  if (!hasShell()) return
  await invoke("hide_hud_detail")
}

/** Report that the detail card is cleared, so the shell can hide the window. */
export async function concealHudDetail(): Promise<void> {
  if (!hasShell()) return
  await invoke("conceal_hud_detail")
}

/** The newest detail payload, for a detail webview that mounts late. */
export async function getHudDetailState(): Promise<HudDetailState | null> {
  if (!hasShell()) return null
  return (await invoke<HudDetailState | null>("get_hud_detail_state")) ?? null
}

/** Run a scan now, unless one is already in flight. */
export async function scanNow(activityWindowDays?: number): Promise<ScanStatus | null> {
  if (!hasShell()) return null
  return activityWindowDays === undefined
    ? invoke<ScanStatus>("scan_now")
    : invoke<ScanStatus>("scan_now", { activityWindowDays })
}

/** What the current or last scan is doing. */
export async function getScanStatus(): Promise<ScanStatus | null> {
  if (!hasShell()) return null
  return invoke<ScanStatus>("get_scan_status")
}

/** Whether the insights worker pool has a backlog to drain right now. */
export async function getInsightsBacklog(): Promise<InsightsBacklog | null> {
  if (!hasShell()) return null
  return invoke<InsightsBacklog>("get_insights_backlog")
}

/**
 * Forget all session data in antiburn's local store, returning how many sessions went.
 *
 * Original agent transcripts stay on disk. A later scan can rediscover sessions
 * active within the retention window.
 */
export async function clearLocalIndex(): Promise<number> {
  if (!hasShell()) return 0
  return invoke<number>("clear_local_index")
}

/**
 * Whether the local database is still accepting writes.
 *
 * Falls back to healthy rather than to null: "we do not know" and "something is
 * wrong" are different claims, and only the second one is worth showing a
 * reader a banner about.
 */
export async function getStorageHealth(): Promise<StorageHealthPayload> {
  if (!hasShell()) return HEALTHY_STORAGE
  return (await invoke<StorageHealthPayload | null>("get_storage_health")) ?? HEALTHY_STORAGE
}

/** What storage health looks like with nothing wrong. */
export const HEALTHY_STORAGE: StorageHealthPayload = { failing: false, message: null }

/** Every repository antiburn knows about on this machine. */
export async function listRepositories(): Promise<RepositoryItemPayload[]> {
  if (!hasShell()) return []
  return invoke<RepositoryItemPayload[]>("list_repositories")
}

/** Re-derive the repository list from what is on disk right now. */
export async function refreshRepositories(): Promise<RepositoryItemPayload[]> {
  if (!hasShell()) return []
  return invoke<RepositoryItemPayload[]>("refresh_repositories")
}

export async function listSessionFolders(): Promise<RepositoryItemPayload[]> {
  if (!hasShell()) return []
  const folders = await invoke<RepositoryItemPayload[]>("list_session_folders")
  if (
    !Array.isArray(folders) ||
    folders.some((folder) => {
      if (!folder || typeof folder.key !== "string" || typeof folder.enabled !== "boolean")
        return true
      const {
        repoRoot,
        suspectedPath,
        repoName,
        fullName,
        wslDistro,
        sessionCount,
        worktreeCount,
      } = folder
      return (
        typeof (repoRoot ?? suspectedPath ?? fullName) !== "string" ||
        [repoRoot, suspectedPath, repoName, fullName, wslDistro].some(
          (value) => value != null && typeof value !== "string",
        ) ||
        [sessionCount, worktreeCount].some(
          (value) => value != null && typeof value !== "number",
        )
      )
    })
  ) {
    throw new Error("Could not read session folders.")
  }
  return folders
}

export interface ScanRootItem {
  path: string
  enabled: boolean
}

/** Read saved search locations, including disabled ones. */
export async function listScanRoots(): Promise<ScanRootItem[]> {
  if (!hasShell()) return []
  const roots = await invoke<ScanRootItem[]>("list_scan_roots")
  if (
    !Array.isArray(roots) ||
    roots.some(
      (root) => !root || typeof root.path !== "string" || typeof root.enabled !== "boolean",
    )
  ) {
    throw new Error("Could not read scan roots.")
  }
  return roots
}

export async function setRepositoryEnabled(key: string, enabled: boolean): Promise<void> {
  if (!hasShell()) return
  return invoke<void>("set_repository_enabled", { key, enabled })
}

export async function setScanRootEnabled(
  path: string,
  enabled: boolean,
): Promise<ScanRootItem[]> {
  if (!hasShell()) return []
  return invoke<ScanRootItem[]>("set_scan_root_enabled", { path, enabled })
}

export async function removeScanRoot(path: string): Promise<ScanRootItem[]> {
  if (!hasShell()) return []
  return invoke<ScanRootItem[]>("remove_scan_root", { path })
}

/** Open the project directory through the native file manager. */
export type ProjectFolderTarget =
  | { kind: "session"; environmentKey: string; agent: string; sessionId: string }
  | { kind: "burnCheck"; actionId: string }

export async function openProjectFolder(target: ProjectFolderTarget): Promise<void> {
  if (!hasShell()) throw new Error("The native file manager is unavailable")
  await invoke("open_project_folder", { target })
}

/** Reveal a transcript in the platform's file manager. */
export async function revealSource(path: string): Promise<void> {
  if (!hasShell()) return
  await invoke("reveal_source", { path })
}

const noShellUnlisten: UnlistenFn = () => undefined

/** Event the shell emits when the main renderer can start or stop presenting work. */
const MAIN_WINDOW_VISIBILITY_CHANGED_EVENT = "main:visibility-changed"

/** Subscribe to main-window presentation visibility. */
export async function onMainWindowVisibilityChanged(
  handler: (visible: boolean) => void,
): Promise<UnlistenFn> {
  if (!hasShell()) return noShellUnlisten
  return listen<boolean>(MAIN_WINDOW_VISIBILITY_CHANGED_EVENT, (event) =>
    handler(event.payload),
  )
}

/** Event names the scan emits. Mirrors `src-tauri/src/scan.rs`. */
export const SCAN_EVENTS = {
  started: "scan:started",
  progress: "scan:progress",
  finished: "scan:finished",
} as const

/**
 * Subscribe to every scan event. The callback receives the status snapshot the
 * event carried; the returned function unsubscribes.
 *
 * Resolves to a no-op unsubscribe without a shell, so a caller's cleanup path
 * is the same in every environment.
 */
export async function onScanEvent(
  handler: (status: ScanStatus, phase: keyof typeof SCAN_EVENTS) => void,
): Promise<UnlistenFn> {
  if (!hasShell()) return noShellUnlisten
  const unlisteners = await Promise.all(
    (Object.keys(SCAN_EVENTS) as (keyof typeof SCAN_EVENTS)[]).map((phase) =>
      listen<ScanStatus>(SCAN_EVENTS[phase], (event) => handler(event.payload, phase)),
    ),
  )
  return () => unlisteners.forEach((unlisten) => unlisten())
}

/**
 * Event the shell emits after every settings write, carrying the stored
 * (clamped) settings. Mirrors `SETTINGS_CHANGED_EVENT` in
 * `src-tauri/src/commands.rs`. Preferences are written in the settings window
 * but rendered in the popover too; this is what keeps a long-lived popover
 * webview current without a poll.
 */
const SETTINGS_CHANGED_EVENT = "settings:changed"

/** Subscribe to settings writes from any window. The result unsubscribes. */
export async function onSettingsChanged(
  handler: (settings: AppSettings) => void,
): Promise<UnlistenFn> {
  if (!hasShell()) return noShellUnlisten
  return listen<AppSettings>(SETTINGS_CHANGED_EVENT, (event) => handler(event.payload))
}

/** Event emitted after the Settings window reaches the screen. */
const SETTINGS_SHOWN_EVENT = "settings:shown"

/** Subscribe to the Settings window reaching the screen. */
export async function onSettingsShown(handler: () => void): Promise<UnlistenFn> {
  if (!hasShell()) return noShellUnlisten
  return listen(SETTINGS_SHOWN_EVENT, () => handler())
}

/**
 * Event the shell emits the instant the popover reaches the screen. Mirrors
 * `popover::EVENT_SHOWN` in `src-tauri/src/popover.rs`.
 *
 * Deliberately not folded into `onScanEvent`: opening the popover no longer
 * asks for a scan at all (R1), and a provider's own stated limits have
 * nothing to do with a scan pass anyway. This is what a view subscribes to
 * when what it wants is "the popover just opened," full stop — including
 * starting the visible-only usage poll (R6).
 */
const POPOVER_SHOWN_EVENT = "popover:shown"

/** Subscribe to the popover reaching the screen. The result unsubscribes. */
export async function onPopoverShown(handler: () => void): Promise<UnlistenFn> {
  if (!hasShell()) return noShellUnlisten
  return listen(POPOVER_SHOWN_EVENT, () => handler())
}

/**
 * Event the shell emits the instant the popover leaves the screen. Mirrors
 * `popover::EVENT_HIDDEN` in `src-tauri/src/popover.rs`.
 *
 * R6: this is what stops the visible-only usage poll `onPopoverShown` starts.
 */
const POPOVER_HIDDEN_EVENT = "popover:hidden"

/** Subscribe to the popover leaving the screen. The result unsubscribes. */
export async function onPopoverHidden(handler: () => void): Promise<UnlistenFn> {
  if (!hasShell()) return noShellUnlisten
  return listen(POPOVER_HIDDEN_EVENT, () => handler())
}

/** Event the shell emits after it refreshes the cached live-usage snapshot. */
const LIVE_USAGE_CHANGED_EVENT = "live-usage:changed"

/** Subscribe to refreshed provider limit snapshots. The result unsubscribes. */
export async function onLiveUsageChanged(
  handler: (usage: LiveUsageSummaryPayload) => void,
): Promise<UnlistenFn> {
  if (!hasShell()) return noShellUnlisten
  return listen<LiveUsageSummaryPayload>(LIVE_USAGE_CHANGED_EVENT, (event) =>
    handler(event.payload),
  )
}

/** Event the shell emits after limit factor learning changes the estimates.
 *  Mirrors `LIMIT_ESTIMATES_CHANGED_EVENT` in `src-tauri/src/usage_alerts.rs`. */
const LIMIT_ESTIMATES_CHANGED_EVENT = "limit-estimates:changed"

/** Subscribe to changed limit estimates. The result unsubscribes. */
export async function onLimitEstimatesChanged(handler: () => void): Promise<UnlistenFn> {
  if (!hasShell()) return noShellUnlisten
  return listen(LIMIT_ESTIMATES_CHANGED_EVENT, () => handler())
}

/** Event the insights worker emits when its pool-wide backlog starts or
 *  drains. Mirrors the `INSIGHTS_BACKLOG_CHANGED_EVENT` Rust constant in
 *  `src-tauri/src/commands/mod.rs`. */
const INSIGHTS_BACKLOG_CHANGED_EVENT = "insights-backlog-changed"

/** Subscribe to the insights backlog starting or draining. The result unsubscribes. */
export async function onInsightsBacklogChanged(
  handler: (backlog: InsightsBacklog) => void,
): Promise<UnlistenFn> {
  if (!hasShell()) return noShellUnlisten
  return listen<InsightsBacklog>(INSIGHTS_BACKLOG_CHANGED_EVENT, (event) =>
    handler(event.payload),
  )
}

/** Event the shell emits when storage health changes. Mirrors `src-tauri/src/storage_health.rs`. */
const STORAGE_HEALTH_EVENT = "storage:health"

/**
 * Subscribe to storage-health changes. The returned function unsubscribes.
 *
 * Only *changes* are emitted, so a machine whose disk is full produces one
 * event rather than one per scan tick.
 */
export async function onStorageHealth(
  handler: (status: StorageHealthPayload) => void,
): Promise<UnlistenFn> {
  if (!hasShell()) return noShellUnlisten
  return listen<StorageHealthPayload>(STORAGE_HEALTH_EVENT, (event) => handler(event.payload))
}

/**
 * Event the shell emits to move an *already open* settings window to a pane.
 * Mirrors `src-tauri/src/settings.rs`.
 */
const SETTINGS_PANE_EVENT = "settings:pane"

/** Subscribe to pane requests aimed at an open settings window. */
export async function onSettingsPaneRequest(
  handler: (pane: string) => void,
): Promise<UnlistenFn> {
  if (!hasShell()) return noShellUnlisten
  return listen<string>(SETTINGS_PANE_EVENT, (event) => handler(event.payload))
}

/** Event the shell emits as the update lifecycle changes. */
const UPDATE_EVENT = "update:status"

/**
 * Subscribe to checks, download progress, installation, and failures. The
 * returned function unsubscribes.
 *
 * This makes automatic updates visible. The shell owns the operation, and the
 * Updates pane reports its state instead of inferring from silence.
 */
export async function onUpdateStatus(
  handler: (status: UpdateStatusPayload) => void,
): Promise<UnlistenFn> {
  if (!hasShell()) return noShellUnlisten
  return listen<UpdateStatusPayload>(UPDATE_EVENT, (event) => handler(event.payload))
}

/* -------------------------------------------------------------------------
 * Folder permissions
 * ---------------------------------------------------------------------- */

/** Which protected folders need permission, and which already have it. */
export async function getFolderPermissions(): Promise<FolderPermissions> {
  if (!hasShell()) return { deferred: [], granted: [], supported: false }
  return invoke<FolderPermissions>("get_folder_permissions")
}

/** Subscribe to folder observations saved by the scanner or its replay. */
export async function onFolderPermissionsChanged(handler: () => void): Promise<UnlistenFn> {
  if (!hasShell()) return noShellUnlisten
  return listen("folder-permissions:changed", () => handler())
}

/**
 * Ask the operating system for one protected folder.
 *
 * **This is what raises the system's consent dialog**, so call it only from a
 * deliberate action the reader took after being told what it does. The shell
 * focuses the window first and holds the popover open across the call, because
 * a dialog raised by an app with no visible window can otherwise open behind
 * everything else.
 */
export async function requestFolderAccess(dir: string): Promise<FolderAccessOutcome> {
  if (!hasShell()) return { outcome: "denied", elapsedMs: 0 }
  return invoke<FolderAccessOutcome>("request_folder_access", { dir })
}

/** Open the system pane where folder permissions are granted. */
export async function openFolderAccessSettings(): Promise<void> {
  if (!hasShell()) return
  await invoke("open_folder_access_settings")
}

/** Probe outcomes from this run, for a bug report. */
export async function getConsentDiagnostics(): Promise<ProbeRecord[]> {
  if (!hasShell()) return []
  return invoke<ProbeRecord[]>("get_consent_diagnostics")
}

/**
 * Re-check protected folders for grants made outside antiburn.
 *
 * Returns the folder names newly found readable. **This can raise the consent
 * dialog**, so it belongs behind an explicit control, never a background poll.
 */
export async function recheckFolderPermissions(): Promise<string[]> {
  if (!hasShell()) return []
  return invoke<string[]>("recheck_folder_permissions")
}

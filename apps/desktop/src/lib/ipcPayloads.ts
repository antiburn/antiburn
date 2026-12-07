/**
 * The payload shapes the shell and the views agree on.
 *
 * These are mirrors of the Rust types. They carry no behavior, so they sit
 * apart from the command wrappers that send and receive them.
 */

/* -------------------------------------------------------------------------
 * Payload shapes — mirrors of `src-tauri/src/dto.rs`
 * ---------------------------------------------------------------------- */

/** How the app renders itself. `system` follows the OS appearance. */
export type ThemePreference = "system" | "light" | "dark"

export type OnboardingState =
  | "welcome"
  | "sessions"
  | "limits"
  | "hud"
  | "checks"
  | "cloud"
  | "cloudUnavailable"
  | "completed"

/** Where the notification window appears. `menuBar` is macOS-only. */
export type NudgePlacement = "menuBar" | "topRight"

/** When the menu bar shows the free-disk-space number. */
export type DiskSpaceDisplay = "always" | "whenLow" | "never"

/** Selected usage-milestone percentages for one window class. */
export type Milestones = number[]

export interface SidebarUsagePin {
  account: string
  provider: string
  name: string
  window: string
  scope: string | null
  label: string
}

/** Every persisted preference. Mirrors Rust `AppSettings`. */
export interface AppSettings {
  sidebarUsagePins: SidebarUsagePin[] | null
  sidebarUsageAppearance: "dials" | "bars"
  theme: ThemePreference
  interfaceScalePercent: number
  /** Calendar days of activity the popover list shows. */
  activityWindowDays: number
  /** Days to keep local session data. `-1` keeps it until explicit deletion. */
  sessionDataRetentionDays: number
  /** Recorded; applied by the platform at next launch. */
  launchAtLogin: boolean
  /** Whether the menu-bar or system-tray icon is visible. */
  trayIconVisible: boolean
  /** Whether the app is visible in the macOS Dock. */
  dockIconVisible: boolean
  /** Whether the shell may install and restart for updates on its schedule. */
  autoUpdate: boolean
  /**
   * Whether background discovery and indexing are paused.
   *
   * Paused stops scheduled scans only. An explicit rescan still runs, and
   * everything already indexed stays browsable.
   */
  discoveryPaused: boolean
  /**
   * Whether the scan keeps sessions whose working directory is not in a Git
   * repository. Off keeps the repository-only scan gate.
   */
  includeNonRepoFolders: boolean
  /** Stores Cloud intent; this build does not upload sessions. */
  cloudUploadEnabled: boolean
  /**
   * The master switch for desktop notifications. Off means nothing is
   * delivered, whatever the per-kind preferences say.
   */
  notificationsEnabled: boolean
  /** Notify before an automatic update installs and restarts the app. */
  notifyUpdateAvailable: boolean
  /** Notify the first time a scan fails in this run of the app. */
  notifyScanFailure: boolean
  /** Where the notification window appears. */
  nudgePlacement: NudgePlacement
  /** Seconds a nudge stays before dismissing itself (3–30). */
  nudgeAutoDismissSecs: number
  /** Whether a nudge may play the notification chime. */
  notificationSound: boolean
  /**
   * Whether Focus and Do Not Disturb suppress automated nudges. Off by
   * default: the macOS Focus check needs its own authorization prompt, so
   * the check is an opt-in.
   */
  nudgesRespectDnd: boolean
  /** When the menu bar shows the free-disk-space number. */
  diskSpaceDisplay: DiskSpaceDisplay
  /** Free space, in GB, below which the disk counts as low (5–2000). */
  diskSpaceThresholdGb: number
  /** Notify once each time free space drops below the threshold. */
  notifyDiskSpaceLow: boolean
  /** Five-hour-window milestones. Only fire while live usage is enabled. */
  milestones5h: Milestones
  /** Weekly-window milestones. */
  milestonesWeekly: Milestones
  /**
   * The per-feature online opt-out for live usage limits. On by default.
   *
   * On, antiburn asks each provider directly for the reader's current usage,
   * periodically, using the credentials the reader's own coding tools already
   * hold — that is antiburn going online as the reader, not a server of ours,
   * and it is ordinary traffic rather than something that needs a separate
   * go-ahead — and milestone notifications become able to fire. Off, antiburn
   * makes none of these requests and has no plan limits to show; this is the
   * setting for a reader who wants no background traffic at all.
   */
  liveUsageEnabled: boolean
  /** Legacy activation compatibility flag. Defaults to true. */
  liveUsageStarted: boolean
  /**
   * Canonical ids of the providers whose meter the reader turned off.
   *
   * A narrower form of the switch above: that one stops every provider, this
   * one stops the named provider. Both stop requests, so a hidden provider
   * also stops its milestone notifications.
   */
  liveUsageHiddenProviders: string[]
  /**
   * Discovery slugs of the coding agents the reader turned off.
   *
   * A display filter only: a disabled agent's sessions stay indexed and
   * analyzed, but the session list does not show them. An agent absent from
   * this list shows by default, so a newly detected agent surfaces on its
   * own.
   */
  disabledAgents: string[]
  /**
   * The consented analytics channel.
   *
   * On by default for a new install. No build without the analytics feature
   * and an injected endpoint transmits at all; see `AppInfo.analyticsSupported`.
   */
  analyticsEnabled: boolean
  /**
   * Whether the popover's usage-limits bar shows its per-provider rows.
   * This display preference never gates a fetch. It defaults open and stays
   * where the reader last left it.
   */
  overviewLimitsExpanded: boolean
  /**
   * Whether a session's Skills & MCPs table shows every row, rather than only
   * the first group behind a "Show more" button. One answer for the whole
   * app, across every session and every launch. It defaults closed and stays
   * where the reader last left it.
   */
  skillsMcpExpanded: boolean
  /** The metric shown in each activity-session badge. */
  sessionBadgeMetric: "cost" | "weeklyPercent" | "fiveHourPercent"
  /** The renderer parses and migrates this saved Sessions filter string. */
  sessionFilter: string
  /** Weeks start on Monday. */
  workingWeek: "five" | "six" | "seven"
}

/** Terminal link and supported PATH checks. No startup scripts run. */
export interface TerminalStatus {
  command: "antiburn" | "antiburn-dev"
  availability:
    | "ready"
    | "link_unavailable"
    | "link_conflict"
    | "path_missing"
    | "path_unverified"
    | "command_shadowed"
}

/** Read-only CLI and skill status. Installation alone does not prove the CLI ran. */
export interface LocalToolsStatus {
  /** Ordering within the current desktop process. Keep this value in memory only. */
  revision: number
  phase: "pending" | "installed" | "ready" | "unavailable" | "failed"
  /** The desktop resolved its receipt-validated CLI runtime. */
  cliInstalled: boolean
  /** That runtime passed the bounded CLI capability test. */
  cliTested: boolean
  /** The generated skill and bound config match their ownership receipts. */
  skillInstalled: boolean
  /** Separate from the phase of the CLI and skill. */
  terminal: TerminalStatus | null
  /** A setup failure class, not a raw error or filesystem path. */
  reason: string | null
}

/** Where the app came from. Mirrors Rust `AppInfo`. */
export interface AppInfo {
  appVersion: string
  /** Native Rust build feature, independent of service or upload availability. */
  cloudEnabled?: boolean
  /** True when the binary enables Rust debug assertions. */
  debugBuild: boolean
  /** Only the macOS debug profile can prepare and report the debug skill. */
  debugSkillSupported?: boolean
  /** CPU architecture this binary was compiled for, e.g. `aarch64`. */
  arch: string
  pricingCatalogVersion: string
  schemaVersion: number
  dataDir: string
  /** Current user's home, for display only. Never replace an actionable path with "~". */
  homeDirectory?: string | null
  /** Sessions currently in the local index. */
  indexedSessions: number
  /** Size of the local database on disk, in bytes. */
  databaseBytes: number
  /**
   * Whether this build can check for updates at all.
   *
   * Derived shell-side from *real* plugin-registration state plus a configured
   * signing key — never from a compile-time flag — so a build that cannot
   * update never renders a control implying it can.
   */
  updatesSupported: boolean
  /** Whether this build includes a configured analytics client. */
  analyticsSupported: boolean
  /** Whether `ANTIBURN_ANALYTICS_ENABLED=false` overrides the stored setting. */
  analyticsEnvironmentDisabled: boolean
  /** Who receives those events. Null when this build has no endpoint. */
  analyticsOperator: string | null
}

/** One repository row. Mirrors Rust `RepositoryItem`. */
export interface RepositoryItemPayload {
  key: string
  repoName: string
  fullName: string
  status: string
  repoRoot: string | null
  suspectedPath: string | null
  worktreeCount: number
  sessionCount: number
  wslDistro: string | null
  enabled: boolean
  isRepository?: boolean
}

/** What one agent's last pass saw. */
interface AgentScanState {
  agent: string
  lastCompletedAt: string | null
  sessionsSeen: number
}

/** The stage a pass has reached. Mirrors Rust `ScanPhase`. `idle` is the
 *  state before any pass has ever run. */
export type ScanPhase = "idle" | "finding" | "reading" | "saving"

/**
 * One agent's count for the current or most recent pass. Mirrors Rust
 * `AgentFoundCount`. Before the pass reaches `"saving"`, `sessions` is
 * discovery's candidate-file count; from `"saving"` on, it is the number of
 * sessions the read stage admitted for this agent.
 */
export interface AgentFoundCount {
  /** The agent's discovery slug. Map this to a display label with
   *  `agentDisplayName` before rendering it. */
  agent: string
  sessions: number
  /** Whether this agent's search has finished. Stays `true` while the read
   *  stage later replaces `sessions` with the admitted count. */
  done: boolean
}

/**
 * One agent's session-watch folders. Mirrors Rust `AgentSessionLocations`.
 */
export interface AgentSessionLocations {
  /** The agent's discovery slug. Same value as {@link AgentFoundCount.agent}. */
  agent: string
  /** The agent's watch roots, in watch-root order, with duplicates removed. */
  locations: SessionLocation[]
}

/** One folder a watcher observes for one agent's sessions. Mirrors Rust
 *  `SessionLocation`. */
interface SessionLocation {
  /** The folder's path, with a leading home directory shown as `~`. */
  path: string
  /** Whether the folder exists on disk right now. */
  found: boolean
}

/** Progress through the metadata-read stage. Mirrors Rust `ReadProgress`. */
interface ReadProgress {
  completed: number
  total: number
}

/**
 * How the read stage's repository gate resolved every session it read.
 * Mirrors Rust `ReadGateCounts`.
 *
 * A sub-agent transcript is not counted here — it is excluded from
 * {@link ReadProgress.total} instead. A session the gate keeps under a
 * folder (`includeNonRepoFolders` on) counts in `kept`, not as an exclusion.
 */
interface ReadGateCounts {
  /** Sessions the gate kept: in a repository, or in a folder when
   *  `includeNonRepoFolders` is on. */
  kept: number
  /** The working directory is outside every repository, and
   *  `includeNonRepoFolders` is off. */
  outsideRepository: number
  /** The working directory is in a folder the reader excluded. */
  excluded: number
  /** The working directory is missing, or could not be read. */
  unreadable: number
}

/** What a scan is doing, or last did. Mirrors Rust `ScanStatus`. */
export interface ScanStatus {
  running: boolean
  completedAgents: number
  totalAgents: number
  sessions: number
  finishedAt: string | null
  /** True when the last pass stopped because it was asked to, not because it failed. */
  cancelled: boolean
  error: string | null
  agents: AgentScanState[]
  /** True when this pass indexed a session the list has never shown, or evicted a rejected one. */
  listChanged: boolean
  /**
   * R5: how many sessions the last pass re-described — new, or a moved
   * cursor — never a row it reused verbatim. Tells an idle pass from a
   * productive one without inferring it from `listChanged` alone.
   */
  reDescribed: number
  /** The stage the current or most recent pass reached. */
  phase: ScanPhase
  /** Each agent's count for this pass, in a fixed order. See
   *  {@link AgentFoundCount} for how the count's meaning changes with
   *  `phase`. */
  foundByAgent: AgentFoundCount[]
  /** Progress through the metadata-read stage. */
  read: ReadProgress
  /** The read stage's repository gate outcome. `null` until a pass has
   *  completed that stage at least once. */
  gate: ReadGateCounts | null
  /** Legacy historical-scan progress. Current desktop builds report null. */
  history?: ScanHistoryProgress | null
}

/**
 * Progress from older desktop builds that supported historical scans.
 */
export interface ScanHistoryProgress {
  state: "none" | "pending" | "running" | "done"
  completed: number
  total: number
  /** True while the historical pass itself runs. False while only the worker
   *  reads the sessions it found. */
  passRunning: boolean
}

/** Whether the insights worker pool has a backlog to drain right now.
 *  Mirrors Rust `InsightsBacklog`. */
export interface InsightsBacklog {
  active: boolean
}

/**
 * Whether the local database is still accepting writes. Mirrors Rust
 * `StorageHealthStatus`.
 *
 * A store that has stopped accepting writes looks exactly like a quiet machine
 * from the outside — the list keeps rendering, it just stops changing — so the
 * shell reports it and the popover surfaces it.
 */
export interface StorageHealthPayload {
  failing: boolean
  /** What failed, in the store's own words. Present only while `failing`. */
  message: string | null
}

/** One state in the update lifecycle. Mirrors Rust `UpdateStatus`. */
export interface UpdateStatusPayload {
  kind:
    | "current"
    | "available"
    | "downloading"
    | "installing"
    | "installed"
    | "failed"
    | "unsupported"
  version: string | null
  message: string | null
  checkedAt: string
  /** True when the shell schedule started this operation. */
  automatic: boolean
  downloadedBytes: number | null
  totalBytes: number | null
  failureOperation: "check" | "install" | null
  /** Monotonic process-local order for event and snapshot reconciliation. */
  revision: number
}

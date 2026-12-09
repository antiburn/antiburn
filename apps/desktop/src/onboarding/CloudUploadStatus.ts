import type {
  CloudFolderSyncBinding,
  CloudFolderSyncPort,
  CloudFolderSyncStatus,
  CloudSyncCoverageGap,
} from "../lib/cloudFolderSync"

const byteAppearDelay = 500
const readRecoveryDelay = 6_000

type UploadSnapshot = {
  status?: CloudFolderSyncStatus
  failed: boolean
  recovering?: boolean
  measuredBytesLeft: number | null
}

/** Read only upload status while Settings is active. Poll slowly to recover missed events. */
export class CloudUploadStatusReader {
  private value: UploadSnapshot = { failed: false, measuredBytesLeft: null }
  private listener: (() => void) | undefined
  private generation = 0
  private request: Promise<void> | undefined
  private refreshAgain = false
  private byteTimer: ReturnType<typeof setTimeout> | undefined
  private readRecoveryTimer: ReturnType<typeof setTimeout> | undefined
  private lastReadAt: number | undefined
  private readonly port: Pick<CloudFolderSyncPort, "readStatus" | "watchStatus">
  private readonly binding: CloudFolderSyncBinding

  constructor(
    port: Pick<CloudFolderSyncPort, "readStatus" | "watchStatus">,
    binding: CloudFolderSyncBinding,
  ) {
    this.port = port
    this.binding = binding
  }

  getSnapshot = () => this.value

  refresh = () => {
    if (!this.listener) return
    if (this.request) {
      this.refreshAgain = true
      return
    }
    const generation = this.generation
    const isCurrent = () => generation === this.generation && request === this.request
    const request: Promise<void> = this.port
      .readStatus(this.binding)
      .then((status) => {
        if (isCurrent() && status.sequence >= (this.value.status?.sequence ?? -1)) {
          this.accept(status)
        }
      })
      .catch(() => {
        if (isCurrent()) this.fail()
      })
      .finally(() => {
        if (!isCurrent()) return
        this.request = undefined
        if (this.refreshAgain) {
          this.refreshAgain = false
          this.refresh()
        }
      })
    this.request = request
  }

  /** A saved pause decision takes precedence over reads already in flight. */
  applyPause(revision: number, paused: boolean) {
    const { status } = this.value
    if (!this.listener || status?.savedRevision !== revision) return
    this.request = undefined
    this.refreshAgain = false
    this.clearByteTimer()
    this.value = {
      ...this.value,
      status: {
        ...status,
        paused,
        uploading: 0,
        measuredBytesLeft: null,
        coverageComplete: paused && status.coverageComplete,
      },
      measuredBytesLeft: null,
    }
    this.listener()
  }

  subscribe = (listener: () => void) => {
    this.listener = listener
    const generation = ++this.generation
    let stop: (() => void) | undefined
    let timer: ReturnType<typeof setTimeout> | undefined
    const changed = () => {
      if (generation !== this.generation || timer !== undefined) return
      timer = setTimeout(() => {
        timer = undefined
        this.refresh()
      }, 250)
    }
    // The first read does not wait for listener registration.
    this.refresh()
    void this.port
      .watchStatus(changed)
      .then((cleanup) => {
        if (generation !== this.generation) cleanup()
        else {
          stop = cleanup
          this.refresh()
        }
      })
      .catch(() => undefined)
    const fallback = setInterval(this.refresh, 5_000)
    window.addEventListener("focus", this.refresh)
    return () => {
      ++this.generation
      this.listener = undefined
      this.request = undefined
      this.refreshAgain = false
      this.clearByteTimer()
      this.clearReadRecoveryTimer()
      this.lastReadAt = undefined
      this.value = { ...this.value, recovering: false, measuredBytesLeft: null }
      clearInterval(fallback)
      clearTimeout(timer)
      window.removeEventListener("focus", this.refresh)
      stop?.()
    }
  }

  private accept(status: CloudFolderSyncStatus) {
    this.clearReadRecoveryTimer()
    this.lastReadAt = performance.now()
    if (this.value.status?.savedRevision !== status.savedRevision) this.clearByteTimer()
    const showingProgress =
      status.hasApprovals &&
      status.workerReady &&
      status.deviceAccess &&
      !status.paused &&
      status.uploadsLeft > 0
    let measuredBytesLeft = showingProgress ? status.measuredBytesLeft : null
    if (measuredBytesLeft && !this.value.measuredBytesLeft) {
      // Skip measurements that disappear between closely spaced status reads.
      measuredBytesLeft = null
      this.byteTimer ??= setTimeout(() => {
        this.clearByteTimer()
        const { status, failed } = this.value
        if (!status || failed) return
        this.value = { ...this.value, measuredBytesLeft: status.measuredBytesLeft }
        this.listener?.()
      }, byteAppearDelay)
    } else {
      this.clearByteTimer()
    }
    this.value = { status, failed: false, measuredBytesLeft }
    this.listener?.()
  }

  private fail() {
    // Keep a recent snapshot while reads recover. Failed reads cannot make it newer.
    const { status } = this.value
    const remaining = (this.lastReadAt ?? -Infinity) + readRecoveryDelay - performance.now()
    const recovering = !!status && status.uploadsLeft > 0 && remaining > 0
    this.value = { ...this.value, failed: true, recovering }
    if (recovering) {
      this.readRecoveryTimer ??= setTimeout(() => this.endRecovery(), remaining)
      this.listener?.()
    } else {
      this.endRecovery()
    }
  }

  private endRecovery() {
    this.clearReadRecoveryTimer()
    this.clearByteTimer()
    this.value = { ...this.value, recovering: false, measuredBytesLeft: null }
    this.listener?.()
  }

  private clearReadRecoveryTimer() {
    clearTimeout(this.readRecoveryTimer)
    this.readRecoveryTimer = undefined
  }

  private clearByteTimer() {
    clearTimeout(this.byteTimer)
    this.byteTimer = undefined
  }
}

const numbers = new Intl.NumberFormat()
const byteNumbers = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 })
const units = ["B", "kB", "MB", "GB", "TB"]

function byteCount(bytes: number) {
  const unit = Math.min(units.length - 1, Math.floor(Math.log10(bytes) / 3))
  const scaled = bytes / 1000 ** unit
  return `${byteNumbers.format(Math.floor(scaled * 10) / 10)} ${units[unit]}`
}

function uploads(count: number) {
  return `${numbers.format(count)} ${count === 1 ? "upload" : "uploads"}`
}

type UploadMessage = {
  phase: string
  detail?: string | undefined
  amount?: string | undefined
  announcement?: string
}

function coverageBlocker(gaps: readonly CloudSyncCoverageGap[]) {
  if (gaps.includes("WorkspaceAccess")) return "Some workspaces need access."
}

function deferredCoverage(gaps: readonly CloudSyncCoverageGap[], pending: boolean) {
  if (gaps.includes("StorageUnavailable")) return "Some uploads need another check."
  if (gaps.includes("UnsupportedSource"))
    return "Some session formats aren't supported for sync."
  if (gaps.includes("SourceAccess")) return "Retrying soon."
  if (gaps.includes("IncompleteEvidence"))
    return "Some sessions are missing details needed to sync."
  if (gaps.includes("UnknownActivity"))
    return "Some sessions don't have a verified activity date."
  if (pending) return "More sessions will be checked automatically."
}

/** Report the matching request's result without reusing a later upload count. */
export function cloudSyncCheckMessage(status: CloudFolderSyncStatus, requestId: number) {
  const { check } = status
  if (check?.id !== requestId) return
  if (check.phase === "failed")
    return "This check was interrupted. Automatic checks will continue."
  if (check.phase !== "finished" || !check.result) return
  const { coverageGaps, coveragePending, uploadsLeft } = check.result
  const notice =
    coverageBlocker(coverageGaps) ?? deferredCoverage(coverageGaps, coveragePending)
  if (notice)
    return uploadsLeft > 0
      ? `At least ${uploads(uploadsLeft)} left after the check. ${notice}`
      : notice
  return uploadsLeft > 0
    ? `${uploads(uploadsLeft)} left after the check.`
    : "No uploads left after the check."
}

/** Keep known uploads visible during activity. Only complete coverage gives a total. */
export function cloudUploadMessage(
  status: CloudFolderSyncStatus,
  requested: boolean,
  measuredBytesLeft = status.measuredBytesLeft,
): UploadMessage {
  const { check, uploadsLeft, lastCheckedAt, uploading, awaitingConfirmation } = status
  const complete = status.coverageComplete && !status.discovering
  const total =
    uploadsLeft > 0 ? `${complete ? "" : "At least "}${uploads(uploadsLeft)} left` : undefined
  if (!status.hasApprovals) return { phase: "Choose a folder to start syncing." }
  if (status.paused) return { phase: "Uploads paused.", detail: total }
  if (!status.deviceAccess) return { phase: "Update device access to sync.", detail: total }
  if (!status.workerReady) return { phase: "Waiting for Cloud sync", detail: total }

  const blocker = coverageBlocker(status.coverageGaps)
  const checkPhase =
    requested || check?.phase === "requested"
      ? "Check requested"
      : check?.phase === "running"
        ? "Checking for sessions…"
        : undefined
  if (total) {
    const exactBytes = complete && status.bytesComplete && status.measuredBytesLeft !== null
    const amount = measuredBytesLeft
      ? `${exactBytes ? "" : "at least "}${byteCount(measuredBytesLeft)} remaining`
      : undefined
    const activity =
      uploading > 0
        ? `${numbers.format(uploading)} uploading`
        : awaitingConfirmation > 0
          ? `${uploads(awaitingConfirmation)} awaiting Cloud confirmation`
          : checkPhase
    return {
      phase: total,
      announcement: blocker ?? "Uploads left",
      detail: [blocker, activity].filter(Boolean).join(" · ") || undefined,
      amount,
    }
  }
  if (blocker) return { phase: blocker }
  if (checkPhase) return { phase: checkPhase }
  if (status.discovering) return { phase: "Checking for sessions…" }
  if (complete) return { phase: "Up to date" }
  const deferred = deferredCoverage(status.coverageGaps, false)
  if (deferred) return { phase: deferred }
  return {
    phase:
      status.coveragePending && lastCheckedAt !== null
        ? "More sessions to check"
        : "Waiting to check for sessions",
  }
}

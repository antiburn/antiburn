import type {
  CloudFolderSyncBinding,
  CloudFolderSyncPort,
  CloudFolderSyncStatus,
  CloudSyncCoverageGap,
} from "../lib/cloudFolderSync"

const byteAppearDelay = 2_000
const readExpiry = 6_000

type UploadSnapshot = {
  status?: CloudFolderSyncStatus
  failed: boolean
  recovering?: boolean
  checkingAction?: boolean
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
  private positiveBytesSince: number | undefined
  private readExpiryTimer: ReturnType<typeof setTimeout> | undefined
  private readExpiresAt = -Infinity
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
    const startedAt = performance.now()
    const isCurrent = () => generation === this.generation && request === this.request
    const request: Promise<void> = this.port
      .readStatus(this.binding)
      .then((status) => {
        const previous = this.value.status
        if (
          isCurrent() &&
          status.sequence >= (previous?.sequence ?? -1) &&
          status.savedRevision >= (previous?.savedRevision ?? -1)
        ) {
          this.accept(status, startedAt)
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

  /** Start a new read even if an older reply has not arrived. */
  refreshFresh = () => {
    this.request = undefined
    this.refreshAgain = false
    this.refresh()
  }

  /** Block another sync request until a read started after the command reports activity. */
  refreshAfterSyncRequest() {
    if (!this.listener) return
    this.value = { ...this.value, checkingAction: true }
    this.listener()
    this.refreshFresh()
  }

  /** A saved pause decision takes precedence over reads already in flight. */
  applyPause(revision: number, paused: boolean) {
    const { status } = this.value
    if (!this.listener || status?.savedRevision !== revision) return
    this.request = undefined
    this.refreshAgain = false
    this.resetBytes()
    this.value = {
      ...this.value,
      status: {
        ...status,
        paused,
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
    this.readExpiryTimer = setTimeout(() => this.expire(), readExpiry)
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
      this.resetBytes()
      clearTimeout(this.readExpiryTimer)
      this.readExpiryTimer = undefined
      this.readExpiresAt = -Infinity
      this.value = { failed: false, measuredBytesLeft: null }
      clearInterval(fallback)
      clearTimeout(timer)
      window.removeEventListener("focus", this.refresh)
      stop?.()
    }
  }

  private accept(status: CloudFolderSyncStatus, startedAt: number) {
    const now = performance.now()
    if (now >= this.readExpiresAt || this.value.status?.savedRevision !== status.savedRevision)
      this.resetBytes()
    this.readExpiresAt = now + readExpiry
    clearTimeout(this.readExpiryTimer)
    this.readExpiryTimer = setTimeout(() => this.expire(), readExpiry)
    const bytes = status.measuredBytesLeft
    const validBytes =
      status.hasApprovals &&
      status.workerReady &&
      status.deviceAccess &&
      !status.paused &&
      status.sessionsLeft > 0 &&
      bytes !== null &&
      Number.isFinite(bytes) &&
      bytes > 0
    let measuredBytesLeft = null
    if (validBytes) {
      this.positiveBytesSince ??= now
      const settledAt = this.positiveBytesSince + byteAppearDelay
      if (startedAt >= settledAt) {
        clearTimeout(this.byteTimer)
        this.byteTimer = undefined
        measuredBytesLeft = bytes
      } else if (now >= settledAt) {
        this.refreshAgain = true
      } else {
        // Use a fresh reading to confirm the measurement still exists at two seconds.
        this.byteTimer ??= setTimeout(() => {
          this.byteTimer = undefined
          this.refresh()
        }, settledAt - now)
      }
    } else {
      this.resetBytes()
    }
    this.value = { status, failed: false, measuredBytesLeft }
    this.listener?.()
  }

  private fail() {
    // Keep a recent snapshot while reads recover. Failed reads cannot make it newer.
    const { status } = this.value
    const recovering = !!status?.sessionsLeft && performance.now() < this.readExpiresAt
    if (this.value.measuredBytesLeft === null) this.resetBytes()
    this.value = {
      ...this.value,
      failed: true,
      recovering,
      checkingAction: false,
      measuredBytesLeft: recovering ? this.value.measuredBytesLeft : null,
    }
    this.listener?.()
  }

  private expire() {
    this.readExpiryTimer = undefined
    this.request = undefined
    this.refreshAgain = false
    this.resetBytes()
    this.value = {
      ...this.value,
      failed: true,
      recovering: false,
      checkingAction: false,
      measuredBytesLeft: null,
    }
    this.listener?.()
  }

  private resetBytes() {
    clearTimeout(this.byteTimer)
    this.byteTimer = undefined
    this.positiveBytesSince = undefined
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

function sessions(count: number) {
  return `${numbers.format(count)} ${count === 1 ? "session" : "sessions"}`
}

type UploadMessage = {
  text: string
  announcement: string
}

function sentenceCase(text: string) {
  return text.charAt(0).toUpperCase() + text.slice(1)
}

/** Keep access problems visible even when discovery also lacks evidence. */
function coverageNotice(gaps: readonly CloudSyncCoverageGap[]) {
  if (gaps.includes("WorkspaceAccess")) return "some workspaces need access"
  if (gaps.includes("StorageUnavailable")) return "sync storage is unavailable"
  if (gaps.includes("UnsupportedSource"))
    return "some session formats aren't supported for sync"
}

/** Report the matching request's result without reusing a later upload count. */
export function cloudSyncCheckMessage(status: CloudFolderSyncStatus, requestId: number) {
  const { check } = status
  if (check?.id !== requestId) return
  if (check.phase === "cancelled") return "This check stopped when sync was paused."
  if (check.phase === "failed")
    return status.paused
      ? "This check was interrupted. Turn uploads back on to resume sync."
      : "This check was interrupted. Automatic checks will continue."
  if (check.phase !== "finished" || !check.result) return
  const { coverageGaps, coveragePending, sessionsLeft } = check.result
  const notice =
    coverageNotice(coverageGaps) ??
    (coverageGaps.includes("SourceAccess")
      ? "some session sources could not be read"
      : undefined) ??
    (coveragePending ? "more sessions will be checked automatically" : undefined) ??
    (coverageGaps.includes("IncompleteEvidence")
      ? "some sessions could not be checked"
      : undefined)
  if (notice)
    return sessionsLeft > 0
      ? `At least ${sessions(sessionsLeft)} left after the check. ${sentenceCase(notice)}.`
      : `${sentenceCase(notice)}.`
  if (coverageGaps.length > 0)
    return sessionsLeft > 0
      ? `At least ${sessions(sessionsLeft)} left after the check.`
      : "Check complete."
  return sessionsLeft > 0
    ? `${sessions(sessionsLeft)} left after the check.`
    : "No sessions left after the check."
}

/** Keep known session counts on one line. Only complete coverage gives an exact count. */
export function cloudUploadMessage(
  status: CloudFolderSyncStatus,
  requested: boolean,
  measuredBytesLeft: number | null,
): UploadMessage {
  const { check, sessionsUploaded, sessionsLeft, uploading } = status
  const active = status.syncing || requested
  const complete =
    status.deviceAccess &&
    status.coverageComplete &&
    !status.discovering &&
    !status.coveragePending &&
    status.coverageGaps.length === 0
  const uploaded =
    sessionsUploaded > 0 || (sessionsLeft > 0 && (status.syncing || requested))
      ? `${sessions(sessionsUploaded)} uploaded`
      : undefined
  const left =
    sessionsLeft > 0
      ? `${complete ? "" : "at least "}${uploaded ? numbers.format(sessionsLeft) : sessions(sessionsLeft)} left`
      : undefined

  function message(announcement: string, ...parts: (string | undefined)[]): UploadMessage {
    return {
      text: sentenceCase(parts.filter(Boolean).join(" · ")),
      announcement: sentenceCase(announcement),
    }
  }

  if (!status.hasApprovals && !status.hasHeldRecovery)
    return message("choose a folder to sync", "choose a folder to sync")
  if (status.paused) {
    const phase = status.syncing ? "pausing sync…" : "sync paused"
    return message(phase, phase, uploaded, left)
  }
  if (!status.deviceAccess)
    return message(
      "update device access to sync",
      "update device access to sync",
      uploaded,
      left,
    )
  if (!status.workerReady)
    return message("Session sync is unavailable", "Session sync is unavailable", uploaded, left)
  if ((status.hasHeldRecovery || status.hasHeldUpload) && !active) {
    const retry = status.hasHeldUpload
      ? "Select Sync now to retry failed requests"
      : "Select Sync now to retry cancellation"
    return message(retry, retry, uploaded, left)
  }

  let activity
  if (uploading > 0) activity = `${numbers.format(uploading)} uploading`
  else if (status.preparing) activity = "preparing uploads"
  else if (status.awaitingConfirmation > 0) activity = "awaiting confirmation"
  else if (status.waitingForCloud) activity = "waiting for Antiburn"
  else if (requested || check?.phase === "requested") activity = "starting sync…"
  else if (status.retrying && sessionsLeft > 0) activity = "waiting to retry"

  const notice =
    coverageNotice(status.coverageGaps) ??
    (!active && !activity && status.coveragePending ? "more sessions to check" : undefined)
  const amount = measuredBytesLeft
    ? `${complete && status.bytesComplete ? "" : "at least "}${byteCount(measuredBytesLeft)} remaining`
    : undefined
  if (left || activity || notice) {
    return message(
      notice ?? (uploading > 0 ? "uploading sessions" : (activity ?? "sessions left")),
      uploaded,
      left,
      activity,
      notice,
      amount,
    )
  }
  const phase = active
    ? "syncing"
    : complete
      ? "up to date"
      : status.coverageGaps.includes("SourceAccess")
        ? "will check again"
        : status.coverageGaps.includes("IncompleteEvidence")
          ? "some sessions could not be checked"
          : status.coverageGaps.length > 0 && !status.discovering
            ? "check complete"
            : status.lastCheckedAt !== null
              ? "more sessions to check"
              : "ready to check for sessions"
  return message(phase, phase, uploaded)
}

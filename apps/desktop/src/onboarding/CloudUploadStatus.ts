import type {
  CloudFolderSyncBinding,
  CloudFolderSyncPort,
  CloudFolderSyncStatus,
  CloudSyncCoverageGap,
} from "../lib/cloudFolderSync"

/** Read only upload status while Settings is active. Poll slowly to recover missed events. */
export class CloudUploadStatusReader {
  private value: { status?: CloudFolderSyncStatus; failed: boolean } = { failed: false }
  private listener: (() => void) | undefined
  private generation = 0
  private request: Promise<void> | undefined
  private refreshAgain = false
  private readonly port: CloudFolderSyncPort
  private readonly binding: CloudFolderSyncBinding

  constructor(port: CloudFolderSyncPort, binding: CloudFolderSyncBinding) {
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
    this.request = this.port
      .readStatus(this.binding)
      .then((status) => {
        if (
          generation === this.generation &&
          status.sequence >= (this.value.status?.sequence ?? -1)
        ) {
          this.value = { status, failed: false }
          this.listener?.()
        }
      })
      .catch(() => {
        if (generation !== this.generation) return
        this.value = { ...this.value, failed: true }
        this.listener?.()
      })
      .finally(() => {
        if (generation !== this.generation) return
        this.request = undefined
        if (this.refreshAgain) {
          this.refreshAgain = false
          this.refresh()
        }
      })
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
      clearInterval(fallback)
      clearTimeout(timer)
      window.removeEventListener("focus", this.refresh)
      stop?.()
    }
  }
}

const numbers = new Intl.NumberFormat()
const units = ["byte", "kilobyte", "megabyte", "gigabyte", "terabyte"] as const

function byteCount(bytes: number, lowerBound = false) {
  const unit = Math.min(units.length - 1, Math.floor(Math.log10(bytes) / 3))
  const scaled = bytes / 1000 ** unit
  return new Intl.NumberFormat(undefined, {
    style: "unit",
    unit: units[unit],
    unitDisplay: "short",
    maximumFractionDigits: 1,
  }).format(lowerBound ? Math.floor(scaled * 10) / 10 : scaled)
}

function uploads(count: number) {
  return `${numbers.format(count)} ${count === 1 ? "upload" : "uploads"}`
}

type UploadMessage = { phase: string; detail?: string | undefined; announcement?: string }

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

/** Report current activity and show exact totals only after a complete check. */
export function cloudUploadMessage(
  status: CloudFolderSyncStatus,
  requested: boolean,
): UploadMessage {
  const {
    check,
    uploadsLeft,
    bytesLeft,
    minimumBytesLeft,
    lastCheckedAt,
    preparingSessions,
    uploadingSessions,
    awaitingConfirmation,
  } = status
  if (!status.hasApprovals) return { phase: "Choose a folder to start syncing." }
  if (status.paused) return { phase: "Uploads paused." }
  if (!status.deviceAccess) return { phase: "Update device access to sync." }

  const complete = status.coverageComplete && !status.discovering
  const blocker = coverageBlocker(status.coverageGaps)
  const retrying =
    status.retrying > 0 ? `${uploads(status.retrying)} waiting to retry` : undefined
  const bytes =
    complete && bytesLeft !== null && bytesLeft > 0
      ? `${byteCount(bytesLeft)} left`
      : minimumBytesLeft !== null && minimumBytesLeft > 0
        ? `at least ${byteCount(minimumBytesLeft, true)} left`
        : undefined
  const detail = [bytes, blocker].filter(Boolean).join(" · ") || undefined

  if (preparingSessions > 0 || uploadingSessions > 0) {
    const activity = [
      preparingSessions > 0 ? `${numbers.format(preparingSessions)} preparing` : undefined,
      uploadingSessions > 0 ? `${numbers.format(uploadingSessions)} uploading` : undefined,
      retrying,
    ].filter(Boolean)
    return { phase: activity.join(" · "), detail }
  }
  if (requested || check?.phase === "requested")
    return { phase: "Check requested", detail: retrying }
  if (check?.phase === "running" || status.discovering)
    return { phase: "Checking for sessions…", detail: retrying }
  const waiting = [
    awaitingConfirmation > 0
      ? `${uploads(awaitingConfirmation)} awaiting Cloud confirmation`
      : undefined,
    retrying,
  ].filter(Boolean)
  if (waiting.length > 0) return { phase: waiting.join(" · "), detail }
  if (uploadsLeft > 0)
    return {
      phase: complete
        ? `${uploads(uploadsLeft)} left`
        : `At least ${uploads(uploadsLeft)} left`,
      announcement: blocker ?? "Uploads left",
      detail,
    }
  if (complete) return { phase: "Up to date" }
  if (blocker) return { phase: blocker }
  if (status.coverageGaps.length > 0) return { phase: "Retrying soon." }
  return {
    phase:
      status.coveragePending && lastCheckedAt !== null
        ? "More sessions to check"
        : "Waiting to check for sessions",
  }
}

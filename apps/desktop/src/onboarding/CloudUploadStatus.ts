import type {
  CloudFolderSyncBinding,
  CloudFolderSyncPort,
  CloudFolderSyncStatus,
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
const time = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "numeric" })
const units = ["byte", "kilobyte", "megabyte", "gigabyte", "terabyte"] as const

function byteCount(bytes: number) {
  const unit = bytes === 0 ? 0 : Math.min(units.length - 1, Math.floor(Math.log10(bytes) / 3))
  return new Intl.NumberFormat(undefined, {
    style: "unit",
    unit: units[unit],
    unitDisplay: "short",
    maximumFractionDigits: 1,
  }).format(bytes / 1000 ** unit)
}

function uploads(count: number) {
  return `${numbers.format(count)} ${count === 1 ? "upload" : "uploads"}`
}

type UploadMessage = { phase: string; detail?: string; announcement?: string }

/** Use worker evidence for action labels and queue evidence for owed counts. */
export function cloudUploadMessage(
  status: CloudFolderSyncStatus,
  requested: boolean,
): UploadMessage {
  const { check, uploadsLeft, sessionsLeft, bytesLeft, lastCheckedAt } = status
  const complete = status.coverageComplete && !status.discovering
  const lastCheck = lastCheckedAt === null ? null : time.format(lastCheckedAt * 1000)
  const remaining = complete
    ? sessionsLeft === uploadsLeft
      ? `${uploads(uploadsLeft)} left`
      : `${uploads(uploadsLeft)} for ${numbers.format(sessionsLeft)} ${sessionsLeft === 1 ? "session" : "sessions"}`
    : `at least ${uploads(uploadsLeft)} left`
  if (!status.hasApprovals) return { phase: "Add a folder to start uploading." }
  if (status.paused) return { phase: "New uploads are paused." }
  if (!status.deviceAccess) return { phase: "Update device access to upload sessions." }
  if (status.uploading && uploadsLeft > 0)
    return {
      phase: "Uploading",
      detail: [
        remaining,
        complete && bytesLeft !== null ? `${byteCount(bytesLeft)} left` : null,
      ]
        .filter(Boolean)
        .join(" · "),
    }
  if (status.preparing && uploadsLeft > 0)
    return { phase: "Preparing an upload", detail: remaining }
  if (requested || check?.phase === "requested") return { phase: "Sync requested" }
  if (check?.phase === "running" || status.discovering) {
    if (uploadsLeft > 0)
      return { phase: "Checking for sessions", detail: `at least ${uploads(uploadsLeft)} left` }
    if (check?.phase === "running" || lastCheck === null)
      return { phase: "Checking for sessions…" }
    return { phase: "Last checked", detail: `at ${lastCheck}` }
  }
  if (status.awaitingConfirmation > 0)
    return {
      phase: `Waiting for Cloud to confirm ${uploads(status.awaitingConfirmation)}`,
      announcement: "Waiting for Cloud to confirm uploads",
      ...(status.awaitingConfirmation === uploadsLeft ? {} : { detail: remaining }),
    }
  if (status.retrying > 0 && status.retrying === uploadsLeft)
    return {
      phase: `${uploads(status.retrying)} waiting to retry`,
      announcement: "Waiting to retry",
    }
  if (uploadsLeft > 0)
    return {
      phase: complete
        ? `${uploads(uploadsLeft)} queued`
        : `At least ${uploads(uploadsLeft)} pending`,
      announcement: "Uploads queued",
    }
  if (complete) return { phase: "Up to date" }
  if (lastCheckedAt !== null) return { phase: "No uploads queued at last check" }
  return { phase: "Waiting to check for sessions" }
}

import { LoaderCircle } from "lucide-react"
import type { CloudOngoingStatus } from "../../lib/cloud"

const sessionCountFormat = new Intl.NumberFormat()
const uploadSizeFormat = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 })

function uploadSize(bytes: number) {
  if (bytes >= 1_000_000_000) return `${uploadSizeFormat.format(bytes / 1_000_000_000)} GB`
  if (bytes >= 1_000_000) return `${uploadSizeFormat.format(bytes / 1_000_000)} MB`
  if (bytes >= 1_000) return `${uploadSizeFormat.format(bytes / 1_000)} KB`
  return `${sessionCountFormat.format(bytes)} B`
}

function sessionCountLabel(count: number, combined: boolean) {
  const unit = combined ? "session upload" : "session"
  return `${sessionCountFormat.format(count)} ${unit}${count === 1 ? "" : "s"}`
}

type ScanProgress = NonNullable<CloudOngoingStatus["uploadProgress"]>

/** A scan with gaps can report counts so far. Its session and byte totals stay unknown. */
function scanMeasurements({ uploaded, total, found, scanIncomplete, transfer }: ScanProgress) {
  const sessionTotal = scanIncomplete ? null : (total ?? null)
  return {
    uploaded,
    total: sessionTotal,
    found,
    transfer: transfer && {
      sentBytes: transfer.sentBytes,
      totalBytes: sessionTotal === null ? null : (transfer.totalBytes ?? null),
    },
  }
}

function sessionProgressCount(
  uploaded: number,
  sessionCount: number | null,
  combined: boolean,
) {
  const count = sessionCountLabel(sessionCount ?? uploaded, combined)
  return sessionCount === null ? count : `${sessionCountFormat.format(uploaded)} of ${count}`
}

function transferMessage(
  { sentBytes, totalBytes }: NonNullable<ScanProgress["transfer"]>,
  view: "compact" | "summary" | "workspace",
) {
  if (totalBytes === 0) return "0 B to transfer"
  const sent = uploadSize(sentBytes)
  const amount =
    totalBytes === null || view === "compact" ? sent : `${sent} of ${uploadSize(totalBytes)}`
  if (view !== "workspace") return `${amount} transferred`
  return totalBytes === null ? `${sent} confirmed so far; total unknown` : `${amount} confirmed`
}

/** Show acceptance and transfer evidence for one scan of a verified workspace. */
export function CloudWorkspaceProgress({
  workspace,
  scan,
  progress,
}: {
  workspace: string
  scan: string
  progress: CloudOngoingStatus["uploadProgress"]
}) {
  const measurement = progress && scanMeasurements(progress)
  let accepted = "Session count unknown"
  if (measurement) {
    const { uploaded, total, found } = measurement
    accepted = `${sessionProgressCount(uploaded, total, false)} accepted`
    if (total === null) {
      accepted +=
        found == null ? "; total unknown" : ` • ${sessionCountLabel(found, false)} found so far`
    }
  }
  const bytes = measurement?.transfer
    ? transferMessage(measurement.transfer, "workspace")
    : "Unknown"
  return (
    <section
      aria-label={`${workspace} upload progress`}
      className="min-w-0 border-t border-separator px-4 py-2 type-footnote text-label-secondary tabular-nums wrap-anywhere first:border-t-0"
    >
      <h3 className="type-callout font-medium! text-label">
        {workspace} · {scan}
      </h3>
      <p>{accepted}</p>
      <p>Compressed transfer: {bytes}</p>
    </section>
  )
}

/**
 * Keep measured session acceptance and byte transfer visible through routine phases.
 * Omit unavailable measurements and use found counts only as lower bounds.
 * Separate workspace deliveries count separately, even for the same local session.
 */
export function uploadProgressMessage(
  policies: readonly Pick<CloudOngoingStatus, "uploadProgress">[],
  phase?: string,
  compact = false,
): string | null {
  const progress = policies.flatMap(({ uploadProgress }) =>
    uploadProgress ? [scanMeasurements(uploadProgress)] : [],
  )
  if (!progress.length || progress.length !== policies.length) return phase || null

  const clauses: string[] = []
  const combined = policies.length > 1
  const uploaded = progress.reduce((sum, value) => sum + value.uploaded, 0)
  const total = progress.every((value) => value.total !== null)
    ? progress.reduce((sum, value) => sum + (value.total ?? 0), 0)
    : null
  const accepted = combined ? "complete" : "uploaded"
  const found =
    total === null
      ? progress.reduce((sum, value) => sum + (value.total ?? value.found ?? value.uploaded), 0)
      : null
  if (compact) {
    if (total !== null && total > 0) {
      clauses.push(`Syncing ${sessionProgressCount(uploaded, total, combined)}`)
    } else if (
      found !== null &&
      (found > uploaded || (found > 0 && progress.some((value) => value.found != null)))
    ) {
      clauses.push(`Syncing ${sessionProgressCount(uploaded, found, combined)} found`)
    } else if (uploaded > 0) {
      clauses.push(`${sessionCountLabel(uploaded, combined)} ${accepted}`)
    }
  } else if (total === 0) {
    clauses.push("No sessions to upload")
  } else {
    clauses.push(`${sessionProgressCount(uploaded, total, combined)} ${accepted}`)
    if (found !== null && found > uploaded)
      clauses.push(`${sessionCountLabel(found, combined)} found`)
  }

  const transfers = progress.flatMap(({ transfer }) => (transfer ? [transfer] : []))
  if (transfers.length === progress.length) {
    const sentBytes = transfers.reduce((sum, value) => sum + value.sentBytes, 0)
    const totalBytes = transfers.every((value) => value.totalBytes !== null)
      ? transfers.reduce((sum, value) => sum + (value.totalBytes ?? 0), 0)
      : null
    if (compact) {
      const label = clauses[0]
      if (!label && sentBytes === 0) return null
      return `${label ?? "Syncing"} (${transferMessage({ sentBytes, totalBytes }, "compact")})`
    }
    clauses.push(transferMessage({ sentBytes, totalBytes }, "summary"))
  }
  if (phase) clauses.push(phase)
  return clauses.join(" • ") || null
}

/** Prefer the explicit scan when it is active. Never show its old counts as background work. */
export function currentUploadProgressMessage(activePolicies: readonly CloudOngoingStatus[]) {
  const fullSync = activePolicies.filter(
    ({ backfillInProgress, fullSyncInProgress }) => backfillInProgress || fullSyncInProgress,
  )
  const sources = fullSync.length ? fullSync : activePolicies
  const progress = sources.map((policy) => {
    const measurement = fullSync.length
      ? policy.uploadProgress
      : policy.backgroundSyncInProgress
        ? policy.backgroundProgress
        : undefined
    return measurement ? { uploadProgress: measurement } : {}
  })
  if (
    sources.some(({ queuedCount }) => queuedCount > 0) &&
    progress.every(({ uploadProgress }) => uploadProgress?.total === 0)
  )
    return null
  return uploadProgressMessage(progress, undefined, true)
}

/** Describe saved work without treating the queue as a session scan. */
export function savedUploadProgressMessage(policies: readonly CloudOngoingStatus[]) {
  const pending = policies.reduce((sum, { queuedCount }) => sum + queuedCount, 0)
  const clauses: string[] = []
  if (pending > 0) {
    const unit = pending === 1 ? "upload" : "uploads"
    clauses.push(`${sessionCountFormat.format(pending)} saved ${unit} pending`)
  }
  const transfer =
    pending === 1 && policies.length === 1 ? policies[0]?.uploadTransfer : undefined
  if (transfer) {
    clauses.push(
      `Current upload: ${uploadSize(transfer.sentBytes)} of ${uploadSize(transfer.totalBytes)} transferred`,
    )
  }
  return clauses
}

/** Keep measurements readable and announce phase changes in a separate, persistent live region. */
export function CloudSyncActivity({
  message,
  active,
  announcement,
}: {
  message: string | null
  active: boolean
  announcement: string | null
}) {
  return (
    <>
      <p
        role="status"
        aria-live="off"
        className="flex min-h-8 min-w-0 items-start gap-1 py-1.5"
      >
        {active && (
          <span className="flex h-[1lh] shrink-0 items-center" aria-hidden>
            <LoaderCircle size={13} className="motion-safe:animate-spin" />
          </span>
        )}
        {message && (
          <span className="min-w-0 tabular-nums wrap-anywhere" title={message}>
            {message}
          </span>
        )}
      </p>
      <span className="sr-only" aria-live="polite" aria-atomic="true">
        {announcement}
      </span>
    </>
  )
}

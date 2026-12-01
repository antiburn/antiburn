import type { CloudOngoingStatus, CloudPort } from "../lib/cloud"
import { projectBinding, uploadActionError, type CloudViewSnapshot } from "./cloudSessionState"

type SyncControlResult = "requested" | "stopped" | { error: string }

/** Keep device changes in order without making them wait for a scan. */
export function createSyncControl({
  getPort,
  getSnapshot,
  generation,
  policyRevision,
  publish,
  receive,
}: {
  getPort: () => CloudPort["ongoing"]
  getSnapshot: () => CloudViewSnapshot
  generation: () => number | undefined
  policyRevision: () => number
  publish: (patch: Partial<CloudViewSnapshot>) => void
  receive: (status: CloudOngoingStatus) => void
}) {
  let pending: { generation: number; pauseRequested: boolean } | undefined
  let deviceChange: { generation: number; result: Promise<SyncControlResult> } | undefined
  return async (
    action: (port: NonNullable<CloudPort["ongoing"]>) => Promise<CloudOngoingStatus | void>,
    {
      team,
      backfillCurrent,
      pause,
    }: {
      team?: CloudOngoingStatus | undefined
      backfillCurrent?: () => boolean
      pause?: boolean
    } = {},
  ): Promise<SyncControlResult> => {
    const port = getPort()
    const started = generation()
    const view = getSnapshot()
    if (started === undefined || !port) return "stopped"
    if (pause !== undefined) {
      const binding = projectBinding(view.cloud, true)
      if (!binding) return "stopped"
      const current = () => {
        const latest = projectBinding(getSnapshot().cloud, true)
        return (
          started === generation() &&
          latest?.accountId === binding.accountId &&
          latest.destinationId === binding.destinationId
        )
      }
      const apply = async (): Promise<SyncControlResult> => {
        if (!current()) return "stopped"
        if (pause && pending?.generation === started) pending.pauseRequested = true
        const revision = policyRevision()
        const previousEnabled = getSnapshot().deviceUploadEnabled
        publish({ uploadActionError: null })
        try {
          const status = await action(port)
          if (!current()) return "stopped"
          if (status && revision === policyRevision()) receive(status)
          else if (
            status?.deviceUploadEnabled !== undefined &&
            getSnapshot().deviceUploadEnabled === previousEnabled
          )
            publish({ deviceUploadEnabled: status.deviceUploadEnabled })
          return "requested"
        } catch (error) {
          if (!current()) return "stopped"
          const message = uploadActionError(error, false, false)
          publish({ uploadActionError: message })
          return { error: message }
        }
      }
      const previous = deviceChange?.generation === started ? deviceChange.result : undefined
      const result = previous ? previous.then(apply) : apply()
      deviceChange = { generation: started, result }
      return result
    }
    if (view.busy || pending?.generation === started) return "stopped"
    const operation = { generation: started, pauseRequested: false }
    pending = operation
    const revision = policyRevision()
    const current = () =>
      started === generation() &&
      (!backfillCurrent || (!operation.pauseRequested && backfillCurrent())) &&
      (!team || team.accountId === projectBinding(getSnapshot().cloud, true)?.accountId)
    publish({ canPauseBackfill: !!backfillCurrent, uploadActionError: null })
    try {
      const status = await action(port)
      if (
        status &&
        current() &&
        (team
          ? !!team.destinationId &&
            status.destinationId === team.destinationId &&
            status.accountId === team.accountId &&
            getSnapshot().teamStatuses?.[team.destinationId] === team
          : revision === policyRevision())
      )
        receive(status)
      return current() ? "requested" : "stopped"
    } catch (error) {
      if (!current()) return "stopped"
      const message = uploadActionError(error, !!backfillCurrent, !!team)
      publish({ uploadActionError: message })
      return { error: message }
    } finally {
      if (pending === operation) {
        pending = undefined
        if (started === generation()) publish({ canPauseBackfill: false })
      }
    }
  }
}

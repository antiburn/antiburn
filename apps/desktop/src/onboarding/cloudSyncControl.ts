import type { CloudDestinationBinding, CloudOngoingStatus, CloudPort } from "../lib/cloud"
import { projectBinding, uploadActionError, type CloudViewSnapshot } from "./cloudSessionState"

type SyncControlResult = "requested" | "stopped" | { error: string }

/** Send Pause immediately. Resume waits for the last Pause on this connection. */
export function createSyncControl({
  getPort,
  getSnapshot,
  generation,
  authority,
  policyRevision,
  publish,
  receive,
}: {
  getPort: () => CloudPort["ongoing"]
  getSnapshot: () => CloudViewSnapshot
  generation: () => number | undefined
  authority: () => number
  policyRevision: () => number
  publish: (patch: Partial<CloudViewSnapshot>) => void
  receive: (status: CloudOngoingStatus) => void
}) {
  let pending: { generation: number; pauseRequested: boolean } | undefined
  let deviceIntent = 0
  let devicePause: { authority: number; result: Promise<SyncControlResult> } | undefined
  return async (
    action: (port: NonNullable<CloudPort["ongoing"]>) => Promise<CloudOngoingStatus | void>,
    {
      team,
      backfillCurrent,
      pause,
      retryDestination,
    }: {
      team?: CloudOngoingStatus | undefined
      backfillCurrent?: () => boolean
      pause?: boolean
      retryDestination?: CloudDestinationBinding
    } = {},
  ): Promise<SyncControlResult> => {
    const port = getPort()
    const started = generation()
    const view = getSnapshot()
    if (started === undefined || !port) return "stopped"
    if (pause !== undefined) {
      const binding = projectBinding(view.cloud, true)
      if (!binding) return "stopped"
      const connection = authority()
      const intent = ++deviceIntent
      const grant = view.cloud.grantId
      const current = () => {
        const cloud = getSnapshot().cloud
        const latest = projectBinding(cloud, true)
        return (
          connection === authority() &&
          intent === deviceIntent &&
          latest?.accountId === binding.accountId &&
          latest.destinationId === binding.destinationId &&
          cloud.grantId === grant
        )
      }
      const visible = () => started === generation() && current()
      const apply = async (): Promise<SyncControlResult> => {
        if (!current()) return "stopped"
        if (pause && pending?.generation === started) pending.pauseRequested = true
        const revision = policyRevision()
        const previousEnabled = getSnapshot().deviceUploadEnabled
        if (visible()) publish({ uploadActionError: null })
        try {
          const status = await action(port)
          if (!visible()) return "stopped"
          if (status && revision === policyRevision()) receive(status)
          else if (
            status?.deviceUploadEnabled !== undefined &&
            getSnapshot().deviceUploadEnabled === previousEnabled
          )
            publish({ deviceUploadEnabled: status.deviceUploadEnabled })
          return "requested"
        } catch (error) {
          if (!visible()) return "stopped"
          const message = uploadActionError(error, false, false)
          publish({ uploadActionError: message })
          return { error: message }
        }
      }
      if (pause) {
        const result = apply()
        devicePause = { authority: connection, result }
        return result
      }
      return devicePause?.authority === connection ? devicePause.result.then(apply) : apply()
    }
    if (view.busy || pending?.generation === started) return "stopped"
    const operation = { generation: started, pauseRequested: false }
    pending = operation
    const revision = policyRevision()
    const current = () =>
      started === generation() &&
      (!backfillCurrent || (!operation.pauseRequested && backfillCurrent())) &&
      (!team || team.accountId === projectBinding(getSnapshot().cloud, true)?.accountId)
    publish({
      canPauseBackfill: !!backfillCurrent,
      retryingUpload: retryDestination ?? null,
      uploadActionError: null,
    })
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
        if (started === generation()) publish({ canPauseBackfill: false, retryingUpload: null })
      }
    }
  }
}

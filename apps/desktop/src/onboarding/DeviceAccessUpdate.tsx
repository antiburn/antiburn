import type { CloudAccessUpdate, CloudSnapshot } from "../lib/cloud"

type Props = {
  value: CloudSnapshot
  busy: boolean
  update: (action: CloudAccessUpdate) => Promise<boolean>
  cancel: () => Promise<boolean>
}

/** Request more access and let the user cancel a pending update even without a session. */
export function DeviceAccessUpdate({ value, busy, update, cancel }: Props) {
  const waiting = value.accessUpdate === "waiting"
  const canUpdate =
    value.accessUpdateAvailable && value.identity && value.status === "signed_in"
  const row = "flex flex-wrap items-center gap-2 border-t border-separator px-4 py-3"
  const text = "type-footnote text-label-secondary"
  return (
    <>
      {!waiting && value.accessUpdate && (
        <div className={row}>
          <p className={text} role="status">
            {value.accessUpdate === "denied"
              ? "Device access did not change."
              : "Could not update device access. Your current connection is still active. Try again."}
          </p>
        </div>
      )}
      {(waiting || canUpdate) && (
        <div className={row}>
          <p className={text} role={waiting ? "status" : undefined}>
            {waiting
              ? `Review device access in your browser.${value.identity ? " Your current connection stays active." : ""}`
              : "Sign in again to approve access for this version of Antiburn. Your current connection stays active."}
          </p>
          <button
            type="button"
            className="ui-push-button aria-disabled:opacity-50"
            aria-disabled={busy || undefined}
            onClick={() => {
              if (busy) return
              void (waiting ? cancel() : update("required"))
            }}
          >
            {waiting ? "Cancel access update" : "Update device access"}
          </button>
        </div>
      )}
    </>
  )
}

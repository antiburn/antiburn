import { useEffect, useRef } from "react"
import type { CloudAccessUpdate, CloudSnapshot } from "../lib/cloud"

type Props = {
  value: CloudSnapshot
  busy: boolean
  update: (action: CloudAccessUpdate) => Promise<boolean>
  cancel: () => Promise<boolean>
  onboarding?: boolean
}

/** Request more access and let the user cancel a pending update even without a session. */
export function DeviceAccessUpdate({ value, busy, update, cancel, onboarding }: Props) {
  const actionButton = useRef<HTMLButtonElement>(null)
  const requested = useRef(false)
  const waiting = value.accessUpdate === "waiting"
  useEffect(() => {
    if (!busy && requested.current) {
      actionButton.current?.focus()
      if (!waiting) requested.current = false
    }
  }, [busy, waiting, value.accessUpdate])
  const row = onboarding
    ? "flex flex-wrap items-center gap-2"
    : "flex flex-wrap items-center gap-2 border-t border-separator px-4 py-3"
  const button = onboarding ? "onboarding-secondary" : "ui-push-button"
  const text = onboarding
    ? "type-callout text-onboarding-muted"
    : "type-footnote text-label-secondary"
  if (value.accessUpdate === "waiting") {
    return (
      <div className={row}>
        <p className={text} role="status">
          Review device access in your browser.
          {value.identity && " Your current connection stays active."}
        </p>
        <button
          ref={actionButton}
          type="button"
          className={button}
          disabled={busy}
          onClick={() => void cancel()}
        >
          Cancel access update
        </button>
      </div>
    )
  }
  return (
    <>
      {value.accessUpdate && (
        <div className={row}>
          <p
            className={
              onboarding && value.accessUpdate === "failed"
                ? "type-callout text-system-red-text"
                : text
            }
            role="status"
          >
            {value.accessUpdate === "denied"
              ? "Device access did not change."
              : "Could not update device access. Your current connection is still active. Try again."}
          </p>
        </div>
      )}
      {value.accessUpdateAvailable && value.identity && value.status === "signed_in" && (
        <div className={row}>
          <p className={text}>
            Sign in again to approve access for this version of Antiburn. Your current
            connection stays active.
          </p>
          <button
            ref={actionButton}
            type="button"
            className={button}
            disabled={busy}
            onClick={() => {
              requested.current = true
              void update("required")
            }}
          >
            Update device access
          </button>
        </div>
      )}
    </>
  )
}

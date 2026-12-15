import { useCallback, type RefObject } from "react"
import type { CloudSession } from "./CloudSession"

/** Check Cloud on request. Transfer focus only if this button loses it on removal. */
export function CloudAccountCheckButton({
  session,
  disabled,
  className,
  focusAfter,
}: {
  session: CloudSession
  disabled: boolean
  className: string
  focusAfter: RefObject<HTMLElement | null>
}) {
  const attach = useCallback(
    (button: HTMLButtonElement | null) => {
      if (!button) return
      return () => {
        const document = button.ownerDocument
        if (document.activeElement !== button) return
        queueMicrotask(() => {
          if (!button.isConnected && document.activeElement === document.body)
            focusAfter.current?.focus({ preventScroll: true })
        })
      }
    },
    [focusAfter],
  )
  return (
    <button
      type="button"
      className={`${className} aria-disabled:opacity-50`}
      aria-disabled={disabled || undefined}
      ref={attach}
      onClick={() => {
        if (!disabled) void session.load({ retryNow: true })
      }}
    >
      Check again
    </button>
  )
}

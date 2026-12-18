import { Check, Settings } from "lucide-react"
import { useCallback, useState, type RefObject } from "react"
import { Tooltip, TooltipPortalContext } from "../../components/presentation/Tooltip"
import type { SidebarSignInState } from "./SidebarSignInSession"

const labels = {
  required: "Sign in",
  opening: "Opening…",
  waiting: "Cancel sign-in",
  cancelling: "Cancelling…",
  checking: "Checking…",
}

interface SidebarActions {
  settingsRef: RefObject<HTMLButtonElement | null>
  onVisibilityChange?: ((visible: boolean) => void) | undefined
  onBegin: () => void
  onCancel: () => void
}

export function SidebarSettings({
  state,
  onSettings,
  settingsRef,
  onBegin,
  onCancel,
  onVisibilityChange,
}: SidebarActions & { state: SidebarSignInState; onSettings: () => void }) {
  return (
    <div className="flex items-center gap-2">
      <button
        ref={settingsRef}
        type="button"
        onClick={onSettings}
        className="main-settings-action flex h-[var(--main-window-nav-row-height)] flex-1 items-center gap-2 rounded-control px-2 type-body text-label hover:bg-surface-hover"
      >
        <Settings size={14} strokeWidth={2} aria-hidden="true" />
        <span>Settings</span>
      </button>
      {state && state !== "confirmed" && (
        <SidebarSignIn
          state={state}
          settingsRef={settingsRef}
          onVisibilityChange={onVisibilityChange}
          onBegin={onBegin}
          onCancel={onCancel}
        />
      )}
      <span role="status" className="contents">
        {state === "confirmed" && (
          <span className="mr-2 inline-flex shrink-0 items-center gap-1 whitespace-nowrap rounded-full bg-system-green/10 py-0.5 pr-[var(--space-sm)] pl-[calc(var(--space-md)/2)] type-caption font-medium! text-[color:color-mix(in_srgb,var(--color-system-green)_70%,var(--color-label))]">
            <Check aria-hidden size={12} strokeWidth={2.5} />
            Signed in
          </span>
        )}
      </span>
    </div>
  )
}

function SidebarSignIn({
  state,
  settingsRef,
  onBegin,
  onCancel,
  onVisibilityChange,
}: SidebarActions & { state: keyof typeof labels }) {
  const [drawer, setDrawer] = useState<HTMLDialogElement | null>(null)
  const attach = useCallback(
    (button: HTMLButtonElement | null) => {
      if (!button) return
      setDrawer(button.closest("dialog"))
      // The compact drawer keeps its controls mounted while closed.
      const observer =
        onVisibilityChange && typeof IntersectionObserver !== "undefined"
          ? new IntersectionObserver((entries) => {
              const entry = entries.at(-1)
              if (entry && button.isConnected) onVisibilityChange(entry.isIntersecting)
            })
          : undefined
      observer?.observe(button)
      return () => {
        observer?.disconnect()
        onVisibilityChange?.(false)
        if (document.activeElement === button)
          settingsRef.current?.focus({ preventScroll: true })
      }
    },
    [settingsRef, onVisibilityChange],
  )
  const busy = state !== "required" && state !== "waiting"
  const tooltip =
    state === "required"
      ? "Sign in with GitHub to resume uploads."
      : state === "waiting"
        ? "Finish signing in with GitHub in your browser."
        : null
  return (
    <TooltipPortalContext value={drawer}>
      <Tooltip
        label={tooltip}
        showWhen={() => !busy}
        side={drawer ? "top" : "right"}
        sideOffset={drawer ? 8 : 22}
        delayMs={400}
        contentClassName="py-[calc(var(--space-md)/2)]!"
      >
        <button
          ref={attach}
          type="button"
          aria-label={state === "required" ? "Sign in with GitHub" : undefined}
          aria-busy={busy || undefined}
          aria-disabled={busy || undefined}
          onKeyDown={(event) => {
            if (event.repeat && (event.key === "Enter" || event.key === " "))
              event.preventDefault()
          }}
          onClick={(event) => {
            if (busy || event.detail > 1) return
            if (state === "required") onBegin()
            else onCancel()
          }}
          className="main-settings-action mr-2 inline-flex shrink-0 items-center gap-1 whitespace-nowrap rounded-full! bg-system-orange-tint/10 py-0.5 pr-[var(--space-sm)] pl-[calc(var(--space-md)/2)] type-caption font-medium! text-[color:color-mix(in_srgb,var(--color-system-orange)_80%,var(--color-label))] not-aria-disabled:hover:bg-system-orange-tint/20 not-aria-disabled:active:bg-system-orange-tint/30 active:opacity-100!"
        >
          <span aria-hidden className="size-1.5 rounded-full bg-system-orange" />
          <span aria-live="polite">{labels[state]}</span>
        </button>
      </Tooltip>
    </TooltipPortalContext>
  )
}

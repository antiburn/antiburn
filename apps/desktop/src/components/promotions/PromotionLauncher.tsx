import { ArrowRight, Megaphone, Users, X } from "lucide-react"
import { useState, useSyncExternalStore, type Ref } from "react"
import meiAvatar from "../../assets/promotions/team-mei.webp"
import samAvatar from "../../assets/promotions/team-sam.webp"
import { renderAgentIcon } from "../../lib/agentIcon"
import { createExternalStore } from "../../lib/externalStore"
import { EMPTY_LIVE_USAGE, getLiveUsage, onLiveUsageChanged } from "../../lib/ipc"
import { agentStatus, meterForAgent } from "../../lib/presentation/agentStatus"
import { AGENT_SLUGS } from "../../lib/presentation/agents"
import type { PromotionSession } from "../../lib/promotions/PromotionSession"
import { selectSidebarPromotion } from "../../lib/promotions/selectSidebarPromotion"
import {
  agentSessionCounts,
  subscribeAgentSessionCounts,
} from "../../views/main-window/overview/stepSettings/agentSessionCounts"

/** Render the validated sidebar artwork inside the decorative header slot. */
function renderSidebarIcon(icon: string) {
  if (icon === "team") return <Users size={14} className="text-label-secondary" />
  if (icon === "megaphone") return <Megaphone size={14} className="text-label-secondary" />
  if (icon === "team-avatars") {
    return (
      <>
        <img
          className="size-(--control-height-small) rounded-full"
          src={samAvatar}
          alt=""
          draggable={false}
        />
        <img
          className="-ms-2 size-(--control-height-small) rounded-full ring-1 ring-surface-overlay"
          src={meiAvatar}
          alt=""
          draggable={false}
        />
      </>
    )
  }
  return renderAgentIcon(icon, 14)
}

/** Render the eligible card and keep focus in the sidebar after retirement. */
export function PromotionLauncher({
  session,
  onOpen,
  onDismissFocus,
  buttonRef,
}: {
  session: PromotionSession
  onOpen: () => void
  onDismissFocus?: () => void
  buttonRef?: Ref<HTMLButtonElement>
}) {
  const counts = useSyncExternalStore(subscribeAgentSessionCounts, agentSessionCounts)
  const [liveStore] = useState(() =>
    createExternalStore({
      initial: EMPTY_LIVE_USAGE,
      load: () => getLiveUsage().catch(() => EMPTY_LIVE_USAGE),
      subscribe: onLiveUsageChanged,
    }),
  )
  const live = useSyncExternalStore(liveStore.subscribe, liveStore.getSnapshot)
  const { availableCatalog, launcherReady, retiredPromotions } = useSyncExternalStore(
    session.subscribe,
    session.getSnapshot,
  )
  const [dismissals, setDismissals] = useState<
    Record<string, "pending" | "failed" | undefined>
  >({})
  const detectedAgents = new Set(
    AGENT_SLUGS.filter((agent) => {
      const count = counts.find((entry) => entry.agent === agent)?.sessions ?? 0
      return agentStatus(count, meterForAgent(agent, live.meters)).found
    }),
  )
  const promo = selectSidebarPromotion(availableCatalog, detectedAgents, retiredPromotions)
  if (!launcherReady || !promo) return null
  const id = promo.id
  const pending = dismissals[id] === "pending"
  const { sidebar } = promo
  async function dismiss(button: HTMLButtonElement) {
    if (pending) return
    setDismissals((states) => ({ ...states, [id]: "pending" }))
    try {
      await session.dismissFromLauncher(id, () => {
        if (document.activeElement === button) onDismissFocus?.()
      })
      setDismissals((states) => ({ ...states, [id]: undefined }))
    } catch {
      setDismissals((states) => ({ ...states, [id]: "failed" }))
    }
  }
  return (
    <div key={id} className="promotion-launcher relative w-full rounded-popover type-body">
      <button
        ref={buttonRef}
        type="button"
        className="flex w-full flex-col gap-1 rounded-popover p-(--promotion-launcher-padding) text-left text-label"
        aria-label={[sidebar.title, sidebar.badge?.toLowerCase()].filter(Boolean).join(", ")}
        aria-haspopup="dialog"
        onClick={(event) => {
          if (session.openFromLauncher(promo.id, event.detail > 0)) onOpen()
        }}
      >
        <span className="promotion-launcher-header flex w-full flex-wrap items-center gap-x-2 gap-y-1">
          <span aria-hidden="true" className="flex shrink-0">
            {renderSidebarIcon(sidebar.icon)}
          </span>
          <span className="min-w-0 break-words font-medium">{sidebar.title}</span>
          {sidebar.badge && (
            <span
              className="promotion-launcher-badge shrink-0 rounded-control bg-surface-secondary px-1 type-caption font-medium text-label-secondary"
              aria-hidden="true"
            >
              {sidebar.badge}
            </span>
          )}
        </span>
        <span className="promotion-launcher-description w-full type-caption text-balance text-label-secondary">
          {sidebar.description}
          {sidebar.link_label && (
            <>
              {" "}
              <span className="inline-flex items-center gap-1 whitespace-nowrap font-medium text-label-secondary">
                {sidebar.link_label} <ArrowRight size={12} aria-hidden="true" />
              </span>
            </>
          )}
        </span>
      </button>
      <button
        type="button"
        className="promotion-launcher-dismiss absolute end-0 grid place-items-center rounded-control text-label-secondary hover:text-label focus-visible:text-label"
        aria-label={`Hide ${sidebar.title} promotion`}
        aria-disabled={pending}
        onClick={(event) => void dismiss(event.currentTarget)}
      >
        <X size={14} aria-hidden="true" />
      </button>
      {dismissals[id] === "failed" && (
        <p role="status" className="px-3 pb-3 type-caption text-label-secondary">
          Could not hide this promotion. Try again.
        </p>
      )}
    </div>
  )
}

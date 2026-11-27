import { Check, ExternalLink, LoaderCircle } from "lucide-react"
import { useRef, useState, useSyncExternalStore, type RefObject } from "react"
import { PushButton } from "../components/ui/PushButton"
import {
  desktopInvitationPort,
  type CloudInvitationPort,
  type InvitationReply,
  type InvitationState,
} from "./cloudInvitationPort"

const invitationRow = "flex min-h-10 min-w-0 flex-wrap items-center justify-between gap-2"
const invitationActionSlot =
  "inline-flex min-h-10! w-44 max-w-full shrink-0 items-center justify-center"
const invitationTextAction =
  "min-h-10 rounded-control type-footnote text-onboarding-muted underline decoration-current/50 underline-offset-2 hover:text-onboarding-ink disabled:opacity-50"

const POLL_INTERVAL_MS = 2_000
const POLL_WINDOW_MS = 5 * 60_000

type View = {
  reply: InvitationReply | null
  busyAction: Parameters<CloudInvitationPort>[1]["action"] | null
  error: string | null
}

/** Observe only while mounted. Resume only the join the user selected. */
class InvitationView {
  private view: View = { reply: null, busyAction: null, error: null }
  private listeners = new Set<() => void>()
  private timer: ReturnType<typeof setTimeout> | undefined
  private deadline = 0
  private revision = 0
  private joinAttemptId: string | null = null
  private readonly accountId: string
  private readonly port: CloudInvitationPort
  private readonly autoReviewDiscovery: boolean
  private readonly onJoined: () => void | Promise<void>
  workspaceRefresh: Promise<void> | null = null

  constructor(
    accountId: string,
    port: CloudInvitationPort,
    onJoined: () => void | Promise<void>,
    autoReviewDiscovery: boolean,
  ) {
    this.accountId = accountId
    this.port = port
    this.onJoined = onJoined
    this.autoReviewDiscovery = autoReviewDiscovery
  }

  getSnapshot = () => this.view

  subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    if (this.listeners.size === 1) void this.send({ action: "list" })
    return () => {
      this.listeners.delete(listener)
      if (this.listeners.size === 0) {
        clearTimeout(this.timer)
        this.revision++
        this.joinAttemptId = null
        this.view = { reply: null, busyAction: null, error: null }
      }
    }
  }

  private publish(patch: Partial<View>) {
    this.view = { ...this.view, ...patch }
    for (const listener of this.listeners) listener()
  }

  send = async (
    request: Parameters<CloudInvitationPort>[1],
    { autoJoin = false, returnToInvitations = false } = {},
  ) => {
    if (this.view.busyAction) return
    clearTimeout(this.timer)
    const revision = ++this.revision
    if (request.action === "cancel" || request.action === "start") this.joinAttemptId = null
    if (request.action === "start" || request.action === "list") {
      this.deadline = performance.now() + POLL_WINDOW_MS
    }
    const polling = request.action === "status" && isWaiting(this.view.reply)
    if (polling && performance.now() >= this.deadline) {
      this.joinAttemptId = null
      this.publish({ reply: { kind: "expired" }, error: null })
      return
    }
    if (!polling) this.publish({ busyAction: request.action, error: null })
    let reply: InvitationReply
    try {
      reply = await this.port(this.accountId, request)
    } catch {
      if (revision !== this.revision) return
      const attempt = this.view.reply
      if (
        (request.action === "finish" || request.action === "cancel") &&
        attempt?.kind === "attempt"
      ) {
        try {
          reply = await this.port(this.accountId, { action: "status", id: request.id })
        } catch {
          reply = { kind: "uncertain", id: request.id, join: attempt.join }
        }
      } else {
        this.publish({
          busyAction: null,
          error:
            "Could not check workspace invitations. Try again or continue without joining.",
        })
        if (isWaiting(attempt)) this.schedule(attempt.id)
        return
      }
    }
    if (revision !== this.revision) return
    if (
      reply.kind === "attempt" &&
      ((returnToInvitations && request.action === "cancel" && reply.state === "canceled") ||
        (this.autoReviewDiscovery && !reply.join && reply.state === "checked"))
    ) {
      try {
        reply = await this.port(this.accountId, { action: "dismiss", id: reply.id })
      } catch {
        // Keep the result so the user can refresh the list.
      }
      if (revision !== this.revision) return
    }
    if (
      autoJoin &&
      request.action === "start" &&
      request.invitation_id &&
      reply.kind === "attempt" &&
      reply.join &&
      reply.invitation_id === request.invitation_id
    ) {
      this.joinAttemptId = reply.id
    }
    const resumeId =
      reply.kind === "attempt" && reply.state === "ready" && reply.id === this.joinAttemptId
        ? reply.id
        : null
    if (!isWaiting(reply)) this.joinAttemptId = null
    if (reply.kind === "attempt" && reply.state === "joined")
      this.workspaceRefresh = Promise.resolve()
        .then(this.onJoined)
        .catch(() => undefined)
    this.publish({ reply, busyAction: null, error: null })
    if (resumeId) void this.send({ action: "finish", id: resumeId })
    else if (isWaiting(reply)) this.schedule(reply.id)
  }

  private schedule(id: string) {
    this.timer = setTimeout(() => void this.send({ action: "status", id }), POLL_INTERVAL_MS)
  }
}

function isWaiting(
  reply: InvitationReply | null,
): reply is Extract<InvitationReply, { kind: "attempt" }> & { state: "waiting" } {
  return reply?.kind === "attempt" && reply.state === "waiting"
}

const attemptMessage: Record<InvitationState, string> = {
  waiting: "Verify your account in your browser, then return to Desktop.",
  ready: "Account verified. Join the workspace to accept the invitation.",
  checked: "Account verified. Review your invitations.",
  unavailable: "Could not check invitations for this account.",
  wrong_account: "Your browser used a different account. Try again with your Desktop account.",
  canceled: "Invitation verification canceled.",
  joined: "You joined the workspace.",
  no_seat: "This workspace has no open seats. Ask a workspace admin for help.",
  closed: "This invitation is no longer open.",
}

function WorkspaceAvatar({ name }: { name: string }) {
  const initials = name
    .trim()
    .split(/\s+/u)
    .slice(0, 2)
    .map((word) => [...word][0])
    .join("")
    .toUpperCase()

  return (
    <span
      aria-hidden="true"
      className="inline-grid size-8 shrink-0 place-items-center rounded-control bg-surface-window type-footnote font-medium text-label"
    >
      {initials}
    </span>
  )
}

function InvitationWorkspace({ name, handle }: { name: string; handle?: string | undefined }) {
  return (
    <div className="flex min-w-28 grow basis-0 items-center gap-2">
      <WorkspaceAvatar name={name} />
      <div className="min-w-0 wrap-anywhere">
        <strong className="block type-callout font-medium!">{name}</strong>
        {handle && <span className="block type-footnote text-onboarding-muted">{handle}</span>}
      </div>
    </div>
  )
}

function workspaceLabel(name: string | null | undefined, slug: string | null | undefined) {
  return name && slug ? `${name} (${slug})` : name || slug
}

/** Render inside a signed-in Cloud surface. Key the view by account and reload
 * destinations on join. This view does not start sync or block local use.
 */
export function CloudInvitations({
  accountId,
  onJoined,
  port = desktopInvitationPort,
  onboarding = false,
  previewInvitationCheck = false,
  nextStepRef,
}: {
  accountId: string
  onJoined: () => void | Promise<void>
  port?: CloudInvitationPort
  /** Show pending invitations in a card during onboarding. */
  onboarding?: boolean
  previewInvitationCheck?: boolean
  nextStepRef?: RefObject<HTMLButtonElement | null> | undefined
}) {
  return (
    <AccountInvitations
      key={accountId}
      accountId={accountId}
      port={port}
      onJoined={onJoined}
      onboarding={onboarding}
      previewInvitationCheck={previewInvitationCheck}
      nextStepRef={nextStepRef}
    />
  )
}

function AccountInvitations({
  accountId,
  port,
  onJoined,
  onboarding,
  previewInvitationCheck,
  nextStepRef,
}: {
  accountId: string
  port: CloudInvitationPort
  onJoined: () => void | Promise<void>
  onboarding: boolean
  previewInvitationCheck: boolean
  nextStepRef?: RefObject<HTMLButtonElement | null> | undefined
}) {
  const [controller] = useState(() => new InvitationView(accountId, port, onJoined, onboarding))
  const { reply, busyAction, error } = useSyncExternalStore(
    controller.subscribe,
    controller.getSnapshot,
    controller.getSnapshot,
  )
  const lastFocus = useRef<HTMLElement | null>(null)
  const restoreFocus = (node: HTMLElement | null, next?: HTMLElement | null) => {
    const previous = lastFocus.current
    if (!onboarding || !node || !previous) return
    queueMicrotask(() => {
      const target = next?.isConnected && !next.matches(":disabled") ? next : node
      const { activeElement, body } = target.ownerDocument
      if (
        lastFocus.current === previous &&
        target.isConnected &&
        !target.matches(":disabled") &&
        activeElement === body &&
        (!previous.isConnected || previous === target)
      ) {
        lastFocus.current = null
        target.focus({ preventScroll: true })
      }
    })
  }
  const busy = busyAction !== null
  const send = (request: Parameters<CloudInvitationPort>[1]) => void controller.send(request)
  const ready = reply?.kind === "attempt" && reply.state === "ready"
  const waiting = isWaiting(reply)
  const refresh = () =>
    send(
      reply?.kind === "attempt" && !ready && !waiting
        ? { action: "dismiss", id: reply.id }
        : { action: "list" },
    )
  const workspace =
    reply?.kind === "attempt"
      ? workspaceLabel(reply.workspace_name, reply.workspace_slug)
      : null
  const finishLabel = ready && reply.join ? "Join workspace" : "Finish check"
  const listing = reply?.kind === "list" ? reply.listing : null
  const checkRequired = listing?.state === "check_required"
  if (onboarding) {
    const discovery = checkRequired || (reply?.kind === "attempt" && !reply.join)
    if (!previewInvitationCheck && ((!reply && !error) || discovery)) return null
    if (!error && listing?.state === "checked" && !listing.invitations.length) return null
  }
  const hasPendingInvitations = listing?.state === "checked" && listing.invitations.length > 0
  const joinAttempt = reply?.kind === "attempt" && reply.join
  const activeJoin = onboarding && joinAttempt && (ready || waiting)
  const joined = onboarding && joinAttempt && reply.state === "joined"
  const discoveryWaiting = onboarding && waiting && !reply.join
  const showBrowserCheck = (onboarding && checkRequired) || discoveryWaiting
  const showCard =
    onboarding &&
    (showBrowserCheck ||
      hasPendingInvitations ||
      joinAttempt ||
      (reply?.kind === "uncertain" && reply.join))
  const joining = activeJoin && ready && busyAction === "finish"
  const workspaceName = joinAttempt ? reply.workspace_name || reply.workspace_slug : null
  const discoveryBusy = discoveryWaiting || busyAction === "start"
  const message = error
    ? error
    : (activeJoin && waiting) || discoveryWaiting
      ? "Finish in your browser, then return here."
      : reply?.kind === "attempt"
        ? reply.state === "ready"
          ? reply.join
            ? workspace
              ? `Account verified. Join ${workspace} to accept the invitation.`
              : attemptMessage.ready
            : "Account verified. Finish checking for invitations."
          : attemptMessage[reply.state]
        : reply?.kind === "uncertain"
          ? "The invitation result is still unconfirmed. Check the same attempt before trying again."
          : reply?.kind === "reauth_required"
            ? reply.uncertain
              ? "The invitation result is still unconfirmed. Check your workspaces before trying again."
              : "Sign in again to check workspace invitations."
            : reply?.kind === "expired"
              ? reply.uncertain
                ? "Verification timed out before the result was confirmed. Check your workspaces and invitations before trying again."
                : "Verification timed out. You can try again."
              : listing?.state === "check_required"
                ? "Verify your account in your browser to check for invitations."
                : listing?.state === "unavailable"
                  ? "Workspace invitations are unavailable."
                  : listing?.state === "checked" && listing.invitations.length === 0
                    ? "No pending workspace invitations."
                    : !reply && busy
                      ? "Checking for workspace invitations…"
                      : ""
  const finishAction = ready && (
    <PushButton
      variant={activeJoin ? "secondary" : "primary"}
      className={activeJoin ? `${invitationActionSlot} ml-auto` : ""}
      ariaLabel={
        joining
          ? "Joining…"
          : reply.join && workspace
            ? `${finishLabel} ${workspace}`
            : finishLabel
      }
      ref={activeJoin ? restoreFocus : null}
      disabled={busy}
      onClick={() => send({ action: "finish", id: reply.id })}
    >
      {joining ? "Joining…" : finishLabel}
    </PushButton>
  )
  const content = (
    <section
      aria-label={!onboarding || showCard ? "Workspace invitations" : undefined}
      className={`flex min-w-0 flex-col gap-2${showCard ? " cloud-invitation-card w-full max-w-md rounded-popover bg-surface-card px-4 py-3 text-left" : ""}`}
      onFocusCapture={(event) => {
        if (onboarding) lastFocus.current = event.target
      }}
      onBlurCapture={(event) => {
        const next = event.relatedTarget
        if (
          next &&
          next !== event.currentTarget.ownerDocument.body &&
          !event.currentTarget.contains(next)
        )
          lastFocus.current = null
      }}
    >
      {joined ? (
        <h2
          className="flex items-center gap-2 type-callout font-medium wrap-anywhere"
          role="status"
          tabIndex={-1}
          ref={(node) => {
            restoreFocus(node, nextStepRef?.current)
            if (!node || !nextStepRef) return
            void controller.workspaceRefresh?.then(() => {
              requestAnimationFrame(() => {
                const next = nextStepRef.current
                if (
                  node.isConnected &&
                  next &&
                  !next.disabled &&
                  node.ownerDocument.activeElement === node
                )
                  next.focus({ preventScroll: true })
              })
            })
          }}
        >
          {workspaceName && <WorkspaceAvatar name={workspaceName} />}
          <span className="min-w-0 grow">
            {workspaceName ? `Joined ${workspaceName}` : "You joined the workspace"}
          </span>
          <Check size={14} className="shrink-0 text-system-green" aria-hidden />
        </h2>
      ) : showCard && !showBrowserCheck ? (
        <h2 className="type-footnote text-onboarding-muted">
          {joinAttempt || (hasPendingInvitations && listing.invitations.length === 1)
            ? "You have a workspace invitation"
            : "You have workspace invitations"}
        </h2>
      ) : (
        !onboarding && <h2 className="type-callout font-medium">Workspace invitations</h2>
      )}
      {joinAttempt && onboarding && !joined && (
        <div className={invitationRow}>
          {workspaceName && <InvitationWorkspace name={workspaceName} />}
          {waiting ? (
            <button
              type="button"
              className={`ui-push-button ${invitationActionSlot} pointer-events-none ml-auto gap-1! px-2! whitespace-nowrap`}
              aria-disabled="true"
              tabIndex={-1}
              ref={restoreFocus}
            >
              <LoaderCircle
                size={14}
                className="shrink-0 motion-safe:animate-spin"
                aria-hidden
              />
              Waiting for GitHub…
            </button>
          ) : (
            finishAction
          )}
        </div>
      )}
      {showBrowserCheck && (
        <div className="flex flex-col items-center gap-1 text-center">
          <button
            type="button"
            className={`min-h-10! gap-1.5! type-callout text-onboarding-ink${discoveryBusy ? " cursor-default!" : " underline decoration-current/50 underline-offset-2 hover:decoration-current"}`}
            aria-disabled={discoveryBusy}
            ref={restoreFocus}
            onClick={() => {
              if (!busy && !discoveryWaiting) send({ action: "start", invitation_id: null })
            }}
          >
            {discoveryBusy && (
              <LoaderCircle
                size={12}
                className="shrink-0 motion-safe:animate-spin"
                aria-hidden
              />
            )}
            <span aria-live="polite">
              {discoveryBusy ? "Waiting for GitHub…" : "Check for workspace invitations"}
            </span>
            {!discoveryBusy && <ExternalLink size={12} className="shrink-0" aria-hidden />}
          </button>
          {(discoveryWaiting || error) && (
            <div className="flex w-full flex-col items-center gap-1">
              <p className="w-full type-footnote text-label-secondary" role="status">
                {message}
              </p>
              {discoveryWaiting && (
                <button
                  type="button"
                  className={invitationTextAction}
                  disabled={busy}
                  onClick={() =>
                    void controller.send(
                      { action: "cancel", id: reply.id },
                      { returnToInvitations: true },
                    )
                  }
                >
                  Cancel verification
                </button>
              )}
            </div>
          )}
        </div>
      )}
      {!joined && !showBrowserCheck && (!showCard || message) && (
        <p
          className={
            activeJoin && joining
              ? "sr-only"
              : "min-w-0 wrap-anywhere type-footnote text-label-secondary"
          }
          role="status"
        >
          {joining
            ? "Joining workspace…"
            : activeJoin && ready && !error
              ? "GitHub account verified."
              : message}
        </p>
      )}
      {hasPendingInvitations && (
        <ul className="flex max-h-40 min-w-0 flex-col gap-2 overflow-y-auto">
          {listing.invitations.map((invitation, index) => {
            const name = invitation.workspace_name
            const slug = invitation.workspace_slug
            const normalizedName = name?.trim().toLowerCase()
            const showHandle =
              normalizedName &&
              slug &&
              listing.invitations.some(
                (other) =>
                  other.id !== invitation.id &&
                  other.workspace_name?.trim().toLowerCase() === normalizedName,
              )
            const label = !onboarding || showHandle ? workspaceLabel(name, slug) : name || slug
            return (
              <li
                className={
                  onboarding
                    ? invitationRow
                    : "flex min-w-0 flex-wrap items-center justify-between gap-2"
                }
                key={invitation.id}
              >
                {onboarding ? (
                  <InvitationWorkspace
                    name={name || slug}
                    handle={showHandle ? slug : undefined}
                  />
                ) : (
                  <span className="min-w-0 break-all type-callout">{label}</span>
                )}
                <PushButton
                  ariaLabel={
                    label
                      ? `${onboarding ? "Join workspace" : "Verify invitation to"} ${label}`
                      : onboarding
                        ? "Join workspace"
                        : "Verify invitation"
                  }
                  {...(onboarding
                    ? {
                        className: `${invitationActionSlot} ml-auto`,
                        ref: index === 0 ? restoreFocus : null,
                      }
                    : {})}
                  disabled={busy}
                  onClick={() =>
                    void controller.send(
                      {
                        action: "start",
                        invitation_id: invitation.id,
                        workspace_name: invitation.workspace_name,
                        workspace_slug: invitation.workspace_slug,
                      },
                      { autoJoin: onboarding },
                    )
                  }
                >
                  {onboarding ? "Join workspace" : "Verify invitation"}
                </PushButton>
              </li>
            )
          })}
        </ul>
      )}
      {!joined && !showBrowserCheck && (
        <div
          className={`flex flex-wrap gap-2 empty:hidden${onboarding && !showCard ? " justify-center" : ""}`}
        >
          {checkRequired && (
            <PushButton
              disabled={busy}
              onClick={() => send({ action: "start", invitation_id: null })}
            >
              Check in browser
            </PushButton>
          )}
          {!activeJoin && finishAction}
          {activeJoin ? (
            <button
              type="button"
              className={`${invitationTextAction} pl-0!`}
              disabled={busy}
              onClick={() =>
                void controller.send(
                  { action: "cancel", id: reply.id },
                  { returnToInvitations: true },
                )
              }
            >
              {ready ? "Not now" : "Cancel verification"}
            </button>
          ) : (
            (ready || waiting) && (
              <PushButton
                disabled={busy}
                onClick={() => send({ action: "cancel", id: reply.id })}
              >
                Cancel verification
              </PushButton>
            )
          )}
          {reply?.kind === "uncertain" ? (
            <PushButton
              disabled={busy}
              onClick={() => send({ action: "status", id: reply.id })}
            >
              Check result
            </PushButton>
          ) : (
            !waiting &&
            !ready &&
            (!hasPendingInvitations || !onboarding || error) &&
            reply?.kind !== "reauth_required" &&
            (reply || error) && (
              <PushButton disabled={busy} onClick={refresh}>
                {reply?.kind === "attempt" && reply.state === "checked"
                  ? "Review invitations"
                  : onboarding && (error || (joinAttempt && reply.state === "wrong_account"))
                    ? "Try again"
                    : onboarding && joinAttempt
                      ? "Review invitations"
                      : "Refresh invitations"}
              </PushButton>
            )
          )}
        </div>
      )}
    </section>
  )
  return showCard ? (
    <div className="grid min-h-48 w-full justify-items-center items-start">{content}</div>
  ) : (
    content
  )
}

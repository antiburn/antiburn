import type { CloudPort, CloudSnapshot } from "../../lib/cloud"
import type { Interaction } from "../../lib/ipc"

type SidebarEvent = Extract<Interaction, { kind: "sidebarReauth" }>
type Report = (event: SidebarEvent) => void

export type SidebarSignInState =
  "required" | "opening" | "waiting" | "checking" | "cancelling" | "confirmed" | null

const CONFIRMATION_MS = 1_500

/** Only a sign-in that starts in the sidebar can confirm success or open recovery. */
export class SidebarSignInSession {
  private state: SidebarSignInState = null
  private revision = 0
  private report: Report | undefined
  private reportAttempt: Report | undefined
  private viewed = false
  private reauthRequired = false
  private recoverSignIn: (() => void) | undefined
  private confirmation: ReturnType<typeof setTimeout> | undefined

  private readonly port: Pick<CloudPort, "begin" | "cancel">
  private readonly onChange: (state: SidebarSignInState) => void
  private readonly onReply: ((account: CloudSnapshot) => void) | undefined

  constructor(
    port: Pick<CloudPort, "begin" | "cancel">,
    onChange: (state: SidebarSignInState) => void,
    onReply?: (account: CloudSnapshot) => void,
  ) {
    this.port = port
    this.onChange = onChange
    this.onReply = onReply
  }

  /** Only the main window supplies a reporter. Opt-out also ends attribution for the current attempt. */
  setAnalytics(report: Report | undefined, visible: boolean) {
    this.report = report
    if (!report) {
      this.reportAttempt = undefined
      this.viewed = false
    } else if (visible && this.state === "required") this.noteView()
  }

  private noteView() {
    if (!this.report || this.viewed) return
    this.viewed = true
    this.report({ kind: "sidebarReauth", step: "prompt_viewed" })
  }

  private fail(recover: () => void) {
    this.reportAttempt?.({ kind: "sidebarReauth", step: "failure" })
    this.reportAttempt?.({ kind: "sidebarReauth", step: "open_recovery" })
    this.reportAttempt = undefined
    recover()
  }

  private publish(state: SidebarSignInState) {
    if (!this.reauthRequired) this.viewed = false
    if (this.state === state) return
    this.state = state
    this.onChange(state)
  }

  private startConfirmation = () => {
    this.confirmation = setTimeout(() => {
      this.confirmation = undefined
      this.publish(null)
    }, CONFIRMATION_MS)
  }

  private clearConfirmation() {
    window.removeEventListener("focus", this.startConfirmation)
    clearTimeout(this.confirmation)
    this.confirmation = undefined
  }

  async beginSignIn(recover: () => void): Promise<void> {
    if (this.state !== "required") return
    // A click can precede the first intersection notification.
    this.noteView()
    this.reportAttempt = this.report
    this.reportAttempt?.({ kind: "sidebarReauth", step: "sign_in" })
    this.recoverSignIn = recover
    this.publish("opening")
    await this.runSignInCommand(this.port.begin)
  }

  async cancelSignIn(): Promise<void> {
    if (this.state !== "waiting") return
    this.reportAttempt?.({ kind: "sidebarReauth", step: "cancel" })
    this.publish("cancelling")
    await this.runSignInCommand(this.port.cancel)
  }

  private async runSignInCommand(command: () => Promise<CloudSnapshot>) {
    // Desktop can publish a newer account state before the command returns.
    const revision = ++this.revision
    try {
      const account = await command()
      if (revision !== this.revision) return
      this.apply(account)
      this.onReply?.(account)
    } catch {
      if (revision !== this.revision) return
      // A failed cancel command does not tell us how the approval ended.
      if (this.state === "cancelling") {
        this.publish("waiting")
        return
      }
      const recover = this.recoverSignIn
      this.recoverSignIn = undefined
      this.publish("required")
      if (recover) this.fail(recover)
    }
  }

  receive(account: CloudSnapshot) {
    // A concurrent status read can repeat the previous requirement before the browser opens.
    if (this.state === "opening" && account.authEnabled && account.status === "reauth_required")
      return
    this.apply(account)
  }

  private apply({ authEnabled, status, reconnecting }: CloudSnapshot) {
    const recover = this.recoverSignIn
    if (this.state === "confirmed") {
      if (authEnabled && status === "signed_in") return
      this.clearConfirmation()
    }
    const pending = status === "opening" || status === "waiting" || status === "returned"
    const retryable =
      status === "cancelled" || status === "expired" || status === "browser_failed"
    // Settings can also start approval. Keep the requirement without taking ownership of that attempt.
    this.reauthRequired =
      authEnabled &&
      (status === "reauth_required" || (this.reauthRequired && (pending || retryable)))
    if (recover && authEnabled && pending) {
      if (this.state === "cancelling" || status === "opening") return
      this.revision++
      this.publish(status === "waiting" ? "waiting" : "checking")
      return
    }
    this.revision++
    this.recoverSignIn = undefined
    if (recover && authEnabled && status === "signed_in") {
      this.reportAttempt?.({ kind: "sidebarReauth", step: "success" })
      this.reportAttempt = undefined
      this.publish("confirmed")
      // Keep the confirmation until the user returns from the browser.
      if (document.hasFocus()) this.startConfirmation()
      else window.addEventListener("focus", this.startConfirmation, { once: true })
      return
    }
    const cancelled =
      status === "cancelled" || (status === "reauth_required" && this.state === "cancelling")
    this.publish(this.reauthRequired && !pending ? "required" : null)
    if (!recover) return
    if (cancelled) this.reportAttempt?.({ kind: "sidebarReauth", step: "cancelled" })
    else if (
      status !== "signed_in" &&
      status !== "signed_out" &&
      !(status === "offline" && reconnecting)
    ) {
      this.fail(recover)
      return
    }
    this.reportAttempt = undefined
  }

  dispose() {
    this.revision++
    this.clearConfirmation()
    this.recoverSignIn = undefined
    this.state = null
    this.reauthRequired = false
    this.setAnalytics(undefined, false)
  }
}

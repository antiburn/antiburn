import type { CloudPort, CloudSnapshot } from "../../lib/cloud"

export type SidebarSignInState =
  "required" | "opening" | "waiting" | "checking" | "cancelling" | "confirmed" | null

const CONFIRMATION_MS = 1_500

/** Only a sign-in that starts in the sidebar can confirm success or open recovery. */
export class SidebarSignInSession {
  private state: SidebarSignInState = null
  private revision = 0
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

  private publish(state: SidebarSignInState) {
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
    this.recoverSignIn = recover
    this.publish("opening")
    await this.runSignInCommand(this.port.begin)
  }

  async cancelSignIn(): Promise<void> {
    if (this.state !== "waiting") return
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
      const recover = this.recoverSignIn
      this.recoverSignIn = undefined
      this.publish(this.state === "cancelling" ? null : "required")
      recover?.()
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
    let cloudSignIn: SidebarSignInState = null
    if (authEnabled && status === "reauth_required") cloudSignIn = "required"
    if (
      recover &&
      authEnabled &&
      (status === "opening" || status === "waiting" || status === "returned")
    ) {
      if (this.state === "cancelling" || status === "opening") return
      this.revision++
      this.publish(status === "waiting" ? "waiting" : "checking")
      return
    }
    this.revision++
    this.recoverSignIn = undefined
    if (recover && authEnabled && status === "signed_in") {
      this.publish("confirmed")
      // Keep the confirmation until the user returns from the browser.
      if (document.hasFocus()) this.startConfirmation()
      else window.addEventListener("focus", this.startConfirmation, { once: true })
      return
    }
    const cancelled =
      status === "cancelled" || (status === "reauth_required" && this.state === "cancelling")
    if (authEnabled && cancelled && this.state) cloudSignIn = "required"
    this.publish(cloudSignIn)
    if (
      recover &&
      !cancelled &&
      status !== "signed_in" &&
      status !== "signed_out" &&
      !(status === "offline" && reconnecting)
    )
      recover()
  }

  dispose() {
    this.revision++
    this.clearConfirmation()
    this.recoverSignIn = undefined
    this.state = null
  }
}

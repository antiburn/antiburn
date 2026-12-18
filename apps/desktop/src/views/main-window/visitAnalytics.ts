import type { CloudSnapshot } from "../../lib/cloud"

/** Tracks visit boundaries only. The native sender enforces capture policy. */
export class VisitAnalytics {
  private identityId: string | null = null
  private supported = true
  private environmentDisabled = false
  required = false

  configure(supported: boolean, environmentDisabled: boolean) {
    this.supported = supported
    this.environmentDisabled = environmentDisabled
  }

  enabled(preference: boolean) {
    return this.supported && (this.required || (!this.environmentDisabled && preference))
  }

  /** Initial binding may continue an anonymous visit. Only a known logout or
   * replacement retires the identity; an expired receipt alone does not. */
  apply(account: CloudSnapshot, preference: boolean) {
    const enabled = this.enabled(preference)
    const previous = this.identityId
    this.identityId =
      account.status === "signed_out" ? null : (account.identity?.id ?? previous)
    const retired = previous !== null && previous !== this.identityId
    const required = account.analyticsRequired === true
    const changed = required !== this.required
    this.required = required
    // Offline restoration can require analytics without exposing an identity.
    const bindingEnded = changed && !required
    if (bindingEnded) this.identityId = null
    return { changed, reset: bindingEnded || retired || enabled !== this.enabled(preference) }
  }
}

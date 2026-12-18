import {
  desktopCloudPort,
  emptyCloudSnapshot,
  type CloudAccessUpdate,
  type CloudPort,
  type CloudReadOptions,
  type CloudScreen,
  type CloudSnapshot,
} from "../lib/cloud"
import { cloudFolderSyncBinding, type CloudFolderSyncBinding } from "../lib/cloudFolderSync"
import type { LocalToolsStatus } from "../lib/ipcPayloads"
import { noteCloudAction, noteCloudScreenViewed } from "../lib/onboardingAnalytics"
import { cloudReadScopeMessage, retryCloudRead } from "./cloudReadRetry"

/** Use the same browser sign-in label in onboarding and Settings. */
export const cloudGithubSignInLabel = "Sign in with GitHub"

/** Show this before browser approval, independently of folder sync consent. */
export const cloudAnalyticsNotice =
  "In builds with product analytics, signing in requires analytics linked to your account through your Cloud user ID (userId). This can include earlier events from this installation. Pending events can still be sent after you sign out."

/** Use the same connection status in onboarding and Settings. */
export const cloudOfflineTitle = (reconnecting?: boolean) =>
  reconnecting ? "Reconnecting to Antiburn" : "Cannot connect to Antiburn"

const statusMessages: Record<CloudSnapshot["status"], string> = {
  idle: "",
  opening: "Opening your browser…",
  waiting: "Complete sign-in in your browser, then return here.",
  returned: "Approval received. Checking your sign-in…",
  signed_in: "Your account is verified.",
  signed_out: "You’re signed out on this device.",
  cancelled: "Sign-in cancelled.",
  expired: "This browser link expired. Try again to open a new link.",
  browser_failed: "Your browser could not open. Try again.",
  offline: "Try again in a moment.",
  rejected: "Antiburn could not verify this connection. Sign in again to continue.",
  invalid_response: "Antiburn returned an unexpected response. Try again later.",
  credential_failed:
    "Antiburn could not read or save sign-in on this device. Unlock your device's password storage and try again.",
  unavailable: "Sign-in is unavailable in this build.",
  reauth_required: "Sign in again to access your workspaces.",
}

/** Map closed desktop states to safe copy without exposing service errors. */
export const cloudStatusMessage = (status: CloudSnapshot["status"], reconnecting?: boolean) =>
  status === "offline" && reconnecting
    ? "Antiburn will try to restore your saved connection."
    : statusMessages[status]

/** Cloud account and onboarding state. The folder editor owns its own draft and status. */
export interface CloudViewSnapshot {
  cloud: CloudSnapshot
  screen: CloudScreen
  /** Keep the editor mounted during reconnect. Only the current Cloud snapshot grants access. */
  folderEditorBinding: CloudFolderSyncBinding | null
  localTools: LocalToolsStatus | null
  accountLoading: boolean
  accountReadFailed: boolean
  accountBusy: boolean
  loaded: boolean
  error: string | null
}

/** Settings observes the account without running onboarding or checking the CLI. */
export const cloudSettingsSessionOptions = { analytics: false, localTools: false }

const accountReadTimeout = 30_000
const accountTimeout = new Error("Cloud account read timed out.")

/** Release the view's wait even when Desktop cannot cancel a request already sent. */
function waitForRead<T>(request: Promise<T>, signal: AbortSignal): Promise<T> {
  return new Promise((resolve, reject) => {
    const abort = () => reject(signal.reason)
    signal.addEventListener("abort", abort, { once: true })
    request.then(resolve, reject).then(() => signal.removeEventListener("abort", abort))
    if (signal.aborted) abort()
  })
}

function matchesGrant(value: CloudSnapshot, binding: CloudFolderSyncBinding) {
  const current = cloudFolderSyncBinding(value)
  return (
    current?.accountId === binding.accountId &&
    current.destinationId === binding.destinationId &&
    current.grantId === binding.grantId &&
    current.grantExpiresAt === binding.grantExpiresAt
  )
}

interface LocalToolsLoad {
  registration?: Promise<void>
  read?: Promise<void>
}

interface LocalToolsListener {
  hasStatus: boolean
  stop?: () => void
}

/**
 * Observe account changes before loading state. Revisions fence older replies,
 * and subscription generations fence callbacks after the view closes.
 */
export class CloudSession {
  private snapshot: CloudViewSnapshot = {
    cloud: emptyCloudSnapshot,
    screen: "handoff",
    folderEditorBinding: null,
    localTools: null,
    accountLoading: false,
    accountReadFailed: false,
    accountBusy: false,
    error: null,
    loaded: false,
  }
  private listeners = new Set<() => void>()
  private snapshotListeners = new Set<() => void>()
  private stop: (() => void) | undefined
  private accountRead: AbortController | undefined
  private signOutRecoveryRead: AbortController | undefined
  private closingGrant: { accountId: string; grantId: CloudSnapshot["grantId"] } | undefined
  private workspaceRead: AbortController | undefined
  private localToolsListener: LocalToolsListener | undefined
  private localToolsLoad: LocalToolsLoad | undefined
  private timer: ReturnType<typeof setTimeout> | undefined
  private generation = 0
  private revision = 0
  private active = false
  private visible = true
  private viewed: CloudScreen | null = null
  private readonly port: CloudPort
  private readonly analytics: boolean
  private readonly observeTools: boolean

  constructor(port = desktopCloudPort, { analytics = true, localTools = true } = {}) {
    this.port = port
    this.analytics = analytics
    this.observeTools = localTools
  }

  getSnapshot = () => this.snapshot

  /** Share the account binding's folder port with onboarding and Settings. */
  get folderSyncPort() {
    return this.port.folderSync
  }

  /** Keep setup on the current step until the folder editor confirms its save. */
  completeFolderSync = (binding: CloudFolderSyncBinding) => {
    if (this.active && matchesGrant(this.snapshot.cloud, binding)) {
      this.revision++
      this.publish({
        cloud: { ...this.snapshot.cloud, draft: { screen: "complete" } },
        screen: "complete",
        error: null,
      })
    }
  }

  /** Observe snapshots without starting reads. The caller owns the active subscription. */
  subscribeSnapshot = (listener: () => void) => {
    this.snapshotListeners.add(listener)
    return () => {
      this.snapshotListeners.delete(listener)
    }
  }

  /** Start observation for the first reader. Stop it after the last reader leaves. */
  subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    if (!this.active) {
      this.active = true
      document.addEventListener("visibilitychange", this.visibility)
      window.addEventListener("focus", this.recheckCompletionTools)
      void this.load()
      if (this.snapshot.screen === "complete") void this.recheckCompletionTools()
    }
    return () => {
      this.listeners.delete(listener)
      if (this.listeners.size > 0) return
      this.active = false
      this.generation++
      this.stop?.()
      this.stop = undefined
      this.localToolsListener?.stop?.()
      this.localToolsListener = undefined
      this.localToolsLoad = undefined
      this.closingGrant = undefined
      this.accountRead?.abort()
      this.signOutRecoveryRead?.abort()
      this.workspaceRead?.abort()
      document.removeEventListener("visibilitychange", this.visibility)
      window.removeEventListener("focus", this.recheckCompletionTools)
      this.viewed = null
      this.publish({ accountBusy: false, accountLoading: false })
    }
  }

  /** Suspend the browser expiry timer and screen analytics while the view is hidden. */
  setVisible = (visible: boolean) => {
    if (this.visible === visible) return
    this.visible = visible
    if (visible) void this.recheckCompletionTools()
    this.visibility()
  }

  private visibility = () => {
    if (!this.visible || document.hidden) this.viewed = null
    this.schedule()
    this.recordView()
  }

  private recordView() {
    if (
      this.analytics &&
      this.active &&
      this.visible &&
      !document.hidden &&
      this.snapshot.loaded &&
      this.viewed !== this.snapshot.screen
    ) {
      this.viewed = this.snapshot.screen
      noteCloudScreenViewed(this.snapshot.screen)
    }
  }

  private publish(patch: Partial<CloudViewSnapshot>) {
    const enteringCompletion =
      patch.screen === "complete" && this.snapshot.screen !== "complete"
    this.snapshot = { ...this.snapshot, ...patch }
    if (enteringCompletion) void this.recheckCompletionTools()
    this.listeners.forEach((listener) => listener())
    this.snapshotListeners.forEach((listener) => listener())
    this.recordView()
    this.schedule()
  }

  private receive(value: CloudSnapshot) {
    if (
      value.identity &&
      this.closingGrant?.accountId === value.identity.id &&
      this.closingGrant.grantId === value.grantId
    )
      return
    this.signOutRecoveryRead?.abort()
    this.revision++
    const binding = cloudFolderSyncBinding(this.snapshot.cloud)
    const sameGrant = binding !== null && matchesGrant(value, binding)
    if (!sameGrant) this.workspaceRead?.abort()
    const previousScreen = this.snapshot.screen
    // A failed setup read returns the default draft even when the grant stays verified.
    if (
      sameGrant &&
      (previousScreen === "complete" ||
        (previousScreen === "folders" && value.setupError && value.draft.screen === "handoff"))
    )
      value = { ...value, draft: { screen: previousScreen } }
    const screen =
      value.status !== "signed_in" || !value.identity
        ? "handoff"
        : value.draft.screen === "handoff"
          ? "identity"
          : value.draft.screen
    this.publish({
      cloud: value,
      screen,
      folderEditorBinding:
        cloudFolderSyncBinding(value) ??
        (value.status === "offline" && value.reconnecting
          ? this.snapshot.folderEditorBinding
          : null),
      loaded: true,
      accountReadFailed: false,
      ...(this.snapshot.accountReadFailed ? { error: null } : {}),
    })
  }

  /** Check browser expiry once while visible. Desktop owns the sign-in deadline. */
  private schedule() {
    clearTimeout(this.timer)
    const { cloud, accountBusy } = this.snapshot
    if (
      this.active &&
      this.visible &&
      !document.hidden &&
      !accountBusy &&
      cloud.authEnabled &&
      (cloud.status === "opening" || cloud.status === "waiting") &&
      cloud.expiresAt
    ) {
      const delay = cloud.expiresAt * 1000 - Date.now() + 100
      if (delay > 0) this.timer = setTimeout(() => void this.load(), delay)
    }
  }

  private receiveLocalTools(
    generation: number,
    localTools: LocalToolsStatus,
    listener: LocalToolsListener | undefined,
  ) {
    if (
      generation === this.generation &&
      localTools.revision >= (this.snapshot.localTools?.revision ?? -1)
    ) {
      if (listener) listener.hasStatus = true
      this.publish({ localTools })
    }
  }

  private async watchLocalTools(generation: number) {
    const listener: LocalToolsListener = { hasStatus: false }
    try {
      listener.stop = await this.port.localTools.watch((status) =>
        this.receiveLocalTools(generation, status, listener),
      )
    } catch {
      // The status read can still succeed without a listener.
      return
    }
    if (generation === this.generation) this.localToolsListener = listener
    else listener.stop()
  }

  /** A read error has no revision and cannot replace an accepted tool status. */
  private async readLocalTools(generation: number) {
    const listener = this.localToolsListener
    let status: LocalToolsStatus
    try {
      status = await this.port.localTools.read()
    } catch {
      return
    }
    this.receiveLocalTools(generation, status, listener)
  }

  /** Attach the listener before the read. Neither operation blocks Cloud setup. */
  private async loadLocalTools(retryWithoutListener = false) {
    if (!this.active || !this.observeTools) return
    if (this.localToolsLoad && (!retryWithoutListener || !this.localToolsLoad.read)) return
    const generation = this.generation
    const load: LocalToolsLoad = {}
    this.localToolsLoad = load
    if (!this.localToolsListener) {
      load.registration = this.watchLocalTools(generation)
      await load.registration
      if (generation !== this.generation) return
    }
    load.read = this.readLocalTools(generation)
    await load.read
    if (this.localToolsLoad === load) this.localToolsLoad = undefined
  }

  /** On completion or focus, retry if no listener confirmed local tool status. */
  private recheckCompletionTools = async () => {
    if (
      !this.active ||
      !this.visible ||
      !this.observeTools ||
      this.snapshot.screen !== "complete" ||
      this.localToolsListener?.hasStatus
    )
      return
    const generation = this.generation
    const onCompletion = () =>
      generation === this.generation && this.snapshot.screen === "complete"
    const load = this.localToolsLoad
    await load?.registration
    if (!onCompletion()) return
    if (this.localToolsListener) await load?.read
    else await this.loadLocalTools(true)
    if (onCompletion() && this.localToolsListener && !this.localToolsListener.hasStatus)
      void this.loadLocalTools()
  }

  /** Attach account events before reading. Only the first read can skip the reconnect delay. */
  load = async (options?: CloudReadOptions) => {
    if (!this.active) return
    const generation = this.generation
    this.accountRead?.abort()
    const read = (this.accountRead = new AbortController())
    const { signal } = read
    const current = () =>
      this.active && generation === this.generation && this.accountRead === read
    const timeout = setTimeout(() => read.abort(accountTimeout), accountReadTimeout)
    this.publish({ accountLoading: true })
    void this.loadLocalTools()
    let revision = this.revision
    let startedDuringAction = this.snapshot.accountBusy
    const acceptsReply = () =>
      revision === this.revision && !startedDuringAction && !this.snapshot.accountBusy
    try {
      if (!this.stop) {
        let attached = false
        const registration = this.port
          .watch((value) => {
            if (
              this.active &&
              generation === this.generation &&
              (attached || (current() && !signal.aborted))
            )
              this.receive(value)
          })
          .then((stop) => {
            if (!current() || signal.aborted) stop()
            else {
              attached = true
              this.stop = stop
            }
          })
        await waitForRead(registration, signal)
      }
      revision = this.revision
      startedDuringAction = this.snapshot.accountBusy
      let retryNow = options?.retryNow === true
      const value = await retryCloudRead(
        () => {
          const request = retryNow ? this.port.read({ retryNow }) : this.port.read()
          retryNow = false
          return waitForRead(request, signal)
        },
        signal,
        (value) => value.status === "signed_in" && !value.destination,
      )
      if (current() && acceptsReply()) this.receive(value)
    } catch {
      if (current() && (!signal.aborted || signal.reason === accountTimeout) && acceptsReply())
        this.publish({
          loaded: true,
          accountReadFailed: true,
          error: "Could not check your sign-in.",
        })
    } finally {
      clearTimeout(timeout)
      if (this.accountRead === read) {
        this.accountRead = undefined
        if (this.active && generation === this.generation)
          this.publish({ accountLoading: false })
      }
    }
  }

  private async run(
    action: Parameters<typeof noteCloudAction>[1] | null,
    task: () => Promise<CloudSnapshot>,
    failureMessage: (error: unknown) => string | null = () =>
      "Antiburn could not complete that action. Try again.",
  ) {
    if (!this.active || this.snapshot.accountBusy) return false
    if (this.analytics && action) noteCloudAction(this.snapshot.screen, action)
    const generation = this.generation
    const current = () => this.active && generation === this.generation
    this.publish({ accountBusy: true, error: null, accountReadFailed: false })
    if (action === "sign_out") {
      const { cloud, folderEditorBinding } = this.snapshot
      this.closingGrant = cloud.identity
        ? { accountId: cloud.identity.id, grantId: cloud.grantId }
        : (folderEditorBinding ?? undefined)
      const { authEnabled } = cloud
      this.receive({ ...emptyCloudSnapshot, authEnabled })
    }
    const revision = ++this.revision
    try {
      const value = await task()
      if (!current()) return false
      const fresh = revision === this.revision
      if (fresh) this.receive(value)
      const consistent = fresh || JSON.stringify(this.snapshot.cloud) === JSON.stringify(value)
      return consistent && value.status !== "credential_failed"
    } catch (error) {
      if (!current()) return false
      if (action === "sign_out" && this.revision === revision) {
        const read = (this.signOutRecoveryRead = new AbortController())
        const timeout = setTimeout(() => read.abort(), accountReadTimeout)
        const account = await waitForRead(this.port.read(), read.signal)
          .catch(() => null)
          .finally(() => {
            clearTimeout(timeout)
            if (this.signOutRecoveryRead === read) this.signOutRecoveryRead = undefined
          })
        if (!current()) return false
        if (this.revision === revision) {
          this.closingGrant = undefined
          this.receive(account ?? { ...this.snapshot.cloud, status: "credential_failed" })
        }
      }
      this.publish({ error: failureMessage(error) })
      return false
    } finally {
      if (current()) {
        this.closingGrant = undefined
        this.publish({ accountBusy: false })
      }
    }
  }

  /** Start browser approval, optionally for an action missing from the active grant. */
  begin = (update?: CloudAccessUpdate) =>
    this.run(update ? null : this.snapshot.cloud.authEnabled ? "sign_in" : "learn_more", () =>
      this.port.begin(update),
    )
  retry = () =>
    this.snapshot.cloud.authEnabled ? this.run("retry", this.port.begin) : this.begin()

  /** Cancel browser approval without changing any saved folders. */
  cancel = () => this.run("cancel", this.port.cancel)
  signOut = () => this.run("sign_out", this.port.signOut)

  /** Open the configured dashboard without sending device proof. */
  openDashboard = () =>
    this.port.openDashboard?.() ?? Promise.reject(new Error("The dashboard is unavailable."))

  /** Report whether onboarding can verify the signed-in workspace. */
  canContinueToFolders = (value: CloudViewSnapshot) =>
    value.screen === "identity" && cloudFolderSyncBinding(value.cloud) !== null

  /** Check the eligible workspace list before persisting entry to the folder editor. */
  continueToFolders = async () => {
    if (this.snapshot.screen !== "identity") return
    const binding = cloudFolderSyncBinding(this.snapshot.cloud)
    if (!binding) return
    const { accountId, destinationId, grantId, grantExpiresAt } = binding
    const destination = { accountId, destinationId }
    const grant = { grantId, grantExpiresAt }
    await this.run(
      "continue",
      async () => {
        const read = (this.workspaceRead = new AbortController())
        const timeout = setTimeout(() => read.abort(), accountReadTimeout)
        const workspaces = await waitForRead(
          this.port.workspaces(destination),
          read.signal,
        ).finally(() => {
          clearTimeout(timeout)
          if (this.workspaceRead === read) this.workspaceRead = undefined
        })
        if (
          !this.active ||
          !matchesGrant(this.snapshot.cloud, binding) ||
          !workspaces?.some(({ id, kind }) => id === destinationId && kind === "personal")
        )
          throw new Error("Could not verify Cloud workspaces.")
        const saved = await this.port.save({ screen: "folders" }, destination, grant)
        if (saved.draft.screen !== "folders" || !matchesGrant(saved, binding))
          throw new Error("Could not confirm the saved folder step.")
        return saved
      },
      (error) =>
        this.snapshot.cloud.status === "reauth_required"
          ? null
          : (cloudReadScopeMessage(error) ?? "Could not open folder setup. Try again."),
    )
  }

  /** Return to identity. A failed screen write lets the caller leave Cloud setup. */
  goBackToIdentity = async () => {
    if (this.snapshot.screen !== "folders" || this.snapshot.accountBusy) return true
    const binding = cloudFolderSyncBinding(this.snapshot.cloud)
    if (binding) {
      const { accountId, destinationId, grantId, grantExpiresAt } = binding
      await this.run("back", () =>
        this.port.save(
          { screen: "identity" },
          { accountId, destinationId },
          { grantId, grantExpiresAt },
        ),
      )
    } else if (this.analytics) noteCloudAction("folders", "back")
    return this.snapshot.screen !== "folders"
  }
}

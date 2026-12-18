import {
  useCallback,
  useMemo,
  useRef,
  useSyncExternalStore,
  type CSSProperties,
  type ReactNode,
  type Ref,
} from "react"
import { ArrowUp, ArrowUpRight, Check, Plus } from "lucide-react"
import appIcon from "../assets/app-icon.png"
import { CloudAccountAvatar } from "../components/CloudAccountAvatar"
import type { CloudPort } from "../lib/cloud"
import { cloudFolderSyncBinding, folderSyncUploadScope } from "../lib/cloudFolderSync"
import { noteCloudAction } from "../lib/onboardingAnalytics"
import { CloudAccountCheckButton } from "./CloudAccountCheckButton"
import {
  CloudSession,
  cloudAnalyticsNotice,
  cloudGithubSignInLabel,
  cloudOfflineTitle,
  cloudStatusMessage,
} from "./CloudSession"
import { CloudFolderSyncHost } from "./CloudFolderSyncHost"
import { CloudOnboardingLocalTools } from "./CloudOnboardingLocalTools"
import "./onboarding.css"
import "./cloud.css"

/** Optional Cloud setup. Account or capture failures still permit local completion. */
export interface CloudOnboardingProps {
  /** Leave Cloud setup. Desktop navigation owns cleanup of pending browser sign-in. */
  onBack: () => void
  onComplete: () => void
  /** Open CLI settings on request. Read-only previews omit this action. */
  onOpenSettings?: (pane: "cli") => Promise<void>
  busy?: boolean
  error?: string | null | undefined
  visible?: boolean
  port?: CloudPort
  analytics?: boolean
  session?: CloudSession
}

const focusHeading = (node: HTMLHeadingElement | null) => node?.focus()

function CloudHandoff({
  authEnabled,
  offlineTitle,
  headingRef,
  children,
}: {
  authEnabled: boolean
  offlineTitle: string | null
  headingRef: Ref<HTMLHeadingElement>
  children: ReactNode
}) {
  return (
    <section className="cloud-setup" aria-label="Account connection">
      <div className="cloud-connection">
        <img className="cloud-app-icon" src={appIcon} alt="" />
        <h1 className="type-onboarding-title" tabIndex={-1} ref={headingRef}>
          {offlineTitle ?? (authEnabled ? "Sign in to Antiburn" : "Sign-in is unavailable")}
        </h1>
        <p className="type-onboarding-body text-onboarding-muted">
          {offlineTitle
            ? "Go back to use Antiburn locally."
            : authEnabled
              ? "Sign in with GitHub and approve this device in your browser. Signing in does not start session uploads."
              : "You can use Antiburn locally without uploading sessions."}
        </p>
        {authEnabled && !offlineTitle && (
          <p className="type-onboarding-body text-onboarding-muted">{cloudAnalyticsNotice}</p>
        )}
        {children}
      </div>
    </section>
  )
}

function CloudCompletion() {
  return (
    <>
      <section
        className="onboarding-stage cloud-ready-stage"
        aria-label="Example session questions"
      >
        <ul className="cloud-ready-questions">
          {[
            "Where did I spend the most tokens this week?",
            "Which sessions cost the most, and why?",
          ].map((question, index) => (
            <li
              key={question}
              style={
                {
                  "--cloud-question-start": `var(--cloud-question-${index + 1}-start)`,
                } as CSSProperties
              }
            >
              <p className="type-onboarding-body" aria-label={question}>
                <span aria-hidden>
                  {Array.from(question).map((character, position) => (
                    <span
                      key={position}
                      className="cloud-prompt-character"
                      style={{ "--cloud-character-index": position } as CSSProperties}
                    >
                      {character}
                    </span>
                  ))}
                </span>
              </p>
              <div aria-hidden>
                <Plus size={20} />
                <span>
                  <ArrowUp size={20} />
                </span>
              </div>
            </li>
          ))}
        </ul>
      </section>
      <section className="onboarding-copy cloud-ready-copy">
        <h1 className="type-onboarding-title" tabIndex={-1} ref={focusHeading}>
          Your folder choices are saved
        </h1>
        <p className="type-onboarding-body">
          Manage your folders and check sync status in Settings &gt; Sessions.
        </p>
      </section>
    </>
  )
}

/** Keep folder choices through Back and a temporary disconnect for the same grant. */
export function CloudOnboarding({
  onBack,
  onComplete,
  onOpenSettings,
  busy = false,
  error,
  visible = true,
  port,
  analytics = true,
  session: sharedSession,
}: CloudOnboardingProps) {
  const documentVisible = useSyncExternalStore(
    subscribeVisibility,
    () => !document.hidden,
    () => true,
  )
  const session = useMemo(
    () => sharedSession ?? new CloudSession(port, { analytics }),
    [sharedSession, port, analytics],
  )
  const value = useSyncExternalStore(
    session.subscribe,
    session.getSnapshot,
    session.getSnapshot,
  )
  const { cloud, screen, folderEditorBinding } = value
  const accountHeading = useRef<HTMLHeadingElement>(null)
  const attachAccountHeading = useCallback((node: HTMLHeadingElement | null) => {
    accountHeading.current = node
    focusHeading(node)
  }, [])
  const showFolders = screen === "folders"
  const complete = screen === "complete"
  const signInUnavailable =
    screen === "handoff" && value.loaded && !value.accountReadFailed && !cloud.authEnabled
  const binding = cloudFolderSyncBinding(cloud)
  const folderSync = session.folderSyncPort
  const disabled = busy || value.accountBusy
  const canContinue = session.canContinueToFolders(value)
  const accessUpdateWaiting = cloud.accessUpdate === "waiting"
  const waiting =
    !accessUpdateWaiting && cloud.authEnabled && ["waiting", "opening"].includes(cloud.status)
  const checkingSignIn = cloud.authEnabled && cloud.status === "returned"
  const offline = cloud.status === "offline"
  const signInFailed =
    value.loaded &&
    ["expired", "browser_failed", "rejected", "invalid_response", "credential_failed"].includes(
      cloud.status,
    )
  const footerError = error ?? (!complete ? value.error : null)

  function finish() {
    if (busy || (!complete && value.accountBusy)) return
    if (analytics) noteCloudAction(screen, "done")
    onComplete()
  }

  async function back() {
    if (disabled || complete) return
    if (showFolders) {
      if (await session.goBackToIdentity()) return
    } else if (analytics) noteCloudAction(screen, "back")
    onBack()
  }

  return (
    <div className="contents" ref={() => session.setVisible(visible)}>
      {folderEditorBinding && folderSync && (
        <CloudFolderSyncHost
          key={JSON.stringify(folderEditorBinding)}
          port={folderSync}
          binding={folderEditorBinding}
          active={visible && showFolders && binding !== null}
          onBack={() => void back()}
          onStart={() => {
            if (analytics) noteCloudAction("folders", "start_sync")
          }}
          onStarted={() => {
            if (binding) session.completeFolderSync(binding)
          }}
        />
      )}
      {(!showFolders || !binding || !folderSync) && (
        <main
          data-paused={!visible || !documentVisible}
          data-auth-enabled={cloud.authEnabled}
          className={`onboarding-shell cloud-shell cloud-screen-${screen}`}
          aria-label="Antiburn sync setup"
        >
          <div className="onboarding-drag-region" data-tauri-drag-region />
          {screen === "handoff" ? (
            <CloudHandoff
              authEnabled={cloud.authEnabled}
              offlineTitle={offline ? cloudOfflineTitle(cloud.reconnecting) : null}
              headingRef={attachAccountHeading}
            >
              {waiting ? (
                <button
                  className="onboarding-secondary"
                  disabled={disabled}
                  onClick={() => void session.cancel()}
                >
                  Cancel sign-in
                </button>
              ) : !offline &&
                !accessUpdateWaiting &&
                !checkingSignIn &&
                (cloud.authEnabled || signInUnavailable) ? (
                <button
                  className={cloud.authEnabled ? "onboarding-primary" : "onboarding-secondary"}
                  disabled={disabled || !value.loaded}
                  onClick={() =>
                    void (!cloud.authEnabled || ["idle", "signed_out"].includes(cloud.status)
                      ? session.begin()
                      : session.retry())
                  }
                >
                  {cloud.authEnabled ? cloudGithubSignInLabel : "Learn more"}
                  <ArrowUpRight size={16} aria-hidden />
                </button>
              ) : null}
              <p
                className={`cloud-status type-footnote ${signInFailed ? "text-system-red-text" : "text-onboarding-muted"}`}
                role="status"
              >
                {value.loaded
                  ? accessUpdateWaiting
                    ? "Go Back and finish onboarding locally, then open Settings > Sessions to cancel the pending device access update."
                    : cloud.authEnabled || cloud.status === "browser_failed"
                      ? cloudStatusMessage(cloud.status, cloud.reconnecting)
                      : ""
                  : "Checking sign-in availability…"}
              </p>
            </CloudHandoff>
          ) : screen === "identity" ? (
            <section className="cloud-setup">
              <div className="cloud-connection cloud-identity">
                <CloudAccountAvatar variant="onboarding" avatarUrl={cloud.identity?.avatarUrl}>
                  <span className="cloud-verified">
                    <Check size={16} aria-hidden />
                  </span>
                </CloudAccountAvatar>
                <h1 className="type-onboarding-title" tabIndex={-1} ref={attachAccountHeading}>
                  You’re signed in to Antiburn
                </h1>
                {canContinue ? (
                  <p className="type-callout text-onboarding-muted">{folderSyncUploadScope}</p>
                ) : (
                  <p className="type-callout text-onboarding-muted" role="status">
                    Desktop could not verify your Personal workspace. Select Check again.
                  </p>
                )}
                {cloud.setupError && (
                  <p className="type-callout text-system-red-text" role="status">
                    Could not read your saved sync settings. Try continuing to folders again.
                  </p>
                )}
              </div>
            </section>
          ) : showFolders ? (
            <section className="cloud-setup">
              <h1 className="type-onboarding-title" tabIndex={-1} ref={attachAccountHeading}>
                Folder sync setup is unavailable
              </h1>
              <p className="type-onboarding-body text-onboarding-muted">
                Select Check again, or use Back to return to the sync introduction.
              </p>
            </section>
          ) : (
            <CloudCompletion />
          )}
          <footer className="onboarding-footer cloud-footer">
            <div className="flex w-full flex-wrap items-center justify-between gap-3">
              {complete ? (
                <div
                  className="cloud-outcomes"
                  role="group"
                  aria-label="Setup status"
                  aria-live="polite"
                >
                  <CloudOnboardingLocalTools
                    status={value.localTools}
                    onOpenSettings={onOpenSettings}
                  />
                </div>
              ) : (
                <button
                  className="onboarding-secondary"
                  disabled={disabled}
                  onClick={() => void back()}
                >
                  Back
                </button>
              )}
              <div className="onboarding-actions ml-auto flex-wrap">
                {screen === "identity" && value.accountBusy && (
                  <span className="type-footnote" role="status">
                    Checking workspaces…
                  </span>
                )}
                {footerError && (
                  <span className="type-footnote text-system-red-text" role="alert">
                    {footerError}
                  </span>
                )}
                {(offline ||
                  showFolders ||
                  (screen === "identity" && !canContinue) ||
                  value.accountReadFailed) && (
                  <CloudAccountCheckButton
                    session={session}
                    className="onboarding-secondary"
                    disabled={disabled || value.accountLoading}
                    focusAfter={accountHeading}
                  />
                )}
                {(complete || signInUnavailable) && (
                  <button
                    className="onboarding-primary"
                    disabled={complete ? busy : disabled}
                    onClick={finish}
                  >
                    {busy && complete ? "Opening Sessions…" : "Done"}
                  </button>
                )}
                {screen === "identity" && canContinue && (
                  <button
                    className="onboarding-primary aria-disabled:opacity-50"
                    aria-disabled={disabled || undefined}
                    aria-busy={value.accountBusy || undefined}
                    onClick={() => {
                      if (!disabled) void session.continueToFolders()
                    }}
                  >
                    Continue to folders
                  </button>
                )}
              </div>
            </div>
          </footer>
        </main>
      )}
    </div>
  )
}

function subscribeVisibility(listener: () => void) {
  document.addEventListener("visibilitychange", listener)
  return () => document.removeEventListener("visibilitychange", listener)
}

import { ArrowUpRight } from "lucide-react"
import { useRef, useState } from "react"
import { CloudAccountAvatar } from "../../components/CloudAccountAvatar"
import { PushButton } from "../../components/ui/PushButton"
import { cn } from "../../lib/cn"
import { cloudFolderSyncBinding } from "../../lib/cloudFolderSync"
import { CloudAccountCheckButton } from "../../onboarding/CloudAccountCheckButton"
import {
  CloudFolderSyncHost,
  type FolderSyncSettingsAccount,
  type FolderSyncSettingsControls,
} from "../../onboarding/CloudFolderSyncHost"
import {
  cloudAnalyticsNotice,
  cloudGithubSignInLabel,
  cloudOfflineTitle,
  cloudStatusMessage,
  type CloudSession,
  type CloudViewSnapshot,
} from "../../onboarding/CloudSession"
import { DeviceAccessUpdate } from "../../onboarding/DeviceAccessUpdate"
import { SettingsRow, SettingsSectionGroup, SettingsToggleRow } from "./SettingsSearchRows"

function CloudDashboardShortcut({ open }: { open: () => Promise<void> }) {
  const [opening, setOpening] = useState(false)
  const [failed, setFailed] = useState(false)
  return (
    <>
      <button
        type="button"
        className="inline-flex items-center gap-1 rounded-control border-0 bg-transparent p-0 underline underline-offset-2 hover:text-label aria-disabled:opacity-50"
        aria-disabled={opening || undefined}
        onClick={() => {
          if (opening) return
          setOpening(true)
          setFailed(false)
          void open()
            .catch(() => setFailed(true))
            .finally(() => setOpening(false))
        }}
      >
        Open dashboard <ArrowUpRight size={13} aria-hidden />
      </button>
      {failed && (
        <p className="basis-full text-system-red-text" role="alert">
          Could not open the dashboard. Try again.
        </p>
      )}
    </>
  )
}

function CloudAccountActions({
  busy,
  refresh,
  signOut,
}: {
  busy: boolean
  refresh: (() => Promise<void>) | undefined
  signOut: () => Promise<unknown>
}) {
  const refreshing = useRef(false)
  const [pending, setPending] = useState(false)
  const [failed, setFailed] = useState(false)

  async function refreshWorkspaces() {
    if (busy || refreshing.current || !refresh) return
    refreshing.current = true
    setPending(true)
    setFailed(false)
    try {
      await refresh()
    } catch {
      setFailed(true)
    } finally {
      refreshing.current = false
      setPending(false)
    }
  }

  return (
    <div className="flex max-w-full flex-wrap items-center gap-2">
      {refresh && (
        <button
          className="ui-push-button aria-disabled:opacity-50"
          type="button"
          aria-busy={pending || undefined}
          aria-disabled={pending || busy || undefined}
          onClick={() => void refreshWorkspaces()}
        >
          Refresh workspaces
        </button>
      )}
      <PushButton disabled={busy} onClick={() => void signOut()}>
        Sign out
      </PushButton>
      {failed && (
        <p className="basis-full type-footnote text-system-red-text" role="alert">
          Could not refresh workspaces. Try again.
        </p>
      )}
    </div>
  )
}

function CloudFolderPauseControl({
  status,
  targetPending,
  saving,
  pause,
  statusLine,
  setupAction,
}: FolderSyncSettingsControls) {
  if (!status)
    return (
      <SettingsRow
        searchId="cloudUpload"
        data-settings-target-pending={targetPending || undefined}
        className="border-t border-separator"
        trailing={setupAction}
      >
        {statusLine}
      </SettingsRow>
    )
  return (
    <SettingsToggleRow
      searchId="cloudUpload"
      className="folder-sync-upload border-t border-separator"
      checked={!status.paused}
      aria-busy={saving || undefined}
      onChange={(enabled) => pause(!enabled)}
    >
      {statusLine}
    </SettingsToggleRow>
  )
}

/** Show account recovery and the folder editor in Settings > Sessions. */
export function CloudAccount({
  session,
  value,
}: {
  session: CloudSession
  value: CloudViewSnapshot
}) {
  const { cloud, folderEditorBinding, accountBusy, accountLoading, accountReadFailed } = value
  const binding = cloudFolderSyncBinding(cloud)
  const folderSync = session.folderSyncPort
  const accessUpdateWaiting = cloud.accessUpdate === "waiting"
  const waitingForBrowser = ["opening", "waiting"].includes(cloud.status)
  const checkingSignIn = cloud.status === "returned"
  const readFailed = accountReadFailed && !waitingForBrowser
  const signedIn = cloud.status === "signed_in"
  const offline = cloud.status === "offline"
  const checkingAccount = accountLoading && !cloud.identity && !waitingForBrowser && !offline
  const reauth =
    cloud.authEnabled &&
    cloud.status === "reauth_required" &&
    !accessUpdateWaiting &&
    !readFailed &&
    !checkingAccount
  const accountHeadline = useRef<HTMLParagraphElement>(null)
  const needsSignOut =
    !!cloud.identity ||
    !!cloud.reconnecting ||
    ["reauth_required", "credential_failed"].includes(cloud.status)
  const accountMessage = readFailed
    ? "Could not check sign-in."
    : (value.error ??
      (reauth
        ? "Session uploads are paused. Sign in with GitHub to reconnect."
        : waitingForBrowser
          ? cloudStatusMessage("waiting")
          : !["idle", "signed_in", "signed_out"].includes(cloud.status)
            ? cloudStatusMessage(cloud.status, cloud.reconnecting)
            : null))

  if (!value.loaded)
    return (
      <div role="status" aria-busy="true" className="flex items-center gap-3 px-4 py-3">
        <span className="sr-only">Loading sync settings</span>
        <span className="h-10 w-10 rounded-full bg-surface-secondary" aria-hidden />
        <span className="h-4 w-32 rounded-control bg-surface-secondary" aria-hidden />
      </div>
    )

  const showSignIn =
    !checkingAccount &&
    cloud.authEnabled &&
    !readFailed &&
    !offline &&
    !cloud.identity &&
    !accessUpdateWaiting &&
    !checkingSignIn

  const renderAccount = (workspaces?: FolderSyncSettingsAccount) => (
    <>
      <div className="flex flex-wrap items-start justify-between gap-3 px-4 py-3">
        {cloud.identity && (
          <CloudAccountAvatar variant="settings" avatarUrl={cloud.identity.avatarUrl} />
        )}
        <div className="min-w-0 flex-1">
          <p
            className="type-headline text-label wrap-anywhere"
            role={checkingAccount ? "status" : undefined}
            ref={accountHeadline}
            tabIndex={-1}
          >
            {checkingAccount
              ? "Checking sign-in…"
              : reauth
                ? "Sign in again to Antiburn"
                : offline
                  ? cloudOfflineTitle(cloud.reconnecting)
                  : cloud.identity
                    ? `Signed in as ${cloud.identity.login}`
                    : readFailed
                      ? "Antiburn account"
                      : cloud.authEnabled
                        ? "Not signed in"
                        : "Sign-in is unavailable"}
          </p>
          {showSignIn && (
            <p className="type-footnote text-label-secondary">{cloudAnalyticsNotice}</p>
          )}
          {workspaces?.workspaceCount != null && (
            <p className="type-footnote text-label-secondary" aria-live="polite">
              {new Intl.NumberFormat().format(workspaces.workspaceCount)}{" "}
              {workspaces.workspaceCount === 1 ? "workspace" : "workspaces"}
            </p>
          )}
          {signedIn && cloud.identity && cloud.dashboardAvailable && (
            <div className="mt-1 flex flex-wrap items-center gap-x-3 type-footnote text-label-secondary">
              <CloudDashboardShortcut key={cloud.identity.id} open={session.openDashboard} />
            </div>
          )}
          {accountMessage && (
            <p
              className={`type-footnote ${value.error ? "text-system-red-text" : "text-label-secondary"}`}
              role={value.error ? "alert" : "status"}
            >
              {accountMessage}
            </p>
          )}
        </div>
        {(readFailed || checkingAccount || offline) && (
          <CloudAccountCheckButton
            session={session}
            className="ui-push-button shrink-0 whitespace-nowrap"
            disabled={accountLoading || accountBusy}
            focusAfter={accountHeadline}
          />
        )}
        {!checkingAccount && !readFailed && !offline && !cloud.authEnabled && !needsSignOut && (
          <button
            className="inline-flex min-h-10 shrink-0 items-center gap-1 rounded-control type-callout text-label-secondary hover:text-label disabled:opacity-50"
            disabled={accountBusy}
            onClick={() => void session.begin()}
          >
            Learn more <ArrowUpRight size={13} aria-hidden />
          </button>
        )}
        {showSignIn && (
          <button
            className={cn(
              "ui-push-button shrink-0 aria-disabled:opacity-50",
              reauth && "border-transparent bg-accent-fill text-white hover:bg-accent-hover",
            )}
            aria-disabled={accountBusy || undefined}
            onClick={() => {
              if (accountBusy) return
              void (waitingForBrowser ? session.cancel() : session.begin())
            }}
          >
            {waitingForBrowser ? "Cancel sign-in" : cloudGithubSignInLabel}
          </button>
        )}
        {needsSignOut && (
          <CloudAccountActions
            key={JSON.stringify(binding)}
            busy={accountBusy}
            refresh={workspaces?.refresh}
            signOut={session.signOut}
          />
        )}
      </div>
      {(signedIn || accessUpdateWaiting) && (workspaces?.showDeviceRecovery ?? true) && (
        <DeviceAccessUpdate
          value={cloud}
          busy={accountBusy}
          update={session.begin}
          cancel={session.cancel}
        />
      )}
    </>
  )
  return (
    <>
      {(!binding || !folderSync) && (
        <>
          {signedIn ? (
            renderAccount()
          ) : (
            <SettingsSectionGroup searchId="cloudUpload" hideTitle>
              {renderAccount()}
            </SettingsSectionGroup>
          )}
          <SettingsRow
            searchId="cloudFolders"
            className="border-t border-separator"
            description={
              signedIn
                ? accountLoading
                  ? "Checking workspace access…"
                  : binding
                    ? "Folder sync setup is unavailable."
                    : "Could not verify your workspaces."
                : offline && cloud.reconnecting
                  ? "Folder settings will return when Antiburn reconnects."
                  : offline || reauth
                    ? "Folder sync is unavailable."
                    : cloud.authEnabled
                      ? "Sign in to choose folders to sync."
                      : "Uploads are unavailable on this device."
            }
          >
            {signedIn && !readFailed && (
              <CloudAccountCheckButton
                session={session}
                className="ui-push-button whitespace-nowrap"
                disabled={accountLoading || accountBusy}
                focusAfter={accountHeadline}
              />
            )}
          </SettingsRow>
        </>
      )}
      {folderEditorBinding && folderSync && (
        <div hidden={!binding} className={binding ? "contents" : undefined}>
          <CloudFolderSyncHost
            key={JSON.stringify(folderEditorBinding)}
            port={folderSync}
            binding={folderEditorBinding}
            active={binding !== null}
            renderAccount={(workspaces) => (binding ? renderAccount(workspaces) : null)}
            deviceRecovery={
              (accessUpdateWaiting || cloud.accessUpdateAvailable) && (
                <PushButton
                  disabled={accountBusy}
                  onClick={() =>
                    void (accessUpdateWaiting ? session.cancel() : session.begin("required"))
                  }
                >
                  {accessUpdateWaiting ? "Cancel access update" : "Update device access"}
                </PushButton>
              )
            }
            wrapEditor={(editor, loading) => (
              <SettingsRow
                searchId="cloudFolders"
                label={loading === undefined ? <span aria-hidden /> : undefined}
                aria-busy={loading}
                className="border-t border-separator"
              >
                {editor}
              </SettingsRow>
            )}
            settingsControls={CloudFolderPauseControl}
          />
        </div>
      )}
    </>
  )
}

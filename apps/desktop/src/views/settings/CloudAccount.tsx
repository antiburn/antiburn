import { ArrowUpRight } from "lucide-react"
import { useState } from "react"
import { CloudAccountAvatar } from "../../components/CloudAccountAvatar"
import { PushButton } from "../../components/ui/PushButton"
import { cloudFolderSyncBinding } from "../../lib/cloudFolderSync"
import {
  CloudFolderSyncHost,
  type FolderSyncSettingsControls,
} from "../../onboarding/CloudFolderSyncHost"
import {
  cloudGithubSignInLabel,
  cloudStatusMessage,
  type CloudSession,
  type CloudViewSnapshot,
} from "../../onboarding/CloudSession"
import { DeviceAccessUpdate } from "../../onboarding/DeviceAccessUpdate"
import { SettingsRow, SettingsToggleRow } from "./SettingsSearchRows"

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
        Open Cloud dashboard <ArrowUpRight size={13} aria-hidden />
      </button>
      {failed && (
        <p className="basis-full text-system-red-text" role="alert">
          Could not open the Cloud dashboard. Try again.
        </p>
      )}
    </>
  )
}

function CloudFolderPauseControl({ snapshot, saving, pause }: FolderSyncSettingsControls) {
  const checked = snapshot.deviceUploadEnabled
  if (!snapshot.hasApprovals || (!checked && snapshot.availability !== "ready")) return null
  return (
    <SettingsToggleRow
      searchId="cloudUpload"
      checked={checked}
      aria-busy={saving || undefined}
      disabled={saving}
      onChange={(enabled) => pause(!enabled)}
    />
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
  const { cloud, accountBusy, accountLoading, accountReadFailed } = value
  const binding = cloudFolderSyncBinding(cloud)
  const folderSync = session.folderSyncPort
  const accessUpdateWaiting = cloud.accessUpdate === "waiting"
  const waitingForBrowser = ["opening", "waiting"].includes(cloud.status)
  const checkingSignIn = cloud.status === "returned"
  const checkingAccount = accountLoading && !cloud.identity && !waitingForBrowser
  const readFailed = accountReadFailed && !waitingForBrowser
  const signedIn = cloud.status === "signed_in"
  const needsSignOut =
    !!cloud.identity || ["reauth_required", "credential_failed"].includes(cloud.status)
  const accountMessage = readFailed
    ? "Could not check Cloud sign-in."
    : (value.error ??
      (waitingForBrowser
        ? cloudStatusMessage("waiting")
        : !["idle", "signed_in", "signed_out"].includes(cloud.status)
          ? cloudStatusMessage(cloud.status)
          : null))

  if (!value.loaded)
    return (
      <div role="status" aria-busy="true" className="flex items-center gap-3 px-4 py-3">
        <span className="sr-only">Loading Cloud settings</span>
        <span className="h-10 w-10 rounded-full bg-surface-secondary" aria-hidden />
        <span className="h-4 w-32 rounded-control bg-surface-secondary" aria-hidden />
      </div>
    )

  return (
    <>
      <div className="flex items-start justify-between gap-3 px-4 py-3">
        {cloud.identity && (
          <CloudAccountAvatar variant="settings" avatarUrl={cloud.identity.avatarUrl} />
        )}
        <div className="min-w-0 flex-1">
          <p
            className="type-headline text-label wrap-anywhere"
            role={checkingAccount ? "status" : undefined}
          >
            {checkingAccount
              ? "Checking Cloud sign-in…"
              : cloud.identity
                ? `Signed in as ${cloud.identity.login}`
                : readFailed
                  ? "Cloud account"
                  : cloud.authEnabled
                    ? "Not signed in"
                    : "Antiburn Cloud is coming soon"}
          </p>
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
        {(readFailed || checkingAccount) && (
          <PushButton
            className="shrink-0"
            disabled={accountLoading}
            onClick={() => void session.load()}
          >
            Check again
          </PushButton>
        )}
        {!checkingAccount && !readFailed && !cloud.authEnabled && !needsSignOut && (
          <button
            className="inline-flex min-h-10 shrink-0 items-center gap-1 rounded-control type-callout text-label-secondary hover:text-label disabled:opacity-50"
            disabled={accountBusy}
            onClick={() => void session.begin()}
          >
            Learn more <ArrowUpRight size={13} aria-hidden />
          </button>
        )}
        {!checkingAccount &&
          cloud.authEnabled &&
          !readFailed &&
          !cloud.identity &&
          !accessUpdateWaiting &&
          !checkingSignIn && (
            <button
              className="ui-push-button shrink-0 aria-disabled:opacity-50"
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
          <PushButton
            className="shrink-0"
            disabled={accountBusy}
            onClick={() => void session.signOut()}
          >
            Sign out
          </PushButton>
        )}
      </div>
      {(signedIn || accessUpdateWaiting) && (
        <DeviceAccessUpdate
          value={cloud}
          busy={accountBusy}
          update={session.begin}
          cancel={session.cancel}
        />
      )}
      {binding && folderSync ? (
        <CloudFolderSyncHost
          key={JSON.stringify(binding)}
          port={folderSync}
          binding={binding}
          wrapEditor={(editor, loading) => (
            <SettingsRow
              searchId="cloudFolders"
              aria-busy={loading}
              className="border-t border-separator"
            >
              {editor}
            </SettingsRow>
          )}
          settingsControls={CloudFolderPauseControl}
        />
      ) : (
        <SettingsRow
          searchId="cloudFolders"
          className="border-t border-separator"
          description={
            signedIn
              ? accountLoading
                ? "Checking Cloud workspace access…"
                : binding
                  ? "Cloud folder setup is unavailable."
                  : "Could not verify your Cloud workspaces."
              : cloud.authEnabled
                ? "Sign in to manage Cloud folders."
                : "Uploads are unavailable on this device."
          }
        >
          {signedIn && !readFailed && (
            <PushButton disabled={accountLoading} onClick={() => void session.load()}>
              Check again
            </PushButton>
          )}
        </SettingsRow>
      )}
    </>
  )
}

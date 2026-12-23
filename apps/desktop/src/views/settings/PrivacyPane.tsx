import { byteLabel } from "../../lib/presentation/scanStatusCopy"
import { pluralize } from "../../lib/presentation/text"
import { Row } from "../../components/ui/Row"
import { SettingsRow, SettingsToggleRow } from "./SettingsSearchRows"
import { confirm, save } from "@tauri-apps/plugin-dialog"
import { useCallback, useRef, useState, useSyncExternalStore } from "react"
import type { CloudSession } from "../../onboarding/CloudSession"

import { Card } from "../../components/ui/Card"
import { ArrowUpRight } from "lucide-react"
import { Pane } from "../../components/ui/Pane"
import { PushButton } from "../../components/ui/PushButton"
import { SectionGroup } from "../../components/ui/SectionGroup"
import { StatusText } from "../../components/ui/StatusText"
import { exportDiagnostics } from "../../lib/diagnosticsIpc"
import {
  clearLocalIndex,
  openAnalyticsDocumentation,
  openPrivacyGuide,
  revealSource,
  type AppInfo,
} from "../../lib/ipc"
import type { AppSettingsController } from "./useAppSettings"

/** Open a guide in the browser. Only the latest attempt can report a failure. */
function PrivacyLink({ label, open }: { label: string; open: () => Promise<void> }) {
  const [failed, setFailed] = useState(false)
  const latestAttempt = useRef(0)

  async function handleOpen() {
    const attempt = ++latestAttempt.current
    setFailed(false)
    try {
      await open()
    } catch {
      if (attempt === latestAttempt.current) setFailed(true)
    }
  }

  return (
    <span className="inline-flex flex-wrap items-center gap-1">
      <button
        type="button"
        className="type-body inline-flex items-center gap-1 rounded-control border-0 bg-transparent p-0 text-label-secondary underline-offset-2 hover:text-label hover:underline"
        onClick={() => void handleOpen()}
      >
        {label}
        <ArrowUpRight size={13} aria-hidden="true" />
      </button>
      {failed && (
        <span className="type-footnote text-label-secondary" role="status">
          Couldn’t open link.
        </span>
      )}
    </span>
  )
}

/** What the "forget everything" action is currently doing. */
type ClearState =
  | { kind: "idle" }
  | { kind: "clearing" }
  | { kind: "cleared"; sessions: number }
  | { kind: "failed" }

/** What the diagnostics export action is currently doing. */
type DiagnosticsExportState = "idle" | "exporting" | "exported" | "failed"

export type PrivacyPaneProps = AppSettingsController & {
  info: AppInfo | null
  cloudSession: CloudSession
}

/** Show the current account policy without changing the saved signed-out preference. */
export function PrivacyPane({
  settings,
  update,
  loaded,
  info,
  cloudSession,
}: PrivacyPaneProps) {
  const account = useSyncExternalStore(cloudSession.subscribe, cloudSession.getSnapshot)
  const { status, reconnecting, analyticsRequired } = account.cloud
  const required = analyticsRequired === true
  const accountKnown = account.loaded && !account.accountReadFailed
  const policyUnknown = info?.cloudEnabled && !accountKnown
  const showCloudRetention =
    accountKnown &&
    (status === "signed_in" || (status === "offline" && (reconnecting || required)))
  const [clearState, setClearState] = useState<ClearState>({ kind: "idle" })
  const [diagnosticsExportState, setDiagnosticsExportState] =
    useState<DiagnosticsExportState>("idle")
  // Derived from the running build, never from a compile-time guess: a build
  // with no injected endpoint cannot send anything, and this pane's whole job
  // is to not overstate what the application does.
  const analyticsSupported = info?.analyticsSupported ?? false
  const analyticsEnvironmentDisabled = info?.analyticsEnvironmentDisabled ?? false
  const operator = info?.analyticsOperator ?? null

  /**
   * Confirm removal before clearing the index. Keep original transcripts safe
   * and explain which local data a later scan can restore.
   */
  const handleClear = useCallback(async () => {
    const proceed = await confirm(
      "This removes all sessions, analysis, evidence, and scan records saved on this computer. Original transcript files are unchanged. Preferences, scan folders, and repository choices are kept. This also clears provider usage readings and local model check totals. If the original transcripts are available, Antiburn can rediscover sessions active in the last 30 days.",
      { title: "Clear the local index?", kind: "warning", okLabel: "Clear index" },
    )
    if (!proceed) return

    setClearState({ kind: "clearing" })
    try {
      const sessions = await clearLocalIndex()
      setClearState({ kind: "cleared", sessions })
    } catch {
      setClearState({ kind: "failed" })
    }
  }, [])

  async function handleDiagnosticsExport() {
    const proceed = await confirm(
      "The export covers up to 500 recent indexed sessions. It excludes transcript bodies, titles, file paths, working directories, repository names, account identifiers, and analytics identifiers. It does include opaque session ids and derived model, tool, skill, timing, evidence, and error data. Review it before sharing.",
      {
        title: "Export diagnostics?",
        kind: "warning",
        okLabel: "Choose destination…",
      },
    )
    if (!proceed) return

    const destination = await save({
      defaultPath: "antiburn-diagnostics.json",
      filters: [{ name: "JSON", extensions: ["json"] }],
    })
    if (!destination) return

    setDiagnosticsExportState("exporting")
    try {
      await exportDiagnostics(destination)
      setDiagnosticsExportState("exported")
    } catch {
      setDiagnosticsExportState("failed")
    }
  }

  const retryAccount = policyUnknown && account.accountReadFailed && (
    <PushButton
      disabled={account.accountLoading}
      onClick={() => void cloudSession.load({ retryNow: true })}
    >
      Check again
    </PushButton>
  )

  return (
    <Pane
      title="Privacy"
      description={`Sessions are analyzed on this device. ${info?.cloudEnabled ? "Folder sync and model-based" : "Model-based"} checks can send content out.`}
    >
      {analyticsSupported ? (
        <SectionGroup
          title="Analytics"
          trailing={
            <PrivacyLink label="Learn more about analytics" open={openAnalyticsDocumentation} />
          }
        >
          <Card>
            {required && !policyUnknown ? (
              <SettingsRow
                searchId="analytics"
                description="While you’re signed in to Antiburn Cloud, we use analytics to support your account."
              />
            ) : (
              <SettingsToggleRow
                searchId="analytics"
                description={
                  policyUnknown
                    ? account.accountReadFailed
                      ? "Could not check your account."
                      : "Checking sign-in…"
                    : analyticsEnvironmentDisabled
                      ? "Off for this launch because ANTIBURN_ANALYTICS_ENABLED=false. Remove it to use this setting."
                      : loaded && !settings.analyticsEnabled
                        ? "Off. Antiburn collects no new analytics while signed out."
                        : `Share usage data and error categories${operator ? ` with ${operator}` : ""}. This excludes session content.`
                }
                // Gated on `loaded` as well as support. The controller starts from
                // DEFAULT_SETTINGS, where this is on, so an unguarded row would
                // paint "on" for an upgraded install whose stored answer is off —
                // and a click in that window would write the default back as
                // though the reader had chosen it.
                checked={!analyticsEnvironmentDisabled && loaded && settings.analyticsEnabled}
                onChange={(next) => void update({ analyticsEnabled: next })}
                dimmed={!loaded}
                disabled={policyUnknown || analyticsEnvironmentDisabled || !loaded}
              >
                {retryAccount && <div className="mt-2">{retryAccount}</div>}
              </SettingsToggleRow>
            )}
          </Card>
        </SectionGroup>
      ) : null}

      <SectionGroup
        title="Local data"
        trailing={<PrivacyLink label="Learn more about privacy" open={openPrivacyGuide} />}
      >
        <Card>
          {!analyticsSupported && retryAccount && (
            <Row label="Could not check your account." trailing={retryAccount} />
          )}
          <SettingsRow
            searchId="retention"
            trailing={
              <span className="flex flex-wrap justify-end gap-x-4">
                {showCloudRetention && (
                  <StatusText className="font-semibold!">Cloud · Unlimited</StatusText>
                )}
                <StatusText className="font-semibold!">Local · 30 days</StatusText>
              </span>
            }
            description="Local retention starts at each session’s last activity. Original transcripts stay on disk."
          />
          <SettingsRow
            searchId="indexedSessions"
            trailing={
              <span className="type-body tabular-nums text-label-secondary">
                {info
                  ? `${info.indexedSessions} ${pluralize(info.indexedSessions, "session", "sessions")} · ${byteLabel(info.databaseBytes)}`
                  : "—"}
              </span>
            }
          />
          <SettingsRow
            searchId="dataFolder"
            description={info?.dataDir ?? "Unavailable outside the antiburn app."}
            trailing={
              <PushButton
                ariaLabel="Reveal data folder"
                onClick={() => {
                  if (info?.dataDir) void revealSource(info.dataDir)
                }}
                disabled={!info?.dataDir}
              >
                Reveal
              </PushButton>
            }
          />
          <SettingsRow
            searchId="clearIndex"
            description="Remove local records without deleting your agents’ original files."
            trailing={
              <PushButton
                onClick={() => void handleClear()}
                disabled={clearState.kind === "clearing"}
              >
                {clearState.kind === "clearing" ? "Clearing…" : "Clear index…"}
              </PushButton>
            }
          >
            {clearState.kind !== "idle" && clearState.kind !== "clearing" && (
              <div className="mt-1.5" aria-live="polite">
                {clearState.kind === "cleared" ? (
                  <StatusText tone="secondary">
                    {clearState.sessions === 0
                      ? "There was nothing stored to clear."
                      : `Cleared ${clearState.sessions} ${pluralize(
                          clearState.sessions,
                          "session",
                          "sessions",
                        )}. A scan is running to find them again.`}
                  </StatusText>
                ) : (
                  <StatusText tone="secondary">The index could not be cleared.</StatusText>
                )}
              </div>
            )}
          </SettingsRow>

          <SettingsRow
            searchId="diagnostics"
            description="Review it before sharing."
            trailing={
              <PushButton
                onClick={() => void handleDiagnosticsExport()}
                disabled={diagnosticsExportState === "exporting"}
              >
                {diagnosticsExportState === "exporting" ? "Exporting…" : "Export…"}
              </PushButton>
            }
          >
            {diagnosticsExportState === "exported" && (
              <div className="mt-1.5" aria-live="polite">
                <StatusText tone="secondary">Diagnostics exported.</StatusText>
              </div>
            )}
            {diagnosticsExportState === "failed" && (
              <div className="mt-1.5" aria-live="polite">
                <StatusText tone="secondary">The diagnostics could not be exported.</StatusText>
              </div>
            )}
          </SettingsRow>
        </Card>
      </SectionGroup>
    </Pane>
  )
}

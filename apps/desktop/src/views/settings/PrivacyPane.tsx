import { pluralize } from "../../lib/presentation/text"
import { Row } from "../../components/ui/Row"
import { SettingsRow, SettingsToggleRow } from "./SettingsSearchRows"
import { confirm, save } from "@tauri-apps/plugin-dialog"
import { useCallback, useState, useSyncExternalStore } from "react"
import type { CloudSession } from "../../onboarding/CloudSession"

import { Card } from "../../components/ui/Card"
import { Disclosure, DisclosureGroup } from "../../components/ui/Disclosure"
import { Pane } from "../../components/ui/Pane"
import { PushButton } from "../../components/ui/PushButton"
import { SectionGroup } from "../../components/ui/SectionGroup"
import { StatusText } from "../../components/ui/StatusText"
import { exportDiagnostics } from "../../lib/diagnosticsIpc"
import {
  clearLocalIndex,
  openAnalyticsDocumentation,
  openPrivacyPolicy,
  type AppInfo,
} from "../../lib/ipc"
import { SESSION_RETENTION_DESCRIPTION } from "../../lib/presentation/sessionRetentionCopy"
import type { AppSettingsController } from "./useAppSettings"

/**
 * Privacy: what antiburn reads, what it keeps, what leaves the machine, and how
 * to make it forget.
 *
 * Keep analytics controls and account requirements here. Link to the public
 * guide for collection, retention and account-linking details.
 */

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
  const required = account.cloud.analyticsRequired === true
  const policyUnknown = info?.cloudEnabled && (!account.loaded || account.accountReadFailed)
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
      "This removes all sessions, analysis, evidence, and scan records saved on this computer. Original transcript files are unchanged. A later scan can rediscover sessions active in the last 30 days if their transcripts are available.",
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

  return (
    <Pane title="Privacy">
      <div className="space-y-3">
        {/* `px-1` to match `SectionGroup`'s header and `Disclosure`'s label,
            both of which sit at the same inset. Cards indent their own
            contents to 16px; bare prose belongs on the section's line, not
            4px to the left of everything it introduces. */}
        <p className="type-body px-1 text-pretty text-label-secondary">
          antiburn reads the session files your coding agents already keep on this machine and
          keeps its index locally. When you turn on model-based checks in Settings → Checks,
          installed YAML checks can send selected public messages, tool data, response-cycle or
          session facts, and current instruction/skill inventories to the provider selected
          under Model-based checks: Jev, compatible Ollama, Cloudflare, or Custom. The check
          definition selects the inputs, subject to source availability. These inputs and their
          paths can contain private data. Skill inventory inputs contain descriptions, not full
          skill bodies. Selected tool results can still contain file text. Product analytics
          never includes that content.{" "}
          {analyticsSupported
            ? "You can turn off product analytics when signed out."
            : "This build sends no analytics at all."}{" "}
          Each promise opens into the specifics a reader could reasonably want to check.
        </p>
        {/* Disclosures rather than Card rows: this is explanatory prose, and a
            card of five paragraph-length rows read as settings that could not
            be changed. Collapsed by default — the labels are the contract, the
            bodies are the receipts. */}
        <DisclosureGroup>
          <Disclosure label="Sources are read, never written">
            antiburn reads the session files and read-only databases your coding agents already
            keep on this machine. It may copy data into its own local store, but it never
            modifies or deletes the source transcripts.
          </Disclosure>
          <Disclosure label="The session index stays on this machine">
            antiburn may keep session content and derived analysis in its own local store when
            they are needed for visibility or analysis. That can include messages, tool
            activity, file content recorded in a transcript, identities, paths, counts,
            durations, token totals, and cost estimates. Optional model-based checks send
            selected public messages, tool data, response-cycle or session facts, and current
            instruction/skill inventories to your selected connection, subject to source
            availability. These inputs and their paths can leave this machine. Skill inventory
            inputs contain descriptions, not full bodies; selected tool results can still
            contain file text.
          </Disclosure>
          <Disclosure label="Session data stays for 30 days">
            {SESSION_RETENTION_DESCRIPTION} Provider usage readings follow a separate retention
            policy. Clear index removes those readings.
          </Disclosure>
          <Disclosure label="When your work can leave this machine">
            You can use Antiburn locally without an account. Cloud sync can upload sessions from
            folders you approve. Product analytics does not contain session content, a prompt,
            title, file path, repository name, token count, or cost figure. antiburn does make
            requests of its own: it downloads public model prices from models.dev at startup and
            hourly while running; it asks GitHub Releases whether a newer version exists; where
            a source is enabled, it can ask a provider for your current plan limits using the
            credentials your own tools already stored; and it can send product analytics.
            Handing a provider back a credential it issued you is not a disclosure — it already
            has it. Enabling model-based checks in Settings → Checks sends selected public
            messages, tool data, response-cycle or session facts, and current instruction/skill
            inventories to your selected Jev, compatible Ollama, Cloudflare, or Custom
            connection, subject to source availability. A local or remote endpoint determines
            where the request goes. These inputs and their paths can contain private data. Skill
            inventory inputs contain descriptions, not full bodies; selected tool results can
            still contain file text. Provider usage charges can apply. Turning off model-based
            checks keeps saved connections and credentials but stops new checks; remove a
            credential separately in Settings → Checks. That pane shows bounded local token
            totals and estimated spend by model price version, without session identifiers or
            request content. Session deletion keeps these already-incurred totals; Clear index
            below removes them.
          </Disclosure>
          <Disclosure label="Provider plan-limit access is optional">
            Settings &rarr; Usage has a switch, on by default once first-run setup is complete,
            for keeping plan limits current. On, antiburn asks each provider directly for your
            current usage, using the credentials your own coding tools already have — that is
            antiburn acting as you, online with what you already have access to, and it runs
            without asking first because it is your own ordinary traffic, not something that
            needs a separate go-ahead. When a provider cannot be reached directly, antiburn
            falls back to asking your coding tool&rsquo;s own local process the same question,
            over its own protocol. Turn the switch off if you want none of it — no request is
            made, no credential is read, and antiburn shows no plan limits at all.
          </Disclosure>
          <Disclosure label="Exports describe real work">
            An exported session carries derived analysis plus the session&rsquo;s title and the
            paths it ran in — enough to describe what you were doing. antiburn warns before
            every export and asks where to put the file.
          </Disclosure>
        </DisclosureGroup>
      </div>

      {analyticsSupported ? (
        <SectionGroup title="Analytics">
          <Card>
            {required && !policyUnknown ? (
              <SettingsRow
                searchId="analytics"
                description="While you’re signed in to Antiburn Cloud, we use analytics to support your account."
                trailing={
                  <StatusText tone="secondary">On · Required by your Cloud account</StatusText>
                }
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
                {policyUnknown && account.accountReadFailed && (
                  <PushButton
                    disabled={account.accountLoading}
                    onClick={() => void cloudSession.load({ retryNow: true })}
                  >
                    Check again
                  </PushButton>
                )}
              </SettingsToggleRow>
            )}
          </Card>
          <div className="flex gap-2 px-1">
            <PushButton onClick={() => void openAnalyticsDocumentation()}>
              Learn more about analytics
            </PushButton>
            <PushButton onClick={() => void openPrivacyPolicy()}>Privacy policy</PushButton>
          </div>
        </SectionGroup>
      ) : null}

      <SectionGroup title="Local data">
        <Card>
          <SettingsRow
            searchId="clearIndex"
            description="Remove all saved sessions, analysis, evidence, and scan records from this computer. Original transcripts stay on disk. A later scan can rediscover sessions active in the last 30 days if their transcripts are available. Preferences, scan folders, and repository choices are kept."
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
          <Row
            label="Delete a coding agent’s own files"
            // Stated as a non-feature on purpose: "delete" in an app that reads
            // someone else's files is exactly the thing a reader should be able
            // to check, and finding nothing is not an answer.
            description="antiburn cannot do this, by design. Removing a conversation is your agent’s job, in your agent’s own interface. antiburn only ever deletes records it created itself."
          />
        </Card>
      </SectionGroup>

      <SectionGroup title="Diagnostics">
        <Card>
          <SettingsRow
            searchId="diagnostics"
            description="Create a JSON file for up to 500 recent indexed sessions, with derived evidence, processing state, revisions, errors, and aggregate turn signals. It excludes transcript bodies, titles, paths, working directories, repositories, account identifiers, analytics identifiers, and turn content. Model, tool, and skill names and descriptions can still describe real work, so review the file before sharing it."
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

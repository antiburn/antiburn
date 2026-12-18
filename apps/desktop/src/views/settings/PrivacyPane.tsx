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
 * This pane is the long form of a promise the rest of the app only has room to
 * gesture at. It is deliberately specific — naming what can be stored, its
 * retention, and exactly what goes online and why — because
 * a local-first app's privacy page is worth nothing if it is written in the
 * same reassuring generalities as everyone else's.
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
            ? "You can turn off product analytics when signed out. While signed in, Antiburn requires analytics and links them to your Cloud account."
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
            credentials your own tools already stored; and it can send the product analytics
            listed below. Handing a provider back a credential it issued you is not a disclosure
            — it already has it. Enabling model-based checks in Settings → Checks sends selected
            public messages, tool data, response-cycle or session facts, and current
            instruction/skill inventories to your selected Jev, compatible Ollama, Cloudflare,
            or Custom connection, subject to source availability. A local or remote endpoint
            determines where the request goes. These inputs and their paths can contain private
            data. Skill inventory inputs contain descriptions, not full bodies; selected tool
            results can still contain file text. Provider usage charges can apply. Turning off
            model-based checks keeps saved connections and credentials but stops new checks;
            remove a credential separately in Settings → Checks. That pane shows bounded local
            token totals and estimated spend by model price version, without session identifiers
            or request content. Session deletion keeps these already-incurred totals; Clear
            index below removes them. The analytics sent to us are listed field by field below,
            and they contain none of that content. This build
            {analyticsSupported
              ? " can send them."
              : " has no analytics endpoint, so it cannot send them at all."}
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
                description={`Antiburn sends analytics linked to your Cloud account${operator ? ` to ${operator}` : ""}. While signed in, you can’t turn off analytics or use ANTIBURN_ANALYTICS_ENABLED=false to stop it.`}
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
                        : `Sends app launches, first-run progress, feature use, error categories, coarse Claude reset status, and hourly bands for antiburn's own resource use${
                            operator ? ` to ${operator}` : ""
                          }. Never prompts, sessions, source code, filenames, or paths.`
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
          <p className="type-body px-1 text-pretty text-label-secondary">
            Signing in links this installation to your Cloud user ID, including events collected
            before sign-in. On upgraded installations, that history can span multiple accounts.
            Antiburn also sends available profile details, even for accounts connected before an
            upgrade. After you sign out, your saved preference and launch setting apply again.
            Antiburn can still send pending linked events and account links with their original
            IDs, but without profile details, even when analytics is off.
          </p>
          {/* The analytics terms sit below the card rather than inside it, which
            is the same shape the Privacy group above uses. A `Disclosure`
            owns its own hairline and its own 4px inset; nesting the group in
            a `Card` lands a second border directly on the card's own. */}
          <DisclosureGroup>
            <Disclosure label="Exactly what is sent">
              {/* Every field, including the plumbing ones. An enumeration that
                  quietly omits the dull fields is worth less than no
                  enumeration, because it reads as complete.
                  `analytics::event::Event` is the source of truth; if a
                  field is added there, it is named here in the same change or
                  the promise below stops being true.

                  The list lets a reader count every field. */}
              <p>
                Unlinked events can use up to thirty-three fields. Linked events also include
                your Cloud user ID. The event schema has thirty-four fields, and these are all
                of them:
              </p>
              {/* `pl-7`, not the `pl-4` this started as. Root font-size here
                  is 13px, so `pl-4` is 13px of padding — less than the disc
                  marker's own 17.5px advance, which left the bullets painting
                  4.5px *left* of the paragraph above and reading as an
                  unindented list. 22.75px clears the marker and indents it. */}
              <ul className="mt-2 list-disc space-y-0.5 pl-7">
                <li>The word &ldquo;desktop&rdquo;.</li>
                <li>A random id for the message, so a retry is not counted twice.</li>
                <li>A random installation id.</li>
                <li>Your Cloud user ID (userId) for events linked to your account.</li>
                <li>A random id for a window of captured analytics events.</li>
                <li>A random id for events from one visible session detail visit.</li>
                <li>
                  Coarse session context, including agent, environment, activity, session kind,
                  entry route, recency range, and combined check badge category.
                </li>
                <li>The event name, such as &ldquo;a scan finished&rdquo;.</li>
                <li>When it happened.</li>
                <li>When it was delivered.</li>
                <li>Your processor architecture.</li>
                <li>A count rounded to a range, when the event has one.</li>
                <li>
                  A short label &mdash; which surface, Settings pane, provider, setting, agent
                  category, navigation direction, sidebar state, search result category, or
                  failure category. Never work content, search text, or a value you entered.
                </li>
                <li>
                  A second such label when an event has two things to tell apart, such as native
                  versus WSL.
                </li>
                <li>
                  Whether a visible state followed a user or automatic exposure, or whether a
                  Burn Check watch started passively or from an action.
                </li>
                <li>A range for Claude&rsquo;s current five-hour usage.</li>
                <li>Whether Claude returned reset data, null, or a malformed value.</li>
                <li>Claude&rsquo;s reset eligibility state.</li>
                <li>An allowlisted reason when Claude says a reset is not eligible.</li>
                <li>Claude&rsquo;s reset-experiment membership state.</li>
                <li>Claude&rsquo;s reset experiment arm: reset, control, or other.</li>
                <li>Claude&rsquo;s reset availability state.</li>
                <li>Claude&rsquo;s weekly reset count rounded to zero, one, or two-plus.</li>
                <li>Whether Claude supplied a next-reset date, never the date itself.</li>
                <li>
                  A learned session-limit factor&rsquo;s plan, mapped to a fixed list &mdash;
                  never the provider&rsquo;s own plan string.
                </li>
                <li>
                  That factor&rsquo;s dollars-per-percent value, reduced to a coarse band.
                </li>
                <li>
                  How far that factor&rsquo;s estimate and the provider&rsquo;s own meter
                  disagree, also reduced to a coarse band.
                </li>
                <li>
                  For one finished usage window, whether a dollars-only estimate landed above or
                  below the provider&rsquo;s own meter, and by how much, reduced to a coarse
                  band.
                </li>
                <li>
                  How much of that window&rsquo;s meter rise no local session could explain,
                  reduced to a coarse band.
                </li>
                <li>
                  Whether a reading covered that window&rsquo;s own end, or only an older one
                  existed, or none did.
                </li>
                <li>
                  An hourly summary of antiburn&rsquo;s own CPU, memory, process I/O, local
                  database size, and database log size. Every value is a fixed range, with a
                  coverage state that distinguishes missing measurements from zero.
                </li>
                <li>
                  Up to 16 unknown transcript record type names, sanitized before they leave
                  this machine &mdash; a rejected name is replaced by a fixed placeholder rather
                  than sent as typed.
                </li>
                <li>The app version.</li>
                <li>Your operating system.</li>
              </ul>
              {/* The complement belongs here rather than in a row of its own.
                  A reader checking the list against their own worry is asking
                  one question, and answering it two accordions apart made them
                  open both to find out. */}
              <p className="mt-2">
                Only a separate account link can include your display name, email address (even
                if unverified), email verification status and time, GitHub username, account
                time zone and prior Desktop approval status. Antiburn sends these details when
                it verifies your sign-in, restores your account or verifies a change. It adds
                them only when sending the link for the current sign-in. It never saves them in
                the analytics queue or adds them to usage events.
              </p>
              <p className="mt-2">
                Analytics never includes your session content, transcripts, prompts, titles,
                file paths, repository or branch names, token counts, costs or credentials.
                Resource ranges can reveal coarse app work intensity and local data volume, but
                not the work itself.
              </p>
            </Disclosure>
            {/* Keep the identifier lifetimes and timestamp limits together. */}
            <Disclosure label="How identifiers link events">
              <p>
                At sign-in, Antiburn sends your Cloud user ID with the desktop platform,
                installation ID and analytics-session ID. Signing out or changing accounts
                starts new random IDs for future events.
              </p>
              <p className="mt-2">
                The <strong className="font-medium text-label">installation id</strong> is kept
                across restarts and upgrades without scheduled replacement. Since every event
                also carries a time, they do show roughly when analytics events were captured
                and can group this installation&rsquo;s activity over months or years &mdash;
                never what you were working on. Switching analytics off while signed out deletes
                the current installation ID and pending unlinked events. It does not remove
                events already linked to an account.
              </p>
              <p className="mt-2">
                The <strong className="font-medium text-label">analytics-session id</strong> is
                required by the receiving server. Its generator exists only in memory, but each
                event waiting to be sent keeps a copy on disk. Newly captured events get a new
                id after 30 minutes without a user-oriented analytics event, when antiburn
                restarts, or when a new installation id is created. Background events do not
                extend that timeout. A background-only session has no inactivity timeout; its id
                changes with the first user-oriented event or another reset. One app run can
                have more than one id, so it does not measure a visit or time spent.
              </p>
            </Disclosure>
            <Disclosure label="How the starting default works">
              <p>
                Official release builds start with analytics on. Source builds do not include
                the analytics client unless the builder selects its Cargo feature and configures
                an endpoint and operator name.
              </p>
              <p className="mt-2">
                Set <code>ANTIBURN_ANALYTICS_ENABLED=false</code> in the app&rsquo;s launch
                environment to override this switch while signed out. Neither setting turns off
                analytics while signed in.
              </p>
            </Disclosure>
            {/* Deliberately not claimed by the app. Retention and IP handling
                belong to whoever operates the endpoint, and a promise this
                binary cannot keep is the exact drift the deviations register
                exists to catch — so point at the party who can make it. */}
            <Disclosure label="What happens after it arrives">
              The first-party endpoint stores the request IP address and user-agent with the raw
              event. Raw events are retained until the operator deletes them. The privacy policy
              explains this processing in full.
            </Disclosure>
          </DisclosureGroup>
          <div className="flex gap-2 px-1">
            <PushButton onClick={() => void openAnalyticsDocumentation()}>
              Analytics documentation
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

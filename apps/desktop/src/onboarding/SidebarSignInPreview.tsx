import { ChevronRight, MessagesSquare } from "lucide-react"
import { useRef, useState, useSyncExternalStore } from "react"
import { PushButton } from "../components/ui/PushButton"
import { SidebarNav } from "../components/ui/SidebarNav"
import { emptyCloudSnapshot, type CloudSnapshot, type CloudStatus } from "../lib/cloud"
import { SidebarSettings } from "../views/main-window/SidebarSignIn"
import {
  SidebarSignInSession,
  type SidebarSignInState,
} from "../views/main-window/SidebarSignInSession"
import { CloudAccount } from "../views/settings/CloudAccount"
import { CloudSession, cloudSettingsSessionOptions } from "./CloudSession"
import { createCloudDevPort } from "./cloudDevPort"

const outcomes = [
  ["reauth_required", "Sign in required"],
  ["signed_in", "Success"],
  ["waiting", "Wait for approval"],
  ["browser_failed", "Browser failure"],
  ["expired", "Expired link"],
  ["rejected", "Rejected"],
  ["invalid_response", "Invalid response"],
  ["credential_failed", "Credential failure"],
  ["offline", "Automatic reconnect"],
  ["signed_out", "Signed out"],
] as const

type Outcome = (typeof outcomes)[number][0]

type ProgressSnapshot = { state: SidebarSignInState; status: CloudStatus }

const stageLabels: Partial<Record<CloudStatus, string>> = {
  reauth_required: "Ready",
  opening: "Opening",
  waiting: "Awaiting approval",
  returned: "Checking",
  signed_in: "Signed in",
  cancelled: "Cancelled",
  offline: "Reconnecting",
}

function progressSteps({ state, status }: ProgressSnapshot, outcome: Outcome) {
  const label = (status: CloudStatus) =>
    stageLabels[status] ?? outcomes.find(([value]) => value === status)?.[1] ?? status
  const start = ["Ready", "Opening"]
  const approval = [...start, "Awaiting approval"]
  if (state === "cancelling" || status === "cancelled")
    return {
      steps: [...approval, "Cancelling", "Cancelled"],
      current: state === "cancelling" ? "Cancelling" : "Cancelled",
    }
  if (outcome === "offline" && (status === "offline" || status === "signed_in"))
    return {
      steps: ["Reconnecting", "Reconnected"],
      current: status === "offline" ? "Reconnecting" : "Reconnected",
    }
  if (status === "signed_out") return { steps: ["Signed out"], current: "Signed out" }
  const current = status === "signed_in" && !state ? "Cleared" : label(status)
  if (outcome === "browser_failed") return { steps: [...start, label(outcome)], current }
  if (outcome === "waiting") return { steps: approval, current }
  const end =
    outcome === "reauth_required" || outcome === "signed_in"
      ? ["Signed in", "Cleared"]
      : [label(outcome)]
  return { steps: [...approval, "Checking", ...end], current }
}

function SignInProgress({
  snapshot,
  outcome,
  fromStart,
}: {
  snapshot: ProgressSnapshot
  outcome: Outcome
  fromStart: boolean
}) {
  const { steps, current } = progressSteps(snapshot, outcome)
  const { state } = snapshot
  return (
    <div className="mt-5">
      <h2 className="mb-2 type-headline">Sign-in progress</h2>
      <ol
        aria-label="Sign-in progress"
        className="flex flex-wrap items-center gap-y-1 type-footnote text-label-secondary"
      >
        {steps.map((step, i) => (
          <li
            key={step}
            aria-current={step === current ? "step" : undefined}
            className="flex items-center"
          >
            {i > 0 && <ChevronRight size={12} aria-hidden className="text-label-tertiary" />}
            <span
              className={
                step === current
                  ? "rounded-control bg-accent-fill px-2 py-1 font-semibold! text-white"
                  : "px-2 py-1"
              }
            >
              {step}
            </span>
          </li>
        ))}
      </ol>
      <p role="status" className="mt-2 type-body text-label-secondary">
        <span className="sr-only">{current}. </span>
        {state === "required"
          ? "Choose Sign in beside Settings, or tab to it and press Enter."
          : state === "waiting"
            ? "Choose Cancel sign-in beside Settings to stop waiting."
            : state === "confirmed" && !fromStart && outcome === "signed_in"
              ? "Choose Test from start to see the confirmation disappear after 1.5 seconds."
              : current === "Cleared"
                ? "Sign-in complete. Choose Reset to try again."
                : null}
      </p>
    </div>
  )
}

function account(status: CloudStatus): CloudSnapshot {
  return {
    ...emptyCloudSnapshot,
    authEnabled: true,
    status,
    reconnecting: status === "offline",
    identity: status === "signed_in" ? { id: "cloud-dev-account", login: "example" } : null,
  }
}

/** Drive the production sidebar with local replies. The preview has no desktop account commands. */
function simulate(outcome: Outcome, fromStart: boolean) {
  const initial = fromStart ? "reauth_required" : outcome
  const result = outcome === "reauth_required" ? "signed_in" : outcome
  let snapshot: ProgressSnapshot = {
    state: initial === "signed_in" ? "confirmed" : null,
    status: initial,
  }
  let current = account(initial)
  let timer: ReturnType<typeof setTimeout> | undefined
  const listeners = new Set<() => void>()
  const accountListeners = new Set<(value: CloudSnapshot) => void>()
  function publish(status: CloudStatus) {
    current = account(status)
    if (initial === "signed_in" && snapshot.state === "confirmed") setState(null)
    session.receive(current)
    setState(snapshot.state)
    accountListeners.forEach((listener) => listener(current))
    return current
  }
  function advance() {
    if (current.status === "opening") {
      if (outcome === "browser_failed") return publish("browser_failed")
      publish("waiting")
      if (outcome !== "waiting") timer = setTimeout(advance, 3200)
    } else if (current.status === "waiting") {
      publish("returned")
      timer = setTimeout(advance, 1800)
    } else publish(result)
  }
  const port = createCloudDevPort("sidebar-sign-in")
  delete port.folderSync
  port.read = async () => current
  port.watch = async (listener) => {
    accountListeners.add(listener)
    return () => accountListeners.delete(listener)
  }
  port.begin = async () => {
    clearTimeout(timer)
    if (initial === "waiting" && current.status === "waiting") return publish("waiting")
    timer = setTimeout(advance, 1000)
    return publish("opening")
  }
  port.cancel = async () => {
    clearTimeout(timer)
    await new Promise<void>((resolve) => {
      timer = setTimeout(resolve, 800)
    })
    return publish("cancelled")
  }
  port.signOut = async () => {
    clearTimeout(timer)
    return publish("signed_out")
  }
  function setState(value: SidebarSignInState) {
    if (value === snapshot.state && current.status === snapshot.status) return
    snapshot = { state: value, status: current.status }
    listeners.forEach((listener) => listener())
  }
  const session = new SidebarSignInSession(port, setState)
  return {
    session,
    settings: new CloudSession(port, cloudSettingsSessionOptions),
    getSnapshot: () => snapshot,
    subscribe(listener: () => void) {
      listeners.add(listener)
      if (listeners.size === 1) {
        if (initial === "waiting") {
          session.receive(account("reauth_required"))
          void session.beginSignIn(() => {})
        } else session.receive(current)
        if (initial === "offline") timer = setTimeout(() => publish("signed_in"), 4000)
      }
      return () => {
        listeners.delete(listener)
        if (!listeners.size) {
          clearTimeout(timer)
          session.dispose()
        }
      }
    },
  }
}

function Recovery({ session }: { session: CloudSession }) {
  const value = useSyncExternalStore(
    session.subscribe,
    session.getSnapshot,
    session.getSnapshot,
  )
  return (
    <div className="mt-6">
      <h2 className="mb-2 type-headline">Settings → Sessions</h2>
      <CloudAccount session={session} value={value} />
    </div>
  )
}

function Preview({ outcome, fromStart }: { outcome: Outcome; fromStart: boolean }) {
  const [simulation] = useState(() => simulate(outcome, fromStart))
  const [recovery, setRecovery] = useState(
    !fromStart && !["reauth_required", "waiting", "signed_in"].includes(outcome),
  )
  const settingsRef = useRef<HTMLButtonElement>(null)
  const snapshot = useSyncExternalStore(simulation.subscribe, simulation.getSnapshot)
  return (
    <>
      <div className="main-window-navigation">
        <SidebarNav
          className="main-window-sidebar min-h-0 flex-1"
          ariaLabel="Simulated main sections"
          items={[{ id: "sessions", label: "Sessions", icon: MessagesSquare }]}
          value="sessions"
          onChange={() => setRecovery(false)}
          footer={
            <SidebarSettings
              settingsRef={settingsRef}
              state={snapshot.state}
              onSettings={() => setRecovery(true)}
              onBegin={() => {
                setRecovery(false)
                void simulation.session.beginSignIn(() => setRecovery(true))
              }}
              onCancel={() => void simulation.session.cancelSignIn()}
            />
          }
        />
      </div>
      <SignInProgress snapshot={snapshot} outcome={outcome} fromStart={fromStart} />
      {recovery && <Recovery session={simulation.settings} />}
    </>
  )
}

export function SidebarSignInPreview() {
  const [outcome, setOutcome] = useState<Outcome>("reauth_required")
  const [fromStart, setFromStart] = useState(false)
  const [revision, setRevision] = useState(0)
  const passive = outcome === "offline" || outcome === "signed_out"
  function select(value: Outcome, start = false) {
    setOutcome(value)
    setFromStart(start)
    setRevision((n) => n + 1)
  }
  return (
    <main className="main-window text-label">
      <div className="main-window-body">
        <div
          id="sessions-panel"
          role="tabpanel"
          aria-labelledby="sessions-tab"
          className="flex-1 overflow-y-auto px-8 pt-14 pb-8"
        >
          <div className="flex items-center justify-between gap-3">
            <h1 className="type-title-1">Sidebar sign-in</h1>
            <div className="flex gap-2">
              {!passive && outcome !== "reauth_required" && (
                <PushButton onClick={() => select(outcome, !fromStart)}>
                  {fromStart ? "Show outcome" : "Test from start"}
                </PushButton>
              )}
              <PushButton onClick={() => select("reauth_required")}>Reset</PushButton>
            </div>
          </div>
          <p className="mt-2 type-body text-label-secondary">
            This simulation uses a sample account. It never opens GitHub or uploads sessions.
          </p>
          <fieldset className="mt-6">
            <legend className="mb-2 type-headline">Preview state</legend>
            <div className="grid grid-cols-2 gap-2">
              {outcomes.map(([value, label]) => (
                <label key={value} className="flex items-center gap-2 type-body">
                  <input
                    type="radio"
                    name="outcome"
                    value={value}
                    checked={value === outcome}
                    onChange={() => select(value)}
                  />
                  {label}
                </label>
              ))}
            </div>
          </fieldset>
          <Preview key={revision} outcome={outcome} fromStart={fromStart} />
        </div>
      </div>
      <div
        data-tauri-drag-region
        className="absolute inset-x-0 top-0 h-[var(--main-window-titlebar-height)]"
      />
    </main>
  )
}

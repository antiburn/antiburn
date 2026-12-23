import { Check, CircleAlert } from "lucide-react"
import { useState, type ReactNode } from "react"
import type { LocalToolsStatus } from "../lib/ipcPayloads"

type OpenSettings = (pane: "agents", control: "cliCommand") => Promise<void>

function CliRepairGuidance({
  onOpenSettings,
  expandDetails,
}: {
  onOpenSettings: OpenSettings | undefined
  expandDetails: boolean
}) {
  const [settingsStatus, setSettingsStatus] = useState<"idle" | "opening" | "failed">("idle")
  const step = expandDetails
    ? "expand Technical details, then choose Repair."
    : "choose Repair."
  if (!onOpenSettings) return <>In Settings → Agents, under CLI, {step}</>

  const openCliSettings = async () => {
    if (settingsStatus === "opening") return
    setSettingsStatus("opening")
    try {
      await onOpenSettings("agents", "cliCommand")
      setSettingsStatus("idle")
    } catch {
      setSettingsStatus("failed")
    }
  }

  return (
    <>
      <button
        type="button"
        aria-disabled={settingsStatus === "opening" || undefined}
        className="min-h-0! p-0! text-onboarding-ink underline underline-offset-2 after:-inset-y-2!"
        onClick={() => void openCliSettings()}
      >
        Open CLI settings
      </button>
      {expandDetails ? ", " : " and "}
      {step}
      {settingsStatus === "failed" && (
        <span className="block">
          Settings didn't open. Choose Done, then open Settings → Agents.
        </span>
      )}
    </>
  )
}

/** Show the last confirmed CLI result. Optional tools do not change installation status. */
export function CloudOnboardingLocalTools({
  status,
  onOpenSettings,
}: {
  status: LocalToolsStatus | null
  onOpenSettings: OpenSettings | undefined
}) {
  const failure = status?.phase === "failed" ? status.reason : null
  const cliMissing = !status?.cliInstalled && failure === "cli_unavailable"
  const testFailed = failure === "cli_test_failed"
  const title = cliMissing
    ? "CLI needs repair"
    : status?.cliInstalled
      ? "CLI installed"
      : "Ready to continue"
  let detail: ReactNode = "You can check the CLI later in Settings."
  if (cliMissing || testFailed) {
    detail = (
      <>
        {testFailed && <span className="text-system-red-text">CLI test failed. </span>}
        <CliRepairGuidance
          onOpenSettings={onOpenSettings}
          expandDetails={testFailed && status?.cliInstalled === true}
        />
      </>
    )
  } else if (status?.cliInstalled) {
    detail = status.skillInstalled ? "Skill installed" : "Antiburn manages updates."
  }

  return (
    <div>
      {cliMissing ? (
        <CircleAlert className="text-system-red-text" size={12} aria-hidden />
      ) : (
        <Check className="cloud-agent-tick" size={12} aria-hidden />
      )}
      <strong className={cliMissing ? "type-headline text-system-red-text" : "type-headline"}>
        {title}
      </strong>
      <span className="type-callout text-onboarding-muted">{detail}</span>
    </div>
  )
}

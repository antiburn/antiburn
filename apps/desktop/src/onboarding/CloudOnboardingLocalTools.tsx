import { Check } from "lucide-react"
import type { LocalToolsStatus, TerminalStatus } from "../lib/ipcPayloads"

function terminalStatus({ availability, command }: TerminalStatus) {
  switch (availability) {
    case "ready":
      return `Terminal command ready: ${command}`
    case "path_missing":
      return "Terminal PATH needs setup."
    case "link_unavailable":
      return "Terminal link unavailable."
    case "link_conflict":
    case "command_shadowed":
      return "Another terminal command is in use."
    case "path_unverified":
      return `Open a new terminal and run command -v ${command}.`
  }
}

/** Show what Desktop checked. A terminal or skill problem does not undo CLI setup. */
export function CloudOnboardingLocalTools({
  status,
  error,
}: {
  status: LocalToolsStatus | null
  error: boolean | undefined
}) {
  const phase = status?.phase ?? "pending"
  const terminal = status?.terminal
  const needsTerminalCheck = !!terminal && terminal.availability !== "ready"
  const ready = !error && phase === "ready" && !needsTerminalCheck
  const attention = !!error || phase === "failed" || needsTerminalCheck
  const title = error
    ? "Local tools status unavailable"
    : {
        ready: needsTerminalCheck ? "Local tools need attention" : "Local tools ready",
        pending: "Setting up local tools",
        unavailable: "Local tools unavailable",
        failed: "Local tools setup failed",
      }[phase]

  let details: string[]
  if (error) {
    details = ["Check Settings → CLI."]
  } else if (phase === "unavailable") {
    details = ["Unavailable for this setup."]
  } else if (!status || phase === "pending") {
    details = ["Checking CLI and skill…"]
  } else {
    const cli = status.cliTested
      ? "CLI installed"
      : status.cliInstalled
        ? "CLI installed but could not start. Try Repair in Settings → CLI."
        : "CLI unavailable. Try Repair in Settings → CLI."
    const skill = status.skillInstalled
      ? "Skill installed"
      : status.cliTested
        ? "Skill not installed. Check Settings → CLI."
        : "Skill setup needs a working CLI."
    details = [cli, skill]
    if (terminal) {
      details.push(terminalStatus(terminal))
      if (
        phase === "ready" &&
        needsTerminalCheck &&
        terminal.availability !== "path_unverified"
      )
        details.push("Check Settings → CLI.")
    }
  }

  return (
    <div>
      {ready ? (
        <Check className="cloud-agent-tick" size={12} aria-hidden />
      ) : (
        <span aria-hidden />
      )}
      <strong className={attention ? "type-headline text-system-red-text" : "type-headline"}>
        {title}
      </strong>
      <span className="flex flex-col type-callout text-onboarding-muted">
        {details.map((detail) => (
          <span key={detail}>{detail}</span>
        ))}
      </span>
    </div>
  )
}

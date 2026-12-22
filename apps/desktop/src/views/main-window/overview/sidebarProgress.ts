import type { SidebarNavItem } from "../../../components/ui/SidebarNav"
import type { MainViewId } from "../../../lib/navigation/mainViews"
import type { AllowanceUsageSummaryPayload } from "../../../lib/providerUsageIpc"
import type { OverviewProgress } from "./overviewProgressStore"

export function sidebarProgress(
  view: MainViewId,
  progress: OverviewProgress,
  allowance: AllowanceUsageSummaryPayload | null,
): Pick<SidebarNavItem, "status" | "statusDescription"> {
  switch (view) {
    case "agents":
      return { status: String(progress.agents.rows.filter((row) => row.sessions > 0).length) }
    case "quota":
      return {
        status: (allowance?.accounts ?? [])
          .flatMap((account) =>
            account.utilization == null
              ? []
              : [`${Math.round(account.utilization.utilizationPercent)}%`],
          )
          .join(" / "),
      }
    case "activity": {
      const { retained, done, gate } = progress.sessions
      if (retained === null) return {}
      const status = retained.toLocaleString()
      const details = [
        `${status} ${retained === 1 ? "session" : "sessions"} ${done ? "in the last 30 days" : "accepted so far"}.`,
      ]
      if (gate?.excluded)
        details.push(`Logs in excluded folders: ${gate.excluded.toLocaleString()}.`)
      if (gate?.childTranscripts)
        details.push(`Child transcripts: ${gate.childTranscripts.toLocaleString()}.`)
      details.push(
        "Sessions can count even outside a Git repository or when the project folder is unreadable.",
      )
      return {
        status,
        statusDescription: details.join(" "),
      }
    }
    case "burnChecks":
      return { status: `${progress.failingCount} to fix` }
    default:
      return {}
  }
}

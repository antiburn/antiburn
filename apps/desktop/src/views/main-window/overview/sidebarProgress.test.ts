import { describe, expect, it } from "vitest"
import type { AllowanceUsageSummaryPayload } from "../../../lib/providerUsageIpc"
import { deriveOverviewProgress, INITIAL_LAST_PASS } from "./overviewProgressStore"
import { sidebarProgress } from "./sidebarProgress"

function progress() {
  return deriveOverviewProgress(
    {
      scanStatus: null,
      checksReport: null,
      deferred: [],
      checksReportCurrent: false,
    },
    INITIAL_LAST_PASS,
  )
}

describe("sidebar summaries", () => {
  it("uses the same account order and rounding as the subscription headlines", () => {
    const allowance = {
      accounts: [
        { utilization: { utilizationPercent: 28.7 } },
        { utilization: null },
        { utilization: { utilizationPercent: 19.1 } },
        { utilization: { utilizationPercent: 0 } },
      ],
    } as AllowanceUsageSummaryPayload
    expect(sidebarProgress("quota", progress(), allowance).status).toBe("29% / 19% / 0%")
    expect(sidebarProgress("quota", progress(), null).status).toBe("")
  })

  it("shows agents with retained sessions and checks needing fixes", () => {
    const state = progress()
    state.agents.rows = [
      { agent: "codex", label: "Codex", sessions: 5, done: true },
      { agent: "cursor", label: "Cursor", sessions: 0, done: true },
    ]
    state.sessions.completed = 440
    state.sessions.retained = 5
    state.sessions.done = true
    state.failingCount = 4
    expect(sidebarProgress("agents", state, null).status).toBe("1")
    expect(sidebarProgress("activity", state, null)).toEqual({
      status: "5",
      statusDescription: expect.stringContaining("5 sessions in the last 30 days"),
    })
    expect(sidebarProgress("burnChecks", state, null).status).toBe("4 to fix")
  })

  it("separates accepted sessions from excluded logs and child transcripts", () => {
    const state = progress()
    expect(sidebarProgress("activity", state, null)).toEqual({})
    state.sessions.retained = 1
    state.sessions.gate = { kept: 1, excluded: 8, childTranscripts: 2 }
    const result = sidebarProgress("activity", state, null)
    expect(result.status).toBe("1")
    expect(result.statusDescription).toContain("1 session accepted so far")
    expect(result.statusDescription).toContain("Logs in excluded folders: 8")
    expect(result.statusDescription).toContain("Child transcripts: 2")
    expect(result.statusDescription).toContain("outside a Git repository")
    expect(result.statusDescription).toContain("unreadable")
  })
})

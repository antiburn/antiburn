import { describe, expect, it } from "vitest"

import type { ChecksReportPayload } from "../insightsIpc"
import {
  aggregateBurnCheckPresentation,
  emptyBurnCheckPresentation,
  sessionBurnCheckPresentation,
} from "./checkStatus"

function sessionStatuses(...statuses: Array<"finding" | "clean" | "notAssessed">) {
  return statuses.map((status) => ({ status, title: "Check result" }))
}

function report(
  categories: ChecksReportPayload["categories"],
  evidenceSettled = true,
): ChecksReportPayload {
  return {
    windowSessions: 0,
    pendingEvidence: 0,
    deferredEvidence: 0,
    evidenceSettled,
    estimatedTokenBurnBasisPoints: null,
    categories,
  }
}

function category(
  finding: number,
  clean: number,
  unavailable = 0,
): ChecksReportPayload["categories"][number] {
  const lifecycle = finding > 0 ? "failing" : clean > 0 ? "passing" : null
  return {
    id: "cacheChurn",
    finding,
    clean,
    unavailable,
    estimatedTokenBurnBasisPoints: null,
    lifecycle,
  }
}

describe("incomplete category results", () => {
  it("does not turn pending evidence into an assessed pass", () => {
    const check = category(0, 0, 3)
    expect(aggregateBurnCheckPresentation(report([check], false))).toMatchObject({
      counts: { failed: 0, passed: 0, unassessed: 1 },
      lifecycle: "pending",
      evidenceComplete: false,
    })
    expect(check.clean).toBe(0)
    expect(check.lifecycle).toBeNull()
  })

  it("keeps confirmed passes visible while additional sessions are checking", () => {
    const check = category(0, 3)
    expect(aggregateBurnCheckPresentation(report([check], false))).toMatchObject({
      counts: { failed: 0, passed: 1, unassessed: 0 },
      evidenceComplete: false,
    })
  })
})

describe("sessionBurnCheckPresentation", () => {
  it("uses terminal language only for complete nonempty results", () => {
    const passed = sessionBurnCheckPresentation(sessionStatuses("clean", "clean"), "ready")
    expect(passed.state).toBe("allPassed")
    expect(passed.headline).toBe("All burn checks passed")
    expect(passed.compactPhrase.text).toBe("2/2 passed")
    expect(passed.indicator.kind).toBe("pass")

    const failed = sessionBurnCheckPresentation(sessionStatuses("finding", "finding"), "ready")
    expect(failed.state).toBe("allFailed")
    expect(failed.headline).toBe("All burn checks failed")
    expect(failed.indicator.kind).toBe("fail")
  })

  it("counts failed checks against assessed checks", () => {
    const value = sessionBurnCheckPresentation(
      sessionStatuses("finding", "clean", "clean", "clean"),
      "ready",
    )
    expect(value.headline).toBe("Some burn checks failed")
    expect(value.compactPhrase.text).toBe("1/4 failed")
    expect(value.breakdownPhrases.map((phrase) => phrase.text)).toEqual([
      "1 failed",
      "3 passed",
    ])
  })

  it("keeps an incomplete verdict when only some checks passed", () => {
    const value = sessionBurnCheckPresentation(
      sessionStatuses("clean", "clean", "notAssessed"),
      "ready",
    )
    expect(value.state).toBe("incomplete")
    expect(value.headline).toBe("Burn checks incomplete")
    expect(value.compactPhrase.text).toBe("2 passed · 1 not assessed")
    expect(value.breakdownPhrases.map((phrase) => phrase.text)).toEqual([
      "2 passed",
      "1 not assessed",
    ])
    expect(value.indicator.kind).toBe("segments")
    expect(value.accessibleDescription).toContain("2 session burn checks")
  })

  it("never describes an incomplete result as all passed", () => {
    const value = sessionBurnCheckPresentation(
      [
        { status: "clean", title: "Session depth is within limits" },
        { status: "notAssessed", title: "Model reasoning not assessed" },
      ],
      "ready",
    )

    expect(value.accessibleDescription).toBe(
      "1 session burn check. 1 passed. Model reasoning not assessed. Evidence incomplete.",
    )
  })

  it.each([
    ["pending", "Waiting for burn checks"],
    ["processing", "Running burn checks…"],
    ["stale", "Waiting for burn checks"],
    ["activelyGrowing", "Waiting for burn checks"],
    ["unsupported", "Burn checks not supported"],
    ["failed", "Burn checks unavailable"],
    ["ready", "No active session checks"],
  ] as const)("maps %s evidence with no result to %s", (lifecycle, expected) => {
    const value = sessionBurnCheckPresentation([], lifecycle)
    expect(value.headline).toBe(expected)
    expect(value.compactPhrase).toEqual({ outcome: "status", text: expected })
    if (lifecycle === "failed") {
      expect(value.state).toBe("unavailable")
      expect(value.indicator.kind).toBe("neutral")
    }
  })

  it("shows unsupported when only ModelOverthinking is enabled for OpenCode V2", () => {
    const value = sessionBurnCheckPresentation(
      [
        {
          status: "notAssessed",
          title: "Model reasoning not assessed",
          notAssessedReason: "unsupportedEffort",
        },
      ],
      "ready",
    )
    expect(value.state).toBe("unsupported")
    expect(value.headline).toBe("Burn checks not supported")
  })

  it("keeps the generic label when checks lack different evidence", () => {
    const value = sessionBurnCheckPresentation(
      [
        { status: "notAssessed", title: "Depth", notAssessedReason: "noAssistantTurns" },
        { status: "notAssessed", title: "Speed", notAssessedReason: "missingSpeed" },
      ],
      "ready",
    )
    expect(value.headline).toBe("Limited session data")
  })

  it("shows previous counts without treating them as current", () => {
    const stale = sessionBurnCheckPresentation(sessionStatuses("clean", "notAssessed"), "stale")
    expect(stale.compactPhrase.text).toBe("1 passed · 1 not assessed")
    expect(stale.indicator.kind).toBe("segments")
    const mixed = sessionBurnCheckPresentation(sessionStatuses("finding", "clean"), "stale")
    expect(mixed.counts).toEqual({ failed: 1, passed: 1, unassessed: 0 })
    expect(mixed.evidenceComplete).toBe(false)
    expect(mixed.accessibleDescription).toContain("Last completed burn checks")
  })

  it("distinguishes previous results from current findings", () => {
    const checks = sessionStatuses("finding", "clean")
    expect(sessionBurnCheckPresentation(checks, "stale").contextPhrases).toEqual([])
    expect(sessionBurnCheckPresentation(checks, "activelyGrowing").contextPhrases).toEqual([
      "Evidence incomplete",
    ])
    expect(sessionBurnCheckPresentation(checks, "failed").contextPhrases).toEqual([
      "Evidence incomplete",
    ])
  })

  it("names failures and discloses unassessed checks and stale evidence", () => {
    const value = sessionBurnCheckPresentation(
      [
        { status: "finding", title: "Session overdepth detected" },
        { status: "finding", title: "MCP setup issue" },
        { status: "notAssessed", title: "Unknown" },
      ],
      "stale",
    )
    expect(value.accessibleDescription).toBe(
      "Last completed burn checks. 2 session burn checks. 2 failed: session overdepth detected, MCP setup issue. Unknown.",
    )
  })

  it("keeps processing separate from unavailable and unassessed counts", () => {
    const value = sessionBurnCheckPresentation(sessionStatuses("clean"), "processing")
    expect(value.compactPhrase.text).toBe("1/1 passed")
    expect(value.accessibleDescription).not.toContain("All passed")
    expect(value.counts.unassessed).toBe(0)
    expect(value.contextPhrases).toEqual(["Running", "Evidence incomplete"])
  })
})

describe("aggregateBurnCheckPresentation", () => {
  it("counts every report category once and preserves mixed classification", () => {
    const value = aggregateBurnCheckPresentation(
      report([category(2, 3, 4), category(0, 3, 2), category(0, 0, 5)]),
    )
    expect(value.counts).toEqual({ failed: 1, passed: 1, unassessed: 1 })
    expect(value.breakdownPhrases.map((phrase) => phrase.text)).toEqual([
      "1 failed",
      "1 passed",
      "1 not assessed",
    ])
    expect(value.contextPhrases).toContain("Evidence incomplete")
    expect(value.accessibleDescription).toContain("3 report categories")
  })

  it("uses evidenceSettled to keep otherwise complete results nonterminal", () => {
    const value = aggregateBurnCheckPresentation(
      report([category(0, 4), category(0, 9)], false),
    )
    expect(value.state).toBe("assessedPassed")
    expect(value.headline).toBe("All assessed burn checks passed")
    expect(value.indicator.kind).toBe("pass")
  })

  it("retains results when a refresh fails", () => {
    const value = aggregateBurnCheckPresentation(report([category(2, 3)]), true)
    expect(value.counts.failed).toBe(1)
    expect(value.compactPhrase.text).toBe("1/1 failed")
    expect(value.contextPhrases).toContain("Refresh unavailable")
  })

  it("never turns an empty report into a pass", () => {
    const value = aggregateBurnCheckPresentation(report([]))
    expect(value.state).toBe("notAssessed")
    expect(value.indicator.kind).toBe("neutral")
  })
})

describe("emptyBurnCheckPresentation", () => {
  it("distinguishes report loading from unavailability", () => {
    expect(emptyBurnCheckPresentation("pending").headline).toBe("Loading burn checks…")
    expect(emptyBurnCheckPresentation("unavailable").headline).toBe("Burn checks unavailable")
  })
})

import { pluralize } from "./text"
import type { ChecksReportPayload, SessionHygieneEvidenceState } from "../insightsIpc"
import { notAssessedReasonLabel, type SessionHygieneCheck } from "./sessionHygiene"
import { checkRows, isInstalledCheck } from "./checkRows"

type BurnCheckLifecycle =
  | "pending"
  | "processing"
  | "ready"
  | "stale"
  | "activelyGrowing"
  | "unsupported"
  | "unavailable"

type BurnCheckScope = "sessionChecks" | "reportCategories"
type BurnCheckOutcome = "failed" | "passed" | "unassessed"
type BurnCheckState =
  | "allPassed"
  | "assessedPassed"
  | "allFailed"
  | "mixed"
  | "incomplete"
  | "running"
  | "awaitingSessionData"
  | "unsupported"
  | "unavailable"
  | "notAssessed"

interface BurnCheckCounts {
  failed: number
  passed: number
  unassessed: number
}

interface BurnCheckPhrase {
  outcome: BurnCheckOutcome | "status"
  text: string
}

type BurnCheckIndicatorSpec =
  | { kind: "pass" }
  | { kind: "fail" }
  | { kind: "segments"; segments: Array<{ outcome: BurnCheckOutcome; value: number }> }
  | { kind: "running" }
  | { kind: "neutral" }

export interface BurnCheckPresentation {
  state: BurnCheckState
  scope: BurnCheckScope
  counts: BurnCheckCounts
  evidenceComplete: boolean
  lifecycle: BurnCheckLifecycle
  refreshFailed: boolean
  headline: string
  headlineTone: "failure" | "neutral"
  compactPhrase: BurnCheckPhrase
  breakdownPhrases: BurnCheckPhrase[]
  contextPhrases: string[]
  accessibleDescription: string
  indicator: BurnCheckIndicatorSpec
}

interface PresentationFacts {
  scope: BurnCheckScope
  counts: BurnCheckCounts
  evidenceComplete: boolean
  lifecycle: BurnCheckLifecycle
  refreshFailed: boolean
}

function compactPhrase(counts: BurnCheckCounts, headline: string): BurnCheckPhrase {
  const assessed = counts.failed + counts.passed
  if (assessed === 0) return { outcome: "status", text: headline }
  if (counts.failed > 0)
    return { outcome: "failed", text: `${counts.failed}/${assessed} failed` }
  return { outcome: "passed", text: `${counts.passed}/${assessed} passed` }
}

function breakdownPhrases(counts: BurnCheckCounts): BurnCheckPhrase[] {
  const phrases: BurnCheckPhrase[] = []
  if (counts.failed > 0) phrases.push({ outcome: "failed", text: `${counts.failed} failed` })
  if (counts.passed > 0) phrases.push({ outcome: "passed", text: `${counts.passed} passed` })
  if (counts.unassessed > 0) {
    phrases.push({ outcome: "unassessed", text: `${counts.unassessed} not assessed` })
  }
  return phrases
}

function lifecycleState(lifecycle: BurnCheckLifecycle): {
  state: BurnCheckState
  headline: string
} {
  switch (lifecycle) {
    case "pending":
    case "processing":
      return { state: "running", headline: "Running Burn Checks…" }
    case "activelyGrowing":
      return {
        state: "awaitingSessionData",
        headline: "Burn Checks awaiting session data",
      }
    case "unsupported":
      return { state: "unsupported", headline: "Burn Checks not supported" }
    case "unavailable":
      return { state: "unavailable", headline: "Burn Checks unavailable" }
    case "stale":
    case "ready":
      return { state: "notAssessed", headline: "Burn Checks not assessed" }
  }
}

function indicatorFor(state: BurnCheckState, counts: BurnCheckCounts): BurnCheckIndicatorSpec {
  if (state === "allPassed" || state === "assessedPassed") return { kind: "pass" }
  if (state === "allFailed") return { kind: "fail" }
  if (state === "running") return { kind: "running" }
  if (counts.failed + counts.passed > 0) {
    const segments = (["failed", "passed", "unassessed"] as const).flatMap((outcome) =>
      counts[outcome] > 0 ? [{ outcome, value: counts[outcome] }] : [],
    )
    return { kind: "segments", segments }
  }
  return { kind: "neutral" }
}

function contextPhrases(facts: PresentationFacts, hasResults: boolean): string[] {
  if (!hasResults) return []
  const phrases: string[] = []
  if (facts.lifecycle === "pending" || facts.lifecycle === "processing") {
    phrases.push("Running")
  }
  if (facts.lifecycle === "activelyGrowing") phrases.push("Session still growing")
  if (facts.scope === "reportCategories" && facts.refreshFailed) {
    phrases.push("Refresh unavailable")
  }
  if (!facts.evidenceComplete) phrases.push("Evidence incomplete")
  return [...new Set(phrases)]
}

function presentation(facts: PresentationFacts): BurnCheckPresentation {
  const resultCount = facts.counts.failed + facts.counts.passed
  const hasResults = resultCount > 0
  const terminal = facts.lifecycle === "ready" && facts.evidenceComplete && hasResults
  let state: BurnCheckState
  let headline: string

  if (terminal && facts.counts.failed === 0) {
    state = "allPassed"
    headline = "All Burn Checks passed"
  } else if (terminal && facts.counts.passed === 0) {
    state = "allFailed"
    headline = "All Burn Checks failed"
  } else if (terminal) {
    state = "mixed"
    headline = "Some Burn Checks failed"
  } else if (hasResults && facts.counts.failed === 0 && facts.scope === "reportCategories") {
    state = "assessedPassed"
    headline = "All assessed Burn Checks passed"
  } else if (hasResults) {
    state = "incomplete"
    headline = "Burn Checks incomplete"
  } else {
    ;({ state, headline } = lifecycleState(facts.lifecycle))
  }

  const breakdown = breakdownPhrases(facts.counts)
  const context = contextPhrases(facts, hasResults)
  const total = facts.counts.failed + facts.counts.passed + facts.counts.unassessed
  const scopeDescription =
    total === 0
      ? null
      : facts.scope === "sessionChecks"
        ? `${total} session ${pluralize(total, "check", "checks")}`
        : `${total} report ${pluralize(total, "category", "categories")}`
  const details = [
    scopeDescription,
    breakdown.length > 0 ? breakdown.map((phrase) => phrase.text).join(", ") : null,
    ...context,
  ].filter((detail): detail is string => detail !== null)
  const accessibleDescription =
    details.length === 0 ? headline : `${headline}. ${details.join(". ")}.`

  return {
    ...facts,
    state,
    headline,
    headlineTone:
      state === "allFailed" || state === "mixed" || facts.counts.failed > 0
        ? "failure"
        : "neutral",
    compactPhrase: compactPhrase(facts.counts, headline),
    breakdownPhrases: breakdown,
    contextPhrases: context,
    accessibleDescription,
    indicator: indicatorFor(state, facts.counts),
  }
}

function sessionLifecycle(state: SessionHygieneEvidenceState): BurnCheckLifecycle {
  return state === "failed" ? "unavailable" : state
}

function sentenceCaseTitle(title: string): string {
  const second = title[1]
  const isLowerCaseLetter =
    second !== undefined && second === second.toLowerCase() && second !== second.toUpperCase()
  return isLowerCaseLetter ? title[0]!.toLowerCase() + title.slice(1) : title
}

type SessionCheck = Pick<SessionHygieneCheck, "status" | "title"> &
  Partial<Pick<SessionHygieneCheck, "notAssessedReason">>

function unassessedDescription(check: SessionCheck): string {
  return check.notAssessedReason
    ? `${check.title}: ${notAssessedReasonLabel(check.notAssessedReason)}.`
    : `${check.title}.`
}

function sessionAccessibleDescription(
  checks: readonly SessionCheck[],
  counts: BurnCheckCounts,
  evidenceComplete: boolean,
): string {
  const assessed = counts.failed + counts.passed
  const intro = `${assessed} session burn ${pluralize(assessed, "check", "checks")}.`
  const failedTitles = checks
    .filter((check) => check.status === "finding")
    .map((check) => sentenceCaseTitle(check.title))
    .join(", ")
  const otherTitles = checks
    .filter((check) => check.status !== "finding" && check.status !== "clean")
    .map(unassessedDescription)
  const outcomes = [
    ...(counts.failed > 0 ? [`${counts.failed} failed: ${failedTitles}.`] : []),
    ...(counts.passed > 0 && counts.failed === 0 && evidenceComplete
      ? ["All passed."]
      : counts.passed > 0
        ? [`${counts.passed} passed.`]
        : []),
    ...otherTitles,
  ]
  return `${intro} ${outcomes.join(" ")}`.trim()
}

/** Count visible checks without formatting row labels for the entire session list. */
export function sessionBurnCheckCounts(
  checks: readonly SessionCheck[],
  evidenceState: SessionHygieneEvidenceState,
): BurnCheckCounts {
  return checks.reduce<BurnCheckCounts>(
    (result, check) => {
      if (check.status === "finding") result.failed += 1
      else if (check.status === "clean" && evidenceState !== "stale") result.passed += 1
      else result.unassessed += 1
      return result
    },
    { failed: 0, passed: 0, unassessed: 0 },
  )
}

/** Describe visible session checks. Only settled, complete evidence can show a pass mark. */
export function sessionBurnCheckPresentation(
  checks: readonly SessionCheck[],
  evidenceState: SessionHygieneEvidenceState,
): BurnCheckPresentation {
  const counts = sessionBurnCheckCounts(checks, evidenceState)
  const base = presentation({
    scope: "sessionChecks",
    counts,
    evidenceComplete: evidenceState === "ready" && counts.unassessed === 0,
    lifecycle: sessionLifecycle(evidenceState),
    refreshFailed: evidenceState === "failed" && counts.failed + counts.passed > 0,
  })
  if (counts.failed + counts.passed === 0) {
    if (evidenceState !== "ready") return base
    const unsupported =
      checks.length > 0 &&
      checks.every(
        (check) =>
          check.notAssessedReason === "capabilityMissing" ||
          check.notAssessedReason === "unsupportedEffort",
      )
    const headline =
      checks.length === 0
        ? "No active session checks"
        : unsupported
          ? "Burn Checks not supported"
          : "Limited session data"
    return {
      ...base,
      state: unsupported ? "unsupported" : "notAssessed",
      headline,
      compactPhrase: { outcome: "status", text: headline },
      accessibleDescription: checks.length
        ? `${headline}. ${checks.length} not assessed. ${checks.map(unassessedDescription).join(" ")}`
        : headline,
    }
  }
  const context = base.contextPhrases
  const coverage = counts.unassessed > 0 ? `${counts.unassessed} not assessed` : null
  return {
    ...base,
    compactPhrase:
      counts.failed === 0 && !base.evidenceComplete
        ? { outcome: "status", text: `${counts.passed} passed · ${coverage ?? context[0]}` }
        : counts.passed === 0 && coverage
          ? { outcome: "failed", text: `${counts.failed} failed · ${coverage}` }
          : base.compactPhrase,
    accessibleDescription: [
      sessionAccessibleDescription(checks, counts, base.evidenceComplete),
      ...context.map((phrase) => `${phrase}.`),
    ].join(" "),
  }
}

export function aggregateBurnCheckPresentation(
  report: ChecksReportPayload,
  refreshFailed = false,
): BurnCheckPresentation {
  const rows = checkRows(report)
  const counts = rows.reduce<BurnCheckCounts>(
    (result, category) => {
      if (category.lifecycle === "failing") result.failed += 1
      else if (category.lifecycle === "passing") result.passed += 1
      else result.unassessed += 1
      return result
    },
    { failed: 0, passed: 0, unassessed: 0 },
  )
  const evidenceComplete =
    report.evidenceSettled &&
    rows.every(
      (category) =>
        category.unavailable === 0 && (!isInstalledCheck(category) || !category.checking),
    )
  return presentation({
    scope: "reportCategories",
    counts,
    evidenceComplete,
    lifecycle: report.evidenceSettled ? "ready" : "processing",
    refreshFailed,
  })
}

export function emptyBurnCheckPresentation(
  lifecycle: "pending" | "unavailable",
): BurnCheckPresentation {
  return presentation({
    scope: "reportCategories",
    counts: { failed: 0, passed: 0, unassessed: 0 },
    evidenceComplete: false,
    lifecycle,
    refreshFailed: false,
  })
}

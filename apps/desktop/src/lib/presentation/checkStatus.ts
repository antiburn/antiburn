import { pluralize } from "./text"
import type {
  ChecksReportPayload,
  SessionHygieneEvidenceState,
  SessionHygienePayload,
} from "../insightsIpc"
import {
  INITIAL_SESSION_HYGIENE,
  notAssessedReasonLabel,
  type SessionHygieneCheck,
} from "./sessionHygiene"
import { checkRows, isInstalledCheck } from "./checkRows"

type BurnCheckLifecycle =
  | "loading"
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
  | "loading"
  | "waiting"
  | "stale"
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
    case "loading":
      return { state: "loading", headline: "Loading burn checks…" }
    case "pending":
      return { state: "waiting", headline: "Waiting for burn checks" }
    case "processing":
      return { state: "running", headline: "Running burn checks…" }
    case "activelyGrowing":
      return {
        state: "awaitingSessionData",
        headline: "Waiting for session data",
      }
    case "unsupported":
      return { state: "unsupported", headline: "Burn checks not supported" }
    case "unavailable":
      return { state: "unavailable", headline: "Burn checks unavailable" }
    case "stale":
      return { state: "stale", headline: "Burn checks out of date" }
    case "ready":
      return { state: "notAssessed", headline: "Burn checks not assessed" }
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
  if (facts.lifecycle === "pending") phrases.push("Waiting for burn checks")
  if (facts.lifecycle === "processing") phrases.push("Running")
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
    headline = "All burn checks passed"
  } else if (terminal && facts.counts.passed === 0) {
    state = "allFailed"
    headline = "All burn checks failed"
  } else if (terminal) {
    state = "mixed"
    headline = "Some burn checks failed"
  } else if (hasResults && facts.counts.failed === 0 && facts.scope === "reportCategories") {
    state = "assessedPassed"
    headline = "All assessed burn checks passed"
  } else if (hasResults) {
    state = "incomplete"
    headline = "Burn checks incomplete"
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

function checkTime(epoch: number): string {
  return new Date(epoch * 1000).toLocaleTimeString(undefined, {
    hour: "numeric",
    minute: "2-digit",
  })
}

function waitLabel(payload?: SessionHygienePayload): string | undefined {
  const retry =
    payload?.retryAtEpoch == null ? undefined : `Retry at ${checkTime(payload.retryAtEpoch)}`
  switch (payload?.waitReason) {
    case "fingerprint":
      return retry ? `Preparing session data · ${retry}` : "Preparing session data…"
    case "snapshot":
      return retry ? `Session changed · ${retry}` : "Waiting for a session snapshot"
    case "retry":
      return retry ?? "Waiting to retry burn checks"
    default:
      return retry
  }
}

function sentenceCaseTitle(title: string): string {
  const second = title[1]
  const isLowerCaseLetter =
    second !== undefined && second === second.toLowerCase() && second !== second.toUpperCase()
  return isLowerCaseLetter ? title[0]!.toLowerCase() + title.slice(1) : title
}

type SessionCheck = Pick<SessionHygieneCheck, "status" | "title"> &
  Partial<Pick<SessionHygieneCheck, "notAssessedReason">>

/** An unfinished read can supply a generic placeholder for every enabled check. */
export function sessionCheckDetails<T extends SessionCheck>(
  checks: readonly T[],
  state: SessionHygieneEvidenceState,
): readonly T[] {
  if (state === "ready") return checks
  const hasFindings = checks.some((check) => check.status === "finding")
  return checks.filter((check) => {
    if (check.status === "clean") return state !== "stale"
    if (check.status === "finding") return true
    return (
      hasFindings ||
      (check.notAssessedReason != null && check.notAssessedReason !== "incompleteEvidence")
    )
  })
}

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
  evidence: SessionHygieneEvidenceState | SessionHygienePayload,
): BurnCheckPresentation {
  const payload = typeof evidence === "string" ? undefined : evidence
  const evidenceState = typeof evidence === "string" ? evidence : evidence.evidenceState
  const counts = sessionBurnCheckCounts(checks, evidenceState)
  const lifecycle =
    payload === INITIAL_SESSION_HYGIENE
      ? "loading"
      : evidenceState === "failed"
        ? "unavailable"
        : evidenceState
  const waiting =
    lifecycle === "pending" ||
    lifecycle === "activelyGrowing" ||
    lifecycle === "stale" ||
    lifecycle === "unavailable"
      ? waitLabel(payload)
      : undefined
  const stale =
    lifecycle === "stale"
      ? payload?.checkedAtEpoch == null
        ? ["Burn checks out of date", waiting].filter(Boolean).join(" · ")
        : `Checked at ${checkTime(payload.checkedAtEpoch)} · ${waiting ?? "Updating"}`
      : undefined
  const noResults = counts.failed + counts.passed === 0
  const base = presentation({
    scope: "sessionChecks",
    counts:
      noResults && lifecycle !== "ready" ? { failed: 0, passed: 0, unassessed: 0 } : counts,
    evidenceComplete: evidenceState === "ready" && counts.unassessed === 0,
    lifecycle,
    refreshFailed: evidenceState === "failed" && counts.failed + counts.passed > 0,
  })
  if (noResults) {
    if (evidenceState !== "ready") {
      const headline = stale ?? waiting ?? base.headline
      const limits = sessionCheckDetails(checks, evidenceState).map(unassessedDescription)
      return {
        ...base,
        headline,
        compactPhrase: { outcome: "status", text: headline },
        accessibleDescription: limits.length ? `${headline}. ${limits.join(" ")}` : headline,
      }
    }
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
          ? "Burn checks not supported"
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
    headline: stale ?? base.headline,
    compactPhrase: stale
      ? { outcome: "status", text: stale }
      : counts.failed === 0 && !base.evidenceComplete
        ? { outcome: "status", text: `${counts.passed} passed · ${coverage ?? context[0]}` }
        : counts.passed === 0 && coverage
          ? { outcome: "failed", text: `${counts.failed} failed · ${coverage}` }
          : base.compactPhrase,
    accessibleDescription: [
      ...(stale ? [`${stale}.`] : []),
      ...(!stale && waiting ? [`${waiting}.`] : []),
      sessionAccessibleDescription(
        sessionCheckDetails(checks, evidenceState),
        counts,
        base.evidenceComplete,
      ),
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
    lifecycle: report.evidenceSettled ? "ready" : "pending",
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
    lifecycle: lifecycle === "pending" ? "loading" : lifecycle,
    refreshFailed: false,
  })
}

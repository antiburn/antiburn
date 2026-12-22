import { pluralize } from "./text"
import type {
  InsightsNotAssessedReason,
  SessionHygieneBadgeId,
  SessionHygieneBadgePayload,
  SessionHygieneEvidenceState,
  SessionHygienePayload,
} from "../insightsIpc"
import { modelShortName } from "./models"

type SessionHygieneInk = "system-green" | "system-red-text" | "label-tertiary"

export interface SessionHygieneCheck {
  id: SessionHygieneBadgeId
  status: SessionHygieneBadgePayload["status"]
  notAssessedReason: InsightsNotAssessedReason | null
  findingEvidence?: SessionHygieneBadgePayload["findingEvidence"]
  accounting?: SessionHygieneBadgePayload["accounting"]
  title: string
  /**
   * The check name alone, with no verdict. Use it where a separate line
   * carries the verdict, so the two do not repeat each other.
   */
  name: string
  /**
   * Accounting-specific remediation copy for a finding, when the badge
   * payload names the mechanism. Null for every other status, and for a
   * finding with no `accounting` (old evidence).
   */
  detail: string | null
  ink: SessionHygieneInk
}

interface HygieneCheckDefinition {
  id: SessionHygieneBadgeId
  /** The check name alone, with no verdict. Feeds `SessionHygieneCheck.name`. */
  name: string
  cleanTitle: string
  findingTitle: string
  notAssessedTitle: string
  summary: string
  guidance: readonly string[]
  /**
   * One or two short sentences for the checks tab's footer: what the check
   * tests and what failing it costs in tokens. Kept apart from `summary`,
   * which opens inside a row and can assume the row's verdict as context.
   */
  explainer: string
}

function defineHygieneCheck(
  id: SessionHygieneBadgeId,
  name: string,
  cleanTitle: string,
  findingTitle: string,
  notAssessedTitle: string,
  summary: string,
  guidance: readonly string[],
  explainer: string,
): HygieneCheckDefinition {
  return {
    id,
    name,
    cleanTitle,
    findingTitle,
    notAssessedTitle,
    summary,
    guidance,
    explainer,
  }
}

const CHECKS: readonly HygieneCheckDefinition[] = [
  defineHygieneCheck(
    "sessionOverdepth",
    "Session overdepth",
    "Session didn't get too deep",
    "Session went too deep",
    "Session depth not assessed",
    "Deep context burns more tokens with each request, directly affecting cost and quality.",
    [
      "Compaction works now, use it over about 200k tokens.",
      "Use subagents to preserve parent context.",
    ],
    "Past about 200k tokens, every turn resends the whole history as cache reads. Deep sessions cost more per message than fresh ones.",
  ),
  defineHygieneCheck(
    "modelOverthinking",
    "Model overthinking",
    "Thinking/reasoning modes ok",
    "Thinking/reasoning modes too high",
    "Thinking/reasoning modes not assessed",
    "Higher thinking modes burn more tokens without giving better quality.",
    ["Keep thinking/reasoning/effort below xhigh.", "Default to high for most tasks."],
    "High reasoning effort spends extra output tokens on every reply. Most tasks do fine on a lower setting.",
  ),
  defineHygieneCheck(
    "overpoweredSubagents",
    "Overpowered subagents",
    "Subagent models ok",
    "Subagent models too powerful",
    "Subagent models not assessed",
    "Subagents have to reorient themselves. Using premium subagents gets expensive fast.",
    ["Get your premium main agent to delegate to cheaper subagents."],
    "Subagents inherit the big model for fetch-and-carry work. Routine lookups on a smaller model cost a fraction.",
  ),
  defineHygieneCheck(
    "obsoleteModel",
    "Obsolete model",
    "All models up to date",
    "Old model usage detected",
    "Model obsolescence not assessed",
    "Newer models usually give better output at the same or cheaper cost.",
    [
      "Manually switch to the current replacement.",
      "Update the agent's default model in config.",
    ],
    "Newer models do the same work better, usually at the same or lower price.",
  ),
  defineHygieneCheck(
    "fastModeOveruse",
    "Fast mode overuse",
    "Fast mode not overused",
    "Fast mode overused",
    "Fast mode not assessed",
    "Fast mode costs a lot more for a little extra speed.",
    ["Use standard speed by default.", "Rarely use fast mode for subagents."],
    "Fast mode trades a higher token rate for speed. Keep it for bursts, not as the default.",
  ),
  defineHygieneCheck(
    "excessCacheRehydration",
    "Excess cache rehydration",
    "Cache rehydration under control",
    "Cache rehydration out of control",
    "Cache rehydration not assessed",
    "Repeated full-price context processing can increase cost and limit use.",
    [
      "Avoid long breaks in sessions.",
      "If you have a long break, compact before or even after it.",
      "Avoid switching models with a large context accumulated.",
    ],
    "This estimates paid context beyond context growth. Cache expiry, context changes, and provider evictions can contribute; the estimate does not establish the cause.",
  ),
]

export interface SessionHygieneDocumentation {
  summary: string
  findingDetails: readonly string[]
  guidance: readonly string[]
}

/** Reader copy for an `excessCacheRehydration` finding, keyed by the
 *  vendor billing mechanism the badge payload names. */
const ACCOUNTING_DETAIL: Record<
  NonNullable<SessionHygieneBadgePayload["accounting"]>,
  string
> = {
  cacheWrite: "Reduce repeated cache writes",
  uncachedInput: "Reduce full-price context re-reads",
}

export const INITIAL_SESSION_HYGIENE: SessionHygienePayload = {
  badges: [],
  evidenceState: "pending",
  unusedResources: null,
}

/** Every check's name and footer explainer, for the checks tab. */
export function sessionHygieneExplainers(): Array<{
  id: SessionHygieneBadgeId
  name: string
  explainer: string
}> {
  return CHECKS.map(({ id, name, explainer }) => ({ id, name, explainer }))
}

/** Omitted checks are disabled. Prior findings can remain visible, but a prior pass cannot cover new turns. */
export function sessionHygieneChecks(payload: SessionHygienePayload): SessionHygieneCheck[] {
  return checksForBadges(payload.badges, payload.evidenceState !== "stale")
}

/** Only session cards can show passes from the last completed assessment. */
export function sessionCardChecks(payload: SessionHygienePayload): SessionHygieneCheck[] {
  return checksForBadges(payload.badges, true)
}

function checksForBadges(
  badges: SessionHygieneBadgePayload[],
  includePasses: boolean,
): SessionHygieneCheck[] {
  return CHECKS.flatMap<SessionHygieneCheck>((definition) => {
    const badge = badges.find((candidate) => candidate.id === definition.id)
    if (!badge) return []
    const detail =
      badge.status === "finding" && badge.accounting
        ? ACCOUNTING_DETAIL[badge.accounting]
        : null
    if (badge.status === "finding") {
      return {
        ...badge,
        title: definition.findingTitle,
        name: definition.name,
        detail,
        ink: "system-red-text" as const,
      }
    }
    if (badge.status === "clean" && includePasses) {
      return {
        ...badge,
        title: definition.cleanTitle,
        name: definition.name,
        detail,
        ink: "system-green" as const,
      }
    }
    return {
      id: badge.id,
      status: "notAssessed",
      notAssessedReason: badge.notAssessedReason,
      title: definition.notAssessedTitle,
      name: definition.name,
      detail,
      ink: "label-tertiary" as const,
    }
  })
}

/** Return the explanation and guidance for one hygiene check. */
export function sessionHygieneDocumentation(
  check: SessionHygieneCheck,
): SessionHygieneDocumentation {
  const definition = CHECKS.find((candidate) => candidate.id === check.id)!
  const guidance = check.detail ? [check.detail, ...definition.guidance] : definition.guidance
  return {
    summary: definition.summary,
    findingDetails: sessionHygieneFindingDetails(check),
    guidance,
  }
}

function readableCount(value: number, noun: string): string {
  return `${value.toLocaleString()} ${pluralize(value, noun, `${noun}s`)}`
}

function readableModels(models: readonly string[]): string {
  const shortNames = [...new Set(models.map(modelShortName))]
  return new Intl.ListFormat(undefined, { style: "long", type: "conjunction" }).format(
    shortNames,
  )
}

/** Describe the stored facts that caused one finding. */
function sessionHygieneFindingDetails(check: SessionHygieneCheck): string[] {
  const evidence = check.findingEvidence
  if (check.status !== "finding" || !evidence) return []

  switch (evidence.kind) {
    case "sessionOverdepth":
      return [
        `The deepest request carried ${evidence.maxRequestContextTokens.toLocaleString()} tokens. The reviewed limit is ${evidence.depthCapTokens.toLocaleString()}.`,
      ]
    case "modelOverthinking":
      return evidence.tiers.map(({ tier, mainLoopTurns, delegatedTurns }) => {
        const turns = mainLoopTurns + delegatedTurns
        return `The session used ${tier} reasoning for ${readableCount(turns, "turn")}.`
      })
    case "overpoweredSubagents":
      return [
        `${readableModels(evidence.mainModels)} used premium subagents (${readableModels(evidence.delegatedModels)}).`,
      ]
    case "obsoleteModel":
      return evidence.models.map(
        ({ model, replacement }) =>
          `${modelShortName(model)} was still in use after ${modelShortName(replacement)} became available.`,
      )
    case "fastModeOveruse":
      return [
        `Fast mode was used for ${readableCount(evidence.delegatedTurns, "delegated turn")}.`,
      ]
    case "excessCacheRehydration": {
      const uniqueTokens = evidence.paidTokens - evidence.repeatedTokens
      if (uniqueTokens <= 0) {
        return [
          `All ${evidence.paidTokens.toLocaleString()} paid context tokens repeated. The finding threshold is ${evidence.thresholdMultiple.toLocaleString()}×.`,
        ]
      }
      const observedMultiple = evidence.paidTokens / uniqueTokens
      return [
        `${evidence.repeatedTokens.toLocaleString()} of ${evidence.paidTokens.toLocaleString()} paid context tokens repeated. This raised paid context to ${observedMultiple.toLocaleString(undefined, { maximumFractionDigits: 2 })}× the unique context; the finding threshold is ${evidence.thresholdMultiple.toLocaleString()}×.`,
      ]
    }
  }
}

/** Name a non-ready evidence state without implying a clean result. */
export function sessionHygieneStateLabel(state: SessionHygieneEvidenceState): string | null {
  switch (state) {
    case "pending":
      return "Waiting"
    case "processing":
      return "Running"
    case "activelyGrowing":
      return "Still writing"
    case "unsupported":
      return "Unsupported"
    case "failed":
      return "Unavailable"
    case "stale":
      return "Out of date"
    case "ready":
      return null
  }
}

/** Reader wording for why one check was not assessed. */
export function notAssessedReasonLabel(reason: InsightsNotAssessedReason): string {
  switch (reason) {
    case "noAssistantTurns":
      return "this check needs an assistant reply"
    case "observedDepthWithinLimit":
      return "recorded requests stayed within the depth limit, but some data is missing"
    case "capabilityMissing":
      return "this agent's logs don't record what this check needs"
    case "incompleteEvidence":
      return "the session lacks some evidence this check needs"
    case "unsupportedEffort":
      return "OpenCode does not confirm the reasoning effort the model used"
    case "unknownModelRoute":
      return "the model or provider route could not be verified"
    case "unknownSpeedRoute":
      return "the service tier could not be verified for this model and provider"
    case "missingSpeed":
      return "at least one request has no recorded service tier"
    case "missingToolEvidence":
      return "the session lacks complete subagent call or model details"
    case "missingRequestUsage":
      return "at least one assistant request has no recorded context size"
    case "unallocatedUsage":
      return "some usage could not be linked to a request"
    case "incompleteTail":
      return "the last session record is incomplete"
    case "readFailed":
      return "Antiburn could not read the session data"
    case "evidenceLimit":
      return "the session exceeded an evidence limit"
    case "evidenceContractIncomplete":
      return "the log is missing data this check needs"
    case "signalMissing":
      return "this session did not record the setting this check needs"
    case "noSessionsInWindow":
      return "no sessions in the window"
  }
}

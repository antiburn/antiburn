import { cleanup, fireEvent, render, screen } from "@testing-library/react"
import { afterEach, describe, expect, it } from "vitest"

import type { SessionHygieneCheck } from "../../lib/presentation/sessionHygiene"
import { SessionStatusBar } from "./SessionStatusBar"

const CHECKS: SessionHygieneCheck[] = [
  {
    id: "sessionOverdepth",
    status: "finding",
    notAssessedReason: null,
    detail: null,
    title: "Session overdepth detected",
    name: "Session overdepth detected",
    ink: "system-red-text",
  },
  {
    id: "modelOverthinking",
    status: "clean",
    notAssessedReason: null,
    detail: null,
    title: "No model overthinking detected",
    name: "Model overthinking detected",
    ink: "system-green",
  },
  {
    id: "overpoweredSubagents",
    status: "clean",
    notAssessedReason: null,
    detail: null,
    title: "No overpowered subagents detected",
    name: "Overpowered subagents detected",
    ink: "system-green",
  },
  {
    id: "obsoleteModel",
    status: "clean",
    notAssessedReason: null,
    detail: null,
    title: "No obsolete model detected",
    name: "Obsolete model detected",
    ink: "system-green",
  },
  {
    id: "fastModeOveruse",
    status: "clean",
    notAssessedReason: null,
    detail: null,
    title: "No fast mode overuse detected",
    name: "Fast mode overuse detected",
    ink: "system-green",
  },
  {
    id: "excessCacheRehydration",
    status: "clean",
    notAssessedReason: null,
    detail: null,
    title: "No excess cache rehydration detected",
    name: "Excess cache rehydration detected",
    ink: "system-green",
  },
]

const ALL_PASSED = CHECKS.map((check) => ({
  ...check,
  status: "clean" as const,
  ink: "system-green" as const,
}))

const WITH_NOT_ASSESSED: SessionHygieneCheck[] = [
  CHECKS[0]!,
  CHECKS[1]!,
  {
    ...CHECKS[2]!,
    status: "notAssessed",
    notAssessedReason: "incompleteEvidence",
    title: "Overpowered subagents not assessed",
    ink: "label-tertiary",
  },
  CHECKS[3]!,
  CHECKS[4]!,
  CHECKS[5]!,
]

afterEach(cleanup)

describe("SessionStatusBar", () => {
  it("shows the complete pass wording with a cyan terminal tick", () => {
    render(<SessionStatusBar checks={ALL_PASSED} />)
    const verdict = screen.getByLabelText(/6 session burn checks. All passed/)
    expect(verdict).toHaveTextContent("6/6 passed")
    expect(screen.getByText("6/6 passed")).toHaveClass(
      "font-semibold!",
      "text-burn-check-pass-fill",
    )
    expect(verdict).toHaveClass("font-mono", "type-footnote", "tabular-nums")
    expect(verdict).not.toHaveClass("type-callout")
    expect(verdict).not.toHaveClass("tracking-tight!")
    expect(verdict.querySelector('[data-burn-check-indicator="pass"]')).not.toBeNull()
  })

  it("uses result-first mixed wording and failure ink", () => {
    render(<SessionStatusBar checks={CHECKS} />)
    const verdict = screen.getByLabelText(/6 session burn checks. 1 failed/)
    expect(verdict).toHaveTextContent("1/6 failed")
    expect(screen.getByText("1/6 failed")).toHaveClass("text-burn-check-failure-text")
    expect(verdict.querySelectorAll("circle")).toHaveLength(2)
  })

  it("omits unavailable checks from compact wording", () => {
    render(<SessionStatusBar checks={WITH_NOT_ASSESSED} />)
    const verdict = screen.getByLabelText(/5 session burn checks/)
    expect(verdict).toHaveTextContent("1/5 failed")
    expect(verdict).not.toHaveTextContent("not assessed")
  })

  it("shows partial coverage without a pass mark", () => {
    const checks = WITH_NOT_ASSESSED.map((check) =>
      check.status === "finding"
        ? { ...check, status: "clean" as const, ink: "system-green" as const }
        : check,
    )
    render(<SessionStatusBar checks={checks} />)
    const verdict = screen.getByLabelText(
      /5 session burn checks. 5 passed. Overpowered subagents not assessed:/,
    )
    expect(verdict).toHaveTextContent("5 passed · 1 not assessed")
    expect(verdict.querySelector('[data-burn-check-indicator="pass"]')).toBeNull()
  })

  it("uses the terminal failure mark only when every check fails", () => {
    const allFailed = CHECKS.map((check) => ({
      ...check,
      status: "finding" as const,
      ink: "system-red-text" as const,
    }))
    render(<SessionStatusBar checks={allFailed} />)
    const verdict = screen.getByLabelText(/6 session burn checks. 6 failed/)
    expect(verdict).toHaveTextContent("6/6 failed")
    expect(verdict.querySelector('[data-burn-check-indicator="fail"]')).not.toBeNull()
  })

  it("shows processing without placeholder verdicts", async () => {
    const notAssessed = WITH_NOT_ASSESSED.map((check) => ({
      ...check,
      status: "notAssessed" as const,
      notAssessedReason: "incompleteEvidence" as const,
      ink: "label-tertiary" as const,
    }))
    render(<SessionStatusBar checks={notAssessed} evidenceState="processing" />)
    const verdict = screen.getByLabelText("Running burn checks…")
    expect(verdict).toHaveTextContent("Running burn checks…")
    expect(verdict.querySelector('[data-burn-check-indicator="running"]')).not.toBeNull()
    fireEvent.focus(verdict)
    expect(await screen.findByText("Burn checks")).toBeVisible()
    expect(screen.queryByText(/Not assessed ·/)).toBeNull()
  })

  it.each(["fingerprint", "snapshot", "retry"] as const)(
    "keeps a %s wait quiet before the first result",
    (waitReason) => {
      render(
        <SessionStatusBar
          checks={[]}
          evidenceState={{
            evidenceState: "pending",
            waitReason,
            retryAtEpoch: 7200,
            badges: [],
            unusedResources: null,
          }}
        />,
      )
      const verdict = screen.getByLabelText("Waiting for burn checks")
      expect(verdict).toHaveTextContent(/^Waiting for burn checks$/)
      expect(verdict.querySelector('[data-burn-check-indicator="running"]')).toBeNull()
    },
  )

  it("keeps the last counts and explains evidence limits without retry times", async () => {
    render(
      <SessionStatusBar
        checks={WITH_NOT_ASSESSED}
        evidenceState={{
          evidenceState: "stale",
          checkedAtEpoch: 3600,
          retryAtEpoch: 7200,
          waitReason: "snapshot",
          badges: [],
          unusedResources: null,
        }}
      />,
    )
    const verdict = screen.getByLabelText(/Last completed burn checks.*4 passed/)
    expect(verdict).toHaveTextContent(/^1\/5 failed$/)
    expect(verdict).not.toHaveAccessibleName(/Session changed|Checked at|Retry at/i)
    fireEvent.focus(verdict)
    expect(await screen.findByText(/the session lacks some evidence/)).toBeVisible()
    expect(screen.getByText("Last completed burn checks")).toBeVisible()
    expect(screen.getByText("Passed · 4")).toBeVisible()
    expect(screen.queryByText(/Session changed|Checked at|Retry at/i)).toBeNull()
  })

  it("keeps the ellipsis off settled evidence states", () => {
    render(<SessionStatusBar checks={[]} evidenceState="unsupported" />)
    const verdict = screen.getByLabelText("Burn checks not supported")
    expect(verdict).toHaveTextContent("Burn checks not supported")
  })

  it("shows the verdict, not the state text, once at least one check is assessed", () => {
    render(<SessionStatusBar checks={CHECKS} evidenceState="processing" />)
    const verdict = screen.getByLabelText(/Evidence incomplete/)
    expect(verdict).toHaveTextContent("1/6 failed")
  })

  it("shows previous passes without a current pass mark", async () => {
    render(<SessionStatusBar checks={ALL_PASSED} evidenceState="stale" />)
    const verdict = screen.getByLabelText(/Last completed burn checks.*6 passed/)
    expect(verdict).toHaveTextContent("6/6 passed")
    expect(verdict.querySelector('[data-burn-check-indicator="pass"]')).toBeNull()
    fireEvent.focus(verdict)
    expect(await screen.findByText("Passed · 6")).toBeVisible()
  })

  it("distinguishes one finding from checks without a verdict", () => {
    const oneAssessed: SessionHygieneCheck[] = [
      CHECKS[0]!,
      { ...WITH_NOT_ASSESSED[2]! },
      {
        ...CHECKS[1]!,
        status: "notAssessed",
        notAssessedReason: "incompleteEvidence",
        title: "Model overthinking not assessed",
        ink: "label-tertiary",
      },
    ]
    render(<SessionStatusBar checks={oneAssessed} />)
    const verdict = screen.getByLabelText(/1 session burn check/)
    expect(verdict).toHaveTextContent("1 failed · 2 not assessed")
  })

  it("explains missing session data in the tooltip and accessible label", async () => {
    const checks = [
      WITH_NOT_ASSESSED[2]!,
      {
        ...CHECKS[1]!,
        status: "notAssessed" as const,
        title: "Model overthinking not assessed",
        notAssessedReason: "signalMissing" as const,
      },
    ]
    render(<SessionStatusBar checks={checks} evidenceState="ready" />)
    const verdict = screen.getByLabelText(/Limited session data. 2 not assessed/)
    expect(verdict).toHaveTextContent("Limited session data")
    expect(verdict).toHaveAccessibleName(
      /Overpowered subagents not assessed: the session lacks/,
    )
    expect(verdict).toHaveAccessibleName(
      /Model overthinking not assessed: this session did not record/,
    )
    fireEvent.focus(verdict)
    expect(await screen.findByText(/the session lacks some evidence/)).toBeVisible()
    expect(screen.getByText(/this session did not record the setting/)).toBeVisible()
  })

  it("explains why a command-only session has no verdict", async () => {
    const checks = CHECKS.map((check) => ({
      ...check,
      status: "notAssessed" as const,
      notAssessedReason: "noAssistantTurns" as const,
      title: `${check.name} not assessed`,
    }))
    render(<SessionStatusBar checks={checks} />)
    const verdict = screen.getByLabelText(/No assistant replies. 6 not assessed/)
    expect(verdict).toHaveTextContent(/^No assistant replies$/)
    expect(verdict.querySelector('[data-burn-check-indicator="neutral"]')).not.toBeNull()
    fireEvent.focus(verdict)
    expect((await screen.findAllByText(/this check needs an assistant reply/))[0]).toBeVisible()
  })

  it("shows measured depth without a pass when records are missing", () => {
    const checks = [
      {
        ...CHECKS[0]!,
        status: "notAssessed" as const,
        title: "Session depth not assessed",
        notAssessedReason: "observedDepthWithinLimit" as const,
      },
    ]
    render(<SessionStatusBar checks={checks} evidenceState="ready" />)
    const verdict = screen.getByLabelText(/Recorded depth within limit. 1 not assessed/)
    expect(verdict).toHaveTextContent(/^Recorded depth within limit$/)
    expect(verdict.querySelector('[data-burn-check-indicator="neutral"]')).not.toBeNull()
  })

  it("distinguishes unsupported checks from limited evidence", () => {
    const noneAssessed = CHECKS.map((check) => ({
      ...check,
      status: "notAssessed" as const,
      notAssessedReason: "capabilityMissing" as const,
      ink: "label-tertiary" as const,
    }))
    render(<SessionStatusBar checks={noneAssessed} evidenceState="ready" />)
    expect(screen.getByText("Burn checks not supported")).toBeInTheDocument()
    expect(screen.getByLabelText(/6 not assessed/)).toBeInTheDocument()
  })

  it("keeps the cost at the right edge when no checks were assessed", () => {
    render(
      <SessionStatusBar checks={[]} cost={{ totalUsd: 2.4, figureLabel: "Estimated cost" }} />,
    )

    expect(screen.getByLabelText("Estimated cost $2.40").parentElement).toHaveClass("ml-auto")
  })

  it("keeps a limit share at the right edge when no checks were assessed", () => {
    render(
      <SessionStatusBar
        checks={[]}
        limitBadge={{ label: "Estimated weekly share", percent: 2.4 }}
      />,
    )

    expect(screen.getByLabelText("Estimated weekly share").parentElement).toHaveClass("ml-auto")
  })

  it("shows no limit for a badge with no percent and no unknown flag", () => {
    render(
      <SessionStatusBar
        checks={[]}
        limitBadge={{ label: "No weekly limit for this session.", percent: null }}
      />,
    )

    expect(screen.getByLabelText("No weekly limit for this session.")).toHaveTextContent(
      "no limit",
    )
  })

  it("shows unknown for a badge with no percent that is flagged unknown", () => {
    render(
      <SessionStatusBar
        checks={[]}
        limitBadge={{
          label: "Share of your weekly limit is not known for this session.",
          percent: null,
          unknown: true,
        }}
      />,
    )

    expect(
      screen.getByLabelText("Share of your weekly limit is not known for this session."),
    ).toHaveTextContent("unknown")
  })

  it("keeps unavailable checks in the tooltip detail", async () => {
    render(<SessionStatusBar checks={WITH_NOT_ASSESSED} />)
    fireEvent.focus(screen.getByLabelText(/5 session burn checks/))

    expect(await screen.findByText("Burn checks")).toHaveClass(
      "type-callout",
      "font-semibold!",
      "text-label",
    )
    expect(await screen.findByText("Session overdepth detected")).toBeTruthy()
    expect(screen.getByText("Overpowered subagents")).toBeInTheDocument()
    expect(screen.getByText(/the session lacks some evidence/)).toBeInTheDocument()
    expect(screen.queryByText("Overpowered subagents not assessed")).toBeNull()
    expect(screen.getByText("Failed · 1")).toHaveClass("text-label-tertiary")
    expect(screen.getByText("Failed · 1")).not.toHaveClass("text-burn-check-failure-text")
    expect(screen.getByText("Session overdepth detected")).toHaveClass(
      "text-burn-check-failure-text",
    )
    const groups = screen
      .getByText("Burn checks")
      .closest("[data-burn-check-tooltip]")!
      .querySelectorAll("[data-burn-check-tooltip-group]")
    expect([...groups].map((group) => group.textContent)).toEqual([
      "Failed · 1",
      "Passed · 4",
      "Not assessed · 1",
    ])
    expect(screen.queryByText("Open the session for details")).toBeNull()
  })

  it("uses the burn check status icons without repeating their labels", async () => {
    render(<SessionStatusBar checks={WITH_NOT_ASSESSED} />)
    fireEvent.focus(screen.getByLabelText(/5 session burn checks/))

    await screen.findByText("Burn checks")
    const marks = document.querySelectorAll("[data-burn-check-tooltip-mark]")
    expect(marks).toHaveLength(6)
    for (const mark of marks) {
      expect(mark.tagName.toLowerCase()).toBe("svg")
      expect(mark).toHaveAttribute("aria-hidden", "true")
      expect(mark).toHaveAttribute("width", "14")
      expect(mark).toHaveAttribute("height", "14")
      expect(mark).toHaveAttribute(
        "stroke-width",
        mark.getAttribute("data-burn-check-tooltip-mark") === "finding" ? "2.5" : "2",
      )
    }
    expect(document.querySelectorAll('[data-burn-check-tooltip-mark="finding"]')).toHaveLength(
      1,
    )
    expect(document.querySelectorAll('[data-burn-check-tooltip-mark="clean"]')).toHaveLength(4)
    expect(
      document.querySelectorAll('[data-burn-check-tooltip-mark="notAssessed"]'),
    ).toHaveLength(1)
    expect(document.querySelector('[data-burn-check-tooltip-mark="finding"]')).toHaveClass(
      "lucide-circle-alert",
      "text-burn-check-failure-fill",
    )
    expect(document.querySelector('[data-burn-check-tooltip-mark="clean"]')).toHaveClass(
      "lucide-circle-check",
      "text-burn-check-pass-fill",
    )
    expect(document.querySelector('[data-burn-check-tooltip-mark="notAssessed"]')).toHaveClass(
      "lucide-circle-minus",
      "text-burn-check-neutral",
    )
  })

  it("shows a usual cost figure without pill chrome", () => {
    render(
      <SessionStatusBar
        checks={ALL_PASSED}
        cost={{ totalUsd: 2.4, figureLabel: "Estimated cost" }}
      />,
    )
    const figure = screen.getByLabelText("Estimated cost $2.40")
    expect(figure.className).not.toContain("rounded-full")
    expect(figure.className).not.toContain("bg-label-tertiary/15")
  })

  it("wraps an unusual cost in the hot pill, at the usual cost's size", () => {
    render(
      <SessionStatusBar
        checks={ALL_PASSED}
        cost={{ totalUsd: 24, figureLabel: "Estimated cost", isHighCost: true }}
      />,
    )
    const figure = screen.getByLabelText("Estimated cost $24.00, higher than usual")
    expect(figure.className).toContain("type-footnote")
    expect(figure.className).toContain("font-mono")
    expect(figure.className).toContain("font-medium")
    expect(figure.className).toContain("rounded-full")
    expect(figure.className).toContain("bg-brand-tint")
  })

  it("keeps the hot cost pill in pass and fail rows alike", () => {
    const cost = { totalUsd: 24, figureLabel: "Estimated cost", isHighCost: true }
    const figureClasses = () =>
      screen.getByLabelText("Estimated cost $24.00, higher than usual").className

    const passing = render(<SessionStatusBar checks={ALL_PASSED} cost={cost} />)
    expect(figureClasses()).toContain("bg-brand-tint")

    passing.unmount()
    render(<SessionStatusBar checks={CHECKS} cost={cost} />)
    expect(figureClasses()).toContain("bg-brand-tint")
  })

  it("keeps a large limit share plain when its cost is not an outlier", () => {
    render(
      <SessionStatusBar
        checks={ALL_PASSED}
        limitBadge={{ label: "Estimated weekly share", percent: 5 }}
      />,
    )

    const figure = screen.getByLabelText("Estimated weekly share")
    expect(figure.className).not.toContain("rounded-full")
    expect(figure.className).not.toContain("bg-brand-tint")
    expect(figure.querySelector("svg")).toBeNull()
  })

  it("uses the shared cost-outlier treatment on a percentage figure", () => {
    render(
      <SessionStatusBar
        checks={ALL_PASSED}
        limitBadge={{ label: "Estimated weekly share", percent: 4.99 }}
        cost={{ totalUsd: 24, figureLabel: "Estimated cost", isHighCost: true }}
      />,
    )

    const figure = screen.getByLabelText("Estimated weekly share Higher than usual cost.")
    expect(figure).toHaveTextContent("5%")
    expect(figure.className).toContain("rounded-full")
    expect(figure.className).toContain("bg-brand-tint")
    expect(figure.querySelector("svg")).not.toBeNull()
  })

  it("keeps the cost-outlier flame when the dollar figure is hidden", () => {
    render(
      <SessionStatusBar
        checks={ALL_PASSED}
        cost={null}
        isHighCost
        limitBadge={{ label: "Estimated weekly share", percent: 1 }}
      />,
    )

    const figure = screen.getByLabelText("Estimated weekly share Higher than usual cost.")
    expect(figure).toHaveTextContent("1%")
    expect(figure.className).toContain("bg-brand-tint")
    expect(figure.querySelector("svg")).not.toBeNull()
    expect(screen.queryByLabelText(/Estimated cost/)).toBeNull()
  })

  it("keeps a displayed value below five percent plain when cost is usual", () => {
    render(
      <SessionStatusBar
        checks={ALL_PASSED}
        limitBadge={{ label: "Estimated weekly share", percent: 4.94 }}
      />,
    )

    const figure = screen.getByLabelText("Estimated weekly share")
    expect(figure).toHaveTextContent("4.9%")
    expect(figure.className).not.toContain("rounded-full")
    expect(figure.className).not.toContain("bg-brand-tint")
    expect(figure.querySelector("svg")).toBeNull()
  })

  it.each([
    [1.46, "1.5%"],
    [2.44, "2.4%"],
    [7.76, "7.8%"],
    [1.04, "1%"],
  ])("formats a %s limit share as %s", (percent, expected) => {
    render(
      <SessionStatusBar
        checks={ALL_PASSED}
        limitBadge={{ label: "Estimated weekly share", percent }}
      />,
    )

    expect(screen.getByText(expected)).toBeInTheDocument()
  })

  it("omits the cost figure when nothing priced the session", () => {
    render(<SessionStatusBar checks={ALL_PASSED} cost={null} />)
    expect(screen.queryByLabelText(/cost/)).toBeNull()
  })
})

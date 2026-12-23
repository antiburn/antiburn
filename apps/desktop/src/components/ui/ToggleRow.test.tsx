import { fireEvent, render, screen } from "@testing-library/react"
import { describe, expect, it, vi } from "vitest"

import { ToggleRow } from "./ToggleRow"

describe("ToggleRow", () => {
  it("names the switch after the row label so the label is never repeated", () => {
    render(
      <ToggleRow
        label="Scan on launch"
        description="Look for new sessions as soon as the app starts."
        checked={false}
        onChange={vi.fn()}
      />,
    )

    expect(screen.getByRole("switch", { name: "Scan on launch" })).toBeInTheDocument()
    // The visible label is the row's, not the switch's: exactly one node
    // carries the text, so a screen reader announces it once.
    expect(screen.getByText("Scan on launch").tagName).toBe("P")
    expect(
      screen.getByText("Look for new sessions as soon as the app starts."),
    ).toBeInTheDocument()
  })

  it("opens an explanation from an info button and keeps it on the switch", async () => {
    render(
      <ToggleRow
        label="Scan on launch"
        info="Looks for new sessions when the app starts."
        checked={false}
        onChange={vi.fn()}
      />,
    )

    expect(screen.getByRole("switch", { name: "Scan on launch" })).toHaveAccessibleDescription(
      "Looks for new sessions when the app starts.",
    )
    // A screen reader that reads the row must not read the explanation twice.
    expect(screen.getByText("Looks for new sessions when the app starts.")).not.toBeVisible()
    fireEvent.focus(screen.getByRole("button", { name: "About Scan on launch" }))
    expect(await screen.findByRole("tooltip")).toHaveTextContent(
      "Looks for new sessions when the app starts.",
    )
  })

  it("reports the next state on toggle", () => {
    const onChange = vi.fn()
    render(<ToggleRow label="Scan on launch" checked={false} onChange={onChange} />)

    fireEvent.click(screen.getByRole("switch", { name: "Scan on launch" }))
    expect(onChange).toHaveBeenCalledWith(true)
  })

  it("renders a checked row", () => {
    render(<ToggleRow label="Scan on launch" checked onChange={vi.fn()} />)

    expect(screen.getByRole("switch", { name: "Scan on launch" })).toBeChecked()
  })

  it("forwards the dimmed and disabled treatments", () => {
    const onChange = vi.fn()
    const { container } = render(
      <ToggleRow label="Scan on launch" checked onChange={onChange} dimmed disabled />,
    )

    expect(container.firstElementChild?.classList.contains("opacity-50")).toBe(true)
    const control = screen.getByRole("switch", { name: "Scan on launch" })
    expect(control).toBeDisabled()
    fireEvent.click(control)
    expect(onChange).not.toHaveBeenCalled()
  })

  it("shows the disabled reason from a hoverable switch wrapper", async () => {
    render(
      <ToggleRow
        label="Show in Dock"
        checked
        onChange={vi.fn()}
        disabled
        disabledTooltip="Turn on Show in menubar first."
      />,
    )

    const trigger = screen.getByRole("switch", { name: "Show in Dock" })
    expect(trigger).toHaveAttribute("aria-checked", "true")
    expect(trigger).toHaveAttribute("aria-disabled", "true")
    expect(trigger).toHaveAttribute("tabindex", "0")
    expect(trigger).toHaveClass("min-h-10")
    expect(trigger).toHaveAttribute("data-disabled-tooltip-trigger")
    expect(document.querySelector(".ui-switch")?.closest('[aria-hidden="true"]')).not.toBeNull()
    fireEvent.pointerMove(trigger, { pointerType: "mouse" })

    const tooltip = await screen.findByRole("tooltip")
    expect(tooltip).toHaveTextContent("Turn on Show in menubar first.")
    expect(tooltip).toHaveAttribute("data-side", "top")
  })
})

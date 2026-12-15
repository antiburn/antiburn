import { fireEvent, render, screen } from "@testing-library/react"
import { expect, it, vi } from "vitest"
import { SessionDetailBoundary } from "./SessionDetailBoundary"

it("keeps Retry disabled while waiting and renders the next analysis", () => {
  const onRetry = vi.fn()
  const analysis = { key: "session", payload: null, error: false }
  function BrokenDetail(): never {
    throw new Error("Failed to render session")
  }

  const { rerender } = render(
    <SessionDetailBoundary analysis={analysis} busy={false} onRetry={onRetry}>
      <BrokenDetail />
    </SessionDetailBoundary>,
    { onCaughtError: () => {} },
  )
  fireEvent.click(screen.getByRole("button", { name: "Retry" }))
  expect(onRetry).toHaveBeenCalledOnce()

  rerender(
    <SessionDetailBoundary analysis={analysis} busy onRetry={onRetry}>
      Session details
    </SessionDetailBoundary>,
  )
  const retry = screen.getByRole("button", { name: "Retry" })
  expect(retry).toBeDisabled()
  fireEvent.click(retry)
  expect(onRetry).toHaveBeenCalledOnce()

  rerender(
    <SessionDetailBoundary analysis={{ ...analysis }} busy={false} onRetry={onRetry}>
      Session details
    </SessionDetailBoundary>,
  )
  expect(screen.getByText("Session details")).toBeInTheDocument()
})

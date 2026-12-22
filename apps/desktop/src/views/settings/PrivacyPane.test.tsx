import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { beforeEach, expect, it, vi } from "vitest"

import { DEFAULT_SETTINGS } from "../../lib/ipc"
import type * as Ipc from "../../lib/ipc"
import { cloudAccountFixture } from "../../onboarding/__tests__/cloudAccountFixture"
import { PrivacyPane } from "./PrivacyPane"
import { CloudSession, cloudSettingsSessionOptions } from "../../onboarding/CloudSession"

const mocks = vi.hoisted(() => ({ confirm: vi.fn(), clearLocalIndex: vi.fn() }))
vi.mock("@tauri-apps/plugin-dialog", () => ({ confirm: mocks.confirm, save: vi.fn() }))
vi.mock("../../lib/ipc", async (importOriginal) => ({
  ...(await importOriginal<typeof Ipc>()),
  clearLocalIndex: mocks.clearLocalIndex,
}))

beforeEach(() => {
  mocks.confirm.mockReset()
  mocks.clearLocalIndex.mockReset().mockResolvedValue(2)
})

it.each([false, true])(
  "explains local data removal before clear-index approval=%s",
  async (approved) => {
    mocks.confirm.mockResolvedValue(approved)
    render(
      <PrivacyPane
        settings={DEFAULT_SETTINGS}
        loaded
        update={vi.fn()}
        info={null}
        cloudSession={new CloudSession(undefined, cloudSettingsSessionOptions)}
      />,
    )
    expect(screen.getByText(/without deleting your agents’ original files/)).toBeVisible()
    fireEvent.click(screen.getByRole("button", { name: "Clear index…" }))
    await waitFor(() => expect(mocks.confirm).toHaveBeenCalledOnce())
    const [message] = mocks.confirm.mock.calls[0] as [string]
    expect(message).toContain("Original transcript files are unchanged")
    expect(message).toContain("Preferences, scan folders, and repository choices are kept")
    expect(message).toContain("provider usage readings and local model check totals")
    expect(message).toContain("rediscover sessions active in the last 30 days")
    expect(message).not.toMatch(/SSH/i)
    await waitFor(() => expect(mocks.clearLocalIndex).toHaveBeenCalledTimes(approved ? 1 : 0))
  },
)

it("explains the same fixed retention limit as Sessions", () => {
  render(
    <PrivacyPane
      settings={DEFAULT_SETTINGS}
      loaded
      update={vi.fn()}
      info={null}
      cloudSession={new CloudSession(undefined, cloudSettingsSessionOptions)}
    />,
  )

  expect(screen.getByText("Local · 30 days")).toBeVisible()
  expect(screen.queryByText("Cloud · Unlimited")).not.toBeInTheDocument()
  expect(screen.getByText(/each session’s last activity/)).toHaveTextContent(
    "Original transcripts stay on disk.",
  )
})

it("hides stale Cloud retention after a failed account read until recovery", async () => {
  const { port } = cloudAccountFixture()
  const cloudSession = new CloudSession(port, cloudSettingsSessionOptions)
  render(
    <PrivacyPane
      settings={DEFAULT_SETTINGS}
      loaded
      update={vi.fn()}
      info={null}
      cloudSession={cloudSession}
    />,
  )
  expect(await screen.findByText("Cloud · Unlimited")).toBeVisible()
  vi.mocked(port.read).mockRejectedValue(new Error("Account unavailable"))
  await act(() => cloudSession.load())
  expect(screen.queryByText("Cloud · Unlimited")).not.toBeInTheDocument()
  expect(
    screen.queryByText(/Antiburn Cloud stores unlimited synced sessions/),
  ).not.toBeInTheDocument()
  expect(screen.getByText("Local · 30 days")).toBeVisible()
  vi.mocked(port.read).mockReset()
  await act(() => cloudSession.load())
  expect(screen.getByText("Cloud · Unlimited")).toBeVisible()
})

it("explains selected provider routing without changing saved settings", () => {
  const update = vi.fn()
  const { container } = render(
    <PrivacyPane
      settings={DEFAULT_SETTINGS}
      loaded
      update={update}
      info={null}
      cloudSession={new CloudSession(undefined, cloudSettingsSessionOptions)}
    />,
  )

  expect(container).toHaveTextContent(
    "Optional model-based checks can send private session content to your chosen provider.",
  )
  expect(screen.getByRole("button", { name: "Learn more about privacy" })).toBeVisible()
  expect(update).not.toHaveBeenCalled()
})

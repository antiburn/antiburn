import { act, render, screen, waitFor } from "@testing-library/react"
import { expect, it, vi } from "vitest"
import type { LocalToolsStatus } from "../lib/ipcPayloads"
import { CloudDev } from "./CloudDev"
import { CloudOnboarding } from "./CloudOnboarding"
import { CloudSession } from "./CloudSession"
import { cloudProjectFixture, localToolsStatus } from "./__tests__/cloudProjectFixtures"

const missingCli = { ...localToolsStatus("failed"), reason: "cli_unavailable" }

function renderCompletion(readTools: () => Promise<LocalToolsStatus>) {
  const fixture = cloudProjectFixture()
  fixture.emit({ syncEnabled: true, draft: { screen: "complete", folders: [] } })
  vi.mocked(fixture.port.localTools.read).mockImplementation(readTools)
  const session = new CloudSession(fixture.port, {
    analytics: false,
    projectMode: "onboarding",
  })
  const onOpenSettings = vi.fn<(pane: "cli") => Promise<void>>().mockResolvedValue(undefined)
  const onComplete = vi.fn()
  render(
    <CloudOnboarding
      session={session}
      analytics={false}
      onBack={vi.fn()}
      onComplete={onComplete}
      onOpenSettings={onOpenSettings}
    />,
  )
  return { ...fixture, session, onComplete, onOpenSettings }
}

async function expectGreenTitle(text: string) {
  const title = await screen.findByText(text, { selector: "strong" })
  expect(title).toBeVisible()
  expect(title).not.toHaveClass("text-system-red-text")
  expect(title.previousElementSibling).toHaveClass("lucide-check", "cloud-agent-tick")
}

it.each([
  { name: "pending setup", status: localToolsStatus("pending") },
  {
    name: "an unsupported platform",
    status: { ...localToolsStatus("unavailable"), reason: "unsupported_platform" },
  },
  { name: "an inconclusive setup failure", status: localToolsStatus("failed") },
  {
    name: "a CLI check without a confirmed failure",
    status: { ...localToolsStatus("unavailable"), reason: "cli_unavailable" },
  },
])("keeps Done available for $name without claiming installation", async ({ status }) => {
  const { session } = renderCompletion(async () => status)
  await waitFor(() => expect(session.getSnapshot().localTools).toBe(status))
  await expectGreenTitle("Ready to continue")
  expect(screen.getByText("You can check the CLI later in Settings.")).toBeVisible()
  expect(screen.queryByText("CLI installed")).not.toBeInTheDocument()
  expect(screen.queryByText("Skill installed")).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Open CLI settings" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Done" })).toBeEnabled()
})

it.each([
  {
    name: "a release CLI without a capability test or skill",
    status: localToolsStatus("installed"),
  },
  {
    name: "a skill conflict and missing PATH entry",
    status: {
      ...localToolsStatus("failed"),
      cliInstalled: true,
      cliTested: true,
      reason: "ownership_conflict",
      terminal: { command: "antiburn-dev", availability: "path_missing" },
    },
  },
  { name: "a confirmed CLI and skill", status: localToolsStatus("ready") },
  {
    name: "a conflicting terminal command",
    status: {
      ...localToolsStatus("ready"),
      terminal: { command: "antiburn-dev", availability: "link_conflict" },
    },
  },
  {
    name: "an unverified shell profile",
    status: {
      ...localToolsStatus("ready"),
      terminal: { command: "antiburn-dev", availability: "path_unverified" },
    },
  },
] as const)("shows a green installation check for $name", async ({ status }) => {
  renderCompletion(async () => status)
  await expectGreenTitle("CLI installed")
  if (status.skillInstalled) {
    expect(screen.getByText("Skill installed")).toBeVisible()
  } else {
    expect(screen.queryByText("Skill installed")).not.toBeInTheDocument()
    expect(screen.getByText("Antiburn manages updates.")).toBeVisible()
  }
  expect(
    screen.queryByText(/terminal|test passed|local agent ready|local integration is active/i),
  ).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Open CLI settings" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Done" })).toBeEnabled()
})

it("opens CLI settings for a confirmed missing CLI and leaves Done available", async () => {
  const { onComplete, onOpenSettings } = renderCompletion(async () => missingCli)
  const title = await screen.findByText("CLI needs repair", { selector: "strong" })
  expect(title).toHaveClass("text-system-red-text")
  expect(title.previousElementSibling).toHaveClass(
    "lucide-circle-alert",
    "text-system-red-text",
  )
  expect(title.parentElement?.querySelector(".cloud-agent-tick")).toBeNull()
  expect(title.parentElement).toHaveTextContent("Open CLI settings and choose Repair.")
  expect(title.parentElement).not.toHaveTextContent("Technical details")

  let rejectOpen!: (error: Error) => void
  onOpenSettings.mockReturnValueOnce(
    new Promise((_, reject) => {
      rejectOpen = reject
    }),
  )
  const settings = screen.getByRole("button", { name: "Open CLI settings" })
  const done = screen.getByRole("button", { name: "Done" })
  act(() => settings.click())
  expect(settings).toHaveAttribute("aria-disabled", "true")
  expect(done).toBeEnabled()
  act(() => settings.click())
  expect(onOpenSettings).toHaveBeenCalledOnce()
  expect(onOpenSettings).toHaveBeenCalledWith("cli")
  await act(async () => rejectOpen(new Error("Synthetic window failure")))
  const manualSteps = screen.getByText(
    "Settings didn't open. Choose Done, then open Settings → CLI.",
  )
  expect(manualSteps).toBeVisible()
  expect(screen.queryByText("Synthetic window failure")).not.toBeInTheDocument()
  expect(done).toBeEnabled()

  await act(async () => settings.click())
  expect(manualSteps).not.toBeInTheDocument()
  expect(onComplete).not.toHaveBeenCalled()
  await act(async () => done.click())
  expect(onComplete).toHaveBeenCalledOnce()
})

it("keeps the green installation check and shows repair guidance when the CLI test fails", async () => {
  renderCompletion(async () => ({
    ...localToolsStatus("failed"),
    cliInstalled: true,
    reason: "cli_test_failed",
  }))
  await expectGreenTitle("CLI installed")
  expect(screen.getByText("CLI test failed.")).toBeVisible()
  expect(screen.getByRole("group", { name: "Setup status" })).toHaveTextContent(
    "CLI test failed. Open CLI settings, expand Technical details, then choose Repair.",
  )
  expect(screen.getByRole("button", { name: "Open CLI settings" })).toBeEnabled()
  expect(
    screen.queryByText(/local tools ready|test passed|skill installed/i),
  ).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Done" })).toBeEnabled()
})

it("shows manual repair steps and Done in the read-only Cloud Dev preview", async () => {
  vi.stubGlobal("__ANTIBURN_CLOUD_DEV__", "complete-failed")
  try {
    render(<CloudDev />)
    expect(await screen.findByText("In Settings → CLI, choose Repair.")).toBeVisible()
    expect(screen.getByText("CLI needs repair")).toBeVisible()
    expect(screen.queryByRole("button", { name: "Open CLI settings" })).not.toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Done" })).toBeEnabled()
  } finally {
    vi.unstubAllGlobals()
  }
})

it("settles tool setup from events without account or folder refreshes", async () => {
  const { port, ongoing, emitLocalTools } = renderCompletion(async () =>
    localToolsStatus("pending"),
  )
  await waitFor(() => expect(ongoing.groups).toHaveBeenCalledOnce())
  await expectGreenTitle("Ready to continue")
  act(() => emitLocalTools(localToolsStatus("ready", 1)))
  act(() => emitLocalTools(localToolsStatus("pending", 0)))
  await expectGreenTitle("CLI installed")
  act(() => emitLocalTools(localToolsStatus("pending", 2)))
  await expectGreenTitle("Ready to continue")
  act(() => emitLocalTools({ ...missingCli, revision: 3 }))
  act(() => emitLocalTools(localToolsStatus("ready", 1)))
  expect(screen.getByText("CLI needs repair")).toBeVisible()
  expect(port.read).toHaveBeenCalledOnce()
  expect(port.localTools.read).toHaveBeenCalledOnce()
  expect(ongoing.groups).toHaveBeenCalledOnce()
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(screen.queryByRole("button", { name: "Refresh folders" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Done" })).toBeEnabled()
})

it("does not restore installation from an older query after a missing CLI event", async () => {
  let finish!: (status: LocalToolsStatus) => void
  const { port, emitLocalTools } = renderCompletion(
    () =>
      new Promise((resolve) => {
        finish = resolve
      }),
  )
  await waitFor(() => expect(port.localTools.read).toHaveBeenCalledOnce())
  act(() => emitLocalTools({ ...missingCli, revision: 1 }))
  await act(async () => finish(localToolsStatus("ready")))
  expect(screen.getByText("CLI needs repair")).toBeVisible()
  expect(screen.queryByText("CLI installed")).not.toBeInTheDocument()
})

it("shows a newer confirmed failure after a ready event", async () => {
  let finish!: (status: LocalToolsStatus) => void
  const { port, emitLocalTools } = renderCompletion(
    () =>
      new Promise((resolve) => {
        finish = resolve
      }),
  )
  await waitFor(() => expect(port.localTools.read).toHaveBeenCalledOnce())
  act(() => emitLocalTools(localToolsStatus("ready", 5)))
  await expectGreenTitle("CLI installed")
  await act(async () => finish({ ...missingCli, revision: 6 }))
  act(() => emitLocalTools(localToolsStatus("ready", 5)))
  expect(screen.getByText("CLI needs repair")).toBeVisible()
  expect(screen.queryByText("CLI installed")).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Done" })).toBeEnabled()
})

it("keeps the completion check visible before a first result and after a read error", async () => {
  let fail!: (error: Error) => void
  const { port } = renderCompletion(
    () =>
      new Promise((_, reject) => {
        fail = reject
      }),
  )
  await waitFor(() => expect(port.localTools.read).toHaveBeenCalledOnce())
  await expectGreenTitle("Ready to continue")
  await act(async () => fail(new Error("Synthetic private diagnostic")))
  await expectGreenTitle("Ready to continue")
  expect(screen.getByText("You can check the CLI later in Settings.")).toBeVisible()
  expect(
    screen.queryByText(/Synthetic private diagnostic|CLI installed/),
  ).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Done" })).toBeEnabled()
})

it("keeps the last confirmed installation after a status read fails", async () => {
  const { port, session } = renderCompletion(async () => localToolsStatus("ready"))
  await screen.findByText("CLI installed")
  vi.mocked(port.localTools.read).mockRejectedValueOnce(new Error("Synthetic read failure"))
  await act(async () => session.load())
  expect(port.localTools.read).toHaveBeenCalledTimes(2)
  await expectGreenTitle("CLI installed")
  expect(screen.getByText("Skill installed")).toBeVisible()
  expect(screen.getByRole("button", { name: "Done" })).toBeEnabled()
})

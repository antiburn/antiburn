import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { beforeEach, expect, it, vi } from "vitest"
import { emptyCloudSnapshot, type CloudSnapshot, type CloudWorkspace } from "../lib/cloud"
import { CloudOnboarding } from "./CloudOnboarding"
import { cloudProjectFixture, ongoingStatus } from "./__tests__/cloudProjectFixtures"

const analytics = vi.hoisted(() => ({ action: vi.fn(), view: vi.fn() }))
vi.mock("../lib/onboardingAnalytics", () => ({
  noteCloudAction: analytics.action,
  noteCloudScreenViewed: analytics.view,
}))

beforeEach(() => vi.clearAllMocks())

function fixture(patch: Partial<CloudSnapshot> = {}) {
  const fixture = cloudProjectFixture()
  fixture.emit({
    grantId: "synthetic-grant",
    grantExpiresAt: 10_000,
    ...patch,
  })
  return fixture
}

it("offers folder selection or local completion after sign-in without another browser step", async () => {
  const { port, ongoing } = fixture({
    draft: { screen: "identity", folders: [] },
  })
  const done = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  await screen.findByRole("heading", { name: "You’re signed in to antiburn" })
  expect(screen.getByRole("button", { name: "Continue to folders" })).toBeEnabled()
  expect(screen.queryByRole("button", { name: /setup in browser/i })).not.toBeInTheDocument()
  expect(screen.queryByRole("textbox")).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole("button", { name: "Continue locally" }))
  expect(done).toHaveBeenCalledOnce()
  expect(port.save).not.toHaveBeenCalled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("shows the signed-in avatar and keeps the verified mark and focus on image failure", async () => {
  const avatarUrl = "https://avatars.githubusercontent.com/u/42?v=4"
  const { port } = fixture({
    identity: { id: "account", login: "Example", avatarUrl },
    draft: { screen: "identity", folders: [] },
  })
  const { container } = render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const heading = await screen.findByRole("heading", { name: "You’re signed in to antiburn" })
  const avatar = container.querySelector(".cloud-identity-icon img")!
  expect(avatar).toHaveAttribute("src", avatarUrl)
  fireEvent.load(avatar)
  expect(avatar).toBeVisible()
  fireEvent.error(avatar)
  expect(avatar).not.toBeInTheDocument()
  expect(container.querySelector(".cloud-identity-icon > svg")).toBeVisible()
  expect(container.querySelector(".cloud-verified")).toBeVisible()
  expect(heading).toHaveFocus()
})

it("explains why folders are unavailable without a verified Personal workspace", async () => {
  const { port, ongoing } = fixture({
    destination: null,
    draft: { screen: "identity", folders: [] },
  })
  const done = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  await screen.findByRole("heading", { name: "You’re signed in to antiburn" })
  expect(screen.getByRole("status")).toHaveTextContent(
    "Desktop could not verify your Personal workspace.",
  )
  const next = screen.getByRole("button", { name: "Continue to folders" })
  expect(next).toHaveAttribute("aria-disabled", "true")
  fireEvent.click(next)
  expect(port.workspaces).not.toHaveBeenCalled()
  expect(port.save).not.toHaveBeenCalled()

  fireEvent.click(screen.getByRole("button", { name: "Continue locally" }))
  expect(done).toHaveBeenCalledOnce()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("lets Back leave folders when a setup error prevents saving the draft", async () => {
  const { port } = fixture({
    draft: { screen: "folders", folders: [] },
    setupError: "Folders are unavailable.",
  })
  const onBack = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={onBack} onComplete={vi.fn()} />)
  await screen.findByRole("heading", { name: "Choose sources for antiburn" })
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  await waitFor(() => expect(onBack).toHaveBeenCalledOnce())
  expect(port.save).not.toHaveBeenCalled()
})

it("lets Back leave folders when saving the draft fails", async () => {
  const { port, ongoing } = fixture()
  vi.mocked(port.save).mockRejectedValueOnce(new Error("Could not save Cloud setup."))
  const onBack = vi.fn()
  render(<CloudOnboarding port={port} onBack={onBack} onComplete={vi.fn()} />)
  await screen.findByRole("heading", { name: "Choose sources for antiburn" })
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  await waitFor(() => expect(onBack).toHaveBeenCalledOnce())
  expect(port.save).toHaveBeenCalledOnce()
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(analytics.action).toHaveBeenCalledExactlyOnceWith("folders", "back")
})

it("returns from folders to sign-in when the account needs reauthentication", async () => {
  const { port, emit, ongoing } = fixture({ status: "reauth_required" })
  const onBack = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={onBack} onComplete={vi.fn()} />)
  await screen.findByRole("heading", { name: "Choose sources for antiburn" })
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  expect(await screen.findByRole("button", { name: "Sign in with GitHub" })).toBeEnabled()
  expect(screen.getByText("Sign in again to use Antiburn Cloud.")).toBeVisible()

  act(() => emit({ status: "reauth_required" }))
  expect(screen.getByRole("button", { name: "Sign in with GitHub" })).toBeEnabled()
  act(() => emit({ status: "signed_in" }))
  expect(screen.getByRole("heading", { name: "You’re signed in to antiburn" })).toHaveFocus()
  expect(screen.getByRole("button", { name: "Continue to folders" })).toBeEnabled()
  expect(onBack).not.toHaveBeenCalled()
  expect(port.save).not.toHaveBeenCalled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it.each(["before", "after"])(
  "reopens folders when the save event arrives %s its reply after a workspace check event",
  async (eventOrder) => {
    const personal: CloudWorkspace = {
      id: "synthetic-personal",
      name: "Personal",
      kind: "personal",
    }
    const { port, emit, ongoing } = fixture({ destination: null })
    const workspaces = vi
      .fn<NonNullable<typeof port.workspaces>>()
      .mockResolvedValue([personal])
    port.workspaces = workspaces
    const onBack = vi.fn()
    render(
      <CloudOnboarding port={port} analytics={false} onBack={onBack} onComplete={vi.fn()} />,
    )
    await screen.findByRole("heading", { name: "Choose sources for antiburn" })
    fireEvent.click(screen.getByRole("button", { name: "Back" }))
    expect(await screen.findByRole("status")).toHaveTextContent(
      "Desktop could not verify your Personal workspace.",
    )
    expect(port.save).not.toHaveBeenCalled()

    act(() => emit({ destination: personal }))
    await waitFor(() => expect(workspaces).toHaveBeenCalledOnce())
    workspaces.mockImplementationOnce(async () => {
      emit({ accessUpdateAvailable: true })
      return [personal]
    })
    const saved: CloudSnapshot = { ...(await port.read()), accessUpdateAvailable: false }
    vi.mocked(port.save).mockImplementationOnce(async (draft) => {
      if (eventOrder === "before") emit({ ...saved, draft })
      return { ...saved, draft }
    })
    const next = screen.getByRole("button", { name: "Continue to folders" })
    expect(next).toBeEnabled()
    fireEvent.click(next)
    await screen.findByRole("heading", { name: "Choose sources for antiburn" })
    if (eventOrder === "after") act(() => emit(saved))
    expect(screen.getByRole("heading", { name: "Choose sources for antiburn" })).toBeVisible()
    expect(workspaces).toHaveBeenCalledTimes(2)
    expect(port.save).toHaveBeenCalledExactlyOnceWith(
      { screen: "folders", folders: [] },
      { accountId: "synthetic-account", destinationId: personal.id },
      false,
      { grantId: "synthetic-grant", grantExpiresAt: 10_000 },
    )
    expect(onBack).not.toHaveBeenCalled()
    expect(ongoing.enable).not.toHaveBeenCalled()
  },
)

it("leaves access upgrades to Settings for an incomplete grant", async () => {
  const { port, emit } = cloudProjectFixture()
  const begin = vi.spyOn(port, "begin").mockResolvedValue(await port.read())
  emit({ accessUpdateAvailable: true, draft: { screen: "identity", folders: [] } })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  await screen.findByRole("heading", { name: "You’re signed in to antiburn" })
  expect(screen.queryByRole("button", { name: "Update device access" })).toBeNull()
  expect(screen.getByRole("button", { name: "Continue to folders" })).toBeEnabled()

  act(() =>
    emit({
      ...emptyCloudSnapshot,
      authEnabled: true,
      identity: null,
      status: "signed_out",
      accessUpdate: "waiting",
    }),
  )
  expect(screen.getByRole("heading", { name: "Sign in to Antiburn" })).toBeVisible()
  expect(screen.queryByRole("button", { name: "Cancel access update" })).toBeNull()
  expect(screen.getByRole("status")).toHaveTextContent("open Settings to cancel")
  expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
  act(() => emit({ accessUpdate: null }))
  fireEvent.click(screen.getByRole("button", { name: "Sign in with GitHub" }))
  await waitFor(() => expect(begin).toHaveBeenCalledExactlyOnceWith(undefined))
})

it("waits for a fresh workspace list before showing folder choices", async () => {
  const { port, ongoing } = fixture({
    draft: { screen: "identity", folders: [] },
  })
  const personal: CloudWorkspace = {
    id: "synthetic-personal",
    name: "Personal",
    kind: "personal",
  }
  const team: CloudWorkspace = { id: "synthetic-team", name: "Example Team", kind: "team" }
  let resolveWorkspaces!: (result: CloudWorkspace[]) => void
  const response = new Promise<CloudWorkspace[]>((resolve) => {
    resolveWorkspaces = resolve
  })
  const workspaces = vi.fn<NonNullable<typeof port.workspaces>>().mockResolvedValue([personal])
  port.workspaces = workspaces
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const next = await screen.findByRole("button", { name: "Continue to folders" })
  await waitFor(() => expect(workspaces).toHaveBeenCalledOnce())

  workspaces.mockResolvedValue([personal, team]).mockReturnValueOnce(response)
  vi.useFakeTimers()
  try {
    fireEvent.click(next)
    await act(() => vi.advanceTimersByTimeAsync(16_000))
    expect(next).toHaveAttribute("aria-disabled", "true")
    expect(port.save).not.toHaveBeenCalled()
    expect(screen.queryByRole("button", { name: "Start syncing" })).not.toBeInTheDocument()
  } finally {
    vi.useRealTimers()
  }

  await act(async () => resolveWorkspaces([personal, team]))
  expect(await screen.findByRole("button", { name: "Start syncing" })).toBeVisible()
  expect(await screen.findByRole("option", { name: "Example Team" })).toBeInTheDocument()
  expect(workspaces).toHaveBeenLastCalledWith({
    accountId: "synthetic-account",
    destinationId: personal.id,
  })
  expect(port.save).toHaveBeenCalledExactlyOnceWith(
    { screen: "folders", folders: [] },
    { accountId: "synthetic-account", destinationId: personal.id },
    false,
    { grantId: "synthetic-grant", grantExpiresAt: 10_000 },
  )
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("keeps the signed-in screen and retries the workspace check", async () => {
  const { port } = fixture({ draft: { screen: "identity", folders: [] } })
  const personal: CloudWorkspace = {
    id: "synthetic-personal",
    name: "Personal",
    kind: "personal",
  }
  const workspaces = vi.fn<NonNullable<typeof port.workspaces>>().mockResolvedValue([personal])
  port.workspaces = workspaces
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const next = await screen.findByRole("button", { name: "Continue to folders" })
  await waitFor(() => expect(workspaces).toHaveBeenCalledOnce())
  workspaces.mockRejectedValueOnce(new Error("Could not verify Cloud workspaces."))
  fireEvent.click(next)
  expect(await screen.findByRole("alert")).toHaveTextContent("Try again")
  expect(screen.getByRole("heading", { name: "You’re signed in to antiburn" })).toBeVisible()
  expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
  expect(next).toBeEnabled()
  expect(port.save).not.toHaveBeenCalled()
  fireEvent.click(next)
  expect(await screen.findByRole("button", { name: "Start syncing" })).toBeVisible()
  expect(port.save).toHaveBeenCalledOnce()
})

it("offers sign-in instead of retrying an unauthorized workspace check", async () => {
  const { port, emit } = fixture({ draft: { screen: "identity", folders: [] } })
  const workspaces = vi
    .fn<NonNullable<typeof port.workspaces>>()
    .mockResolvedValue([{ id: "synthetic-personal", name: "Personal", kind: "personal" }])
  port.workspaces = workspaces
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const next = await screen.findByRole("button", { name: "Continue to folders" })
  await waitFor(() => expect(workspaces).toHaveBeenCalledOnce())
  workspaces.mockImplementationOnce(async () => {
    emit({ status: "reauth_required", identity: null, destination: null })
    throw new Error("Cloud workspace sign-in required.")
  })
  fireEvent.click(next)
  expect(await screen.findByText("Sign in again to use Antiburn Cloud.")).toBeVisible()
  expect(screen.getByRole("button", { name: "Sign in with GitHub" })).toBeEnabled()
  expect(workspaces).toHaveBeenCalledTimes(2)
  expect(port.save).not.toHaveBeenCalled()
})

it("ignores a workspace list from a replaced grant", async () => {
  const { port, emit } = fixture({ draft: { screen: "identity", folders: [] }, grantId: "old" })
  const personal: CloudWorkspace = {
    id: "synthetic-personal",
    name: "Personal",
    kind: "personal",
  }
  const workspaces = vi.fn<NonNullable<typeof port.workspaces>>().mockResolvedValue([personal])
  port.workspaces = workspaces
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const next = await screen.findByRole("button", { name: "Continue to folders" })
  await waitFor(() => expect(workspaces).toHaveBeenCalledOnce())

  let resolveWorkspaces!: (result: CloudWorkspace[]) => void
  workspaces.mockReturnValueOnce(new Promise((resolve) => (resolveWorkspaces = resolve)))
  fireEvent.click(next)
  await waitFor(() => expect(workspaces).toHaveBeenCalledTimes(2))
  act(() => emit({ grantId: "replacement" }))
  await act(async () => resolveWorkspaces([personal]))

  expect(port.save).not.toHaveBeenCalled()
  expect(next).toBeEnabled()
  expect(screen.queryByRole("button", { name: "Start syncing" })).not.toBeInTheDocument()
})

it("does not claim syncing when capture is unavailable on the platform", async () => {
  const { port, ongoing } = fixture({ captureEnabled: false })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(await screen.findByText("Uploads are unavailable on this device.")).toBeVisible()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("names unsupported capture after a fresh connection without trying to save navigation", async () => {
  const { port, ongoing } = fixture({
    captureEnabled: false,
    setupError: "Desktop capture is not supported on this platform.",
    draft: { screen: "handoff", folders: [] },
  })
  const save = vi.spyOn(port, "save")
  const done = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  expect(
    await screen.findByText(/Desktop capture is not supported on this platform/),
  ).toBeVisible()
  fireEvent.click(screen.getByRole("button", { name: "Continue locally" }))
  expect(done).toHaveBeenCalledOnce()
  expect(save).not.toHaveBeenCalled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("allows local completion while configured Cloud is offline", async () => {
  const { port, ongoing } = fixture({ status: "offline", identity: null, destination: null })
  const done = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  fireEvent.click(await screen.findByRole("button", { name: "Continue locally" }))
  expect(done).toHaveBeenCalledOnce()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("records a local choice without reporting upload consent", async () => {
  const { port, ongoing } = fixture()
  render(<CloudOnboarding port={port} onBack={vi.fn()} onComplete={vi.fn()} />)
  fireEvent.click(await screen.findByRole("button", { name: "Continue locally" }))
  expect(analytics.action).toHaveBeenCalledExactlyOnceWith("folders", "use_locally")
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("cancels only the pending browser attempt before local completion", async () => {
  const { port, ongoing } = fixture({ status: "waiting", identity: null, destination: null })
  port.cancel = vi.fn(async () => ({
    ...emptyCloudSnapshot,
    authEnabled: true,
    status: "cancelled" as const,
  }))
  const done = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  expect(
    await screen.findByText("Complete sign-in in your browser, then return here."),
  ).toBeVisible()
  expect(screen.getByRole("button", { name: "Cancel sign-in" })).toBeEnabled()
  fireEvent.click(screen.getByRole("button", { name: "Continue locally" }))
  await waitFor(() => expect(done).toHaveBeenCalledOnce())
  expect(port.cancel).toHaveBeenCalledOnce()
  expect(ongoing.setEnabled).not.toHaveBeenCalled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("waits for sign-in verification after the browser returns", async () => {
  const { port } = fixture({ status: "returned", identity: null, destination: null })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(await screen.findByText("Approval received. Checking your sign-in…")).toBeVisible()
  expect(screen.queryByRole("button", { name: "Sign in with GitHub" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
})

it("shows current Desktop sync status without submitting consent on reopen", async () => {
  const { port, ongoing, emitSync } = fixture({
    syncEnabled: true,
    draft: { screen: "complete", folders: [] },
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  await waitFor(() => expect(screen.getByRole("button", { name: "Done" })).toBeEnabled())
  act(() => emitSync(ongoingStatus({ status: "syncing", queuedCount: 2 })))
  expect(screen.getByRole("heading", { name: "Syncing your sessions" })).toBeVisible()
  expect(screen.getByRole("button", { name: "Done" })).toBeEnabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(ongoing.setProject).not.toHaveBeenCalled()
})

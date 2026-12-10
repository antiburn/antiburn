import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { beforeEach, expect, it, vi } from "vitest"
import { emptyCloudSnapshot, type CloudSnapshot, type CloudWorkspace } from "../lib/cloud"
import { CloudOnboarding } from "./CloudOnboarding"
import { cloudAccountFixture } from "./__tests__/cloudAccountFixture"
import { createCloudDevPort } from "./cloudDevPort"

const analytics = vi.hoisted(() => ({ action: vi.fn(), view: vi.fn() }))
vi.mock("@tauri-apps/api/path", () => ({ homeDir: async () => "/Users/fixture" }))
vi.mock("../lib/onboardingAnalytics", () => ({
  noteCloudAction: analytics.action,
  noteCloudScreenViewed: analytics.view,
}))

beforeEach(() => vi.clearAllMocks())

function fixture(patch: Partial<CloudSnapshot> = {}) {
  const fixture = cloudAccountFixture()
  fixture.emit({
    grantId: "synthetic-grant",
    grantExpiresAt: 10_000,
    ...patch,
  })
  return fixture
}

it("offers folder selection or local completion after sign-in without another browser step", async () => {
  const { port } = fixture({
    draft: { screen: "identity" },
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
})

it("shows the signed-in avatar and keeps the verified mark and focus on image failure", async () => {
  const avatarUrl = "https://avatars.githubusercontent.com/u/42?v=4"
  const { port } = fixture({
    identity: { id: "account", login: "Example", avatarUrl },
    draft: { screen: "identity" },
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
  const { port } = fixture({
    destination: null,
    draft: { screen: "identity" },
  })
  const done = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  await screen.findByRole("heading", { name: "You’re signed in to antiburn" })
  expect(screen.getByRole("status")).toHaveTextContent(
    "Desktop could not verify your Personal workspace.",
  )
  expect(screen.getByRole("button", { name: "Check again" })).toBeEnabled()
  expect(port.workspaces).not.toHaveBeenCalled()
  expect(port.save).not.toHaveBeenCalled()

  fireEvent.click(screen.getByRole("button", { name: "Continue locally" }))
  expect(done).toHaveBeenCalledOnce()
})

it("lets Back leave folders when the account has no workspace binding", async () => {
  const { port } = fixture({
    draft: { screen: "folders" },
    destination: null,
  })
  const onBack = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={onBack} onComplete={vi.fn()} />)
  await screen.findByRole("heading", { name: "Cloud folder setup is unavailable" })
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  await waitFor(() => expect(onBack).toHaveBeenCalledOnce())
  expect(port.save).not.toHaveBeenCalled()
})

it("lets Back leave folders when saving the draft fails", async () => {
  const { port } = fixture()
  vi.mocked(port.save).mockRejectedValueOnce(new Error("Could not save Cloud setup."))
  const onBack = vi.fn()
  render(<CloudOnboarding port={port} onBack={onBack} onComplete={vi.fn()} />)
  await screen.findByRole("heading", { name: "Cloud folder setup is unavailable" })
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  await waitFor(() => expect(onBack).toHaveBeenCalledOnce())
  expect(port.save).toHaveBeenCalledOnce()
  expect(analytics.action).toHaveBeenCalledExactlyOnceWith("folders", "back")
})

it("keeps the folder draft, focus, and scroll when a background account event cannot read setup", async () => {
  const { port, emit } = fixture()
  port.folderSync = createCloudDevPort("empty", async () => "/Example/Project").folderSync!
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )

  fireEvent.click(await screen.findByRole("button", { name: "Add folder" }))
  const workspace = await screen.findByRole("button", {
    name: "Workspace for Project, Personal",
  })
  const viewport = screen.getByRole("region", { name: "Folders to sync and suggestions" })
  viewport.scrollTop = 80
  workspace.focus()

  act(() => emit({ setupError: "Could not read Cloud setup.", draft: { screen: "handoff" } }))
  expect(workspace).toBeVisible()
  expect(workspace).toHaveFocus()
  expect(viewport.scrollTop).toBe(80)

  act(() => emit({ setupError: null, draft: { screen: "folders" } }))
  expect(screen.getByRole("button", { name: "Workspace for Project, Personal" })).toBe(
    workspace,
  )
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled()
})

it("returns from folders to sign-in when the account needs reauthentication", async () => {
  const { port, emit } = fixture()
  const onBack = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={onBack} onComplete={vi.fn()} />)
  await screen.findByRole("heading", { name: "Cloud folder setup is unavailable" })
  act(() => emit({ status: "reauth_required", identity: null, destination: null }))
  expect(await screen.findByRole("button", { name: "Sign in with GitHub" })).toBeEnabled()
  expect(screen.getByText("Sign in again to use Antiburn Cloud.")).toBeVisible()

  act(() => emit({ status: "reauth_required" }))
  expect(screen.getByRole("button", { name: "Sign in with GitHub" })).toBeEnabled()
  act(() =>
    emit({
      status: "signed_in",
      identity: { id: "synthetic-account", login: "Example" },
      destination: { id: "synthetic-personal", kind: "personal", name: "Personal" },
      draft: { screen: "identity" },
    }),
  )
  expect(screen.getByRole("heading", { name: "You’re signed in to antiburn" })).toHaveFocus()
  expect(screen.getByRole("button", { name: "Continue to folders" })).toBeEnabled()
  expect(onBack).not.toHaveBeenCalled()
  expect(port.save).not.toHaveBeenCalled()
})

it("leaves access upgrades to Settings for an incomplete grant", async () => {
  const { port, emit } = cloudAccountFixture()
  const begin = vi.spyOn(port, "begin").mockResolvedValue(await port.read())
  emit({ accessUpdateAvailable: true, draft: { screen: "identity" } })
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
  const { port } = fixture({
    draft: { screen: "identity" },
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
  expect(workspaces).not.toHaveBeenCalled()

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
  expect(
    await screen.findByRole("heading", { name: "Cloud folder setup is unavailable" }),
  ).toBeVisible()
  expect(workspaces).toHaveBeenLastCalledWith({
    accountId: "synthetic-account",
    destinationId: personal.id,
  })
  expect(port.save).toHaveBeenCalledExactlyOnceWith(
    { screen: "folders" },
    { accountId: "synthetic-account", destinationId: personal.id },
    { grantId: "synthetic-grant", grantExpiresAt: 10_000 },
  )
})

it("keeps the signed-in screen and retries the workspace check", async () => {
  const { port } = fixture({ draft: { screen: "identity" } })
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
  expect(workspaces).not.toHaveBeenCalled()
  workspaces.mockRejectedValueOnce(new Error("Could not verify Cloud workspaces."))
  fireEvent.click(next)
  expect(await screen.findByRole("alert")).toHaveTextContent("Try again")
  expect(screen.getByRole("heading", { name: "You’re signed in to antiburn" })).toBeVisible()
  expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
  expect(next).toBeEnabled()
  expect(port.save).not.toHaveBeenCalled()
  fireEvent.click(next)
  expect(
    await screen.findByRole("heading", { name: "Cloud folder setup is unavailable" }),
  ).toBeVisible()
  expect(port.save).toHaveBeenCalledOnce()
})

it("offers sign-in instead of retrying an unauthorized workspace check", async () => {
  const { port, emit } = fixture({ draft: { screen: "identity" } })
  const workspaces = vi
    .fn<NonNullable<typeof port.workspaces>>()
    .mockResolvedValue([{ id: "synthetic-personal", name: "Personal", kind: "personal" }])
  port.workspaces = workspaces
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const next = await screen.findByRole("button", { name: "Continue to folders" })
  expect(workspaces).not.toHaveBeenCalled()
  workspaces.mockImplementationOnce(async () => {
    emit({ status: "reauth_required", identity: null, destination: null })
    throw new Error("Cloud workspace sign-in required.")
  })
  fireEvent.click(next)
  expect(await screen.findByText("Sign in again to use Antiburn Cloud.")).toBeVisible()
  expect(screen.getByRole("button", { name: "Sign in with GitHub" })).toBeEnabled()
  expect(workspaces).toHaveBeenCalledOnce()
  expect(port.save).not.toHaveBeenCalled()
})

it("ignores a workspace list from a replaced grant", async () => {
  const { port, emit } = fixture({ draft: { screen: "identity" }, grantId: "old" })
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
  expect(workspaces).not.toHaveBeenCalled()

  let resolveWorkspaces!: (result: CloudWorkspace[]) => void
  workspaces.mockReturnValueOnce(new Promise((resolve) => (resolveWorkspaces = resolve)))
  fireEvent.click(next)
  await waitFor(() => expect(workspaces).toHaveBeenCalledOnce())
  act(() => emit({ grantId: "replacement" }))
  await act(async () => resolveWorkspaces([personal]))

  expect(port.save).not.toHaveBeenCalled()
  expect(next).toBeEnabled()
  expect(screen.queryByRole("button", { name: "Start syncing" })).not.toBeInTheDocument()
})

it("allows local completion while configured Cloud is offline", async () => {
  const { port } = fixture({ status: "offline", identity: null, destination: null })
  const done = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  fireEvent.click(await screen.findByRole("button", { name: "Continue locally" }))
  expect(done).toHaveBeenCalledOnce()
})

it("records a local choice without reporting upload consent", async () => {
  const { port } = fixture()
  render(<CloudOnboarding port={port} onBack={vi.fn()} onComplete={vi.fn()} />)
  fireEvent.click(await screen.findByRole("button", { name: "Continue locally" }))
  expect(analytics.action).toHaveBeenCalledExactlyOnceWith("folders", "use_locally")
})

it("cancels only the pending browser attempt before local completion", async () => {
  const { port } = fixture({ status: "waiting", identity: null, destination: null })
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
})

it("finishes locally when cancelling a pending browser approval fails", async () => {
  const { port } = fixture({ status: "waiting", identity: null, destination: null })
  vi.mocked(port.cancel).mockRejectedValueOnce(new Error("browser cancellation unavailable"))
  const done = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  await screen.findByRole("button", { name: "Cancel sign-in" })
  fireEvent.click(screen.getByRole("button", { name: "Continue locally" }))
  await waitFor(() => expect(done).toHaveBeenCalledOnce())
  expect(port.cancel).toHaveBeenCalledOnce()
  expect(port.save).not.toHaveBeenCalled()
})

it("waits for sign-in verification after the browser returns", async () => {
  const { port } = fixture({ status: "returned", identity: null, destination: null })
  vi.mocked(port.cancel).mockImplementationOnce(() => new Promise(() => {}))
  const done = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  expect(await screen.findByText("Approval received. Checking your sign-in…")).toBeVisible()
  expect(screen.queryByRole("button", { name: "Sign in with GitHub" })).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole("button", { name: "Continue locally" }))
  expect(port.cancel).toHaveBeenCalledOnce()
  expect(done).toHaveBeenCalledOnce()
})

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

const reconnectingAccount: Partial<CloudSnapshot> = {
  ...emptyCloudSnapshot,
  authEnabled: true,
  status: "offline",
  reconnecting: true,
  destination: null,
  grantId: null,
  grantExpiresAt: null,
}

it("offers folder selection and Back after sign-in without another browser step", async () => {
  const { port } = fixture({
    draft: { screen: "identity" },
  })
  const done = vi.fn()
  const onBack = vi.fn()
  render(<CloudOnboarding port={port} onBack={onBack} onComplete={done} />)
  await screen.findByRole("heading", { name: "You’re signed in to Antiburn" })
  expect(screen.getByRole("button", { name: "Continue to folders" })).toBeEnabled()
  expect(screen.queryByRole("button", { name: /setup in browser/i })).not.toBeInTheDocument()
  expect(screen.queryByRole("textbox")).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Continue locally" })).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  expect(onBack).toHaveBeenCalledOnce()
  expect(analytics.action).toHaveBeenCalledExactlyOnceWith("identity", "back")
  expect(done).not.toHaveBeenCalled()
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
  const heading = await screen.findByRole("heading", { name: "You’re signed in to Antiburn" })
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
  const onBack = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={onBack} onComplete={vi.fn()} />)
  await screen.findByRole("heading", { name: "You’re signed in to Antiburn" })
  expect(screen.getByRole("status")).toHaveTextContent(
    "Desktop could not verify your Personal workspace.",
  )
  expect(screen.getByRole("button", { name: "Check again" })).toBeEnabled()
  expect(port.workspaces).not.toHaveBeenCalled()
  expect(port.save).not.toHaveBeenCalled()

  expect(screen.queryByRole("button", { name: "Continue locally" })).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  expect(onBack).toHaveBeenCalledOnce()
})

it("returns focus to the identity heading when the workspace becomes available", async () => {
  const { port, emit } = fixture({ draft: { screen: "identity" } })
  const { destination } = await port.read()
  emit({ destination: null })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const check = await screen.findByRole("button", { name: "Check again" })
  check.focus()
  act(() => emit({ destination: destination ?? null }))
  await waitFor(() =>
    expect(screen.getByRole("heading", { name: "You’re signed in to Antiburn" })).toHaveFocus(),
  )
  expect(screen.getByRole("button", { name: "Continue to folders" })).toBeEnabled()
})

it("lets Back leave folders when the account has no workspace binding", async () => {
  const { port } = fixture({
    draft: { screen: "folders" },
    destination: null,
  })
  const onBack = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={onBack} onComplete={vi.fn()} />)
  await screen.findByRole("heading", { name: "Folder sync setup is unavailable" })
  expect(screen.getByRole("button", { name: "Check again" })).toBeEnabled()
  expect(screen.queryByRole("button", { name: "Continue locally" })).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  await waitFor(() => expect(onBack).toHaveBeenCalledOnce())
  expect(port.save).not.toHaveBeenCalled()
})

it("lets Back leave folders when saving the draft fails", async () => {
  const { port } = fixture()
  vi.mocked(port.save).mockRejectedValueOnce(new Error("Could not save Cloud setup."))
  const onBack = vi.fn()
  render(<CloudOnboarding port={port} onBack={onBack} onComplete={vi.fn()} />)
  await screen.findByRole("heading", { name: "Folder sync setup is unavailable" })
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

it("hides the folder editor during reconnect and resumes the same draft for the same grant", async () => {
  const { port, emit } = fixture()
  const connected = await port.read()
  const folderSync = createCloudDevPort("empty", async () => "/Example/Project").folderSync!
  const read = vi.spyOn(folderSync, "read")
  const save = vi.spyOn(folderSync, "save")
  port.folderSync = folderSync
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  fireEvent.click(await screen.findByRole("button", { name: "Add folder" }))
  const workspace = await screen.findByRole("button", {
    name: "Workspace for Project, Personal",
  })
  const viewport = screen.getByRole("region", { name: "Folders to sync and suggestions" })
  viewport.scrollTop = 80
  fireEvent.keyDown(workspace, { key: "ArrowDown" })
  expect(await screen.findByRole("menu")).toBeVisible()

  read.mockClear()
  act(() => emit(reconnectingAccount))
  expect(screen.getByRole("heading", { name: "Reconnecting to Antiburn" })).toBeVisible()
  expect(screen.queryByRole("menu")).not.toBeInTheDocument()
  expect(workspace).toBeInTheDocument()
  expect(workspace).not.toBeVisible()
  expect(screen.queryByRole("button", { name: "Start syncing" })).not.toBeInTheDocument()
  expect(read).not.toHaveBeenCalled()
  expect(save).not.toHaveBeenCalled()

  act(() => emit({ ...connected, reconnecting: false }))
  expect(workspace).toBeVisible()
  expect(viewport.scrollTop).toBe(80)
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled()
  expect(screen.queryByRole("menu")).not.toBeInTheDocument()
})

it.each(["sign-out", "grant replacement"])(
  "discards a reconnecting folder draft after %s",
  async (change) => {
    const { port, emit } = fixture()
    const connected = await port.read()
    port.folderSync = createCloudDevPort("empty", async () => "/Example/Project").folderSync!
    render(
      <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
    )
    fireEvent.click(await screen.findByRole("button", { name: "Add folder" }))
    const workspace = await screen.findByRole("button", {
      name: "Workspace for Project, Personal",
    })
    act(() => emit(reconnectingAccount))
    expect(workspace).toBeInTheDocument()

    if (change === "sign-out") {
      act(() => emit({ ...reconnectingAccount, status: "signed_out", reconnecting: false }))
      expect(workspace).not.toBeInTheDocument()
      expect(screen.getByRole("button", { name: "Sign in with GitHub" })).toBeEnabled()
    }
    act(() => emit({ ...connected, grantId: "replacement-grant", reconnecting: false }))
    expect(workspace).not.toBeInTheDocument()
    expect(screen.getByText("Have a project you want to sync?")).toBeVisible()
    expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  },
)

it("returns from folders to sign-in when the account needs reauthentication", async () => {
  const { port, emit } = fixture()
  const onBack = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={onBack} onComplete={vi.fn()} />)
  await screen.findByRole("heading", { name: "Folder sync setup is unavailable" })
  act(() => emit({ status: "reauth_required", identity: null, destination: null }))
  expect(await screen.findByRole("button", { name: "Sign in with GitHub" })).toBeEnabled()
  expect(screen.getByText("Sign in again to access your workspaces.")).toBeVisible()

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
  expect(screen.getByRole("heading", { name: "You’re signed in to Antiburn" })).toHaveFocus()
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
  await screen.findByRole("heading", { name: "You’re signed in to Antiburn" })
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
  expect(screen.getByRole("status")).toHaveTextContent(
    "cancel the pending device access update",
  )
  expect(screen.getByRole("button", { name: "Back" })).toBeEnabled()
  expect(screen.queryByRole("button", { name: "Continue locally" })).not.toBeInTheDocument()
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
    await screen.findByRole("heading", { name: "Folder sync setup is unavailable" }),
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
  expect(screen.getByRole("heading", { name: "You’re signed in to Antiburn" })).toBeVisible()
  expect(screen.queryByRole("button", { name: "Continue locally" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Back" })).toBeEnabled()
  expect(next).toBeEnabled()
  expect(port.save).not.toHaveBeenCalled()
  fireEvent.click(next)
  expect(
    await screen.findByRole("heading", { name: "Folder sync setup is unavailable" }),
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
  expect(await screen.findByText("Sign in again to access your workspaces.")).toBeVisible()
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

it("offers an account check and Back while Cloud is offline", async () => {
  const { port } = cloudAccountFixture()
  vi.mocked(port.read).mockResolvedValue({
    ...emptyCloudSnapshot,
    authEnabled: true,
    status: "offline",
  })
  const onBack = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={onBack} onComplete={vi.fn()} />)
  expect(
    await screen.findByRole("heading", { name: "Cannot connect to Antiburn" }),
  ).toBeVisible()
  expect(screen.getByRole("button", { name: "Check again" })).toBeEnabled()
  expect(screen.queryByRole("button", { name: "Sign in with GitHub" })).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Continue to folders" })).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  expect(onBack).toHaveBeenCalledOnce()
})

it("offers another browser attempt after a failed first sign-in and a fresh account check", async () => {
  const { port } = cloudAccountFixture()
  const signedOut = { ...emptyCloudSnapshot, authEnabled: true, status: "signed_out" } as const
  vi.mocked(port.read)
    .mockResolvedValueOnce({ ...signedOut, status: "offline" })
    .mockResolvedValueOnce(signedOut)
  vi.mocked(port.begin).mockResolvedValueOnce({ ...signedOut, status: "waiting" })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )

  const check = await screen.findByRole("button", { name: "Check again" })
  check.focus()
  fireEvent.click(check)
  expect(check).toHaveFocus()
  expect(check).toHaveAttribute("aria-disabled", "true")
  expect(vi.mocked(port.read).mock.calls).toEqual([[], [{ retryNow: true }]])

  const signIn = await screen.findByRole("button", { name: "Sign in with GitHub" })
  expect(screen.getByRole("heading", { name: "Sign in to Antiburn" })).toHaveFocus()
  expect(
    screen.getByText(/signing in requires analytics linked to your account.*userId/i),
  ).toBeVisible()
  fireEvent.click(signIn)
  expect(await screen.findByRole("button", { name: "Cancel sign-in" })).toBeEnabled()
  expect(port.begin).toHaveBeenCalledOnce()
})

it("keeps focus on Back if the user moves there while Check again runs", async () => {
  const { port } = cloudAccountFixture()
  const signedOut = { ...emptyCloudSnapshot, authEnabled: true, status: "signed_out" } as const
  let finishRead!: (value: CloudSnapshot) => void
  vi.mocked(port.read)
    .mockResolvedValueOnce({ ...signedOut, status: "offline" })
    .mockImplementationOnce(() => new Promise((resolve) => (finishRead = resolve)))
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )

  const check = await screen.findByRole("button", { name: "Check again" })
  check.focus()
  fireEvent.click(check)
  const back = screen.getByRole("button", { name: "Back" })
  back.focus()
  await act(async () => finishRead(signedOut))
  expect(screen.getByRole("button", { name: "Sign in with GitHub" })).toBeEnabled()
  expect(back).toHaveFocus()
})

it("keeps Cancel sign-in available during browser approval", async () => {
  const { port } = fixture({ status: "waiting", identity: null, destination: null })
  port.cancel = vi.fn(async () => ({
    ...emptyCloudSnapshot,
    authEnabled: true,
    status: "cancelled" as const,
  }))
  const onBack = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={onBack} onComplete={vi.fn()} />)
  fireEvent.click(await screen.findByRole("button", { name: "Cancel sign-in" }))
  expect(await screen.findByText("Sign-in cancelled.")).toBeVisible()
  expect(port.cancel).toHaveBeenCalledOnce()
  expect(onBack).not.toHaveBeenCalled()
})

it.each([
  ["offline", "Try again in a moment."],
  ["browser_failed", "Your browser could not open. Try again."],
  ["reauth_required", "Sign in again to access your workspaces."],
  ["waiting", "Complete sign-in in your browser, then return here."],
  ["returned", "Approval received. Checking your sign-in…"],
] as const)("lets Desktop handle Back during %s", async (status, message) => {
  const { port } = fixture({ status, identity: null, destination: null })
  const onBack = vi.fn()
  const done = vi.fn()
  render(<CloudOnboarding port={port} onBack={onBack} onComplete={done} />)
  expect(await screen.findByText(message)).toBeVisible()
  if (status === "returned")
    expect(
      screen.queryByRole("button", { name: "Sign in with GitHub" }),
    ).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Continue locally" })).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Done" })).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  expect(onBack).toHaveBeenCalledOnce()
  expect(analytics.action).toHaveBeenCalledExactlyOnceWith("handoff", "back")
  expect(port.cancel).not.toHaveBeenCalled()
  expect(done).not.toHaveBeenCalled()
})

it("offers local completion only after a successful Cloud read", async () => {
  const { port } = fixture(emptyCloudSnapshot)
  let failRead!: (error: Error) => void
  vi.mocked(port.read).mockImplementationOnce(
    () => new Promise((_resolve, reject) => (failRead = reject)),
  )
  render(<CloudOnboarding port={port} onBack={vi.fn()} onComplete={vi.fn()} />)
  await waitFor(() => expect(port.read).toHaveBeenCalledOnce())
  expect(screen.getByRole("button", { name: "Back" })).toBeEnabled()
  expect(screen.queryByRole("button", { name: "Done" })).not.toBeInTheDocument()
  await act(async () => failRead(new Error("Synthetic read failure")))
  expect(screen.getByRole("alert")).toHaveTextContent("Could not check your sign-in.")
  expect(screen.getByRole("button", { name: "Back" })).toBeEnabled()
  expect(screen.queryByRole("button", { name: "Done" })).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Learn more" })).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole("button", { name: "Check again" }))
  expect(await screen.findByRole("button", { name: "Done" })).toBeEnabled()
  expect(screen.getByRole("button", { name: "Learn more" })).toBeEnabled()
})

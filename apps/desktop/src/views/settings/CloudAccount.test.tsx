import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react"
import { useSyncExternalStore } from "react"
import { expect, it, vi } from "vitest"
import { emptyCloudSnapshot, type CloudSnapshot } from "../../lib/cloud"
import { CloudSession } from "../../onboarding/CloudSession"
import { cloudCaptureUnsupported } from "../../onboarding/cloudProjectScope"
import { CloudAccount } from "./CloudAccount"
import {
  cloudProjectFixture,
  localToolsFixture,
  ongoingStatus,
  projectGroup,
} from "../../onboarding/__tests__/cloudProjectFixtures"

function fixture(initial?: CloudSnapshot) {
  let value: CloudSnapshot = initial ?? {
    ...emptyCloudSnapshot,
    authEnabled: true,
    status: "signed_out",
  }
  let publish: (value: CloudSnapshot) => void = () => {}
  const signOut = vi.fn(async () => {
    value = { ...emptyCloudSnapshot, authEnabled: true, status: "signed_out" }
    return value
  })
  const cancel = vi.fn(async () => {
    value = { ...value, status: "cancelled" }
    return value
  })
  const save = vi.fn(async (draft: CloudSnapshot["draft"]) => {
    value = { ...value, draft }
    return value
  })
  const { port, ongoing } = cloudProjectFixture()
  const session = new CloudSession(
    {
      ...port,
      read: async () => value,
      watch: async (listener) => {
        publish = listener
        return () => {}
      },
      localTools: localToolsFixture().port,
      signOut,
      cancel,
      save,
    },
    { analytics: false },
  )
  return {
    session,
    signOut,
    cancel,
    save,
    ongoing,
    emit: (next: CloudSnapshot) => publish(next),
  }
}

function Account({ session }: { session: CloudSession }) {
  const value = useSyncExternalStore(
    session.subscribe,
    session.getSnapshot,
    session.getSnapshot,
  )
  return <CloudAccount session={session} value={value} />
}

it("shows the signed-in avatar in Settings without moving focus from Sign out", async () => {
  const avatarUrl = "https://avatars.githubusercontent.com/u/42?v=4"
  const { session } = fixture({
    ...emptyCloudSnapshot,
    authEnabled: true,
    status: "signed_in",
    identity: { id: "synthetic-account", login: "Example", avatarUrl },
  })
  const { container } = render(<Account session={session} />)
  await screen.findByText("Signed in as Example")
  const signOut = screen.getByRole("button", { name: "Sign out" })
  signOut.focus()
  const avatar = container.querySelector(`img[src="${avatarUrl}"]`)!
  expect(avatar).toHaveAttribute("referrerpolicy", "no-referrer")
  fireEvent.load(avatar)
  expect(avatar).toBeVisible()
  fireEvent.error(avatar)
  expect(avatar).not.toBeInTheDocument()
  expect(signOut).toHaveFocus()
})

it("lets the user cancel a pending browser approval from Settings", async () => {
  const { session, cancel, signOut } = fixture({
    ...emptyCloudSnapshot,
    authEnabled: true,
    status: "waiting",
  })
  render(<Account session={session} />)
  expect(
    await screen.findByText("Complete sign-in in your browser, then return here."),
  ).toBeVisible()
  const action = screen.getByRole("button", { name: "Cancel sign-in" })
  action.focus()
  fireEvent.click(action)
  expect(await screen.findByRole("button", { name: "Sign in with GitHub" })).toHaveFocus()
  expect(cancel).toHaveBeenCalledOnce()
  expect(signOut).not.toHaveBeenCalled()
})

it("offers fresh sign-in as soon as local sign-out finishes", async () => {
  const { session, signOut } = fixture({
    ...emptyCloudSnapshot,
    authEnabled: true,
    status: "signed_in",
    identity: { id: "synthetic-account", login: "Example" },
  })
  render(<Account session={session} />)
  fireEvent.click(await screen.findByRole("button", { name: "Sign out" }))
  expect(await screen.findByRole("button", { name: "Sign in with GitHub" })).toBeEnabled()
  expect(signOut).toHaveBeenCalledOnce()
  expect(screen.queryByText("Signed in as Example")).toBeNull()
})

it("can start sign-in again after the password store becomes available", async () => {
  const { session, signOut } = fixture({
    ...emptyCloudSnapshot,
    authEnabled: true,
    status: "credential_failed",
  })
  const begin = vi.spyOn(session, "begin")
  render(<Account session={session} />)
  fireEvent.click(await screen.findByRole("button", { name: "Sign in with GitHub" }))
  expect(begin).toHaveBeenCalledOnce()
  expect(signOut).not.toHaveBeenCalled()
})

it("refreshes eligible workspaces without signing in again or changing a saved Team policy", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const personal = { id: "synthetic-personal", name: "Personal", kind: "personal" } as const
  const saved = { id: "saved-team", name: "Saved Team", kind: "team" } as const
  const joined = { id: "joined-team", name: "Joined Team", kind: "team" } as const
  const policy = ongoingStatus({
    destinationId: saved.id,
    workspaceName: saved.name,
    status: "ready",
    policyRevision: "saved-team-policy",
    consentVersion: "desktop-project-sync-v1",
    projectChoices: { studio: true },
  })
  ongoing.status.mockResolvedValue(ongoingStatus({ teamStatuses: [policy] }))
  const workspaces = vi
    .fn<NonNullable<typeof port.workspaces>>()
    .mockResolvedValue([personal, saved])
  port.workspaces = workspaces
  const signIn = vi.spyOn(port, "begin")
  const session = new CloudSession(port, { analytics: false })
  render(<Account session={session} />)
  await screen.findByText("2 workspaces")
  expect(screen.queryByRole("button", { name: "Open Cloud dashboard" })).toBeNull()

  workspaces.mockResolvedValue([personal, saved, joined])
  const refresh = screen.getByRole("button", { name: "Refresh workspaces" })
  refresh.focus()
  fireEvent.click(refresh)

  expect(await screen.findByText("3 workspaces")).toBeVisible()
  expect(refresh).toHaveFocus()
  expect(workspaces).toHaveBeenLastCalledWith({
    accountId: "synthetic-account",
    destinationId: personal.id,
  })
  expect(session.getSnapshot().teamStatuses?.[saved.id]).toEqual(policy)
  expect(session.getSnapshot().teamStatuses?.[joined.id]).toBeUndefined()
  expect(signIn).not.toHaveBeenCalled()
  expect(port.save).not.toHaveBeenCalled()
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(ongoing.setProject).not.toHaveBeenCalled()
  expect(ongoing.setEnabled).not.toHaveBeenCalled()
})

it("recovers workspace access without reading folders when capture is unsupported", async () => {
  const { port, ongoing, emit } = cloudProjectFixture()
  emit({ captureEnabled: false, setupError: cloudCaptureUnsupported })
  const personal = { id: "synthetic-personal", name: "Personal", kind: "personal" } as const
  const team = { id: "joined-team", name: "Joined Team", kind: "team" } as const
  const workspaces = vi.fn<NonNullable<typeof port.workspaces>>().mockResolvedValue([personal])
  port.workspaces = workspaces
  const session = new CloudSession(port, { analytics: false })
  render(<Account session={session} />)
  await screen.findByText("1 workspace")

  const refresh = screen.getByRole("button", { name: "Refresh workspaces" })
  const accessDenied = "You do not have access to the selected Cloud workspace."
  workspaces.mockRejectedValueOnce(new Error("Cloud workspace access denied."))
  fireEvent.click(refresh)
  expect(await screen.findByText(accessDenied)).toBeVisible()

  workspaces.mockResolvedValue([personal, team])
  fireEvent.click(refresh)

  expect(await screen.findByText("2 workspaces")).toBeVisible()
  expect(screen.queryByText(accessDenied)).toBeNull()
  expect(workspaces).toHaveBeenCalledTimes(3)
  expect(workspaces).toHaveBeenLastCalledWith({
    accountId: "synthetic-account",
    destinationId: personal.id,
  })
  expect(ongoing.groups).not.toHaveBeenCalled()
  expect(session.getSnapshot().projects?.loaded).toBe(false)
  expect(port.save).not.toHaveBeenCalled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("opens the configured dashboard without changing the desktop account", async () => {
  const { port, emit } = cloudProjectFixture()
  emit({ dashboardAvailable: true })
  const openDashboard = vi.fn<NonNullable<typeof port.openDashboard>>()
  openDashboard.mockRejectedValueOnce(new Error("Synthetic browser failure"))
  openDashboard.mockResolvedValueOnce(undefined)
  port.openDashboard = openDashboard
  const signIn = vi.spyOn(port, "begin")
  const session = new CloudSession(port, { analytics: false })
  render(<Account session={session} />)

  const open = await screen.findByRole("button", { name: "Open Cloud dashboard" })
  fireEvent.click(open)
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "Could not open the Cloud dashboard.",
  )
  await waitFor(() => expect(open).not.toHaveAttribute("aria-disabled"))
  fireEvent.click(open)
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull())
  expect(openDashboard).toHaveBeenCalledTimes(2)
  expect(openDashboard).toHaveBeenLastCalledWith()
  expect(signIn).not.toHaveBeenCalled()
  expect(screen.getByText("Signed in as Example")).toBeVisible()
})

it("keeps account controls available without a configured dashboard", async () => {
  const { port } = cloudProjectFixture()
  render(<Account session={new CloudSession(port, { analytics: false })} />)
  expect(await screen.findByRole("button", { name: "Refresh workspaces" })).toBeVisible()
  expect(screen.getByRole("button", { name: "Sign out" })).toBeVisible()
  expect(screen.queryByRole("button", { name: "Open Cloud dashboard" })).toBeNull()
  expect(screen.queryByRole("button", { name: /setup in browser/i })).toBeNull()
})

it("clears the dashboard error when the shortcut disappears", async () => {
  const { port, emit } = cloudProjectFixture()
  emit({ dashboardAvailable: true })
  port.openDashboard = vi.fn().mockRejectedValue(new Error("Synthetic browser failure"))
  render(<Account session={new CloudSession(port, { analytics: false })} />)
  fireEvent.click(await screen.findByRole("button", { name: "Open Cloud dashboard" }))
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "Could not open the Cloud dashboard.",
  )
  act(() => emit({ dashboardAvailable: false }))
  expect(screen.queryByRole("button", { name: "Open Cloud dashboard" })).not.toBeInTheDocument()
  act(() => emit({ dashboardAvailable: true }))
  expect(screen.getByRole("button", { name: "Open Cloud dashboard" })).toBeEnabled()
  expect(screen.queryByRole("alert")).not.toBeInTheDocument()
  expect(port.openDashboard).toHaveBeenCalledOnce()
})

it("keeps access updates cancellable in Settings after sign-in is lost", async () => {
  const { port, emit, ongoing } = cloudProjectFixture()
  emit({ accessUpdateAvailable: true })
  const signOut = vi.spyOn(port, "signOut")
  const current = await port.read()
  const disconnected: CloudSnapshot = {
    ...emptyCloudSnapshot,
    authEnabled: true,
    status: "reauth_required",
  }
  const begin = vi
    .spyOn(port, "begin")
    .mockResolvedValueOnce({ ...current, accessUpdate: "waiting" })
    .mockResolvedValueOnce({ ...disconnected, status: "waiting" })
  const cancel = vi.spyOn(port, "cancel").mockResolvedValue(disconnected)
  render(<Account session={new CloudSession(port, { analytics: false })} />)
  const updateAccess = await screen.findByRole("button", {
    name: "Update device access",
  })
  expect(screen.getByText(/sign in again to approve access/i)).toBeVisible()
  expect(begin).not.toHaveBeenCalled()
  fireEvent.click(updateAccess)
  expect(await screen.findByRole("button", { name: "Cancel access update" })).toBeVisible()
  expect(begin).toHaveBeenCalledExactlyOnceWith("required")
  expect(screen.getByText("Signed in as Example")).toBeVisible()
  expect(screen.getByText(/your current connection stays active/i)).toBeVisible()

  act(() => emit({ ...disconnected, destination: null, accessUpdate: "waiting" }))
  expect(screen.getByText("Not signed in")).toBeVisible()
  expect(screen.queryByText(/your current connection stays active/i)).toBeNull()
  expect(screen.queryByRole("button", { name: "Sign in with GitHub" })).toBeNull()
  expect(screen.getByRole("button", { name: "Sign out" })).toBeEnabled()
  fireEvent.click(screen.getByRole("button", { name: "Cancel access update" }))

  const signIn = await screen.findByRole("button", { name: "Sign in with GitHub" })
  expect(screen.queryByRole("button", { name: "Cancel access update" })).toBeNull()
  fireEvent.click(signIn)
  expect(await screen.findByRole("button", { name: "Cancel sign-in" })).toBeVisible()
  expect(begin).toHaveBeenLastCalledWith(undefined)
  expect(cancel).toHaveBeenCalledOnce()
  expect(signOut).not.toHaveBeenCalled()
  expect(port.save).not.toHaveBeenCalled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("keeps revocation available when folder setup cannot load", async () => {
  const { session, signOut } = fixture({
    ...emptyCloudSnapshot,
    authEnabled: true,
    status: "signed_in",
    identity: { id: "synthetic-account", login: "Example" },
    destination: { id: "synthetic-personal", name: "Personal", kind: "personal" },
    setupError: "Could not read Cloud setup.",
  })
  render(<Account session={session} />)
  const logout = await screen.findByRole("button", { name: "Sign out" })
  expect(logout).toBeEnabled()
  expect(screen.queryByRole("button", { name: /Choose folders/ })).not.toBeInTheDocument()
  expect(screen.queryByRole("checkbox")).not.toBeInTheDocument()
  fireEvent.click(logout)
  await waitFor(() => expect(signOut).toHaveBeenCalledOnce())
})

it.each([
  { destination: null },
  { destination: { id: "team", name: "Team", kind: "team" as const } },
  { status: "reauth_required" as const },
  { setupError: "Could not read Cloud setup." },
])("does not grant folder sync without current Personal authority: %j", async (patch) => {
  const { port, ongoing, emit } = cloudProjectFixture()
  emit(patch)
  const session = new CloudSession(port, { analytics: false })
  render(<Account session={session} />)
  await waitFor(() => expect(session.getSnapshot().loaded).toBe(true))
  if ("setupError" in patch) {
    const start = screen.getByRole("button", { name: "Start syncing" })
    expect(start).toHaveAttribute("aria-disabled", "true")
    await act(async () => fireEvent.click(start))
  } else {
    expect(screen.queryByRole("button", { name: "Start syncing" })).not.toBeInTheDocument()
  }
  await act(async () => session.startPendingProjects(session.getSnapshot(), false))
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(ongoing.setProject).not.toHaveBeenCalled()
})

it("shows an exact grant on its saved folder when discovery regroups the path", async () => {
  const studio = projectGroup()
  const { port, ongoing } = cloudProjectFixture()
  ongoing.status.mockResolvedValue(
    ongoingStatus({
      status: "ready",
      consentVersion: "desktop-project-sync-v1",
      projects: studio.projects,
      exactProjects: studio.projects,
      projectChoices: { [studio.id]: true },
    }),
  )
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  render(<Account session={session} />)
  await screen.findByText("Studio", { exact: true })

  const listing = await ongoing.groups.getMockImplementation()!(
    ...ongoing.groups.mock.lastCall!,
  )
  const replacement = projectGroup({
    id: "studio-repository",
    label: "Studio repository",
    repositoryWide: true,
  })
  ongoing.groups.mockResolvedValue({ ...listing, groups: [replacement] })
  await act(async () => session.loadProjects())

  const row = screen.getByText("Studio", { exact: true }).closest("[data-cloud-folder]")!
  expect(within(row as HTMLElement).getByRole("switch")).toBeChecked()
  expect(session.projectHasSavedPermission(replacement.id, undefined, true)).toBe(false)
  expect(ongoing.setProject).not.toHaveBeenCalled()
})

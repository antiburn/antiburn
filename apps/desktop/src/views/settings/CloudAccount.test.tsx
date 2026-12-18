import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { useSyncExternalStore } from "react"
import { expect, it, vi } from "vitest"
import { emptyCloudSnapshot, type CloudSnapshot } from "../../lib/cloud"
import { CloudSession } from "../../onboarding/CloudSession"
import { CloudAccount } from "./CloudAccount"
import { SettingsTargetFocus } from "./SettingsTargetFocus"
import { cloudAccountFixture } from "../../onboarding/__tests__/cloudAccountFixture"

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
  const { port } = cloudAccountFixture()
  const session = new CloudSession(
    {
      ...port,
      read: async () => value,
      watch: async (listener) => {
        publish = listener
        return () => {}
      },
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

it("focuses the sign-in action when upload settings need account setup", async () => {
  const { session } = fixture()
  const container = document.createElement("div")
  document.body.append(container)
  render(<Account session={session} />, { container })
  const signIn = await screen.findByRole("button", { name: "Sign in with GitHub" })
  container.querySelector<HTMLElement>(
    '[data-settings-control="cloudUpload"]',
  )!.scrollIntoView = vi.fn()
  new SettingsTargetFocus().attach(container, "sessions", "cloudUpload", 1)()
  expect(signIn).toHaveFocus()
  expect(signIn).toHaveTextContent("Sign in with GitHub")
  expect(
    screen.getByText(/signing in requires analytics linked to your account.*userId/i),
  ).toBeVisible()
  expect(screen.queryByRole("switch")).toBeNull()
})

it("targets GitHub recovery before Sign out without changing folder consent", async () => {
  const { session, save, signOut } = fixture({
    ...emptyCloudSnapshot,
    authEnabled: true,
    status: "reauth_required",
  })
  const container = document.createElement("div")
  document.body.append(container)
  render(<Account session={session} />, { container })
  const signIn = await screen.findByRole("button", { name: "Sign in with GitHub" })
  expect(screen.getByText("Sign in again to Antiburn")).toBeVisible()
  expect(
    screen.getByText("Session uploads are paused. Sign in with GitHub to reconnect."),
  ).toBeVisible()
  expect(screen.queryByText("Sign in to choose folders to sync.")).toBeNull()
  container.querySelector<HTMLElement>(
    '[data-settings-control="cloudUpload"]',
  )!.scrollIntoView = vi.fn()
  new SettingsTargetFocus().attach(container, "sessions", "cloudUpload", 1)()
  expect(signIn).toHaveFocus()
  expect(signOut).not.toHaveBeenCalled()
  fireEvent.click(signIn)
  expect(await screen.findByText("Signed in as Example")).toBeVisible()
  expect(save).not.toHaveBeenCalled()
})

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

it("opens the configured dashboard without changing the desktop account", async () => {
  const { port, emit } = cloudAccountFixture()
  emit({ dashboardAvailable: true })
  const openDashboard = vi.fn<NonNullable<typeof port.openDashboard>>()
  openDashboard.mockRejectedValueOnce(new Error("Synthetic browser failure"))
  openDashboard.mockResolvedValueOnce(undefined)
  port.openDashboard = openDashboard
  const signIn = vi.spyOn(port, "begin")
  const session = new CloudSession(port, { analytics: false })
  render(<Account session={session} />)

  const open = await screen.findByRole("button", { name: "Open dashboard" })
  fireEvent.click(open)
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not open the dashboard.")
  await waitFor(() => expect(open).not.toHaveAttribute("aria-disabled"))
  fireEvent.click(open)
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull())
  expect(openDashboard).toHaveBeenCalledTimes(2)
  expect(openDashboard).toHaveBeenLastCalledWith()
  expect(signIn).not.toHaveBeenCalled()
  expect(screen.getByText("Signed in as Example")).toBeVisible()
})

it("keeps account controls available without a configured dashboard", async () => {
  const { port } = cloudAccountFixture()
  render(<Account session={new CloudSession(port, { analytics: false })} />)
  expect(await screen.findByRole("button", { name: "Sign out" })).toBeVisible()
  expect(screen.getByRole("button", { name: "Sign out" })).toBeVisible()
  expect(screen.queryByRole("button", { name: "Open dashboard" })).toBeNull()
  expect(screen.queryByRole("button", { name: /setup in browser/i })).toBeNull()
})

it("clears the dashboard error when the shortcut disappears", async () => {
  const { port, emit } = cloudAccountFixture()
  emit({ dashboardAvailable: true })
  port.openDashboard = vi.fn().mockRejectedValue(new Error("Synthetic browser failure"))
  render(<Account session={new CloudSession(port, { analytics: false })} />)
  fireEvent.click(await screen.findByRole("button", { name: "Open dashboard" }))
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not open the dashboard.")
  act(() => emit({ dashboardAvailable: false }))
  expect(screen.queryByRole("button", { name: "Open dashboard" })).not.toBeInTheDocument()
  act(() => emit({ dashboardAvailable: true }))
  expect(screen.getByRole("button", { name: "Open dashboard" })).toBeEnabled()
  expect(screen.queryByRole("alert")).not.toBeInTheDocument()
  expect(port.openDashboard).toHaveBeenCalledOnce()
})

it("keeps access updates cancellable in Settings after sign-in is lost", async () => {
  const { port, emit } = cloudAccountFixture()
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

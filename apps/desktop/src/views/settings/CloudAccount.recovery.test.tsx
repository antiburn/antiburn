import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { useSyncExternalStore } from "react"
import { expect, it, vi } from "vitest"
import { emptyCloudSnapshot } from "../../lib/cloud"
import { CloudSession } from "../../onboarding/CloudSession"
import { cloudAccountFixture } from "../../onboarding/__tests__/cloudAccountFixture"
import { createCloudDevPort } from "../../onboarding/cloudDevPort"
import { CloudAccount } from "./CloudAccount"

function Account({ session }: { session: CloudSession }) {
  const value = useSyncExternalStore(
    session.subscribe,
    session.getSnapshot,
    session.getSnapshot,
  )
  return <CloudAccount session={session} value={value} />
}

it("keeps sign-in available when opening the browser fails", async () => {
  const { port } = cloudAccountFixture()
  const signedOut = {
    ...(await port.read()),
    status: "signed_out" as const,
    identity: null,
    destination: null,
  }
  vi.mocked(port.read).mockResolvedValue(signedOut)
  port.begin = vi.fn(async () => signedOut).mockRejectedValueOnce(new Error("Open failed"))
  render(<Account session={new CloudSession(port, { analytics: false })} />)
  const signIn = await screen.findByRole("button", { name: "Sign in with GitHub" })
  fireEvent.click(signIn)
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "Antiburn could not complete that action. Try again.",
  )
  expect(screen.queryByRole("button", { name: "Check again" })).not.toBeInTheDocument()
  fireEvent.click(signIn)
  expect(port.begin).toHaveBeenCalledTimes(2)
  await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument())
})

it("checks again after losing cached Cloud access without asking the user to sign in", async () => {
  const { port, emit } = cloudAccountFixture()
  port.folderSync = createCloudDevPort("empty", async () => "/Example/Project").folderSync!
  const session = new CloudSession(port, { analytics: false })
  render(<Account session={session} />)

  expect(await screen.findByText("Signed in as Example")).toBeVisible()
  const healthy = session.getSnapshot().cloud
  act(() =>
    emit({
      ...emptyCloudSnapshot,
      authEnabled: true,
      status: "offline",
      reconnecting: true,
      grantId: null,
      grantExpiresAt: null,
      destination: null,
    }),
  )

  expect(screen.getByText("Reconnecting to Antiburn")).toBeVisible()
  expect(screen.getByText("Antiburn will try to restore your saved connection.")).toBeVisible()
  expect(
    screen.getByText("Folder settings will return when Antiburn reconnects."),
  ).toBeVisible()
  expect(screen.queryByText("Not signed in")).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Sign in with GitHub" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Sign out" })).toBeEnabled()
  expect(screen.queryByRole("switch")).not.toBeInTheDocument()

  const read = vi.mocked(port.read)
  read.mockResolvedValueOnce(healthy)
  const check = screen.getByRole("button", { name: "Check again" })
  check.focus()
  fireEvent.click(check)
  expect(check).toHaveAttribute("aria-disabled", "true")
  expect(check).toHaveFocus()
  fireEvent.click(check)
  expect(read.mock.calls).toEqual([[], [{ retryNow: true }]])
  const recovered = await screen.findByText("Signed in as Example")
  expect(recovered).toBeVisible()
  expect(recovered).toHaveFocus()
  expect(screen.queryByText("Reconnecting to Antiburn")).not.toBeInTheDocument()
  expect(port.begin).not.toHaveBeenCalled()
  expect(port.save).not.toHaveBeenCalled()
})

it.each([
  ["read failure", "Could not check sign-in."],
  ["missing workspace", "Could not verify your workspaces."],
] as const)("checks again in Settings after %s", async (failure, message) => {
  const { port } = cloudAccountFixture()
  const healthy = await port.read()
  const read = vi.fn<typeof port.read>()
  const readsBeforeRecovery = failure === "read failure" ? 1 : 3
  for (let attempt = 0; attempt < readsBeforeRecovery; attempt++)
    if (failure === "read failure") {
      read.mockRejectedValueOnce(new Error("Synthetic account read failure"))
    } else {
      read.mockResolvedValueOnce({ ...healthy, destination: null })
    }
  port.read = read.mockResolvedValue(healthy)
  render(<Account session={new CloudSession(port, { analytics: false })} />)

  expect(await screen.findByText(message)).toBeVisible()
  expect(read).toHaveBeenCalledTimes(readsBeforeRecovery)

  fireEvent.click(screen.getByRole("button", { name: "Check again" }))
  expect(screen.getByRole("button", { name: "Check again" })).toHaveAttribute(
    "aria-disabled",
    "true",
  )
  expect(screen.queryByText("Sign-in is unavailable")).not.toBeInTheDocument()
  expect(await screen.findByText("Signed in as Example")).toBeVisible()
  expect(screen.queryByText(message)).not.toBeInTheDocument()
  expect(port.save).not.toHaveBeenCalled()
  expect(read).toHaveBeenCalledTimes(readsBeforeRecovery + 1)
  expect(read).toHaveBeenLastCalledWith({ retryNow: true })
})

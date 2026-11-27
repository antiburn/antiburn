import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { createRef } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import { CloudInvitations } from "./CloudInvitations"
import type {
  CloudInvitationPort,
  InvitationReply,
  InvitationState,
} from "./cloudInvitationPort"

const checked: InvitationReply = {
  kind: "list",
  listing: {
    state: "checked",
    invitations: [
      { id: "invite-1", workspace_name: "Example Team", workspace_slug: "example" },
      { id: "invite-2", workspace_name: "Example Team", workspace_slug: "example-other" },
    ],
  },
}

const attempt = (
  state: InvitationState,
  join = true,
): Extract<InvitationReply, { kind: "attempt" }> => ({
  kind: "attempt",
  id: "attempt-1",
  join,
  invitation_id: join ? "invite-1" : null,
  state,
  workspace_id: state === "joined" ? "team-1" : null,
})

async function click(name: string) {
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name }))
  })
}

async function open(port: CloudInvitationPort, onJoined = vi.fn()) {
  const component = await act(async () =>
    render(<CloudInvitations accountId="account-1" port={port} onJoined={onJoined} />),
  )
  return { ...component, onJoined }
}

describe("Cloud workspace invitations", () => {
  beforeEach(() => vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] }))

  afterEach(() => {
    cleanup()
    vi.useRealTimers()
  })

  it("discovers invitations, cancels verification, and resumes an explicit join after proof", async () => {
    const port = vi.fn<CloudInvitationPort>().mockResolvedValue({
      kind: "list",
      listing: { state: "checked", invitations: [] },
    })
    await act(async () => {
      render(
        <CloudInvitations accountId="account-1" port={port} onJoined={vi.fn()} onboarding />,
      )
    })
    expect(screen.queryByRole("region", { name: "Workspace invitations" })).toBeNull()
    port
      .mockResolvedValueOnce({ kind: "list", listing: { state: "check_required" } })
      .mockResolvedValueOnce(attempt("waiting", false))
      .mockResolvedValueOnce(attempt("checked", false))
      .mockResolvedValueOnce({
        kind: "list",
        listing: {
          state: "checked",
          invitations: [
            { id: "invite-1", workspace_name: "Acme Engineering", workspace_slug: "acme" },
          ],
        },
      })
      .mockResolvedValueOnce({ ...attempt("waiting"), workspace_name: "Acme Engineering" })
      .mockResolvedValueOnce(attempt("canceled"))
      .mockResolvedValueOnce({
        kind: "list",
        listing: {
          state: "checked",
          invitations: [
            { id: "invite-1", workspace_name: "Acme Engineering", workspace_slug: "acme" },
          ],
        },
      })
      .mockResolvedValueOnce({ ...attempt("waiting"), workspace_name: "Acme Engineering" })
      .mockResolvedValueOnce({ ...attempt("ready"), workspace_name: "Acme Engineering" })
    const nextStep = createRef<HTMLButtonElement>()
    let finishRefresh!: () => void
    const onJoined = () => new Promise<void>((resolve) => (finishRefresh = resolve))
    await act(async () => {
      render(
        <>
          <CloudInvitations
            accountId="account-2"
            port={port}
            onJoined={onJoined}
            onboarding
            previewInvitationCheck
            nextStepRef={nextStep}
          />
          <button ref={nextStep}>Select folders to sync</button>
        </>,
      )
    })
    const card = () => screen.queryByRole("region", { name: "Workspace invitations" })
    expect(card()).toBeVisible()
    expect(card()?.querySelector("h2")).toBeNull()
    const check = screen.getByRole("button", { name: "Check for workspace invitations" })
    expect(check.querySelector("svg")).toHaveAttribute("aria-hidden", "true")
    await click("Check for workspace invitations")
    expect(port).toHaveBeenLastCalledWith("account-2", { action: "start", invitation_id: null })
    expect(card()).toBeVisible()
    expect(card()?.querySelector("h2")).toBeNull()
    expect(screen.getByRole("status")).toHaveTextContent(
      "Finish in your browser, then return here.",
    )
    expect(check).not.toHaveClass("underline")
    expect(check).toHaveAccessibleName("Waiting for GitHub…")
    expect(check).toHaveAttribute("aria-disabled", "true")
    expect(check.querySelector("svg")).toHaveClass("motion-safe:animate-spin")
    await act(() => vi.advanceTimersByTimeAsync(2_000))
    expect(port).toHaveBeenLastCalledWith("account-2", { action: "dismiss", id: "attempt-1" })
    expect(card()).toBeVisible()
    expect(
      screen.getByRole("heading", { name: "You have a workspace invitation" }),
    ).toBeVisible()
    expect(screen.getByText("Acme Engineering", { exact: true })).toBeVisible()
    expect(screen.queryByRole("button", { name: "Refresh invitations" })).toBeNull()
    expect(screen.queryByText("acme", { exact: true })).toBeNull()
    const join = "Join workspace Acme Engineering"
    act(() => screen.getByRole("button", { name: join }).focus())
    await click(join)
    const waiting = screen.getByRole("button", { name: "Waiting for GitHub…" })
    expect(waiting).toHaveFocus()
    expect(waiting).toHaveAttribute("aria-disabled", "true")
    expect(waiting.querySelector("svg")).toHaveAttribute("aria-hidden", "true")
    act(() => screen.getByRole("button", { name: "Cancel verification" }).focus())
    await click("Cancel verification")
    expect(port).toHaveBeenCalledWith("account-2", { action: "cancel", id: "attempt-1" })
    expect(port).not.toHaveBeenCalledWith("account-2", { action: "finish", id: "attempt-1" })
    expect(port).toHaveBeenLastCalledWith("account-2", { action: "dismiss", id: "attempt-1" })
    expect(screen.getByRole("button", { name: join })).toHaveFocus()

    await click(join)
    let finish!: (reply: InvitationReply) => void
    port.mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
    await act(() => vi.advanceTimersByTimeAsync(2_000))
    expect(port).toHaveBeenLastCalledWith("account-2", { action: "finish", id: "attempt-1" })
    expect(screen.getByRole("button", { name: "Joining…" })).toBeDisabled()
    const nextButton = screen.getByRole("button", { name: "Select folders to sync" })
    nextButton.setAttribute("disabled", "")
    await act(async () => finish({ ...attempt("joined"), workspace_name: "Acme Engineering" }))
    const status = screen.getByRole("status")
    expect(status).toHaveTextContent("Joined Acme Engineering")
    expect(status).toHaveFocus()
    nextButton.removeAttribute("disabled")
    await act(async () => {
      finishRefresh()
      await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()))
    })
    expect(nextButton).toHaveFocus()
    expect(screen.queryByRole("button", { name: "Not now" })).toBeNull()
  })

  it("does not auto-join an existing attempt for a different invitation", async () => {
    const port = vi
      .fn<CloudInvitationPort>()
      .mockResolvedValueOnce(checked)
      .mockResolvedValueOnce(attempt("waiting"))
      .mockResolvedValueOnce({
        ...attempt("ready"),
        workspace_name: "Example Team",
        workspace_slug: "example",
      })
    await act(async () => {
      render(
        <CloudInvitations accountId="account-1" port={port} onJoined={vi.fn()} onboarding />,
      )
    })
    await click("Join workspace Example Team (example-other)")
    await act(() => vi.advanceTimersByTimeAsync(2_000))
    expect(port).toHaveBeenLastCalledWith("account-1", { action: "status", id: "attempt-1" })
    expect(
      screen.getByRole("button", { name: "Join workspace Example Team (example)" }),
    ).toBeEnabled()
  })

  it("shows handles for matching workspace names in the onboarding card", async () => {
    const port = vi.fn<CloudInvitationPort>().mockResolvedValue(checked)
    await act(async () => {
      render(
        <CloudInvitations accountId="account-1" port={port} onJoined={vi.fn()} onboarding />,
      )
    })
    expect(screen.getAllByText("Example Team", { exact: true })).toHaveLength(2)
    expect(screen.getByText("example", { exact: true })).toBeVisible()
    expect(screen.getByText("example-other", { exact: true })).toBeVisible()
    expect(
      screen.getByRole("button", {
        name: "Join workspace Example Team (example-other)",
      }),
    ).toBeVisible()
  })

  it("distinguishes teams with the same name and joins only after an explicit click", async () => {
    const port = vi
      .fn<CloudInvitationPort>()
      .mockResolvedValueOnce(checked)
      .mockResolvedValueOnce(attempt("waiting"))
      .mockResolvedValueOnce({
        ...attempt("ready"),
        workspace_name: "Example Team",
        workspace_slug: "example-other",
      })
      .mockResolvedValueOnce(attempt("joined"))
    const { onJoined } = await open(port)
    expect(screen.getByText("Example Team (example)")).toBeVisible()
    expect(screen.getByText("Example Team (example-other)")).toBeVisible()
    expect(
      screen.getByRole("button", { name: "Verify invitation to Example Team (example)" }),
    ).toBeVisible()
    await click("Verify invitation to Example Team (example-other)")
    expect(port).toHaveBeenLastCalledWith("account-1", {
      action: "start",
      invitation_id: "invite-2",
      workspace_name: "Example Team",
      workspace_slug: "example-other",
    })
    expect(screen.queryByRole("button", { name: /^Join workspace/ })).toBeNull()
    await act(() => vi.advanceTimersByTimeAsync(2_000))
    expect(port).toHaveBeenLastCalledWith("account-1", { action: "status", id: "attempt-1" })
    expect(screen.getByRole("status")).toHaveTextContent("Join Example Team (example-other)")
    expect(onJoined).not.toHaveBeenCalled()
    await click("Join workspace Example Team (example-other)")
    expect(port).toHaveBeenLastCalledWith("account-1", { action: "finish", id: "attempt-1" })
    expect(screen.getByRole("status")).toHaveTextContent("You joined the workspace.")
    expect(onJoined).toHaveBeenCalledOnce()
  })

  it("checks the same attempt after an uncertain finish", async () => {
    const port = vi
      .fn<CloudInvitationPort>()
      .mockResolvedValueOnce(attempt("ready"))
      .mockResolvedValueOnce({ kind: "uncertain", id: "attempt-1", join: true })
      .mockResolvedValueOnce(attempt("joined"))
    const { onJoined } = await open(port)
    await click("Join workspace")
    expect(screen.queryByRole("button", { name: "Join workspace" })).toBeNull()
    expect(onJoined).not.toHaveBeenCalled()
    await click("Check result")
    expect(port.mock.calls.map(([, request]) => request)).toEqual([
      { action: "list" },
      { action: "finish", id: "attempt-1" },
      { action: "status", id: "attempt-1" },
    ])
    expect(onJoined).toHaveBeenCalledOnce()
  })

  it("reads the same attempt if the Desktop finish reply is lost", async () => {
    const port = vi
      .fn<CloudInvitationPort>()
      .mockResolvedValueOnce(attempt("ready"))
      .mockRejectedValueOnce(new Error("reply lost"))
      .mockResolvedValueOnce(attempt("joined"))
    const { onJoined } = await open(port)
    await click("Join workspace")
    expect(port.mock.calls.map(([, request]) => request)).toEqual([
      { action: "list" },
      { action: "finish", id: "attempt-1" },
      { action: "status", id: "attempt-1" },
    ])
    expect(screen.getByRole("status")).toHaveTextContent("You joined the workspace.")
    expect(onJoined).toHaveBeenCalledOnce()
  })

  it("does not retry a finish when Cloud requires sign-in", async () => {
    const port = vi
      .fn<CloudInvitationPort>()
      .mockResolvedValueOnce(attempt("ready"))
      .mockResolvedValueOnce({ kind: "reauth_required", uncertain: true })
    const { onJoined } = await open(port)
    await click("Join workspace")
    await act(() => vi.advanceTimersByTimeAsync(30_000))
    expect(port).toHaveBeenCalledTimes(2)
    expect(screen.getByRole("status")).toHaveTextContent(
      "The invitation result is still unconfirmed.",
    )
    expect(screen.queryByRole("button")).toBeNull()
    expect(onJoined).not.toHaveBeenCalled()
  })

  it("shows a completed join on reopen until the result is dismissed", async () => {
    let finish: (reply: InvitationReply) => void = () => {}
    const port = vi
      .fn<CloudInvitationPort>()
      .mockResolvedValueOnce(attempt("ready"))
      .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
      .mockResolvedValueOnce(attempt("joined"))
      .mockResolvedValueOnce(checked)
    const first = await open(port)
    await click("Join workspace")
    first.unmount()
    await act(async () => finish(attempt("joined")))
    expect(first.onJoined).not.toHaveBeenCalled()

    const reopened = await open(port)
    expect(screen.getByRole("status")).toHaveTextContent("You joined the workspace.")
    expect(reopened.onJoined).toHaveBeenCalledOnce()
    await click("Refresh invitations")
    expect(port).toHaveBeenLastCalledWith("account-1", { action: "dismiss", id: "attempt-1" })
    expect(
      screen.getByRole("button", { name: "Verify invitation to Example Team (example)" }),
    ).toBeVisible()
  })

  it("checks the list without a target and distinguishes a verified empty list", async () => {
    const port = vi
      .fn<CloudInvitationPort>()
      .mockResolvedValueOnce({ kind: "list", listing: { state: "check_required" } })
      .mockResolvedValueOnce(attempt("waiting", false))
      .mockResolvedValueOnce(attempt("checked", false))
      .mockResolvedValueOnce({ kind: "list", listing: { state: "checked", invitations: [] } })
    await open(port)
    await click("Check in browser")
    expect(port).toHaveBeenLastCalledWith("account-1", { action: "start", invitation_id: null })
    await act(() => vi.advanceTimersByTimeAsync(2_000))
    expect(screen.queryByRole("button", { name: "Join workspace" })).toBeNull()
    await click("Review invitations")
    expect(port).toHaveBeenLastCalledWith("account-1", { action: "dismiss", id: "attempt-1" })
    expect(screen.getByRole("status")).toHaveTextContent("No pending workspace invitations.")
  })

  it("allows cancellation and stops polling", async () => {
    const port = vi
      .fn<CloudInvitationPort>()
      .mockResolvedValueOnce(attempt("waiting"))
      .mockResolvedValueOnce(attempt("canceled"))
    await open(port)
    await click("Cancel verification")
    expect(port).toHaveBeenLastCalledWith("account-1", { action: "cancel", id: "attempt-1" })
    expect(screen.getByRole("status")).toHaveTextContent("Invitation verification canceled.")
    await act(() => vi.advanceTimersByTimeAsync(30_000))
    expect(port).toHaveBeenCalledTimes(2)
  })

  it("stops polling at a fixed deadline", async () => {
    const port = vi.fn<CloudInvitationPort>().mockResolvedValue(attempt("waiting"))
    await open(port)
    await act(() => vi.advanceTimersByTimeAsync(5 * 60_000))
    expect(screen.getByRole("status")).toHaveTextContent("Verification timed out.")
    const calls = port.mock.calls.length
    await act(() => vi.advanceTimersByTimeAsync(30_000))
    expect(port).toHaveBeenCalledTimes(calls)
  })

  it.each([
    ["wrong_account", "Your browser used a different account."],
    ["unavailable", "Could not check invitations for this account."],
    ["no_seat", "This workspace has no open seats."],
    ["closed", "This invitation is no longer open."],
  ] as const)(
    "shows the %s result without a join or a destination change",
    async (state, copy) => {
      const port = vi.fn<CloudInvitationPort>().mockResolvedValue(attempt(state))
      const { onJoined } = await open(port)
      expect(screen.getByRole("status")).toHaveTextContent(copy)
      expect(screen.queryByRole("button", { name: "Join workspace" })).toBeNull()
      expect(onJoined).not.toHaveBeenCalled()
    },
  )

  it("does not apply an old attempt result after the signed-in account changes", async () => {
    let finish: (reply: InvitationReply) => void = () => {}
    const port = vi
      .fn<CloudInvitationPort>()
      .mockResolvedValueOnce(attempt("ready"))
      .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
      .mockResolvedValueOnce({ kind: "list", listing: { state: "unavailable" } })
    const { onJoined, rerender } = await open(port)
    await click("Join workspace")
    await act(async () => {
      rerender(<CloudInvitations accountId="account-2" port={port} onJoined={onJoined} />)
    })
    await act(async () => finish(attempt("joined")))
    expect(port).toHaveBeenLastCalledWith("account-2", { action: "list" })
    expect(screen.getByRole("status")).toHaveTextContent(
      "Workspace invitations are unavailable.",
    )
    expect(onJoined).not.toHaveBeenCalled()
  })
})

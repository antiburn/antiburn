import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react"
import { useSyncExternalStore } from "react"
import { beforeAll, expect, it, vi, type Mocked } from "vitest"
import type { CloudFolderSyncPort, CloudFolderSyncSnapshot } from "../lib/cloudFolderSync"
import { CloudAccount } from "../views/settings/CloudAccount"
import { SettingsTargetFocus } from "../views/settings/SettingsTargetFocus"
import { CloudOnboarding } from "./CloudOnboarding"
import { CloudSession, cloudSettingsSessionOptions } from "./CloudSession"
import { cloudAccountFixture } from "./__tests__/cloudAccountFixture"

const pick = vi.hoisted(() => vi.fn<() => Promise<string | null>>())
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: pick }))

beforeAll(() => {
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute("open", "")
  }
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute("open")
  }
  HTMLElement.prototype.scrollIntoView = vi.fn()
})

const emptyFolder = {
  id: "empty",
  parentId: null,
  name: "Empty folder",
  displayPath: "/Example/Empty folder",
  kind: "folder",
  access: "ready",
} as const

const binding = {
  accountId: "synthetic-account",
  destinationId: "synthetic-personal",
  grantId: "synthetic-grant",
  grantExpiresAt: 10_000,
}

function fixture() {
  let snapshot: CloudFolderSyncSnapshot = {
    sequence: 1,
    revision: "initial",
    inputs: {
      folders: [],
      suggestionIds: [],
      workspaces: [
        { id: "synthetic-personal", label: "Personal", kind: "personal" },
        { id: "synthetic-team", label: "Team", kind: "team" },
      ],
    },
    saved: { roots: [], reviewedIds: [] },
    needsApprovalIds: [],
    availability: "ready",
    deviceUploadEnabled: true,
    hasApprovals: false,
    status: { state: "idle" },
  }
  let onChange = () => {}
  function set(patch: Partial<CloudFolderSyncSnapshot>) {
    snapshot = { ...snapshot, ...patch, sequence: snapshot.sequence + 1 }
    return snapshot
  }
  const folderSync: Mocked<CloudFolderSyncPort> = {
    read: vi.fn(async () => snapshot),
    watch: vi.fn(async (listener) => {
      onChange = listener
      return () => {}
    }),
    inspect: vi.fn(async () => ({
      folderId: emptyFolder.id,
      snapshot: set({ inputs: { ...snapshot.inputs, folders: [emptyFolder] } }),
    })),
    requestAccess: vi.fn(async () => snapshot),
    save: vi.fn(async (_binding, confirmation) => {
      const { revision, saved } = set({
        revision: "saved",
        saved: confirmation.selection,
        hasApprovals: confirmation.approveFolderIds.length > 0,
        status: { state: "discovering", uploadsLeft: 0 },
      })
      return { outcome: "saved", revision, saved }
    }),
    setPaused: vi.fn(async (_binding, paused) => set({ deviceUploadEnabled: !paused })),
    syncNow: vi.fn(async () => snapshot),
  }
  const account = cloudAccountFixture()
  account.port.folderSync = folderSync
  return {
    ...account,
    folderSync,
    publish(patch: Partial<CloudFolderSyncSnapshot>) {
      set(patch)
      act(() => onChange())
    },
  }
}

function SettingsCloud({ session }: { session: CloudSession }) {
  const value = useSyncExternalStore(session.subscribe, session.getSnapshot)
  return <CloudAccount session={session} value={value} />
}

it("keeps an onboarding draft through Back and save failure, then completes after one durable Start", async () => {
  const { port, folderSync } = fixture()
  const done = vi.fn()
  pick.mockResolvedValue(emptyFolder.displayPath)
  folderSync.save.mockRejectedValueOnce(new Error("database failed"))
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  const add = await screen.findByRole("button", { name: "Add folder" })
  fireEvent.click(add)
  expect(
    await screen.findByRole("button", { name: "Workspace for Empty folder, Personal" }),
  ).toBeEnabled()
  expect(screen.queryByText("0 sessions")).toBeNull()
  expect(folderSync.inspect).toHaveBeenCalledExactlyOnceWith(binding, emptyFolder.displayPath)
  expect(folderSync.save).not.toHaveBeenCalled()
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  const enter = await screen.findByRole("button", { name: "Continue to folders" })
  fireEvent.click(enter)
  const start = await screen.findByRole("button", { name: "Start syncing" })
  expect(start).toBeEnabled()
  expect(folderSync.save).not.toHaveBeenCalled()

  fireEvent.click(start)
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not save folder choices")
  expect(start).toBeEnabled()
  expect(screen.getByText("Empty folder")).toBeVisible()
  expect(done).not.toHaveBeenCalled()
  fireEvent.click(start)
  expect(
    await screen.findByRole("heading", { name: "Your folder choices are saved" }),
  ).toBeVisible()
  expect(folderSync.save).toHaveBeenCalledTimes(2)
  expect(folderSync.save.mock.calls[0]).toEqual(folderSync.save.mock.calls[1])
  expect(folderSync.save).toHaveBeenLastCalledWith(binding, {
    expectedRevision: "initial",
    mode: "onboarding",
    selection: {
      roots: [{ folderId: "empty", workspaceId: "synthetic-personal" }],
      assignments: {},
      excludedIds: [],
      reviewedIds: ["empty"],
    },
    assignments: [
      {
        folderId: "empty",
        workspaceId: "synthetic-personal",
        assignment: "explicit",
        blockedBy: null,
      },
    ],
    approveFolderIds: ["empty"],
  })
})

it("saves a Settings change only on confirmation and publishes one durable status line", async () => {
  const { port, folderSync, publish } = fixture()
  pick.mockResolvedValue(emptyFolder.displayPath)
  folderSync.save.mockRejectedValueOnce(new Error("database failed"))
  const session = new CloudSession(port, cloudSettingsSessionOptions)
  const container = document.createElement("div")
  document.body.append(container)
  render(<SettingsCloud session={session} />, { container })
  const add = await screen.findByRole("button", { name: "Add folder" })
  new SettingsTargetFocus().attach(container, "sessions", "cloudFolders", 1)()
  expect(add).toHaveFocus()
  expect(folderSync.save).not.toHaveBeenCalled()
  fireEvent.click(add)
  const dialog = await screen.findByRole("dialog", { name: "Add Empty folder?" })
  fireEvent.keyDown(
    within(dialog).getByRole("button", { name: /Workspace for Empty folder/ }),
    {
      key: "ArrowDown",
    },
  )
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Team" }))
  const confirm = within(dialog).getByRole("button", { name: "Add Empty folder" })
  expect(folderSync.save).not.toHaveBeenCalled()
  fireEvent.click(confirm)
  expect(await within(dialog).findByRole("alert")).toHaveTextContent(
    "Could not save folder choices",
  )
  expect(screen.getByText("No folders added yet")).toBeVisible()
  fireEvent.click(confirm)
  expect(await screen.findByText("Discovering sessions · 0 known uploads left")).toBeVisible()
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Workspace for Empty folder, Team" })).toBeVisible()
  expect(folderSync.save).toHaveBeenLastCalledWith(
    binding,
    expect.objectContaining({
      expectedRevision: "initial",
      mode: "settings",
      approveFolderIds: ["empty"],
    }),
  )

  publish({ status: { state: "current", sessionsLeft: 1, uploadsLeft: 3, bytesLeft: null } })
  expect(await screen.findByText("1 session left · 3 uploads left")).toBeVisible()
  publish({ status: { state: "current", sessionsLeft: 0, uploadsLeft: 0, bytesLeft: 0 } })
  expect(await screen.findByText("Up to date")).toBeVisible()
  expect(screen.queryByText("Cloud upload progress")).not.toBeInTheDocument()

  fireEvent.click(screen.getByRole("button", { name: "Remove Empty folder" }))
  fireEvent.click(
    within(await screen.findByRole("dialog")).getByRole("button", { name: "Cancel" }),
  )
  expect(folderSync.save).toHaveBeenCalledTimes(2)
})

it("allows capture recovery with the same draft and never grants consent on local completion", async () => {
  const { port, folderSync, publish } = fixture()
  const done = vi.fn()
  pick.mockResolvedValue(emptyFolder.displayPath)
  publish({ availability: "capture-unavailable" })
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  fireEvent.click(await screen.findByRole("button", { name: "Add folder" }))
  expect(await screen.findByText("Empty folder")).toBeVisible()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  fireEvent.click(screen.getByRole("button", { name: "Try again" }))
  expect(folderSync.read).toHaveBeenLastCalledWith(binding, true)
  publish({ availability: "ready" })
  await waitFor(() =>
    expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled(),
  )
  fireEvent.click(screen.getByRole("button", { name: "Continue locally" }))
  expect(done).toHaveBeenCalledOnce()
  expect(folderSync.save).not.toHaveBeenCalled()
})

it("keeps committed folder choices if the status refresh fails and an older read finishes", async () => {
  const { port, folderSync, publish } = fixture()
  pick.mockResolvedValue(emptyFolder.displayPath)
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  fireEvent.click(await screen.findByRole("button", { name: "Add folder" }))
  const dialog = await screen.findByRole("dialog", { name: "Add Empty folder?" })
  fireEvent.keyDown(
    within(dialog).getByRole("button", { name: /Workspace for Empty folder/ }),
    {
      key: "ArrowDown",
    },
  )
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Personal" }))
  const oldSnapshot = await folderSync.read(binding)
  let finishOldRead!: (value: CloudFolderSyncSnapshot) => void
  folderSync.read
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finishOldRead = resolve
        }),
    )
    .mockRejectedValueOnce(new Error("Could not read status"))
  publish({})
  fireEvent.click(within(dialog).getByRole("button", { name: "Add Empty folder" }))
  expect(await screen.findByText("Could not check sync status.")).toBeVisible()
  expect(dialog).not.toBeInTheDocument()
  await act(async () => finishOldRead(oldSnapshot))
  expect(
    screen.getByRole("button", { name: "Workspace for Empty folder, Personal" }),
  ).toBeVisible()
  expect(screen.getByText("Could not check sync status.")).toBeVisible()
  fireEvent.click(screen.getByRole("button", { name: "Try again" }))
  expect(await screen.findByText("Discovering sessions · 0 known uploads left")).toBeVisible()
  expect(folderSync.save).toHaveBeenCalledOnce()
})

it("refreshes workspace access without changing saved folders or losing focus", async () => {
  const { port, folderSync } = fixture()
  const initial = await folderSync.read(binding)
  folderSync.read.mockResolvedValueOnce({
    ...initial,
    inputs: { ...initial.inputs, workspaces: initial.inputs.workspaces.slice(0, 1) },
  })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  expect(await screen.findByText("1 workspace")).toBeVisible()
  const refresh = screen.getByRole("button", { name: "Refresh workspaces" })
  refresh.focus()
  fireEvent.click(refresh)
  expect(await screen.findByText("2 workspaces")).toBeVisible()
  expect(refresh).toHaveFocus()
  expect(folderSync.read).toHaveBeenLastCalledWith(binding, true)
  expect(folderSync.save).not.toHaveBeenCalled()
  expect(port.begin).not.toHaveBeenCalled()
})

it("requires review after a stale Settings revision and reloads the confirmed choice", async () => {
  const { port, folderSync, publish } = fixture()
  pick.mockResolvedValue(emptyFolder.displayPath)
  folderSync.save.mockResolvedValueOnce({ outcome: "conflict" })
  const session = new CloudSession(port, cloudSettingsSessionOptions)
  render(<SettingsCloud session={session} />)
  fireEvent.click(await screen.findByRole("button", { name: "Add folder" }))
  const dialog = await screen.findByRole("dialog", { name: "Add Empty folder?" })
  fireEvent.keyDown(
    within(dialog).getByRole("button", { name: /Workspace for Empty folder/ }),
    {
      key: "ArrowDown",
    },
  )
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Team" }))
  publish({
    revision: "other-window",
    saved: {
      roots: [{ folderId: "empty", workspaceId: binding.destinationId }],
      reviewedIds: ["empty"],
    },
  })
  const confirm = within(dialog).getByRole("button", { name: "Add Empty folder" })
  fireEvent.click(confirm)
  expect(await within(dialog).findByRole("alert")).toHaveTextContent(
    "Saved folder choices changed",
  )
  expect(confirm).toBeDisabled()
  expect(folderSync.save).toHaveBeenCalledExactlyOnceWith(
    binding,
    expect.objectContaining({ expectedRevision: "initial" }),
  )
  fireEvent.click(within(dialog).getByRole("button", { name: "Reload saved folders" }))
  expect(
    await screen.findByRole("button", { name: "Workspace for Empty folder, Personal" }),
  ).toBeVisible()
  expect(folderSync.save).toHaveBeenCalledOnce()
})

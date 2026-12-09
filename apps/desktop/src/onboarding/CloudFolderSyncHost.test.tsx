import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react"
import { useSyncExternalStore } from "react"
import { beforeAll, expect, it, vi, type Mocked } from "vitest"
import type {
  CloudFolderSyncPort,
  CloudFolderSyncSnapshot,
  CloudFolderSyncStatus,
} from "../lib/cloudFolderSync"
import { CloudAccount } from "../views/settings/CloudAccount"
import { SettingsTargetFocus } from "../views/settings/SettingsTargetFocus"
import { CloudOnboarding } from "./CloudOnboarding"
import { CloudSession, cloudSettingsSessionOptions } from "./CloudSession"
import { cloudAccountFixture } from "./__tests__/cloudAccountFixture"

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
    revision: "0:initial",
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
    workspaceCount: 2,
  }
  let status: CloudFolderSyncStatus = {
    sequence: 1,
    savedRevision: 0,
    paused: false,
    hasApprovals: false,
    workerReady: true,
    deviceAccess: true,
    coverageComplete: false,
    coveragePending: false,
    coverageGaps: [],
    discovering: false,
    uploading: 0,
    lastCheckedAt: null,
    check: null,
    sessionsLeft: 0,
    uploadsLeft: 0,
    awaitingConfirmation: 0,
    measuredBytesLeft: null,
    bytesComplete: false,
    onboardingComplete: false,
  }
  let onChange = () => {}
  let onStatusChange = () => {}
  function set(patch: Partial<CloudFolderSyncSnapshot>) {
    snapshot = { ...snapshot, ...patch, sequence: snapshot.sequence + 1 }
    return snapshot
  }
  function setStatus(patch: Partial<CloudFolderSyncStatus>) {
    status = { ...status, ...patch, sequence: status.sequence + 1 }
    onStatusChange()
  }
  const folderSync: Mocked<CloudFolderSyncPort> = {
    read: vi.fn(async () => snapshot),
    watch: vi.fn(async (listener) => {
      onChange = listener
      return () => {}
    }),
    refreshWorkspaces: vi.fn(async () => {}),
    readStatus: vi.fn(async () => status),
    watchStatus: vi.fn(async (listener) => {
      onStatusChange = listener
      return () => {}
    }),
    pick: vi.fn(async () => ({
      folderId: emptyFolder.id,
      snapshot: set({ inputs: { ...snapshot.inputs, folders: [emptyFolder] } }),
    })),
    requestAccess: vi.fn(async () => snapshot),
    save: vi.fn(async (_binding, confirmation) => {
      const { revision, saved } = set({
        revision: "1:saved",
        saved: confirmation.selection,
      })
      setStatus({
        savedRevision: 1,
        hasApprovals: confirmation.approveFolderIds.length > 0,
        onboardingComplete: confirmation.mode === "onboarding",
      })
      return { outcome: "saved", revision, saved }
    }),
    setPaused: vi.fn(async (_binding, _revision, paused) => setStatus({ paused })),
    syncNow: vi.fn(async () => 1),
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
    publishStatus(patch: Partial<CloudFolderSyncStatus>) {
      act(() => setStatus(patch))
    },
  }
}

function SettingsCloud({ session }: { session: CloudSession }) {
  const value = useSyncExternalStore(session.subscribe, session.getSnapshot)
  return <CloudAccount session={session} value={value} />
}

it.each(["succeeds", "fails"])(
  "keeps the saved folder selectable when an expiry refresh %s",
  async (outcome) => {
    const { port, folderSync } = fixture()
    vi.useFakeTimers()
    try {
      const initial = await folderSync.read(binding)
      const counted = {
        ...initial,
        sequence: 2,
        inputs: {
          ...initial.inputs,
          folders: [
            {
              ...emptyFolder,
              sessionCount: {
                status: "lower-bound",
                exact: 1,
                subtree: 1,
                expiresAtEpoch: Math.floor(Date.now() / 1000) + 2,
              } as const,
            },
          ],
        },
        saved: {
          roots: [{ folderId: emptyFolder.id, workspaceId: "synthetic-personal" }],
          reviewedIds: [emptyFolder.id],
        },
      }
      folderSync.read.mockResolvedValueOnce(counted)
      if (outcome === "fails") folderSync.read.mockRejectedValue(new Error("read failed"))
      else {
        folderSync.read.mockResolvedValue({
          ...counted,
          sequence: 3,
          inputs: { ...counted.inputs, folders: [emptyFolder] },
        })
      }
      const view = render(
        <SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />,
      )
      await act(async () => {})
      expect(screen.getByText("At least 1 session")).toBeVisible()
      await act(async () => vi.advanceTimersByTimeAsync(2000))
      expect(screen.queryByText("At least 1 session")).toBeNull()
      expect(
        screen.getByRole("button", { name: "Workspace for Empty folder, Personal" }),
      ).toBeEnabled()
      view.unmount()
    } finally {
      vi.useRealTimers()
    }
  },
)

it("loads the final catalog page when its change event was missed", async () => {
  const { port, folderSync } = fixture()
  const initial = await folderSync.read(binding)
  folderSync.read.mockClear()
  folderSync.read.mockResolvedValueOnce({ ...initial, catalogPending: true })
  folderSync.read.mockResolvedValueOnce({
    ...initial,
    sequence: initial.sequence + 1,
    catalogPending: false,
    inputs: { ...initial.inputs, folders: [emptyFolder], suggestionIds: [emptyFolder.id] },
  })
  vi.useFakeTimers()
  try {
    render(
      <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
    )
    await act(async () => {})
    expect(folderSync.read).toHaveBeenCalledOnce()
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000)
    })
    expect(screen.getByRole("button", { name: "Add Empty folder" })).toBeVisible()
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000)
    })
    expect(folderSync.read).toHaveBeenCalledTimes(2)
  } finally {
    vi.useRealTimers()
  }
})

it("keeps an onboarding draft through Back and save failure, then completes after one durable Start", async () => {
  const { port, folderSync } = fixture()
  const done = vi.fn()
  folderSync.save.mockRejectedValueOnce(new Error("database failed"))
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  const add = await screen.findByRole("button", { name: "Add folder" })
  fireEvent.click(add)
  expect(
    await screen.findByRole("button", { name: "Workspace for Empty folder, Personal" }),
  ).toBeEnabled()
  expect(screen.queryByText("0 sessions")).toBeNull()
  expect(folderSync.pick).toHaveBeenCalledExactlyOnceWith(binding)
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
    expectedRevision: "0:initial",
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

it("restores confirmation after a lost Start reply and ignores stale folders under that grant", async () => {
  const { port, folderSync, emit } = fixture()
  const commit = folderSync.save.getMockImplementation()!
  const done = vi.fn()
  folderSync.save.mockImplementationOnce(async (...args) => {
    await commit(...args)
    throw new Error("reply lost after commit")
  })
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  fireEvent.click(await screen.findByRole("button", { name: "Add folder" }))
  await screen.findByText("Empty folder")
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  const confirmation = await screen.findByRole("heading", {
    name: "Your folder choices are saved",
  })
  act(() => emit({ draft: { screen: "folders" } }))
  expect(confirmation).toBeVisible()
  fireEvent.click(screen.getByRole("button", { name: "Done" }))
  expect(done).toHaveBeenCalledOnce()
  expect(folderSync.save).toHaveBeenCalledOnce()
  expect(port.cancel).not.toHaveBeenCalled()
  act(() => emit({ grantId: "new-synthetic-grant", draft: { screen: "identity" } }))
  expect(screen.queryByRole("heading", { name: "Your folder choices are saved" })).toBeNull()
})

it("saves a Settings change only on confirmation and publishes one durable status line", async () => {
  const { port, folderSync, publishStatus } = fixture()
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
  expect(
    await screen.findByText("Waiting to check for sessions", {
      selector: "span:not(.sr-only)",
    }),
  ).toBeVisible()
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Workspace for Empty folder, Team" })).toBeVisible()
  expect(folderSync.save).toHaveBeenLastCalledWith(
    binding,
    expect.objectContaining({
      expectedRevision: "0:initial",
      mode: "settings",
      approveFolderIds: ["empty"],
    }),
  )

  const upload = screen.getByRole("switch", { name: "Upload sessions to Antiburn Cloud" })
  new SettingsTargetFocus().attach(container, "sessions", "cloudUpload", 2)()
  expect(upload).toHaveFocus()
  expect(upload).toBeChecked()
  expect(screen.getByText("Choose folders to sync.")).toBeVisible()
  const catalogReads = folderSync.read.mock.calls.length
  publishStatus({
    uploading: 2,
    sessionsLeft: 3,
    uploadsLeft: 4,
    measuredBytesLeft: 4_000_000,
  })
  expect(
    await screen.findByText("At least 4 uploads left · 2 uploading (at least 4 MB remaining)", {
      selector: "span:not(.sr-only)",
    }),
  ).toBeVisible()
  publishStatus({
    uploading: 0,
    discovering: true,
  })
  expect(
    await screen.findByText("At least 4 uploads left (at least 4 MB remaining)", {
      selector: "span:not(.sr-only)",
    }),
  ).toBeVisible()
  publishStatus({
    discovering: false,
    coverageComplete: true,
    measuredBytesLeft: 0,
  })
  expect(
    await screen.findByText("4 uploads left", { selector: "span:not(.sr-only)" }),
  ).toBeVisible()
  publishStatus({ awaitingConfirmation: 1 })
  expect(
    await screen.findByText("4 uploads left · 1 upload awaiting Cloud confirmation", {
      selector: "span:not(.sr-only)",
    }),
  ).toBeVisible()
  publishStatus({
    sessionsLeft: 0,
    uploadsLeft: 0,
    awaitingConfirmation: 0,
    coverageComplete: false,
    coverageGaps: ["SourceAccess"],
    lastCheckedAt: 1,
  })
  expect(
    await screen.findByText("Retrying soon.", {
      selector: "span:not(.sr-only)",
    }),
  ).toBeVisible()
  publishStatus({ coverageComplete: true, coverageGaps: [] })
  expect(
    await screen.findByText("Up to date", { selector: "span:not(.sr-only)" }),
  ).toBeVisible()
  expect(folderSync.read).toHaveBeenCalledTimes(catalogReads)
  expect(screen.queryByText("Cloud upload progress")).not.toBeInTheDocument()

  fireEvent.click(screen.getByRole("button", { name: "Remove Empty folder" }))
  fireEvent.click(
    within(await screen.findByRole("dialog")).getByRole("button", { name: "Cancel" }),
  )
  expect(folderSync.save).toHaveBeenCalledTimes(2)
})

it("shows the result of Sync now while the queue continues in the background", async () => {
  const { port, folderSync, publishStatus } = fixture()
  publishStatus({ hasApprovals: true, coverageGaps: ["SourceAccess"] })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  const sync = await screen.findByRole("button", { name: "Sync now" })
  fireEvent.click(sync)
  expect(folderSync.syncNow).toHaveBeenCalledExactlyOnceWith(binding, 0)
  expect(
    await screen.findByText("Check requested", { selector: "span:not(.sr-only)" }),
  ).toBeVisible()
  publishStatus({
    uploadsLeft: 1,
    sessionsLeft: 1,
    check: {
      id: 1,
      phase: "finished",
      acceptedAt: 1,
      startedAt: 2,
      finishedAt: 3,
      result: { coverageGaps: ["SourceAccess"], coveragePending: false, uploadsLeft: 1 },
    },
  })
  expect(
    await screen.findByText("At least 1 upload left", { selector: "span:not(.sr-only)" }),
  ).toBeVisible()
  expect(
    screen.getByText("At least 1 upload left after the check. Retrying soon.", {
      selector: "span:not(.sr-only)",
    }),
  ).toBeVisible()
  expect(sync).not.toHaveAttribute("aria-disabled", "true")
})

it("pauses during a requested check and keeps upload progress when workspace refresh fails", async () => {
  const { port, folderSync, publishStatus } = fixture()
  publishStatus({ hasApprovals: true, uploadsLeft: 2, sessionsLeft: 1, uploading: 1 })
  let acknowledge!: (id: number) => void
  folderSync.syncNow.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        acknowledge = resolve
      }),
  )
  folderSync.refreshWorkspaces.mockRejectedValueOnce(new Error("workspace service unavailable"))
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  const sync = await screen.findByRole("button", { name: "Sync now" })
  const pause = screen.getByRole("switch", { name: "Upload sessions to Antiburn Cloud" })
  fireEvent.click(sync)
  fireEvent.click(sync)
  fireEvent.click(screen.getByRole("button", { name: "Refresh workspaces" }))
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not refresh workspaces.")
  expect(
    screen.getByText("At least 2 uploads left · 1 uploading", {
      selector: "span:not(.sr-only)",
    }),
  ).toBeVisible()
  fireEvent.click(pause)
  expect(folderSync.setPaused).toHaveBeenCalledExactlyOnceWith(binding, 0, true)
  expect(folderSync.syncNow).toHaveBeenCalledOnce()
  await act(async () => acknowledge(2))
  expect(
    await screen.findByText("Uploads paused. · At least 2 uploads left", {
      selector: "span:not(.sr-only)",
    }),
  ).toBeVisible()
  expect(screen.getByRole("button", { name: "Sync now" })).toBe(sync)
})

it("shows a saved pause when the next upload status read fails", async () => {
  const { port, folderSync, publishStatus } = fixture()
  publishStatus({ hasApprovals: true, uploadsLeft: 2, uploading: 1, measuredBytesLeft: 350 })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  const toggle = await screen.findByRole("switch", {
    name: "Upload sessions to Antiburn Cloud",
  })
  const visible = { selector: "span:not(.sr-only)" }
  expect(
    await screen.findByText(
      "At least 2 uploads left · 1 uploading (at least 350 B remaining)",
      visible,
    ),
  ).toBeVisible()

  folderSync.readStatus.mockRejectedValue(new Error("status unavailable"))
  fireEvent.click(toggle)
  await waitFor(() => expect(toggle).not.toBeChecked())
  expect(screen.getByText("Uploads paused. · At least 2 uploads left", visible)).toBeVisible()
  expect(screen.queryByText(/350 B remaining/, visible)).not.toBeInTheDocument()
})

it("keeps recent progress on a read failure and drops it when saved choices change", async () => {
  const { port, folderSync, publish, publishStatus } = fixture()
  publishStatus({ hasApprovals: true, uploadsLeft: 2, measuredBytesLeft: 350 })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  const progress = "At least 2 uploads left (at least 350 B remaining)"
  const visible = { selector: "span:not(.sr-only)" }
  expect(await screen.findByText(progress, visible)).toBeVisible()
  const sync = screen.getByRole("button", { name: "Sync now" })
  folderSync.readStatus.mockRejectedValueOnce(new Error("status unavailable"))
  fireEvent.focus(window)
  await waitFor(() => expect(sync).toHaveAttribute("aria-disabled", "true"))
  expect(screen.getByText(progress, visible)).toBeVisible()
  fireEvent.click(sync)
  expect(folderSync.syncNow).not.toHaveBeenCalled()

  publish({ revision: "1:changed" })
  expect(await screen.findByText("Retrying soon.", visible)).toBeVisible()
  expect(screen.queryByText(progress, visible)).not.toBeInTheDocument()

  publishStatus({
    savedRevision: 1,
    uploadsLeft: 0,
    measuredBytesLeft: null,
    coverageComplete: true,
  })
  expect(await screen.findByText("Up to date", visible)).toBeVisible()
  expect(screen.getByRole("button", { name: "Sync now" })).not.toHaveAttribute(
    "aria-disabled",
    "true",
  )
})

it("focuses the upload switch after a cold status read without changing its value", async () => {
  const { port, folderSync, publishStatus } = fixture()
  publishStatus({ hasApprovals: true })
  const status = await folderSync.readStatus(binding)
  let deliver!: (status: CloudFolderSyncStatus) => void
  folderSync.readStatus.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        deliver = resolve
      }),
  )
  const container = document.createElement("div")
  document.body.append(container)
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />, {
    container,
  })
  const stop = new SettingsTargetFocus().attach(container, "sessions", "cloudUpload", 1)
  await screen.findByText("Checking upload status…", { selector: "span:not(.sr-only)" })
  const row = container.querySelector('[data-settings-control="cloudUpload"]')
  expect(row).toHaveAttribute("data-settings-target-pending", "true")
  await act(async () => deliver(status))
  const toggle = await screen.findByRole("switch", {
    name: "Upload sessions to Antiburn Cloud",
  })
  await waitFor(() => expect(toggle).toHaveFocus())
  expect(toggle).toBeChecked()
  expect(folderSync.setPaused).not.toHaveBeenCalled()
  stop()
})

it("waits for the upload setup action if the first folder read fails", async () => {
  const { port, folderSync, publish } = fixture()
  folderSync.read.mockRejectedValueOnce(new Error("catalog is not ready"))
  const container = document.createElement("div")
  document.body.append(container)
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />, {
    container,
  })
  const stop = new SettingsTargetFocus().attach(container, "sessions", "cloudUpload", 1)
  await screen.findByText("Could not load Cloud folders.")
  expect(container.querySelector('[data-settings-control="cloudUpload"]')).toHaveAttribute(
    "data-settings-target-pending",
    "true",
  )
  publish({})
  const action = await screen.findByRole("button", { name: "Choose a folder" })
  await waitFor(() => expect(action).toHaveFocus())
  expect(folderSync.pick).not.toHaveBeenCalled()
  stop()
})

it("replaces the former account and upload status when a workspace refresh requires sign-in", async () => {
  const { port, folderSync, publishStatus, emit } = fixture()
  publishStatus({ hasApprovals: true, coverageComplete: true })
  folderSync.refreshWorkspaces.mockImplementationOnce(async () => {
    emit({ status: "reauth_required", identity: null, destination: null })
    throw new Error("Cloud workspace sign-in required.")
  })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  await screen.findByRole("switch", { name: "Upload sessions to Antiburn Cloud" })
  fireEvent.click(screen.getByRole("button", { name: "Refresh workspaces" }))
  expect(await screen.findByRole("button", { name: "Sign in with GitHub" })).toBeVisible()
  expect(screen.queryByText("Signed in as Example")).toBeNull()
  expect(screen.queryByText("Up to date")).toBeNull()
})

it("allows capture recovery with the same draft and never grants consent on local completion", async () => {
  const { port, folderSync, publish } = fixture()
  const done = vi.fn()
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
  expect(await screen.findByText("Could not check Cloud folders.")).toBeVisible()
  expect(dialog).not.toBeInTheDocument()
  await act(async () => finishOldRead(oldSnapshot))
  expect(
    screen.getByRole("button", { name: "Workspace for Empty folder, Personal" }),
  ).toBeVisible()
  expect(screen.getByText("Could not check Cloud folders.")).toBeVisible()
  fireEvent.click(screen.getByRole("button", { name: "Try again" }))
  expect(
    await screen.findByText("Waiting to check for sessions", {
      selector: "span:not(.sr-only)",
    }),
  ).toBeVisible()
  expect(folderSync.save).toHaveBeenCalledOnce()
})

it("refreshes workspace access without changing saved folders or losing focus", async () => {
  const { port, folderSync } = fixture()
  const initial = await folderSync.read(binding)
  folderSync.read.mockResolvedValueOnce({
    ...initial,
    workspaceCount: 1,
    inputs: { ...initial.inputs, workspaces: initial.inputs.workspaces.slice(0, 1) },
  })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  expect(await screen.findByText("1 workspace")).toBeVisible()
  const refresh = screen.getByRole("button", { name: "Refresh workspaces" })
  refresh.focus()
  fireEvent.click(refresh)
  expect(await screen.findByText("2 workspaces")).toBeVisible()
  expect(refresh).toHaveFocus()
  expect(folderSync.refreshWorkspaces).toHaveBeenCalledExactlyOnceWith(binding)
  expect(folderSync.read).toHaveBeenLastCalledWith(binding, false)
  expect(folderSync.save).not.toHaveBeenCalled()
  expect(port.begin).not.toHaveBeenCalled()
})

it("requires review after a stale Settings revision and reloads the confirmed choice", async () => {
  const { port, folderSync, publish } = fixture()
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
    revision: "1:other-window",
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
    expect.objectContaining({ expectedRevision: "0:initial" }),
  )
  fireEvent.click(within(dialog).getByRole("button", { name: "Reload saved folders" }))
  expect(
    await screen.findByRole("button", { name: "Workspace for Empty folder, Personal" }),
  ).toBeVisible()
  expect(folderSync.save).toHaveBeenCalledOnce()
})

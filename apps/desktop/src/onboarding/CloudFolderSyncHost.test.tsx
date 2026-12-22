import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react"
import { useSyncExternalStore } from "react"
import { beforeAll, expect, it, onTestFinished, vi, type Mocked } from "vitest"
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
    hasHeldRecovery: false,
    hasHeldUpload: false,
    workerReady: true,
    deviceAccess: true,
    coverageComplete: false,
    coveragePending: false,
    coverageGaps: [],
    syncing: false,
    discovering: false,
    preparing: false,
    waitingForCloud: false,
    awaitingConfirmation: 0,
    retrying: false,
    sessionsUploaded: 0,
    uploading: 0,
    lastCheckedAt: null,
    check: null,
    sessionsLeft: 0,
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

it.each(["offline", "reauth_required"] as const)(
  "restores paused folder sync after %s without changing consent",
  async (status) => {
    const { port, folderSync, publishStatus, emit } = fixture()
    const account = await port.read()
    publishStatus({ hasApprovals: true, paused: true })
    render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
    const upload = () => screen.findByRole("switch", { name: "Upload sessions" })
    expect(await upload()).not.toBeChecked()
    act(() =>
      emit({
        status,
        reconnecting: status === "offline",
        identity: null,
        destination: null,
        grantId: null,
        grantExpiresAt: null,
      }),
    )
    expect(screen.queryByRole("switch", { name: "Upload sessions" })).toBeNull()
    const signIn = screen.queryByRole("button", { name: "Sign in with GitHub" })
    if (status === "offline") expect(signIn).toBeNull()
    else expect(signIn).toBeVisible()

    const grantId = status === "offline" ? binding.grantId : "replacement-grant"
    act(() => emit({ ...account, grantId, reconnecting: false }))
    expect(await upload()).not.toBeChecked()
    expect(folderSync.readStatus).toHaveBeenLastCalledWith({ ...binding, grantId })
    expect(folderSync.save).not.toHaveBeenCalled()
    expect(folderSync.setPaused).not.toHaveBeenCalled()
    expect(folderSync.syncNow).not.toHaveBeenCalled()
    expect(port.begin).not.toHaveBeenCalled()
  },
)

it("shows the empty folder editor while Settings waits for the first snapshot", async () => {
  const { port, folderSync } = fixture()
  const initial = await folderSync.read(binding)
  let deliver!: (snapshot: CloudFolderSyncSnapshot) => void
  folderSync.read.mockImplementationOnce(() => new Promise((resolve) => (deliver = resolve)))
  const container = document.createElement("div")
  document.body.append(container)
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />, {
    container,
  })
  const add = await screen.findByRole("button", { name: "Add folder" })
  expect(screen.getByText("No folders added yet")).toBeVisible()
  expect(screen.queryByText("Checking folders to sync…")).not.toBeInTheDocument()
  expect(add).toBeDisabled()
  const stop = new SettingsTargetFocus().attach(container, "sessions", "cloudFolders", 1)
  onTestFinished(stop)

  await act(async () => deliver(initial))
  expect(screen.getByRole("button", { name: "Add folder" })).toBe(add)
  expect(add).toBeEnabled()
  await waitFor(() => expect(add).toHaveFocus())
  expect(screen.queryByText("Have a project you want to sync?")).not.toBeInTheDocument()
  expect(folderSync.pick).not.toHaveBeenCalled()

  fireEvent.click(await screen.findByRole("button", { name: "Choose a folder" }))
  expect(
    await screen.findByRole("dialog", {
      name: "Choose where sessions from ‘Empty folder’ sync",
    }),
  ).toBeVisible()
  expect(folderSync.pick).toHaveBeenCalledExactlyOnceWith(binding)
  expect(folderSync.save).not.toHaveBeenCalled()
})

it("loads saved onboarding folders into the empty editor and keeps later edits", async () => {
  const { port, folderSync, publish } = fixture()
  const initial = await folderSync.read(binding)
  const saved = {
    roots: [{ folderId: emptyFolder.id, workspaceId: binding.destinationId }],
    reviewedIds: [emptyFolder.id],
  }
  const inputs = { ...initial.inputs, folders: [emptyFolder] }
  let deliver!: (snapshot: CloudFolderSyncSnapshot) => void
  folderSync.read.mockImplementationOnce(() => new Promise((resolve) => (deliver = resolve)))
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const add = await screen.findByRole("button", { name: "Add folder" })
  expect(screen.getByText("Have a project you want to sync?")).toBeVisible()
  expect(screen.queryByText("Checking folders to sync…")).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Back" })).toBeEnabled()
  expect(screen.queryByRole("button", { name: "Continue locally" })).not.toBeInTheDocument()
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(start).toBeDisabled()
  expect(screen.queryByText("Have another project to sync?")).not.toBeInTheDocument()

  await act(async () => deliver({ ...initial, inputs, saved }))
  expect(screen.getByRole("button", { name: "Add folder" })).toBe(add)
  expect(screen.getByText("Have another project to sync?")).toBeVisible()
  const workspace = screen.getByRole("button", { name: "Workspace for Empty folder, Personal" })
  fireEvent.keyDown(workspace, { key: "ArrowDown" })
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Team" }))
  await act(async () => publish({ inputs, saved }))
  expect(screen.getByRole("button", { name: "Workspace for Empty folder, Team" })).toBeVisible()
  expect(start).toBeEnabled()
  expect(folderSync.save).not.toHaveBeenCalled()
})

it.each([false, true])(
  "changes only the primary checkout's approval when the clone was reviewed: %s",
  async (reviewed) => {
    const { port, folderSync, publish } = fixture()
    const initial = await folderSync.read(binding)
    const primary = {
      ...emptyFolder,
      id: "project",
      parentId: emptyFolder.id,
      name: "Project",
      displayPath: "/Example/Empty folder/Project",
      kind: "repository",
    } as const
    const clone = {
      ...primary,
      id: "clone",
      name: "Project clone",
      displayPath: "/Example/Empty folder/Project clone",
      primaryCheckoutId: primary.id,
      sameOriginAsPrimary: true,
    }
    const roots = [{ folderId: emptyFolder.id, workspaceId: binding.destinationId }]
    const reviewedIds = [emptyFolder.id, primary.id]
    publish({
      inputs: { ...initial.inputs, folders: [emptyFolder, primary, clone] },
      saved: { roots, reviewedIds: reviewed ? [...reviewedIds, clone.id] : reviewedIds },
    })
    render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
    const workspace = await screen.findByRole("button", {
      name: "Workspace for Project, Personal",
    })
    expect(screen.queryByText(clone.name)).not.toBeInTheDocument()
    fireEvent.keyDown(workspace, { key: "ArrowDown" })
    fireEvent.click(await screen.findByRole("menuitemradio", { name: "Team" }))
    fireEvent.click(screen.getByRole("button", { name: "Change workspace" }))

    await screen.findByRole("button", { name: "Workspace for Project, Team" })
    expect(screen.queryByText(clone.name)).not.toBeInTheDocument()
    expect(folderSync.save).toHaveBeenCalledExactlyOnceWith(binding, {
      expectedRevision: initial.revision,
      mode: "settings",
      selection: {
        roots,
        reviewedIds,
        assignments: { project: "synthetic-team" },
        excludedIds: [],
      },
      assignments: [
        {
          folderId: emptyFolder.id,
          workspaceId: binding.destinationId,
          assignment: "explicit",
          blockedBy: null,
        },
        {
          folderId: primary.id,
          workspaceId: "synthetic-team",
          assignment: "explicit",
          blockedBy: null,
        },
      ],
      approveFolderIds: [primary.id],
      ...(reviewed && { replacedCheckoutApprovals: { [clone.id]: primary.id } }),
    })
  },
)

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

it("keeps Add folder in its card while the catalog refreshes without suggestions", async () => {
  const { port, publish } = fixture()
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  fireEvent.click(await screen.findByRole("button", { name: "Add folder" }))
  await screen.findByText("Have another project to sync?")
  const card = screen.getByRole("button", { name: "Add folder" })
  card.focus()

  for (const catalogPending of [true, false]) {
    await act(async () => publish({ catalogPending }))
    expect(screen.getByRole("button", { name: "Add folder" })).toBe(card)
    expect(card).toHaveAccessibleDescription(/Have another project to sync/)
    expect(card).toHaveFocus()
  }
})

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
    expect(screen.getByText("Choose the folder where you keep it.")).toBeVisible()
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000)
    })
    expect(screen.getByRole("button", { name: "Add Empty folder" })).toBeVisible()
    expect(screen.getByText("Add your own folder or use a suggestion below.")).toBeVisible()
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

it("saves the reviewed destinations together while existing uploads continue", async () => {
  const { port, folderSync, publish, publishStatus } = fixture()
  const { inputs } = await folderSync.read(binding)
  const team = "synthetic-team"
  const personal = binding.destinationId
  const projects = {
    ...emptyFolder,
    id: "projects",
    name: "Projects",
    displayPath: "~/Projects",
  }
  const folders = ["Brand", "Campaigns", "Website", "Notes"].map((name) => ({
    ...emptyFolder,
    id: name,
    name,
    parentId: projects.id,
    displayPath: `~/Projects/${name}`,
  }))
  publish({
    inputs: { ...inputs, folders: [projects, ...folders], suggestionIds: ["projects"] },
    saved: {
      roots: [
        { folderId: "Brand", workspaceId: team },
        { folderId: "Campaigns", workspaceId: personal },
      ],
      reviewedIds: ["Brand", "Campaigns"],
    },
  })
  publishStatus({ hasApprovals: true, syncing: true })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  const add = await screen.findByRole("button", { name: "Add Projects" })
  fireEvent.click(add)
  function review() {
    return within(screen.getByRole("dialog"))
  }
  async function select(
    folder: string,
    workspace: string,
    prompt?: "cancel" | "remember" | "confirm",
  ) {
    fireEvent.keyDown(
      review().getByRole("button", { name: new RegExp(`^Workspace for ${folder},`) }),
      { key: "ArrowDown" },
    )
    fireEvent.click(await screen.findByRole("menuitemradio", { name: workspace }))
    await waitFor(() => expect(screen.queryByRole("menu")).toBeNull())
    if (prompt) {
      const dialog = within(
        review().getByRole("group", { name: `Confirm workspace for ${folder}` }),
      )
      expect(screen.getAllByRole("dialog")).toHaveLength(1)
      expect(review().getByRole("button", { name: "Add and sync" })).toBeDisabled()
      const skip = dialog.getByRole("checkbox", { name: "Don’t ask again for this workspace" })
      expect(skip).not.toBeChecked()
      if (prompt !== "confirm") fireEvent.click(skip)
      fireEvent.click(
        dialog.getByRole("button", {
          name: prompt === "cancel" ? "Keep Team" : "Change workspace",
        }),
      )
      expect(folderSync.save).not.toHaveBeenCalled()
      if (prompt === "cancel") return
    }
    expect(
      review().getByRole("button", { name: `Workspace for ${folder}, ${workspace}` }),
    ).toBeVisible()
  }
  expect(review().getByText(/Saved choices stay in place/)).toBeVisible()
  expect(review().queryByText("Saved")).toBeNull()
  expect(review().getByText("4 subfolders")).toBeVisible()
  expect(review().queryByRole("button", { name: /Remove|Collapse|Expand/ })).toBeNull()
  await select("Projects", "Team")
  expect(
    review().getByRole("button", { name: "Workspace for Campaigns, Personal" }),
  ).toBeVisible()
  expect(review().getByRole("button", { name: "Workspace for Website, Team" })).toBeVisible()
  await select("Website", "Personal", "cancel")
  expect(review().getByRole("button", { name: "Workspace for Website, Team" })).toBeVisible()
  await select("Website", "Personal", "remember")
  await select("Notes", "Personal")
  expect(folderSync.save).not.toHaveBeenCalled()
  fireEvent.click(review().getByRole("button", { name: "Cancel" }))
  expect(add).toHaveFocus()
  expect(folderSync.save).not.toHaveBeenCalled()
  fireEvent.click(add)
  expect(
    review().getByRole("button", { name: "Workspace for Projects, Personal" }),
  ).toBeVisible()
  await select("Projects", "Team")
  await select("Website", "Personal", "confirm")
  publishStatus({ sessionsUploaded: 3 })
  expect(folderSync.save).not.toHaveBeenCalled()
  expect(review().getByText("Sync starts immediately.")).toBeVisible()
  expect(review().getByText(/Full sessions active in the last 30 days/)).toBeVisible()
  fireEvent.click(review().getByRole("button", { name: "Add and sync" }))
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  expect(folderSync.save).toHaveBeenCalledExactlyOnceWith(
    binding,
    expect.objectContaining({
      mode: "settings",
      expectedRevision: "0:initial",
      selection: {
        roots: [{ folderId: "projects", workspaceId: team }],
        assignments: { Brand: team, Campaigns: personal, Website: personal },
        excludedIds: [],
        reviewedIds: ["Brand", "Campaigns", "projects", "Website", "Notes"],
      },
      approveFolderIds: ["projects", "Website", "Notes"],
      assignments: expect.arrayContaining([
        expect.objectContaining({
          folderId: "Website",
          workspaceId: personal,
          assignment: "explicit",
        }),
        expect.objectContaining({
          folderId: "Notes",
          workspaceId: team,
          assignment: "inherited",
        }),
      ]),
    }),
  )
  expect(folderSync.setPaused).not.toHaveBeenCalled()
  expect(folderSync.syncNow).not.toHaveBeenCalled()
})

it("limits an ancestor access grant to the picked branch and waits for confirmation", async () => {
  const { port, folderSync, publish } = fixture()
  const { inputs } = await folderSync.read(binding)
  const root = {
    ...emptyFolder,
    id: "home",
    name: "Home",
    accessState: "requires-access" as const,
  }
  const studio = { ...emptyFolder, id: "studio", name: "Studio", parentId: root.id }
  const brand = { ...emptyFolder, id: "brand", name: "Brand", parentId: studio.id }
  const sibling = { ...emptyFolder, id: "other", name: "Other", parentId: root.id }
  publish({
    inputs: { ...inputs, folders: [root, studio, brand, sibling], suggestionIds: ["studio"] },
  })
  folderSync.requestAccess.mockImplementationOnce(async () => {
    publish({
      inputs: {
        ...inputs,
        folders: [
          { ...root, accessState: "ready" },
          studio,
          brand,
          sibling,
          { ...brand, id: "website", name: "Website" },
        ],
        suggestionIds: ["studio"],
      },
    })
    return folderSync.read(binding)
  })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  fireEvent.click(await screen.findByRole("button", { name: "Add Studio" }))
  const dialog = within(screen.getByRole("dialog"))
  const confirm = dialog.getByRole("button", { name: "Add and sync" })
  expect(confirm).toBeDisabled()
  expect(dialog.getByText("Brand")).toBeVisible()
  fireEvent.click(dialog.getByRole("button", { name: "Allow access for Home" }))
  expect(await dialog.findByText("Website")).toBeVisible()
  expect(dialog.queryByText("Other")).toBeNull()
  expect(folderSync.save).not.toHaveBeenCalled()
  await waitFor(() => expect(confirm).toBeEnabled())
  fireEvent.click(confirm)
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  expect(folderSync.save).toHaveBeenCalledExactlyOnceWith(
    binding,
    expect.objectContaining({
      selection: expect.objectContaining({ reviewedIds: ["studio", "brand", "website"] }),
      approveFolderIds: ["studio", "brand", "website"],
    }),
  )
})

it("adds a folder without resuming paused uploads", async () => {
  const { port, folderSync, publishStatus } = fixture()
  publishStatus({ paused: true })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  fireEvent.click(await screen.findByRole("button", { name: "Add folder" }))
  const dialog = within(await screen.findByRole("dialog"))
  expect(dialog.getByText("Uploads wait until you resume sync.")).toBeVisible()
  expect(dialog.queryByText("Sync starts immediately.")).toBeNull()
  fireEvent.click(dialog.getByRole("button", { name: "Add folder" }))
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  expect(folderSync.save).toHaveBeenCalledOnce()
  expect(folderSync.setPaused).not.toHaveBeenCalled()
  expect(folderSync.syncNow).not.toHaveBeenCalled()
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
  const dialog = await screen.findByRole("dialog", {
    name: "Choose where sessions from ‘Empty folder’ sync",
  })
  expect(within(dialog).getByText("0 subfolders found.")).toBeVisible()
  expect(within(dialog).getByRole("button", { name: "Cancel" })).toHaveFocus()
  fireEvent.keyDown(
    within(dialog).getByRole("button", { name: /Workspace for Empty folder/ }),
    {
      key: "ArrowDown",
    },
  )
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Team" }))
  const confirm = within(dialog).getByRole("button", { name: "Add and sync" })
  expect(folderSync.save).not.toHaveBeenCalled()
  fireEvent.click(confirm)
  expect(await within(dialog).findByRole("alert")).toHaveTextContent(
    "Could not save folder choices",
  )
  expect(screen.getByText("No folders added yet")).toBeVisible()
  fireEvent.click(confirm)
  expect(
    await screen.findByText("Ready to check for sessions", {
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

  const upload = screen.getByRole("switch", { name: "Upload sessions" })
  new SettingsTargetFocus().attach(container, "sessions", "cloudUpload", 2)()
  expect(upload).toHaveFocus()
  expect(upload).toBeChecked()
  expect(screen.getByText("Choose folders to sync.")).toBeVisible()
  const catalogReads = folderSync.read.mock.calls.length
  publishStatus({
    syncing: true,
    sessionsUploaded: 42,
    uploading: 2,
    sessionsLeft: 3,
    measuredBytesLeft: 4_000_000,
  })
  expect(
    await screen.findByTitle(
      "42 sessions uploaded · at least 3 left · 2 uploading · at least 4 MB remaining",
      {},
      { timeout: 3_000 },
    ),
  ).toBeVisible()
  publishStatus({
    uploading: 0,
    discovering: true,
    coverageGaps: ["IncompleteEvidence"],
  })
  expect(
    await screen.findByTitle(
      "42 sessions uploaded · at least 3 left · at least 4 MB remaining",
    ),
  ).toBeVisible()
  publishStatus({
    discovering: false,
    coverageGaps: [],
    coverageComplete: true,
    measuredBytesLeft: 0,
  })
  expect(await screen.findByTitle("42 sessions uploaded · 3 left")).toBeVisible()
  expect(screen.getByRole("button", { name: "Syncing.." })).toHaveAttribute(
    "aria-disabled",
    "true",
  )
  publishStatus({
    syncing: false,
    sessionsUploaded: 45,
    sessionsLeft: 0,
    coverageComplete: false,
    coverageGaps: ["UnknownActivity"],
    lastCheckedAt: 1,
  })
  expect(await screen.findByTitle("Check complete · 45 sessions uploaded")).toBeVisible()
  publishStatus({ coverageComplete: true, coverageGaps: [] })
  expect(await screen.findByTitle("Up to date · 45 sessions uploaded")).toBeVisible()
  expect(folderSync.read).toHaveBeenCalledTimes(catalogReads)
  expect(screen.queryByText("Cloud upload progress")).not.toBeInTheDocument()

  fireEvent.click(screen.getByRole("button", { name: "Remove Empty folder" }))
  fireEvent.click(
    within(await screen.findByRole("dialog")).getByRole("button", { name: "Cancel" }),
  )
  expect(folderSync.save).toHaveBeenCalledTimes(2)
})

it("allows another check when some sessions could not be checked", async () => {
  const { port, folderSync, publishStatus } = fixture()
  publishStatus({ hasApprovals: true, syncing: true, sessionsLeft: 1 })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  const sync = await screen.findByRole("button", { name: "Syncing.." })
  const result = {
    coveragePending: false,
    coverageGaps: ["IncompleteEvidence"],
    sessionsLeft: 0,
  } as const
  publishStatus({ ...result, syncing: false, sessionsUploaded: 1, lastCheckedAt: 1 })
  expect(
    await screen.findByTitle("Some sessions could not be checked · 1 session uploaded"),
  ).toBeVisible()
  expect(
    screen.getByText("Some sessions could not be checked", { selector: '[role="status"]' }),
  ).toBeInTheDocument()
  expect(sync).not.toHaveAttribute("aria-disabled")
  folderSync.syncNow.mockImplementationOnce(async () => {
    publishStatus({
      check: { id: 1, phase: "finished", acceptedAt: 2, startedAt: 3, finishedAt: 4, result },
    })
    return 1
  })
  await act(async () => fireEvent.click(sync))
  expect(screen.queryByText(/missing details|more sessions|up to date/i)).toBeNull()
  expect(sync).not.toHaveAttribute("aria-disabled")
  publishStatus({ coverageGaps: [], coverageComplete: true })
  expect(await screen.findByTitle("Up to date · 1 session uploaded")).toBeVisible()
  expect(screen.getByText("Some sessions could not be checked.")).toBeVisible()
  folderSync.syncNow.mockResolvedValueOnce(2)
  await act(async () => fireEvent.click(sync))
  expect(folderSync.syncNow).toHaveBeenCalledTimes(2)
  expect(screen.getByRole("button", { name: "Sync now" })).toBe(sync)
  expect(sync).not.toHaveAttribute("aria-disabled")
})

it("offers Sync now for a held upload even when another upload awaits confirmation", async () => {
  const { port, folderSync, publishStatus } = fixture()
  publishStatus({
    hasApprovals: true,
    hasHeldUpload: true,
    sessionsLeft: 2,
    awaitingConfirmation: 1,
    waitingForCloud: true,
  })
  folderSync.syncNow.mockImplementationOnce(async () => {
    publishStatus({ hasHeldUpload: false })
    return null
  })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  await screen.findByTitle(
    "Select Sync now to retry failed requests · at least 2 sessions left",
  )
  fireEvent.click(screen.getByRole("button", { name: "Sync now" }))
  await waitFor(() => expect(folderSync.syncNow).toHaveBeenCalledExactlyOnceWith(binding, 0))
  await screen.findByTitle("At least 2 sessions left · awaiting confirmation")
})

it("retries a held cancellation without enabling uploads or choosing a folder", async () => {
  const { port, folderSync, publishStatus } = fixture()
  publishStatus({ hasHeldRecovery: true, paused: true })
  folderSync.syncNow.mockImplementationOnce(async () => {
    publishStatus({ hasHeldRecovery: false })
    return null
  })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  const sync = await screen.findByRole("button", { name: "Sync now" })
  fireEvent.click(sync)
  expect(folderSync.syncNow).not.toHaveBeenCalled()
  fireEvent.click(screen.getByRole("switch", { name: "Upload sessions" }))
  await screen.findByTitle("Select Sync now to retry cancellation")
  expect(screen.queryByRole("switch", { name: "Upload sessions" })).toBeNull()
  fireEvent.click(screen.getByRole("button", { name: "Sync now" }))
  await waitFor(() => expect(folderSync.syncNow).toHaveBeenCalledTimes(1))
  await waitFor(() => expect(screen.queryByRole("button", { name: "Sync now" })).toBeNull())
  expect(folderSync.save).not.toHaveBeenCalled()
})

it("shows file-read details only in the manual result when no uploads remain", async () => {
  const { port, folderSync, publishStatus } = fixture()
  publishStatus({ hasApprovals: true })
  const result = {
    coverageGaps: ["SourceAccess", "IncompleteEvidence"],
    coveragePending: false,
    sessionsLeft: 0,
  } as const
  folderSync.syncNow.mockImplementationOnce(async () => {
    publishStatus({
      ...result,
      lastCheckedAt: 3,
      check: { id: 1, phase: "finished", acceptedAt: 1, startedAt: 2, finishedAt: 3, result },
    })
    return 1
  })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  await screen.findByRole("switch", { name: "Upload sessions" })
  fireEvent.click(screen.getByRole("button", { name: "Sync now" }))
  expect(await screen.findByTitle("Will check again")).toBeVisible()
  expect(
    screen.getByText("Will check again", { selector: ".sr-only[role=status]" }),
  ).toBeInTheDocument()
  expect(screen.getByText(/session sources could not be read/i)).toHaveAttribute(
    "role",
    "status",
  )
  expect(screen.getByText("Some session sources could not be read.")).toBeVisible()
})

it("shows the result of Sync now while the queue continues in the background", async () => {
  const { port, folderSync, publishStatus } = fixture()
  publishStatus({ hasApprovals: true })
  folderSync.syncNow.mockImplementationOnce(async () => {
    publishStatus({
      syncing: true,
      check: {
        id: 1,
        phase: "requested",
        acceptedAt: 1,
        startedAt: null,
        finishedAt: null,
        result: null,
      },
    })
    return 1
  })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  await screen.findByRole("switch", { name: "Upload sessions" })
  const sync = screen.getByRole("button", { name: "Sync now" })
  fireEvent.click(sync)
  expect(folderSync.syncNow).toHaveBeenCalledExactlyOnceWith(binding, 0)
  expect(await screen.findByTitle("Starting sync…")).toBeVisible()
  publishStatus({
    syncing: true,
    preparing: true,
    coverageGaps: ["SourceAccess"],
    sessionsLeft: 1,
    check: {
      id: 1,
      phase: "finished",
      acceptedAt: 1,
      startedAt: 2,
      finishedAt: 3,
      result: { coverageGaps: ["SourceAccess"], coveragePending: false, sessionsLeft: 1 },
    },
  })
  expect(
    await screen.findByTitle("0 sessions uploaded · at least 1 left · preparing uploads"),
  ).toBeVisible()
  expect(
    screen.getByText(
      "At least 1 session left after the check. Some session sources could not be read.",
      {
        selector: "span:not(.sr-only)",
      },
    ),
  ).toBeVisible()
  expect(screen.getByRole("button", { name: "Syncing.." })).toBe(sync)
  expect(sync).toHaveAttribute("aria-disabled", "true")
  publishStatus({ syncing: false, preparing: false })
  expect(await screen.findByRole("button", { name: "Sync now" })).toBe(sync)
  expect(sync).not.toHaveAttribute("aria-disabled", "true")
})

it("uses a fresh status when Sync now races automatic work and returns no request", async () => {
  const { port, folderSync, publishStatus } = fixture()
  publishStatus({ hasApprovals: true, sessionsLeft: 3 })
  const idle = await folderSync.readStatus(binding)
  let deliver!: (status: CloudFolderSyncStatus) => void
  folderSync.syncNow.mockImplementationOnce(async () => {
    folderSync.readStatus.mockImplementationOnce(
      () => new Promise((resolve) => (deliver = resolve)),
    )
    return null
  })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  await screen.findByRole("switch", { name: "Upload sessions" })
  const sync = screen.getByRole("button", { name: "Sync now" })
  await act(async () => fireEvent.click(sync))
  expect(screen.getByRole("button", { name: "Sync now" })).toBe(sync)
  expect(sync).toHaveAttribute("aria-disabled", "true")
  fireEvent.click(sync, { detail: 0 })
  expect(folderSync.syncNow).toHaveBeenCalledTimes(1)

  await act(async () => deliver({ ...idle, syncing: true }))
  expect(screen.getByTitle("0 sessions uploaded · at least 3 left")).toBeVisible()
  expect(sync).toHaveAttribute("aria-disabled", "true")
  expect(screen.queryByText(/after the check|could not start/i)).not.toBeInTheDocument()
  publishStatus({ waitingForCloud: true })
  expect(
    await screen.findByTitle("At least 3 sessions left · waiting for Antiburn"),
  ).toBeVisible()
  expect(screen.getByRole("button", { name: "Sync now" })).toBe(sync)
  expect(sync).not.toHaveAttribute("aria-disabled")
})

it("expires a stalled read after Sync now and can recover with an explicit retry", async () => {
  vi.useFakeTimers({
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "performance"],
  })
  onTestFinished(() => {
    vi.useRealTimers()
  })
  const { port, folderSync, publishStatus } = fixture()
  publishStatus({ hasApprovals: true, coverageComplete: true })
  const status = await folderSync.readStatus(binding)
  folderSync.syncNow.mockImplementationOnce(async () => {
    folderSync.readStatus.mockImplementation(() => new Promise(() => {}))
    return 1
  })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  await act(async () => {})
  const sync = screen.getByRole("button", { name: "Sync now" })
  await act(async () => fireEvent.click(sync))
  expect(screen.getByRole("button", { name: "Syncing.." })).toBe(sync)
  await act(() => vi.advanceTimersByTimeAsync(6_000))
  expect(screen.getByTitle("Could not check sync status")).toBeVisible()
  expect(screen.getByRole("button", { name: "Sync now" })).toBe(sync)
  expect(sync).toHaveAttribute("aria-disabled", "true")
  fireEvent.click(sync, { detail: 0 })
  expect(folderSync.syncNow).toHaveBeenCalledTimes(1)

  // The fallback read also stalls. Retry must start another read.
  await act(() => vi.advanceTimersByTimeAsync(4_000))
  folderSync.readStatus.mockResolvedValue({
    ...status,
    check: {
      id: 1,
      phase: "finished",
      acceptedAt: 1,
      startedAt: 2,
      finishedAt: 3,
      result: { coverageGaps: [], coveragePending: false, sessionsLeft: 0 },
    },
  })
  await act(async () =>
    fireEvent.click(screen.getByRole("button", { name: "Retry sync status" })),
  )
  expect(screen.getByTitle("Up to date")).toBeVisible()
  expect(screen.getByText("No sessions left after the check.")).toBeVisible()
  expect(sync).not.toHaveAttribute("aria-disabled")
})

it("pauses during a requested check and keeps upload progress when workspace refresh fails", async () => {
  const { port, folderSync, publishStatus } = fixture()
  publishStatus({ hasApprovals: true, sessionsLeft: 1 })
  let acknowledge!: (id: number) => void
  folderSync.syncNow.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        acknowledge = resolve
      }),
  )
  folderSync.refreshWorkspaces.mockRejectedValueOnce(new Error("workspace service unavailable"))
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  const pause = await screen.findByRole("switch", { name: "Upload sessions" })
  const sync = screen.getByRole("button", { name: "Sync now" })
  fireEvent.click(sync)
  fireEvent.click(sync, { detail: 0 })
  publishStatus({ syncing: true, uploading: 1 })
  fireEvent.click(screen.getByRole("button", { name: "Refresh workspaces" }))
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not refresh workspaces.")
  expect(
    await screen.findByTitle("0 sessions uploaded · at least 1 left · 1 uploading"),
  ).toBeVisible()
  fireEvent.click(pause)
  expect(folderSync.setPaused).toHaveBeenCalledExactlyOnceWith(binding, 0, true)
  expect(folderSync.syncNow).toHaveBeenCalledOnce()
  await act(async () => acknowledge(2))
  expect(
    await screen.findByTitle("Pausing sync… · 0 sessions uploaded · at least 1 left"),
  ).toBeVisible()
  expect(screen.getByRole("button", { name: "Syncing.." })).toBe(sync)
  publishStatus({ syncing: false, uploading: 0 })
  expect(await screen.findByTitle("Sync paused · at least 1 session left")).toBeVisible()
  expect(screen.getByRole("button", { name: "Sync now" })).toBe(sync)
  expect(sync).toHaveAttribute("aria-disabled", "true")
})

it("shows a saved pause when the next upload status read fails", async () => {
  const { port, folderSync, publishStatus } = fixture()
  publishStatus({ hasApprovals: true, sessionsLeft: 2, measuredBytesLeft: 350 })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  const toggle = await screen.findByRole("switch", {
    name: "Upload sessions",
  })
  const visible = { selector: "span:not(.sr-only)" }
  expect(
    await screen.findByTitle(
      "At least 2 sessions left · at least 350 B remaining",
      {},
      { timeout: 3_000 },
    ),
  ).toBeVisible()

  folderSync.readStatus.mockRejectedValue(new Error("status unavailable"))
  fireEvent.click(toggle)
  await waitFor(() => expect(toggle).not.toBeChecked())
  expect(screen.getByText("Sync paused · at least 2 sessions left", visible)).toBeVisible()
  expect(screen.queryByText(/350 B remaining/, visible)).not.toBeInTheDocument()
})

it("keeps recent progress on a read failure and drops it when saved choices change", async () => {
  const { port, folderSync, publish, publishStatus } = fixture()
  publishStatus({ hasApprovals: true, sessionsLeft: 2, measuredBytesLeft: 350 })
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  const progress = "At least 2 sessions left · at least 350 B remaining"
  const visible = { selector: "span:not(.sr-only)" }
  expect(await screen.findByTitle(progress, {}, { timeout: 3_000 })).toBeVisible()
  const sync = screen.getByRole("button", { name: "Sync now" })
  folderSync.readStatus.mockRejectedValueOnce(new Error("status unavailable"))
  fireEvent.focus(window)
  await waitFor(() => expect(sync).toHaveAttribute("aria-disabled", "true"))
  expect(screen.getByText(progress, visible)).toBeVisible()
  fireEvent.click(sync)
  expect(folderSync.syncNow).not.toHaveBeenCalled()

  publish({ revision: "1:changed" })
  expect(await screen.findByTitle("Could not check sync status")).toBeVisible()
  expect(screen.getByRole("button", { name: "Retry sync status" })).toBeEnabled()
  expect(screen.queryByText(progress, visible)).not.toBeInTheDocument()

  publishStatus({
    savedRevision: 1,
    sessionsLeft: 0,
    measuredBytesLeft: null,
    coverageComplete: true,
  })
  expect(await screen.findByText("Up to date", visible)).toBeVisible()
  expect(screen.getByRole("button", { name: "Sync now" })).not.toHaveAttribute(
    "aria-disabled",
    "true",
  )
})

it("retries status inside the review without losing edits or starting uploads", async () => {
  const { port, folderSync } = fixture()
  const status = await folderSync.readStatus(binding)
  folderSync.readStatus.mockRejectedValue(new Error("status unavailable"))
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  expect(await screen.findByTitle("Could not check sync status")).toBeVisible()
  fireEvent.click(await screen.findByRole("button", { name: "Add folder" }))
  const dialog = within(await screen.findByRole("dialog"))
  fireEvent.keyDown(
    dialog.getByRole("button", { name: "Workspace for Empty folder, Personal" }),
    { key: "ArrowDown" },
  )
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Team" }))
  expect(dialog.getByRole("button", { name: "Add and sync" })).toBeDisabled()
  folderSync.readStatus.mockResolvedValue({ ...status, paused: true })
  fireEvent.click(dialog.getByRole("button", { name: "Retry sync status" }))
  expect(await dialog.findByRole("button", { name: "Add folder" })).toBeEnabled()
  expect(dialog.getByRole("button", { name: "Workspace for Empty folder, Team" })).toBeVisible()
  expect(folderSync.save).not.toHaveBeenCalled()
  expect(folderSync.setPaused).not.toHaveBeenCalled()
  expect(folderSync.syncNow).not.toHaveBeenCalled()
})

it("can retry a cold status failure without starting a check", async () => {
  const { port, folderSync, publishStatus } = fixture()
  publishStatus({ hasApprovals: true, coverageComplete: true })
  const status = await folderSync.readStatus(binding)
  folderSync.readStatus.mockRejectedValue(new Error("status unavailable"))
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  expect(await screen.findByTitle("Could not check sync status")).toBeVisible()
  expect(screen.getByRole("button", { name: "Sync now" })).toHaveAttribute(
    "aria-disabled",
    "true",
  )

  folderSync.readStatus.mockResolvedValue(status)
  fireEvent.click(screen.getByRole("button", { name: "Retry sync status" }))
  expect(await screen.findByTitle("Up to date")).toBeVisible()
  expect(screen.getByRole("button", { name: "Sync now" })).not.toHaveAttribute("aria-disabled")
  expect(folderSync.syncNow).not.toHaveBeenCalled()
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
  await screen.findByText("Checking sync status…", { selector: "span:not(.sr-only)" })
  expect(screen.getByTitle("Checking sync status…")).toHaveAttribute("tabindex", "-1")
  expect(screen.getByRole("button", { name: "Sync now" })).toHaveAttribute(
    "aria-disabled",
    "true",
  )
  expect(screen.getByRole("button", { name: "Sync now" })).toHaveAttribute("tabindex", "-1")
  fireEvent.click(screen.getByRole("button", { name: "Sync now" }), { detail: 0 })
  expect(folderSync.syncNow).not.toHaveBeenCalled()
  const row = container.querySelector('[data-settings-control="cloudUpload"]')
  expect(row).toHaveAttribute("data-settings-target-pending", "true")
  await act(async () => deliver(status))
  const toggle = await screen.findByRole("switch", {
    name: "Upload sessions",
  })
  await waitFor(() => expect(toggle).toHaveFocus())
  expect(toggle).toBeChecked()
  expect(screen.getByTitle("Ready to check for sessions")).toHaveAttribute("tabindex", "0")
  expect(folderSync.setPaused).not.toHaveBeenCalled()
  stop()
})

it("waits for the upload setup action if the first folder read fails", async () => {
  const { port, folderSync } = fixture()
  folderSync.read.mockRejectedValueOnce(new Error("catalog is not ready"))
  const container = document.createElement("div")
  document.body.append(container)
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />, {
    container,
  })
  const stop = new SettingsTargetFocus().attach(container, "sessions", "cloudUpload", 1)
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not load folders to sync.")
  expect(container.querySelector('[data-settings-control="cloudUpload"]')).toHaveAttribute(
    "data-settings-target-pending",
    "true",
  )
  fireEvent.click(screen.getByRole("button", { name: "Try again" }))
  expect(folderSync.read).toHaveBeenLastCalledWith(binding, true)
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
  await screen.findByRole("switch", { name: "Upload sessions" })
  fireEvent.click(screen.getByRole("button", { name: "Refresh workspaces" }))
  expect(await screen.findByRole("button", { name: "Sign in with GitHub" })).toBeVisible()
  expect(screen.queryByText("Signed in as Example")).toBeNull()
  expect(screen.queryByText("Up to date")).toBeNull()
})

it("allows capture recovery with the same draft and keeps Back free of upload consent", async () => {
  const { port, folderSync, publish } = fixture()
  const done = vi.fn()
  publish({ availability: "capture-unavailable" })
  const onBack = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={onBack} onComplete={done} />)
  fireEvent.click(await screen.findByRole("button", { name: "Add folder" }))
  expect(await screen.findByText("Empty folder")).toBeVisible()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(screen.queryByRole("button", { name: "Continue locally" })).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole("button", { name: "Try again" }))
  expect(folderSync.read).toHaveBeenLastCalledWith(binding, true)
  publish({ availability: "ready" })
  await waitFor(() =>
    expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled(),
  )
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  expect(await screen.findByRole("button", { name: "Continue to folders" })).toBeEnabled()
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  expect(onBack).toHaveBeenCalledOnce()
  expect(done).not.toHaveBeenCalled()
  expect(folderSync.save).not.toHaveBeenCalled()
})

it("saves the current onboarding choices against the first verified workspace revision", async () => {
  const { port, folderSync, publish } = fixture()
  const initial = await folderSync.read(binding)
  const otherFolder = {
    ...emptyFolder,
    id: "other",
    name: "Other folder",
    displayPath: "/Example/Other folder",
  }
  const inputs = { ...initial.inputs, folders: [emptyFolder, otherFolder] }
  publish({
    revision: "0:unchecked",
    workspaceCount: null,
    availability: "workspace-access",
    inputs: {
      ...inputs,
      workspaces: [{ ...inputs.workspaces[0]!, unavailableReason: "workspace-access" }],
    },
    saved: {
      roots: inputs.folders.map(({ id }) => ({
        folderId: id,
        workspaceId: binding.destinationId,
      })),
      reviewedIds: inputs.folders.map(({ id }) => id),
    },
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  fireEvent.click(await screen.findByRole("button", { name: "Remove Other folder" }))
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(start).toBeDisabled()
  const read = folderSync.read.getMockImplementation()!
  folderSync.read.mockImplementationOnce(async (...args) => {
    publish({
      revision: "0:verified",
      workspaceCount: initial.workspaceCount,
      availability: "ready",
      inputs,
    })
    return read(...args)
  })

  fireEvent.click(screen.getByRole("button", { name: "Try again" }))
  await waitFor(() => expect(start).toBeEnabled())
  expect(screen.queryByText("Other folder")).not.toBeInTheDocument()
  fireEvent.click(start)
  expect(
    await screen.findByRole("heading", { name: "Your folder choices are saved" }),
  ).toBeVisible()
  expect(folderSync.save).toHaveBeenCalledExactlyOnceWith(
    binding,
    expect.objectContaining({
      expectedRevision: "0:verified",
      approveFolderIds: [emptyFolder.id],
    }),
  )
})

it("requires another review when verified workspace membership changes during onboarding", async () => {
  const { port, folderSync, publish } = fixture()
  folderSync.save.mockResolvedValueOnce({ outcome: "conflict" })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  fireEvent.click(await screen.findByRole("button", { name: "Add folder" }))
  const workspace = await screen.findByRole("button", {
    name: "Workspace for Empty folder, Personal",
  })
  await act(async () => publish({ revision: "0:changed-membership" }))
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  expect(await screen.findByRole("button", { name: "Reload saved folders" })).toBeVisible()
  expect(workspace).toBeVisible()
  expect(folderSync.save).toHaveBeenCalledExactlyOnceWith(
    binding,
    expect.objectContaining({ expectedRevision: "0:initial" }),
  )
})

it("shows how to leave folder setup when device access needs an update", async () => {
  const { port, folderSync, publish } = fixture()
  const onBack = vi.fn()
  publish({ availability: "device-access" })
  render(<CloudOnboarding port={port} analytics={false} onBack={onBack} onComplete={vi.fn()} />)

  expect(
    await screen.findByText(
      "If Back returns you to account setup, select Back again. On the sync introduction, select Use locally for now, then update device access in Settings > Sessions.",
    ),
  ).toBeVisible()
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  expect(await screen.findByRole("button", { name: "Continue to folders" })).toBeEnabled()
  expect(onBack).not.toHaveBeenCalled()
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  expect(onBack).toHaveBeenCalledOnce()
  expect(folderSync.save).not.toHaveBeenCalled()
})

it("keeps committed folder choices if the status refresh fails and an older read finishes", async () => {
  const { port, folderSync, publish } = fixture()
  render(<SettingsCloud session={new CloudSession(port, cloudSettingsSessionOptions)} />)
  fireEvent.click(await screen.findByRole("button", { name: "Add folder" }))
  const dialog = await screen.findByRole("dialog", {
    name: "Choose where sessions from ‘Empty folder’ sync",
  })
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
  fireEvent.click(within(dialog).getByRole("button", { name: "Add and sync" }))
  expect(await screen.findByText("Could not check folders to sync.")).toBeVisible()
  expect(dialog).not.toBeInTheDocument()
  await act(async () => finishOldRead(oldSnapshot))
  expect(
    screen.getByRole("button", { name: "Workspace for Empty folder, Personal" }),
  ).toBeVisible()
  expect(screen.getByText("Could not check folders to sync.")).toBeVisible()
  fireEvent.click(screen.getByRole("button", { name: "Try again" }))
  expect(
    await screen.findByText("Ready to check for sessions", {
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
  const dialog = await screen.findByRole("dialog", {
    name: "Choose where sessions from ‘Empty folder’ sync",
  })
  fireEvent.keyDown(
    within(dialog).getByRole("button", { name: /Workspace for Empty folder/ }),
    {
      key: "ArrowDown",
    },
  )
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Team" }))
  const confirm = within(dialog).getByRole("button", { name: "Add and sync" })
  fireEvent.click(confirm)
  publish({
    revision: "1:other-window",
    saved: {
      roots: [{ folderId: "empty", workspaceId: binding.destinationId }],
      reviewedIds: ["empty"],
    },
  })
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

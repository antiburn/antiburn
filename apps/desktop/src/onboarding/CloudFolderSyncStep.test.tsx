import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react"
import { beforeAll, expect, it, vi } from "vitest"
import { CloudFolderSyncStep } from "./CloudFolderSyncStep"
import type {
  FolderSyncActions,
  FolderSyncInputs,
  PickerOutcome,
  ReadyFolder,
} from "./folderSyncDraft"

const inputs: FolderSyncInputs = {
  workspaces: [
    { id: "personal", kind: "personal", label: "Personal" },
    { id: "team", kind: "team", label: "Studio Team" },
  ],
  suggestionIds: ["studio"],
  folders: [
    {
      id: "studio",
      parentId: null,
      name: "Studio",
      displayPath: "~/Studio",
      kind: "folder",
      access: "ready",
    },
    {
      id: "brand",
      parentId: "studio",
      name: "Brand",
      displayPath: "~/Studio/Brand",
      kind: "repository",
      access: "ready",
      counts: { sessions: 4 },
    },
    {
      id: "campaigns",
      parentId: "studio",
      name: "Campaigns",
      displayPath: "~/Studio/Campaigns",
      kind: "folder",
      access: "ready",
    },
    {
      id: "new",
      parentId: null,
      name: "New project",
      displayPath: "~/New",
      kind: "folder",
      access: "ready",
      counts: { sessions: 0 },
    },
    {
      id: "locked",
      parentId: null,
      name: "Documents",
      displayPath: "~/Documents",
      kind: "folder",
      access: "requires-access",
    },
    {
      id: "secret",
      parentId: "locked",
      name: "Notes",
      displayPath: "~/Documents/Notes",
      kind: "folder",
      access: "ready",
    },
  ],
}
function callbacks(overrides: Partial<FolderSyncActions> = {}): FolderSyncActions {
  return {
    pickFolder: vi.fn(() => ({ kind: "cancelled" as const })),
    requestAccess: vi.fn(() => "denied" as const),
    startSync: vi.fn(),
    onBack: vi.fn(),
    onContinueLocally: vi.fn(),
    ...overrides,
  }
}
beforeAll(() => {
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute("open", "")
  }
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute("open")
  }
  HTMLElement.prototype.scrollIntoView = vi.fn()
})
async function chooseWorkspace(folder: string, workspace: string) {
  const button = screen.getByRole("button", { name: new RegExp(`^Workspace for ${folder},`) })
  fireEvent.keyDown(button, { key: "ArrowDown" })
  const option = await screen.findByRole("menuitemradio", { name: workspace })
  fireEvent.click(option)
}
it("submits an immutable zero-session choice once and keeps local navigation separate", async () => {
  const startSync = vi.fn<(ready: readonly ReadyFolder[]) => void>()
  const actions = callbacks({
    pickFolder: vi.fn(() => ({ kind: "picked" as const, folderId: "new" })),
    startSync,
  })
  render(<CloudFolderSyncStep inputs={inputs} actions={actions} />)
  expect(screen.getByRole("heading", { level: 1 })).toHaveFocus()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  fireEvent.click(screen.getByRole("button", { name: "Add folder" }))
  expect(await screen.findByText("0 sessions")).toBeVisible()
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  await waitFor(() =>
    expect(startSync).toHaveBeenCalledExactlyOnceWith([
      { folderId: "new", workspaceId: "personal", assignment: "explicit" },
    ]),
  )
  expect(Object.isFrozen(startSync.mock.calls[0]![0])).toBe(true)
  expect(Object.isFrozen(startSync.mock.calls[0]![0][0])).toBe(true)
  await waitFor(() =>
    expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled(),
  )
  fireEvent.click(screen.getByRole("button", { name: "Continue locally" }))
  expect(actions.onContinueLocally).toHaveBeenCalledOnce()
  expect(startSync).toHaveBeenCalledOnce()
})
it("returns picker cancellation to its opener and ignores a late result after unmount", async () => {
  let resolve!: (value: PickerOutcome) => void
  const actions = callbacks({
    pickFolder: () =>
      new Promise((done) => {
        resolve = done
      }),
  })
  const view = render(<CloudFolderSyncStep inputs={inputs} actions={actions} />)
  const opener = screen.getByRole("button", { name: "Add a folder" })
  fireEvent.click(opener)
  await act(async () => resolve({ kind: "cancelled" }))
  expect(opener).toHaveFocus()
  fireEvent.click(opener)
  view.unmount()
  await act(async () => resolve({ kind: "picked", folderId: "locked" }))
  expect(actions.requestAccess).not.toHaveBeenCalled()
})
it("keeps denied branches blocked until access is granted", async () => {
  const requestAccess = vi
    .fn<FolderSyncActions["requestAccess"]>()
    .mockReturnValueOnce("denied")
    .mockReturnValueOnce("granted")
  const actions = callbacks({
    pickFolder: () => ({ kind: "picked", folderId: "locked" }),
    requestAccess,
  })
  render(<CloudFolderSyncStep inputs={inputs} actions={actions} />)
  fireEvent.click(screen.getByRole("button", { name: "Add folder" }))
  const resolve = await screen.findByRole("button", { name: "Resolve access for Documents" })
  await waitFor(() => expect(resolve).toBeEnabled())
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(screen.queryByText("Notes")).not.toBeInTheDocument()
  fireEvent.click(resolve)
  expect(await screen.findByText("Notes")).toBeVisible()
  expect(requestAccess).toHaveBeenNthCalledWith(2, "locked")
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  expect(actions.startSync).toHaveBeenCalledWith([
    { folderId: "locked", workspaceId: "personal", assignment: "explicit" },
    { folderId: "secret", workspaceId: "personal", assignment: "inherited" },
  ])
})
it("confirms mixed overlap once and preserves both explicit destinations", async () => {
  render(
    <CloudFolderSyncStep
      inputs={inputs}
      seed={{
        roots: [
          { folderId: "brand", workspaceId: "personal" },
          { folderId: "campaigns", workspaceId: "team" },
        ],
      }}
      actions={callbacks()}
    />,
  )
  fireEvent.click(screen.getByRole("button", { name: "Add Studio" }))
  const dialog = screen.getByRole("dialog", { name: "Add Studio?" })
  expect(within(dialog).getByRole("button", { name: "Cancel" })).toHaveFocus()
  expect(within(dialog).getByRole("button", { name: "Add Studio" })).toBeDisabled()
  await chooseWorkspace("Studio", "Studio Team")
  expect(within(dialog).getByRole("button", { name: "Team privacy for Studio" })).toBeVisible()
  fireEvent.click(within(dialog).getByRole("button", { name: "Add Studio" }))
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Workspace for Brand, Personal" })).toBeVisible()
  expect(
    screen.getByRole("button", { name: "Workspace for Campaigns, Studio Team" }),
  ).toBeVisible()
  expect(screen.getByRole("button", { name: "Team privacy for Campaigns" })).toBeVisible()
})
it("requires confirmation for inherited changes and can retain the entire branch", async () => {
  render(
    <CloudFolderSyncStep
      inputs={inputs}
      seed={{ roots: [{ folderId: "studio", workspaceId: "team" }] }}
      actions={callbacks()}
    />,
  )
  await chooseWorkspace("Brand", "Personal")
  const change = screen.getByRole("dialog", { name: "Change Brand’s workspace?" })
  await waitFor(() =>
    expect(within(change).getByRole("button", { name: "Cancel" })).toHaveFocus(),
  )
  fireEvent.click(within(change).getByRole("button", { name: "Cancel" }))
  expect(screen.getByRole("button", { name: "Workspace for Brand, Studio Team" })).toBeVisible()
  await chooseWorkspace("Brand", "Personal")
  fireEvent.click(screen.getByRole("button", { name: "Use Personal" }))
  fireEvent.click(screen.getByRole("button", { name: "Remove Studio" }))
  const removal = screen.getByRole("dialog", { name: "Remove Studio?" })
  expect(within(removal).getByText("Campaigns")).toBeVisible()
  fireEvent.click(within(removal).getByRole("button", { name: "Keep all subfolders" }))
  expect(screen.getByRole("button", { name: "Workspace for Brand, Personal" })).toBeVisible()
  expect(
    screen.getByRole("button", { name: "Workspace for Campaigns, Studio Team" }),
  ).toBeVisible()
  expect(screen.queryByRole("button", { name: "Remove Studio" })).not.toBeInTheDocument()
  expect(document.getElementById("folder-sync-row-brand")).toHaveFocus()
})
it("removes the parent and all its subfolders when Remove all is confirmed", async () => {
  render(
    <CloudFolderSyncStep
      inputs={inputs}
      seed={{ roots: [{ folderId: "studio", workspaceId: "team" }] }}
      actions={callbacks()}
    />,
  )
  await chooseWorkspace("Brand", "Personal")
  fireEvent.click(screen.getByRole("button", { name: "Use Personal" }))
  fireEvent.click(screen.getByRole("button", { name: "Remove Studio" }))
  fireEvent.click(screen.getByRole("button", { name: "Remove all" }))
  expect(screen.queryByRole("button", { name: "Remove Brand" })).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Remove Campaigns" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Add folder" })).toHaveFocus()
})
it("makes collapsed branches inert and reveals duplicates without adding roots", async () => {
  const actions = callbacks({ pickFolder: () => ({ kind: "picked", folderId: "brand" }) })
  render(
    <CloudFolderSyncStep
      inputs={inputs}
      seed={{ roots: [{ folderId: "studio", workspaceId: "personal" }] }}
      actions={actions}
    />,
  )
  fireEvent.click(screen.getByRole("button", { name: "Subfolders of Studio" }))
  expect(document.getElementById("folder-sync-row-studio-children")).toHaveAttribute("inert")
  fireEvent.click(screen.getByRole("button", { name: "Add folder" }))
  await waitFor(() => expect(document.getElementById("folder-sync-row-brand")).toHaveFocus())
  expect(screen.getAllByRole("button", { name: "Remove Brand" })).toHaveLength(1)
  expect(screen.getByRole("button", { name: "Subfolders of Studio" })).toHaveAttribute(
    "aria-expanded",
    "true",
  )
})

import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react"
import { beforeAll, expect, it, vi } from "vitest"
import { CloudFolderSyncStep, type FolderSyncEditorConfirmation } from "./CloudFolderSyncStep"
import type {
  FolderSyncActions,
  FolderSyncInputs,
  FolderSyncSeed,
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

it("offers a single picker before and after a manual pick without suggesting a path", async () => {
  const actions = callbacks({
    pickFolder: vi.fn(() => ({ kind: "picked" as const, folderId: "new" })),
  })
  render(<CloudFolderSyncStep inputs={{ ...inputs, suggestionIds: [] }} actions={actions} />)
  const add = screen.getByRole("button", { name: "Add folder" })
  expect(add).toHaveAccessibleDescription(
    "Have a project you want to sync? Choose the folder where you keep it.",
  )
  expect(screen.queryByRole("heading", { name: "Suggested" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  fireEvent.click(within(add).getByText("Add folder"))
  expect(
    await screen.findByRole("button", { name: "Workspace for New project, Personal" }),
  ).toBeVisible()
  expect(actions.pickFolder).toHaveBeenCalledOnce()
  expect(screen.getByRole("button", { name: "Add folder" })).toBe(add)
  expect(add).toHaveAccessibleDescription(
    "Have another project to sync? Choose the folder where you keep it.",
  )
  expect(screen.queryByRole("heading", { name: "Suggested" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled()
  expect(actions.startSync).not.toHaveBeenCalled()
})

it("keeps focus on Add folder when late suggestions move the action between the card and header", () => {
  const actions = callbacks()
  const seed = { roots: [{ folderId: "new", workspaceId: "personal" }] }
  const editor = (catalog: FolderSyncInputs) => (
    <CloudFolderSyncStep inputs={catalog} seed={seed} actions={actions} />
  )
  const empty = { ...inputs, suggestionIds: [] }
  const view = render(editor(empty))
  const add = () => screen.getByRole("button", { name: "Add folder" })
  expect(add()).toHaveAccessibleDescription(/Have another project/)
  add().focus()
  view.rerender(editor(inputs))
  expect(add()).not.toHaveAccessibleDescription()
  expect(add()).toHaveFocus()
  expect(screen.getByRole("heading", { name: "Suggested" })).toBeVisible()
  expect(actions.pickFolder).not.toHaveBeenCalled()
})

it("replaces the final suggestion with a prompt for another folder", async () => {
  render(<CloudFolderSyncStep inputs={inputs} actions={callbacks()} />)
  const add = screen.getByRole("button", { name: "Add folder" })
  expect(add).toHaveAccessibleDescription(
    "Have a project you want to sync? Add your own folder or use a suggestion below.",
  )
  const suggestion = screen.getByRole("button", { name: "Add Studio" })
  suggestion.focus()
  fireEvent.click(suggestion)
  expect(screen.queryByRole("heading", { name: "Suggested" })).not.toBeInTheDocument()
  expect(add).toHaveAccessibleDescription(/Have another project to sync/)
  await waitFor(() => expect(add).toHaveFocus())
})

it("returns picker errors to the header if a suggestion arrives during a pick", async () => {
  let reject!: (reason: Error) => void
  const actions = callbacks({
    pickFolder: () =>
      new Promise((_, fail) => {
        reject = fail
      }),
  })
  const seed = { roots: [{ folderId: "new", workspaceId: "personal" }] }
  const view = render(
    <CloudFolderSyncStep
      inputs={{ ...inputs, suggestionIds: [] }}
      seed={seed}
      actions={actions}
    />,
  )
  const card = screen.getByRole("button", { name: "Add folder" })
  fireEvent.click(card)
  view.rerender(<CloudFolderSyncStep inputs={inputs} seed={seed} actions={actions} />)
  await act(async () => reject(new Error("Picker unavailable")))
  const add = screen.getByRole("button", { name: "Add folder" })
  expect(add).not.toBe(card)
  expect(add).toHaveAccessibleDescription(/Could not choose a folder/)
  expect(add).toHaveFocus()
})

it("uses distinct subtree and exact totals as the parent expands", () => {
  const folders = inputs.folders.map((folder) => {
    if (folder.id === "studio")
      return {
        ...folder,
        sessionCount: { status: "lower-bound", exact: 2, subtree: 3 } as const,
      }
    if (folder.id === "brand")
      return {
        ...folder,
        sessionCount: { status: "lower-bound", exact: 0, subtree: 1 } as const,
      }
    return folder
  })
  render(
    <CloudFolderSyncStep
      inputs={{ ...inputs, folders }}
      actions={callbacks()}
      seed={{ roots: [{ folderId: "studio", workspaceId: "personal" }] }}
    />,
  )
  const disclosure = screen.getByRole("button", { name: "Subfolders of Studio" })
  if (disclosure.getAttribute("aria-expanded") === "true") fireEvent.click(disclosure)
  expect(screen.getByText("At least 3 sessions")).toBeVisible()
  fireEvent.click(disclosure)
  expect(screen.getByText("At least 2 sessions")).toBeVisible()
  expect(screen.queryByText("At least 3 sessions")).toBeNull()
  expect(screen.queryByText("At least 0 sessions")).toBeNull()
  expect(screen.queryByText("At least 1 session")).toBeNull()
})

it("keeps an inherited worktree grouped when its primary changes workspace", async () => {
  const folders: FolderSyncInputs["folders"] = [
    ...inputs.folders.map((folder) =>
      folder.id === "brand" ? { ...folder, counts: { sessions: 4, worktrees: 2 } } : folder,
    ),
    {
      id: "hotfix",
      parentId: "studio",
      primaryCheckoutId: "brand",
      sameOriginAsPrimary: true,
      name: "Hotfix",
      displayPath: "~/Studio/Hotfix",
      kind: "repository",
      access: "ready",
    },
    {
      id: "support",
      parentId: "studio",
      primaryCheckoutId: "brand",
      sameOriginAsPrimary: true,
      name: "Support",
      displayPath: "~/Studio/Support",
      kind: "repository",
      access: "ready",
    },
  ]
  const actions = callbacks()
  const renderStep = (catalog: typeof folders) => (
    <CloudFolderSyncStep
      inputs={{ ...inputs, folders: catalog }}
      actions={actions}
      seed={{
        roots: [{ folderId: "studio", workspaceId: "personal" }],
        assignments: { support: "team" },
      }}
    />
  )
  const view = render(
    renderStep(folders.map(({ primaryCheckoutId: _primary, ...folder }) => folder)),
  )
  screen.getByRole("button", { name: "Workspace for Hotfix, Personal" }).focus()
  view.rerender(renderStep(folders))
  const primary = screen.getByRole("group", { name: "Brand, ~/Studio/Brand" })
  expect(primary).toHaveFocus()
  expect(within(primary).getByText("2 worktrees")).toBeVisible()
  expect(within(primary).queryByRole("button", { name: /worktrees/i })).toBeNull()
  expect(screen.queryByRole("group", { name: "Hotfix, ~/Studio/Hotfix" })).toBeNull()
  expect(screen.getByRole("group", { name: "Support, ~/Studio/Support" })).toBeVisible()
  await chooseWorkspace("Brand", "Studio Team")
  fireEvent.click(screen.getByRole("button", { name: "Change workspace" }))
  expect(screen.getByRole("button", { name: "Workspace for Brand, Studio Team" })).toBeVisible()
  expect(screen.queryByText("Hotfix")).not.toBeInTheDocument()
  expect(
    screen.getByRole("button", { name: "Workspace for Support, Studio Team" }),
  ).toBeVisible()
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  expect(actions.startSync).toHaveBeenCalledWith(
    expect.arrayContaining([
      { folderId: "brand", workspaceId: "team", assignment: "explicit" },
      { folderId: "support", workspaceId: "team", assignment: "explicit" },
    ]),
  )
  expect(actions.startSync).not.toHaveBeenCalledWith(
    expect.arrayContaining([expect.objectContaining({ folderId: "hotfix" })]),
  )
  await waitFor(() =>
    expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled(),
  )
})

it("keeps separate saved choices and focus while Settings waits for grouping", () => {
  const clone = {
    id: "clone",
    parentId: "studio",
    name: "Brand clone",
    displayPath: "~/Studio/brand-clone",
    kind: "repository",
    access: "ready",
  } as const
  const separate = { ...clone, id: "separate", name: "Separate workspace" }
  const actions = callbacks()
  const editor = (pending: boolean) => (
    <CloudFolderSyncStep
      settings
      actions={actions}
      inputs={{
        ...inputs,
        folders: [
          ...inputs.folders.map((folder) =>
            folder.id === "brand" ? { ...folder, checkoutPending: pending } : folder,
          ),
          ...[clone, separate].map((folder) =>
            pending
              ? { ...folder, checkoutPending: true }
              : { ...folder, primaryCheckoutId: "brand", sameOriginAsPrimary: true },
          ),
        ],
      }}
      seed={{
        roots: [{ folderId: "studio", workspaceId: "personal" }],
        assignments: { separate: "team" },
        reviewedIds: ["studio", "brand", "clone", "separate"],
      }}
    />
  )
  const view = render(editor(true))
  const ownWorkspace = screen.getByRole("button", {
    name: "Workspace for Separate workspace, Studio Team",
  })
  ownWorkspace.focus()
  expect(screen.queryByRole("button", { name: /^Workspace for Brand,/ })).toBeNull()
  expect(screen.queryByRole("button", { name: /^Workspace for Brand clone,/ })).toBeNull()

  view.rerender(editor(false))
  expect(screen.getByRole("button", { name: "Workspace for Brand, Personal" })).toBeVisible()
  expect(screen.queryByRole("button", { name: /^Workspace for Brand clone,/ })).toBeNull()
  expect(ownWorkspace).toHaveFocus()
})

it("revokes a saved inherited clone when its primary moves and keeps it hidden on reopen", async () => {
  const catalog: FolderSyncInputs = {
    ...inputs,
    folders: [
      ...inputs.folders,
      {
        id: "clone",
        parentId: "studio",
        primaryCheckoutId: "brand",
        sameOriginAsPrimary: true,
        name: "Brand clone",
        displayPath: "~/Studio/Brand clone",
        kind: "repository",
        access: "ready",
      },
    ],
  }
  const actions = callbacks()
  const save = vi.fn<FolderSyncEditorConfirmation["save"]>(async (draft) => {
    const saved = { ...draft, reviewedIds: draft.reviewedIds ?? [] }
    view.rerender(editor(saved, "2:saved"))
    return { revision: "2:saved", saved }
  })
  const seed = {
    roots: [{ folderId: "studio", workspaceId: "personal" }],
    reviewedIds: ["studio", "brand", "campaigns", "clone"],
  }
  const editor = (saved: FolderSyncSeed, revision: string) => (
    <CloudFolderSyncStep
      settings
      inputs={catalog}
      actions={actions}
      seed={saved}
      confirmation={{ revision, available: true, needsApprovalIds: [], save }}
    />
  )
  const view = render(editor(seed, "1:saved"))
  expect(screen.queryByText("Brand clone")).not.toBeInTheDocument()
  await chooseWorkspace("Brand", "Studio Team")
  fireEvent.click(screen.getByRole("button", { name: "Change workspace" }))
  await screen.findByRole("button", { name: "Workspace for Brand, Studio Team" })
  expect(screen.queryByText("Brand clone")).not.toBeInTheDocument()
  const saved = save.mock.calls[0]![0]
  expect(saved.reviewedIds).toEqual(["studio", "brand", "campaigns"])
  expect(saved.assignments).toEqual({ brand: "team" })
  expect(saved.replacedCheckoutApprovals).toEqual({ clone: "brand" })
  view.unmount()
  render(editor({ ...saved, reviewedIds: saved.reviewedIds ?? [] }, "2:saved"))
  expect(screen.getByRole("button", { name: "Workspace for Brand, Studio Team" })).toBeVisible()
  expect(screen.queryByText("Brand clone")).not.toBeInTheDocument()
})

it.each([
  ["onboarding", false],
  ["Settings", true],
] as const)(
  "keeps the current folder controls in place when %s receives grouped suggestions",
  (_name, settings) => {
    const actions = callbacks()
    const seed = { roots: [{ folderId: "studio", workspaceId: "personal" }] }
    const renderStep = (catalog: FolderSyncInputs) => (
      <CloudFolderSyncStep inputs={catalog} actions={actions} seed={seed} settings={settings} />
    )
    const view = render(renderStep(inputs))
    const workspace = screen.getByRole("button", { name: "Workspace for Studio, Personal" })
    const viewport = view.container.querySelector(".folder-sync-viewport")
    if (viewport) viewport.scrollTop = 80
    workspace.focus()

    view.rerender(
      renderStep({
        ...inputs,
        suggestionIds: [...inputs.suggestionIds, "new"],
        folders: [
          ...inputs.folders,
          {
            id: "hotfix",
            parentId: "studio",
            primaryCheckoutId: "brand",
            sameOriginAsPrimary: true,
            name: "Hotfix",
            displayPath: "~/Studio/Hotfix",
            kind: "repository",
            access: "ready",
          },
        ],
      }),
    )

    expect(workspace).toHaveFocus()
    expect(screen.getByRole("button", { name: "Workspace for Studio, Personal" })).toBe(
      workspace,
    )
    expect(screen.getByRole("button", { name: "Add New project" })).toBeVisible()
    expect(screen.queryByText("Hotfix", { exact: true })).toBeNull()
    if (viewport) {
      expect(view.container.querySelector(".folder-sync-viewport")).toBe(viewport)
      expect(viewport.scrollTop).toBe(80)
    }
  },
)

it("waits for the first saved folder check before showing access recovery", () => {
  const editor = (accessPending: boolean) => (
    <CloudFolderSyncStep
      settings
      inputs={{
        ...inputs,
        folders: inputs.folders.map((folder) =>
          folder.id === "studio"
            ? { ...folder, access: "requires-access" as const, accessPending }
            : folder,
        ),
      }}
      actions={callbacks()}
      seed={{
        roots: [{ folderId: "studio", workspaceId: "personal" }],
        reviewedIds: ["studio"],
      }}
    />
  )
  const view = render(editor(true))
  expect(screen.getByText("Checking access...")).toBeVisible()
  expect(screen.queryByText("Access needed")).toBeNull()
  view.rerender(editor(false))
  expect(screen.getByText("Access needed")).toBeVisible()
  expect(screen.getByRole("button", { name: "Resolve access for Studio" })).toBeVisible()
})

it("keeps sync and access recovery available while inherited rows are grouped", () => {
  const folders = inputs.folders.map((folder) => {
    if (folder.id === "brand") return { ...folder, checkoutPending: true }
    if (folder.id === "campaigns")
      return { ...folder, checkoutPending: true, access: "requires-access" as const }
    return folder
  })
  render(
    <CloudFolderSyncStep
      settings
      inputs={{ ...inputs, folders }}
      actions={callbacks()}
      seed={{
        roots: [{ folderId: "studio", workspaceId: "personal" }],
        reviewedIds: ["studio", "brand", "campaigns"],
      }}
      confirmation={{
        revision: "0:initial",
        available: true,
        needsApprovalIds: ["brand"],
        save: vi.fn(),
      }}
    />,
  )
  expect(screen.getByRole("button", { name: "Review sync for Brand" })).toBeVisible()
  expect(screen.getByRole("button", { name: "Resolve access for Campaigns" })).toBeVisible()
})

it("returns focus to the parent when a checkout no longer needs review", () => {
  const actions = callbacks()
  const seed = {
    roots: [{ folderId: "studio", workspaceId: "personal" }],
    reviewedIds: ["studio", "brand", "campaigns"],
  }
  const renderStep = (grouped: boolean) => (
    <div style={{ overflowY: "auto" }}>
      <CloudFolderSyncStep
        settings
        actions={actions}
        seed={seed}
        inputs={{
          ...inputs,
          folders: [
            ...inputs.folders,
            {
              id: "clone",
              parentId: "studio",
              name: "Brand clone",
              displayPath: "~/Studio/clone",
              kind: "repository",
              access: "ready",
              ...(grouped && { primaryCheckoutId: "brand", sameOriginAsPrimary: true }),
            },
          ],
        }}
      />
    </div>
  )
  const view = render(renderStep(false))
  screen.getByRole("button", { name: "Review Brand clone" }).focus()
  const disclosure = screen.getByRole("button", { name: "Subfolders of Studio" })
  view.rerender(renderStep(true))
  expect(screen.queryByRole("button", { name: "Review Brand clone" })).toBeNull()
  expect(disclosure).toHaveFocus()
})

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
  await waitFor(() => expect(screen.getByRole("button", { name: "Back" })).toBeEnabled())
  expect(screen.queryByRole("button", { name: "Continue locally" })).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  expect(actions.onBack).toHaveBeenCalledOnce()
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
  const opener = screen.getByRole("button", { name: "Add folder" })
  fireEvent.click(opener)
  await act(async () => resolve({ kind: "cancelled" }))
  expect(opener).toHaveFocus()
  fireEvent.click(opener)
  view.unmount()
  await act(async () => resolve({ kind: "picked", folderId: "locked" }))
  expect(actions.requestAccess).not.toHaveBeenCalled()
})

it("keeps a picked preview parent and uses host catalog updates during and after the pick", async () => {
  let resolve!: (value: PickerOutcome) => void
  const actions = callbacks({
    pickFolder: () =>
      new Promise((done) => {
        resolve = done
      }),
  })
  const seed = { roots: [{ folderId: "brand", workspaceId: "personal" }] }
  const picked = {
    id: "picked",
    parentId: "studio",
    name: "Picked parent",
    displayPath: "/Example/Picked",
    kind: "folder",
    access: "ready",
  } as const
  const discovered = {
    ...picked,
    id: "discovered",
    parentId: null,
    name: "Discovered",
    displayPath: "/Example/Discovered",
  }
  const updated = {
    ...inputs,
    folders: [
      ...inputs.folders.map((folder) =>
        folder.id === "brand" ? { ...folder, counts: { sessions: 7 } } : folder,
      ),
      discovered,
    ],
    suggestionIds: [discovered.id],
  }
  const view = render(<CloudFolderSyncStep inputs={inputs} seed={seed} actions={actions} />)
  fireEvent.click(screen.getByRole("button", { name: "Add folder" }))
  view.rerender(<CloudFolderSyncStep inputs={updated} seed={seed} actions={actions} />)
  await act(async () =>
    resolve({
      kind: "picked",
      folderId: picked.id,
      changes: {
        additions: [picked],
        parentChanges: [{ folderId: "brand", before: "studio", after: picked.id }],
      },
    }),
  )
  const dialog = screen.getByRole("dialog", { name: "Add Picked parent?" })
  expect(within(dialog).getByText("Brand")).toBeVisible()
  fireEvent.click(within(dialog).getByRole("button", { name: "Add Picked parent" }))
  expect(screen.getByRole("button", { name: "Remove Picked parent" })).toBeVisible()
  expect(screen.getByRole("button", { name: "Remove Brand" })).toBeVisible()
  expect(screen.getByText("7 sessions")).toBeVisible()
  expect(screen.getByRole("button", { name: "Add Discovered" })).toBeVisible()

  view.rerender(
    <CloudFolderSyncStep
      inputs={{
        ...updated,
        folders: [...updated.folders, { ...picked, access: "requires-access" }],
      }}
      seed={seed}
      actions={actions}
    />,
  )
  expect(screen.getByRole("button", { name: "Resolve access for Picked parent" })).toBeVisible()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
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
  const change = screen.getByRole("dialog", { name: "Change where this folder syncs?" })
  expect(change).toHaveTextContent("This folder will use a different workspace than its parent")
  expect(
    within(change).getByRole("checkbox", { name: "Don’t ask again for this workspace" }),
  ).not.toBeChecked()
  await waitFor(() =>
    expect(within(change).getByRole("button", { name: "Cancel" })).toHaveFocus(),
  )
  fireEvent.click(within(change).getByRole("button", { name: "Cancel" }))
  expect(screen.getByRole("button", { name: "Workspace for Brand, Studio Team" })).toBeVisible()
  await chooseWorkspace("Brand", "Personal")
  fireEvent.click(screen.getByRole("button", { name: "Change workspace" }))
  fireEvent.click(screen.getByRole("button", { name: "Remove Studio" }))
  const removal = screen.getByRole("dialog", { name: "Remove Studio?" })
  expect(within(removal).getByText("Campaigns")).toBeVisible()
  const bounds = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect")
  bounds.mockImplementation(function (this: HTMLElement) {
    if (this.classList.contains("folder-sync-viewport")) return new DOMRect(0, 0, 400, 200)
    if (this.id === "folder-sync-row-brand") return new DOMRect(0, 4, 400, 44)
    return new DOMRect()
  })
  fireEvent.click(within(removal).getByRole("button", { name: "Keep all subfolders" }))
  bounds.mockRestore()
  expect(screen.getByRole("button", { name: "Workspace for Brand, Personal" })).toBeVisible()
  expect(
    screen.getByRole("button", { name: "Workspace for Campaigns, Studio Team" }),
  ).toBeVisible()
  expect(screen.queryByRole("button", { name: "Remove Studio" })).not.toBeInTheDocument()
  expect(document.getElementById("folder-sync-row-brand")).toHaveFocus()
})

it("remembers a confirmed destination by ID only for the current onboarding draft", async () => {
  const actions = callbacks()
  const seed = { roots: [{ folderId: "studio", workspaceId: "personal" }] }
  const renderStep = (catalog: FolderSyncInputs, active = true) => (
    <CloudFolderSyncStep inputs={catalog} actions={actions} seed={seed} active={active} />
  )
  const view = render(renderStep(inputs))
  const dialog = () => screen.getByRole("dialog", { name: "Change where this folder syncs?" })
  const remember = () =>
    within(dialog()).getByRole("checkbox", { name: "Don’t ask again for this workspace" })
  const changeWorkspaceAction = () =>
    fireEvent.click(within(dialog()).getByRole("button", { name: "Change workspace" }))

  await chooseWorkspace("Brand", "Studio Team")
  expect(remember()).not.toBeChecked()
  changeWorkspaceAction()
  await chooseWorkspace("Campaigns", "Studio Team")
  fireEvent.click(remember())
  fireEvent.click(within(dialog()).getByRole("button", { name: "Cancel" }))
  await chooseWorkspace("Campaigns", "Studio Team")
  expect(remember()).not.toBeChecked()
  fireEvent.click(remember())
  fireEvent(dialog(), new Event("cancel", { cancelable: true }))
  await chooseWorkspace("Campaigns", "Studio Team")
  expect(remember()).not.toBeChecked()
  fireEvent.click(remember())
  changeWorkspaceAction()
  await chooseWorkspace("Campaigns", "Personal")

  const sameNameTeam = { id: "other-team", kind: "team", label: "Studio Team" } as const
  const duplicateLabels = { ...inputs, workspaces: [...inputs.workspaces, sameNameTeam] }
  fireEvent.click(screen.getByRole("button", { name: "Back" }))
  view.rerender(renderStep(duplicateLabels, false))
  view.rerender(renderStep(duplicateLabels))
  await waitFor(() => expect(screen.getByRole("button", { name: "Add folder" })).toHaveFocus())
  fireEvent.keyDown(screen.getByRole("button", { name: "Workspace for Campaigns, Personal" }), {
    key: "ArrowDown",
  })
  const duplicateOptions = await screen.findAllByRole("menuitemradio", { name: "Studio Team" })
  expect(duplicateOptions).toHaveLength(2)
  fireEvent.click(duplicateOptions[1]!)
  expect(remember()).not.toBeChecked()
  fireEvent.click(within(dialog()).getByRole("button", { name: "Cancel" }))

  const renamedTeam = { id: "team", kind: "team", label: "New Team Name" } as const
  const renamed = { ...inputs, workspaces: [inputs.workspaces[0]!, renamedTeam, sameNameTeam] }
  view.rerender(renderStep(renamed))
  await chooseWorkspace("Campaigns", renamedTeam.label)
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument()
  expect(
    screen.getByRole("button", { name: "Workspace for Campaigns, New Team Name" }),
  ).toHaveFocus()
  expect(actions.startSync).not.toHaveBeenCalled()
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  expect(actions.startSync).toHaveBeenCalledWith([
    { folderId: "studio", workspaceId: "personal", assignment: "explicit" },
    { folderId: "brand", workspaceId: "team", assignment: "explicit" },
    { folderId: "campaigns", workspaceId: "team", assignment: "explicit" },
  ])

  view.unmount()
  render(renderStep(renamed))
  await chooseWorkspace("Campaigns", renamedTeam.label)
  expect(remember()).not.toBeChecked()
})

it("skips repeat Personal confirmations while still prompting for another destination", async () => {
  const actions = callbacks()
  const seed = { roots: [{ folderId: "studio", workspaceId: "team" }] }
  const catalog: FolderSyncInputs = {
    ...inputs,
    workspaces: [...inputs.workspaces, { id: "other-team", kind: "team", label: "Other Team" }],
  }
  const renderStep = () => (
    <CloudFolderSyncStep inputs={catalog} actions={actions} seed={seed} />
  )
  const view = render(renderStep())
  const dialog = () => screen.getByRole("dialog", { name: "Change where this folder syncs?" })
  const checkbox = () =>
    within(dialog()).getByRole("checkbox", { name: "Don’t ask again for this workspace" })

  await chooseWorkspace("Brand", "Personal")
  expect(checkbox()).not.toBeChecked()
  fireEvent.click(checkbox())
  fireEvent.click(within(dialog()).getByRole("button", { name: "Change workspace" }))

  await chooseWorkspace("Campaigns", "Other Team")
  expect(checkbox()).not.toBeChecked()
  fireEvent.click(within(dialog()).getByRole("button", { name: "Cancel" }))
  await chooseWorkspace("Campaigns", "Personal")
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument()
  expect(
    screen.getByRole("button", { name: "Workspace for Campaigns, Personal" }),
  ).toHaveFocus()
  expect(actions.startSync).not.toHaveBeenCalled()

  view.unmount()
  render(renderStep())
  await chooseWorkspace("Campaigns", "Personal")
  expect(checkbox()).not.toBeChecked()
})

it.each([
  ["personal", "team", "Studio Team"],
  ["team", "personal", "Personal"],
])(
  "still confirms moving subfolders to a remembered destination (%s to %s)",
  async (parentWorkspaceId, destinationId, destinationLabel) => {
    const actions = callbacks()
    const catalog: FolderSyncInputs = {
      ...inputs,
      folders: [
        ...inputs.folders,
        {
          id: "assets",
          parentId: "campaigns",
          name: "Assets",
          displayPath: "~/Studio/Campaigns/Assets",
          kind: "folder",
          access: "ready",
        },
      ],
    }
    render(
      <CloudFolderSyncStep
        inputs={catalog}
        actions={actions}
        seed={{
          roots: [{ folderId: "studio", workspaceId: parentWorkspaceId }],
          reviewedIds: ["studio", "brand", "campaigns", "assets"],
        }}
      />,
    )
    const dialog = () => screen.getByRole("dialog", { name: "Change where this folder syncs?" })
    const confirmChange = () =>
      fireEvent.click(within(dialog()).getByRole("button", { name: "Change workspace" }))
    await chooseWorkspace("Brand", destinationLabel)
    fireEvent.click(
      within(dialog()).getByRole("checkbox", { name: "Don’t ask again for this workspace" }),
    )
    confirmChange()

    await chooseWorkspace("Campaigns", destinationLabel)
    expect(dialog()).toHaveTextContent(
      "Subfolders that use this folder’s workspace will also switch.",
    )
    expect(within(dialog()).queryByRole("checkbox")).not.toBeInTheDocument()
    fireEvent.click(within(dialog()).getByRole("button", { name: "Cancel" }))
    const parentLabel = inputs.workspaces.find(({ id }) => id === parentWorkspaceId)!.label
    expect(
      screen.getByRole("button", { name: `Workspace for Campaigns, ${parentLabel}` }),
    ).toHaveFocus()
    await chooseWorkspace("Campaigns", destinationLabel)
    confirmChange()
    expect(actions.startSync).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
    expect(actions.startSync).toHaveBeenCalledExactlyOnceWith(
      expect.arrayContaining([
        { folderId: "assets", workspaceId: destinationId, assignment: "inherited" },
      ]),
    )
  },
)

it("clears an unconfirmed opt-out when the destination loses access", async () => {
  const actions = callbacks()
  const seed = { roots: [{ folderId: "studio", workspaceId: "personal" }] }
  const renderStep = (catalog: FolderSyncInputs) => (
    <CloudFolderSyncStep inputs={catalog} actions={actions} seed={seed} />
  )
  const view = render(renderStep(inputs))
  await chooseWorkspace("Brand", "Studio Team")
  const dialog = screen.getByRole("dialog", { name: "Change where this folder syncs?" })
  const checkboxName = "Don’t ask again for this workspace"
  fireEvent.click(within(dialog).getByRole("checkbox", { name: checkboxName }))
  view.rerender(renderStep({ ...inputs, workspaces: inputs.workspaces.slice(0, 1) }))
  expect(
    within(dialog).queryByRole("button", { name: "Change workspace" }),
  ).not.toBeInTheDocument()
  view.rerender(renderStep(inputs))
  expect(within(dialog).getByRole("checkbox", { name: checkboxName })).not.toBeChecked()
  fireEvent.click(within(dialog).getByRole("button", { name: "Change workspace" }))
  await chooseWorkspace("Campaigns", "Studio Team")
  expect(
    within(screen.getByRole("dialog")).getByRole("checkbox", { name: checkboxName }),
  ).not.toBeChecked()
})

it.each([false, true])("restores inheritance (unreviewed level: %s)", async (nested) => {
  const actions = callbacks()
  const catalog = nested
    ? {
        ...inputs,
        folders: [
          ...inputs.folders.map((folder) =>
            folder.id === "brand"
              ? { ...folder, parentId: "clients", displayPath: "~/Studio/Clients/Brand" }
              : folder,
          ),
          {
            id: "clients",
            parentId: "studio",
            name: "Clients",
            displayPath: "~/Studio/Clients",
            kind: "folder" as const,
            access: "ready" as const,
          },
        ],
      }
    : inputs
  render(
    <CloudFolderSyncStep
      inputs={catalog}
      actions={actions}
      seed={{
        roots: [{ folderId: "studio", workspaceId: "personal" }],
        assignments: { brand: "team" },
        reviewedIds: ["studio", "brand", "campaigns"],
      }}
    />,
  )
  fireEvent.keyDown(screen.getByRole("button", { name: "Workspace for Brand, Studio Team" }), {
    key: "ArrowDown",
  })
  const option = await screen.findByRole("menuitemradio", {
    name: "Personal",
  })
  expect(option).toHaveAccessibleDescription('Follows "Studio"')
  expect(
    screen.getByRole("menuitemradio", { name: "Studio Team" }),
  ).not.toHaveAccessibleDescription()
  expect(screen.getAllByRole("menuitemradio")).toHaveLength(2)
  fireEvent.click(option)
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Workspace for Brand, Personal" })).toBeVisible()
  await chooseWorkspace("Studio", "Studio Team")
  expect(screen.getByRole("button", { name: "Workspace for Brand, Studio Team" })).toBeVisible()
  fireEvent.keyDown(screen.getByRole("button", { name: "Workspace for Brand, Studio Team" }), {
    key: "ArrowDown",
  })
  const team = await screen.findByRole("menuitemradio", {
    name: "Studio Team",
    checked: true,
  })
  expect(team).toHaveAccessibleDescription('Follows "Studio"')
  fireEvent.keyDown(team, { key: "Escape" })
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  expect(actions.startSync).toHaveBeenCalledExactlyOnceWith(
    expect.arrayContaining([
      { folderId: "brand", workspaceId: "team", assignment: "inherited" },
    ]),
  )
})

it.each([false, true])(
  "distinguishes a matching workspace override from following the parent (switch: %s)",
  async (followParent) => {
    const actions = callbacks()
    render(
      <CloudFolderSyncStep
        inputs={inputs}
        actions={actions}
        seed={{
          roots: [{ folderId: "studio", workspaceId: "personal" }],
          assignments: { brand: "team" },
          reviewedIds: ["studio", "brand"],
        }}
      />,
    )
    await chooseWorkspace("Studio", "Studio Team")
    const brandPicker = screen.getByRole("button", { name: "Workspace for Brand, Studio Team" })
    fireEvent.keyDown(brandPicker, { key: "ArrowDown" })
    const pinned = await screen.findByRole("menuitemradio", {
      name: "Studio Team",
      checked: true,
    })
    expect(pinned).not.toHaveAccessibleDescription()
    const follows = screen.getByRole("menuitemradio", { name: "Studio Team", checked: false })
    expect(follows).toHaveAccessibleDescription('Follows "Studio"')
    fireEvent.click(followParent ? follows : pinned)
    await waitFor(() => expect(brandPicker).toHaveFocus())

    await chooseWorkspace("Studio", "Personal")
    expect(screen.getByRole("button", { name: "Workspace for Studio, Personal" })).toBeVisible()
    fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
    expect(actions.startSync).toHaveBeenCalledExactlyOnceWith(
      expect.arrayContaining([
        {
          folderId: "brand",
          workspaceId: followParent ? "personal" : "team",
          assignment: followParent ? "inherited" : "explicit",
        },
      ]),
    )
  },
)

it("confirms switching a saved override to follow the same workspace in Settings", async () => {
  const save = vi.fn<FolderSyncEditorConfirmation["save"]>(async (draft) => ({
    revision: "2:saved",
    saved: { ...draft, reviewedIds: draft.reviewedIds ?? [] },
  }))
  render(
    <CloudFolderSyncStep
      settings
      confirmation={{ revision: "1:saved", available: true, needsApprovalIds: [], save }}
      inputs={inputs}
      seed={{
        roots: [{ folderId: "studio", workspaceId: "team" }],
        assignments: { brand: "team" },
        reviewedIds: ["studio", "brand"],
      }}
      actions={callbacks()}
    />,
  )
  fireEvent.keyDown(screen.getByRole("button", { name: "Workspace for Brand, Studio Team" }), {
    key: "ArrowDown",
  })
  const follows = await screen.findByRole("menuitemradio", {
    name: "Studio Team",
    checked: false,
  })
  fireEvent.click(follows)
  const dialog = screen.getByRole("dialog", { name: "Change where this folder syncs?" })
  expect(dialog).toHaveTextContent("This folder will use the same workspace as its parent.")
  expect(within(dialog).queryByRole("checkbox")).not.toBeInTheDocument()
  expect(save).not.toHaveBeenCalled()
  fireEvent.click(within(dialog).getByRole("button", { name: "Change workspace" }))
  await waitFor(() => expect(dialog).not.toBeInTheDocument())
  expect(save.mock.calls[0]![0].assignments).not.toHaveProperty("brand")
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
  fireEvent.click(screen.getByRole("button", { name: "Change workspace" }))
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

it("keeps picked folders and uses host catalog updates during and after a pick", async () => {
  let resolve!: (value: PickerOutcome) => void
  const actions = callbacks({
    pickFolder: () =>
      new Promise((done) => {
        resolve = done
      }),
  })
  const picked = {
    id: "picked",
    parentId: null,
    name: "Picked",
    displayPath: "/Example/Picked",
    kind: "folder",
    access: "ready",
  } as const
  const suggestion = {
    ...picked,
    id: "discovered",
    name: "Discovered",
    displayPath: "/Example/Discovered",
  }
  const updated: FolderSyncInputs = {
    ...inputs,
    folders: [
      ...inputs.folders.map((folder) =>
        folder.id === "new" ? { ...folder, parentId: "studio" } : folder,
      ),
      suggestion,
    ],
    suggestionIds: [suggestion.id],
  }
  const view = render(<CloudFolderSyncStep inputs={inputs} actions={actions} />)
  fireEvent.click(screen.getByRole("button", { name: "Add folder" }))
  view.rerender(<CloudFolderSyncStep inputs={updated} actions={actions} />)
  await act(async () =>
    resolve({
      kind: "picked",
      folderId: picked.id,
      changes: {
        additions: [picked],
        parentChanges: [
          { folderId: "brand", before: "studio", after: picked.id },
          { folderId: "new", before: null, after: picked.id },
        ],
      },
    }),
  )
  expect(screen.getByRole("button", { name: "Remove Picked" })).toBeVisible()
  expect(screen.getByRole("button", { name: "Remove Brand" })).toBeVisible()
  expect(screen.queryByRole("button", { name: "Remove New project" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Add Discovered" })).toBeVisible()

  const discovered = { ...picked, counts: { sessions: 7 }, access: "requires-access" } as const
  view.rerender(
    <CloudFolderSyncStep
      inputs={{ ...updated, folders: [...updated.folders, discovered] }}
      actions={actions}
    />,
  )
  expect(screen.getByRole("button", { name: "Resolve access for Picked" })).toBeVisible()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
})

it("keeps keyboard focus on the highlighted workspace during a host update", async () => {
  const actions = callbacks()
  const seed = { roots: [{ folderId: "studio", workspaceId: "personal" }] }
  const view = render(<CloudFolderSyncStep inputs={inputs} seed={seed} actions={actions} />)
  fireEvent.keyDown(screen.getByRole("button", { name: "Workspace for Studio, Personal" }), {
    key: "ArrowDown",
  })
  const checked = await screen.findByRole("menuitemradio", { name: "Personal" })
  await waitFor(() => expect(checked).toHaveFocus())
  const team = screen.getByRole("menuitemradio", { name: "Studio Team" })
  fireEvent.keyDown(checked, { key: "ArrowDown" })
  await waitFor(() => expect(team).toHaveFocus())
  await act(async () =>
    view.rerender(
      <CloudFolderSyncStep
        inputs={{ ...inputs, suggestionIds: ["new"] }}
        seed={seed}
        actions={actions}
      />,
    ),
  )
  expect(team).toHaveFocus()
})

it("prompts for a current workspace when overlapping a folder with an unknown workspace", async () => {
  render(
    <CloudFolderSyncStep
      inputs={inputs}
      seed={{ roots: [{ folderId: "brand", workspaceId: "missing" }] }}
      actions={callbacks()}
    />,
  )
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  fireEvent.click(screen.getByRole("button", { name: "Add Studio" }))
  const dialog = screen.getByRole("dialog", { name: "Add Studio?" })
  expect(within(dialog).getByText("Brand")).toBeVisible()
  expect(within(dialog).getByRole("button", { name: "Add Studio" })).toBeDisabled()
  await chooseWorkspace("Studio", "Studio Team")
  expect(within(dialog).getByRole("button", { name: "Add Studio" })).toBeEnabled()
})

it("shows an unavailable destination, skips it on Start, and lets the user replace it", async () => {
  const actions = callbacks()
  const seed = {
    roots: [
      { folderId: "studio", workspaceId: "team" },
      { folderId: "new", workspaceId: "personal" },
    ],
  }
  const view = render(<CloudFolderSyncStep inputs={inputs} actions={actions} seed={seed} />)
  view.rerender(
    <CloudFolderSyncStep
      inputs={{ ...inputs, workspaces: inputs.workspaces.slice(0, 1) }}
      actions={actions}
      seed={seed}
    />,
  )

  for (const folder of ["Studio", "Brand", "Campaigns"]) {
    expect(
      screen.getByRole("button", { name: `Workspace for ${folder}, Workspace unavailable` }),
    ).toBeVisible()
  }
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  expect(actions.startSync).toHaveBeenCalledExactlyOnceWith([
    { folderId: "new", workspaceId: "personal", assignment: "explicit" },
  ])
  await waitFor(() =>
    expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled(),
  )
  await chooseWorkspace("Studio", "Personal")
  expect(screen.getByRole("button", { name: "Workspace for Brand, Personal" })).toBeVisible()
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  expect(actions.startSync).toHaveBeenNthCalledWith(2, [
    { folderId: "studio", workspaceId: "personal", assignment: "explicit" },
    { folderId: "brand", workspaceId: "personal", assignment: "inherited" },
    { folderId: "campaigns", workspaceId: "personal", assignment: "inherited" },
    { folderId: "new", workspaceId: "personal", assignment: "explicit" },
  ])
})

it("lets the user cancel when a workspace disappears during change confirmation", async () => {
  const actions = callbacks()
  const seed = { roots: [{ folderId: "studio", workspaceId: "team" }] }
  const view = render(<CloudFolderSyncStep inputs={inputs} seed={seed} actions={actions} />)
  await chooseWorkspace("Brand", "Personal")
  const dialog = screen.getByRole("dialog", { name: "Change where this folder syncs?" })
  view.rerender(
    <CloudFolderSyncStep
      inputs={{ ...inputs, workspaces: inputs.workspaces.slice(1) }}
      seed={seed}
      actions={actions}
    />,
  )
  expect(within(dialog).getByText(/workspace is no longer available/)).toBeVisible()
  expect(
    within(dialog).queryByRole("button", { name: "Change workspace" }),
  ).not.toBeInTheDocument()
  fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }))
  expect(screen.getByRole("button", { name: "Workspace for Brand, Studio Team" })).toHaveFocus()
})

it("announces a single retained subfolder when removing its parent", async () => {
  render(
    <CloudFolderSyncStep
      inputs={{
        ...inputs,
        folders: inputs.folders.filter((folder) => folder.id !== "campaigns"),
      }}
      seed={{ roots: [{ folderId: "studio", workspaceId: "team" }] }}
      actions={callbacks()}
    />,
  )
  await chooseWorkspace("Brand", "Personal")
  fireEvent.click(screen.getByRole("button", { name: "Change workspace" }))
  fireEvent.click(screen.getByRole("button", { name: "Remove Studio" }))
  fireEvent.click(screen.getByRole("button", { name: "Keep all subfolders" }))
  expect(screen.getByRole("status")).toHaveTextContent("Studio removed. 1 subfolder kept.")
})

it("shows action failures next to their retry controls and clears them on retry", async () => {
  const failed = new Error("Host action failed")
  const actions = callbacks({
    pickFolder: vi
      .fn<FolderSyncActions["pickFolder"]>()
      .mockRejectedValueOnce(failed)
      .mockResolvedValueOnce({ kind: "picked", folderId: "locked" }),
    requestAccess: vi
      .fn<FolderSyncActions["requestAccess"]>()
      .mockRejectedValueOnce(failed)
      .mockResolvedValueOnce("granted"),
    startSync: vi
      .fn<NonNullable<FolderSyncActions["startSync"]>>()
      .mockRejectedValueOnce(failed)
      .mockResolvedValueOnce(undefined),
  })
  render(<CloudFolderSyncStep inputs={inputs} actions={actions} />)

  const add = screen.getByRole("button", { name: "Add folder" })
  fireEvent.click(add)
  expect(await screen.findByRole("alert")).toHaveTextContent(/could not choose a folder/i)
  expect(add).toHaveAccessibleDescription(/could not choose a folder/i)
  expect(add).toHaveFocus()
  fireEvent.click(add)

  const resolve = await screen.findByRole("button", { name: "Resolve access for Documents" })
  await waitFor(() =>
    expect(resolve).toHaveAccessibleDescription(/could not check folder access/i),
  )
  expect(screen.getByRole("alert")).toBeVisible()
  expect(resolve).toHaveFocus()
  fireEvent.click(resolve)

  const start = screen.getByRole("button", { name: "Start syncing" })
  await waitFor(() => expect(start).toBeEnabled())
  expect(screen.queryByRole("alert")).not.toBeInTheDocument()
  fireEvent.click(start)
  expect(await screen.findByRole("alert")).toHaveTextContent(
    /could not confirm folder choices/i,
  )
  expect(start).toHaveAccessibleDescription(/could not confirm folder choices/i)
  expect(start).toHaveFocus()
  fireEvent.click(start)
  await waitFor(() => expect(start).toBeEnabled())
  expect(screen.queryByRole("alert")).not.toBeInTheDocument()
})

it("skips an unavailable inherited workspace when reviewing a new child", () => {
  const { dialog, save } = settingsReview({
    paused: false,
    catalog: {
      ...inputs,
      folders: inputs.folders.map((f) => (f.id === "studio" ? { ...f, parentId: "new" } : f)),
      workspaces: inputs.workspaces.map((w) =>
        w.id === "team" ? { ...w, unavailableReason: "workspace-access" as const } : w,
      ),
    },
    seed: { roots: [{ folderId: "new", workspaceId: "team" }], reviewedIds: ["new"] },
  })
  expect(dialog.getByRole("button", { name: "Workspace for Studio, Personal" })).toBeVisible()
  expect(dialog.getByRole("button", { name: "Add and sync" })).toBeEnabled()
  expect(save).not.toHaveBeenCalled()
})

function settingsReview(
  props: {
    catalog?: FolderSyncInputs
    seed?: FolderSyncSeed
    paused?: boolean
    revision?: string
  } = {},
) {
  const save = vi.fn<FolderSyncEditorConfirmation["save"]>(async (draft) => ({
    revision: "1:saved",
    saved: { ...draft, reviewedIds: draft.reviewedIds ?? [] },
  }))
  const actions = callbacks()
  function editor({ catalog = inputs, seed, paused, revision = "0:initial" }: typeof props) {
    return (
      <CloudFolderSyncStep
        settings
        inputs={catalog}
        {...(seed && { seed })}
        actions={actions}
        uploadPaused={paused}
        confirmation={{ revision, available: true, needsApprovalIds: [], save }}
      />
    )
  }
  const view = render(editor(props))
  fireEvent.click(screen.getByRole("button", { name: "Add Studio" }))
  const dialog = within(screen.getByRole("dialog"))
  return {
    dialog,
    save,
    rerender: (patch: typeof props) => view.rerender(editor({ ...props, ...patch })),
  }
}

it.each(["ready", "denied"] as const)(
  "keeps a parent review open when a saved child's access check returns %s",
  async (accessState) => {
    const { dialog, save, rerender } = settingsReview({
      paused: false,
      seed: { roots: [{ folderId: "brand", workspaceId: "team" }], reviewedIds: ["brand"] },
      catalog: {
        ...inputs,
        folders: inputs.folders.map((folder) =>
          folder.id === "brand"
            ? {
                ...folder,
                access: "requires-access",
                accessState: "unavailable",
                accessPending: true,
                checkoutPending: true,
              }
            : folder,
        ),
      },
    })
    const confirm = dialog.getByRole("button", { name: "Add and sync" })
    expect(confirm).toBeDisabled()
    expect(dialog.getByText("Checking access...")).toBeVisible()
    expect(dialog.queryByText("Access needed")).toBeNull()
    expect(dialog.queryByRole("button", { name: "Check again for Brand" })).toBeNull()
    expect(dialog.getByText("Campaigns")).toBeVisible()
    rerender({
      catalog: {
        ...inputs,
        folders: [
          ...inputs.folders.map((folder): FolderSyncInputs["folders"][number] =>
            folder.id === "brand"
              ? {
                  ...folder,
                  accessState,
                  access: accessState === "ready" ? "ready" : "requires-access",
                }
              : folder,
          ),
          {
            id: "late",
            parentId: "studio",
            name: "Late",
            displayPath: "~/Studio/Late",
            kind: "repository",
            access: "ready",
          },
        ],
      },
    })
    expect(dialog.queryByText("Checking access...")).toBeNull()
    expect(dialog.queryByText("Reload saved folders")).toBeNull()
    expect(
      dialog.getByRole("button", { name: "Workspace for Brand, Studio Team" }),
    ).toBeVisible()
    expect(dialog.queryByText("Late")).toBeNull()
    expect(save).not.toHaveBeenCalled()
    if (accessState === "denied") {
      expect(confirm).toBeDisabled()
      expect(dialog.getByRole("button", { name: "Check again for Brand" })).toBeVisible()
      return
    }
    expect(confirm).toBeEnabled()
    await chooseWorkspace("Studio", "Personal")
    fireEvent.click(confirm)
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
    expect(save).toHaveBeenCalledOnce()
    expect(save.mock.calls[0]![0]).toMatchObject({
      roots: [{ folderId: "studio", workspaceId: "personal" }],
      assignments: { brand: "team" },
      reviewedIds: ["brand", "studio", "campaigns"],
    })
  },
)

it("preselects the only workspace and waits for a current upload status", () => {
  const { dialog, save, rerender } = settingsReview({
    catalog: { ...inputs, workspaces: inputs.workspaces.slice(1) },
  })
  expect(
    dialog.getByText("This folder and its subfolders will sync to Studio Team."),
  ).toBeVisible()
  expect(
    dialog.getAllByRole("button", { name: /^Workspace for .*, Studio Team$/ }),
  ).toHaveLength(3)
  expect(dialog.getByRole("button", { name: "Add and sync" })).toBeDisabled()
  rerender({ paused: false })
  expect(dialog.getByRole("button", { name: "Add and sync" })).toBeEnabled()
  rerender({ paused: false, revision: "1:new" })
  expect(dialog.getByRole("button", { name: "Add and sync" })).toBeDisabled()
  fireEvent.click(dialog.getByRole("button", { name: "Reload saved folders" }))
  expect(screen.queryByRole("dialog")).toBeNull()
  expect(save).not.toHaveBeenCalled()
})

it("requires an explicit team when no default applies without hiding children", async () => {
  const { dialog, save } = settingsReview({
    paused: false,
    catalog: {
      ...inputs,
      workspaces: [
        { id: "research", kind: "team", label: "Research" },
        { id: "team", kind: "team", label: "Studio Team" },
      ],
    },
  })
  const confirm = dialog.getByRole("button", { name: "Add and sync" })
  expect(
    dialog.getByRole("button", { name: "Workspace for Brand, Choose workspace" }),
  ).toBeDisabled()
  expect(confirm).toBeDisabled()
  await chooseWorkspace("Studio", "Studio Team")
  expect(dialog.getByRole("button", { name: "Workspace for Brand, Studio Team" })).toBeEnabled()
  expect(confirm).toBeEnabled()
  expect(save).not.toHaveBeenCalled()
  fireEvent.click(confirm)
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  expect(save.mock.calls[0]![0].roots).toEqual([{ folderId: "studio", workspaceId: "team" }])
})

it("applies a team that appears during review without including newly discovered folders", async () => {
  const teams: FolderSyncInputs["workspaces"] = [
    { id: "research", kind: "team", label: "Research" },
    { id: "team", kind: "team", label: "Studio Team" },
  ]
  const { dialog, save, rerender } = settingsReview({
    paused: false,
    catalog: { ...inputs, workspaces: teams },
  })
  rerender({
    catalog: {
      ...inputs,
      workspaces: [...teams, { id: "design", kind: "team", label: "Design" }],
      folders: [
        ...inputs.folders,
        {
          id: "late",
          name: "Late",
          displayPath: "~/Studio/Late",
          kind: "repository",
          access: "ready",
          parentId: "studio",
        },
      ],
    },
  })
  const confirm = dialog.getByRole("button", { name: "Add and sync" })
  expect(confirm).toBeDisabled()
  await chooseWorkspace("Studio", "Design")
  expect(dialog.getByRole("button", { name: "Workspace for Brand, Design" })).toBeEnabled()
  fireEvent.click(confirm)
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  expect(save.mock.calls[0]![0]).toMatchObject({
    roots: [{ folderId: "studio", workspaceId: "design" }],
    reviewedIds: ["studio", "brand", "campaigns"],
  })
})

it("keeps an inaccessible saved team visible until the user replaces it", async () => {
  const { dialog, save } = settingsReview({
    paused: false,
    catalog: {
      ...inputs,
      workspaces: [
        { id: "personal", kind: "personal", label: "Personal" },
        {
          id: "team",
          kind: "team",
          label: "Studio Team",
          unavailableReason: "workspace-access",
        },
      ],
    },
    seed: { roots: [{ folderId: "brand", workspaceId: "team" }], reviewedIds: ["brand"] },
  })
  const confirm = dialog.getByRole("button", { name: "Add and sync" })
  expect(confirm).toBeDisabled()
  expect(dialog.getByText("Campaigns")).toBeVisible()
  fireEvent.keyDown(
    dialog.getByRole("button", { name: "Workspace for Brand, Studio Team (access needed)" }),
    { key: "ArrowDown" },
  )
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Personal" }))
  expect(confirm).toBeEnabled()
  expect(save).not.toHaveBeenCalled()
})

it("keeps a late checkout out of the confirmation and offers it for review after saving", async () => {
  const save = vi.fn<FolderSyncEditorConfirmation["save"]>(async (draft) => ({
    revision: "0:initial",
    saved: { ...draft, reviewedIds: draft.reviewedIds ?? [] },
  }))
  const confirmation: FolderSyncEditorConfirmation = {
    revision: "0:initial",
    available: true,
    needsApprovalIds: [],
    save,
  }
  const actions = callbacks()
  const view = render(
    <CloudFolderSyncStep
      inputs={inputs}
      actions={actions}
      settings
      uploadPaused={false}
      confirmation={confirmation}
    />,
  )
  fireEvent.click(screen.getByRole("button", { name: "Add Studio" }))
  await chooseWorkspace("Studio", "Personal")
  const dialog = screen.getByRole("dialog", {
    name: "Choose where sessions from ‘Studio’ sync",
  })
  const confirm = within(dialog).getByRole("button", { name: "Add and sync" })
  confirm.focus()
  const latest: FolderSyncInputs = {
    ...inputs,
    folders: [
      ...inputs.folders,
      {
        id: "late",
        parentId: "studio",
        name: "Late repo",
        displayPath: "~/Studio/late",
        kind: "repository",
        access: "ready",
      },
    ],
  }
  view.rerender(
    <CloudFolderSyncStep
      inputs={latest}
      actions={actions}
      settings
      uploadPaused={false}
      confirmation={confirmation}
    />,
  )
  expect(confirm).toHaveFocus()
  expect(within(dialog).getByText("Brand")).toBeVisible()
  expect(within(dialog).queryByText("Late repo")).not.toBeInTheDocument()
  fireEvent.click(confirm)
  await screen.findByRole("button", { name: "Review Late repo" })
  expect(save.mock.calls[0]![0].reviewedIds).toEqual(["studio", "brand", "campaigns"])
  expect(
    screen.queryByRole("button", { name: /^Workspace for Late repo/ }),
  ).not.toBeInTheDocument()
})

it("uses the typed folder state to offer recovery without enabling sync", async () => {
  const requestAccess = vi.fn(() => "denied" as const)
  const openAccessSettings = vi.fn()
  const actions = callbacks({ requestAccess, openAccessSettings })
  const states = ["requires-access", "denied", "missing", "unsupported", "unavailable"] as const
  const folders: FolderSyncInputs["folders"] = states.map((state) => ({
    id: state,
    parentId: null,
    name: state,
    displayPath: `/Example/${state}`,
    kind: "folder",
    access: "requires-access",
    accessState: state,
  }))
  const seed = { roots: states.map((state) => ({ folderId: state, workspaceId: "personal" })) }
  render(<CloudFolderSyncStep inputs={{ ...inputs, folders }} seed={seed} actions={actions} />)
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(screen.getByRole("button", { name: "Allow access for requires-access" })).toBeVisible()
  expect(screen.getByRole("button", { name: "Check again for unavailable" })).toBeVisible()
  const settings = screen.getByRole("button", { name: "Open System Settings for denied" })
  fireEvent.click(settings)
  await waitFor(() => expect(openAccessSettings).toHaveBeenCalledOnce())
  fireEvent.click(screen.getByRole("button", { name: "Check again for denied" }))
  await waitFor(() => expect(requestAccess).toHaveBeenCalledWith("denied"))
  const chooseAgain = screen.getByRole("button", { name: "Choose folder again for missing" })
  await waitFor(() => expect(chooseAgain).toBeEnabled())
  fireEvent.click(chooseAgain)
  await waitFor(() => expect(actions.pickFolder).toHaveBeenCalledOnce())
  expect(requestAccess).toHaveBeenCalledOnce()
})

it("keeps the highlighted workspace focused during a host update", async () => {
  const actions = callbacks()
  const seed = { roots: [{ folderId: "studio", workspaceId: "personal" }] }
  const view = render(<CloudFolderSyncStep inputs={inputs} seed={seed} actions={actions} />)
  fireEvent.keyDown(screen.getByRole("button", { name: "Workspace for Studio, Personal" }), {
    key: "ArrowDown",
  })
  const checked = await screen.findByRole("menuitemradio", { name: "Personal" })
  await waitFor(() => expect(checked).toHaveFocus())
  const team = screen.getByRole("menuitemradio", { name: "Studio Team" })
  fireEvent.keyDown(checked, { key: "ArrowDown" })
  await waitFor(() => expect(team).toHaveFocus())
  await act(async () =>
    view.rerender(
      <CloudFolderSyncStep
        inputs={{ ...inputs, suggestionIds: ["new"] }}
        seed={seed}
        actions={actions}
      />,
    ),
  )
  expect(team).toHaveFocus()
})

it("distinguishes a team named Personal in Settings consent and workspace changes", async () => {
  const confirmation: FolderSyncEditorConfirmation = {
    revision: "1:saved",
    available: true,
    needsApprovalIds: [],
    save: vi.fn(),
  }
  render(
    <CloudFolderSyncStep
      settings
      confirmation={confirmation}
      inputs={{
        ...inputs,
        workspaces: [inputs.workspaces[0]!, { id: "team", kind: "team", label: "Personal" }],
      }}
      seed={{
        roots: [{ folderId: "studio", workspaceId: "personal" }],
        assignments: { brand: "team" },
      }}
      actions={callbacks()}
    />,
  )
  await chooseWorkspace("Studio", "Personal (Team)")
  const dialog = screen.getByRole("dialog", { name: "Change where this folder syncs?" })
  expect(dialog).toHaveTextContent(
    "Sync full sessions, including matching Git checkouts and activity from the last 30 days.",
  )
  expect(within(dialog).getByText("Personal (Team)", { exact: true })).toBeInTheDocument()
  expect(dialog).toHaveTextContent(
    "Subfolders that use this folder’s workspace will also switch.",
  )
  expect(dialog).not.toHaveTextContent(
    "This folder will use a different workspace than its parent",
  )
  expect(within(dialog).queryByRole("checkbox")).not.toBeInTheDocument()
  expect(confirmation.save).not.toHaveBeenCalled()
  expect(within(dialog).getByRole("button", { name: "Change workspace" })).toBeEnabled()
  fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }))
  fireEvent.click(screen.getByRole("button", { name: "Remove Studio" }))
  const removal = screen.getByRole("dialog", { name: "Remove Studio?" })
  expect(within(removal).getByText("Personal (Team)")).toBeVisible()
})

it("announces a single retained subfolder when removing its parent", async () => {
  render(
    <CloudFolderSyncStep
      inputs={{
        ...inputs,
        folders: inputs.folders.filter((folder) => folder.id !== "campaigns"),
      }}
      seed={{ roots: [{ folderId: "studio", workspaceId: "team" }] }}
      actions={callbacks()}
    />,
  )
  await chooseWorkspace("Brand", "Personal")
  fireEvent.click(screen.getByRole("button", { name: "Change workspace" }))
  fireEvent.click(screen.getByRole("button", { name: "Remove Studio" }))
  fireEvent.click(screen.getByRole("button", { name: "Keep all subfolders" }))
  expect(screen.getByRole("status")).toHaveTextContent("Studio removed. 1 subfolder kept.")
})

it("shows picker, access, and Start errors by their retry controls", async () => {
  const failure = new Error("Host action failed")
  const actions = callbacks({
    pickFolder: vi
      .fn<FolderSyncActions["pickFolder"]>()
      .mockRejectedValueOnce(failure)
      .mockResolvedValueOnce({ kind: "picked", folderId: "locked" }),
    requestAccess: vi
      .fn<FolderSyncActions["requestAccess"]>()
      .mockRejectedValueOnce(failure)
      .mockResolvedValueOnce("granted"),
    startSync: vi.fn().mockRejectedValueOnce(failure).mockResolvedValueOnce(undefined),
  })
  render(<CloudFolderSyncStep inputs={inputs} actions={actions} />)

  const add = screen.getByRole("button", { name: "Add folder" })
  fireEvent.click(add)
  expect(await screen.findByRole("alert")).toHaveTextContent(/could not choose a folder/i)
  expect(add).toHaveAccessibleDescription(/could not choose a folder/i)
  expect(add).toHaveFocus()
  fireEvent.click(add)

  const resolve = await screen.findByRole("button", { name: "Resolve access for Documents" })
  await waitFor(() =>
    expect(resolve).toHaveAccessibleDescription(/could not check folder access/i),
  )
  expect(screen.getByRole("alert")).toBeVisible()
  expect(resolve).toHaveFocus()
  fireEvent.click(resolve)

  const start = screen.getByRole("button", { name: "Start syncing" })
  await waitFor(() => expect(start).toBeEnabled())
  expect(screen.queryByRole("alert")).not.toBeInTheDocument()
  fireEvent.click(start)
  expect(await screen.findByRole("alert")).toHaveTextContent(
    /could not confirm folder choices/i,
  )
  expect(start).toHaveAccessibleDescription(/could not confirm folder choices/i)
  expect(start).toHaveFocus()
  fireEvent.click(start)
  await waitFor(() => expect(start).toBeEnabled())
  expect(screen.queryByRole("alert")).not.toBeInTheDocument()
})

it.each([
  ["requires-access", "Allow access", /could not check folder access/i],
  ["missing", "Choose folder again", /could not choose a folder/i],
] as const)(
  "keeps %s retries in the Settings confirmation",
  async (accessState, action, message) => {
    const failure = new Error("Host action failed")
    const pickFolder = vi
      .fn<FolderSyncActions["pickFolder"]>()
      .mockResolvedValueOnce({ kind: "picked", folderId: "locked" })
      .mockRejectedValueOnce(failure)
      .mockResolvedValueOnce({ kind: "cancelled" })
    const actions = callbacks({
      pickFolder,
      requestAccess: vi
        .fn<FolderSyncActions["requestAccess"]>()
        .mockRejectedValueOnce(failure)
        .mockResolvedValueOnce("denied"),
    })
    render(
      <CloudFolderSyncStep
        settings
        inputs={{
          ...inputs,
          folders: inputs.folders.map((folder) =>
            folder.id === "locked" ? { ...folder, accessState } : folder,
          ),
        }}
        actions={actions}
      />,
    )
    const add = screen.getByRole("button", { name: "Add folder" })
    fireEvent.click(add)
    const dialog = await screen.findByRole("dialog", {
      name: "Choose where sessions from ‘Documents’ sync",
    })
    expect(within(dialog).getByText("Notes")).toBeVisible()
    expect(within(dialog).getByRole("button", { name: "Add and sync" })).toBeDisabled()
    const retry = within(dialog).getByRole("button", { name: `${action} for Documents` })
    fireEvent.click(retry)
    expect(await within(dialog).findByRole("alert")).toBeVisible()
    expect(retry).toHaveAccessibleDescription(message)
    expect(retry).toHaveFocus()
    fireEvent.click(retry)
    await waitFor(() => expect(retry).toBeEnabled())
    expect(within(dialog).queryByRole("alert")).not.toBeInTheDocument()
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }))
    expect(add).toHaveFocus()
  },
)

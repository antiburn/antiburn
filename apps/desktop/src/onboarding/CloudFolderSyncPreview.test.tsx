import { open } from "@tauri-apps/plugin-dialog"
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react"
import { beforeAll, expect, it, vi } from "vitest"
import { CloudFolderSyncPreview } from "./CloudFolderSyncPreview"

vi.mock("@tauri-apps/api/path", () => ({ homeDir: async () => "/Users/fixture/" }))
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }))

vi.mock("./CloudSession", () => {
  throw new Error("The Folder sync preview must not load CloudSession")
})

vi.mock("./cloudProjectReader", () => {
  throw new Error("The Folder sync preview must not load project discovery")
})

beforeAll(() => {
  Object.defineProperties(HTMLDialogElement.prototype, {
    showModal: {
      configurable: true,
      value(this: HTMLDialogElement) {
        this.open = true
      },
    },
    close: {
      configurable: true,
      value(this: HTMLDialogElement) {
        this.open = false
      },
    },
  })
})

function pickFolder(path: string | null) {
  vi.mocked(open).mockResolvedValueOnce(path)
  fireEvent.click(screen.getByRole("button", { name: "Add folder" }))
}

it("confirms a zero-session folder without initializing Cloud onboarding or discovery", async () => {
  render(<CloudFolderSyncPreview />)
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()

  pickFolder("/Example/New project")
  expect(await screen.findByText("0 sessions")).toBeVisible()
  expect(screen.getByText("/Example/New project")).toBeVisible()
  expect(open).toHaveBeenLastCalledWith({
    title: "Choose a folder",
    directory: true,
    multiple: false,
  })
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))

  expect(screen.getByRole("heading", { name: "Folder choices confirmed" })).toBeVisible()
  expect(screen.getByText("1 folder is ready to sync.")).toBeVisible()
  const back = screen.getByRole("button", { name: "Back to folders" })
  expect(back).toHaveFocus()
  fireEvent.click(back)

  expect(screen.getByText("0 sessions")).toBeVisible()
  await waitFor(() => expect(screen.getByRole("button", { name: "Add folder" })).toHaveFocus())
})

it("leaves the draft empty and returns focus when the platform picker is cancelled", async () => {
  render(<CloudFolderSyncPreview />)
  pickFolder(null)

  await waitFor(() => expect(screen.getByRole("button", { name: "Add folder" })).toHaveFocus())
  expect(screen.queryByRole("dialog")).toBeNull()
  expect(screen.getByText("Have a project you want to sync?")).toBeVisible()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
})

it("recognizes a picked folder and updates its parent across successive picks", async () => {
  render(<CloudFolderSyncPreview />)
  pickFolder("C:\\Projects\\Division\\Child")
  expect(await screen.findByRole("button", { name: "Remove Child" })).toBeVisible()

  pickFolder("c:/projects/division/child/")
  expect(await screen.findByText("Child is already on the sync list.")).toBeInTheDocument()
  expect(screen.getAllByRole("button", { name: "Remove Child" })).toHaveLength(1)

  pickFolder("C:\\Projects")
  const dialog = await screen.findByRole("dialog", { name: "Add Projects?" })
  expect(within(dialog).getByText("Child")).toBeVisible()
  fireEvent.click(within(dialog).getByRole("button", { name: "Add Projects" }))
  expect(screen.getByRole("button", { name: "Subfolders of Projects" })).toBeVisible()
  expect(screen.getByRole("button", { name: "Remove Child" })).toBeVisible()

  pickFolder("C:\\Projects\\Division")
  const divisionDialog = await screen.findByRole("dialog", { name: "Add this folder to sync?" })
  fireEvent.click(within(divisionDialog).getByRole("button", { name: "Add folder" }))
  const division = await screen.findByRole("button", { name: "Subfolders of Division" })
  if (division.getAttribute("aria-expanded") === "false") fireEvent.click(division)
  const children = document.getElementById(division.getAttribute("aria-controls")!)!
  expect(within(children).getByRole("button", { name: "Remove Child" })).toBeVisible()
  expect(screen.getAllByRole("button", { name: "Remove Child" })).toHaveLength(1)
})

it("keeps a denied folder in the draft and lets the user resolve access", async () => {
  render(<CloudFolderSyncPreview />)
  pickFolder("/Users/fixture/Documents")

  const access = await screen.findByRole("dialog", { name: "Allow access to Documents?" })
  const deny = within(access).getByRole("button", { name: "Don’t Allow" })
  expect(deny).toHaveFocus()
  fireEvent.click(deny)

  expect(await screen.findByText("Access needed")).toBeVisible()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  fireEvent.click(screen.getByRole("button", { name: "Resolve access for Documents" }))
  const retry = await screen.findByRole("dialog", { name: "Allow access to Documents?" })
  fireEvent.click(within(retry).getByRole("button", { name: "Allow" }))

  expect(await screen.findByRole("button", { name: /Workspace for Documents/ })).toBeVisible()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled()
})

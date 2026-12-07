import { expect, test, type Locator, type Page } from "@playwright/test"
import type { DesktopCloudProjectGroup } from "../../src/lib/cloud"
import type { FolderPage } from "./fakes/folderDiscovery"

const next = { environment: "native", cwd: "/Example/Next" }

function folder(
  label: string,
  path = `/Example/${label}`,
  extra: Partial<DesktopCloudProjectGroup> = {},
): DesktopCloudProjectGroup {
  return {
    id: label,
    label,
    path,
    environment: "native",
    folderPaths: [path],
    worktreeCount: 0,
    agents: ["claude"],
    sessionCount: 12,
    captureSessionCount: 12,
    captureSupported: true,
    groupingComplete: true,
    projects: [
      {
        sourceKind: "claude_jsonl",
        sourcePath: `/Example/Sources/${label}`,
        projectPath: path,
      },
    ],
    ...extra,
  }
}

function listing(
  groups: DesktopCloudProjectGroup[],
  change: Partial<FolderPage> = {},
): FolderPage {
  return {
    groups,
    sourceRoots: groups.flatMap(({ projects }) =>
      projects.map(({ sourceKind, sourcePath }) => ({ sourceKind, path: sourcePath })),
    ),
    nextCursor: null,
    partial: false,
    policyGeneration: "initial",
    ...change,
  }
}

async function pageRequested(page: Page, call: number, cursor = "first") {
  await expect(page.locator("body")).toHaveAttribute("data-folder-read-calls", String(call))
  await expect(page.locator("body")).toHaveAttribute("data-folder-cursor", cursor)
}

async function reply(page: Page, value: FolderPage | null) {
  await page.evaluate((detail) => {
    if (!detail) document.body.dataset.folderReadsFail = "true"
    window.dispatchEvent(new CustomEvent("fixture:folder-page", { detail }))
  }, value)
}

async function refocus(page: Page) {
  await page.evaluate(() => {
    window.dispatchEvent(new FocusEvent("blur"))
    window.dispatchEvent(new FocusEvent("focus"))
    window.dispatchEvent(new FocusEvent("focus"))
  })
}

async function openPicker(page: Page, picker: Locator) {
  await picker.focus()
  await page.keyboard.press("Alt+ArrowDown")
  await expect(picker.and(page.locator("select:open"))).toHaveCount(1)
}

async function keyboardChoose(page: Page, picker: Locator, value: string, letter: string) {
  await page.keyboard.press("Escape")
  // Headless Chromium does not send Escape to its native popup.
  if (await picker.evaluate((el) => el.matches(":open"))) {
    await picker.blur()
    await picker.focus()
  }
  await page.keyboard.press(letter)
  await expect(picker).toHaveValue(value)
  await expect(picker).toBeFocused()
}

test("onboarding keeps the open folder picker through refocus and rejects a lost Team", async ({
  page,
}) => {
  await page.setViewportSize({ width: 860, height: 560 })
  await page.emulateMedia({ reducedMotion: "reduce" })
  await page.goto("/tests/visual/?surface=cloud&cloud=native-preview&folderStability=1")
  await expect(page.getByRole("heading", { name: "Choose sources for antiburn" })).toBeVisible({
    timeout: 15_000,
  })
  await pageRequested(page, 1)
  const worktree = "/Example/worktrees/studio-menu-fix"
  const primary = folder("Studio", undefined, { sessionCount: 128, captureSessionCount: 128 })
  const studio = {
    ...primary,
    worktreeCount: 1,
    folderPaths: [...primary.folderPaths, worktree],
    projects: [...primary.projects, { ...primary.projects[0]!, projectPath: worktree }],
  }
  const groups = [
    studio,
    folder("Website"),
    ...["Docs", "Graphs", "Quality", "Runtime", "Tools", "Examples"].map((name) =>
      folder(name),
    ),
  ]
  const rows = page.locator(".cloud-folder-row strong")
  const picker = page.getByRole("combobox", { name: /Sync destination for Studio/ })
  const start = page.getByRole("button", { name: "Start syncing" })
  await openPicker(page, picker)
  await expect(start).toBeDisabled()
  await reply(page, listing(groups, { partial: true }))
  await expect(rows).toHaveCount(groups.length)
  const order = await rows.allTextContents()
  await expect(picker.and(page.locator("select:open"))).toHaveCount(1)
  await keyboardChoose(page, picker, "synthetic-personal", "p")
  await expect(start).toBeEnabled()

  const viewport = page.getByRole("region", { name: "Project folders" })
  await viewport.evaluate((el) => (el.scrollTop = 16))
  await openPicker(page, picker)
  const scrollTop = await viewport.evaluate((el) => el.scrollTop)
  expect(scrollTop).toBeGreaterThan(0)
  const rowTop = await picker.evaluate(
    (el) => el.closest(".cloud-folder-row")!.getBoundingClientRect().top,
  )
  await refocus(page)
  await pageRequested(page, 2)
  await reply(
    page,
    listing([primary], { partial: true, nextCursor: next, policyGeneration: "refresh" }),
  )
  await pageRequested(page, 3, next.cwd)
  await reply(page, listing([folder("Obsolete")], { policyGeneration: "old-policy" }))
  await pageRequested(page, 4)
  await expect(rows).toHaveText(order)
  await expect(picker).toHaveAccessibleDescription(/128 sessions.*1 worktree/)
  await expect(picker).toHaveValue("synthetic-personal")
  await expect(picker).toBeFocused()
  await expect(picker.and(page.locator("select:open"))).toHaveCount(1)
  await expect(viewport).toHaveJSProperty("scrollTop", scrollTop)
  expect(
    await picker.evaluate((el) => el.closest(".cloud-folder-row")!.getBoundingClientRect().top),
  ).toBe(rowTop)
  await expect(start).toBeDisabled()

  await reply(page, null)
  await expect(page.getByRole("button", { name: "Retry folder check" })).toBeVisible()
  await expect(picker.and(page.locator("select:open"))).toHaveCount(1)
  await keyboardChoose(page, picker, "synthetic-team", "d")
  await page.evaluate(() => {
    delete document.body.dataset.folderReadsFail
    document.body.dataset.folderTeamLost = "true"
  })
  await refocus(page)
  await expect(
    picker.getByRole("option", { name: "Selected workspace unavailable" }),
  ).toBeDisabled()
  await reply(
    page,
    listing([folder("A new folder"), ...groups], { policyGeneration: "refresh" }),
  )
  await expect(rows).toHaveText([...order, "A new folder"])
  await expect(picker).toHaveValue("synthetic-team")
  await expect(picker).toBeFocused()
  await expect(start).toBeDisabled()
  await expect(page.locator("body")).not.toHaveAttribute("data-folder-policy-writes")
  await picker.selectOption("synthetic-personal")
  await start.click()
  await expect(page.locator("body")).toHaveAttribute(
    "data-folder-policy-writes",
    "synthetic-personal",
  )
})

test("real Settings keeps the folder picker and scan switch during discovery and an access change", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "reduce" })
  await page.goto(
    "/tests/visual/?surface=settings&unifiedSettings=1&folderStability=1&confirm=accept",
  )
  await page.getByRole("tab", { name: "Sessions", exact: true }).click()
  const section = page.getByRole("group", { name: "Session folders" })
  const row = section.getByRole("listitem").filter({
    has: page.getByRole("switch", { name: "Scan antiburn locally" }),
  })
  const scan = row.getByRole("switch")
  const picker = row.getByRole("combobox", { name: /Sync destination for antiburn:/ })
  const notesRow = section.getByRole("listitem").filter({
    has: page.getByRole("switch", { name: "Scan research-notes locally" }),
  })
  const notesPicker = notesRow.getByRole("combobox")
  const notes = folder("research-notes", "/Users/fixture/research-notes")
  const repo = folder("antiburn", "/Users/fixture/antiburn", {
    id: "fixture-repo",
    worktreeCount: 1,
    isRepository: true,
    sessionCount: 48,
    folderPaths: ["/Users/fixture/antiburn", "/Users/fixture/worktrees/sample"],
    projects: [
      {
        sourceKind: "claude_jsonl",
        sourcePath: "/Users/fixture/.claude/projects/fixture-antiburn",
        projectPath: "/Users/fixture/antiburn",
      },
    ],
  })
  await pageRequested(page, 1)
  await expect(picker).toHaveValue("fixture-personal")
  const checking = notesRow.getByText("Checking…", { exact: true })
  await expect(checking).toBeVisible()
  await expect(notesPicker).toHaveCount(0)
  const column = (control: Locator) =>
    control.evaluate((element) => {
      const { x, width } = element.parentElement!.getBoundingClientRect()
      return { x, width }
    })
  const notesColumn = await column(checking)
  await openPicker(page, picker)
  await reply(page, listing([repo, notes], { partial: true }))
  await expect(row.getByText("1 worktree")).toBeVisible()
  await expect(picker.and(page.locator("select:open"))).toHaveCount(1)
  await expect(notesPicker).toHaveValue("")
  await expect(checking).toHaveCount(0)
  expect(await column(notesPicker)).toEqual(notesColumn)
  const position = () =>
    row.evaluate((el) => ({
      top: el.getBoundingClientRect().top,
      scroll: el.closest(".settings-content")?.scrollTop,
    }))
  const beforeRefresh = await position()

  await page.evaluate(() => (document.body.dataset.folderSyncing = "true"))
  await refocus(page)
  await pageRequested(page, 2)
  await expect(page.getByText("Syncing 1 of 2 sessions")).toBeVisible()
  await reply(
    page,
    listing([], { partial: true, nextCursor: next, policyGeneration: "refresh" }),
  )
  await pageRequested(page, 3, next.cwd)
  await reply(page, listing([folder("Obsolete")], { policyGeneration: "old-policy" }))
  await pageRequested(page, 4)
  await expect(row.getByText("48 sessions")).toBeVisible()
  await expect(row.getByText("1 worktree")).toBeVisible()
  await expect(scan).toBeChecked()
  await expect(picker).toHaveValue("fixture-personal")
  await expect(picker).toBeFocused()
  await expect(picker.and(page.locator("select:open"))).toHaveCount(1)
  await expect(notesPicker).toHaveValue("")
  await expect(checking).toHaveCount(0)
  expect(await position()).toEqual(beforeRefresh)
  const progress = page.getByRole("region", { name: "Personal upload progress" })
  await expect(progress).toContainText("1 of 2 sessions accepted")
  await expect(progress).toContainText("Compressed transfer: Unknown")
  await expect(progress).not.toHaveAttribute("aria-live")
  const foldersBottom = await section.evaluate(
    (element) => element.getBoundingClientRect().bottom,
  )
  expect(
    await progress.evaluate((element) => element.getBoundingClientRect().top),
  ).toBeGreaterThanOrEqual(foldersBottom)
  await expect(section.getByText("Obsolete")).toHaveCount(0)
  await reply(page, null)
  await expect(row.getByText("Sync unavailable", { exact: true })).toBeVisible()
  await expect(picker.and(page.locator("select:open"))).toHaveCount(1)

  await page.evaluate(() => {
    delete document.body.dataset.folderReadsFail
    document.body.dataset.holdFolderWorkspaces = "true"
  })
  await refocus(page)
  await expect(row.getByText("Sync unavailable", { exact: true })).toHaveCount(0)
  await keyboardChoose(page, picker, "fixture-team", "d")
  await expect(row.getByText("Saving…")).toBeVisible()
  await page.evaluate(() => {
    delete document.body.dataset.holdFolderWorkspaces
    document.body.dataset.folderTeamLost = "true"
    window.dispatchEvent(new Event("fixture:folder-workspaces"))
  })
  await expect(picker.getByRole("option", { name: /unavailable/ })).toBeDisabled()
  await reply(
    page,
    listing([repo, notes, folder("A new folder")], { policyGeneration: "refresh" }),
  )
  await expect(row.getByRole("alert")).toContainText("This workspace can’t receive uploads.")
  await expect(picker).toHaveValue("fixture-personal")
  await expect(picker).toBeFocused()
  await expect(scan).toBeChecked()
  await expect(page.locator("body")).not.toHaveAttribute("data-folder-policy-writes")
  await expect(section.getByRole("combobox").last()).toHaveAccessibleName(/A new folder/)
  await page.keyboard.press("Tab")
  await expect(scan).toBeFocused()

  await section.getByRole("button", { name: "Add a folder…" }).click()
  await expect(
    section.getByRole("switch", { name: "Scan search location /Users/fixture/new-folder" }),
  ).toBeChecked()
  await expect(picker).toHaveValue("fixture-personal")
})

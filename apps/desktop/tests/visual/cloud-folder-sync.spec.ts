import { expect, test, type Locator, type Page, type TestInfo } from "@playwright/test"
import type { FolderSyncScenario } from "../../src/onboarding/folderSyncFixtures"
import { clickDisclosureEdge } from "./folder-sync-actions"

const stepTitle = "Folders to sync to antiburn"

test("Settings stays still while the folder review scrolls", async ({ page }) => {
  await page.goto("/tests/visual/?surface=folder-sync&state=settings-review&theme=dark")
  const settings = page.locator(".settings-content")
  await settings.evaluate((el) => (el.scrollTop = 32))
  await page.getByRole("button", { name: "Add Projects", exact: true }).click()
  const dialog = page.getByRole("dialog")
  const list = dialog.getByRole("region", { name: "Subfolders" })
  await expect(settings).toHaveCSS("overflow-y", "hidden")
  await expect(settings).toHaveJSProperty("scrollTop", 32)
  await dialog.getByRole("heading").hover()
  await page.mouse.wheel(0, 300)
  await page.mouse.move(30, 200)
  await page.mouse.wheel(0, 300)
  await list.hover()
  await page.mouse.wheel(0, 300)
  await expect.poll(() => list.evaluate((el) => el.scrollTop)).toBeGreaterThan(0)
  await expect(settings).toHaveJSProperty("scrollTop", 32)
  await dialog.getByRole("button", { name: "Cancel" }).click()
  await expect(settings).toHaveCSS("overflow-y", "scroll")
  await expect(settings).toHaveJSProperty("scrollTop", 32)
  await settings.hover()
  await page.mouse.wheel(0, 300)
  await expect.poll(() => settings.evaluate((el) => el.scrollTop)).toBeGreaterThan(32)
})

test("changing an inherited workspace returns focus to the review picker", async ({ page }) => {
  await page.goto("/tests/visual/?surface=folder-sync&state=settings-review&theme=dark")
  await page.getByRole("button", { name: "Add Projects", exact: true }).click()
  const picker = page.getByRole("button", { name: /^Workspace for client-project-20,/ })
  const change = page.getByRole("group", { name: "Confirm workspace for client-project-20" })
  await picker.scrollIntoViewIfNeeded()
  const list = page.getByRole("region", { name: "Subfolders" })
  const position = await list.evaluate((el) => el.scrollTop)
  expect(position).toBeGreaterThan(0)
  for (const cancel of [true, false]) {
    await expect(picker).toHaveAccessibleName("Workspace for client-project-20, Personal")
    await picker.click()
    await page.getByRole("menuitemradio", { name: "Studio Team" }).click()
    await expect(page.getByRole("dialog")).toHaveCount(1)
    await expect(change.getByRole("button", { name: "Keep Personal" })).toBeFocused()
    await expect(change).toBeInViewport({ ratio: 1 })
    await expect(picker).toBeDisabled()
    await expect(
      page.getByRole("button", { name: "Workspace for Projects, Personal" }),
    ).toBeDisabled()
    await expect(page.getByRole("button", { name: "Cancel", exact: true })).toBeEnabled()
    await expect(page.getByRole("button", { name: "Add and sync" })).toBeDisabled()
    const skip = change.getByRole("checkbox", { name: "Don’t ask again for this workspace" })
    await expect(skip).not.toBeChecked()
    await skip.check()
    if (cancel) await page.keyboard.press("Escape")
    else await change.getByRole("button", { name: "Change workspace" }).click()
    await expect(picker).toBeFocused()
    await expect(list).toHaveJSProperty("scrollTop", position)
  }
  await expect(picker).toHaveAccessibleName("Workspace for client-project-20, Studio Team")
  await expect(page.getByRole("button", { name: "Add and sync" })).toBeEnabled()
})

test("inline change stays reachable at the end of a narrow folder list", async ({ page }) => {
  await page.setViewportSize({ width: 460, height: 540 })
  await page.goto("/tests/visual/?surface=folder-sync&state=settings-review&theme=light")
  await page.getByRole("button", { name: "Add Projects", exact: true }).click()
  const list = page.getByRole("region", { name: "Subfolders" })
  await list.evaluate((el) => (el.scrollTop = el.scrollHeight))
  await page.getByRole("button", { name: "Workspace for client-project-37, Personal" }).click()
  await page.getByRole("menuitemradio", { name: "Studio Team" }).click()
  await expect(page.getByRole("button", { name: "Change workspace" })).toBeInViewport({
    ratio: 1,
  })
  expect(await list.evaluate((el) => el.scrollWidth - el.clientWidth)).toBe(0)
  const before = await list.evaluate((el) => el.scrollTop)
  await list.hover()
  await page.mouse.wheel(0, -200)
  await expect.poll(() => list.evaluate((el) => el.scrollTop)).toBeLessThan(before)
  await page.getByRole("button", { name: "Cancel", exact: true }).click()
  await expect(page.getByRole("dialog")).toHaveCount(0)
})

test("Settings review fits the list and keeps the parent and actions visible", async ({
  page,
}, testInfo) => {
  await page.setViewportSize({ width: 1000, height: 680 })
  await page.goto("/tests/visual/?surface=folder-sync&state=settings-review&theme=dark")
  const dialog = page.getByRole("dialog")
  for (const folder of ["Sandbox", "Studio", "Projects"]) {
    const add = page.getByRole("button", { name: `Add ${folder}`, exact: true })
    await add.click()
    await expect(dialog).toHaveAccessibleName(`Choose where sessions from ‘${folder}’ sync`)
    await expect(dialog).toHaveCSS("width", "800px")
    await expect(dialog.getByRole("button", { name: "Cancel" })).toBeFocused()
    const submit = dialog.getByRole("button", { name: "Add and sync" })
    await expect(submit).toBeInViewport()
    await capture(page, testInfo, `settings-review-${folder}`)
    if (folder === "Sandbox") {
      await expect(dialog).toHaveCSS("height", "264px")
      await page.setViewportSize({ width: 1000, height: 280 })
      await expect(dialog).toHaveCSS("height", "232px")
      await expect(submit).toBeInViewport({ ratio: 1 })
      await page.setViewportSize({ width: 1000, height: 680 })
    } else if (folder === "Studio") {
      await expect(
        dialog.getByRole("button", { name: "Workspace for Campaigns, Studio Team" }),
      ).toBeVisible()
      await dialog.getByRole("button", { name: "Workspace for Studio, Personal" }).click()
      await dialog.getByRole("menuitemradio", { name: "Studio Team" }).click()
      await expect(
        dialog.getByRole("button", { name: "Workspace for Brand, Personal" }),
      ).toBeVisible()
    } else {
      const scroll = dialog.getByRole("region", { name: "Subfolders" })
      await expect(dialog.getByText("42 subfolders")).toBeVisible()
      const parent = dialog.getByRole("button", { name: "Workspace for Projects, Personal" })
      const before = await parent.boundingBox()
      expect(
        await scroll.evaluate((el) => {
          el.scrollTop = el.scrollHeight
          return el.scrollTop
        }),
      ).toBeGreaterThan(0)
      await expect(scroll.getByText("client-project-37", { exact: true })).toBeInViewport()
      expect(await parent.boundingBox()).toEqual(before)
      await expect(submit).toBeInViewport()
      await page.setViewportSize({ width: 460, height: 540 })
      await expect(parent).toBeInViewport()
      await expect(dialog).toHaveCSS("width", "412px")
      const title = await dialog.getByText("Projects", { exact: true }).boundingBox()
      const picker = await parent.boundingBox()
      const metadata = await dialog.getByText("42 subfolders").boundingBox()
      expect(title!.y + title!.height).toBeGreaterThan(picker!.y)
      expect(title!.y).toBeLessThan(picker!.y + picker!.height)
      expect(metadata!.y).toBeGreaterThanOrEqual(picker!.y + picker!.height)
      await expect(submit).toBeInViewport()
      expect(await dialog.evaluate((el) => el.scrollWidth - el.clientWidth)).toBe(0)
    }
    await page.keyboard.press("Escape")
    await expect(add).toBeFocused()
  }
})

async function openFolders(page: Page, scenario: FolderSyncScenario, theme = "light") {
  await page.goto(`/tests/visual/?surface=folder-sync&state=${scenario}&theme=${theme}`)
  await expect(page.getByRole("heading", { name: stepTitle })).toBeVisible({ timeout: 15_000 })
}

function addFolder(page: Page) {
  return page.getByRole("button", { name: "Add folder", exact: true })
}

function startSync(page: Page) {
  return page.getByRole("button", { name: "Start syncing" })
}

function workspace(page: Page, name: string) {
  return page.getByRole("button", { name: new RegExp(`^Workspace for ${name}(,|$)`) })
}

async function pickFolder(page: Page, path: string | null) {
  await page.evaluate((value) => {
    window.__ANTIBURN_VISUAL_FOLDER_PICK__ = value
  }, path)
  await addFolder(page).click()
}

async function chooseWorkspace(page: Page, folder: string, label: string) {
  await workspace(page, folder).click()
  await page.getByRole("menuitemradio", { name: label, exact: true }).click()
}

async function addStudioWithWorkspaceOverride(page: Page) {
  await page.getByRole("button", { name: "Add Studio", exact: true }).click()
  await chooseWorkspace(page, "Brand", "Studio Team")
  await page.getByRole("button", { name: "Change workspace" }).click()
}

async function capture(page: Page, testInfo: TestInfo, name: string) {
  await page.screenshot({ path: testInfo.outputPath(`${name}.png`) })
}

function folderViewport(page: Page) {
  return page.getByRole("region", { name: "Folders to sync and suggestions" })
}

function rowOffset(control: Locator) {
  return control.evaluate((element) => {
    const row = element.closest("[data-folder-id]")!
    const viewport = row.closest(".folder-sync-viewport")!
    return row.getBoundingClientRect().top - viewport.getBoundingClientRect().top
  })
}

function positionRow(control: Locator, offset: number) {
  return control.evaluate((element, offset) => {
    const row = element.closest("[data-folder-id]")!
    const viewport = row.closest(".folder-sync-viewport")!
    viewport.scrollTop +=
      row.getBoundingClientRect().top - viewport.getBoundingClientRect().top - offset
    return viewport.scrollTop
  }, offset)
}

test.use({ viewport: { width: 860, height: 620 } })

test.beforeEach(async ({ page, baseURL }) => {
  await page.route("**/*", (route) =>
    new URL(route.request().url()).origin === baseURL ? route.continue() : route.abort(),
  )
})

test("explains folder icons, organization badges, and removal on hover and focus", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "no-preference" })
  await openFolders(page, "large")
  const tooltip = page.getByRole("tooltip").and(page.locator('[data-state$="-open"]'))
  async function expectHoverTooltip(trigger: Locator, label: string) {
    await trigger.hover()
    await expect(tooltip).toHaveText(label)
  }

  const projects = page.getByRole("group", { name: "Projects, ~/Work/Projects", exact: true })
  const folderIcon = projects.getByRole("img", { name: "Folder with sessions" })
  const disclosure = projects.getByRole("button", { name: "Subfolders of Projects" })
  await expectHoverTooltip(folderIcon, "Folder with sessions")
  await clickDisclosureEdge(disclosure)
  await expect(disclosure).toHaveAttribute("aria-expanded", "false")
  await page.keyboard.press("Tab")
  await expect(folderIcon).toBeFocused()
  await expect(tooltip).toHaveText("Folder with sessions")
  await page.keyboard.press("Escape")
  await expect(tooltip).toHaveCount(0)
  await disclosure.press("Enter")

  const repository = page.getByRole("group", { name: "Antiburn, ~/Work/Projects/Antiburn" })
  await expectHoverTooltip(
    repository.getByRole("img", { name: "Git repository" }),
    "Git repository",
  )
  const badge = repository.getByRole("img", {
    name: "Studio Team GitHub organization for Antiburn",
  })
  const badgeLabel = "This repository’s GitHub origin matches Studio Team’s organization."
  await expectHoverTooltip(badge, badgeLabel)
  await page.mouse.down()
  await expect(tooltip).toHaveCount(0)
  await expect(badge).toHaveCSS("scale", "none")
  await page.mouse.up()
  await expect(tooltip).toHaveCount(0)
  await expect(page.getByRole("dialog")).toHaveCount(0)
  await repository.getByRole("img", { name: "Git repository" }).focus()
  await page.keyboard.press("Tab")
  await expect(badge).toBeFocused()
  await expect(tooltip).toHaveText(badgeLabel)

  await expectHoverTooltip(page.getByRole("img", { name: "Access needed" }), "Access needed")
  const remove = projects.getByRole("button", { name: "Remove Projects" })
  await expectHoverTooltip(remove, "Remove folder")
  await workspace(page, "Projects").focus()
  await page.keyboard.press("Tab")
  await expect(remove).toBeFocused()
  await expect(tooltip).toHaveText("Remove folder")
  await expect(projects).toBeVisible()

  await openFolders(page, "empty")
  const suggested = page.getByRole("region", { name: "Suggested" })
  await expectHoverTooltip(
    suggested.getByRole("img", { name: "Git repository" }),
    "Git repository",
  )
  await pickFolder(page, "/Example/New project")
  await expectHoverTooltip(page.getByRole("img", { name: "Local folder" }), "Local folder")
})

test("previews verified repositories in a suggestion without adding it", async ({ page }) => {
  await openFolders(page, "empty")
  const suggestion = page.getByRole("region", { name: "Suggested" })
  const disclosure = suggestion.getByRole("button", { name: "Repositories in Studio" })
  await disclosure.focus()
  await page.keyboard.press("Enter")
  await expect(disclosure).toBeFocused()
  await expect(disclosure).toHaveAttribute("aria-expanded", "true")
  await expect(suggestion.getByText("Brand", { exact: true })).toBeInViewport()
  await expect(suggestion.getByText("Campaigns", { exact: true })).toHaveCount(0)
  await expect(startSync(page)).toBeDisabled()
  await page.keyboard.press("Space")
  await expect(disclosure).toBeFocused()
  await expect(disclosure).toHaveAttribute("aria-expanded", "false")
})

test("brings the focused card into view when returning to a long folder list", async ({
  page,
}) => {
  await openFolders(page, "no-suggestions")
  for (let i = 1; i <= 10; i++) await pickFolder(page, `/Example/Project ${i}`)
  await folderViewport(page).evaluate((element) => element.scrollTo(0, 0))
  await expect(addFolder(page)).not.toBeInViewport()
  await page.getByRole("button", { name: "Back", exact: true }).click()
  await page.getByRole("button", { name: "Continue to folders" }).press("Enter")
  await expect(addFolder(page)).toBeFocused()
  await expect(addFolder(page)).toBeInViewport({ ratio: 1 })
})

test("runs a zero-session draft without discovery, host actions, or external requests", async ({
  page,
  baseURL,
}) => {
  const requests: string[] = []
  const errors: string[] = []
  page.on("request", (request) => requests.push(request.url()))
  page.on("pageerror", (error) => errors.push(error.message))
  await openFolders(page, "empty")
  await expect(startSync(page)).toBeDisabled()

  await pickFolder(page, null)
  await expect(addFolder(page)).toBeFocused()
  await expect(page.getByRole("dialog")).toHaveCount(0)

  await pickFolder(page, "/Users/fixture/Documents")
  const access = page.getByRole("dialog", { name: "Allow access to Documents?" })
  await expect(access.getByRole("button", { name: "Don’t Allow" })).toBeFocused()
  await page.keyboard.press("Escape")
  await expect(page.getByText("Access needed", { exact: true })).toBeVisible()
  await expect(startSync(page)).toBeDisabled()

  await expect(page.getByRole("button", { name: "Continue locally" })).toHaveCount(0)
  await page.getByRole("button", { name: "Back" }).click()
  await expect(page.getByRole("heading", { name: "Signed in to Antiburn" })).toBeVisible()
  await page.getByRole("button", { name: "Continue to folders" }).click()
  await expect(addFolder(page)).toBeFocused()
  await expect(page.getByText("Access needed", { exact: true })).toBeVisible()

  await pickFolder(page, "/Example/New project")
  await expect(page.getByText("0 sessions")).toBeVisible()
  await startSync(page).click()
  await expect(page.getByRole("heading", { name: "Folder choices confirmed" })).toBeVisible()
  await expect(page.getByText("1 folder is ready to sync.")).toBeVisible()
  await page.getByRole("button", { name: "Back to folders" }).click()
  await expect(page.getByText("0 sessions")).toBeVisible()

  await page.getByRole("button", { name: "Resolve access for Documents" }).click()
  await access.getByRole("button", { name: "Allow", exact: true }).click()
  await expect(workspace(page, "Documents")).toBeVisible()
  await expect(page.getByText("Access needed", { exact: true })).toHaveCount(0)
  expect(errors).toEqual([])
  expect(requests.filter((url) => new URL(url).origin !== baseURL)).toEqual([])
  expect(
    requests.filter((url) => /\/(CloudSession|CloudOnboarding|cloudProjectReader)\./.test(url)),
  ).toEqual([])
  expect(
    await page.evaluate(() =>
      window.__ANTIBURN_VISUAL_FOLDER_PICK_REQUESTS__?.map(({ directory, multiple }) => ({
        directory,
        multiple,
      })),
    ),
  ).toEqual(Array.from({ length: 3 }, () => ({ directory: true, multiple: false })))
  expect(
    await page.evaluate(() => [
      ...(window.__ANTIBURN_ONBOARDING_CALLS__ ?? []),
      ...(window.__ANTIBURN_VISUAL_SETTINGS_CALLS__ ?? []),
    ]),
  ).toEqual([])
})

test("keeps child removal reversible and confirms an all-or-nothing parent removal", async ({
  page,
}) => {
  await openFolders(page, "removal")
  const removeStudio = page.getByRole("button", { name: "Remove Studio", exact: true })
  const removeCampaigns = page.getByRole("button", { name: "Remove Campaigns" })
  await removeCampaigns.click()
  await expect(removeCampaigns).toHaveCount(0)
  await expect(workspace(page, "Studio")).toBeVisible()
  await pickFolder(page, "/Users/fixture/Studio/Campaigns")
  await expect(removeCampaigns).toBeVisible()

  await chooseWorkspace(page, "Brand", "Personal")
  const workspaceDialog = page.getByRole("dialog", { name: "Change where this folder syncs?" })
  await expect(workspaceDialog).toContainText("Personal")
  await expect(workspaceDialog).toContainText(
    "This folder will use a different workspace than its parent",
  )
  const optOut = workspaceDialog.getByRole("checkbox", {
    name: "Don’t ask again for this workspace",
  })
  await expect(optOut).toBeVisible()
  await expect(optOut).not.toBeChecked()
  const cancelWorkspaceChange = workspaceDialog.getByRole("button", { name: "Cancel" })
  const [optOutBottom, cancelBounds] = await Promise.all([
    optOut.evaluate((input) => input.closest("label")!.getBoundingClientRect().bottom),
    cancelWorkspaceChange.boundingBox(),
  ])
  expect(cancelBounds!.y - optOutBottom).toBe(20)
  await cancelWorkspaceChange.click()
  await expect(workspace(page, "Brand")).toHaveAccessibleName(/Studio Team/)
  await chooseWorkspace(page, "Brand", "Personal")
  await workspaceDialog.getByRole("button", { name: "Change workspace" }).click()

  await removeStudio.click()
  const removal = page.getByRole("dialog", { name: "Remove Studio?" })
  await expect(removal.getByRole("button", { name: "Cancel" })).toBeFocused()
  await page.keyboard.press("Escape")
  await expect(removeStudio).toBeFocused()
  await removeStudio.click()
  await removal.getByRole("button", { name: "Keep all subfolders" }).click()
  await expect(removeStudio).toHaveCount(0)
  await expect(workspace(page, "Brand")).toHaveAccessibleName(/Personal/)
  await expect(workspace(page, "Campaigns")).toHaveAccessibleName(/Studio Team/)

  await page.getByRole("button", { name: "Add Studio" }).click()
  const overlap = page.getByRole("dialog", { name: "Add Studio?" })
  await expect(overlap).toContainText("Brand")
  await expect(overlap).toContainText("Campaigns")
  await chooseWorkspace(page, "Studio", "Personal")
  await overlap.getByRole("button", { name: "Add Studio" }).click()
  await expect(removeStudio).toBeVisible()
  await expect(workspace(page, "Campaigns")).toHaveAccessibleName(/Studio Team/)

  await openFolders(page, "removal")
  await chooseWorkspace(page, "Brand", "Personal")
  await workspaceDialog.getByRole("button", { name: "Change workspace" }).click()
  await removeStudio.click()
  await removal.getByRole("button", { name: "Remove all" }).click()
  await expect(workspace(page, "Brand")).toHaveCount(0)
  await expect(workspace(page, "Campaigns")).toHaveCount(0)
  await expect(page.getByRole("button", { name: "Add Studio" })).toBeVisible()
})

test("keeps the follows badge inline and reveals a truncated parent name", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" })
  await openFolders(page, "workspace-change")
  const folder = workspace(page, "customer-platform-infrastructure")
  await folder.focus()
  await page.keyboard.press("ArrowDown")
  const option = page.getByRole("menuitemradio", { name: "Personal", checked: true })
  const relationship =
    'Follows "Studio Customer Platform Infrastructure and Developer Experience Projects"'
  const badge = option.locator(".folder-sync-follow-badge")
  const badgeName = badge.locator(".truncate")
  const destination = option.locator(".folder-sync-option-label > .truncate")

  await expect(option).toBeFocused()
  await expect(option).toHaveAccessibleDescription(relationship)
  await expect(badge).toHaveCSS("white-space", "nowrap")
  expect(await destination.evaluate((name) => name.scrollWidth <= name.clientWidth)).toBe(true)
  expect(await badgeName.evaluate((name) => name.scrollWidth > name.clientWidth)).toBe(true)
  await expect(page.getByRole("tooltip")).toContainText(relationship)
  await page.keyboard.press("Escape")
  await expect(page.getByRole("menu")).toHaveCount(0)
  await expect(folder).toBeFocused()

  await folder.click()
  await page
    .getByRole("menuitemradio", { name: "Antiburn Research and Platform Engineering" })
    .hover()
  await expect(page.getByRole("tooltip")).toHaveCount(0)
  await badge.hover()
  await expect(page.getByRole("tooltip")).toContainText(relationship)
})

test("keeps focus on the saved choice when its workspace matches the parent", async ({
  page,
}) => {
  await openFolders(page, "removal")
  await chooseWorkspace(page, "Brand", "Personal")
  await page.getByRole("button", { name: "Change workspace" }).click()
  await chooseWorkspace(page, "Studio", "Personal")

  const brand = workspace(page, "Brand")
  await brand.press("ArrowDown")
  const pinned = page.getByRole("menuitemradio", { name: "Personal", checked: true })
  const follows = page.getByRole("menuitemradio", { name: "Personal", checked: false })
  await expect(pinned).toBeFocused()
  await expect(pinned).toHaveAccessibleDescription("")
  await expect(follows).toHaveAccessibleDescription('Follows "Studio"')
  await page.keyboard.press("ArrowDown")
  await expect(follows).toBeFocused()
  await page.keyboard.press("Enter")
  await expect(brand).toBeFocused()

  await chooseWorkspace(page, "Studio", "Studio Team")
  await expect(brand).toHaveAccessibleName("Workspace for Brand, Studio Team")
})

test("fits workspace pills before truncating and keeps both actions visible in a short dialog", async ({
  page,
}) => {
  const folderName = "customer-platform-infrastructure"
  const workspaceName = "Antiburn Research and Platform Engineering"
  await openFolders(page, "workspace-change")
  await chooseWorkspace(page, folderName, workspaceName)
  const dialog = page.getByRole("dialog", { name: "Change where this folder syncs?" })
  const cancel = dialog.getByRole("button", { name: "Cancel" })
  const changeWorkspaceAction = dialog.getByRole("button", { name: "Change workspace" })
  const pills = dialog.locator(".folder-sync-change-name")
  const folderNamePill = pills.nth(0)
  const destinationPill = pills.nth(1)
  const clipped = destinationPill.locator(".truncate")
  const textOverflows = () =>
    clipped.evaluate((element) => element.scrollWidth > element.clientWidth)
  const tooltip = page.getByRole("tooltip")

  await expect(cancel).toBeFocused()
  await expect(tooltip).toHaveCount(0)
  await expect(destinationPill).toHaveCSS("background-color", "rgba(0, 0, 0, 0.08)")
  expect(
    await clipped.evaluate((prefix) => {
      const suffix = prefix.nextElementSibling!.firstElementChild!
      const range = document.createRange()
      range.setStart(suffix.firstChild!, 0)
      range.setEnd(suffix.firstChild!, 1)
      return range.getBoundingClientRect().width
    }),
  ).toBeGreaterThan(0)
  const [folderBounds, destinationBounds] = await Promise.all([
    folderNamePill.boundingBox(),
    destinationPill.boundingBox(),
  ])
  expect(folderBounds!.width).toBeLessThan(destinationBounds!.width)
  await expect.poll(textOverflows).toBe(false)
  await page.setViewportSize({ width: 320, height: 260 })
  await expect.poll(textOverflows).toBe(true)
  await expect(cancel).toBeInViewport({ ratio: 1 })
  await expect(changeWorkspaceAction).toBeInViewport({ ratio: 1 })
  await expect(destinationPill).toContainText(workspaceName)
  await page.keyboard.press("Shift+Tab")
  await page.keyboard.press("Shift+Tab")
  await expect(destinationPill).toBeFocused()
  const dialogBody = dialog.locator(".folder-sync-dialog-body")
  await expect.poll(() => dialogBody.evaluate((body) => body.scrollTop)).toBeGreaterThan(0)
  await dialogBody.evaluate(
    (body) =>
      new Promise<void>((resolve) => {
        body.addEventListener("scroll", () => requestAnimationFrame(() => resolve()), {
          once: true,
        })
        body.scrollTop -= 1
      }),
  )
  await expect(tooltip).toHaveText(workspaceName)
  await page.keyboard.press("Escape")
  await expect(tooltip).toHaveCount(0)
  await expect(destinationPill).toBeFocused()
  await cancel.click()
  await expect(workspace(page, folderName)).toBeFocused()

  await page.setViewportSize({ width: 860, height: 620 })
  await chooseWorkspace(page, folderName, workspaceName)
  await page.setViewportSize({ width: 320, height: 260 })
  await destinationPill.hover()
  await expect(page.getByRole("tooltip")).toHaveText(workspaceName)
  await cancel.click()
  await expect(workspace(page, folderName)).toBeFocused()
})

test("keeps removal focus in view when the Add folder card is below the list", async ({
  page,
}) => {
  await openFolders(page, "no-suggestions")
  for (let i = 1; i <= 16; i++) await pickFolder(page, `/Example/Project ${i}`)
  const viewport = folderViewport(page)
  await viewport.evaluate((element) => element.scrollTo(0, 0))
  await expect(addFolder(page)).not.toBeInViewport()
  await page.getByRole("button", { name: "Remove Project 2", exact: true }).click()
  await expect(workspace(page, "Project 2")).toHaveCount(0)
  expect(await viewport.evaluate((element) => element.scrollTop)).toBe(0)
  await expect(viewport.locator(":focus")).toBeInViewport({ ratio: 1 })

  const remove = page.getByRole("button", { name: "Remove Project 6", exact: true })
  await remove.focus()
  expect(await positionRow(remove, 60)).toBeGreaterThan(0)
  const retained = workspace(page, "Project 5")
  const before = await rowOffset(retained)
  await page.keyboard.press("Enter")
  await expect(remove).toHaveCount(0)
  expect(await rowOffset(retained)).toBeCloseTo(before, 1)
  await expect(viewport.locator(":focus")).toBeInViewport({ ratio: 1 })
  await expect(addFolder(page)).not.toBeInViewport()
})

test("keeps the visible rows in place when removing a nested folder", async ({ page }) => {
  await openFolders(page, "large")
  const viewport = folderViewport(page)
  await viewport.evaluate((element) => {
    element.scrollTop = 50
  })
  const remove = page.getByRole("button", { name: "Remove Website", exact: true })
  const surviving = workspace(page, "Antiburn")
  const before = await rowOffset(surviving)
  await expect(remove).toBeInViewport({ ratio: 1 })
  await remove.click()

  await expect(remove).toHaveCount(0)
  await expect
    .poll(async () => Math.abs((await rowOffset(surviving)) - before))
    .toBeLessThanOrEqual(1)
  await expect(viewport.locator(":focus")).toBeInViewport({ ratio: 1 })
})

test("uses the next visible row when keyboard removal deletes the first row in view", async ({
  page,
}) => {
  await openFolders(page, "large")
  const remove = page.getByRole("button", { name: "Remove Tooling", exact: true })
  await remove.evaluate((element) => element.focus({ preventScroll: true }))
  expect(await positionRow(remove, -4)).toBeGreaterThan(0)
  const surviving = workspace(page, "Research")
  const before = await rowOffset(surviving)
  await page.keyboard.press("Enter")

  await expect(remove).toHaveCount(0)
  await expect
    .poll(async () => Math.abs((await rowOffset(surviving)) - before))
    .toBeLessThanOrEqual(1)
  await expect(addFolder(page)).toBeFocused()
})

test("clamps the folder list to the new bottom after removal", async ({ page }) => {
  await openFolders(page, "large")
  const viewport = folderViewport(page)
  const before = await viewport.evaluate((element) => {
    element.scrollTop = element.scrollHeight
    return element.scrollTop
  })
  const remove = page.getByRole("button", { name: "Remove Learning", exact: true })
  await expect(remove).toBeInViewport({ ratio: 1 })
  await remove.click()

  await expect(remove).toHaveCount(0)
  const after = await viewport.evaluate((element) => ({
    top: element.scrollTop,
    max: element.scrollHeight - element.clientHeight,
  }))
  expect(after.top).toBeGreaterThan(0)
  expect(after.top).toBeLessThan(before)
  expect(Math.abs(after.top - after.max)).toBeLessThanOrEqual(1)
  await expect(addFolder(page)).toBeFocused()
})

for (const choice of ["Remove all", "Keep all subfolders"] as const) {
  test(`preserves the viewport when cancelling and choosing ${choice}`, async ({ page }) => {
    await openFolders(page, "large")
    await addStudioWithWorkspaceOverride(page)

    const viewport = folderViewport(page)
    const remove = page.getByRole("button", { name: "Remove Studio", exact: true })
    expect(await positionRow(remove, 290)).toBeGreaterThan(0)
    const surviving = workspace(page, "Learning")
    const before = await rowOffset(surviving)
    const dialog = page.getByRole("dialog", { name: "Remove Studio?" })
    await remove.click()
    await dialog.getByRole("button", { name: "Cancel" }).click()
    await expect(remove).toBeFocused()
    await expect
      .poll(async () => Math.abs((await rowOffset(surviving)) - before))
      .toBeLessThanOrEqual(1)

    await remove.click()
    await dialog.getByRole("button", { name: choice, exact: true }).click()
    await expect(remove).toHaveCount(0)
    await expect
      .poll(async () => Math.abs((await rowOffset(surviving)) - before))
      .toBeLessThanOrEqual(1)
    if (choice === "Remove all") {
      await expect(addFolder(page)).toBeFocused()
    } else {
      const retained = viewport.getByRole("group", { name: /^Brand,/ })
      await expect(retained).toBeFocused()
      await expect(retained).toBeInViewport()
    }
  })
}

test("keeps the first retained subfolder in place when its row moves to the top level", async ({
  page,
}) => {
  await openFolders(page, "large")
  await addStudioWithWorkspaceOverride(page)
  await page.setViewportSize({ width: 860, height: 306 })
  const remove = page.getByRole("button", { name: "Remove Studio", exact: true })
  const retained = workspace(page, "Brand")
  await remove.evaluate((element) => element.focus({ preventScroll: true }))
  expect(await positionRow(remove, -4)).toBeGreaterThan(0)
  const before = await rowOffset(retained)

  await page.keyboard.press("Enter")
  await page.getByRole("button", { name: "Keep all subfolders", exact: true }).click()
  await expect(remove).toHaveCount(0)
  await expect
    .poll(async () => Math.abs((await rowOffset(retained)) - before))
    .toBeLessThanOrEqual(1)
})

test("uses the menu by keyboard, keeping the parent confirmation open when its menu closes", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "reduce" })
  await openFolders(page, "overlap-mixed")
  await page.getByRole("button", { name: "Add Studio" }).click()
  const overlap = page.getByRole("dialog", { name: "Add Studio?" })
  const confirm = overlap.getByRole("button", { name: "Add Studio", exact: true })
  await expect(confirm).toBeDisabled()
  const picker = overlap.getByRole("button", { name: /Workspace for Studio/ })
  await picker.focus()
  await page.keyboard.press("ArrowDown")
  const menu = page.getByRole("menu")
  await expect(menu).toBeVisible()
  await expect(menu.getByRole("menuitemradio")).toHaveText(["Personal", "Studio Team"])
  await page.keyboard.press("Escape")
  await expect(menu).toHaveCount(0)
  await expect(overlap).toBeVisible()
  await expect(picker).toBeFocused()
  await page.keyboard.press("Enter")
  await page.keyboard.press("End")
  await page.keyboard.press("Enter")
  await expect(confirm).toBeEnabled()
  await confirm.click()
  await expect(workspace(page, "Brand")).toHaveAccessibleName(/Personal/)
  await expect(workspace(page, "Campaigns")).toHaveAccessibleName(/Studio Team/)

  await workspace(page, "Studio").focus()
  await page.keyboard.press("ArrowDown")
  await expect(menu).toBeVisible()
  await page.keyboard.press("Tab")
  await expect(menu).toHaveCount(0)
  await expect(page.getByRole("button", { name: "Remove Studio", exact: true })).toBeFocused()
})

test("keeps the workspace menu anchored through a press and aligns the options", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "no-preference" })
  await openFolders(page, "removal")
  const trigger = workspace(page, "Studio")
  const menu = page.getByRole("menu")
  const personal = menu.getByRole("menuitemradio", { name: "Personal" })
  const team = menu.getByRole("menuitemradio", { name: "Studio Team" })
  const checkX = () =>
    menu.evaluate((element) => {
      const check = element.querySelector(".lucide-check")!
      return check.getBoundingClientRect().right - element.getBoundingClientRect().right
    })
  const expectAlignedLabels = async () => {
    const [personalX, teamX] = await menu
      .locator(".folder-sync-option-label")
      .evaluateAll((labels) => labels.map((label) => label.getBoundingClientRect().x))
    expect(personalX).toBeCloseTo(teamX!, 1)
  }

  const anchor = (await trigger.boundingBox())!
  await page.mouse.move(anchor.x + anchor.width / 2, anchor.y + anchor.height / 2)
  await page.mouse.down()
  await expect(menu).toBeVisible()
  await expect(trigger).toHaveCSS("scale", "none")
  await expect(menu).toHaveCSS("animation-name", "none")
  await expect(menu).toHaveCSS("backdrop-filter", "none")
  await expect(team).toHaveAttribute("aria-checked", "true")
  const pressedMenu = (await menu.boundingBox())!
  expect(Math.abs(pressedMenu.x + pressedMenu.width - anchor.x - anchor.width)).toBeLessThan(1)
  expect(Math.abs(pressedMenu.y - anchor.y - anchor.height - 4)).toBeLessThan(1)
  await page.mouse.up()
  expect(await trigger.boundingBox()).toEqual(anchor)
  expect(await menu.boundingBox()).toEqual(pressedMenu)
  await expectAlignedLabels()

  await page.keyboard.press("Escape")
  await expect(menu).toHaveCount(0)
  await expect(trigger).toBeFocused()
  await trigger.press("ArrowDown")
  await expect(menu).toHaveCSS("animation-name", "none")
  await expect(team).toBeFocused()
  const trailingCheck = await checkX()
  await page.keyboard.press("ArrowUp")
  await expect(personal).toBeFocused()
  await page.keyboard.press("Enter")
  await expect(trigger).toHaveAccessibleName("Workspace for Studio, Personal")
  await expect(trigger).toBeFocused()

  await page.emulateMedia({ reducedMotion: "reduce" })
  await trigger.click()
  await expect(menu).toHaveCSS("animation-name", "none")
  await expect(personal).toHaveAttribute("aria-checked", "true")
  await expectAlignedLabels()
  expect(await checkX()).toBeCloseTo(trailingCheck, 1)
  await page.getByRole("heading", { name: stepTitle }).click()
  await expect(menu).toHaveCount(0)
  await expect(trigger).toHaveAccessibleName("Workspace for Studio, Personal")
})

test("keeps hover fills compact and makes keyboard or reduced-motion disclosure immediate", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "no-preference" })
  await openFolders(page, "empty")
  const suggestedAdd = page.getByRole("button", { name: "Add Studio" })
  await suggestedAdd.hover()
  expect(
    await suggestedAdd.evaluate((element) => getComputedStyle(element, "::before").height),
  ).toBe("28px")
  expect((await suggestedAdd.boundingBox())?.height).toBeGreaterThanOrEqual(40)

  await openFolders(page, "large")
  const remove = page.getByRole("button", { name: "Remove Projects", exact: true })
  await remove.hover()
  expect(await remove.boundingBox()).toMatchObject({ width: 40, height: 40 })
  const removeGeometry = await remove.evaluate((element) => {
    const fill = getComputedStyle(element, "::before")
    const row = element.closest(".folder-sync-row")!
    return [fill.width, fill.height, getComputedStyle(row).paddingInlineEnd]
  })
  expect(removeGeometry).toEqual(["24px", "24px", "8px"])

  const disclosure = page.getByRole("button", { name: "Subfolders of Projects" })
  await disclosure.hover()
  const hover = await disclosure.evaluate((element) => {
    const fill = getComputedStyle(element, "::before")
    return [fill.width, fill.height]
  })
  expect(hover).toEqual(["16px", "24px"])
  expect((await disclosure.boundingBox())?.width).toBeGreaterThanOrEqual(40)

  const chevron = disclosure.locator(".folder-sync-chevron")
  await disclosure.click()
  await expect(disclosure).toHaveAttribute("aria-expanded", "false")
  await expect(chevron).toHaveCSS("transition-duration", "0.18s")
  await disclosure.press("Enter")
  await expect(disclosure).toHaveAttribute("aria-expanded", "true")
  await expect(chevron).toHaveCSS("transition-duration", "0s")

  await page.emulateMedia({ reducedMotion: "reduce" })
  await disclosure.click()
  await expect(disclosure).toHaveAttribute("aria-expanded", "false")
  const duration = await chevron.evaluate(
    (element) => getComputedStyle(element).transitionDuration,
  )
  expect(parseFloat(duration)).toBeLessThan(0.001)
})

test("centers the nested chevron with the folder icon when metadata wraps", async ({
  page,
}) => {
  await openFolders(page, "large")
  const disclosure = page.getByRole("button", { name: "Subfolders of Antiburn" })
  const geometry = () =>
    disclosure.evaluate((button) => {
      const row = button.closest(".folder-sync-row")!
      const centerY = (element: Element) => {
        const rect = element.getBoundingClientRect()
        return rect.y + rect.height / 2
      }
      return {
        rowHeight: row.getBoundingClientRect().height,
        offset:
          centerY(button.querySelector(".folder-sync-chevron")!) -
          centerY(row.querySelector(".folder-sync-glyph")!),
      }
    })

  await expect(disclosure).toHaveAttribute("aria-expanded", "false")
  const collapsed = await geometry()
  expect(collapsed.rowHeight).toBeGreaterThan(44)
  expect(collapsed.offset).toBeCloseTo(0, 1)
  expect(await disclosure.boundingBox()).toMatchObject({ width: 40, height: 40 })

  await disclosure.press("Enter")
  await expect(disclosure).toHaveAttribute("aria-expanded", "true")
  expect((await geometry()).offset).toBeCloseTo(0, 1)
  expect(await disclosure.boundingBox()).toMatchObject({ width: 40, height: 40 })
})

for (const theme of ["light", "dark"] as const) {
  test(`offers one folder picker across all onboarding states in ${theme}`, async ({
    page,
  }, testInfo) => {
    await openFolders(page, "no-suggestions", theme)
    const add = addFolder(page)
    const suggested = page.getByRole("heading", { name: "Suggested" })
    const card = page.locator(".folder-sync-card")
    await expect(add).toHaveAccessibleDescription(
      "Have a project you want to sync? Choose the folder where you keep it.",
    )
    await expect(add).toHaveCSS("height", "72px")
    await expect(add.locator(".folder-sync-art")).toHaveCSS("width", "64px")
    await expect(suggested).toHaveCount(0)
    await expect(startSync(page)).toBeDisabled()
    await capture(page, testInfo, `${theme}-no-suggestions`)

    await pickFolder(page, "/Example/New project")
    await expect(workspace(page, "New project")).toBeVisible()
    await expect(startSync(page)).toBeEnabled()
    await expect(add).toHaveAccessibleDescription(
      "Have another project to sync? Choose the folder where you keep it.",
    )
    await expect(suggested).toHaveCount(0)
    const list = await page.getByRole("region", { name: "Added folders" }).boundingBox()
    const prompt = await card.boundingBox()
    expect(prompt!.y - list!.y - list!.height).toBeCloseTo(20, 1)
    await capture(page, testInfo, `${theme}-added-only`)
    await page.setViewportSize({ width: 480, height: 620 })
    const copy = await card.locator(".folder-sync-card-copy").boundingBox()
    const face = await card.locator(".folder-sync-add").boundingBox()
    expect(face!.y).toBeGreaterThan(copy!.y + copy!.height)
    await capture(page, testInfo, `${theme}-added-only-narrow`)

    await page.setViewportSize({ width: 860, height: 620 })
    await openFolders(page, "empty", theme)
    await expect(add).toHaveAccessibleDescription(
      "Have a project you want to sync? Add your own folder or use a suggestion below.",
    )
    await expect(suggested).toBeVisible()
    const outlined = await card.locator(".folder-sync-add").boundingBox()
    await pickFolder(page, "/Example/New project")
    await expect(workspace(page, "New project")).toBeVisible()
    await expect(suggested).toBeVisible()
    await expect(card).toHaveCount(0)
    await expect(add).toHaveCount(1)
    expect(await add.boundingBox()).toMatchObject({
      width: outlined!.width,
      height: outlined!.height,
    })
    await capture(page, testInfo, `${theme}-added-and-suggested`)
  })

  test(`keeps the paper peek on the whole card and respects reduced motion in ${theme}`, async ({
    page,
  }) => {
    await page.emulateMedia({ reducedMotion: "no-preference" })
    await openFolders(page, "no-suggestions", theme)
    const card = addFolder(page)
    const art = card.locator(".folder-sync-art")
    const paper = art.locator(".folder-sync-page")
    const rise = () => paper.evaluate((el) => new DOMMatrix(getComputedStyle(el).transform).m42)
    await art.hover()
    await expect.poll(rise).toBe(-4)
    await card.locator(".folder-sync-card-copy").hover()
    expect(await rise()).toBe(-4)
    await card.locator(".folder-sync-add").hover()
    expect(await rise()).toBe(-4)
    await expect(art).toHaveCSS("transform", "none")
    await page.mouse.down()
    await expect(art).toHaveCSS("transform", "matrix(0.98, 0, 0, 0.98, 0, 0)")
    await page.mouse.move(0, 0)
    await page.mouse.up()
    await expect(paper).toHaveCSS("transform", "none")
    await page.emulateMedia({ reducedMotion: "reduce" })
    await card.hover()
    await expect(art).toHaveCSS("opacity", "0.9")
    await expect(paper).toHaveCSS("transform", "none")
    await expect(art).toHaveCSS("transform", "none")
    await page.evaluate(() => {
      window.__ANTIBURN_VISUAL_FOLDER_PICK__ = null
    })
    await card.press("Enter")
    await expect(card).toBeFocused()
    await expect(startSync(page)).toBeDisabled()
  })

  test(`keeps suggested Add visible and keyboard-operable in ${theme}`, async ({ page }) => {
    await page.emulateMedia({ reducedMotion: "no-preference" })
    await openFolders(page, "empty", theme)
    const add = page.getByRole("button", { name: "Add Sandbox", exact: true })
    const face = () =>
      add.evaluate((button) => {
        const style = getComputedStyle(button, "::before")
        return { background: style.backgroundColor, outline: style.boxShadow }
      })
    const added = page.getByRole("region", { name: "Added folders" })
    const remove = added.getByRole("button", { name: "Remove Sandbox" })

    const geometry = await add.evaluate((button) => {
      const target = button.getBoundingClientRect()
      const row = button.closest(".folder-sync-row")!.getBoundingClientRect()
      return {
        height: target.height,
        width: target.width,
        face: getComputedStyle(button, "::before").height,
        insideRow: target.top >= row.top && target.bottom <= row.bottom,
      }
    })
    expect(geometry).toMatchObject({ height: 40, face: "28px", insideRow: true })
    expect(geometry.width).toBeGreaterThanOrEqual(40)
    const picker = await addFolder(page)
      .locator(".folder-sync-add")
      .evaluate((button) => {
        const style = getComputedStyle(button)
        return { background: style.backgroundColor, border: style.borderTopColor }
      })
    const resting = await face()
    expect(resting).toEqual({
      background: picker.background,
      outline: `${picker.border} 0px 0px 0px 1px inset`,
    })
    await expect(startSync(page)).toBeDisabled()

    await add.hover()
    const hovered = await face()
    expect(hovered.background).not.toBe(resting.background)
    expect(hovered.outline).toBe(resting.outline)
    await page.mouse.down()
    const pressed = await face()
    expect(pressed.background).not.toBe(hovered.background)
    expect(pressed.background).not.toBe(resting.background)
    expect(pressed.outline).toBe(resting.outline)
    await expect(add).toHaveCSS("scale", "0.96")
    await page.emulateMedia({ reducedMotion: "reduce" })
    expect(await face()).toEqual(pressed)
    await expect(add).toHaveCSS("scale", "none")
    await page.mouse.move(0, 0)
    await page.mouse.up()

    await add.focus()
    await page.keyboard.press("Tab")
    await page.keyboard.press("Shift+Tab")
    await expect(add).toBeFocused()
    await expect(add).toHaveCSS("outline-style", "solid")
    await page.keyboard.press("Enter")
    await expect(added.locator('[data-folder-id="sandbox"]')).toBeFocused()
    await expect(add).toHaveCount(0)
    await expect(startSync(page)).toBeEnabled()
    await remove.press("Enter")
    await expect(add).toBeVisible()
    await expect(startSync(page)).toBeDisabled()
  })

  test(`keeps nested Review hover-only in ${theme}`, async ({ page }) => {
    await openFolders(page, "nested-review", theme)
    const review = page.getByRole("button", { name: "Review Brand", exact: true })
    const face = () =>
      review.evaluate((button) => {
        const style = getComputedStyle(button, "::before")
        return { content: style.content, outline: style.boxShadow }
      })

    await expect(review).toBeVisible()
    await expect(review).toHaveCSS("font-weight", "400")
    expect(await face()).toEqual({ content: "none", outline: "none" })
    await review.hover()
    expect(await face()).toEqual({ content: '""', outline: "none" })
  })

  test(`matches the compact folder states in ${theme}`, async ({ page }, testInfo) => {
    await openFolders(page, "empty", theme)
    await expect(page.getByText("Have a project you want to sync?")).toBeVisible()
    const suggested = page.getByRole("heading", { name: "Suggested" })
    await expect(suggested).toBeVisible()
    await expect(suggested).toHaveCSS("font-size", "15px")
    await capture(page, testInfo, `${theme}-empty`)

    await openFolders(page, "removal", theme)
    await workspace(page, "Brand").click()
    const selected = page.getByRole("menuitemradio", { name: "Studio Team", checked: true })
    await expect(selected).toBeFocused()
    const highlight = theme === "dark" ? "rgba(255, 255, 255, 0.14)" : "rgba(0, 0, 0, 0.09)"
    await expect(selected).toHaveCSS("background-color", highlight)
    await expect(selected).toHaveCSS("outline-style", "none")
    await page.keyboard.press("Escape")
    await expect(workspace(page, "Brand")).toBeFocused()
    await page.keyboard.press("Shift+Tab")
    await page.keyboard.press("Tab")
    await expect(workspace(page, "Brand")).toBeFocused()
    await page.keyboard.press("ArrowDown")
    await expect(selected).toBeFocused()
    await page.keyboard.press("ArrowUp")
    const personal = page.getByRole("menuitemradio", { name: "Personal", checked: false })
    await expect(personal).toBeFocused()
    await expect(personal).toHaveCSS("background-color", highlight)
    await expect(selected).toHaveCSS("background-color", "rgba(0, 0, 0, 0)")
    await expect(selected.locator(".lucide-check")).toBeVisible()
    const readContrast = () =>
      selected.evaluate((row) => {
        const canvas = document.createElement("canvas")
        canvas.width = canvas.height = 1
        const context = canvas.getContext("2d")!
        const rowStyle = getComputedStyle(row)
        const badgeStyle = getComputedStyle(row.querySelector(".folder-sync-follow-badge")!)
        const menuStyle = getComputedStyle(row.closest('[role="menu"]')!)
        const luminance = (layers: string[]) => {
          context.clearRect(0, 0, 1, 1)
          for (const layer of layers) {
            context.fillStyle = layer
            context.fillRect(0, 0, 1, 1)
          }
          return [...context.getImageData(0, 0, 1, 1).data]
            .slice(0, 3)
            .reduce((sum, value, index) => {
              const channel = value / 255
              const linear =
                channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4
              return sum + linear * [0.2126, 0.7152, 0.0722][index]!
            }, 0)
        }
        const ratio = (background: string[], foreground: string) => {
          const surface = luminance(background)
          const ink = luminance([...background, foreground])
          return (Math.max(surface, ink) + 0.05) / (Math.min(surface, ink) + 0.05)
        }
        const rowSurface = [menuStyle.backgroundColor, rowStyle.backgroundColor]
        return {
          label: ratio(rowSurface, rowStyle.color),
          badge: ratio([...rowSurface, badgeStyle.backgroundColor], badgeStyle.color),
          badgeFill: badgeStyle.backgroundColor,
          outline: ratio(rowSurface, rowStyle.outlineColor),
        }
      })
    const unhighlighted = await readContrast()
    expect(unhighlighted.badge).toBeGreaterThanOrEqual(4.5)
    await page.keyboard.press("ArrowDown")
    await expect(selected).toBeFocused()
    await expect(selected).toHaveCSS("outline-style", "solid")
    const contrast = await readContrast()
    expect(contrast.badgeFill).toBe(unhighlighted.badgeFill)
    expect(contrast.label).toBeGreaterThanOrEqual(4.5)
    expect(contrast.badge).toBeGreaterThanOrEqual(4.5)
    expect(contrast.outline).toBeGreaterThanOrEqual(3)
    await page.screenshot({
      animations: "disabled",
      path: testInfo.outputPath(`${theme}-workspace-menu.png`),
    })

    await openFolders(page, "large", theme)
    const viewport = page.getByRole("region", { name: "Folders to sync and suggestions" })
    await expect(viewport).toHaveAttribute("data-scroll-edge-bottom", "active")
    await expect(page.getByRole("button", { name: "Subfolders of Antiburn" })).toHaveAttribute(
      "aria-expanded",
      "false",
    )
    await expect(page.getByText("128 sessions")).toBeVisible()
    await expect(page.getByText(/2 clones.*3 worktrees/)).toBeVisible()
    const headerTop = (await addFolder(page).boundingBox())?.y
    const footerTop = (await startSync(page).boundingBox())?.y
    await capture(page, testInfo, `${theme}-large-top`)
    await page.getByRole("button", { name: "Remove Website", exact: true }).hover()
    await capture(page, testInfo, `${theme}-remove-hover`)
    await viewport.evaluate((element) => element.scrollTo(0, element.scrollHeight))
    await expect(viewport).not.toHaveAttribute("data-scroll-edge-bottom", "active")
    expect((await addFolder(page).boundingBox())?.y).toBe(headerTop)
    expect((await startSync(page).boundingBox())?.y).toBe(footerTop)
    await capture(page, testInfo, `${theme}-large-bottom`)

    for (const scenario of ["overlap-shared", "overlap-mixed"] as const) {
      await openFolders(page, scenario, theme)
      await page.getByRole("button", { name: "Add Studio" }).click()
      const overlap = page.getByRole("dialog", { name: "Add Studio?" })
      await expect(overlap).toContainText("Brand")
      await expect(overlap).toContainText("Campaigns")
      const confirm = overlap.getByRole("button", { name: "Add Studio", exact: true })
      if (scenario === "overlap-shared") {
        await expect(confirm).toBeEnabled()
        await expect(overlap.getByRole("button", { name: /Workspace for Studio/ })).toHaveCount(
          0,
        )
      } else {
        await expect(confirm).toBeDisabled()
        await expect(
          overlap.getByRole("button", { name: /Workspace for Studio/ }),
        ).toBeVisible()
      }
      await capture(page, testInfo, `${theme}-${scenario}`)
    }

    await openFolders(page, "empty", theme)
    await pickFolder(page, "~/Documents")
    await page.getByRole("button", { name: "Don’t Allow" }).click()
    await expect(page.getByText("Access needed", { exact: true })).toBeVisible()
    await capture(page, testInfo, `${theme}-access-blocked`)
  })
}

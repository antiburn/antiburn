import { expect, test, type Locator, type Page, type TestInfo } from "@playwright/test"
import type { FolderSyncScenario } from "../../src/onboarding/folderSyncFixtures"
import { clickDisclosureEdge } from "./folder-sync-actions"

const stepTitle = "Folders to sync to antiburn"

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

async function chooseWorkspace(page: Page, folder: string, label: "Personal" | "Studio Team") {
  await workspace(page, folder).click()
  await page.getByRole("menuitemradio", { name: label, exact: true }).click()
}

async function addStudioWithWorkspaceOverride(page: Page) {
  await page.getByRole("button", { name: "Add Studio", exact: true }).click()
  await chooseWorkspace(page, "Brand", "Studio Team")
  await expect(workspace(page, "Brand")).toHaveAccessibleName(/Studio Team/)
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

  const dimensions = () =>
    workspace(page, "Brand").evaluate((picker) => [
      picker.closest(".folder-sync-row")!.getBoundingClientRect().height,
      picker.getBoundingClientRect().height,
    ])
  const before = await dimensions()
  await chooseWorkspace(page, "Brand", "Personal")
  await expect(page.getByRole("dialog")).toHaveCount(0)
  expect(await dimensions()).toEqual(before)
  await expect(workspace(page, "Brand")).toHaveAccessibleName(/Personal/)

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
  await expect(workspace(page, "Brand")).toHaveAccessibleName(/Personal/)
  await removeStudio.click()
  await removal.getByRole("button", { name: "Remove all" }).click()
  await expect(workspace(page, "Brand")).toHaveCount(0)
  await expect(workspace(page, "Campaigns")).toHaveCount(0)
  await expect(page.getByRole("button", { name: "Add Studio" })).toBeVisible()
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

test("returns focus to the picker after changing an inherited workspace by keyboard", async ({
  page,
}) => {
  await openFolders(page, "removal")
  const picker = workspace(page, "Brand")
  await expect(picker).toHaveAccessibleName("Workspace for Brand, Studio Team")
  await picker.focus()
  await page.keyboard.press("ArrowDown")
  const menu = page.getByRole("menu")
  await expect(menu.getByRole("menuitemradio", { name: "Studio Team" })).toBeFocused()
  await page.keyboard.press("Home")
  await expect(menu.getByRole("menuitemradio", { name: "Personal" })).toBeFocused()
  await page.keyboard.press("Enter")
  await expect(menu).toHaveCount(0)
  await expect(page.getByRole("dialog")).toHaveCount(0)
  await expect(picker).toHaveAccessibleName("Workspace for Brand, Personal")
  await expect(picker).toBeFocused()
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

test("aligns checked and unchecked workspace items and reveals only a pointer-opened menu", async ({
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
    const boxes = await Promise.all([
      personal.getByText("Personal", { exact: true }).boundingBox(),
      team.getByText("Studio Team", { exact: true }).boundingBox(),
    ])
    expect(boxes[0]?.x).toBeCloseTo(boxes[1]!.x, 1)
  }

  await trigger.click()
  await expect(menu).toHaveCSS("animation-name", "folder-sync-menu-reveal")
  await expect(menu).toHaveCSS("animation-duration", "0.12s")
  await expect(team).toHaveAttribute("aria-checked", "true")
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
    const picker = await addFolder(page).evaluate((button) => {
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
    await expect(page.getByText("No folders added yet")).toBeVisible()
    const suggested = page.getByRole("heading", { name: "Suggested" })
    await expect(suggested).toBeVisible()
    await expect(suggested).toHaveCSS("font-size", "15px")
    await capture(page, testInfo, `${theme}-empty`)

    await openFolders(page, "removal", theme)
    await workspace(page, "Projects").click()
    await page.getByRole("menuitemradio", { name: "Studio Team" }).hover()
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

import { expect, test } from "@playwright/test"

for (const theme of ["light", "dark"] as const) {
  test(`real Settings unifies local and Cloud folders in ${theme}`, async ({
    page,
  }, testInfo) => {
    await page.setViewportSize({ width: 1200, height: 860 })
    await page.emulateMedia({ colorScheme: theme, reducedMotion: "reduce" })
    await page.goto(`/tests/visual/?surface=settings&theme=${theme}&unifiedSettings=1`)
    await expect(page.getByRole("heading", { name: "General", exact: true })).toBeVisible({
      timeout: 15_000,
    })
    await page.getByRole("tab", { name: "Sessions", exact: true }).click()

    const sessionFolders = page.getByRole("group", { name: "Session folders" })
    await expect(sessionFolders.getByText("antiburn", { exact: true })).toBeVisible()
    await expect(sessionFolders.getByText("research-notes", { exact: true })).toBeVisible()
    await expect(
      page.getByRole("switch", { name: "Upload sessions to Antiburn Cloud", exact: true }),
    ).toBeChecked()
    const destination = sessionFolders.getByRole("combobox", {
      name: /Sync destination for antiburn:/,
    })
    await expect(destination).toHaveValue("fixture-personal")
    await expect(destination.locator("option")).toHaveText([
      "Don't sync",
      "Personal",
      "Design Studio",
    ])
    await expect(
      sessionFolders.getByRole("switch", { name: "Scan antiburn locally" }),
    ).toBeChecked()
    await expect(
      sessionFolders.getByRole("switch", { name: "Scan research-notes locally" }),
    ).toBeChecked()
    await expect(page.getByRole("group", { name: "Cloud folders" })).toHaveCount(0)

    await page.screenshot({
      path: testInfo.outputPath(`settings-unified-${theme}.png`),
      animations: "disabled",
    })
  })
}

test("real Settings keeps its local folder list while Cloud discovery is loading", async ({
  page,
}, testInfo) => {
  await page.setViewportSize({ width: 1200, height: 860 })
  await page.emulateMedia({ colorScheme: "light", reducedMotion: "reduce" })
  await page.goto(
    "/tests/visual/?surface=settings&theme=light&unifiedSettings=1&unifiedProjectsLoading=1",
  )
  await expect(page.getByRole("heading", { name: "General", exact: true })).toBeVisible({
    timeout: 15_000,
  })
  await page.getByRole("tab", { name: "Sessions", exact: true }).click()

  const sessionFolders = page.getByRole("group", { name: "Session folders" })
  await expect(sessionFolders.getByText("research-notes", { exact: true })).toBeVisible()
  await expect(sessionFolders.getByText("antiburn", { exact: true })).toBeVisible()
  await expect(
    sessionFolders.getByRole("combobox", { name: /Sync destination for antiburn:/ }),
  ).toHaveCount(0)
  await expect(page.getByRole("group", { name: "Cloud folders" })).toHaveCount(0)
  await page.screenshot({
    path: testInfo.outputPath("settings-unified-loading-light.png"),
    animations: "disabled",
  })

  await page.evaluate(() => window.dispatchEvent(new Event("fixture:release-unified-projects")))
  await expect(
    sessionFolders.getByRole("combobox", { name: /Sync destination for antiburn:/ }),
  ).toHaveValue("fixture-personal")
})

test("unified Settings offers an explicit Personal choice with no other workspace", async ({
  page,
}, testInfo) => {
  await page.setViewportSize({ width: 900, height: 860 })
  await page.emulateMedia({ colorScheme: "light", reducedMotion: "reduce" })
  await page.goto(
    "/tests/visual/?surface=settings&theme=light&unifiedSettings=1&unifiedPersonalOnly=1",
  )
  await expect(page.getByRole("heading", { name: "General", exact: true })).toBeVisible()
  await page.getByRole("tab", { name: "Sessions", exact: true }).click()

  const section = page.getByRole("group", { name: "Session folders" })
  const destination = section.getByRole("combobox", { name: /Sync destination for antiburn:/ })
  await expect(destination).toHaveValue("fixture-personal")
  await expect(destination.getByRole("option")).toHaveCount(2)
  await expect(destination.locator("option").first()).toHaveText("Don't sync")
  await expect(destination.locator("option").nth(1)).toHaveText("Personal")
  await expect(section.getByText("antiburn", { exact: true })).toBeVisible()
  await expect(section.getByText("research-notes", { exact: true })).toBeVisible()
  await expect(page.getByRole("group", { name: "Cloud folders" })).toHaveCount(0)
  await page.screenshot({
    path: testInfo.outputPath("settings-unified-personal-only-light.png"),
    animations: "disabled",
  })
})

test("unified Settings truncates a long folder name and path", async ({ page }, testInfo) => {
  await page.setViewportSize({ width: 720, height: 860 })
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "reduce" })
  await page.goto(
    "/tests/visual/?surface=settings&theme=dark&unifiedSettings=1&unifiedLongNames=1",
  )
  await expect(page.getByRole("heading", { name: "General", exact: true })).toBeVisible()
  await page.getByRole("tab", { name: "Sessions", exact: true }).click()

  const section = page.getByRole("group", { name: "Session folders" })
  const row = section.getByRole("listitem").filter({ hasText: "Editorial notes" })
  const name = row.locator("strong")
  const path = row.locator('[title^="/Users/fixture/Projects/"]')
  await expect(name).toBeVisible()
  await expect(name).toHaveCSS("white-space", "nowrap")
  await expect(name).toHaveCSS("text-overflow", "ellipsis")
  expect(await name.evaluate((node) => node.scrollWidth > node.clientWidth)).toBe(true)
  await expect(path).toHaveCSS("white-space", "nowrap")
  await expect(path.locator(".sr-only")).toHaveText(/A long parent folder.*working group$/)
  const pathHead = path.locator(":scope > [aria-hidden]").first()
  await expect(pathHead).toHaveCSS("text-overflow", "ellipsis")
  expect(await pathHead.evaluate((node) => node.scrollWidth > node.clientWidth)).toBe(true)
  await expect(path.locator(":scope > [aria-hidden]").last()).toHaveText(/working group$/)
  await expect(row.getByRole("switch", { name: /^Scan Editorial notes/ })).toBeVisible()
  await expect(
    row.getByRole("combobox", { name: /^Sync destination for Editorial notes/ }),
  ).toHaveValue("fixture-personal")
  expect(await row.evaluate((node) => node.scrollWidth)).toBe(
    await row.evaluate((node) => node.clientWidth),
  )
  await row.scrollIntoViewIfNeeded()
  await page.screenshot({
    path: testInfo.outputPath("settings-wrapped-folder-dark.png"),
    animations: "disabled",
  })
})

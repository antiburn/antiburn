import { expect, test } from "@playwright/test"
import { clickDisclosureEdge } from "./folder-sync-actions"

for (const theme of ["light", "dark"] as const) {
  test(`Unavailable sign-in supports local completion in ${theme}`, async ({ page }) => {
    await page.goto(`/tests/visual/?surface=cloud&cloud=marketing&theme=${theme}`)
    await expect(page.getByRole("heading", { name: "Sign-in is unavailable" })).toBeVisible()
    const learnMore = page.getByRole("button", { name: "Learn more" })
    await expect(learnMore).toBeEnabled()
    await expect(page.getByRole("button", { name: "Sign in with GitHub" })).toHaveCount(0)
    await page.getByRole("button", { name: "Done" }).click()
    await expect(page.locator("body")).toHaveAttribute("data-completed", "true")
  })
  test(`Settings places upload status below the switch at 200% in ${theme}`, async ({
    page,
  }) => {
    await page.setViewportSize({ width: 680, height: 620 })
    await page.emulateMedia({ colorScheme: theme, reducedMotion: "reduce" })
    await page.goto(
      `/tests/visual/?surface=settings&onboardingCloud=enabled&cloudSettings=ready&theme=${theme}&scale=200`,
    )
    await page.getByRole("button", { name: "Open Settings navigation" }).click()
    await page.getByRole("tab", { name: "Sessions", exact: true }).click()
    await expect(page.getByText("Signed in as alex")).toBeVisible()
    await expect(page.getByText("2 workspaces")).toBeVisible()
    const upload = page.locator('[data-settings-control="cloudUpload"]')
    const folders = page.locator('[data-settings-control="cloudFolders"]')
    await expect(upload.getByRole("switch")).toBeChecked()
    const sync = upload.getByRole("button", { name: "Syncing.." })
    const status = upload.getByTitle(
      "42 sessions uploaded · 3 left · 2 uploading · 8 MB remaining",
    )
    await expect(sync).toBeDisabled()
    await expect(status).toBeVisible()
    await expect(folders.getByRole("heading", { name: "Folders to sync" })).toBeVisible()
    await expect(folders.getByText("Choose folders to sync.")).toBeVisible()
    await expect(folders.getByRole("button", { name: "Add folder" })).toBeEnabled()
    await expect(folders.getByText(/Only supported Codex logs/)).toHaveCount(0)
    const [toggleBounds, syncBounds, statusBounds] = await Promise.all([
      upload.getByRole("switch").boundingBox(),
      sync.boundingBox(),
      status.boundingBox(),
    ])
    expect(syncBounds!.y).toBeGreaterThanOrEqual(toggleBounds!.y + toggleBounds!.height)
    expect(syncBounds!.x + syncBounds!.width).toBeCloseTo(toggleBounds!.x + toggleBounds!.width)
    expect(statusBounds!.x + statusBounds!.width).toBeLessThanOrEqual(syncBounds!.x)
    expect(await upload.evaluate((row) => row.scrollWidth <= row.clientWidth)).toBe(true)
  })
}

test("a skipped session leaves Sync now available after a manual check", async ({ page }) => {
  await page.goto(
    "/tests/visual/?surface=settings&onboardingCloud=enabled&cloudSettings=ready&sync=skipped",
  )
  await page.getByRole("tab", { name: "Sessions", exact: true }).click()
  const upload = page.locator('[data-settings-control="cloudUpload"]')
  await expect(
    upload.getByTitle("Some sessions could not be checked · 42 sessions uploaded"),
  ).toBeVisible()
  const sync = upload.getByRole("button", { name: "Sync now" })
  await sync.click()
  await expect(page.locator("body")).toHaveAttribute("data-sync-request", "1")
  await expect(upload.getByRole("status")).toHaveText("Some sessions could not be checked")
  await expect(sync).toBeEnabled()
  await sync.click()
  await expect(page.locator("body")).toHaveAttribute("data-sync-request", "2")
  await expect(upload).not.toContainText(/missing details|more sessions|up to date/i)
})

test("shows only the primary checkout with a worktree count in narrow Settings", async ({
  page,
}) => {
  await page.setViewportSize({ width: 410, height: 720 })
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "reduce" })
  await page.goto(
    "/tests/visual/?surface=settings&onboardingCloud=enabled&cloudSettings=ready&theme=dark&scale=200&state=long",
  )
  await page.getByRole("button", { name: "Open Settings navigation" }).click()
  await page.getByRole("tab", { name: "Sessions", exact: true }).click()
  const toggle = page.getByRole("switch", { name: "Upload sessions" })
  const sync = page.getByRole("button", { name: "Syncing.." })
  const statusText =
    "42 sessions uploaded · at least 12,345 left · 2 uploading · at least 8 MB remaining"
  const status = page.getByTitle(statusText)
  await expect(sync).toBeDisabled()
  await expect(status).toHaveCSS("white-space", "nowrap")
  await expect(status).toHaveAttribute("title", statusText)
  expect(await status.evaluate((line) => line.scrollWidth > line.clientWidth)).toBe(true)
  await toggle.focus()
  await page.keyboard.press("Tab")
  await expect(status).toBeFocused()
  await expect(page.getByRole("tooltip")).toHaveText(statusText)
  await page.keyboard.press("Escape")
  const [toggleBounds, syncBounds] = await Promise.all([
    toggle.boundingBox(),
    sync.boundingBox(),
  ])
  expect(syncBounds!.x + syncBounds!.width).toBeCloseTo(toggleBounds!.x + toggleBounds!.width)
  const disclosure = page.getByRole("button", { name: "Subfolders of Client projects" })
  await clickDisclosureEdge(disclosure)
  const primary = page.getByRole("group", { name: /^Brand,/ })
  await expect(primary.getByText("1 worktree", { exact: true })).toBeVisible()
  await expect(primary.getByRole("button", { name: /worktree/i })).toHaveCount(0)
  await expect(page.getByRole("button", { name: "Remove Brand hotfix" })).toHaveCount(0)
  await expect(primary.getByText("Brand", { exact: true })).toBeVisible()
  await expect(
    primary.getByRole("button", { name: "Workspace for Brand, Personal" }),
  ).toBeVisible()
  await expect(primary.getByRole("button", { name: "Remove Brand", exact: true })).toBeVisible()
  expect(
    await primary.evaluate((row) => {
      const identity = row.querySelector(".folder-sync-identity")!.getBoundingClientRect()
      const controls = row.querySelector(".folder-sync-actions")!.getBoundingClientRect()
      return (
        identity.width > 0 &&
        identity.bottom <= controls.top &&
        row.scrollWidth <= row.clientWidth
      )
    }),
  ).toBe(true)
})

test("Cloud Dev walkthrough signs in and saves folders with the editor", async ({ page }) => {
  await page.goto("/tests/visual/?surface=cloud&cloud=walkthrough")
  await page.getByRole("button", { name: "Sign in with GitHub" }).click()
  await expect(page.getByRole("button", { name: "Cancel sign-in" })).toBeVisible()
  await expect(
    page.getByRole("heading", { name: "You’re signed in to Antiburn" }),
  ).toBeFocused()
  await expect(page.getByRole("button", { name: "Continue locally" })).toHaveCount(0)
  await page.getByRole("button", { name: "Continue to folders" }).press("Enter")
  await expect(page.getByRole("heading", { name: "Folders to sync to antiburn" })).toBeFocused()
  await page.getByRole("button", { name: "Add Studio", exact: true }).click()
  await page.getByRole("button", { name: "Start syncing" }).click()
  await expect(
    page.getByRole("heading", { name: "Your folder choices are saved" }),
  ).toBeVisible()
  await page.getByRole("button", { name: "Done" }).click()
  await expect(page.locator("body")).toHaveAttribute("data-completed", "true")
})

test("Cloud completion keeps Done available at a larger scale with reduced motion", async ({
  page,
}) => {
  await page.setViewportSize({ width: 860, height: 620 })
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "reduce" })
  await page.goto("/tests/visual/?surface=cloud&cloud=complete-ready&theme=dark&scale=125")
  await expect(page.getByRole("button", { name: "Done" })).toBeInViewport()
  await expect(page.getByText("CLI installed", { exact: true })).toBeVisible()
  await expect(page.locator(".cloud-ready-questions li")).toHaveCount(2)
  await expect(page.locator(".cloud-ready-questions li").first()).toHaveCSS(
    "animation-name",
    "none",
  )
})

test("Cloud completion pauses the prompt animation while the window is hidden", async ({
  page,
}) => {
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "no-preference" })
  await page.goto("/tests/visual/?surface=cloud&cloud=complete-ready&theme=dark")
  const prompt = page.locator(".cloud-prompt-character").first()
  await expect(prompt).toHaveCSS("animation-play-state", "running")
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, value: true })
    document.dispatchEvent(new Event("visibilitychange"))
  })
  await expect(prompt).toHaveCSS("animation-play-state", "paused")
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, value: false })
    document.dispatchEvent(new Event("visibilitychange"))
  })
  await expect(prompt).toHaveCSS("animation-play-state", "running")
})

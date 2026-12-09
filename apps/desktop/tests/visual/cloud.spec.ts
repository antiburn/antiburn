import { expect, test } from "@playwright/test"

for (const theme of ["light", "dark"] as const) {
  test(`Cloud waitlist supports local completion in ${theme}`, async ({ page }) => {
    await page.goto(`/tests/visual/?surface=cloud&cloud=marketing&theme=${theme}`)
    await expect(
      page.getByRole("heading", { name: "Session sync is coming soon" }),
    ).toBeVisible()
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
    await expect(upload.getByRole("button", { name: "Sync now" })).toBeVisible()
    await expect(
      upload.getByText("Uploading · 2 uploads for 1 session · 8 MB left"),
    ).toBeVisible()
    await expect(folders.getByRole("heading", { name: "Cloud folders" })).toBeVisible()
    await expect(folders.getByText("Choose folders to sync.")).toBeVisible()
    await expect(folders.getByRole("button", { name: "Add folder" })).toBeEnabled()
    expect(
      await upload.evaluate((row) => {
        const control = row.querySelector('[role="switch"]')!.getBoundingClientRect()
        const action = row.querySelector(".ui-push-button")!.getBoundingClientRect()
        return control.bottom <= action.top && row.scrollWidth <= row.clientWidth
      }),
    ).toBe(true)
  })
}

test("Cloud Dev walkthrough signs in and saves folders with the editor", async ({ page }) => {
  await page.goto("/tests/visual/?surface=cloud&cloud=walkthrough")
  await page.getByRole("button", { name: "Sign in with GitHub" }).click()
  await expect(page.getByRole("button", { name: "Cancel sign-in" })).toBeVisible()
  await expect(
    page.getByRole("heading", { name: "You’re signed in to antiburn" }),
  ).toBeFocused()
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

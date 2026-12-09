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

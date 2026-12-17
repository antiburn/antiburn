import { expect, test } from "@playwright/test"

for (const theme of ["light", "dark"] as const) {
  test(`sidebar summaries and Agents page in ${theme}`, async ({ page }, testInfo) => {
    await page.setViewportSize({ width: 1100, height: 800 })
    await page.emulateMedia({ reducedMotion: "reduce", colorScheme: theme })
    await page.goto(`/tests/visual/?surface=main&onboarding=complete&promoAge=0&theme=${theme}`)
    const nav = page.getByRole("tablist", { name: "Main sections" })
    await expect(nav.getByRole("tab")).toHaveText(["Sessions128", "Checks0 to fix"], {
      timeout: 30_000,
    })
    await expect(
      page.getByRole("button", { name: /^Codex at 44 percent\. Weekly limit/ }),
    ).toBeVisible()
    await page.getByRole("button", { name: "Search antiburn" }).click()
    const features = page.getByRole("group", { name: "Features" })
    await expect(features.getByRole("option")).toHaveText([
      "Agents",
      "Limits",
      "Checks",
      "Memories",
      "Sessions",
    ])
    await features.getByRole("option", { name: "Agents", exact: true }).click()
    await expect(page.getByRole("heading", { name: "Agents", exact: true })).toBeVisible()
    await expect(page.getByRole("button", { name: "Agent settings" })).toBeVisible()
    await page.screenshot({ path: testInfo.outputPath("agents.png") })
    const link = page.getByRole("button", { name: "View Codex sessions" })
    await expect(link).toBeVisible()
    await link.click()
    await expect(nav.getByRole("tab", { name: "Sessions", exact: true })).toHaveAttribute(
      "aria-selected",
      "true",
    )
  })
}

test("onboarding Back restores the Sessions demo after Limits", async ({ page }, testInfo) => {
  await page.setViewportSize({ width: 1100, height: 800 })
  await page.emulateMedia({ reducedMotion: "no-preference" })
  await page.goto("/tests/visual/?surface=onboarding")
  const back = page.getByRole("button", { name: "Back", exact: true })
  const demo = page.frameLocator("iframe")
  const dashboard = demo
    .getByRole("region", { name: "Sessions", exact: true })
    .getByRole("button", { name: /Build the project dashboard/ })
  const limits = demo.getByRole("button", { name: "Expand usage limits" })
  const heading = page.getByRole("heading", { name: "Understand what each session uses" })
  await expect(
    page.getByRole("heading", { name: "Stop hitting your token limits" }),
  ).toBeVisible()
  await expect(back).toHaveCount(0)
  await page.getByRole("button", { name: "Get started" }).click()
  await expect(heading).toBeFocused()
  await expect(dashboard).toBeVisible()
  await page.getByRole("button", { name: "Continue", exact: true }).click()
  await expect(
    page.getByRole("heading", { name: "See your limits—and when they reset" }),
  ).toBeFocused()
  await expect(limits).toBeVisible()
  await expect(dashboard).toHaveCount(0)
  await page.screenshot({ path: testInfo.outputPath("limits-step.png") })
  await back.click()
  await expect(heading).toBeFocused()
  await expect(dashboard).toBeVisible()
  await expect(limits).toHaveCount(0)
})

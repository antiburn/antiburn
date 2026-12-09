import { expect, test } from "@playwright/test"

for (const theme of ["light", "dark"]) {
  test(`Cloud pills preserve the title edge in ${theme} mode`, async ({ page }, testInfo) => {
    await page.clock.setFixedTime(new Date("2026-09-15T00:01:00Z"))
    await page.setViewportSize({ width: 1280, height: 535 })
    await page.goto(
      `/tests/visual/?surface=main&onboarding=complete&promoSession=current&cloudRows&theme=${theme}`,
    )
    await page.getByRole("tab", { name: "Sessions", exact: true }).click()
    const collection = page.locator(".main-window-collection").filter({
      has: page.getByRole("heading", { name: "Sessions", exact: true }),
    })
    await expect(collection).toBeVisible()
    expect((await collection.boundingBox())?.width).toBe(340)
    const row = (text: string) => collection.locator(".session-card").filter({ hasText: text })
    const badge = "[data-session-sync-badge]"
    const fork = row("[#952]")
    const unpriced = row("Read these guides")
    const failed = row("Fix session refresh")
    const uploading = row("UI sizing and spacing")
    await expect(uploading).toHaveAccessibleDescription("Uploading to Antiburn Cloud")
    const costPill = fork.getByLabel(/Estimated cost \$22\.99/)
    await expect(costPill).toBeVisible()
    if (theme === "light") {
      await expect(fork.locator(badge)).toHaveCSS(
        "background-color",
        "rgba(255, 255, 255, 0.45)",
      )
    }
    await expect(unpriced.locator(badge)).toBeVisible()
    await expect(failed.getByLabel(/session burn checks?.*1 failed/i)).toBeVisible()
    await expect(failed.locator(badge)).toBeVisible()
    await expect(row("Verify keyboard focus").locator(badge)).toHaveCount(0)
    const forkMark = fork.getByLabel("1 direct fork")
    expect((await forkMark.boundingBox())!.x).toBeLessThan(
      (await fork.locator(badge).boundingBox())!.x,
    )
    const title = unpriced.getByText(/^Read these guides/)
    expect(
      await title.evaluate(
        (element) =>
          element.scrollWidth > element.clientWidth ||
          (!!element.parentElement && element.scrollWidth > element.parentElement.clientWidth),
      ),
    ).toBe(true)
    const before = await uploading.locator(badge).boundingBox()
    await testInfo.attach(`session-cloud-sync-${theme}`, {
      body: await collection.screenshot(),
      contentType: "image/png",
    })
    await page.evaluate(() => {
      document.body.dataset.fixtureUpload = "accepted"
      window.__ANTIBURN_VISUAL_EMIT__?.("cloud:session-sync-changed", null)
    })
    await expect(uploading).toHaveAccessibleDescription("A copy was synced to Antiburn Cloud")
    expect(await uploading.locator(badge).boundingBox()).toEqual(before)
    expect(before?.height).toBe((await costPill.boundingBox())?.height)
    const pillShape = (element: Element) => {
      const style = getComputedStyle(element)
      return [style.paddingInlineStart, style.paddingBlockStart, style.borderRadius]
    }
    expect(await uploading.locator(badge).evaluate(pillShape)).toEqual(
      await costPill.evaluate(pillShape),
    )
    await uploading.focus()
    await page.keyboard.press("ArrowDown")
    await expect(fork).toBeFocused()
    await expect(
      page.getByRole("tooltip").filter({ hasText: "A copy was synced to Antiburn Cloud" }),
    ).toBeVisible()
    await forkMark.hover()
    await expect(page.getByRole("tooltip").filter({ hasText: "1 direct fork" })).toBeVisible()
    await collection.getByRole("button", { name: "Filters" }).click()
    await page.getByRole("menuitemradio", { name: /^Synced, 4 matching/ }).click()
    await expect(page.getByRole("menu")).toBeVisible()
    await page.keyboard.press("Escape")
    await expect(row("Verify keyboard focus")).toHaveCount(0)
    await collection.getByRole("button", { name: "Remove Synced filter" }).click()
    await expect(row("Verify keyboard focus")).toBeVisible()
  })
}

test("Team access loss removes a retained offline badge and Synced membership", async ({
  page,
}) => {
  await page.clock.setFixedTime(new Date("2026-09-15T00:01:00Z"))
  await page.goto("/tests/visual/?surface=main&onboarding=complete&cloudRows")
  await page.getByRole("tab", { name: "Sessions", exact: true }).click()
  const collection = page.locator(".main-window-collection").filter({
    has: page.getByRole("heading", { name: "Sessions", exact: true }),
  })
  const fork = collection.locator(".session-card").filter({ hasText: "[#952]" })
  const badge = fork.locator("[data-session-sync-badge]")
  const filters = collection.getByRole("button", { name: "Filters" })
  await expect(badge).toBeVisible()
  await filters.click()
  await page.getByRole("menuitemradio", { name: /^Synced, 3 matching/ }).click()
  await page.keyboard.press("Escape")
  await page.evaluate(() => {
    window.__ANTIBURN_VISUAL_EMIT__?.("cloud:changed", {
      authEnabled: true,
      syncEnabled: false,
      status: "offline",
      identity: null,
      draft: { screen: "handoff", folders: [] },
      sessionReceiptScope: { key: "fixture-grant", expiresAt: 2_000_000_000, live: false },
    })
  })
  await expect(collection.getByRole("button", { name: "Remove Synced filter" })).toBeVisible()
  await expect(badge).toBeVisible()
  await expect(fork).toHaveAccessibleDescription("A copy was synced to Antiburn Cloud")

  await page.evaluate(() => {
    document.body.dataset.fixtureTeamAccess = "lost"
    window.__ANTIBURN_VISUAL_EMIT__?.("cloud:changed", {
      authEnabled: true,
      syncEnabled: true,
      status: "signed_in",
      identity: { id: "fixture-account", login: "fixture" },
      draft: { screen: "folders", folders: [] },
      sessionReceiptScope: { key: "fixture-grant", expiresAt: 2_000_000_000, live: true },
    })
    window.__ANTIBURN_VISUAL_EMIT__?.("cloud:session-sync-changed", null)
  })
  await expect(fork).toHaveCount(0)
  await filters.click()
  await expect(page.getByRole("menuitemradio", { name: /^Synced, 2 matching/ })).toBeVisible()
  await page.getByRole("menuitemradio", { name: /^All sessions,/ }).click()
  await page.keyboard.press("Escape")
  await expect(fork).toBeVisible()
  await expect(badge).toHaveCount(0)
})

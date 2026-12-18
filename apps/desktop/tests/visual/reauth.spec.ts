import { expect, test, type Page, type TestInfo } from "@playwright/test"
import type { CloudStatus } from "../../src/lib/cloud"

async function account(page: Page, status: CloudStatus) {
  await page.evaluate(
    (status) =>
      window.__ANTIBURN_VISUAL_EMIT__?.("cloud:changed", {
        authEnabled: true,
        status,
        reconnecting: status === "offline",
        identity:
          status === "signed_in" ? { id: "fixture-cloud-account", login: "alex" } : null,
        ...(status === "signed_in"
          ? {
              destination: { id: "personal", name: "Personal", kind: "personal" },
              grantId: "fixture-cloud-grant",
              grantExpiresAt: 10_000,
            }
          : {}),
        draft: { screen: "handoff" },
      }),
    status,
  )
}

function sidebarSteps(page: Page) {
  return page.evaluate(() => window.__ANTIBURN_SIDEBAR_STEPS__ ?? [])
}

async function resumeAuth(page: Page) {
  await page.waitForFunction(() => !!window.__ANTIBURN_VISUAL_RESUME_AUTH__)
  await page.evaluate(() => window.__ANTIBURN_VISUAL_RESUME_AUTH__?.())
}

async function capture(page: Page, info: TestInfo, name: string) {
  await page.screenshot({ path: info.outputPath(name + ".png"), animations: "disabled" })
}

test("Cloud Dev exercises the sidebar without desktop account actions", async ({
  page,
}, info) => {
  await page.setViewportSize({ width: 860, height: 620 })
  await page.goto("/tests/visual/?surface=cloud&cloud=sidebar-sign-in&theme=light")
  const sidebar = page.locator(".main-window-sidebar")
  const action = sidebar.getByRole("button", { name: "Sign in with GitHub" })
  const waiting = sidebar.getByRole("button", { name: "Cancel sign-in" })
  const success = sidebar.getByText("Signed in", { exact: true })
  const step = page
    .getByRole("list", { name: "Sign-in progress" })
    .locator('[aria-current="step"]')
  await expect(action).toBeVisible({ timeout: 20000 })
  await expect(page.getByRole("radiogroup", { name: "Preview appearance" })).toHaveCount(0)
  await expect(step).toHaveText("Ready")
  await capture(page, info, "simulator")
  await action.click()
  await expect(step).toHaveText("Opening")
  await expect(waiting).toBeVisible()
  await expect(step).toHaveText("Awaiting approval")
  await expect(page.getByRole("radio", { name: "Sign in required" })).toBeChecked()
  await capture(page, info, "simulator-waiting")
  await expect(sidebar.getByText("Checking…")).toBeVisible()
  await expect(step).toHaveText("Checking")
  await expect(success).toBeVisible()
  await expect(step).toHaveText("Signed in")
  await capture(page, info, "simulator-success")
  await expect(success).toHaveCount(0)
  await expect(step).toHaveText("Cleared")
  await page.getByRole("button", { name: "Reset" }).click()
  await expect(action).toBeVisible()
  expect(await sidebarSteps(page)).toEqual([])
  await page.goto("/tests/visual/?surface=cloud&cloud=sidebar-sign-in&theme=dark")
  await page.getByRole("radio", { name: "Success", exact: true }).check()
  await expect(success).toBeVisible()
  await sidebar.getByRole("button", { name: "Settings" }).click()
  await page.getByRole("button", { name: "Sign out", exact: true }).click()
  await expect(success).toHaveCount(0)
  await page.getByRole("radio", { name: "Wait for approval" }).check()
  await expect(waiting).toBeVisible()
  await waiting.click()
  await expect(step).toHaveText("Cancelling")
  await expect(action).toBeVisible()
  await expect(step).toHaveText("Cancelled")
  await page.getByRole("radio", { name: "Rejected" }).check()
  await expect(action).toHaveCount(0)
  await expect(
    page.getByText("Antiburn could not verify this connection.", { exact: false }),
  ).toBeVisible()
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark")
  await expect(step).toHaveText("Rejected")
  await capture(page, info, "simulator-rejected")
  await page.getByRole("radio", { name: "Browser failure" }).check()
  const failure = page.getByText("Your browser could not open. Try again.")
  await expect(failure).toBeVisible()
  await capture(page, info, "simulator-recovery")
  await page.getByRole("button", { name: "Test from start" }).click()
  await expect(failure).toHaveCount(0)
  await expect(step).toHaveText("Ready")
  await action.click()
  await expect(step).toHaveText("Opening")
  await expect(failure).toBeVisible()
  await expect(step).toHaveText("Browser failure")
  await page.getByRole("radio", { name: "Signed out", exact: true }).check()
  await expect(page.getByText("Not signed in", { exact: true })).toBeVisible()
  await expect(step).toHaveText("Signed out")
  await expect(action).toHaveCount(0)
  await page.getByRole("radio", { name: "Automatic reconnect" }).check()
  await expect(page.getByText("Reconnecting to Antiburn")).toBeVisible()
  await expect(action).toHaveCount(0)
  await expect(step).toHaveText("Reconnecting")
  await expect(page.getByText("Signed in as example")).toBeVisible()
  await expect(step).toHaveText("Reconnected")
  await expect(success).toHaveCount(0)
  expect(await page.evaluate(() => window.__ANTIBURN_VISUAL_SETTINGS_CALLS__ ?? [])).toEqual([])
  expect(await sidebarSteps(page)).toEqual([])
})

test("a closed navigation drawer does not count as a sign-in view", async ({ page }) => {
  await page.setViewportSize({ width: 650, height: 690 })
  await page.goto(
    "/tests/visual/?surface=main&promoSession=current&onboarding=complete&onboardingCloud=enabled&cloudSettings=reauth",
  )
  const signIn = page.locator("#main-sidebar button[aria-label='Sign in with GitHub']")
  await expect(signIn).toBeAttached()
  await expect(signIn).toBeHidden()
  await page.evaluate(
    () =>
      new Promise<void>((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
      ),
  )
  expect(await sidebarSteps(page)).toEqual([])
  await page.getByRole("button", { name: "Open Main navigation" }).click()
  await expect.poll(() => sidebarSteps(page)).toEqual(["prompt_viewed"])
  await page.getByRole("button", { name: "Close navigation" }).click()
  await page.getByRole("button", { name: "Open Main navigation" }).click()
  await expect(signIn).toBeVisible()
  expect(await sidebarSteps(page)).toEqual(["prompt_viewed"])
})

for (const theme of ["light", "dark"] as const) {
  test(`Settings shows sign-in attention only for reauthentication in ${theme}`, async ({
    page,
    browserName,
  }, info) => {
    await page.emulateMedia({ colorScheme: theme })
    await page.setViewportSize({ width: 1040, height: 690 })
    const url = `/tests/visual/?surface=main&promoSession=current&onboarding=complete&onboardingCloud=enabled&cloudSettings=reauth&holdAuth&theme=${theme}`
    await page.goto(url)
    const button = page.getByRole("button", { name: "Sign in with GitHub" })
    const normal = page.getByRole("button", { name: "Settings", exact: true })
    const cancel = page.getByRole("button", { name: "Cancel sign-in" })
    const tip = page.getByRole("tooltip", { name: "Sign in with GitHub to resume uploads." })
    await expect(button).toBeVisible({ timeout: 20_000 })
    await expect.poll(() => sidebarSteps(page)).toEqual(["prompt_viewed"])
    await page.evaluate(() => document.fonts.ready)
    const bounds = await normal.boundingBox()
    expect(bounds?.height).toBe(28)
    for (const action of [button, normal]) {
      expect(
        await action.evaluate((node) => {
          const box = node.getBoundingClientRect()
          return [-19, 19].every(
            (dy) =>
              document
                .elementFromPoint(box.x + box.width / 2, box.y + box.height / 2 + dy)
                ?.closest("button") === node,
          )
        }),
      ).toBe(true)
    }
    await capture(page, info, "03-required")
    await normal.hover()
    await capture(page, info, "16-settings")
    await normal.click()
    const lastSettingsCall = () =>
      page.evaluate(() => window.__ANTIBURN_VISUAL_SETTINGS_CALLS__?.at(-1))
    await expect
      .poll(lastSettingsCall)
      .toMatchObject({ command: "open_settings_window", args: { pane: null } })
    await button.hover()
    await expect(tip).toBeVisible()
    const surface = page.locator(".ui-tooltip", {
      hasText: "Sign in with GitHub to resume uploads.",
    })
    await expect(surface).toHaveCSS("padding-top", "6px")
    const sidebar = await page.locator("#main-sidebar").boundingBox()
    const tooltip = await surface.boundingBox()
    expect(Math.abs(tooltip!.x - sidebar!.x - sidebar!.width - 8)).toBeLessThanOrEqual(1)
    await capture(page, info, "04-hover")
    await page.mouse.down()
    await capture(page, info, "17-pressed")
    await page.mouse.up()
    await expect(page.getByRole("button", { name: "Opening…" })).toBeDisabled()
    await capture(page, info, "20-opening")
    await resumeAuth(page)
    await expect(cancel).toBeVisible()
    await expect(tip).toHaveCount(0)
    await page.mouse.move(0, 0)
    await capture(page, info, "18-cancel")
    await cancel.click()
    await expect(page.getByRole("button", { name: "Cancelling…" })).toBeDisabled()
    await capture(page, info, "21-cancelling")
    await resumeAuth(page)
    await expect(button).toBeVisible()
    await page.mouse.move(0, 0)
    await normal.focus()
    const tab = browserName === "webkit" && process.platform === "darwin" ? "Alt+Tab" : "Tab"
    await page.keyboard.press(tab)
    await expect(button).toBeFocused()
    await expect(tip).toBeVisible()
    await capture(page, info, "05-focus")
    await page.keyboard.down("Enter")
    await resumeAuth(page)
    await expect(cancel).toBeFocused()
    await page.keyboard.down("Enter")
    await page.keyboard.up("Enter")
    await expect(cancel).toBeFocused()
    await account(page, "returned")
    const checking = page.getByRole("button", { name: "Checking…" })
    await expect(checking).toBeDisabled()
    await capture(page, info, "19-checking")
    await account(page, "signed_in")
    await expect(button).toHaveCount(0)
    await expect(checking).toHaveCount(0)
    await expect(normal).toBeFocused()
    const confirmation = page.getByRole("status").filter({ hasText: "Signed in" })
    await expect(confirmation).toBeVisible()
    await normal.blur()
    await capture(page, info, "22-confirmed")
    await expect(confirmation).toHaveCount(0)
    const restored = await normal.boundingBox()
    expect(restored).toMatchObject({ x: bounds!.x, y: bounds!.y, height: bounds!.height })
    await capture(page, info, "14-restored")
    await expect.poll(lastSettingsCall).toMatchObject({ args: { pane: null } })
    await account(page, "reauth_required")
    await button.click()
    await resumeAuth(page)
    await expect(cancel).toBeVisible()
    await page.mouse.move(0, 0)
    await account(page, "browser_failed")
    await expect.poll(lastSettingsCall).toMatchObject({
      command: "open_settings_window",
      args: { pane: "sessions#cloudUpload" },
    })
    expect(await sidebarSteps(page)).toEqual([
      "prompt_viewed",
      "sign_in",
      "cancel",
      "cancelled",
      "sign_in",
      "success",
      "prompt_viewed",
      "sign_in",
      "failure",
      "open_recovery",
    ])
    for (const [status, name] of [
      ["signed_out", "02-signed-out"],
      ["offline", "07-offline"],
      ["signed_in", "01-signed-in"],
    ] as const) {
      await account(page, status)
      await expect(normal).toBeVisible()
      await expect(button).toHaveCount(0)
      await expect(cancel).toHaveCount(0)
      await expect(confirmation).toHaveCount(0)
      await capture(page, info, name)
    }
    await account(page, "reauth_required")
    await expect(button).toBeVisible()
    await page.setViewportSize({ width: 650, height: 690 })
    await page.getByRole("button", { name: "Open Main navigation" }).click()
    await expect(button).toBeVisible()
    await button.hover()
    await expect(page.getByRole("dialog").getByRole("tooltip")).toBeVisible()
    await capture(page, info, "06-drawer")
  })

  test.describe("Double scale", () => {
    test.use({
      viewport: { width: 750, height: 600 },
      deviceScaleFactor: 2,
      colorScheme: theme,
      reducedMotion: "reduce",
    })
    test(`Sign-in fits at 200% with reduced transparency in ${theme}`, async ({
      page,
    }, info) => {
      const button = page.getByRole("button", { name: "Sign in with GitHub" })
      const cdp = await page.context().newCDPSession(page)
      await cdp.send("Emulation.setEmulatedMedia", {
        features: [
          { name: "prefers-reduced-transparency", value: "reduce" },
          { name: "prefers-reduced-motion", value: "reduce" },
        ],
      })
      await page.goto(
        `/tests/visual/?surface=main&promoSession=current&onboarding=complete&onboardingCloud=enabled&cloudSettings=reauth&theme=${theme}&scale=200`,
      )
      await expect(page.locator("html")).toHaveCSS("--interface-scale", "2")
      expect(
        await page.evaluate(
          () => window.matchMedia("(prefers-reduced-transparency: reduce)").matches,
        ),
      ).toBe(true)
      await expect(button).toBeVisible()
      expect(await button.evaluate((node) => node.scrollWidth <= node.clientWidth)).toBe(true)
      await capture(page, info, "15-scale")
    })
  })

  test(`Session uploads focuses GitHub recovery in ${theme}`, async ({ page }, info) => {
    await page.setViewportSize({ width: 960, height: 710 })
    await page.emulateMedia({ colorScheme: theme })
    await page.goto(
      `/tests/visual/?surface=settings&onboardingCloud=enabled&cloudSettings=reauth&theme=${theme}`,
    )
    await page.getByRole("tab", { name: "Sessions", exact: true }).click()
    const signIn = page.getByRole("button", { name: "Sign in with GitHub" })
    await expect(page.getByText("Sign in again to Antiburn")).toBeVisible()
    await page.mouse.move(0, 0)
    await page.evaluate(() => document.fonts.ready)
    await capture(page, info, "08-recovery")
    await page.getByRole("tab", { name: "General", exact: true }).click()
    await page.keyboard.press("Tab")
    await page.evaluate(() =>
      window.__ANTIBURN_VISUAL_EMIT__?.("settings:pane", "sessions#cloudUpload"),
    )
    await expect(signIn).toBeFocused()
    await capture(page, info, "09-target")
    await signIn.click()
    await expect(page.getByRole("button", { name: "Cancel sign-in" })).toBeVisible()
    await capture(page, info, "10-waiting")
    await account(page, "browser_failed")
    await expect(page.getByText("Your browser could not open. Try again.")).toBeVisible()
    await capture(page, info, "11-browser")
    await account(page, "offline")
    await expect(page.getByText("Reconnecting to Antiburn")).toBeVisible()
    await expect(signIn).toHaveCount(0)
    await capture(page, info, "12-reconnecting")
    await account(page, "signed_in")
    await expect(page.getByText("Signed in as alex")).toBeVisible()
    await expect(page.getByText("2 workspaces")).toBeVisible()
    await capture(page, info, "13-reconnected")
  })
}

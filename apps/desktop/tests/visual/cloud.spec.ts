import { fileURLToPath } from "node:url"
import { expect, test, type Page } from "@playwright/test"

async function openCloud(page: Page, state: string, theme = "light", scale = 100) {
  await page.setViewportSize({ width: 860, height: 620 })
  await page.emulateMedia({ colorScheme: theme as "light" | "dark", reducedMotion: "reduce" })
  await page.goto(`/tests/visual/?surface=cloud&cloud=${state}&theme=${theme}&scale=${scale}`)
  await expect(page.getByRole("main", { name: "Antiburn sync setup" })).toBeVisible({
    timeout: 15_000,
  })
  await expect(page.getByText("Checking sign-in availability…")).toHaveCount(0)
  await expect(page.locator(".cloud-shell")).toHaveCSS(
    "display",
    (await page.locator(".cloud-screen-folders").count()) ? "flex" : "grid",
  )
  await expect(page.locator(".cloud-footer")).toHaveCSS("display", "flex")
}

async function capture(page: Page, name: string) {
  await page.screenshot({
    path: fileURLToPath(
      new URL(
        `../../../../.agent-artifacts/reviews/desktop-cloud-simplified/${name}.png`,
        import.meta.url,
      ),
    ),
  })
}

for (const theme of ["light", "dark"] as const) {
  test(`Cloud handoff and recovery states stay truthful in ${theme}`, async ({ page }) => {
    const external: string[] = []
    const errors: string[] = []
    page.on("request", (request) => {
      const url = new URL(request.url())
      if (["https:", "http:"].includes(url.protocol) && url.hostname !== "127.0.0.1")
        external.push(url.href)
    })
    page.on("pageerror", (error) => errors.push(error.message))
    await openCloud(page, "marketing", theme)
    await expect(page.getByRole("button", { name: "Learn more", exact: true })).toBeEnabled()
    await expect(page.getByRole("button", { name: /sign in with GitHub/i })).toHaveCount(0)
    await expect(page.getByRole("button", { name: "Learn more", exact: true })).toHaveClass(
      "onboarding-secondary",
    )
    await expect(page.getByRole("button", { name: "Done", exact: true })).toHaveClass(
      "onboarding-primary",
    )
    const footer = await page.locator(".cloud-footer").boundingBox()
    expect(footer?.y).toBeGreaterThan(500)
    await capture(page, `${theme}-marketing`)
    await page.getByRole("button", { name: "Learn more", exact: true }).click()
    await expect(page.getByRole("button", { name: "Learn more", exact: true })).toBeEnabled()
    await expect(page.getByRole("button", { name: "Cancel", exact: true })).toHaveCount(0)
    await expect(page.getByRole("status")).toBeEmpty()
    await page.getByRole("button", { name: "Learn more", exact: true }).click()
    await expect(page.getByRole("button", { name: "Done", exact: true })).toBeEnabled()
    await openCloud(page, "marketing_failed", theme)
    await expect(page.getByRole("status")).toContainText("browser could not open")
    await page.getByRole("button", { name: "Learn more", exact: true }).click()
    await expect(page.getByRole("status")).toBeEmpty()
    await expect(
      page.getByRole("heading", { name: "You’re signed in to antiburn" }),
    ).toHaveCount(0)
    for (const state of [
      "auth",
      "opening",
      "waiting",
      "returned",
      "expired",
      "browser_failed",
      "offline",
      "credential_failed",
    ]) {
      await openCloud(page, state, theme)
      await expect(
        page.getByRole("heading", { name: "You’re signed in to antiburn" }),
      ).toHaveCount(0)
      await expect(
        page.getByRole("button", { name: "Start syncing", exact: true }),
      ).toHaveCount(0)
      if (state === "auth")
        await expect(
          page.getByRole("button", { name: "Sign in with GitHub", exact: true }),
        ).toBeEnabled()
      if (state === "auth") {
        await page.getByRole("button", { name: "Sign in with GitHub", exact: true }).click()
        await expect(page.getByRole("status")).toContainText("Waiting for browser")
        await page.getByRole("button", { name: "Cancel sign-in", exact: true }).click()
        await expect(page.getByRole("status")).toContainText("cancelled")
      }
      if (state === "returned") {
        await expect(page.getByRole("status")).toContainText("Checking your sign-in")
        await expect(
          page.getByRole("button", { name: "Sign in with GitHub", exact: true }),
        ).toHaveCount(0)
        await expect(
          page.getByRole("button", { name: "Cancel sign-in", exact: true }),
        ).toHaveCount(0)
      }
      await capture(page, `${theme}-${state}`)
    }
    expect(errors).toEqual([])
    expect(external).toEqual([])
  })

  test(`verified identity and local folder choice in ${theme}`, async ({ page }) => {
    await openCloud(page, "identity", theme)
    await expect(
      page.getByRole("heading", { name: "You’re signed in to antiburn" }),
    ).toBeVisible()
    const primary = page.getByRole("button", { name: "Select folders to sync", exact: true })
    await expect(primary).toBeVisible()
    await expect(page.getByRole("button", { name: "Back", exact: true })).toBeVisible()
    await expect(page.getByText("Next, select which folders to sync")).toHaveCount(0)
    await expect(page.getByText("Uploads begin when you click Start syncing.")).toHaveCount(0)
    await expect(page.getByRole("region", { name: "Workspace invitations" })).toHaveCount(0)
    await expect(
      page.getByRole("button", { name: "Check for workspace invitations" }),
    ).toBeVisible()
    await expect(page.locator(".cloud-identity-icon img")).toBeVisible()
    expect((await primary.boundingBox())!.x + (await primary.boundingBox())!.width).toBeCloseTo(
      820,
      0,
    )
    await capture(page, `${theme}-identity`)
    await openCloud(page, "folders", theme)
    const destinations = page.getByRole("combobox", { name: /Sync destination for/ })
    await expect(destinations).toHaveCount(2)
    await expect(destinations.first()).toHaveValue("")
    await expect(destinations.last()).toHaveValue("")
    await expect(page.locator(".cloud-folder-count").first()).toContainText("128 sessions")
    const start = page.getByRole("button", { name: "Start syncing", exact: true })
    await expect(start).toBeDisabled()
    await destinations.first().selectOption({ label: "Personal" })
    await expect(start).toBeEnabled()
    await destinations.first().selectOption({ label: "Don't sync" })
    await expect(start).toBeDisabled()
    await expect(page.getByRole("button", { name: "Not now", exact: true })).toHaveCount(0)
    await capture(page, `${theme}-folders`)
    await openCloud(page, "complete", theme)
    await expect(page.getByText("Sync not started", { exact: true })).toBeVisible()
    await expect(
      page.getByRole("heading", { name: "Continue using Antiburn locally", exact: true }),
    ).toBeVisible()
    await expect(page.getByText("Agent integration ready", { exact: true })).toHaveCount(0)
    await capture(page, `${theme}-no-sync`)
    await page.getByRole("button", { name: "Done", exact: true }).click()
    await expect(page.locator("body")).toHaveAttribute("data-completed", "true")
    await openCloud(page, "empty", theme)
    await expect(page.getByText("No folders available to sync", { exact: true })).toBeVisible()
    await expect(
      page.getByRole("button", { name: "Start syncing", exact: true }),
    ).toBeDisabled()
    await capture(page, `${theme}-empty`)
  })

  test(`background sync never adds a blocking screen in ${theme}`, async ({ page }) => {
    for (const state of ["accepted", "partial", "syncing", "failed", "ambiguous"] as const) {
      await openCloud(page, state, theme)
      await expect(page.getByRole("checkbox")).toHaveCount(0)
      await page.getByRole("combobox").first().selectOption({ label: "Personal" })
      await page.getByRole("button", { name: "Start syncing", exact: true }).click()
      await expect(page.locator(".cloud-screen-complete")).toBeVisible()
      await expect(page.getByRole("button", { name: "Check status", exact: true })).toHaveCount(
        0,
      )
      await expect(page.getByRole("button", { name: "Cancel sync", exact: true })).toHaveCount(
        0,
      )
      await expect(page.getByRole("progressbar")).toHaveCount(0)
      await expect(page.getByRole("button", { name: /Retry|Remove/ })).toHaveCount(0)
      await expect(page.getByText(/Ask from your coding agent/)).toHaveCount(0)
      await expect(page.getByRole("button", { name: "Done", exact: true })).toBeInViewport()
      await page.getByRole("button", { name: "Done", exact: true }).click()
      await expect(page.locator("body")).toHaveAttribute("data-completed", "true")
    }
  })
}

test("Cloud keyboard navigation and reduced-motion completion remain usable at larger scale", async ({
  page,
}) => {
  await openCloud(page, "marketing", "dark", 125)
  await page.keyboard.press("Tab")
  await expect(page.getByRole("button", { name: "Learn more", exact: true })).toBeFocused()
  await page.keyboard.press("Enter")
  await expect(page.getByRole("button", { name: "Learn more", exact: true })).toBeEnabled()
  await expect(page.getByRole("button", { name: "Cancel", exact: true })).toHaveCount(0)
  await openCloud(page, "complete", "dark", 125)
  await expect(page.getByRole("button", { name: "Done", exact: true })).toBeInViewport()
  await expect(page.getByText("Sync not started", { exact: true })).toBeVisible()
  await expect(page.getByText("Setting up local tools", { exact: true })).toBeVisible()
  await expect(page.locator(".cloud-ready-questions li")).toHaveCount(2)
  await expect(page.locator(".cloud-ready-questions li").first()).toHaveCSS(
    "animation-name",
    "none",
  )
  await capture(page, "dark-complete-scale125")
})

test("Cloud prompt animation pauses while hidden and resumes without layout shifts", async ({
  page,
}) => {
  await page.setViewportSize({ width: 860, height: 620 })
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "no-preference" })
  await page.goto("/tests/visual/?surface=cloud&cloud=complete&theme=dark")
  const cards = page.locator(".cloud-ready-questions")
  await expect(cards).toBeVisible()
  const height = (await cards.boundingBox())?.height
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, value: true })
    document.dispatchEvent(new Event("visibilitychange"))
  })
  const first = page.locator(".cloud-prompt-character").first()
  await expect(first).toHaveCSS("animation-play-state", "paused")
  const pausedAt = await first.evaluate(async (element) => {
    const animation = element.getAnimations()[0]
    await animation?.ready
    return Number(animation?.currentTime)
  })
  await page.waitForTimeout(120)
  const stillAt = await first.evaluate((element) =>
    Number(element.getAnimations()[0]?.currentTime),
  )
  expect(Math.abs(stillAt - pausedAt)).toBeLessThan(2)
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, value: false })
    document.dispatchEvent(new Event("visibilitychange"))
  })
  await expect(first).toHaveCSS("animation-play-state", "running")
  await expect(page.locator(".cloud-prompt-character").last()).toHaveCSS("opacity", "1", {
    timeout: 7000,
  })
  expect((await cards.boundingBox())?.height).toBe(height)
  await capture(page, "dark-completion-normal-motion")
})

test("Cloud Dev walkthrough signs in and syncs simulated folders", async ({ page }) => {
  await openCloud(page, "dev-walkthrough")
  await page.getByRole("button", { name: "Sign in with GitHub", exact: true }).click()
  await expect(page.getByRole("button", { name: "Cancel sign-in", exact: true })).toBeVisible()
  await expect(
    page.getByRole("heading", { name: "You’re signed in to antiburn" }),
  ).toBeVisible()
  await expect(
    page.getByRole("heading", { name: "Choose what to sync to antiburn", exact: true }),
  ).toBeVisible()
  const destination = page.getByRole("combobox").first()
  await expect(destination).toHaveValue("")
  await destination.selectOption({ label: "Personal" })
  await expect(page.getByRole("checkbox")).toHaveCount(0)
  await page.getByRole("button", { name: "Start syncing", exact: true }).click()
  await expect(page.getByRole("heading", { name: "Syncing your sessions" })).toBeVisible()
  await expect(page.getByText("Syncing to Personal", { exact: true })).toBeVisible()
  await expect(page.getByText("Local tools ready", { exact: true })).toBeVisible()
  await expect(page.getByText("CLI tested · Skill installed", { exact: true })).toBeVisible()
  await expect(page.locator(".cloud-sync-dot.is-syncing")).toHaveCount(1)
  await expect(page.locator(".cloud-agent-tick")).toHaveCount(1)
  await page.getByRole("button", { name: "Done", exact: true }).click()
  await expect(page.locator("body")).toHaveAttribute("data-completed", "true")
})

test("prototype completion indicators pulse only for active sync", async ({ page }) => {
  for (const theme of ["light", "dark"]) {
    await openCloud(page, "dev-walkthrough", theme)
    await page.getByRole("button", { name: "Sign in with GitHub", exact: true }).click()
    await page.getByRole("combobox").first().selectOption({ label: "Personal" })
    await page.getByRole("button", { name: "Start syncing", exact: true }).click()
    await page.emulateMedia({ reducedMotion: "no-preference" })
    const dot = page.locator(".cloud-sync-dot")
    await expect(dot).toHaveCSS("animation-name", "cloud-sync-pulse")
    await expect(dot).toHaveCSS("animation-duration", "2s")
    await expect(page.getByText("Syncing to Personal", { exact: true })).toBeVisible()
    await expect(page.locator(".cloud-agent-tick")).toBeVisible()
    await capture(page, `${theme}-prototype-syncing`)
    await page.emulateMedia({ reducedMotion: "reduce" })
    await expect(dot).toHaveCSS("animation-name", "none")
    await openCloud(page, "dev-complete-pending", theme)
    await expect(page.locator(".cloud-agent-tick")).toHaveCount(0)
    await expect(page.locator(".cloud-sync-dot.is-syncing")).toHaveCount(0)
  }
})

test("failed identity handoff remains retryable", async ({ page }) => {
  await openCloud(page, "identity_error")
  await expect(page.getByRole("alert")).toBeVisible()
  await page.getByRole("button", { name: "Try again", exact: true }).click()
  await expect(page.getByRole("combobox")).toHaveCount(2)
})

test("grouped folders and full-content consent fit the desktop setup window", async ({
  page,
}) => {
  await openCloud(page, "folders")
  const rows = page.locator(".cloud-folder-row")
  await expect(rows).toHaveCount(2)
  await expect(rows.first()).toBeInViewport()
  await expect(rows.last()).toBeInViewport()
  await expect(page.getByText("1 worktree", { exact: true })).toBeVisible()
  await expect(page.getByRole("checkbox")).toHaveCount(0)
  await expect(
    page.getByText("Sync full sessions from selected folders and their linked worktrees."),
  ).toBeInViewport()
  await expect(page.locator("footer p")).toHaveCount(0)
  const selection = page.getByRole("status", { name: "Sync selection" })
  await expect(selection).toHaveText("0 folders selected")
  await page.getByRole("combobox").first().selectOption({ label: "Personal" })
  await expect(selection).toContainText("1 folder selected")
  await expect(selection).toContainText("1 to Personal")
  expect((await selection.boundingBox())!.y).toBeLessThan(
    (await page.locator("footer").boundingBox())!.y,
  )
  await expect(page.getByRole("button", { name: "Start syncing", exact: true })).toBeEnabled()
  await expect(page.getByRole("button", { name: /Remove/ })).toHaveCount(0)
})

test("Team sync keeps the folder list and primary button bounds during confirmation", async ({
  page,
}) => {
  await openCloud(page, "dev-folders", "dark")
  const folders = page.getByRole("region", { name: "Project folders" })
  const start = page.getByRole("button", { name: "Start syncing", exact: true })
  await expect(page.getByRole("combobox", { name: /Sync destination for Studio/ })).toHaveValue(
    "cloud-dev-team",
  )
  await expect(start).toBeEnabled()
  const folderBounds = await folders.boundingBox()
  const buttonBounds = await start.boundingBox()
  expect(folderBounds).not.toBeNull()
  expect(buttonBounds).not.toBeNull()

  await start.click()
  const starting = page.getByRole("button", { name: "Starting sync…", exact: true })
  await expect(starting).toBeDisabled()
  await expect(starting.locator("svg")).toBeVisible()
  await expect(page.getByText("Confirming folder sync…")).toHaveCount(0)
  expect(await folders.boundingBox()).toEqual(folderBounds)
  expect(await starting.boundingBox()).toEqual(buttonBounds)
})

test("sync footer actions align with the Cloud intro", async ({ page }) => {
  await openCloud(page, "folders")
  const back = page.getByRole("button", { name: "Back", exact: true })
  const start = page.getByRole("button", { name: "Start syncing", exact: true })
  const syncBack = (await back.boundingBox())!
  const syncStart = (await start.boundingBox())!

  await page.goto("/tests/visual/?surface=onboarding&step=cloud&cloud-enabled=true")
  const setup = page.getByRole("button", { name: "Set up Sync", exact: true })
  await expect(setup).toBeVisible()
  const introSetup = (await setup.boundingBox())!
  expect(await back.boundingBox()).toEqual(syncBack)
  expect(introSetup.y).toBe(syncStart.y)
  expect(introSetup.x + introSetup.width).toBe(syncStart.x + syncStart.width)
})

test("ongoing discovery shows one status below the list at each window height", async ({
  page,
}) => {
  await openCloud(page, "folders-discovering")
  const list = page.getByRole("region", { name: "Project folders" })
  const status = page.getByText(/^Checking more folders · [1-9]\d* found$/)
  await expect(page.locator("body")).toHaveAttribute("data-discovery-pending", "true")
  await expect(status).toHaveCount(1)
  await expect(status).toBeInViewport()
  await expect(page.getByRole("button", { name: "Start syncing", exact: true })).toBeDisabled()
  await expect(status).toHaveCSS("font-variant-numeric", "tabular-nums")
  await expect(status).toHaveCSS("animation-name", "none")

  await page.setViewportSize({ width: 860, height: 480 })
  await expect(list.getByText(/^Checking more folders/)).toHaveCount(0)
  await expect(status).toBeInViewport()
  await expect(status).toHaveCSS("animation-name", "none")
  await page.setViewportSize({ width: 860, height: 620 })
  await expect(status).toBeInViewport()
  await expect(status).toHaveCount(1)

  await page.getByRole("combobox").first().selectOption({ label: "Personal" })
  await page.evaluate(() => window.dispatchEvent(new Event("cloud-fixture:finish-discovery")))
  await expect(status).toHaveCount(0)
  await expect(page.getByRole("button", { name: "Start syncing", exact: true })).toBeEnabled()
})

test("all empty folder states use one centered panel", async ({ page }) => {
  await openCloud(page, "dev-folders-checking")
  const panel = page.locator(".cloud-folder-empty")
  const heading = panel.getByRole("status")
  await expect(heading).toHaveText("Checking folders…")
  await expect(heading.locator(".cloud-folder-loading")).toHaveCount(1)
  const initialPanel = (await panel.boundingBox())!
  const status = (await heading.boundingBox())!
  expect(status.x + status.width / 2).toBeCloseTo(initialPanel.x + initialPanel.width / 2, 0)
  expect(status.y + status.height / 2).toBeLessThan(initialPanel.y + initialPanel.height / 2)
  const back = (await page.getByRole("button", { name: "Back", exact: true }).boundingBox())!

  await openCloud(page, "dev-folders-retry-empty")
  await expect(heading).toHaveText("Couldn’t check folders.")
  const retry = panel.getByRole("button", { name: "Retry folder check", exact: true })
  await expect(retry).toBeEnabled()
  await retry.click()
  await expect(heading).toHaveText("Checking folders…")
  await expect(heading.locator(".cloud-folder-loading")).toHaveCount(0)
  await expect(retry).toHaveCount(0)
  expect(await panel.boundingBox()).toEqual(initialPanel)

  await openCloud(page, "dev-empty")
  await expect(heading).toHaveText("No folders available to sync")
  await expect(page.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(await panel.boundingBox()).toEqual(initialPanel)
  expect(await page.getByRole("button", { name: "Back", exact: true }).boundingBox()).toEqual(
    back,
  )
})

test("the orange folder retry uses hover color and leaves a single progress message", async ({
  page,
}) => {
  await openCloud(page, "dev-folders-retry-team")
  const retry = page.getByRole("button", { name: "Retry folder check", exact: true })
  await expect(retry).toBeEnabled()
  const brandColor = await page
    .getByRole("heading", { name: /Choose what to sync/ })
    .locator(".text-brand")
    .evaluate((element) => getComputedStyle(element).color)
  await expect(retry).toHaveCSS("color", brandColor)
  await expect(retry).toHaveCSS("background-color", "rgba(0, 0, 0, 0)")
  await expect(retry).toHaveCSS("text-decoration-line", "none")
  await retry.hover()
  await expect(retry).not.toHaveCSS("color", brandColor)
  await expect(retry).toHaveCSS("text-decoration-line", "none")
  const before = (await retry.boundingBox())!
  expect(before.height).toBeGreaterThanOrEqual(40)
  await expect(page.getByRole("status", { name: "Sync selection" })).toContainText(
    "1 folder selected 1 to Team: Studio",
  )
  await retry.click()
  await expect(page.getByText("Checking more folders · 2 found", { exact: true })).toBeVisible()
  await expect(page.getByRole("button", { name: /Retry folder check|Checking…/ })).toHaveCount(
    0,
  )
})

test("the GitHub badge explains the automatic destination until a manual choice", async ({
  page,
}) => {
  for (const theme of ["light", "dark"]) {
    await openCloud(page, "folders-auto-selected", theme)
    const organization = page.getByRole("button", {
      name: "Studio Team GitHub organization for Studio",
    })
    const picker = page.getByRole("combobox", { name: /Sync destination for Studio/ })
    const check = page.locator('.cloud-folder-selection-check[data-selected="true"]')
    await expect(picker).toHaveValue("synthetic-team")
    await expect(check).toHaveCount(1)
    await expect(check).toHaveAttribute("aria-hidden", "true")
    await expect(check).toHaveCSS("animation-name", "cloud-folder-check-in")
    await expect(check).toHaveCSS("animation-duration", "0.06s")
    await expect(check).toHaveCSS("transform", "none")
    await expect(page.getByText("Auto-selected", { exact: true })).toHaveCount(0)
    await expect(organization.locator("svg")).toHaveCSS("translate", "0px 0.5px")
    for (const width of [860, 480]) {
      await page.setViewportSize({ width, height: 620 })
      await expect(organization).toBeInViewport()
      const badgeBox = (await organization.boundingBox())!
      const pickerBox = (await picker.boundingBox())!
      const checkBox = (await check.locator("svg").boundingBox())!
      const titleBox = (await page.locator(".cloud-folder-row strong").first().boundingBox())!
      expect(badgeBox.x + badgeBox.width).toBeLessThan(checkBox.x)
      expect(pickerBox.x - checkBox.x - checkBox.width).toBeCloseTo(8, 0)
      expect(checkBox.y + checkBox.height / 2).toBeCloseTo(
        pickerBox.y + pickerBox.height / 2,
        0,
      )
      expect(badgeBox.y + badgeBox.height / 2).toBeCloseTo(titleBox.y + titleBox.height / 2, 0)
    }
    await organization.focus()
    await expect(page.getByRole("tooltip")).toContainText("We selected Team: Studio Team")
    await page.keyboard.press("Escape")
    await picker.selectOption("synthetic-personal")
    await expect(picker).toHaveValue("synthetic-personal")
    await expect(check).toHaveCount(1)
    await picker.focus()
    await organization.focus()
    await expect(page.getByRole("tooltip")).toContainText(
      "This repository is in Studio Team’s GitHub organization.",
    )
    await expect(page.getByRole("tooltip")).not.toContainText("We selected")
    await page.keyboard.press("Escape")
    await picker.selectOption("")
    await expect(check).toHaveCount(0)
  }
})

test("the sync check animates once each time a folder becomes selected", async ({ page }) => {
  await page.addInitScript(() => {
    document.addEventListener("animationstart", (event) => {
      if (event.animationName !== "cloud-folder-check-in" || !(event.target instanceof Element))
        return
      const row = event.target.closest(".cloud-folder-row")
      if (row)
        row.setAttribute(
          "data-check-entries",
          `${Number(row.getAttribute("data-check-entries")) + 1}`,
        )
    })
  })
  await page.emulateMedia({ reducedMotion: "no-preference" })
  await page.goto("/tests/visual/?surface=cloud&cloud=folders-auto-selected")
  const row = page.locator(".cloud-folder-row").first()
  const picker = row.getByRole("combobox")
  const check = row.locator(".cloud-folder-selection-check")
  const checkIcon = await check.locator("svg").elementHandle()
  await expect(picker).toHaveValue("synthetic-team")
  await expect(row).toHaveAttribute("data-check-entries", "1")
  await expect(check).toHaveCSS("animation-duration", "0.18s")
  await expect(check).toHaveCSS("transform", "none")
  await check.evaluate((icon) =>
    Promise.all(icon.getAnimations().map(({ finished }) => finished)),
  )
  await picker.selectOption("synthetic-personal")
  expect(
    await check.evaluate((slot) => slot.getAnimations().map(({ playState }) => playState)),
  ).toEqual(["finished"])
  await picker.selectOption("")
  await expect(check).toHaveCSS("opacity", "0")
  await picker.selectOption("synthetic-personal")
  await expect(row).toHaveAttribute("data-check-entries", "2")
  expect(await checkIcon?.evaluate((icon) => icon.isConnected)).toBe(true)
  const frames = await check.evaluate((slot) => {
    const animation = slot.getAnimations()[0]!
    animation.pause()
    const icon = slot.querySelector("svg")!
    return [0, 60, 120, 180].map((time) => {
      animation.currentTime = time
      const { x, y, width, height } = icon.getBoundingClientRect()
      const slotBounds = slot.getBoundingClientRect()
      return {
        bounds: [x - slotBounds.x, y - slotBounds.y, width, height],
        opacity: Number(getComputedStyle(slot).opacity),
      }
    })
  })
  expect(frames.map(({ bounds }) => bounds)).toEqual(Array(4).fill(frames[0]?.bounds))
  const opacity = frames.map((frame) => frame.opacity)
  expect(opacity).toEqual([...opacity].sort((first, second) => first - second))
  expect(opacity[0]).toBe(0)
  expect(opacity[3]).toBe(1)
})

test("folder destination choices stay local until an explicit Start", async ({ page }) => {
  await openCloud(page, "folders")
  await expect(
    page.locator(".cloud-folder-row details, .cloud-folder-row summary"),
  ).toHaveCount(0)
  await expect(
    page.getByText("/Example/worktrees/studio-menu-fix", { exact: true }),
  ).toHaveCount(0)
  const worktreeCount = page.getByText("1 worktree", { exact: true })
  await worktreeCount.hover()
  const tooltip = page.getByRole("tooltip")
  await expect(tooltip).toContainText("/Example/worktrees/studio-menu-fix")
  await expect(page.locator(".ui-tooltip")).toHaveAttribute("data-side", "bottom")
  await page.keyboard.press("Escape")
  await expect(tooltip).toHaveCount(0)
  const folder = page.getByRole("combobox", { name: /Sync destination for Studio/ })
  await expect(folder).toHaveValue("")
  await folder.selectOption({ label: "Personal" })
  await expect(folder).toHaveAccessibleDescription(/128 sessions/)
  await expect(page.getByRole("combobox")).toHaveCount(2)
  await expect(page.getByRole("checkbox")).toHaveCount(0)
  await expect(page.getByRole("button", { name: "Start syncing", exact: true })).toBeEnabled()
})

test("compact Cloud Settings keeps the real upload control without progress boilerplate", async ({
  page,
}) => {
  await page.setViewportSize({ width: 760, height: 620 })
  await page.emulateMedia({ reducedMotion: "reduce" })
  await page.goto("/tests/visual/?surface=cloud&cloud=settings-progress&theme=light")
  const upload = page.getByRole("switch", {
    name: "Upload sessions to Antiburn Cloud",
    exact: true,
  })
  await expect(upload).toBeChecked()
  await expect(upload).toBeInViewport()
  await expect(page.getByText(/41 uploaded|Transferred/)).toHaveCount(0)
  await expect(page.getByRole("button", { name: "Retry saved uploads" })).toHaveCount(0)
  await expect(page.getByRole("button", { name: "Refresh folders" })).toHaveCount(0)
  await expect(page.locator("[id^='cloud-settings-folder-'] details")).toHaveCount(0)
  await expect(
    page.getByText("/Example/worktrees/studio-menu-fix", { exact: true }),
  ).toHaveCount(0)
  await expect(page.getByRole("checkbox")).toHaveCount(0)
  await expect(page.getByRole("progressbar")).toHaveCount(0)
  await upload.click()
  await expect(upload).not.toBeChecked()
  await expect(page.getByText("Cloud uploads paused", { exact: true })).toHaveCount(0)
  await expect(page.getByRole("button", { name: "Update sync selection" })).toHaveCount(0)
  await expect(
    page.getByText("Uploads are paused on this device.", { exact: true }),
  ).toBeVisible()
})

test("empty Cloud Settings uses default sources without pickers or a consent form", async ({
  page,
}) => {
  await page.goto("/tests/visual/?surface=cloud&cloud=settings-empty&theme=light")
  await expect(page.getByText("No session folders found.")).toBeVisible()
  await expect(
    page.getByRole("button", { name: "Choose Claude session folders…" }),
  ).toHaveCount(0)
  await expect(page.getByRole("button", { name: "Choose OpenCode databases…" })).toHaveCount(0)
  await expect(page.getByRole("checkbox")).toHaveCount(0)
  await expect(page.getByRole("button", { name: "Save", exact: true })).toBeDisabled()
})

test("unreadable upload storage does not show cached totals as current", async ({ page }) => {
  await page.goto("/tests/visual/?surface=cloud&cloud=settings-storage-error&theme=light")
  await expect(page.getByText("Could not read saved uploads.", { exact: true })).toBeVisible()
  await expect(page.getByText(/41 uploaded|0 uploaded|Transferred/)).toHaveCount(0)
  await expect(page.getByText("Background sync enabled", { exact: true })).toHaveCount(0)
  await expect(page.getByRole("button", { name: "Check saved uploads" })).toBeEnabled()
  await expect(page.getByRole("button", { name: "Refresh folders" })).toHaveCount(0)
})

test("reopened Settings keeps exclusions and does not confirm newly shown groups", async ({
  page,
}) => {
  await page.goto("/tests/visual/?surface=cloud&cloud=settings-reopened&theme=light")
  await expect(
    page.getByRole("switch", { name: "Sync Website: /Example/Website" }),
  ).not.toBeChecked()
  await expect(
    page.getByRole("switch", { name: "Sync New project: /Example/NewProject" }),
  ).not.toBeChecked()
  await expect(page.getByRole("checkbox")).toHaveCount(0)
  await expect(page.getByRole("button", { name: "Update sync selection" })).toHaveCount(0)
})

for (const [size, width, scale] of [
  ["default", 760, 100],
  ["narrow", 480, 100],
  ["zoom-200", 640, 200],
] as const) {
  test(`Cloud folder footer stays compact and shows recovery at ${size}`, async ({ page }) => {
    await page.setViewportSize({ width, height: 780 })
    await page.emulateMedia({ reducedMotion: "reduce" })
    const open = async (failure: boolean) => {
      await page.goto(
        `/tests/visual/?surface=cloud&cloud=settings-folders&theme=light&scale=${scale}&footerPreview=1${failure ? "&footerFailure=1" : ""}`,
      )
      if (scale !== 100)
        await page.locator(".fixture-scale-root").evaluate((el: HTMLElement) => {
          el.style.zoom = "2"
        })
      await expect(page.getByRole("switch", { name: /Sync Studio:/ })).toBeChecked()
    }
    const save = page.getByRole("button", { name: "Save", exact: true })
    const retry = page.getByRole("button", { name: "Retry saved uploads" })
    const footer = page.locator("footer").filter({ has: save })
    await open(false)
    await expect(save).toBeDisabled()
    await expect(retry).toHaveCount(0)
    await save.scrollIntoViewIfNeeded()
    const relativeSave = () =>
      save.evaluate((button) => {
        const { x, y } = button.getBoundingClientRect()
        const footer = button.closest("footer")!.getBoundingClientRect()
        return { x: x - footer.x, y: y - footer.y }
      })
    const normal = await relativeSave()
    expect((await footer.boundingBox())?.height).toBeLessThanOrEqual(48 * (scale / 100))
    await capture(page, `cloud-settings-normal-${size}`)

    await open(true)
    await save.scrollIntoViewIfNeeded()
    await retry.scrollIntoViewIfNeeded()
    await expect(retry).toBeInViewport({ ratio: 1 })
    expect(await relativeSave()).toEqual(normal)
    await expect(page.getByText("Some sessions are not uploading.")).toHaveCount(0)
    await expect(page.getByText("Uploading sessions", { exact: false })).toHaveCount(0)
    await capture(page, `cloud-settings-error-${size}`)
  })

  test(`Cloud folder Save stays put with choices and errors at ${size} width`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 780 })
    await page.emulateMedia({ colorScheme: "light", reducedMotion: "reduce" })
    await page.goto(
      `/tests/visual/?surface=cloud&cloud=settings-team-confirmation&scale=${scale}&saveFailure=1`,
    )
    if (scale !== 100)
      await page.locator(".fixture-scale-root").evaluate((el: HTMLElement, zoom) => {
        el.style.zoom = String(zoom / 100)
      }, scale)
    const save = page.getByRole("button", { name: "Save", exact: true })
    const footer = page.locator("footer").filter({ has: save })
    const website = page.getByRole("combobox", { name: /Sync Website/ })
    const team =
      "Team workspace: Example Team for Design, Documentation, and Developer Experience"
    await expect(save).toBeEnabled()
    await expect(save).toHaveCSS("transition-property", "opacity, background-color")
    expect(
      await save.evaluate((el) => parseFloat(getComputedStyle(el).transitionDuration)),
    ).toBeLessThan(0.001)
    await expect(page.getByText("Save the listed Team folders.")).toBeVisible()
    await expect(page.getByText("Uploads need review")).toHaveCount(0)
    await expect(page.getByRole("button", { name: /Retry/ })).toHaveCount(0)
    const geometry = (locator: typeof save) =>
      locator.evaluate((el) => {
        const { left, top, width, height } = el.getBoundingClientRect()
        return { x: left + window.scrollX, y: top + window.scrollY, width, height }
      })
    await website.scrollIntoViewIfNeeded()
    const row = page.locator("[data-cloud-folder]").filter({ has: website })
    const rowBefore = await geometry(row)
    await website.selectOption("synthetic-team")
    const destination = page.locator("span").getByText(team, { exact: true })
    await expect(destination).toHaveCount(1)
    await expect(destination).toBeVisible()
    expect(await destination.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true)
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    // The picker can change size to show a long Team name. Status copy must not
    // change the footer's own dimensions or move Save within it.
    await expect(save).toBeEnabled()
    await expect(page.getByText("Save listed and new Team folders.")).toBeVisible()
    const relativeGeometry = async () => {
      const bounds = await geometry(footer)
      const button = await geometry(save)
      return { height: bounds.height, x: button.x - bounds.x, y: button.y - bounds.y }
    }
    const draftGeometry = await relativeGeometry()
    expect(draftGeometry.height).toBeLessThanOrEqual(48 * (scale / 100))
    await website.selectOption("")
    await expect(save).toBeEnabled()
    const listedGeometry = await relativeGeometry()
    expect({ x: listedGeometry.x, y: listedGeometry.y }).toEqual({
      x: draftGeometry.x,
      y: draftGeometry.y,
    })
    expect((await geometry(row)).height).toBe(rowBefore.height)
    await website.selectOption("synthetic-team")
    await save.scrollIntoViewIfNeeded()
    const beforeError = await relativeGeometry()
    await capture(page, `team-confirmation-${size}`)
    await save.focus()
    await page.keyboard.press("Enter")
    await expect(page.getByRole("alert")).toHaveText("Could not save folders. Try again.")
    await expect(page.getByRole("alert")).toBeInViewport({ ratio: 1 })
    await expect(save).toBeEnabled()
    await expect(save).toBeFocused()
    const afterError = await relativeGeometry()
    expect({ x: afterError.x, y: afterError.y }).toEqual({
      x: beforeError.x,
      y: beforeError.y,
    })
    await capture(page, `team-save-error-${size}`)
    await page.keyboard.press("Enter")
    await expect(save).toBeDisabled()
    const savedWebsite = page.getByRole("switch", { name: /Sync Website.* to Example Team/ })
    await expect(savedWebsite).toBeFocused()
    await expect(savedWebsite).toBeChecked()
    await expect(page.getByRole("switch", { name: /Upload sessions/ })).toBeChecked()
    await savedWebsite.scrollIntoViewIfNeeded()
    await capture(page, `team-confirmed-${size}`)
  })
}

for (const zoom of [1, 2]) {
  test(`Cloud Settings scrolls full rows and recovery together in a short window at ${zoom * 100}%`, async ({
    page,
  }) => {
    await page.setViewportSize({ width: 672, height: 320 })
    await page.emulateMedia({ reducedMotion: "reduce" })
    await page.goto("/tests/visual/?surface=cloud&cloud=settings-attention&theme=dark")
    if (zoom !== 1) {
      await page.locator(".fixture-scale-root").evaluate((node: HTMLElement, scale) => {
        node.style.zoom = String(scale)
      }, zoom)
    }
    const rows = page.locator("[data-cloud-folder]")
    await expect(rows).toHaveCount(7)
    const last = rows.last()
    const footer = page.locator("footer").filter({
      has: page.getByRole("button", { name: "Backfill sessions" }),
    })
    expect(
      await last.evaluate(
        (row) => row.parentElement!.scrollHeight - row.parentElement!.clientHeight,
      ),
    ).toBeLessThanOrEqual(1)
    await last.scrollIntoViewIfNeeded()
    await expect(last).toBeInViewport({ ratio: 0.98 })
    await expect(last.getByRole("switch")).toBeInViewport({ ratio: 0.98 })
    expect(
      (await last.boundingBox())!.y + (await last.boundingBox())!.height,
    ).toBeLessThanOrEqual((await footer.boundingBox())!.y)
    const backfill = footer.getByRole("button", { name: "Backfill sessions" })
    await footer.scrollIntoViewIfNeeded()
    await expect(backfill).toBeInViewport({ ratio: 0.98 })
    expect(await backfill.locator("svg").count()).toBe(0)
    await expect(footer.getByRole("alert")).toBeVisible()
    await expect(footer.getByRole("button", { name: "Retry saved uploads" })).toBeVisible()
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(672)
    await capture(page, `cloud-settings-short-${zoom * 100}`)
  })
}

test("Settings switches save exclusions and require Save for additions", async ({ page }) => {
  await page.goto("/tests/visual/?surface=cloud&cloud=settings-folders&theme=light")
  const studio = page.getByRole("switch", { name: /Sync Studio:/ })
  const save = page.getByRole("button", { name: "Save", exact: true })
  await expect(studio).toBeChecked()
  await expect(save).toBeDisabled()
  await studio.click()
  await expect(studio).not.toBeChecked()
  await expect(page.getByRole("dialog")).toHaveCount(0)
  await studio.click()
  await expect(studio).toBeChecked()
  await expect(save).toBeEnabled()
  await save.click()
  await expect(save).toBeDisabled()
  await expect(page.getByRole("dialog")).toHaveCount(0)
  await expect(
    page.getByRole("button", { name: /Update sync|Choose Claude|Choose OpenCode/ }),
  ).toHaveCount(0)
})

for (const theme of ["light", "dark"] as const) {
  test(`local tool setup settles live without claiming vendor readiness in ${theme}`, async ({
    page,
  }) => {
    await openCloud(page, "tools-live", theme)
    await page.setViewportSize({ width: 640, height: 620 })
    for (const [phase, title] of [
      ["pending", "Setting up local tools"],
      ["ready", "Local tools ready"],
      ["failed", "Local tools setup failed"],
    ] as const) {
      await page.evaluate((phase) => {
        window.dispatchEvent(new Event(`fixture:local-tools-${phase}`))
      }, phase)
      await expect(page.getByText(title, { exact: true })).toBeInViewport({ ratio: 1 })
      await expect(page.getByRole("button", { name: "Done", exact: true })).toBeInViewport({
        ratio: 1,
      })
      await expect(page.getByRole("button", { name: "Refresh folders" })).toHaveCount(0)
      await expect(page.getByText("Local integration is active", { exact: true })).toHaveCount(
        0,
      )
      await expect(page.getByText("Local agent ready", { exact: true })).toHaveCount(0)
      if (phase === "ready")
        await expect(
          page.getByText("CLI tested · Skill installed", { exact: true }),
        ).toBeInViewport({ ratio: 1 })
      if (phase === "failed")
        await expect(
          page.getByText("Try Repair in Settings → CLI.", { exact: true }),
        ).toBeInViewport({ ratio: 1 })
      await capture(page, `${theme}-local-tools-${phase}`)
    }
  })

  test(`incomplete empty discovery stays neutral with pinned actions in ${theme}`, async ({
    page,
  }) => {
    for (const state of ["folders-empty-partial", "folders-empty-paged"]) {
      await openCloud(page, state, theme)
      await expect(
        page.getByText("Folder discovery is incomplete.", { exact: true }),
      ).toBeVisible()
      await expect(page.getByText(/No project folders found/)).toHaveCount(0)
      await expect(page.getByRole("button", { name: "Refresh folders" })).toHaveCount(0)
      await expect(page.getByRole("button", { name: "Start syncing" })).toBeDisabled()
      await expect(page.getByRole("button", { name: "Continue locally" })).toBeInViewport()
      await expect(page.locator("footer p")).toHaveCount(0)
      await capture(page, `${theme}-${state}`)
      if (state === "folders-empty-paged") {
        await page.getByRole("button", { name: "Load more folders" }).click()
        await expect(page.getByRole("combobox")).toHaveCount(2)
        await expect(page.getByRole("button", { name: "Start syncing" })).toBeDisabled()
      }
    }
  })

  test(`missing source access does not offer custom provider pickers in ${theme}`, async ({
    page,
  }) => {
    await page.setViewportSize({ width: 480, height: 620 })
    await page.emulateMedia({ colorScheme: theme, reducedMotion: "reduce" })
    await page.goto(
      `/tests/visual/?surface=cloud&cloud=settings-missing-sources&theme=${theme}`,
    )
    await expect(page.getByText("~/dev/Studio", { exact: true })).toBeVisible()
    await expect(page.getByRole("button", { name: "Save" })).toBeDisabled()
    await expect(
      page.getByRole("button", { name: "Choose Claude session folders…" }),
    ).toHaveCount(0)
    await expect(page.getByRole("button", { name: "Choose OpenCode databases…" })).toHaveCount(
      0,
    )
    await expect(page.getByRole("button", { name: "Sign out" })).toBeEnabled()
    await expect(page.getByRole("button", { name: "Refresh folders" })).toHaveCount(0)
    await expect(page.getByText("No session folders found.", { exact: true })).toHaveCount(0)
    await expect(page.locator("[id^='cloud-settings-folder-'] details")).toHaveCount(0)
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(480)
    await capture(page, `cloud-account-${theme}-source-access`)
  })

  test(`saved-work failures stay visible during other uploads in ${theme}`, async ({
    page,
  }) => {
    const width = theme === "dark" ? 375 : 760
    await page.setViewportSize({ width, height: 720 })
    await page.emulateMedia({ colorScheme: theme, reducedMotion: "reduce" })
    await page.goto(`/tests/visual/?surface=cloud&cloud=settings-attention&theme=${theme}`)
    const failure = page
      .getByRole("alert")
      .filter({ hasText: "Some saved uploads are blocked." })
    await expect(failure).toHaveCount(1)
    await page.locator("footer").filter({ has: failure }).scrollIntoViewIfNeeded()
    await expect(failure).toBeInViewport()
    const retry = page.getByRole("button", { name: "Retry saved uploads", exact: true })
    await expect(retry).toBeInViewport()
    expect((await retry.boundingBox())?.height).toBeGreaterThanOrEqual(24)
    await retry.focus()
    await expect(retry).toBeFocused()
    await retry.press("Enter")
    await expect(failure).toBeVisible()
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    const backfill = page.getByRole("button", {
      name: "Backfill sessions",
      exact: true,
    })
    await backfill.focus()
    await expect(backfill).toBeFocused()
    expect((await backfill.boundingBox())?.height).toBeGreaterThanOrEqual(24)
    const idle = await backfill.boundingBox()
    await backfill.press("Enter")
    await expect(backfill).toBeDisabled()
    await expect(backfill).toHaveAttribute("aria-busy", "true")
    await expect(page.getByText("Scanning folders…", { exact: true })).toBeVisible()
    expect(await backfill.boundingBox()).toEqual(idle)
    await expect(page.getByText("2 sessions uploaded", { exact: true })).toBeVisible()
    await expect(page.getByRole("progressbar")).toHaveCount(0)
    await expect(page.getByText(/uploaded ·|Transferred/)).toHaveCount(0)
    await capture(page, `cloud-account-${theme}-blocked`)
    await page.evaluate(() => window.dispatchEvent(new Event("cloud-fixture:finish-backfill")))
    await expect(backfill).toBeEnabled()
    await expect(page.getByText("Scanning folders…", { exact: true })).not.toBeVisible()
    expect(await backfill.boundingBox()).toEqual(idle)
    await expect(page.getByRole("progressbar")).toHaveAttribute(
      "aria-valuetext",
      "3 of 8 sessions uploaded (38%)",
    )
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await capture(page, `cloud-account-${theme}-backfill-progress`)
    await page.getByRole("button", { name: "Sign out", exact: true }).click()
    await expect(
      page.getByRole("button", { name: "Sign in with GitHub", exact: true }),
    ).toBeEnabled()
    await expect(page.locator("[id^='cloud-settings-folder-']")).toHaveCount(0)
  })

  for (const [size, width] of [
    ["full", 760],
    ["narrow", 480],
  ] as const) {
    test(`personal Cloud account stays compact in ${theme} at ${size} width`, async ({
      page,
    }) => {
      await page.setViewportSize({ width, height: 620 })
      await page.emulateMedia({ colorScheme: theme, reducedMotion: "reduce" })
      await page.goto(`/tests/visual/?surface=cloud&cloud=settings-folders&theme=${theme}`)
      await expect(page.getByText("~/dev/Studio", { exact: true })).toBeVisible()
      await expect(page.getByRole("button", { name: "Sign out", exact: true })).toBeInViewport()
      await expect(
        page.getByRole("switch", { name: "Upload sessions to Antiburn Cloud", exact: true }),
      ).toBeChecked()
      await expect(page.getByRole("button", { name: "Update sync selection" })).toHaveCount(0)
      await expect(page.getByRole("switch", { name: /Sync Website:/ })).not.toBeChecked()
      await expect(
        page.getByRole("button", { name: /Refresh folders|Retry saved uploads/ }),
      ).toHaveCount(0)
      await expect(
        page.getByText(/Transferred|uploaded ·|Your account is verified|Session file access/),
      ).toHaveCount(0)
      await expect(page.locator("[id^='cloud-settings-folder-'] details")).toHaveCount(0)
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
      await capture(page, `cloud-account-${theme}-${size}`)
    })
  }
}

for (const theme of ["light", "dark"] as const) {
  for (const [size, width, height] of [
    ["baseline", 860, 620],
    ["large", 1100, 760],
    ["narrow", 640, 620],
  ] as const) {
    test(`simple folder rows fill the window at ${size} in ${theme}`, async ({ page }) => {
      await openCloud(page, "folders-long-paths", theme)
      await page.setViewportSize({ width, height })
      await expect(page.getByRole("checkbox")).toHaveCount(0)
      await expect(page.getByRole("button", { name: "Start syncing" })).toBeInViewport()
      const rows = page.locator(".cloud-folder-row")
      expect((await rows.first().boundingBox())!.height).toBeLessThanOrEqual(74)
      const row = rows.nth(1)
      const rowBox = (await row.boundingBox())!
      const pickerBox = (await row.getByRole("combobox").boundingBox())!
      const inset = await row.evaluate((element) =>
        parseFloat(getComputedStyle(element, "::before").insetInlineEnd),
      )
      expect(rowBox.x + rowBox.width - pickerBox.x - pickerBox.width).toBeCloseTo(inset, 0)
      expect(pickerBox.y + pickerBox.height / 2).toBeCloseTo(rowBox.y + rowBox.height / 2, 0)
      const metadata = rows.first().locator("[id^='cloud-folder-']")
      await expect(metadata).toContainText("~/dev/API")
      await expect(rows.locator("details, summary, ul")).toHaveCount(0)
      await expect(page.getByRole("status", { name: "Sync selection" })).toHaveText(
        "0 folders selected",
      )
      const name = rows.first().locator("strong")
      const path = metadata.locator("span[title]").first()
      expect((await path.boundingBox())!.x).toBe((await name.boundingBox())!.x)
      expect(
        await page
          .getByRole("region", { name: "Project folders" })
          .evaluate((element) => element.scrollHeight > element.clientHeight),
      ).toBe(size !== "large")
      await expect(page.locator("footer p")).toHaveCount(0)
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
      await capture(page, `${theme}-${size}-folder-rows`)
    })
  }
}

test("unchecked upload support uses compact generic help, not an unsupported-provider claim", async ({
  page,
}) => {
  await openCloud(page, "folders-unchecked")
  await expect(page.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  await expect(page.getByText("Cloud upload unavailable", { exact: true })).toHaveCount(0)
  await expect(
    page.getByText("Could not check uploads for some folders.", { exact: true }),
  ).toHaveCount(1)
  await expect(page.getByRole("button", { name: "Refresh folders" })).toBeEnabled()
  await expect(page.locator("footer p")).toHaveCount(0)
  await capture(page, "light-unchecked-help")
})

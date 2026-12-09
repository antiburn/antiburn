import { expect, test } from "@playwright/test"
import type { CloudOngoingStatus } from "../../src/lib/cloud"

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
    const localOnly = sessionFolders.getByText("Sync unavailable", { exact: true })
    await expect(localOnly).toBeVisible()
    await expect(
      sessionFolders.getByRole("combobox", { name: /Sync destination for research-notes:/ }),
    ).toHaveCount(0)
    await expect(localOnly).toHaveAccessibleDescription(
      /Cloud sync for Antigravity is unavailable/,
    )
    await localOnly.focus()
    await expect(page.getByRole("tooltip")).toContainText(
      "Cloud sync for Antigravity is unavailable.",
    )
    await page.keyboard.press("Escape")
    await localOnly.hover()
    await expect(page.getByRole("tooltip")).toContainText(
      "Cloud sync for Antigravity is unavailable.",
    )
    await page.mouse.move(0, 0)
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
  const saved = sessionFolders.getByRole("combobox", { name: /Sync destination for antiburn:/ })
  const unchecked = sessionFolders.getByRole("combobox", {
    name: /Sync destination for research-notes:/,
  })
  await expect(saved).toBeEnabled()
  await expect(saved).toHaveValue("fixture-personal")
  await expect(unchecked).toHaveCount(0)
  await expect(sessionFolders.getByText("Checking…", { exact: true })).toBeVisible()
  await expect(sessionFolders.getByRole("option", { name: "Checking…" })).toHaveCount(0)
  await expect(page.getByRole("group", { name: "Cloud folders" })).toHaveCount(0)
  await page.screenshot({
    path: testInfo.outputPath("settings-unified-loading-light.png"),
    animations: "disabled",
  })

  await saved.focus()
  await page.keyboard.press("Alt+ArrowDown")
  await expect(saved).toBeFocused()
  await expect(sessionFolders.locator("select:open")).toHaveCount(1)
  await page.evaluate(() => window.dispatchEvent(new Event("fixture:release-unified-projects")))
  await expect(saved).toBeEnabled()
  await expect(saved).toHaveValue("fixture-personal")
  await expect(unchecked).toHaveCount(0)
  await expect(sessionFolders.getByText("Sync unavailable", { exact: true })).toBeVisible()
  await expect(saved).toBeFocused()
  await expect(sessionFolders.locator("select:open")).toHaveCount(1)
  await page.keyboard.press("Escape")
})

test("real Settings retries seven interrupted uploads while other uploads continue", async ({
  page,
}, testInfo) => {
  await page.setViewportSize({ width: 720, height: 680 })
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "reduce" })
  await page.goto(
    "/tests/visual/?surface=settings&theme=dark&unifiedSettings=1&unifiedInterruptedUploads=1",
  )
  await page.getByRole("tab", { name: "Sessions", exact: true }).click()
  const alert = page.getByRole("alert").filter({ hasText: "7 uploads were interrupted." })
  const retry = page.getByRole("button", { name: "Retry saved uploads" })
  const progress = page.locator("footer").getByRole("status")
  await expect(alert).toBeVisible()
  await expect(progress).toHaveText("Syncing 1 of 3 sessions")
  await expect(retry).toBeEnabled()
  await retry.focus()
  await page.screenshot({
    path: testInfo.outputPath("settings-interrupted-uploads.png"),
    animations: "disabled",
  })
  await page.keyboard.press("Enter")
  await expect(alert).toHaveCount(0)
  await expect(progress).toHaveText("Syncing 1 of 3 sessions")
  const writes = await page.evaluate(() =>
    window.__ANTIBURN_VISUAL_SETTINGS_CALLS__?.filter(({ command }) =>
      [
        "cloud_retry_sync",
        "cloud_backfill_sync",
        "cloud_enable_sync",
        "cloud_set_sync_enabled",
      ].includes(command),
    ),
  )
  expect(writes).toEqual([
    {
      command: "cloud_retry_sync",
      args: {
        binding: { accountId: "fixture-account", destinationId: "fixture-personal" },
        expectedPolicyRevision: "fixture-settings-policy",
      },
    },
  ])
})

test("real Settings shows saved folder counts only when the current scan reports them", async ({
  page,
}) => {
  await page.setViewportSize({ width: 720, height: 680 })
  await page.goto("/tests/visual/?surface=settings&unifiedSettings=1")
  await page.getByRole("tab", { name: "Sessions", exact: true }).click()
  const folders = page.getByRole("group", { name: "Session folders" })
  const destination = folders.getByRole("combobox", { name: /Sync destination for antiburn:/ })
  await expect(folders.getByText("48 sessions", { exact: true })).toBeVisible()
  await expect(destination).toHaveValue("fixture-personal")

  const savedFolders = [
    { groupId: "fixture-repo", path: "/Users/fixture/antiburn" },
    { groupId: "fixture-archived", path: "/Users/fixture/archived" },
  ]
  const source = {
    sourceKind: "claude_jsonl",
    sourcePath: "/Users/fixture/.claude/projects/fixture-antiburn",
  } as const
  const saved: CloudOngoingStatus = {
    accountId: "fixture-account",
    destinationId: "fixture-personal",
    status: "ready",
    storageKnown: true,
    deviceUploadEnabled: true,
    consentVersion: "desktop-project-sync-v1",
    policyRevision: "fixture-settings-policy",
    paused: false,
    projects: savedFolders.map(({ path }) => ({ ...source, projectPath: path })),
    selectedSources: [{ sourceKind: source.sourceKind, path: source.sourcePath }],
    savedFolders,
    queuedCount: 0,
    interruptedCount: 0,
    fencedCount: 0,
    acceptedCount: 0,
    suppressedCount: 0,
    progress: {
      negotiated: false,
      totalCompressedBytes: 0,
      requiredTransferBytes: 0,
      reusedBytes: 0,
      confirmedUploadBytes: 0,
    },
  }
  const uploadProgress = {
    uploaded: 1,
    total: 11,
    folderFound: { "fixture-repo": 9, "fixture-archived": 2 },
  }
  const reportStatus = (status: CloudOngoingStatus) =>
    page.evaluate(
      (status) => window.__ANTIBURN_VISUAL_EMIT__?.("cloud:sync-changed", status),
      status,
    )

  await reportStatus({ ...saved, status: "route_denied", uploadProgress })
  await expect(folders.getByText("9 sessions found", { exact: true })).toBeVisible()
  await expect(folders.getByText("2 sessions found", { exact: true })).toBeVisible()
  await expect(destination).toHaveAccessibleDescription(/9 sessions found/)

  await reportStatus({ ...saved, status: "offline" })
  await expect(folders.getByText("48 sessions", { exact: true })).toBeVisible()
  await expect(folders.getByText(/sessions found/)).toHaveCount(0)

  await reportStatus({
    ...saved,
    status: "syncing",
    backgroundSyncInProgress: true,
    queuedCount: 1,
    uploadProgress,
  })
  await expect(page.locator("footer").getByRole("status")).toHaveText("1 saved upload pending")
  await expect(folders.getByText("48 sessions", { exact: true })).toBeVisible()
  await expect(folders.getByText(/sessions found/)).toHaveCount(0)
  await expect(destination).toHaveValue("fixture-personal")
})

test("a failed folder check shows a status and keeps retry at the list level", async ({
  page,
}) => {
  await page.goto("/tests/visual/?surface=settings&unifiedSettings=1&unifiedProjectsLoading=1")
  await page.getByRole("tab", { name: "Sessions", exact: true }).click()
  const row = page
    .getByRole("listitem")
    .filter({ has: page.getByRole("switch", { name: "Scan research-notes locally" }) })
  await expect(row.getByText("Checking…")).toBeVisible()
  await page.evaluate(() =>
    window.dispatchEvent(
      new CustomEvent("fixture:release-unified-projects", { detail: "partial" }),
    ),
  )
  await expect(row.getByText("Sync unavailable", { exact: true })).toBeVisible()
  await expect(row.getByRole("button", { name: "Retry", exact: true })).toHaveCount(0)
  const section = page.getByRole("group", { name: "Session folders" })
  const retry = section.getByRole("button", { name: "Retry folder check" })
  await retry.focus()
  await page.keyboard.press("Enter")
  await expect(section).toBeFocused()
  await expect(row.getByText("Checking…")).toBeVisible()
  await page.evaluate(() => window.dispatchEvent(new Event("fixture:release-unified-projects")))
  await expect(row.getByText("Sync unavailable")).toBeVisible()
  await expect(
    section.getByRole("combobox", { name: /Sync destination for antiburn:/ }),
  ).toBeFocused()
})

test("empty folder retry focuses the section, then the retry or a verified folder", async ({
  page,
}) => {
  await page.goto(
    "/tests/visual/?surface=settings&unifiedSettings=1&unifiedProjectsLoading=1&unifiedEmptyFolders=1",
  )
  await page.getByRole("tab", { name: "Sessions", exact: true }).click()
  const section = page.getByRole("group", { name: "Session folders" })
  await expect(section.getByRole("listitem")).toHaveCount(0)
  const releasePartial = () =>
    page.evaluate(() =>
      window.dispatchEvent(
        new CustomEvent("fixture:release-unified-projects", { detail: "partial" }),
      ),
    )
  await expect(section.getByText("Checking folders…")).toBeVisible()
  await releasePartial()
  const retry = section.getByRole("button", { name: "Retry folder check" })
  await retry.focus()
  await page.keyboard.press("Enter")
  await expect(section).toBeFocused()
  await releasePartial()
  await expect(retry).toBeFocused()
  await page.keyboard.press("Enter")
  await expect(section).toBeFocused()
  await page.evaluate(() => window.dispatchEvent(new Event("fixture:release-unified-projects")))
  await expect(section.getByRole("combobox")).toBeFocused()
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

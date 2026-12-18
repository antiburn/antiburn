import { expect, test } from "@playwright/test"

const fixtureHistoryKey = "antiburn.fixture.native-promotion-history"

for (const theme of ["light", "dark"] as const) {
  test(`${theme}: automatic promo, fixed frame, no scrolling and cover media`, async ({
    page,
  }, testInfo) => {
    await page.emulateMedia({ colorScheme: theme })
    await page.goto(
      `/tests/visual/?surface=main&theme=${theme}&scale=100&state=populated&onboarding=complete`,
    )
    await expect(page.locator(".main-window")).toBeVisible({ timeout: 20_000 })
    await page.bringToFront()
    const panel = page.locator(".promotion-panel")
    await expect(panel).toBeVisible()
    const shadows = await panel.evaluate((node, theme) => {
      document.documentElement.dataset.theme = theme
      const explicit = getComputedStyle(node).boxShadow
      delete document.documentElement.dataset.theme
      const system = getComputedStyle(node).boxShadow
      document.documentElement.dataset.theme = theme
      return { explicit, system }
    }, theme)
    expect(shadows.system).toBe(shadows.explicit)
    expect(shadows.explicit).toBe(
      theme === "dark"
        ? "rgba(0, 0, 0, 0.32) 6px 0px 18px 0px, rgba(0, 0, 0, 0.18) 0px 2px 6px 0px"
        : "rgba(0, 0, 0, 0.15) 0px 4px 12px 0px, rgba(0, 0, 0, 0.08) 0px 1px 3px 0px",
    )
    await expect(page.getByRole("button", { name: "What’s new" })).toBeHidden()
    await expect(page.locator(".main-window-sidebar .sidebar-nav-footer")).toHaveCSS(
      "visibility",
      "hidden",
    )
    await expect(panel.locator(".promotion-eyebrow")).toHaveText("antiburn for teams")
    await expect(panel.getByRole("heading", { name: "A time machine for AI." })).toBeVisible()
    await expect(panel.locator(".promotion-features .lucide-file-search")).toBeVisible()
    await expect(panel.locator(".promotion-features .lucide-cloud-check")).toBeVisible()
    await expect(panel.locator(".promotion-eyebrow")).toHaveClass(/text-brand/)
    await expect(panel).not.toHaveCSS("box-shadow", "none")
    await expect(panel).toHaveCSS("transform", "none")
    const before = await panel.boundingBox()
    expect(before?.width).toBe(320)
    expect(before?.height).toBe(440)
    expect(before?.x).toBe(8)
    expect(before!.y + before!.height).toBe(860 - 8)
    await expect(panel.locator(".promotion-primary-fill")).toHaveCSS("min-height", "28px")
    await expect(panel.locator(".promotion-primary")).toHaveCSS("min-height", "40px")
    expect(
      await panel.evaluate((node) => getComputedStyle(node, "::after").boxShadow),
    ).not.toBe("none")
    const overflow = () =>
      page
        .locator(".promotion-scroll")
        .evaluate((node) => node.scrollHeight - node.clientHeight)
    expect(await overflow()).toBeLessThanOrEqual(1)
    expect(
      await page
        .locator(".promotion-media img")
        .evaluate((node) => getComputedStyle(node).objectFit),
    ).toBe("cover")
    const primary = page.getByRole("button", { name: "Start for free" })
    const contrast = () =>
      primary.evaluate((node) => {
        const style = getComputedStyle(node.querySelector(".promotion-primary-fill")!)
        const canvas = document.createElement("canvas")
        canvas.width = canvas.height = 1
        const context = canvas.getContext("2d")!
        context.fillStyle = style.backgroundColor
        context.fillRect(0, 0, 1, 1)
        const background = [...context.getImageData(0, 0, 1, 1).data].slice(0, 3)
        context.fillStyle = style.color
        context.fillRect(0, 0, 1, 1)
        const foreground = [...context.getImageData(0, 0, 1, 1).data].slice(0, 3)
        const luminance = (rgb: number[]) =>
          rgb
            .map((value) => {
              const channel = value / 255
              return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4
            })
            .reduce((sum, value, index) => sum + value * [0.2126, 0.7152, 0.0722][index]!, 0)
        const values = [luminance(background), luminance(foreground)].sort((a, b) => b - a)
        return { ratio: (values[0]! + 0.05) / (values[1]! + 0.05), fill: style.backgroundColor }
      })
    const normal = await contrast()
    expect(normal.ratio).toBeGreaterThanOrEqual(4.5)
    await expect(primary).toHaveCSS("color", "rgb(255, 255, 255)")
    await primary.focus()
    await expect.poll(async () => (await contrast()).fill).not.toBe(normal.fill)
    expect((await contrast()).ratio).toBeGreaterThanOrEqual(4.5)
    await primary.hover()
    await expect.poll(async () => (await contrast()).fill).not.toBe(normal.fill)
    expect((await contrast()).ratio).toBeGreaterThanOrEqual(4.5)
    const hovered = await contrast()
    await page.mouse.down()
    await expect.poll(async () => (await contrast()).fill).not.toBe(hovered.fill)
    expect((await contrast()).ratio).toBeGreaterThanOrEqual(4.5)
    await page.mouse.move(600, 40)
    await page.mouse.up()
    await page.screenshot({ path: testInfo.outputPath(`${theme}-announcement.png`) })
    await panel.getByRole("button", { name: "How it works" }).click()
    await primary.click()
    await expect
      .poll(() => page.evaluate(() => window.__ANTIBURN_PROMOTION_URLS__))
      .toEqual([
        "https://antiburn.com/for/teams/",
        "https://dash.antiburn.com/sign-up?case=teams&utm_source=desktop&utm_medium=in_app&utm_campaign=antiburn_cloud&utm_content=start_for_free",
      ])
    await page.getByRole("button", { name: "Close promotion" }).click()
    await expect(panel).toBeHidden()
    await expect(page.getByRole("button", { name: "What’s new" })).toHaveCount(0)
  })
}

test("reduced motion and failed animation retain a full-bleed accessible poster", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "reduce", colorScheme: "dark" })
  await page.goto(
    "/tests/visual/?surface=main&theme=dark&scale=100&state=populated&onboarding=complete&promoAge=0",
  )
  await page.getByRole("button", { name: "antiburn for teams", exact: true }).press("Enter")
  const media = page.locator(".promotion-media")
  const before = await media.boundingBox()
  await expect(media).toHaveAttribute("role", "img")
  await expect(media).toHaveAttribute("aria-label", /.+/)
  const image = media.locator("img")
  await expect(image).toHaveAttribute("src", /team-fix-dark.*\.png/)
  await page.emulateMedia({ reducedMotion: "no-preference" })
  await expect(image).toHaveAttribute("src", /team-fix-dark.*\.webp/)
  await expect(image).toHaveCSS("visibility", "visible")
  await image.dispatchEvent("error")
  await expect(image).toHaveAttribute("src", /team-fix-dark.*\.png/)
  await expect(media.locator("img")).toBeVisible()
  await expect(media.locator("img")).toHaveCSS("object-fit", "cover")
  expect(await media.boundingBox()).toEqual(before)
})

test("small viewport keeps the panel and footer reachable", async ({ page }) => {
  await page.setViewportSize({ width: 640, height: 480 })
  await page.goto(
    "/tests/visual/?surface=main&theme=dark&scale=100&state=populated&onboarding=complete",
  )
  await expect(page.getByRole("button", { name: "Start for free" })).toBeVisible()
  const box = await page.locator(".promotion-panel").boundingBox()
  expect(box!.y).toBeGreaterThanOrEqual(0)
  expect(box!.y + box!.height).toBeLessThanOrEqual(480)
})

test("new users wait 24 hours after onboarding before automatic display", async ({ page }) => {
  await page.goto(
    "/tests/visual/?surface=main&theme=dark&state=populated&onboarding=complete&promoAge=0",
  )
  await expect(page.getByRole("button", { name: "Settings", exact: true })).toBeEnabled()
  await expect(page.locator(".promotion-panel")).toHaveCount(0)
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), fixtureHistoryKey),
  ).toBeNull()
  await page.goto(
    "/tests/visual/?surface=main&theme=dark&state=populated&onboarding=complete&promoAge=86400000",
  )
  await expect(page.locator(".promotion-panel")).toBeVisible()
})

test("automatic promotion waits for a later native process but manual opening stays available", async ({
  page,
}) => {
  await page.goto(
    "/tests/visual/?surface=main&theme=dark&state=populated&onboarding=complete&promoAge=86400000&promoSession=current",
  )
  await expect(page.locator(".main-window")).toBeVisible()
  await expect(page.locator(".promotion-panel")).toBeHidden()
  await page.getByRole("button", { name: "antiburn for teams", exact: true }).click()
  await expect(page.locator(".promotion-panel")).toBeVisible()
})

test("incomplete native onboarding keeps Sessions usable without displaying or marking a promo seen", async ({
  page,
}) => {
  await page.goto("/tests/visual/?surface=main&theme=dark&state=populated")
  await expect(page.getByRole("button", { name: "Settings", exact: true })).toBeEnabled()
  await expect(page.getByRole("tab", { name: "Sessions", exact: true })).toHaveAttribute(
    "aria-selected",
    "true",
  )
  await expect(page.locator(".promotion-panel")).toHaveCount(0)
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), fixtureHistoryKey),
  ).toBeNull()
})

for (const reduced of [false, true]) {
  test(`promo reveal runs once per opening (reduced motion: ${reduced})`, async ({ page }) => {
    await page.emulateMedia({ reducedMotion: reduced ? "reduce" : "no-preference" })
    await page.addInitScript(() => {
      const animate = Element.prototype.animate
      Element.prototype.animate = function (keyframes, options) {
        const animation = animate.call(this, keyframes, options)
        if (this.classList.contains("promotion-panel")) {
          const previous = JSON.parse(sessionStorage.getItem("promo-reveal-test") ?? "null")
          sessionStorage.setItem(
            "promo-reveal-test",
            JSON.stringify({
              keyframes,
              options,
              count: (previous?.count ?? 0) + 1,
              status: "running",
            }),
          )
        }
        if (this.classList.contains("promotion-panel")) {
          for (const event of ["finish", "cancel"]) {
            animation.addEventListener(event, () => {
              const current = JSON.parse(sessionStorage.getItem("promo-reveal-test")!)
              current.status = event
              sessionStorage.setItem("promo-reveal-test", JSON.stringify(current))
            })
          }
        }
        return animation
      }
    })
    await page.goto(
      "/tests/visual/?surface=main&theme=dark&state=populated&onboarding=complete",
    )
    const panel = page.locator(".promotion-panel")
    await expect(panel).toBeVisible()
    const reveal = () =>
      page.evaluate(() => JSON.parse(sessionStorage.getItem("promo-reveal-test") ?? "null"))
    const initial = await reveal()
    expect(initial.count).toBe(1)
    expect(await panel.evaluate((node) => getComputedStyle(node).transformOrigin)).toBe(
      "0px 440px",
    )
    expect(initial.options.duration).toBe(reduced ? 100 : 180)
    expect(initial.options.easing).toBe("cubic-bezier(0.23, 1, 0.32, 1)")
    expect(initial.keyframes).toEqual(
      reduced
        ? [{ opacity: 0 }, { opacity: 1 }]
        : [
            { opacity: 0, transform: "scale(0.96)" },
            { opacity: 1, transform: "scale(1)" },
          ],
    )
    await expect.poll(async () => (await reveal()).status).toBe("finish")
    await expect(panel).toHaveCSS("opacity", "1")
    await expect(panel).toHaveCSS("transform", "none")
    await page.evaluate(() => {
      window.dispatchEvent(new Event("blur"))
      window.dispatchEvent(new Event("focus"))
    })
    expect((await reveal()).count).toBe(1)
  })
}

test("Teams animations and posters switch together between themes", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "light" })
  await page.goto(
    "/tests/visual/?surface=main&theme=light&scale=100&state=populated&onboarding=complete",
  )
  const panel = page.locator(".promotion-panel")
  await expect(panel).toBeVisible()
  const image = panel.locator(".promotion-media img")
  // Chromium can decode the WebP at its canvas size. This does not prove animation advances.
  const expectDecoded = async (theme: "light" | "dark") => {
    const source = new RegExp(`team-fix-${theme}.*\\.webp`)
    await expect
      .poll(() =>
        image.evaluate(async (node: HTMLImageElement) => {
          try {
            await node.decode()
            return {
              src: node.currentSrc,
              width: node.naturalWidth,
              height: node.naturalHeight,
            }
          } catch {
            return null
          }
        }),
      )
      .toEqual({ src: expect.stringMatching(source), width: 640, height: 300 })
  }
  await expectDecoded("light")
  await page.evaluate(() => {
    document.documentElement.dataset.theme = "dark"
  })
  await expectDecoded("dark")
  await expect(image).toHaveCSS("visibility", "visible")
  await page.evaluate(() => {
    document.documentElement.dataset.theme = "light"
  })
  await expect(image).toHaveAttribute("src", /team-fix-light.*\.webp/)
  // Reduced motion keeps the image element and shows the still poster in it.
  await page.emulateMedia({ reducedMotion: "reduce" })
  await expect(image).toHaveAttribute("src", /team-fix-light.*\.png/)
  await expect(image).toBeVisible()
  await page.evaluate(() => {
    delete document.documentElement.dataset.theme
  })
  await page.emulateMedia({ colorScheme: "dark" })
  await expect(image).toHaveAttribute("src", /team-fix-dark.*\.png/)
})

test("Teams plays the full animation and resumes it after reduced motion", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "light", reducedMotion: "no-preference" })
  await page.goto(
    "/tests/visual/?surface=main&theme=light&scale=100&state=populated&onboarding=complete&promoAge=0",
  )
  const launcher = page.getByRole("button", { name: "antiburn for teams", exact: true })
  await expect(launcher).toBeVisible({ timeout: 20_000 })
  await launcher.getByText("See how", { exact: true }).click()
  const image = page.locator(".promotion-media img")
  await expect(image).toHaveAttribute("src", /team-fix-light\.webp/)
  await image.evaluate((node: HTMLImageElement) => node.decode())
  const before = await image.screenshot()
  await expect.poll(() => image.screenshot()).not.toEqual(before)
  await page.emulateMedia({ reducedMotion: "reduce" })
  await expect(image).toHaveAttribute("src", /team-fix-light.*\.png/)
  await page.emulateMedia({ reducedMotion: "no-preference" })
  await expect(image).toHaveAttribute("src", /team-fix-light\.webp/)
  const resumed = await image.screenshot()
  await expect.poll(() => image.screenshot()).not.toEqual(resumed)
})

for (const theme of ["light", "dark"] as const) {
  test(`${theme}: Teams sidebar launcher reopens the promo and restores focus`, async ({
    page,
  }, testInfo) => {
    await page.emulateMedia({ colorScheme: theme })
    await page.addInitScript(() => {
      const animate = Element.prototype.animate
      window.sessionStorage.removeItem("manual-reveal")
      Element.prototype.animate = function (keyframes, options) {
        if (this.classList.contains("promotion-panel"))
          sessionStorage.setItem("manual-reveal", "yes")
        return animate.call(this, keyframes, options)
      }
    })
    await page.goto(
      `/tests/visual/?surface=main&theme=${theme}&scale=100&state=populated&onboarding=complete&promoAge=0`,
    )
    await expect(page.locator(".main-window")).toBeVisible({ timeout: 20_000 })
    await page.bringToFront()
    const panel = page.locator(".promotion-panel")
    await expect(panel).toBeHidden()
    const launcher = page.getByRole("button", { name: "antiburn for teams", exact: true })
    await expect(launcher).toBeVisible()
    await expect(
      launcher.getByText("Find fixes in your team’s past sessions.", {
        exact: false,
      }),
    ).toBeVisible()
    await expect(launcher.locator(".lucide-users")).toBeVisible()
    await expect(launcher.locator("img")).toHaveCount(0)
    const footer = page.locator(".sidebar-nav-footer")
    const settings = page.getByRole("button", { name: "Settings", exact: true })
    const launcherBox = await launcher.boundingBox()
    const settingsBox = await settings.boundingBox()
    expect(launcherBox!.y + launcherBox!.height).toBeLessThan(settingsBox!.y)
    expect(await launcher.evaluate((node) => node.scrollWidth <= node.clientWidth)).toBe(true)
    const card = page.locator(".promotion-launcher")
    const restSurface = await card.evaluate((node) => {
      const style = getComputedStyle(node)
      return { fill: style.backgroundColor, edge: style.boxShadow }
    })
    await expect(launcher.getByText("See how", { exact: true })).toBeVisible()
    expect(restSurface.fill).not.toBe("rgba(0, 0, 0, 0)")
    await launcher.hover()
    if (theme === "light") {
      await expect(card).not.toHaveCSS("background-color", restSurface.fill)
      await expect(card).not.toHaveCSS("box-shadow", restSurface.edge)
    }
    await expect(card).not.toHaveCSS("background-color", "rgba(0, 0, 0, 0)")
    await page.screenshot({ path: testInfo.outputPath(`${theme}-launcher-new.png`) })
    await launcher.focus()
    await page.keyboard.press("Enter")
    await expect(panel).toBeVisible()
    await expect(panel).toBeFocused()
    expect(await page.evaluate(() => sessionStorage.getItem("manual-reveal"))).toBeNull()
    await expect(
      panel.getByRole("heading", { name: "A time machine for AI.", exact: true }),
    ).toBeVisible()
    await expect(footer).toHaveCSS("visibility", "hidden")
    await page.keyboard.press("Escape")
    await expect(panel).toBeHidden()
    const reopened = page.getByRole("button", { name: "antiburn for teams", exact: true })
    await expect(reopened).toBeVisible()
    await expect(reopened).toBeFocused()
    await expect(page.getByRole("tab", { name: "Sessions", exact: true })).toHaveAttribute(
      "aria-selected",
      "true",
    )
    expect(
      await page.evaluate(() =>
        JSON.parse(localStorage.getItem("antiburn.promotions.launcher-opened.v1")!),
      ),
    ).toEqual(["antiburn-cloud@1"])
    await page.screenshot({ path: testInfo.outputPath(`${theme}-launcher-used.png`) })
    await page.reload()
    await expect(
      page.getByRole("button", { name: "antiburn for teams", exact: true }),
    ).toBeVisible()
    await page.getByRole("button", { name: "antiburn for teams", exact: true }).click()
    await expect(
      panel.getByRole("heading", { name: "A time machine for AI.", exact: true }),
    ).toBeVisible()
    await expect
      .poll(() => page.evaluate(() => sessionStorage.getItem("manual-reveal")))
      .toBe("yes")
  })
}

test("automatic viewing keeps the launcher and incomplete onboarding hides it", async ({
  page,
}) => {
  await page.goto("/tests/visual/?surface=main&state=populated&onboarding=complete")
  await expect(page.locator(".main-window")).toBeVisible({ timeout: 20_000 })
  await page.bringToFront()
  const panel = page.locator(".promotion-panel")
  await expect(panel).toBeVisible()
  await page.getByRole("button", { name: "Close promotion" }).click()
  await expect(
    page.getByRole("button", { name: "antiburn for teams", exact: true }),
  ).toBeVisible()
  expect(
    await page.evaluate(() => localStorage.getItem("antiburn.promotions.launcher-opened.v1")),
  ).toBeNull()
  await page.goto("/tests/visual/?surface=main&state=populated&onboarding=firstRun")
  await expect(page.locator(".main-window")).toBeVisible()
  const launcher = page.getByRole("button", { name: "antiburn for teams", exact: true })
  await expect(launcher).toHaveCount(0)
  await expect(
    page.getByRole("button", { name: "Hide antiburn for teams promotion" }),
  ).toHaveCount(0)
  await expect(panel).toBeHidden()
  expect(
    await page.evaluate(() => localStorage.getItem("antiburn.promotions.launcher-opened.v1")),
  ).toBeNull()
  expect(await page.evaluate((key) => sessionStorage.getItem(key), fixtureHistoryKey)).toBe(
    '["antiburn-cloud@1"]',
  )
})

test("an automatic announcement stays closed after reload without WebView seen history", async ({
  page,
}) => {
  await page.goto("/tests/visual/?surface=main&state=populated&onboarding=complete")
  const panel = page.locator(".promotion-panel")
  await expect(panel).toBeVisible()
  await page.getByRole("button", { name: "Close promotion" }).click()
  await expect
    .poll(() => page.evaluate((key) => sessionStorage.getItem(key), fixtureHistoryKey))
    .toBe('["antiburn-cloud@1"]')
  await page.evaluate(() => localStorage.clear())
  await page.reload()
  const launcher = page.getByRole("button", { name: "antiburn for teams", exact: true })
  await expect(launcher).toBeVisible()
  await expect(panel).toBeHidden()
  await launcher.click()
  await expect(panel).toBeVisible()
})

test("Teams is available without detected agents", async ({ page }) => {
  await page.goto("/tests/visual/?surface=main&state=empty&onboarding=complete&promoAge=0")
  const panel = page.locator(".promotion-panel")
  const launcher = page.getByRole("button", { name: "antiburn for teams", exact: true })
  await expect(launcher).toBeVisible()
  await expect(panel).toBeHidden()
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), fixtureHistoryKey),
  ).toBeNull()
  await launcher.click()
  await expect(panel).toBeVisible()
})

test("a failed seen write survives reload without repeating the announcement", async ({
  page,
}) => {
  const eligible = "/tests/visual/?surface=main&state=populated&onboarding=complete"
  const pendingKey = "antiburn.promotions.pending-seen.v1"
  const panel = page.locator('[data-promotion-id="antiburn-cloud"]')
  await page.goto(`${eligible}&promoSeenWrite=fail`)
  await expect(page.locator(".main-window")).toBeVisible({ timeout: 20_000 })
  await page.bringToFront()
  await expect(panel).toBeVisible()
  await expect
    .poll(() => page.evaluate((key) => localStorage.getItem(key), pendingKey))
    .toBe('["antiburn-cloud@1"]')
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), fixtureHistoryKey),
  ).toBeNull()
  await page.getByRole("button", { name: "Close promotion" }).click()

  await page.goto(eligible)
  await expect(page.locator(".main-window")).toBeVisible({ timeout: 20_000 })
  await page.bringToFront()
  await expect(
    page.getByRole("button", { name: "antiburn for teams", exact: true }),
  ).toBeVisible()
  await expect
    .poll(() => page.evaluate((key) => sessionStorage.getItem(key), fixtureHistoryKey))
    .toBe('["antiburn-cloud@1"]')
  await expect
    .poll(() => page.evaluate((key) => localStorage.getItem(key), pendingKey))
    .toBeNull()
  await expect(panel).toHaveCount(0)
})

test("Teams counts successful actions once per opening and keeps the opening origin", async ({
  page,
}) => {
  await page.goto(
    "/tests/visual/?surface=main&state=populated&onboarding=complete&fault=promotion-open",
  )
  const interactions = () => page.evaluate(() => window.__ANTIBURN_PROMOTION_INTERACTIONS__)
  const campaign = { kind: "promotionInteraction", campaign: "antiburn_cloud" }
  const automatic = { ...campaign, origin: "automatic" }
  const user = { ...campaign, origin: "user" }
  const signup = page.getByRole("button", { name: "Start for free" })
  await signup.click()
  await expect(page.getByText("Could not open the destination. Try again.")).toBeVisible()
  expect(await interactions()).toEqual([{ ...automatic, action: "announcement_viewed" }])

  await page.evaluate(() => {
    window.__ANTIBURN_VISUAL_FAULT__ = null
  })
  await page.getByRole("button", { name: "How it works" }).click()
  await signup.click()
  await signup.click()
  await page.getByRole("button", { name: "Close promotion" }).click()

  const launcher = page.getByRole("button", { name: "antiburn for teams", exact: true })
  await launcher.click()
  await signup.click()
  await page.keyboard.press("Escape")
  await launcher.hover()
  await page.getByRole("button", { name: "Hide antiburn for teams promotion" }).click()
  await expect(launcher).toHaveCount(0)
  expect(await interactions()).toEqual([
    { ...automatic, action: "announcement_viewed" },
    { ...automatic, action: "learn_more_activated" },
    { ...automatic, action: "primary_activated" },
    { ...automatic, action: "dismissed" },
    { ...user, action: "announcement_viewed" },
    { ...user, action: "primary_activated" },
    { ...user, action: "dismissed" },
    { ...user, action: "launcher_dismissed" },
  ])
})

test("Cloud-enabled builds exclude both Teams surfaces", async ({ page }) => {
  await page.goto(
    "/tests/visual/?surface=main&state=populated&onboarding=complete&onboardingCloud=enabled",
  )
  await expect(page.getByRole("button", { name: "Settings", exact: true })).toBeVisible()
  await expect(page.locator(".promotion-panel")).toHaveCount(0)
  await expect(
    page.getByRole("button", { name: "antiburn for teams", exact: true }),
  ).toHaveCount(0)
  await expect(page.getByRole("button", { name: /Claude Mod/ })).toHaveCount(0)
  expect(await page.evaluate(() => window.__ANTIBURN_PROMOTION_INTERACTIONS__ ?? [])).toEqual(
    [],
  )
})

for (const input of ["pointer", "keyboard"] as const) {
  test(`mini promo dismissal works with ${input} and survives reload`, async ({
    browserName,
    page,
  }) => {
    await page.setViewportSize({ width: 850, height: 640 })
    await page.goto(
      `/tests/visual/?surface=main&state=populated&onboarding=complete&${input === "pointer" ? "theme=dark&promoAge=0" : "theme=light&promoAge=0&usage=off"}`,
    )
    const navigation = page.getByRole("tablist", { name: "Main sections" })
    const launcher = page.getByRole("button", { name: "antiburn for teams", exact: true })
    const hide = page.getByRole("button", {
      name: "Hide antiburn for teams promotion",
      exact: true,
    })
    const usage = page.locator(".sidebar-usage-limits")
    const usageControl = usage.getByRole("button", {
      name: input === "pointer" ? /^Codex/ : "Pin usage limits",
    })
    const settings = page.getByRole("button", { name: "Settings", exact: true })
    await expect(launcher).toBeVisible()
    await expect(usageControl).toBeVisible()
    await expect(hide).toHaveCSS("opacity", "0")
    const [navigationBox, launcherBox, target, usageBox, settingsBox] = await Promise.all(
      [navigation, launcher, hide, usage, settings].map((locator) => locator.boundingBox()),
    )
    expect(launcherBox!.y + launcherBox!.height).toBeLessThanOrEqual(usageBox!.y)
    expect(usageBox!.y + usageBox!.height).toBeLessThan(settingsBox!.y)
    expect(target).toMatchObject({ width: 40, height: 40 })
    expect(target!.y + 0.1).toBeGreaterThanOrEqual(navigationBox!.y + navigationBox!.height)
    expect(target!.y + target!.height).toBeLessThanOrEqual(usageBox!.y)
    if (input === "pointer") {
      await launcher.hover()
      await expect(hide).toHaveCSS("opacity", "1")
      await hide.hover()
      await expect(hide).toHaveCSS("opacity", "1")
      expect(await launcher.boundingBox()).toEqual(launcherBox)
      const centerX = target!.x + target!.width / 2
      expect(target!.y + 1).toBeLessThan(launcherBox!.y)
      await settings.hover()
      await expect(hide).toHaveCSS("opacity", "0")
      await page.mouse.move(centerX, target!.y + 1)
      await expect(hide).toHaveCSS("opacity", "1")
      const glyph = await hide.locator("svg").boundingBox()
      const headerCenters = await launcher
        .locator(".promotion-launcher-header > span")
        .evaluateAll((nodes) =>
          nodes.map((node) => {
            const rect = node.getBoundingClientRect()
            return rect.y + rect.height / 2
          }),
        )
      expect(headerCenters).toHaveLength(2)
      for (const center of headerCenters)
        expect(center).toBeCloseTo(glyph!.y + glyph!.height / 2, 1)
      const rows = await launcher.evaluate((button) => {
        const [header, description] = Array.from(button.children, (child) =>
          child.getBoundingClientRect(),
        )
        const { lineHeight } = getComputedStyle(button)
        return {
          headerHeight: header!.height,
          lineHeight: parseFloat(lineHeight),
          headerWidth: header!.width,
          descriptionWidth: description!.width,
          descriptionTop: description!.y,
          descriptionHeight: description!.height,
          descriptionLineHeight: parseFloat(getComputedStyle(button.children[1]!).lineHeight),
        }
      })
      expect(rows.headerHeight).toBeCloseTo(rows.lineHeight, 1)
      expect(rows.descriptionWidth).toBe(rows.headerWidth)
      expect(target!.y + target!.height).toBeCloseTo(rows.descriptionTop, 1)
      expect(rows.descriptionHeight).toBeLessThan(rows.descriptionLineHeight * 2.5)
      const copyHits = await launcher
        .locator(".promotion-launcher-description")
        .evaluate((copy) => {
          const range = document.createRange()
          range.selectNodeContents(copy)
          return Array.from(range.getClientRects()).map(
            (rect) =>
              document
                .elementFromPoint(rect.right - 1, rect.y + rect.height / 2)
                ?.closest("button") === copy.closest("button"),
          )
        })
      expect(copyHits.length).toBeGreaterThan(0)
      expect(copyHits).not.toContain(false)
      await page.mouse.click(centerX, target!.y + target!.height / 2)
    } else {
      const tab = browserName === "webkit" && process.platform === "darwin" ? "Alt+Tab" : "Tab"
      await navigation.getByRole("tab", { selected: true }).focus()
      await page.keyboard.press(tab)
      await expect(launcher).toBeFocused()
      await page.keyboard.press(tab)
      await expect(hide).toBeFocused()
      await expect(hide).toHaveCSS("opacity", "1")
      await page.keyboard.press(tab)
      await expect(usageControl).toBeFocused()
      await page.keyboard.press(tab)
      await expect(settings).toBeFocused()
      await hide.focus()
      await page.keyboard.press("Enter")
      await expect(settings).toBeFocused()
    }
    await expect(launcher).toHaveCount(0)
    await expect(page.locator(".promotion-panel")).toHaveCount(0)
    expect(await usage.boundingBox()).toEqual(usageBox)
    expect(await settings.boundingBox()).toEqual(settingsBox)
    await page.goto("/tests/visual/?surface=main&state=populated&onboarding=complete")
    await expect(settings).toBeVisible()
    await expect(launcher).toHaveCount(0)
    await expect(page.locator(".promotion-panel")).toHaveCount(0)
    expect(
      await page.evaluate(() => sessionStorage.getItem("antiburn.fixture.retired-promotions")),
    ).toBe('["antiburn-cloud"]')
  })
}

test.describe("mini promo dismissal without hover", () => {
  test.use({ hasTouch: true, isMobile: true })

  test("keeps the dismiss button visible at rest", async ({ page }) => {
    await page.goto(
      "/tests/visual/?surface=main&state=populated&onboarding=complete&promoAge=0",
    )
    const hide = page.getByRole("button", {
      name: "Hide antiburn for teams promotion",
      exact: true,
    })
    expect(await page.evaluate(() => matchMedia("(hover: none)").matches)).toBe(true)
    await expect(hide).toHaveCSS("opacity", "1")
    await hide.tap()
    await expect(hide).toHaveCount(0)
  })
})

import { fileURLToPath } from "node:url"
import { expect, test } from "@playwright/test"

for (const appearance of ["Dials", "Bars"] as const) {
  test(`${appearance}: the labeled pin row and first meter share a stable slot`, async ({
    page,
  }) => {
    await page.addInitScript(() => {
      const animate = Element.prototype.animate
      Element.prototype.animate = function (frames, options) {
        const trigger = this.parentElement
        if (
          trigger?.matches(".sidebar-usage-limits [data-usage-limits-trigger]") &&
          trigger.firstElementChild === this
        ) {
          const marks = document.documentElement.dataset
          const fades = JSON.parse(marks.usageFades ?? "[]") as unknown[]
          marks.usageFades = JSON.stringify([...fades, { frames, options }])
        }
        return animate.call(this, frames, options)
      }
    })
    await page.goto(
      "/tests/visual/?surface=main&state=populated&onboarding=complete&promoAge=0",
    )
    const promo = page.getByRole("button", { name: "antiburn for teams", exact: true })
    const usage = page.locator(".sidebar-usage-limits")
    const meter = usage.getByRole("button", { name: /^Codex/ })
    const empty = usage.getByRole("button", { name: "Pin usage limits" })
    const label = empty.getByText("Pin usage limits")
    const icon = empty.locator("svg")
    const settings = page.getByRole("button", { name: "Settings", exact: true })
    const dialog = page.getByRole("dialog", { name: "Usage limits" })
    const close = dialog.getByRole("button", { name: "Close usage limits" })
    const boxes = () =>
      Promise.all([promo.boundingBox(), usage.boundingBox(), settings.boundingBox()])
    const fades = async () => {
      // Read the log after any fade queued by Close has had a frame to start.
      await page.evaluate(
        () => new Promise<void>((resolve) => requestAnimationFrame(() => resolve())),
      )
      return page.locator("html").getAttribute("data-usage-fades")
    }
    const fade = {
      frames: [{ opacity: 0.6 }, { opacity: 1 }],
      options: { duration: 100, easing: "cubic-bezier(0.23, 1, 0.32, 1)" },
    }

    await expect(promo).toBeVisible()
    await meter.click()
    await dialog.getByRole("radio", { name: appearance }).click()
    await close.click()
    await expect(meter).toBeFocused()
    expect(await fades()).toBeNull()
    const originalBoxes = await boxes()

    await meter.click()
    await dialog.getByRole("button", { name: /^Unpin Codex/ }).click()
    await close.click()
    await expect(empty).toBeFocused()
    await expect(label).toBeVisible()
    expect(await boxes()).toEqual(originalBoxes)
    await expect.poll(fades).toBe(JSON.stringify([fade]))
    const emptyBox = await empty.boundingBox()
    expect(emptyBox).toMatchObject({ width: originalBoxes[1]!.width, height: 40 })
    const restingInk = await label.evaluate((node) => getComputedStyle(node).color)
    const labelBox = await label.boundingBox()
    const restingFill = "rgba(0, 0, 0, 0)"
    const hoverFill = "rgba(0, 0, 0, 0.04)"
    const hoverFace = (property: string) =>
      empty.evaluate(
        (node, property) => getComputedStyle(node, "::before").getPropertyValue(property),
        property,
      )
    const targetEdge = { x: emptyBox!.width - 8, y: 2 }
    await expect(settings).toHaveCSS("height", "28px")
    await expect(page.locator('.main-window-sidebar [role="tab"]').first()).toHaveCSS(
      "height",
      "28px",
    )
    expect(await hoverFace("height")).toBe("28px")
    expect(await hoverFace("margin-block-start")).toBe("6px")
    expect(await hoverFace("margin-block-end")).toBe("6px")
    expect(await hoverFace("background-color")).toBe(restingFill)
    await empty.hover({ position: targetEdge })
    expect(await hoverFace("transition-property")).toBe("background-color")
    expect(await hoverFace("transition-duration")).toBe("0.12s")
    expect(await hoverFace("transition-timing-function")).toBe("ease-out")
    await expect.poll(() => hoverFace("background-color")).toBe(hoverFill)
    await expect(empty).toHaveCSS("background-color", restingFill)
    await expect(label).toHaveCSS("color", restingInk)
    await expect(icon).toHaveCSS("rotate", "none")
    await expect(icon).toHaveCSS("transform", "none")
    await expect(icon).toHaveCSS("transition-duration", "0s")
    await expect(icon).toHaveCSS("color", restingInk)
    expect(await empty.boundingBox()).toEqual(emptyBox)
    expect(await label.boundingBox()).toEqual(labelBox)
    await page.mouse.move(2, 2)
    await expect.poll(() => hoverFace("background-color")).toBe(restingFill)

    const pin = dialog.getByRole("button", { name: /^Pin Codex/ }).first()
    const unpin = dialog.getByRole("button", { name: /^Unpin Codex/ })
    await empty.hover({ position: targetEdge })
    const sidebarPinBox = await icon.boundingBox()
    await page.mouse.down()
    await expect(empty).toHaveCSS("opacity", "1")
    await expect.poll(() => hoverFace("background-color")).toBe(hoverFill)
    expect(await icon.boundingBox()).toEqual(sidebarPinBox)
    await page.mouse.up()
    await expect(dialog).toBeVisible()

    await pin.hover()
    const dialogPinBox = await pin.locator("svg").boundingBox()
    await page.mouse.down()
    await expect(pin).toHaveCSS("opacity", "1")
    await expect(pin).toHaveCSS("transition-property", "background-color")
    expect(await pin.locator("svg").boundingBox()).toEqual(dialogPinBox)
    await page.mouse.up()
    await expect(unpin).toHaveAttribute("aria-pressed", "true")
    expect(await unpin.locator("svg").boundingBox()).toEqual(dialogPinBox)
    await close.click()
    await expect(meter).toBeFocused()
    expect(await boxes()).toEqual(originalBoxes)
    await expect.poll(fades).toBe(JSON.stringify([fade, fade]))

    await meter.click()
    await unpin.click()
    await close.press("Enter")
    await expect(empty).toBeFocused()
    await empty.press("Enter")
    await pin.click()
    await page.keyboard.press("Escape")
    await expect(meter).toBeFocused()
    await meter.click()
    await unpin.click()
    await page.mouse.click(2, 2)
    await expect(empty).toBeFocused()
    await page.emulateMedia({ reducedMotion: "reduce" })
    await empty.hover()
    expect(await hoverFace("transition-property")).toBe("none")
    expect(await hoverFace("background-color")).toBe(hoverFill)
    await empty.click()
    await pin.click()
    await close.click()
    await expect(meter).toBeFocused()
    expect(await boxes()).toEqual(originalBoxes)
    expect(await fades()).toBe(JSON.stringify([fade, fade]))
  })
}

test("the last-unpin fade starts with the empty pin visible and focused", async ({ page }) => {
  await page.goto("/tests/visual/?surface=main&state=populated&onboarding=complete&promoAge=0")
  const usage = page.locator(".sidebar-usage-limits")
  const dialog = page.getByRole("dialog", { name: "Usage limits" })
  const empty = usage.locator(".sidebar-pin-usage")
  await page.getByRole("button", { name: "Hide antiburn for teams promotion" }).press("Enter")
  await expect(
    page.getByRole("button", { name: "antiburn for teams", exact: true }),
  ).toHaveCount(0)
  await usage.getByRole("button", { name: /^Codex/ }).click()
  await dialog.getByRole("button", { name: /^Unpin Codex/ }).click()
  await empty.locator("svg").evaluate((icon) => {
    const button = icon.closest("button")!
    const animate = icon.animate.bind(icon)
    icon.animate = (frames, options) => {
      const visible = getComputedStyle(button).opacity === "1"
      button.dataset.fadeStart = `${visible}:${document.activeElement === button}`
      return animate(frames, options)
    }
  })

  await dialog.getByRole("button", { name: "Close usage limits" }).click()

  await expect(empty).toHaveAttribute("data-fade-start", "true:true")
})

test("the empty pin reveals from the left when the sidebar promo is dismissed", async ({
  page,
}) => {
  await page.goto(
    "/tests/visual/?surface=main&state=populated&onboarding=complete&promoAge=0&usage=off",
  )
  const launcher = page.getByRole("button", { name: "antiburn for teams", exact: true })
  const empty = page.getByRole("button", { name: "Pin usage limits" })
  const icon = empty.locator("svg")
  const label = empty.getByText("Pin usage limits")
  const labelFits = () =>
    label.evaluate((node) => node.clientWidth > 0 && node.clientWidth >= node.scrollWidth)
  const settings = page.getByRole("button", { name: "Settings", exact: true })
  await expect(launcher).toBeVisible()
  await expect(label).toHaveCSS("opacity", "1")
  const left = (await icon.boundingBox())!.x
  await page.getByRole("button", { name: "Hide antiburn for teams promotion" }).press("Enter")
  await expect(launcher).toHaveCount(0)
  await expect(settings).toBeFocused()
  await expect(empty).toHaveCSS("opacity", "0")

  await settings.hover()
  await expect(empty).toHaveCSS("opacity", "1")
  await expect(icon).toHaveCSS("opacity", "0.4")
  await expect(label).toHaveCSS("max-inline-size", "0px")
  const idleBox = await empty.boundingBox()
  await empty.hover()
  await expect(label).toHaveCSS("opacity", "1")
  await expect.poll(labelFits).toBe(true)
  expect(
    await empty.evaluate((node) => getComputedStyle(node, "::before").backgroundColor),
  ).toBe("rgba(0, 0, 0, 0)")
  expect(await empty.boundingBox()).toEqual(idleBox)
  expect((await icon.boundingBox())!.x).toBe(left)

  await page.mouse.move(1000, 50)
  await expect(empty).toHaveCSS("opacity", "0")
  await page.keyboard.press("Shift+Tab")
  await expect(empty).toBeFocused()
  await expect(label).toHaveCSS("opacity", "1")
  await expect(label).toHaveCSS("transition-duration", "0s")
  await empty.press("Enter")
  await expect(page.getByRole("dialog", { name: "Usage limits" })).toBeVisible()
  await page.keyboard.press("Escape")
  await settings.focus()
  await page.emulateMedia({ reducedMotion: "reduce" })
  await settings.hover()
  await empty.hover()
  expect(await labelFits()).toBe(true)
})

for (const theme of ["light", "dark"] as const) {
  test(`sidebar usage modal and empty pin control in ${theme}`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: theme })
    await page.goto(`/tests/visual/?surface=main&theme=${theme}&onboarding=complete`)
    await page.getByRole("button", { name: "Close promotion" }).click()
    const trigger = page.locator("[data-usage-limits-trigger]").first()
    await expect(trigger).toBeVisible()
    await trigger.click()
    const dialog = page.getByRole("dialog", { name: "Usage limits" })
    await expect(dialog).toBeVisible()
    await expect(dialog).toBeFocused()
    await expect
      .poll(() =>
        dialog.evaluate((node) => getComputedStyle(node, "::backdrop").backgroundColor),
      )
      .toBe(theme === "light" ? "rgba(0, 0, 0, 0.1)" : "rgba(0, 0, 0, 0.24)")
    await page.screenshot({
      path: fileURLToPath(
        new URL(
          `../../../../.agent-artifacts/reviews/usage-modal-scrim-${theme}.png`,
          import.meta.url,
        ),
      ),
    })
    await expect(page.getByRole("tooltip")).toHaveCount(0)
    await page.keyboard.press("Tab")
    await expect(page.getByRole("button", { name: "Refresh usage limits" })).toBeFocused()
    await page.getByRole("radio", { name: "Bars" }).click()
    await expect(page.locator(".grid-cols-2")).toBeVisible()
    await page.getByRole("button", { name: "Refresh usage limits" }).click()
    await expect(dialog.getByRole("status")).toContainText("Usage limits refreshed.")
    const first = page.getByRole("button", { name: "Refresh usage limits" })
    await first.focus()
    await page.keyboard.press("Shift+Tab")
    await expect(
      dialog.getByRole("button", { name: /^(Unpin|Pin) Codex/ }).last(),
    ).toBeFocused()
    await page.keyboard.press("Escape")
    await expect(dialog).not.toBeVisible()
    await expect(trigger).toBeFocused()
    await expect(page.locator('[data-testid="usage-bar-notch"]').first()).toBeVisible()
    await trigger.hover()
    await expect(page.getByRole("tooltip")).toContainText("% pace")
    await expect(page.locator(".ui-tooltip")).toHaveAttribute("data-side", "top")
    await page.locator(".ui-tooltip").screenshot({
      path: fileURLToPath(
        new URL(
          `../../../../.agent-artifacts/reviews/usage-tooltip-${theme}.png`,
          import.meta.url,
        ),
      ),
    })
    await trigger.click()
    const bounds = (await dialog.boundingBox())!
    await page.mouse.move(bounds.x + 30, bounds.y + 30)
    await page.mouse.down()
    await page.mouse.move(2, 2)
    await page.mouse.up()
    await expect(dialog).toBeVisible()
    await page.mouse.click(2, 2)
    await expect(dialog).not.toBeVisible()
    await trigger.click()
    await page.getByRole("button", { name: /^Unpin Codex/ }).click()
    await page.getByRole("button", { name: "Close usage limits" }).click()
    const empty = page.getByRole("button", { name: "Pin usage limits" })
    await expect(empty).toBeFocused()
    await expect(empty).toHaveCSS("opacity", "1")
    await page.screenshot({
      path: fileURLToPath(
        new URL(
          `../../../../.agent-artifacts/reviews/sidebar-usage-${theme}-empty.png`,
          import.meta.url,
        ),
      ),
    })
    await empty.click()
    await page.screenshot({
      path: fileURLToPath(
        new URL(
          `../../../../.agent-artifacts/reviews/sidebar-usage-${theme}-modal.png`,
          import.meta.url,
        ),
      ),
    })
    await page.setViewportSize({ width: 800, height: 600 })
    await expect(dialog).toBeInViewport()
    await page.emulateMedia({ reducedMotion: "reduce" })
    await page.getByRole("button", { name: "Close usage limits" }).click()
    await expect(empty).toBeFocused()
  })
}

for (const theme of ["light", "dark"] as const) {
  for (const usage of ["off", "on"] as const) {
    test(`empty usage ${usage} approval capture in ${theme}`, async ({ page }) => {
      await page.emulateMedia({ colorScheme: theme, reducedMotion: "reduce" })
      await page.addInitScript(() =>
        sessionStorage.setItem(
          "antiburn.fixture.native-promotion-history",
          '["antiburn-cloud@1"]',
        ),
      )
      await page.goto(`/tests/visual/?surface=main&state=empty&theme=${theme}&usage=${usage}`)
      const trigger = page.getByRole("button", { name: "Pin usage limits" })
      await trigger.focus()
      await trigger.press("Enter")
      const dialog = page.getByRole("dialog", { name: "Usage limits" })
      await expect(
        dialog.getByRole("heading", {
          name: usage === "off" ? "See your usage limits" : "Your limits will appear here",
        }),
      ).toBeVisible()
      await expect(dialog.getByRole("radio", { name: "Dials" })).toHaveCount(0)
      await expect(
        dialog.getByRole("button", {
          name: usage === "off" ? "Enable live usage" : "Check again",
        }),
      ).toBeVisible()
      await page.mouse.move(1000, 50)
      await dialog.screenshot({
        path: fileURLToPath(
          new URL(
            `../../../../.agent-artifacts/reviews/usage-empty-${usage}-${theme}.png`,
            import.meta.url,
          ),
        ),
      })
    })
  }
}

test("resizing with usage limits open does not leave promotions blocked", async ({ page }) => {
  await page.setViewportSize({ width: 1100, height: 800 })
  await page.goto("/tests/visual/?surface=main&theme=light&onboarding=complete")
  await page.getByRole("button", { name: "Close promotion" }).click()
  await page.locator("[data-usage-limits-trigger]").first().click()
  await expect(page.getByRole("dialog", { name: "Usage limits" })).toBeVisible()
  await page.setViewportSize({ width: 680, height: 800 })
  await expect(page.getByRole("dialog", { name: "Usage limits" })).toHaveCount(0)
  await page.setViewportSize({ width: 1100, height: 800 })
  await page.locator(".promotion-launcher").click()
  await expect(page.getByRole("button", { name: "Close promotion" })).toBeVisible()
})

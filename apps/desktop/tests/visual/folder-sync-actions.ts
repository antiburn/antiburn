import type { Locator } from "@playwright/test"

/** Click next to the folder icon to detect overlap with its tooltip trigger. */
export async function clickDisclosureEdge(disclosure: Locator) {
  const position = await disclosure.evaluate((button) => ({
    x: button.clientWidth - 2,
    y: button.clientHeight / 2,
  }))
  await disclosure.click({ position, timeout: 2_000 })
}

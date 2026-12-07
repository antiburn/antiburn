import { expect, it } from "vitest"
import { projectSyncConsent } from "./cloudProjectRoutes"

const target = { accountId: "account", destinationId: "team" }

it("keeps the saved choices of the destination when a save replaces the map", () => {
  const consent = projectSyncConsent(
    target,
    [],
    [],
    { website: true },
    { choices: { studio: true, docs: false } },
  )
  expect(consent.projectChoices).toEqual({ studio: true, docs: false, website: true })
})

it.each([
  ["sends to the default destination", true],
  ["turns off", false],
])("drops a saved opt-in that a staged choice %s", (_, selected) => {
  const consent = projectSyncConsent(
    target,
    [],
    [],
    { website: true },
    {
      choices: { studio: true, docs: false },
      staged: { choices: { studio: selected }, destinationFor: () => "personal" },
    },
  )
  expect(consent.projectChoices).toEqual({ docs: false, website: true })
})

it("lets a new choice replace a saved choice for the same group", () => {
  const consent = projectSyncConsent(
    target,
    [],
    [],
    { docs: true },
    { choices: { docs: false } },
  )
  expect(consent.projectChoices).toEqual({ docs: true })
})

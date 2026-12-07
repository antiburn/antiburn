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
  ["sends to the default destination", true, { docs: false, website: true }],
  ["turns off", false, { studio: false, docs: false, website: true }],
])("updates a saved opt-in that a staged choice %s", (_, selected, expected) => {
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
  expect(consent.projectChoices).toEqual(expected)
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

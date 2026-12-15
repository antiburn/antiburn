import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, expect, it, vi } from "vitest"
import { appInfoStore } from "../lib/appInfoStore"
import { emptyCloudSnapshot } from "../lib/cloud"
import type { AppInfo, OnboardingState } from "../lib/ipc"
import { DesktopOnboardingEntry } from "./DesktopOnboardingEntry"

const invoke = vi.hoisted(() => vi.fn())
const rendererGeneration = 42
vi.mock("@tauri-apps/api/core", () => ({ invoke, isTauri: () => true }))
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => {} }))

const info: AppInfo = {
  appVersion: "0.1.0",
  cloudEnabled: false,
  debugBuild: false,
  arch: "aarch64",
  pricingCatalogVersion: "synthetic",
  schemaVersion: 1,
  dataDir: "/Example/State",
  indexedSessions: 0,
  databaseBytes: 0,
  updatesSupported: false,
  analyticsSupported: false,
  analyticsEnvironmentDisabled: false,
  analyticsOperator: null,
}

function commands(
  cloudEnabled: boolean,
  initial: OnboardingState = "checks",
  cloudState: "offline" | "waiting" | "unavailable" = "offline",
) {
  let state = initial
  invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    switch (command) {
      case "app_info":
        return { ...info, cloudEnabled }
      case "get_onboarding_state":
        return state
      case "set_onboarding_state":
        if (args?.generation !== rendererGeneration) {
          throw new Error("This setup window has been replaced.")
        }
        state = args?.state as OnboardingState
        return state
      case "get_onboarding_window_visible":
        return true
      case "hud_island_available":
        return false
      case "cloud_status":
        return {
          ...emptyCloudSnapshot,
          authEnabled: cloudState !== "unavailable",
          status: cloudState === "unavailable" ? "idle" : cloudState,
        }
      case "get_agent_integrations":
        return []
      case "note_interaction":
        return null
      default:
        throw new Error(`Unexpected synthetic command: ${command}`)
    }
  })
}

beforeEach(() => {
  vi.clearAllMocks()
  appInfoStore.set(null)
  vi.stubGlobal("__ANTIBURN_WINDOW_GENERATION__", rendererGeneration)
  vi.stubGlobal("matchMedia", () => ({
    matches: true,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  }))
})
afterEach(() => vi.unstubAllGlobals())

it.each(["checks", "cloud", "cloudUnavailable"] as const)(
  "keeps ordinary builds local when resuming %s",
  async (step) => {
    commands(false, step)
    render(<DesktopOnboardingEntry />)
    const done = await screen.findByRole("button", { name: "Done" })
    await waitFor(() => expect(done).toBeEnabled())
    fireEvent.click(done)
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_onboarding_state", {
        state: "completed",
        generation: rendererGeneration,
      }),
    )
    expect(screen.queryByRole("button", { name: "Set up Sync" })).not.toBeInTheDocument()
    expect(invoke.mock.calls.some(([command]) => command.startsWith("cloud_"))).toBe(false)
  },
)

it.each(["offline", "waiting", "unavailable"] as const)(
  "finishes locally when Cloud setup is %s",
  async (cloudState) => {
    commands(true, "checks", cloudState)
    render(<DesktopOnboardingEntry />)
    const next = await screen.findByRole("button", { name: "Continue" })
    await waitFor(() => expect(next).toBeEnabled())
    fireEvent.click(next)
    fireEvent.click(await screen.findByRole("button", { name: "Set up Sync" }))
    expect(await screen.findByRole("main", { name: "Antiburn sync setup" })).toBeVisible()
    if (cloudState !== "unavailable") {
      if (cloudState === "waiting") {
        expect(await screen.findByRole("button", { name: "Cancel sign-in" })).toBeVisible()
      } else {
        expect(
          await screen.findByRole("heading", { name: "Cannot connect to Antiburn" }),
        ).toBeVisible()
        expect(screen.getByRole("button", { name: "Check again" })).toBeEnabled()
      }
      expect(screen.queryByRole("button", { name: "Continue locally" })).not.toBeInTheDocument()
      expect(screen.queryByRole("button", { name: "Done" })).not.toBeInTheDocument()
      fireEvent.click(screen.getByRole("button", { name: "Back" }))
      fireEvent.click(await screen.findByRole("button", { name: "Use locally for now" }))
      expect(invoke.mock.calls.some(([command]) => command === "cloud_cancel")).toBe(false)
      expect(invoke).toHaveBeenCalledWith("note_interaction", {
        interaction: { kind: "onboardingActionTaken", screen: "cloud", action: "use_locally" },
      })
    } else {
      expect(
        await screen.findByRole("heading", { name: "Sign-in is unavailable" }),
      ).toBeVisible()
      await waitFor(() =>
        expect(screen.getByRole("button", { name: "Learn more" })).toBeEnabled(),
      )
      fireEvent.click(screen.getByRole("button", { name: "Done" }))
    }
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_onboarding_state", {
        state: "completed",
        generation: rendererGeneration,
      }),
    )
    expect(await screen.findByRole("status")).toHaveTextContent("Opening Sessions")
  },
)

it("enables Cloud setup only after native build information confirms the feature", async () => {
  commands(true)
  let resolve!: (value: AppInfo) => void
  const native = invoke.getMockImplementation()!
  invoke.mockImplementation((command: string, args?: Record<string, unknown>) =>
    command === "app_info"
      ? new Promise<AppInfo>((done) => {
          resolve = done
        })
      : native(command, args),
  )
  render(<DesktopOnboardingEntry />)
  const done = await screen.findByRole("button", { name: "Done" })
  await waitFor(() => expect(done).toBeEnabled())
  expect(invoke.mock.calls.some(([command]) => command.startsWith("cloud_"))).toBe(false)
  await act(async () => resolve({ ...info, cloudEnabled: true }))
  expect(screen.getByRole("button", { name: "Continue" })).toBeEnabled()
  expect(invoke).not.toHaveBeenCalledWith("set_onboarding_state", expect.anything())
})

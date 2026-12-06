import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import type { PromotionReadiness } from "../ipc"

const legacyKey = "antiburn.promotions.seen.v1"
const pendingKey = "antiburn.promotions.pending-seen.v1"
const readiness = (manual: boolean, automatic: boolean): PromotionReadiness => ({
  manual,
  automatic,
  seenPromotions: [],
  retiredPromotions: [],
  claudeModInstalled: false,
  cloudEnabled: false,
})

const native = vi.hoisted(() => ({
  readiness: vi.fn(),
  save: vi.fn(),
  hasShell: vi.fn(),
  changed: undefined as (() => void) | undefined,
  stop: vi.fn(),
}))
vi.mock("../ipc", () => ({
  getMainWindowVisible: async () => true,
  onMainWindowVisibilityChanged: async () => () => {},
  getPromotionReadiness: native.readiness,
  markPromotionsSeen: native.save,
  hasShell: native.hasShell,
  onOnboardingChanged: async (listener: () => void) => {
    native.changed = listener
    return native.stop
  },
}))
beforeEach(() => {
  vi.resetModules()
  native.readiness.mockReset().mockResolvedValue(readiness(true, false))
  native.save.mockReset().mockResolvedValue(undefined)
  native.hasShell.mockReset().mockReturnValue(true)
  native.stop.mockReset()
})
afterEach(() => localStorage.clear())
describe("promotion environment", () => {
  it("permits deliberate opens while automatic display waits for native eligibility", async () => {
    const { promotionEnvironment: env } = await import("./promotionEnvironment")
    expect(env.isManualReady()).toBe(false)
    expect(await env.loadReady()).toEqual(readiness(true, false))
    expect(env.isManualReady()).toBe(true)
    const listener = vi.fn()
    const stop = await env.onReady(listener)
    expect(native.readiness).toHaveBeenCalledOnce()
    native.readiness.mockResolvedValue(readiness(true, true))
    window.dispatchEvent(new Event("focus"))
    await vi.waitFor(() => expect(listener).toHaveBeenLastCalledWith(readiness(true, true)))
    native.readiness.mockResolvedValue(readiness(false, false))
    native.changed!()
    expect(env.isManualReady()).toBe(false)
    await vi.waitFor(() => expect(listener).toHaveBeenLastCalledWith(readiness(false, false)))
    stop()
    expect(native.stop).toHaveBeenCalledOnce()
    const calls = native.readiness.mock.calls.length
    window.dispatchEvent(new Event("focus"))
    expect(native.readiness).toHaveBeenCalledTimes(calls)
  })
  it("fails closed when eligibility cannot load", async () => {
    native.readiness.mockRejectedValue(new Error("unavailable"))
    const { promotionEnvironment: env } = await import("./promotionEnvironment")
    expect(await env.loadReady()).toEqual({
      ...readiness(false, false),
      retiredPromotions: null,
      cloudEnabled: null,
    })
    expect(env.isManualReady()).toBe(false)
  })
  it("does not apply an old eligible response after onboarding resets", async () => {
    let resolve!: (value: PromotionReadiness) => void
    native.readiness.mockReturnValueOnce(
      new Promise((done) => {
        resolve = done
      }),
    )
    const { promotionEnvironment: env } = await import("./promotionEnvironment")
    const old = env.loadReady()
    native.readiness.mockResolvedValue(readiness(false, false))
    expect(await env.loadReady()).toEqual(readiness(false, false))
    resolve(readiness(true, true))
    expect(await old).toBeUndefined()
    expect(env.isManualReady()).toBe(false)
  })
  it("keeps current readiness when a focus refresh supersedes an in-flight load", async () => {
    const { promotionEnvironment: env } = await import("./promotionEnvironment")
    await env.loadReady()
    const listener = vi.fn()
    const stop = await env.onReady(listener)
    let oldResult!: (value: PromotionReadiness) => void
    let focusResult!: (value: PromotionReadiness) => void
    native.readiness
      .mockReturnValueOnce(
        new Promise((resolve) => {
          oldResult = resolve
        }),
      )
      .mockReturnValueOnce(
        new Promise((resolve) => {
          focusResult = resolve
        }),
      )

    const old = env.loadReady()
    window.dispatchEvent(new Event("focus"))
    oldResult(readiness(false, false))
    expect(await old).toBeUndefined()
    expect(env.isManualReady()).toBe(true)
    expect(listener).not.toHaveBeenCalled()

    focusResult(readiness(true, true))
    await vi.waitFor(() =>
      expect(listener).toHaveBeenCalledExactlyOnceWith(readiness(true, true)),
    )
    stop()
  })
  it("does not publish a superseded subscription response over a newer initial load", async () => {
    let resolve!: (value: PromotionReadiness) => void
    native.readiness.mockReturnValueOnce(
      new Promise((done) => {
        resolve = done
      }),
    )
    const { promotionEnvironment: env } = await import("./promotionEnvironment")
    const listener = vi.fn()
    const stop = await env.onReady(listener)
    window.dispatchEvent(new Event("focus"))
    native.readiness.mockResolvedValue(readiness(true, true))
    expect(await env.loadReady()).toEqual(readiness(true, true))
    resolve(readiness(true, true))
    await new Promise((done) => setTimeout(done, 0))
    expect(listener).not.toHaveBeenCalled()
    expect(env.isManualReady()).toBe(true)
    stop()
  })
  it("keeps past revisions and absent campaigns during migration and clears the legacy key after commit", async () => {
    const keys = ["claude-mod@1", "other@1", "claude-mod@2"]
    const raw = JSON.stringify([...keys, null, "bad@0", "bad@9007199254740992", "bad@1\n"])
    localStorage.setItem(legacyKey, raw)
    let commit!: () => void
    native.save.mockReturnValueOnce(
      new Promise<void>((resolve) => {
        commit = resolve
      }),
    )
    const { promotionEnvironment: env } = await import("./promotionEnvironment")

    expect(env.restoreLegacySeen()).toEqual(keys)
    expect(native.save).toHaveBeenCalledExactlyOnceWith(keys)
    expect(localStorage.getItem(legacyKey)).toBe(raw)
    commit()
    await vi.waitFor(() => expect(localStorage.getItem(legacyKey)).toBeNull())
  })

  it("retries a failed legacy merge on focus without disturbing launcher history", async () => {
    localStorage.setItem(legacyKey, '["claude-mod@1"]')
    native.save.mockRejectedValueOnce(new Error("write failed"))
    const { promotionEnvironment: env } = await import("./promotionEnvironment")
    env.writeLauncherOpened('["claude-mod@2"]')
    expect(env.restoreLegacySeen()).toEqual(["claude-mod@1"])
    const stop = await env.onReady(vi.fn())
    expect(localStorage.getItem(legacyKey)).not.toBeNull()

    window.dispatchEvent(new Event("focus"))
    await vi.waitFor(() => expect(localStorage.getItem(legacyKey)).toBeNull())
    expect(native.save.mock.calls).toEqual([[["claude-mod@1"]], [["claude-mod@1"]]])
    expect(env.readLauncherOpened()).toBe('["claude-mod@2"]')
    stop()
  })

  it("retries a failed presentation write and merges pairs queued during the failed write", async () => {
    native.save.mockRejectedValueOnce(new Error("write failed"))
    const { promotionEnvironment: env } = await import("./promotionEnvironment")
    const stop = await env.onReady(vi.fn())
    env.writeSeen("claude-mod@1")
    env.writeSeen("other@1")
    await Promise.resolve()
    window.dispatchEvent(new Event("focus"))
    await vi.waitFor(() =>
      expect(native.save.mock.calls).toEqual([
        [["claude-mod@1"]],
        [["claude-mod@1", "other@1"]],
      ]),
    )
    expect(localStorage.getItem(legacyKey)).toBeNull()
    stop()
  })

  it("restores a failed presentation write on relaunch and clears it only after commit", async () => {
    native.save.mockRejectedValueOnce(new Error("write failed"))
    const { promotionEnvironment: initial } = await import("./promotionEnvironment")
    initial.writeSeen("claude-mod@1")
    await Promise.resolve()
    expect(localStorage.getItem(pendingKey)).toBe('["claude-mod@1"]')

    vi.resetModules()
    let commit!: () => void
    native.save.mockReturnValueOnce(new Promise<void>((resolve) => (commit = resolve)))
    const { promotionEnvironment: relaunched } = await import("./promotionEnvironment")
    expect(relaunched.restoreLegacySeen()).toEqual(["claude-mod@1"])
    expect(native.save.mock.calls).toEqual([[["claude-mod@1"]], [["claude-mod@1"]]])
    expect(localStorage.getItem(pendingKey)).toBe('["claude-mod@1"]')

    commit()
    await vi.waitFor(() => expect(localStorage.getItem(pendingKey)).toBeNull())
  })

  it("ignores malformed legacy storage and preserves browser-only history", async () => {
    const { promotionEnvironment: env } = await import("./promotionEnvironment")
    localStorage.setItem(legacyKey, "invalid JSON")
    expect(env.restoreLegacySeen()).toEqual([])
    expect(native.save).not.toHaveBeenCalled()

    native.hasShell.mockReturnValue(false)
    localStorage.removeItem(legacyKey)
    env.writeSeen("claude-mod@1")
    expect(env.restoreLegacySeen()).toEqual(["claude-mod@1"])
    expect(native.save).not.toHaveBeenCalled()
  })
})

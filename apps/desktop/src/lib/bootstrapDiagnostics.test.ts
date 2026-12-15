import { describe, expect, it, vi } from "vitest"

import { classifyMainWindowFailure, installBootstrapDiagnostics } from "./bootstrapDiagnostics"
import { reportMainWindowRenderFailure } from "./ipc"

vi.mock("./ipc", () => ({
  reportMainWindowRenderFailure: vi.fn().mockResolvedValue(undefined),
}))

describe("bootstrapDiagnostics", () => {
  it("reports each distinct global failure once per renderer generation", () => {
    const events = Object.assign(new EventTarget(), { __ANTIBURN_WINDOW_GENERATION__: 1 })
    vi.stubGlobal("window", events)
    const uninstall = installBootstrapDiagnostics()
    try {
      const emit = (error: Error) => events.dispatchEvent(new ErrorEvent("error", { error }))
      emit(new TypeError("first"))
      emit(new TypeError("second"))
      expect(reportMainWindowRenderFailure).toHaveBeenCalledOnce()
      emit(new RangeError())
      expect(reportMainWindowRenderFailure).toHaveBeenCalledTimes(2)
      const rejection = () =>
        events.dispatchEvent(
          Object.assign(new Event("unhandledrejection"), { reason: new TypeError() }),
        )
      rejection()
      rejection()
      expect(reportMainWindowRenderFailure).toHaveBeenCalledTimes(3)
      events.__ANTIBURN_WINDOW_GENERATION__ = 2
      emit(new TypeError())
      expect(reportMainWindowRenderFailure).toHaveBeenNthCalledWith(4, 2, {
        kind: "window_error",
        category: "type_error",
        errorName: "TypeError",
      })
    } finally {
      uninstall()
      vi.unstubAllGlobals()
    }
  })

  it("keeps messages, paths, URLs, and rejection values outside reports", () => {
    const secret = new TypeError("token at /Users/example/private https://secret.invalid")
    expect(classifyMainWindowFailure("window_error", secret)).toEqual({
      kind: "window_error",
      category: "type_error",
      errorName: "TypeError",
    })
    expect(
      JSON.stringify(classifyMainWindowFailure("unhandled_rejection", secret)),
    ).not.toContain("secret")
  })

  it("uses the fixed invoke category for responder installation", () => {
    expect(classifyMainWindowFailure("responder_install_failed", new Error("private"))).toEqual(
      {
        kind: "responder_install_failed",
        category: "invoke_error",
        errorName: "Error",
      },
    )
  })

  it("classifies non-errors without serializing their values", () => {
    expect(classifyMainWindowFailure("unhandled_rejection", { token: "private" })).toEqual({
      kind: "unhandled_rejection",
      category: "non_error_value",
      errorName: "Other",
    })
  })

  it("treats throwing property access as unknown", () => {
    const value = Object.defineProperty({}, "name", {
      get() {
        throw new Error("private")
      },
    })
    expect(classifyMainWindowFailure("window_error", value)).toEqual({
      kind: "window_error",
      category: "unknown",
      errorName: "Other",
    })
  })
})

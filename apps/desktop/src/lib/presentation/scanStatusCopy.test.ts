import { describe, expect, it } from "vitest"

import { byteLabel } from "./scanStatusCopy"

describe("byteLabel", () => {
  it("scales to the unit a reader can judge", () => {
    expect(byteLabel(1024)).toBe("1.0 KB")
    expect(byteLabel(3_670_016)).toBe("3.5 MB")
    expect(byteLabel(52 * 1024 * 1024)).toBe("52 MB")
    expect(byteLabel(3 * 1024 ** 3)).toBe("3.0 GB")
  })

  it("says nothing rather than something wrong for an absent figure", () => {
    // A fresh install has no database file yet, and the shell reports zero
    // instead of failing a settings row over it.
    expect(byteLabel(0)).toBe("0 KB")
    expect(byteLabel(-1)).toBe("0 KB")
    expect(byteLabel(Number.NaN)).toBe("0 KB")
  })
})

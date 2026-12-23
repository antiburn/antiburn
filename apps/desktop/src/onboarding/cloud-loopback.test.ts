import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import script from "./cloud-loopback.js?raw"

let listeners = new AbortController()
let settings = new Map<string, () => void>()
let frames: FrameRequestCallback[] = []
let now = 0
let lit = 0

/** Run the browser script as the return page does. Count the colored dots that it draws. */
function open({ reduced = false, width = 960 } = {}) {
  document.body.innerHTML = `<div class="embers"><canvas></canvas></div><main></main>`
  document.body.style.setProperty("--muted", "gray")
  document.body.style.setProperty("--brand", "orange")
  document.body.style.setProperty("--ember", "pink")
  const canvas = document.querySelector("canvas")!
  canvas.getBoundingClientRect = () => new DOMRect(0, 0, width, width && 720)
  card().getBoundingClientRect = () => new DOMRect(240, 260, 480, 200)
  const context = {
    fillStyle: "",
    setTransform: () => {},
    clearRect: () => {},
    beginPath: () => {},
    ellipse: () => {},
    fill: () => {
      if (context.fillStyle !== "gray") lit += 1
    },
  }
  canvas.getContext = (() => context) as unknown as typeof canvas.getContext
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: reduced && query.includes("reduced-motion"),
    addEventListener: (_: string, listener: () => void) => settings.set(query, listener),
  }))
  new Function(script)()
}

const card = () => document.querySelector("main")!
const edgeStrength = () => Number(card().style.getPropertyValue("--edge-strength"))

function point(type: "pointermove" | "pointerdown", x: number, y: number) {
  const event = new MouseEvent(type, { button: 0 })
  Object.defineProperties(event, { pageX: { value: x }, pageY: { value: y } })
  window.dispatchEvent(event)
}

/** Run frames for the given time. Return the number of colored dots drawn. */
function run(seconds: number) {
  lit = 0
  for (const end = now + seconds * 1000; now < end && frames.length; now += 40) {
    const pending = frames
    frames = []
    for (const frame of pending) frame(now)
  }
  return lit
}

describe("browser return page decoration", () => {
  beforeEach(() => {
    listeners = new AbortController()
    settings = new Map()
    frames = []
    now = 0
    const add = window.addEventListener.bind(window)
    vi.stubGlobal("addEventListener", (type: string, listener: EventListener) =>
      add(type, listener, { signal: listeners.signal }),
    )
    const root = document.documentElement
    const addToRoot = root.addEventListener.bind(root)
    vi.spyOn(root, "addEventListener").mockImplementation(
      (type: string, listener: EventListenerOrEventListenerObject) =>
        addToRoot(type, listener, { signal: listeners.signal }),
    )
    vi.stubGlobal("requestAnimationFrame", (frame: FrameRequestCallback) => frames.push(frame))
    vi.spyOn(performance, "now").mockImplementation(() => now)
  })

  afterEach(() => {
    listeners.abort()
    vi.unstubAllGlobals()
    vi.restoreAllMocks()
    document.body.innerHTML = ""
    document.body.removeAttribute("style")
  })

  it("plays one pulse when the page opens, then stops", () => {
    open()
    expect(run(2)).toBeGreaterThan(0)
    run(30)
    expect(frames).toHaveLength(0)
  })

  it("lights the dots near the pointer, and starts a pulse on a click", () => {
    open()
    run(30)

    point("pointermove", 100, 100)
    const near = run(1)
    expect(near).toBeGreaterThan(0)
    run(30)
    expect(frames).toHaveLength(0)

    point("pointerdown", 100, 100)
    expect(run(3)).toBeGreaterThan(near)
    run(30)
    expect(frames).toHaveLength(0)
  })

  it("lights the card edge more when the pointer is closer", () => {
    open()
    run(30)
    const strengths = [0, 120, 200, 240].map((x) => {
      point("pointermove", x, 360)
      run(30)
      return edgeStrength()
    })
    expect(strengths[0]).toBe(0)
    expect(strengths).toEqual([...strengths].sort((a, b) => a - b))
    expect(strengths[3]).toBeCloseTo(0.51)

    document.documentElement.dispatchEvent(new Event("pointerleave"))
    run(30)
    expect(edgeStrength()).toBe(0)
  })

  it("clears the card edge when the background goes away during a frame", () => {
    open()
    run(30)
    point("pointermove", 240, 360)
    run(1)
    expect(edgeStrength()).toBeGreaterThan(0)
    expect(frames).toHaveLength(1)

    document.querySelector("canvas")!.getBoundingClientRect = () => new DOMRect()
    window.dispatchEvent(new Event("resize"))
    run(30)
    expect(frames).toHaveLength(0)
    expect(edgeStrength()).toBe(0)
  })

  it.each(["(prefers-contrast: more)", "(forced-colors: active)"])(
    "stops while %s hides the background, then draws again",
    (query) => {
      open()
      run(30)
      const canvas = document.querySelector("canvas")!
      const shown = canvas.getBoundingClientRect

      canvas.getBoundingClientRect = () => new DOMRect()
      settings.get(query)?.()
      point("pointermove", 100, 100)
      expect(frames).toHaveLength(0)

      canvas.getBoundingClientRect = shown
      settings.get(query)?.()
      point("pointermove", 100, 100)
      expect(run(1)).toBeGreaterThan(0)
    },
  )

  it.each([
    ["reduced motion is on", { reduced: true }],
    ["the background is hidden", { width: 0 }],
  ])("draws nothing when %s", (_, options) => {
    open(options)
    point("pointermove", 240, 240)
    point("pointerdown", 260, 240)
    expect(frames).toHaveLength(0)
    expect(edgeStrength()).toBe(0)
  })
})

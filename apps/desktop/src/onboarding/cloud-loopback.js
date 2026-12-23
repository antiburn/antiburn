/*
 * Browser-only decoration for approved results.
 * One pulse starts behind the card. The dots and the card edge follow the pointer.
 * The loopback response embeds this file and allows it by its hash.
 * Do not read the page address here. It holds the sign-in code.
 */
;(() => {
  const spacing = 24
  const grayDot = { opacity: 0.15, radius: 1.625 }
  const litDot = { opacity: 0.46, emberOpacity: 0.3, radius: 0.5, growth: 1.4, hotAbove: 0.48 }
  const glow = { reach: 84, hotSeconds: 0.9, coolSeconds: 2.4 }
  const bend = {
    reach: 318,
    push: -1,
    drag: 31,
    stretch: 0.75,
    settleSeconds: 1.6,
    bounce: 0.64,
  }
  const pulse = { travel: 1000, hotSeconds: 2, coolSeconds: 4.7, push: 8, pushSeconds: 0.6 }
  const edge = { strength: 0.51, proximity: 175, falloff: 0.6, followSeconds: 0.1 }
  const maxPulses = 6

  const layer = document.querySelector(".embers")
  const canvas = layer.querySelector("canvas")
  const card = document.querySelector("main")
  const context = canvas.getContext("2d")
  if (!context) return
  const reduced = matchMedia("(prefers-reduced-motion: reduce)")
  const highlight = { x: 0, y: 0, strength: 0 }
  const speed = { x: 0, y: 0 }
  let dots = []
  let pulses = []
  let width = 0
  let height = 0
  let cardBox
  let colors
  let pointer
  let movedAt = 0
  let drawnAt
  let frame

  const start = () => {
    if (frame === undefined && dots.length) frame = requestAnimationFrame(draw)
  }

  /** Build the dots on the CSS grid. A hidden layer or reduced motion has no dots. */
  const measure = () => {
    const box = canvas.getBoundingClientRect()
    const scale = Math.min(devicePixelRatio, 2)
    width = box.width
    height = box.height
    canvas.width = Math.ceil(width * scale)
    canvas.height = Math.ceil(height * scale)
    context.setTransform(scale, 0, 0, scale, 0, 0)
    dots = []
    const live = width > 0 && height > 0 && !reduced.matches
    layer.classList.toggle("live", live)
    if (!live) {
      pulses = []
      highlight.strength = 0
      card.style.setProperty("--edge-strength", "0")
      return
    }
    const place = card.getBoundingClientRect()
    cardBox = {
      x: place.x + scrollX,
      y: place.y + scrollY,
      width: place.width,
      height: place.height,
    }
    const style = getComputedStyle(canvas)
    colors = {
      gray: style.getPropertyValue("--muted").trim(),
      hot: style.getPropertyValue("--brand").trim(),
      ember: style.getPropertyValue("--ember").trim(),
    }
    const columns = Math.floor(width / 2 / spacing)
    const rows = Math.floor(height / 2 / spacing)
    for (let row = -rows; row <= rows; row++) {
      for (let column = -columns; column <= columns; column++) {
        const texture = Math.sin(column * 12.9898 + row * 78.233) * 43758.5453
        const fromCenter = Math.hypot((column * spacing) / width, (row * spacing) / height)
        dots.push({
          x: width / 2 + column * spacing,
          y: height / 2 + row * spacing,
          texture: texture - Math.floor(texture),
          // This fade matches the mask on the CSS grid.
          fade: Math.min(1, Math.max(0, 1 - (fromCenter * Math.SQRT2 - 0.3) / 0.58)),
          power: 0,
          litAt: 0,
          moveX: 0,
          moveY: 0,
          speedX: 0,
          speedY: 0,
        })
      }
    }
    start()
  }

  /** Seconds since the pulse reached the dot. A negative value means that it is on its way. */
  const sincePulse = (dot, { x, y, startedAt }, now) => {
    const dx = ((dot.x - x) / width) * 32
    const dy = ((dot.y - y) / height) * 32
    const distance = Math.hypot(
      (dx + 1.7 * Math.sin(dy * 0.43)) * 0.83,
      dy + 1.3 * Math.sin(dx * 0.57),
    )
    return (now - startedAt) / 1000 - distance * 0.27
  }

  /** Find how far the pointer and the pulses move the dot from its grid position. */
  const target = (dot, now) => {
    let x = 0
    let y = 0
    if (pointer) {
      const dx = dot.x - pointer.x
      const dy = dot.y - pointer.y
      const near = 1 - Math.hypot(dx, dy) / bend.reach
      if (near > 0) {
        const share = near * near
        const push = (6.75 * bend.push * share) / bend.reach
        const pace = Math.hypot(speed.x, speed.y)
        const drag = pace > 1 ? (bend.drag * share * Math.min(1, pace / 1200)) / pace : 0
        x = dx * push + speed.x * drag
        y = dy * push + speed.y * drag
      }
    }
    for (const item of pulses) {
      const age = sincePulse(dot, item, now)
      if (age < 0 || age > pulse.pushSeconds) continue
      const dx = dot.x - item.x
      const dy = dot.y - item.y
      const distance = Math.hypot(dx, dy) || 1
      const wave = Math.sin((age / pulse.pushSeconds) * Math.PI)
      const push = (pulse.push * wave * Math.max(0, 1 - distance / pulse.travel)) / distance
      x += dx * push
      y += dy * push
    }
    return { x, y }
  }

  /** Move the dot toward its target on a spring. Return true while it moves. */
  const spring = (dot, now, step) => {
    const to = target(dot, now)
    const restX = to.x - dot.moveX
    const restY = to.y - dot.moveY
    if (
      Math.abs(restX) + Math.abs(restY) < 0.03 &&
      Math.abs(dot.speedX) + Math.abs(dot.speedY) < 1
    ) {
      dot.moveX = to.x
      dot.moveY = to.y
      dot.speedX = 0
      dot.speedY = 0
      return false
    }
    const rate = (2 * Math.PI) / (bend.settleSeconds * 1.2)
    const damping = 2 * (1 - bend.bounce) * rate
    dot.speedX += (rate * rate * restX - damping * dot.speedX) * step
    dot.speedY += (rate * rate * restY - damping * dot.speedY) * step
    dot.moveX += dot.speedX * step
    dot.moveY += dot.speedY * step
    return true
  }

  /** Find the heat and ember levels of the dot. Mark each pulse that still has work. */
  const warmth = (dot, now) => {
    const age = Math.max(0, now - dot.litAt) / 1000
    let heat = dot.power * Math.max(0, 1 - age / glow.hotSeconds)
    let ember = dot.power * Math.max(0, 1 - age / glow.coolSeconds)
    for (const item of pulses) {
      const left = 1 - Math.hypot(dot.x - item.x, dot.y - item.y) / pulse.travel
      if (left <= 0) continue
      const since = sincePulse(dot, item, now)
      if (since >= pulse.coolSeconds) continue
      item.active = true
      if (since < 0) continue
      const strength = Math.min(1, left * 2)
      heat = Math.max(heat, strength * Math.min(since / 0.42, 1 - since / pulse.hotSeconds))
      ember = Math.max(ember, strength * Math.min(since / 0.38, 1 - since / pulse.coolSeconds))
    }
    return { heat, ember }
  }

  /** Draw the dot. A fast dot becomes an ellipse along its motion. */
  const paint = (dot, radius) => {
    const pace = Math.hypot(dot.speedX, dot.speedY)
    const stretch = 1 + bend.stretch * Math.min(1, pace / 240)
    context.beginPath()
    context.ellipse(
      dot.x + dot.moveX,
      dot.y + dot.moveY,
      radius * stretch,
      radius / Math.sqrt(stretch),
      Math.atan2(dot.speedY, dot.speedX),
      0,
      2 * Math.PI,
    )
    context.fill()
  }

  /** Move the light along the card edge. It is stronger when the pointer is closer. */
  const lightEdge = (step) => {
    let { x, y } = highlight
    let strength = 0
    if (pointer) {
      const pointerX = pointer.x - cardBox.x
      const pointerY = pointer.y - cardBox.y
      x = Math.min(cardBox.width, Math.max(0, pointerX))
      y = Math.min(cardBox.height, Math.max(0, pointerY))
      const near = 1 - Math.hypot(pointerX - x, pointerY - y) / edge.proximity
      strength = edge.strength * Math.max(0, near) ** edge.falloff
    }
    // An unlit edge starts at the pointer. It does not travel from its last place.
    if (highlight.strength < 0.004) Object.assign(highlight, { x, y })
    const settled =
      Math.abs(x - highlight.x) + Math.abs(y - highlight.y) < 0.2 &&
      Math.abs(strength - highlight.strength) < 0.003
    const share = settled ? 1 : 1 - Math.exp(-step / edge.followSeconds)
    highlight.x += (x - highlight.x) * share
    highlight.y += (y - highlight.y) * share
    highlight.strength += (strength - highlight.strength) * share
    card.style.setProperty("--edge-x", `${highlight.x.toFixed(1)}px`)
    card.style.setProperty("--edge-y", `${highlight.y.toFixed(1)}px`)
    card.style.setProperty("--edge-strength", highlight.strength.toFixed(3))
    return !settled
  }

  const draw = (now) => {
    frame = undefined
    // The dots can go away while a frame waits.
    if (!dots.length) return
    const step = Math.min(0.04, Math.max(0.001, (now - (drawnAt ?? now - 16)) / 1000))
    drawnAt = now
    // Pulse time starts on the first frame, so a hidden tab does not miss it.
    for (const item of pulses) {
      item.startedAt ??= now
      item.active = false
    }
    speed.x *= Math.exp(-step / 0.08)
    speed.y *= Math.exp(-step / 0.08)

    let active = lightEdge(step) || Math.hypot(speed.x, speed.y) > 1
    context.clearRect(0, 0, width, height)
    context.fillStyle = colors.gray
    for (const dot of dots) {
      if (spring(dot, now, step)) active = true
      if (!dot.fade) continue
      context.globalAlpha = grayDot.opacity * dot.fade
      paint(dot, grayDot.radius)
    }
    for (const dot of dots) {
      const { heat, ember } = warmth(dot, now)
      if (ember > 0) active = true
      const opacity = litDot.opacity * heat + litDot.emberOpacity * ember * dot.texture
      if (opacity < 0.04) continue
      context.globalAlpha = opacity
      context.fillStyle = heat > litDot.hotAbove ? colors.hot : colors.ember
      paint(dot, litDot.radius + litDot.growth * heat + 0.8 * dot.texture)
    }
    pulses = pulses.filter((item) => item.active)

    // Stop when nothing changes, so an idle page does no work.
    if (active || pulses.length) start()
    else drawnAt = undefined
  }

  const addPulse = (x, y) => {
    if (!dots.length) return
    pulses = [...pulses.slice(1 - maxPulses), { x, y }]
    start()
  }

  const follow = (event) => {
    if (!dots.length) return
    const to = { x: event.pageX, y: event.pageY }
    const from = pointer ?? to
    const now = performance.now()
    const dx = to.x - from.x
    const dy = to.y - from.y
    const gap = Math.max(4, now - movedAt) / 1000
    if (pointer && gap < 0.1) {
      speed.x += (dx / gap - speed.x) * 0.35
      speed.y += (dy / gap - speed.y) * 0.35
    }
    pointer = to
    movedAt = now
    const length = dx * dx + dy * dy || 1
    for (const dot of dots) {
      // Measure from the pointer path, so a fast move leaves no gaps.
      const along = ((dot.x - from.x) * dx + (dot.y - from.y) * dy) / length
      const part = Math.min(1, Math.max(0, along))
      const distance = Math.hypot(dot.x - from.x - dx * part, dot.y - from.y - dy * part)
      const power = 1 - distance / glow.reach
      const left = dot.power * (1 - (now - dot.litAt) / 1000 / glow.coolSeconds)
      if (power <= 0 || power < left) continue
      dot.power = power
      dot.litAt = now
    }
    start()
  }

  addEventListener("pointermove", follow, { passive: true })
  addEventListener("pointerdown", (event) => {
    if (event.button === 0) addPulse(event.pageX, event.pageY)
  })
  document.documentElement.addEventListener("pointerleave", () => {
    pointer = undefined
    start()
  })
  addEventListener("resize", measure)
  reduced.addEventListener("change", measure)
  // These settings change the colors, or show and hide the background in the CSS.
  for (const query of [
    "(prefers-color-scheme: dark)",
    "(prefers-contrast: more)",
    "(forced-colors: active)",
    "(hover: hover) and (pointer: fine)",
  ]) {
    matchMedia(query).addEventListener("change", measure)
  }
  measure()
  if (cardBox) addPulse(cardBox.x + cardBox.width / 2, cardBox.y + cardBox.height / 2)
})()

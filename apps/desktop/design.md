---
version: alpha
name: Antiburn desktop
description: "Antiburn desktop design system for macOS, Windows, and Linux. Each color entry includes light and dark values. Use semantic Tailwind utilities for shared controls. Define tokens for repeated values and document one-off chart or layout values where you use them."
sources:
  - src/onboarding/onboarding.css
  - src/onboarding/cloud.css
  - src/onboarding/folder-sync-step.css
  - src/onboarding/cloud-loopback.css
  - src/components/providerUsage/sidebar-usage.css
  - src/styles/tokens.css
  - src/styles/base.css
  - src/styles/typography.css
  - src/styles/focus.css
  - src/styles/controls.css
  - src/styles/motion.css
  - src/styles/platform-controls.css
  - src/styles/hud.css
  - src/styles/main-window.css
  - src/styles/burn-checks-report.css
  - src/styles/interface-scale.css
  - src/styles/session-analysis-colors.css
  - src/styles/session-rows.css
  - src/styles/session-detail.css
  - src/components/promotions/promotion.css
  - src/components/ui/text-roll.css
  - src/components/burn-checks/burn-check-summary.css
  - src/views/main-window/overview/overview.css
  - src/views/main-window/quota/quota.css
  - src/views/main-window/overview/stepSettings/agent-settings.css
  - src/onboarding/demo/runtime.css
  - src/onboarding/demo/theme-fixes.css
colors:
  onboarding-paper:
    light: "hsl(0 0% 100%)"
    dark: "hsl(240 4% 14.7%)"
  onboarding-ink:
    light: "hsl(0 0% 12.5%)"
    dark: "hsl(240 3% 93.5%)"
  onboarding-muted:
    light: "hsl(240 2% 39%)"
    dark: "hsl(240 3.6% 68%)"
  onboarding-action:
    light: "hsl(0 0% 12.5%)"
    dark: "hsl(0 0% 93.3%)"
  onboarding-action-ink:
    light: "hsl(0 0% 100%)"
    dark: "hsl(0 0% 12.5%)"
  onboarding-action-hover:
    light: "hsl(0 0% 22%)"
    dark: "hsl(0 0% 86.6%)"
  onboarding-action-pressed:
    light: "hsl(0 0% 6.6%)"
    dark: "hsl(0 0% 80%)"
  onboarding-edge:
    light: "hsl(0 0% 0% / 0.125)"
    dark: "hsl(0 0% 100% / 0.125)"
  onboarding-stage-glow:
    light: "hsl(35 100% 94.3%)"
    dark: "hsl(27 30% 21.3%)"
  onboarding-stage-start:
    light: "hsl(26 53% 88.2%)"
    dark: "hsl(259 4% 16%)"
  onboarding-stage-end:
    light: "hsl(26 53% 88.2%)"
    dark: "hsl(11 15% 19%)"
  onboarding-agent-label:
    light: "hsl(28 6% 48%)"
    dark: "hsl(27 7% 64%)"
  onboarding-glow:
    light: "hsl(39 99% 95.4%)"
    dark: "hsl(27 28% 21.3%)"
  onboarding-gradient-start:
    light: "hsl(32 70% 92.1%)"
    dark: "hsl(17 8% 17.4%)"
  onboarding-gradient-middle:
    light: "hsl(23 55% 85%)"
    dark: "hsl(14 13% 11.3%)"
  onboarding-gradient-end:
    light: "hsl(23 55% 85%)"
    dark: "hsl(20 10% 5.6%)"
  # Concrete token colors use modern HSL function syntax.
  # Use the shortest value that keeps the same 8-bit RGB channels.
  # Hue uses at most one decimal. Saturation and lightness use at most two decimals.
  # Alpha uses at most three decimals. Remove trailing zeros. Achromatic colors use hue 0.
  # name → Tailwind utility via bg-/text-/border-<name>
  # System selects the same palette as explicit Light or Dark from the OS preference.
  # The drift check requires the system and explicit palette values to match.
  surface: # the menu-bar popover, which sits on the window material
    light: "hsl(0 0% 100% / 0.85)" # reduced-transparency: hsl(0 0% 100%)
    dark: "hsl(0 0% 11.7% / 0.92)"
  surface-secondary:
    light: "hsl(0 0% 0% / 0.08)"
    dark: "hsl(0 0% 100% / 0.12)"
  surface-tertiary:
    light: "hsl(0 0% 0% / 0.12)"
    dark: "hsl(0 0% 100% / 0.18)"
  surface-card:
    light: "hsl(0 0% 0% / 0.04)"
    dark: "hsl(0 0% 100% / 0.08)"
  stats-edge:
    light: "hsl(0 0% 0% / 0.04)"
    dark: "hsl(0 0% 100% / 0.05)"
  session-card: # quiet session-list rest fill; dark mode needs less lift than generic cards
    light: "hsl(0 0% 0% / 0.02)"
    dark: "hsl(0 0% 100% / 0.03)"
  session-sync-pill: # a translucent lift over the current session row fill
    light: "hsl(0 0% 100% / 0.45)"
    dark: "hsl(0 0% 100% / 0.072)"
  surface-key: # a translucent white pill over a chart; the same in both themes
    light: "hsl(0 0% 100% / 0.2)"
    dark: "hsl(0 0% 100% / 0.2)"
  surface-header: # the quiet band at the head of the menu-bar popover; fainter than a card
    light: "hsl(0 0% 0% / 0.025)"
    dark: "hsl(0 0% 100% / 0.03)"
  surface-hover: # stays clear of surface-selected, so a hover never reads as a selection
    light: "hsl(0 0% 0% / 0.04)"
    dark: "hsl(0 0% 100% / 0.04)"
  surface-window: # standard decorated window
    light: "hsl(0 0% 96.4%)"
    dark: "hsl(0 0% 12.5%)"
  surface-overlay: # opaque search dialog and other floating surfaces
    light: "hsl(0 0% 96.4%)"
    dark: "hsl(0 0% 12.5%)"
  modal-scrim:
    light: "hsl(0 0% 0% / 0.1)"
    dark: "hsl(0 0% 0% / 0.24)"
  command-palette-scrim:
    light: "hsl(0 0% 0% / 0.04)"
    dark: "hsl(0 0% 0% / 0.12)"
  surface-sidebar: # source-list / sidebar material
    light: "hsl(0 0% 0% / 0.03)"
    dark: "hsl(0 0% 100% / 0.04)"
  surface-selected: # selected row in a list or source list (accent-fill stays for controls)
    light: "hsl(0 0% 0% / 0.09)"
    dark: "hsl(0 0% 100% / 0.14)"
  input-fill:
    light: "hsl(0 0% 100%)"
    dark: "hsl(240 1.6% 23%)"
  label: # live system label token where available
    light: "hsl(0 0% 0% / 0.85)"
    dark: "hsl(0 0% 100% / 0.92)"
  label-secondary:
    light: "hsl(240 5.5% 25% / 0.85)"
    dark: "hsl(240 33% 94% / 0.72)"
  label-tertiary: # 4.5:1 on a card on the popover, over any desktop behind it
    light: "hsl(240 5.5% 25% / 0.79)"
    dark: "hsl(240 33% 94% / 0.62)"
  separator: # live system separator token where available
    light: "hsl(0 0% 0% / 0.15)"
    dark: "hsl(0 0% 100% / 0.18)"
  accent: # live system accent token where available
    light: "hsl(211.2 100% 50%)"
    dark: "hsl(210 100% 51.9%)"
  accent-hover: # darker than accent-fill, because white text sits on it
    light: "hsl(210.4 100% 39%)"
    dark: "hsl(213.5 91% 42%)"
  accent-fill: # concrete fill; use bg-accent-fill for backgrounds
    light: "hsl(210 100% 44.5%)"
    dark: "hsl(213.3 92% 48%)"
  selected-fill: # the solid chip of a view picker; the neutral furthest from the track
    light: "hsl(240 6% 26%)"
    dark: "hsl(240 6% 84%)"
  selected-ink: # the ink on that chip
    light: "hsl(0 0% 100%)"
    dark: "hsl(240 4% 12%)"
  brand: # antiburn orange for text and small glyphs
    light: "hsl(18 92% 39%)"
    dark: "hsl(17.6 100% 54%)"
  brand-tint: # antiburn orange for large fills
    light: "hsl(17.6 100% 54%)"
    dark: "hsl(17.6 100% 54%)"
  brand-hover: # clearer hover for orange actions; dark ink remains legible
    light: "hsl(17.6 100% 64%)"
    dark: "hsl(17.6 100% 64%)"
  brand-ink: # dark text on the shared bright orange action fill
    light: "hsl(0 0% 0% / 0.85)"
    dark: "hsl(0 0% 0% / 0.85)"
  brand-action: # orange action fill with AA white text
    light: "hsl(17.6 100% 42%)"
    dark: "hsl(17.6 100% 42%)"
  brand-action-hover:
    light: "hsl(17.6 100% 40%)"
    dark: "hsl(17.6 100% 40%)"
  brand-action-pressed:
    light: "hsl(17.6 100% 38%)"
    dark: "hsl(17.6 100% 38%)"
  brand-action-ink:
    light: "hsl(0 0% 100%)"
    dark: "hsl(0 0% 100%)"
  brand-unlit: # an unlit meter segment: the brand tint, a quarter less saturated
    light: "hsl(17.7 75% 54%)"
    dark: "hsl(17.7 75% 54%)"
  system-green:
    light: "hsl(135 59% 34%)"
    dark: "hsl(135 70% 52.3%)"
  system-orange:
    light: "hsl(27 100% 35.1%)"
    dark: "hsl(36 100% 62.5%)"
  system-orange-tint:
    light: "hsl(35 100% 50%)"
    dark: "hsl(36.4 100% 52%)"
  system-yellow:
    light: "hsl(34 100% 31.3%)"
    dark: "hsl(48 100% 57.4%)"
  system-yellow-tint: # vivid yellow for fills (a category, not a warning)
    light: "hsl(45 100% 50%)"
    dark: "hsl(48 100% 57.4%)"
  system-yellow-unlit: # the yellow fill, a quarter less saturated
    light: "hsl(45 75% 50%)"
    dark: "hsl(48 75% 57.4%)"
  system-red:
    light: "hsl(354 100% 42.1%)"
    dark: "hsl(3 100% 69%)"
  system-red-tint: # vivid red for fills (a meter's critical zone)
    light: "hsl(357 91% 52%)"
    dark: "hsl(357 100% 65%)"
  system-red-unlit: # an unlit critical segment
    light: "hsl(357 68.2% 52%)"
    dark: "hsl(357 75% 65%)"
  system-red-text:
    light: "hsl(353.6 100% 37.2%)"
    dark: "hsl(5 100% 75%)"
  system-blue:
    light: "hsl(211.2 100% 50%)"
    dark: "hsl(210 100% 51.9%)"
  system-indigo:
    light: "hsl(241 61% 58.8%)"
    dark: "hsl(241 73% 63%)"
  system-indigo-text:
    light: "hsl(241 61% 58.8%)"
    dark: "hsl(241 100% 79%)"
  system-gold:
    light: "hsl(40.6 96% 40.4%)"
    dark: "hsl(48 100% 50%)"
  shimmer: # the running-session title sweep. One value for both themes: white
    # lifts the near-white glyphs in dark mode and washes out the near-black
    # ones in light mode. Below 4.5:1 on a light row on purpose; the band is
    # transient and the text under it is legible at rest.
    light: "hsl(0 0% 100%)"
    dark: "hsl(0 0% 100%)"
  system-gold-text:
    light: "hsl(41 100% 28.6%)"
    dark: "hsl(43.5 88% 66%)"
  agent-mark: # vendor brand-mark ink; see the Vendor brand marks note below
    light: "hsl(52 11% 13.3%)"
    dark: "hsl(60 15% 96.2%)"
  burn-check-failure-fill: # failure arcs and terminal marks
    light: "hsl(17.6 100% 54%)"
    dark: "hsl(17.6 100% 54%)"
  burn-check-failure-text: # failure wording on session and summary surfaces
    light: "hsl(18 100% 36.4%)"
    dark: "hsl(18 100% 68%)"
  burn-check-pass-fill: # pass arcs and terminal marks
    light: "hsl(191.5 83% 36.8%)"
    dark: "hsl(192 63% 47.6%)"
  burn-check-neutral: # unassessed arcs and neutral lifecycle marks
    light: "hsl(209 6% 73.7%)"
    dark: "hsl(210 3% 50.5%)"
  # Main Burn Checks category icons; each circle derives its tint from the icon.
  check-tools:
    light: "hsl(27.5 89.4% 51.7%)"
    dark: "hsl(28.7 100% 59%)"
  check-mcp:
    light: "hsl(196.2 100% 42.7%)"
    dark: "hsl(196 86.4% 53.5%)"
  check-overthinking:
    light: "hsl(263 88% 64.4%)"
    dark: "hsl(260 100% 73.3%)"
  check-skills:
    light: "hsl(47 100% 44.9%)"
    dark: "hsl(47.6 100% 58.2%)"
  check-subagents:
    light: "hsl(341 88% 59.4%)"
    dark: "hsl(342.8 100% 65%)"
  check-old-model:
    light: "hsl(40 100% 47%)"
    dark: "hsl(38.3 100% 58.6%)"
  check-fast-mode:
    light: "hsl(47 100% 30.5%)"
    dark: "hsl(57.6 91% 55.5%)"
  check-cache:
    light: "hsl(175.3 100% 35.5%)"
    dark: "hsl(174.3 74% 47.6%)"
  check-depth:
    light: "hsl(158 89% 39.6%)"
    dark: "hsl(156 75% 47.2%)"
  check-instructions:
    light: "hsl(287 65% 52%)"
    dark: "hsl(287 75% 68%)"
  # Floating-HUD sub-palette only (src/styles/hud.css)
  burn:
    light: "hsl(18 100% 50%)"
    dark: "hsl(25 100% 50%)"
  burn-muted:
    light: "hsl(18.1 88% 51.4%)"
    dark: "hsl(23 88.8% 54%)"
  bg-hud:
    light: "hsl(0 0% 96.4%)"
    dark: "hsl(0 0% 12.5%)"
  bg-hud-hover: # the HUD surface on hover; the desktop stays visible through it
    light: "hsl(0 0% 96.4% / 0.9)"
    dark: "hsl(0 0% 12.5% / 0.9)"
  hud-frame: # the HUD frame at rest and on hover, 70% white in light and 70% black in dark, used as `bg-hud-frame`; reduced-transparency: hsl(0 0% 100%) in light and hsl(0 0% 0%) in dark
    light: "hsl(0 0% 100% / 0.7)"
    dark: "hsl(0 0% 0% / 0.7)"
  hud-stroke-top: # top of the HUD frame's one-pixel gradient stroke; softer on the dark frame
    light: "hsl(0 0% 100% / 0.9)"
    dark: "hsl(0 0% 100% / 0.3)"
  hud-stroke-bottom: # bottom of that stroke
    light: "hsl(0 0% 0% / 0.22)"
    dark: "hsl(0 0% 0% / 0.22)"
  hud-control-ink: # the close control's glyph; no alpha, so it stays solid on the hover surface
    light: "hsl(0 0% 32%)"
    dark: "hsl(0 0% 78%)"
  hud-control-edge: # the close control's edge; no alpha, for the same reason
    light: "hsl(0 0% 80%)"
    dark: "hsl(0 0% 32%)"
  hud-island: # the notch island's panel, used as `bg-hud-island`; pure black in both themes, so it merges with the notch
    light: "hsl(0 0% 0%)"
    dark: "hsl(0 0% 0%)"
  hud-island-ink: # the captions on the island; one light ink, because the island is black in both themes
    light: "hsl(0 0% 92%)"
    dark: "hsl(0 0% 92%)"
  led-off: # unlit LED segment; one mid grey for both themes, because the desktop tints the translucent HUD frame
    light: "hsl(0 0% 50% / 0.45)"
    dark: "hsl(0 0% 50% / 0.45)"
  led-notch: # the dark line of the linear-use notch; one value for both themes, for the same reason as led-off
    light: "hsl(0 0% 20% / 0.95)"
    dark: "hsl(0 0% 20% / 0.95)"
  led-notch-highlight: # the light line beside it; the pair reads on a light document and on a dark one
    light: "hsl(0 0% 100% / 0.85)"
    dark: "hsl(0 0% 100% / 0.85)"
  # Token-map work modes: one colour per kind of work a turn did. They are
  # separate tokens so the map can re-tune without moving product chrome.
  # None of them is orange, coral, black, or white: orange and coral mean
  # burn, and black and white vanish on the desktop. All seven are bold and
  # fully opaque so a single dot reads on the glass.
  mode-looking: # read + search; mirrors system-blue
    light: "hsl(215 100% 48%)"
    dark: "hsl(215 100% 60%)"
  mode-running: # shell + tests; mirrors system-green
    light: "hsl(140 80% 36%)"
    dark: "hsl(140 90% 50%)"
  mode-changing: # edits; the system purple
    light: "hsl(280 85% 55%)"
    dark: "hsl(280 100% 70%)"
  mode-delegating: # sub-agent spawns and sub-agent turns; mirrors system-indigo
    light: "hsl(245 90% 60%)"
    dark: "hsl(245 100% 72%)"
  mode-thinking: # extended thinking with no tool; mirrors system-gold
    light: "hsl(45 100% 42%)"
    dark: "hsl(52 100% 55%)"
  mode-talking: # plain assistant text; a hot pink, well away from burn orange
    light: "hsl(330 90% 55%)"
    dark: "hsl(330 100% 68%)"
  mode-other: # MCP, skills, web; the system teal
    light: "hsl(192 100% 38%)"
    dark: "hsl(190 100% 55%)"
  # Session-analysis sub-palette only (src/styles/session-analysis-colors.css)
  context-stroke: # the context line; a cool blue, lit at rest
    light: "hsl(221.2 83% 53.3%)"
    dark: "hsl(221 89% 59.8%)"
  context-fill-top: # under the line, in the same blue
    light: "hsl(221.2 83% 53.3% / 0.5)"
    dark: "hsl(221 89% 59.8% / 0.42)"
  context-fill-base:
    light: "hsl(221.2 83% 53.3% / 0.12)"
    dark: "hsl(221 89% 59.8% / 0.1)"
  context-rest-top: # the same fill in grey, while another layer is lit
    light: "hsl(240 5.5% 25% / 0.16)"
    dark: "hsl(240 33% 94% / 0.24)"
  context-rest-base:
    light: "hsl(240 5.5% 25% / 0.03)"
    dark: "hsl(240 33% 94% / 0.05)"
  chart-rest-strong: # resting grey, strongest step; parent output
    light: "hsl(240 5.5% 25% / 0.3)"
    dark: "hsl(240 33% 94% / 0.28)"
  chart-rest: # resting grey, middle step; parent input
    light: "hsl(240 5.5% 25% / 0.18)"
    dark: "hsl(240 33% 94% / 0.16)"
  chart-rest-faint: # resting grey, faintest step; sub-agent tokens
    light: "hsl(240 5.5% 25% / 0.09)"
    dark: "hsl(240 33% 94% / 0.08)"
  chart-rest-fainter: # resting grey, fourth step; the cost burnup chart's cache-write layer
    light: "hsl(240 5.5% 25% / 0.045)"
    dark: "hsl(240 33% 94% / 0.04)"
  chart-rest-mark: # resting grey for a hairline mark over the plot
    light: "hsl(240 5.5% 25% / 0.55)"
    dark: "hsl(240 33% 94% / 0.5)"
  chart-label-pill: # behind a label inside the plot; the opposite of the surface
    light: "hsl(0 0% 100% / 0.5)"
    dark: "hsl(0 0% 0% / 0.5)"
  context-rewrite: # the rewrite bar over the plot; white in both themes
    light: "hsl(0 0% 100%)"
    dark: "hsl(0 0% 100%)"
  token-in: # parent input; cyan
    light: "hsl(189 86% 53.3%)"
    dark: "hsl(188.7 87% 58.2%)"
  token-out: # parent output; violet
    light: "hsl(258.3 89% 66.2%)"
    dark: "hsl(258 89% 69.8%)"
  token-subagent: # quiet label-family neutral
    light: "hsl(240 5.5% 25% / 0.45)"
    dark: "hsl(240 33% 94% / 0.4)"
  agent-claude-code: # Claude Code in the Overview usage charts; the context blue
    light: "hsl(221.2 83% 53.3%)"
    dark: "hsl(221 89% 59.8%)"
  agent-codex: # Codex in the Overview usage charts; mid grey
    light: "hsl(240 4% 66%)"
    dark: "hsl(240 5% 52%)"
  agent-other: # any other agent in the Overview usage charts; neutral
    light: "hsl(240 5.5% 25% / 0.45)"
    dark: "hsl(240 33% 94% / 0.4)"
  cost-cache-read: # cost burnup chart, cache-read layer; muted blue-green
    light: "hsl(165 45% 40%)"
    dark: "hsl(165 50% 62%)"
  cost-cache-write: # cost burnup chart, cache-write layer; muted green
    light: "hsl(140 40% 38%)"
    dark: "hsl(140 45% 64%)"
  mark-rehydration: # a cache rehydration mark, lit; yellow
    light: "hsl(45.5 96% 56.2%)"
    dark: "hsl(45.2 96% 60.1%)"
  mark-routing-miss: # a provider routing-miss mark, lit; pink
    light: "hsl(330.3 81% 60.3%)"
    dark: "hsl(330.6 82% 64.5%)"
  mark-compaction: # a compaction mark, lit; the brand tint in both themes
    light: "hsl(17.6 100% 58.6%)"
    dark: "hsl(17.6 100% 58.6%)"
  measure: # the reading itself: the real-work run and the cost-scale measure; a calm blue
    light: "hsl(191.5 83% 36.8%)"
    dark: "hsl(192 63% 47.6%)"
  share-work: # efficiency composition, real work; teal, for fills
    light: "hsl(173.4 80% 40%)"
    dark: "hsl(173.5 78% 46.4%)"
  share-work-text: # the same teal as ink for words; darker on light
    light: "hsl(174 80% 25.4%)"
    dark: "hsl(173.5 78% 46.4%)"
  share-waste: # efficiency composition, rewrite waste; hot red, for fills
    light: "hsl(347.9 100% 56%)"
    dark: "hsl(348 100% 60.5%)"
  share-waste-text: # the same red as ink for words; darker on light
    light: "hsl(348 100% 34.5%)"
    dark: "hsl(348 100% 60.5%)"
  share-carry: # efficiency composition, carry; the mid neutral
    light: "hsl(240 5% 52%)"
    dark: "hsl(240 6% 62%)"
  waste-warn: # a wasted-token figure that is bad, below the red for a severe one
    light: "hsl(24 100% 45%)"
    dark: "hsl(17.6 100% 58.6%)"
  context-warning:
    light: "hsl(32 95% 43.72%)"
    dark: "hsl(36.4 100% 52%)"
  context-critical:
    light: "hsl(0 72% 50.5%)"
    dark: "hsl(0 90% 70.7%)"
  # Quota sub-palette only (src/views/main-window/quota/quota.css). The five
  # session steps are one lightness ramp of the meter blue, darkest for the top
  # spender. The ramp repeats for additional sessions and is safe for every colour-vision
  # deficiency. Grouped bands ("other", "unattributed") use chart-rest-strong
  # and chart-rest-faint, the same resting greys as the session-analysis charts.
  quota-meter: # the provider's own meter reading; matches the context line's blue
    light: "hsl(221.2 83% 53.3%)"
    dark: "hsl(221 89% 59.8%)"
  quota-session-1: # ramp step 1, the top spender
    light: "hsl(221 75% 45%)"
    dark: "hsl(221 89% 66%)"
  quota-session-2: # ramp step 2
    light: "hsl(221 70% 56%)"
    dark: "hsl(221 75% 56%)"
  quota-session-3: # ramp step 3
    light: "hsl(221 65% 67%)"
    dark: "hsl(221 60% 46%)"
  quota-session-4: # ramp step 4
    light: "hsl(221 60% 77%)"
    dark: "hsl(221 45% 38%)"
  quota-session-5: # ramp step 5, the fifth spender
    light: "hsl(221 54% 86%)"
    dark: "hsl(221 34% 30%)"
  quota-unexplained: # meter spend no local reading explains; hatch stroke, reuses the meter blue at low opacity so it needs no new hue
    light: "hsl(221.2 83% 53.3% / 0.5)"
    dark: "hsl(221 89% 59.8% / 0.5)"
  quota-pace: # even spend through a window: 0% at the start, 100% at the reset
    light: "hsl(240 5.5% 25% / 0.7)"
    dark: "hsl(240 33% 94% / 0.7)"
  quota-reset: # a reset boundary line, lighter than the axis/grid text; also draws the chart's 25/50/75/100% gridlines
    light: "hsl(240 5.5% 25% / 0.15)"
    dark: "hsl(240 33% 94% / 0.32)"
fonts:
  sans: "-apple-system, BlinkMacSystemFont, SF Pro Text, system-ui, sans-serif"
  mono: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace" # via `font-mono`
typography:
  cloud-folder-title:
    { fontSize: 24px, fontWeight: 600, lineHeight: 1.4, letterSpacing: "-0.4px" }
  onboarding-title:
    { fontSize: 28px, fontWeight: 600, lineHeight: 1.4, letterSpacing: "-0.4px" }
  onboarding-body: { fontSize: 17px, fontWeight: 400, lineHeight: 1.4, letterSpacing: "0" }
  display: { fontSize: 40px, fontWeight: 400, lineHeight: 1.4, letterSpacing: "0.36px" }
  hero-figure: { fontSize: 32px, fontWeight: 800, lineHeight: 1.4, letterSpacing: "-0.96px" } # a headline number; pair with font-mono
  # class .type-<name> · [fontSize, fontWeight, lineHeight, letterSpacing] · family = fonts.sans
  large-title: { fontSize: 26px, fontWeight: 400, lineHeight: 1.4, letterSpacing: "0.36px" }
  title-1: { fontSize: 22px, fontWeight: 400, lineHeight: 1.4, letterSpacing: "0.35px" }
  title-2: { fontSize: 17px, fontWeight: 600, lineHeight: 1.4, letterSpacing: "-0.43px" }
  title-3: { fontSize: 15px, fontWeight: 600, lineHeight: 1.4, letterSpacing: "-0.23px" }
  body-large: { fontSize: 13.5px, fontWeight: 400, lineHeight: 1.4, letterSpacing: "-0.15px" } # a list's primary line
  headline: { fontSize: 13px, fontWeight: 600, lineHeight: 1.4, letterSpacing: "-0.08px" }
  body: { fontSize: 13px, fontWeight: 400, lineHeight: 1.4, letterSpacing: "-0.08px" }
  callout: { fontSize: 12px, fontWeight: 400, lineHeight: 1.4, letterSpacing: "0" }
  footnote: { fontSize: 11px, fontWeight: 400, lineHeight: 1.4, letterSpacing: "0.12px" }
  caption: { fontSize: 11px, fontWeight: 400, lineHeight: 1.4, letterSpacing: "0.06px" }
  metadata: { fontSize: 10.5px, fontWeight: 400, lineHeight: 1.4, letterSpacing: "0.08px" } # transient metadata in a constrained list row
spacing:
  1: 4px
  2: 8px
  3: 12px
  4: 16px
  5: 20px
  6: 24px
  base: 4px
sizes:
  # Raw CSS geometry vars in src/styles/tokens.css :root. Not @theme-registered, so
  # consume them as arbitrary values, e.g. w-[var(--sidebar-width)].
  --sidebar-width: 220px # source-list / sidebar width for multi-pane windows (36px rows)
  --control-height-regular: 22px # ui-push-button, dropdown triggers, inputs
  --control-height-small: 17px # compact control variant
  # Spacing rhythm vars (multiples of 4); mirrors `spacing` above.
  --space-xs: 4px
  --space-sm: 8px
  --space-md: 12px
  --space-lg: 16px
  --space-xl: 20px
  --space-2xl: 24px # group separation in a settings-style pane
  # Local geometry that stays in its component. The wide Session Detail
  # (src/components/session/SessionDetailPresentation.tsx)
  # lets the context chart fill the tab, with a min-h-48 floor.
rounded:
  onboarding: 8px # onboarding action corners
  small: 4px
  control: 5px
  popover: 10px # outer corner for macOS floating popover and notification surfaces
  promotion: 16px # announcement and setup panel, including media clipping
  full: 9999px
shadow:
  promotion: "var(--shadow-promotion)" # @theme-registered; light uses popover, dark adds a soft right shadow
  stats-card: "inset 0 0 0 1px var(--color-stats-edge)"
  popover: "0 4px 12px rgb(0 0 0 / 0.15), 0 1px 3px rgb(0 0 0 / 0.08)" # @theme-registered; consume as the `shadow-popover` utility
  tooltip: "0 2px 8px rgb(0 0 0 / 0.12), 0 0.5px 2px rgb(0 0 0 / 0.06)"
  raised: "0 1px 2px rgb(0 0 0 / 0.15), 0 0 0 0.5px rgb(0 0 0 / 0.04)" # @theme-registered; consume as the `shadow-raised` utility
motion:
  # Transition tokens. Durations are plain :root vars in src/styles/tokens.css,
  # because Tailwind has no --duration-* theme namespace; consume one as
  # duration-[var(--duration-fast)]. The easing is @theme-registered, so it is
  # the `ease-out-quart` utility. Plain `ease-out` is the default elsewhere.
  --duration-reduced-motion: 60ms # the reduced-motion opacity crossfade
  --duration-quick: 100ms # a crossfade that leads the movement it accompanies
  --duration-fast: 120ms # the default control, hover, and disclosure transition
  --duration-medium: 180ms # a paired visibility crossfade
  --duration-hud-island: 200ms # the notch opening and corner transition
  --duration-hud-island-close: 240ms # the notch retraction; opacity fades over the final duration-quick
  --duration-slow: 300ms # a meter or bar that fills
  --ease-out-quart: cubic-bezier(0.23, 1, 0.32, 1)
  --cloud-copy-duration: 400ms
  --cloud-card-duration: 450ms
  --cloud-card-first: 900ms
  --cloud-card-second: 2800ms
  --cloud-question-1-start: 1350ms
  --cloud-question-2-start: 3250ms
  --cloud-character-interval: 30ms
  --cloud-character-duration: 1ms
  --cloud-status-first: 400ms
  # Recipes, for the timings the tokens above do not carry. Animation timings
  # stay with the keyframes that own them.
  button: "opacity 120ms ease-out; :active opacity 0.85, no transform"
  menu-in: "120ms ease-out from trigger origin"
  tooltip-in: "100ms"
  switch: "180ms ease-out track + thumb"
  progress-pulse: "1.5s loop"
  segmented-indicator: "120ms ease-out slide; reduced motion swaps to a 60ms per-segment crossfade"
  anchored-content: "100ms opacity-only crossfade after native geometry commits; reduced motion uses 60ms"
  text-roll: "300ms overshoot per character, 45ms stagger; retune with --text-roll-duration / --text-roll-stagger / --text-roll-ease"
  overview-banner-in: "700ms ease-out-quart; a Usage banner's plot grows up from the date row (scaleY from the bottom) each time it mounts, so a tab switch draws the new chart in; reduced motion clamps it through the shared rule"
  overview-entrance: "700ms ease-out; the chart reveals from the left with a clip-path inset, the headline figures fade in; plays once per app run and is recorded on animationend; reduced motion clamps it through the shared rule"
  tray-usage-meter: "launch: 1.5s column-by-column depletion; later changes: 300ms column-by-column"
  hud-led-blink: "steps(1) loop; --led-period 300ms to 3s on eight geometric rungs, set per segment from the spend rate; 300ms is the flash-safety cap for a 6px dot"
  led-sweep: "4000ms loop in src/styles/hud.css, the session list's shimmer cycle and its phase: installLivePhase in src/lib/livePhase.ts sets the start time of every live animation from the wall clock, on an animation frame, so a title shimmer and a meter sweep hold the same point of the cycle however late either one starts and whatever a render does; it sets the start time again when an animation starts, when the window comes back, and once each cycle, so a window that stopped painting returns in step; the stylesheets declare no animation-delay, because a delay would move the phase; the sweep is held back 0.2s because a stepped segment snaps on where the soft shimmer fades in; a gleam crosses the lit segments of each live meter in about 2s, rows 100ms apart, and runs the ring's lit arc once; each segment takes one of two brightness levels, off or the peak, instead of a smooth ramp, and the band is about three segments wide; it peaks at 0.56 in the popover; the floating HUD does not sweep, because it shows the spend-rate blink alone; the gleam takes a shade of the segment's own colour, white above a dark segment and dark above a light one; unlit segments do not move; a meter that is scoped to one model sweeps only while a live session runs that model; reduced motion stops the loop and holds the brand tint on the next segment to light"
components:
  button-secondary:
    className: ui-push-button
    backgroundColor: "{colors.surface-secondary}"
    textColor: "{colors.label}"
    borderColor: "{colors.separator}"
    typography: "{typography.callout}"
    rounded: "{rounded.control}"
    padding: "0 10px"
    height: 22px
  button-primary:
    className: "ui-push-button bg-accent-fill text-white border-transparent"
    backgroundColor: "{colors.accent}"
    textColor: "#ffffff"
    typography: "{typography.callout}"
    rounded: "{rounded.control}"
    padding: "0 10px"
    height: 22px
  button-cta:
    backgroundColor: "{colors.accent-hover}"
    textColor: "#ffffff"
    fontWeight: 500
    typography: "{typography.body}"
    rounded: "{rounded.control}"
    padding: "10px 16px"
  input:
    backgroundColor: "{colors.input-fill}"
    textColor: "{colors.label}"
    borderColor: "{colors.separator}"
    typography: "{typography.body}"
    rounded: "{rounded.control}"
    padding: "0 8px"
    height: 22px
  menu:
    className: ui-menu
    backgroundColor: { light: "rgb(235 235 235 / 0.92)", dark: "rgb(50 50 50 / 0.96)" }
    backdropFilter: "blur(20px) saturate(180%)"
    borderColor: "{colors.separator}"
    rounded: "{rounded.control}"
    shadow: "{shadow.popover}"
  tooltip:
    className: ui-tooltip
    backgroundColor: { light: "rgb(235 235 235 / 0.92)", dark: "rgb(50 50 50 / 0.96)" }
    backdropFilter: "blur(20px) saturate(180%)"
    textColor: "{colors.label}"
    rounded: "{rounded.control}"
    padding: 8px
    shadow: "{shadow.tooltip}"
    maxWidth: 250px
  switch:
    className: "ui-switch + ui-switch-thumb"
    size: "32x20px"
    checkedColor: "{colors.accent}"
  radio:
    className: "ui-radio-indicator + ui-radio-dot"
    size: "12px ring / 6px dot"
    checkedColor: "{colors.accent}"
  progress:
    className: "ui-progress + ui-progress-indicator"
    height: 6px
    indicatorColor: "{colors.accent}"
  tab-bar:
    className: "SegmentedControl variant=raised-tabs"
    trackColor: "{colors.surface-secondary}"
    segmentColor: "{colors.input-fill}" # the selected segment, raised on a solid fill
    selectedInk: "{colors.brand}" # the active tab label carries the brand at 80% alpha, platform tab-bar style
    typography: "{typography.callout}" # font-semibold! selected / font-medium! rest
    rounded: "7px track, {rounded.control} segment" # 5px + 2px track padding keeps the curves concentric
    shadow: "{shadow.raised}"
  detail-tabs:
    className: "SegmentedControl variant=native-tabs (ui-segmented-native)"
    trackColor: "{colors.surface-secondary}"
    segmentColor: { light: "{colors.surface}", dark: "{colors.surface-tertiary}" } # the selected segment, raised like the macOS control
    selectedInk: "{colors.label}"
    typography: "{typography.caption}" # font-semibold! selected / font-medium! rest
    rounded: "7px track, {rounded.control} segment"
    shadow: "{shadow.raised}"
    separator: "{colors.separator} hairline between two unselected neighbours"
  list-display-toolbar:
    className: "ListDisplayToolbar + SegmentedControl variant=text-tabs"
    selectedInk: "{colors.label} by default for all text tabs; {colors.accent} only through selectedTone=accent"
    indicatorColor: "{colors.label}"
    typography: "{typography.footnote}" # size="regular" (default): 24px row, 12px gap
    height: 32px
    padding: "0 12px"
    motion: "100ms color and underline opacity crossfade; no moving indicator"
    largeSize: 'size="large": {typography.body}, 28px row, 16px gap; used by the Overview usage unit control'
    descriptions: "Each metric option can attach a Tooltip and aria-describedby text to its actual focusable button"
  scroll:
    className: "ui-scrollbar + ui-scrollbar-thumb"
    width: 6px
    topEdgeFade: "ScrollPane topEdgeFade opt-in; activates above scrollTop 1px; alpha 25% at 0px, 75% at 5px, 100% at 12px"
    bottomEdgeFade: "ScrollPane bottomEdgeFade opt-in; activates with more than 1px below the viewport; mirrors the top fade"
---

# Antiburn desktop design system

The token reference is the YAML front matter above. Light and Dark live in one file:
every `colors` entry carries both values, and only those values differ between themes.
System follows changes to the OS appearance and uses the same Light or Dark palette,
including its opacity and native system colours. Reduced transparency applies equally
to System and the corresponding explicit theme.

## Desktop design principles

- Show the normal task first. Hide optional sections with no confirmed items.
  In Settings, let signed-in users refresh eligible workspaces.
- Keep routine status short and tie it to current evidence. Put notices beside
  the task they affect. Show an alert only when the user needs to know about an
  action failure or a current problem. Do not put expired or superseded
  conditions on the normal screen. Let background recovery run quietly.
- Keep an action in place while loading, saving, or switching states. When an
  action needs a prerequisite, show that prerequisite in plain language.
  Keep an editable choice editable after Save.
- Show switches only when they can change the setting. Use a setup action for
  a setting that needs setup. Use short status text when an action cannot run.
- Recover automatically when it is safe. Otherwise, put a working recovery
  action next to the error. Do not retry a change without the user's approval.
- Review first use, returning use, and a current failure in the actual window.
  Check that keyboard focus and the main actions stay in place at narrow widths
  and larger interface scales.

Notes for what isn't expressible as a token:

- **Overview panels** — the usage meters use a card background and inset
  outline. The checks and sessions section fills the remaining column without an
  outer card. Both retain 16px internal padding. A unit control that heads a whole block uses
  the large text-tabs size; a toolbar control uses the regular one. Individual burn findings match
  compact session cards: `bg-session-card`,
  `--radius-popover` corners, 12px horizontal and 8px vertical padding, 6px gaps,
  and `hover:bg-surface-secondary/50` with the shared `session-card` transition.
  Finding rows have no separator lines. “Recent” sits at the left
  of the sessions header, on the same baseline as “All sessions”, with both using
  `type-caption text-label-secondary`. Rows that share columns are one grid with subgrid rows,
  never a stack of flex rows. A list that ranks sessions by a figure draws every figure the
  same: plain text, with no pill, flame, or high-cost mark at any magnitude, because the order
  already says which is large. A missing figure leaves its cell empty rather than showing a
  zero. When the page narrows, a secondary column hides and its grid track goes with it, so
  the remaining columns keep their places; when the page shortens, the list yields rows from
  the end, so the chart above it keeps a usable plot height. Both answer a container query, not
  the window. Every cost figure in the app is an estimate at list rates, never a bill, and its
  tooltip says so in one muted line. The provider limits card is the one side panel: only the
  Overview shows it, every other section keeps its full workspace width. It takes its width
  from the window with a clamp — the page needs the width more at small sizes and less at
  large — keeps the full window height between its margins, and scrolls alone when the accounts
  outgrow it. It uses the popover corner, the opaque `surface-window` fill under the
  `surface-sidebar` tint, and the `shadow-stats-card` outline with no drop shadow. The Overview's
  usage card has no outline, shadow, or fill, so its banner sits on the window background.
  During first run, hide the usage card and Recent sessions until the user advances past
  Session checks. Keep data collection active while they are hidden. The subsequent completion
  step shows “You’re all set!” and Get Started beside Back, with no Enhance or Skip action. It takes the same card and fills the free height between them. The config checks grid
  that replaces it has no card.

- **Overview cost chart** — show daily estimated cost as side-by-side columns, one per source
  agent, for the latest 30 days. Each agent takes its `agent-*` colour: blue for Claude Code, grey
  for Codex. Keep agent colors stable and name each agent in the
  legend. Do not show the previous period. Leave gaps for unknown costs and mark
  incomplete days; tooltips distinguish unpriced usage from known subtotals.

- **Hero figures** — every row of headline figures in the app is one `HeroFigures`: a
  `type-callout text-label-secondary` label over a `type-hero-figure font-mono` number in the
  `measure` ink, with a `type-caption text-label-tertiary` line under it, cells parted by a
  hairline, stacking when their container narrows. A figure's method goes in its tooltip.
  A new headline number joins this row rather than drawing its own.

- **Popover spend summary** — one shared `surface-card` card uses `rounded-control`,
  a 12px top inset, 8px side insets, 12px horizontal and 8px vertical internal padding, and three equal columns with 8px gaps.
  The following component owns the gap below the card; the summary adds no bottom padding.
  Every cost uses system sans with `type-title-3 font-semibold!`; each secondary line
  uses `type-footnote text-label-secondary` without an added top gap. `SegmentFigure` supplies
  tabular numerals. The secondary line keeps the token count in `label-secondary`, then
  renders the middle dot and period in `label-tertiary` with 4px side margins around the dot:
  `1.35B · 7 days`. Periods read Today, 7 days, and 30 days,
  while accessible labels retain Last 7 days and Last 30 days.
  Token units remain accessible but visually implicit. If cost is unavailable, the
  token count becomes the primary figure and only the period appears below it.
  The summary has no column dividers, individual card shadows, or entrance animation.
  The shared card uses `shadow-stats-card`: a uniform 1px inset outline that follows
  its rounded corners. `stats-edge` uses pure black at 4% in light mode and pure white
  at 5% in dark mode, so no single edge reads as a divider.
  The collapsed provider row uses a 16px leading inset, 10px top padding, 6px bottom padding,
  and 4px horizontal radial padding, so the first ring aligns with the summary's 20px content
  inset. The expanded row uses 4px bottom padding. The disclosure keeps its visual size and
  has a centered 40px square hit area in both states. A 12px gap separates its slot from the
  provider group.

- **Utilities** — every `colors` key is a Tailwind utility via `bg-/text-/border-<name>` (e.g.
  `bg-surface`, `text-label`, `text-system-green`). Use `bg-accent-fill` for accent backgrounds; the
  live system accent token resolves incorrectly when used as a `background-color`.
- **Floating surfaces** — use the shared `.ui-menu` and `.ui-tooltip` chrome. Feature code must not
  recreate those materials in an independently positioned panel; use an existing primitive or add a
  documented shared component.
- **Type scale** — `.type-*` classes, declared outside any `@layer` in `src/styles/typography.css`.
  Unlayered CSS outranks Tailwind's `utilities` layer, so overriding a baked-in weight needs the
  important modifier: `font-normal!` (as `SectionGroup` does) to soften a heading step, or
  `font-medium!` / `font-semibold!` to make a body step carry a small label or a short alert
  title. Pair the modifier with a `type-*` class; it changes weight only, never size. `italic` is
  the one permitted style variant, for a placeholder sentence in an otherwise empty list.
- **Icons** — `lucide-react`, inherits `currentColor`. `size` 12 (footnote) / 14–16 (default) / 24
  (feature); color with `text-*`; `strokeWidth` 2 (2.5–3 tiny marks, 1.5 large/chart); `shrink-0` in
  flex; decorative → `aria-hidden`.
- **Vendor brand marks** — `renderAgentIcon` uses official color artwork when available,
  with Cadence's themed marks for the remaining vendors. Naturally monochrome logos
  remain monochrome. Every neutral icon uses a single-color CSS mask derived from the
  same SVG, in `text-label-tertiary` ink. Kiro omits its app tile background
  from the mask. Amp uses its unboxed monochrome wordmark. Kiro's eyes and OpenCode's interior remain negative space through
  luminance masks; other marks use alpha masks. There is no separate neutral path registry.
  Oh My Pi uses its recorded official gradient SVG for both appearances, without its
  background tile. Its centered `10 14 44 44` viewBox reduces the glyph by about 9%
  relative to the previous `12 16 40 40` glyph crop at every requested size. The neutral appearance masks that same artwork. Theme selection
  follows `data-theme` and the system preference through `src/styles/base.css`.
  Artwork provenance and checksums live in `src/assets/agents/provenance.json`.
  Devin uses its current official hexagonal symbol, without a background tile, in the
  existing `windsurf` icon slot. Vendor colors do not replace chart tokens.
  The HUD draws Anthropic's usage bar in the hex `simple-icons` records for the Claude
  mark, read from the package rather than written into the palette. The bar raises the
  saturation of that hex and keeps its hue and lightness. A published brand value is made
  for a filled mark at 18px, and a row of 6px dots on an uncontrolled desktop needs more
  chroma to read as the same colour. The lift is a factor applied to the package value.
  Session cards omit the mark from the model line. Instead, each card places a decorative 40px neutral
  mark at 5% opacity in light mode and 6% in dark mode, cropped 6px beyond the lower-right edge. The
  denser Antigravity mark scales to 90% inside the same box for equal optical weight. The card clips
  overflow, and the mark ignores pointer input and assistive technology. The model tooltip keeps the
  vendor mark and source name for explicit identification. It does not repeat repository metadata,
  which remains in the card's trailing context row.
- **Burn Checks** — `BurnCheckIndicator` owns the feature palette and iconography. Failure uses
  `burn-check-failure-fill` for arcs or marks and `burn-check-failure-text` for wording. Pass arcs
  and terminal ticks use `burn-check-pass-fill`. A passing session-card verdict uses the same cyan
  with semibold sentence-case `X/Y passed` wording, counting assessed checks only. A failing
  verdict uses semibold failure ink with `X/Y failed` wording instead; the two never appear
  together, so the verdict is always a single phrase. Unassessed arcs and
  lifecycle marks use `burn-check-neutral`. A compact session-list verdict uses system monospace with
  `type-footnote tabular-nums text-label-secondary` and aligns its text to the card's 8px content
  gap. The verdict omits unassessed checks entirely, counting them out of both the numerator and the
  denominator. Failure wording uses semibold weight. Compact Lucide indicators use a
  15px visual size. Compact segmented dials remain 14px with a 1.5px optical stroke and 14-degree requested
  gaps. A text-bearing indicator shifts down 1px for optical alignment with the monospace verdict.
  Main collection rows that are not assessed form an 8px grid. When an assessed group follows,
  leave an 8px gap without a divider or top inset.
  In the main report, show actual failures first. Keep awaiting, passed, and
  snoozed checks in their own groups. Show all active checks without a lifecycle
  and without running work
  in a neutral `Not assessed (N)` disclosure only when N is at least one. Keep
  these rows hidden by default; the disclosure makes them reachable when needed.
  Start it collapsed; search opens and focuses its target. Collapsing a focused row
  returns focus to the disclosure. Never describe an unassessed row as failed.
  Keep checks without a saved result in Not assessed, including during checking.
  Do not create a separate Checking group or show a provisional pass.
  Keep saved findings and passes in their result groups during new work, errors,
  and reviews without a status change. Keep selection and keyboard focus on the
  same check during group transitions. Use one shared concise status presentation
  in the collection, detail, Overview, reachable popover, and accessible labels.
  Show Snoozed beside retained results in both visible and accessible status text.
  Installed checks retain `Not assessed`, `Passed`, or their saved failure label.
  Append `Checking` while work is queued or running. Show catch-up and activity
  waits in detail rather than replacing the saved result. Keep this progress visible
  beside saved results and after reviews that do not write a status. Show a valid remaining
  event count only in detail, such as `Needs 3 more tool results.`, after catch-up.
  In the detail body, combine progress and the saved outcome in one neutral panel.
  Label the retained outcome `Saved check result` or `Saved check results`; it is
  not necessarily the latest completed work. Show its explanation once. Do not
  stack a separate passing panel beneath Checking. Keep actionable errors first
  and separate, and retain finding evidence below the combined status. Use
  `check`, not `assessment`, in app-owned display prose.
  Snooze takes priority. Definition, source, and provider errors do not replace
  `Not assessed` or a saved outcome; show their reasons in detail. Keep saved outcomes in their result groups and detail
  content. Do not append source waits, review counts, or no-write outcomes to the
  progress label. Use monospace without a spinner or an extra status row. Waiting
  text stays still. Only checking text animates, with `activity-row-title-shimmer`.
  The loop stops under reduced motion. Built-in checks keep their supplied checking counts and
  use `Verifying` for verification waits. Announce
  selected-check status changes with a polite live region. The Passed disclosure
  counts its rows; assessed-result summaries count only confirmed passes.
  Installed definition and execution errors use short detail titles such as
  `Input too large` or `Check needs fixing`; keep explanations out of card labels.
  Their detail panels reuse the passing-panel geometry: `rounded-control`,
  `bg-surface-card/75`, `p-4`, a `gap-3` leading icon, and `type-callout` content.
  Use a decorative 14px `CircleAlert` in `text-system-red` for an execution or
  definition error, not the failure palette that represents an assessed concern.
  Show a semibold `text-label` title, a short `text-label-secondary` explanation,
  and the available YAML path and line/column in wrapping caption text.
  Put the keyboard-accessible `Open check file` action with an external-open icon
  with the location. Open the file in its default application; do not imply an
  editor line jump. Keep open failures inline beside the action and preserve the
  diagnostic. Put useful decision, YAML field, input path, fitting cause, and local
  limit details in a collapsed, keyboard-accessible `Technical details` disclosure.
  Use compact label/value rows. Keep prose and numeric limits in system sans;
  use monospace only for code and technical identifiers. Show the safe diagnostic
  code once as a muted line without a repeated label. Omit affected-session counts,
  repeated primary explanations, and unrelated stored-analysis boilerplate. Keep
  source causes short rather than repeating saved-history limits. Retain the full
  diagnostic payload for debugging.
  Do not display raw failure strings or provider bodies. Label estimated tokens
  as estimates. Distinguish a preparation resource stop from exhausted fitting;
  it does not prove that further permitted reductions could not fit. Keep its
  detail title short, such as `Could not check`.
  Show errors before empty or passing content, retain earlier valid findings, and
  group repeated errors without hiding distinct file/decision locations. Do not
  repeat one source issue as both an error and an information card. Show capture
  alerts only for current capture failures, not old gaps during healthy capture.
  Keep primary alert copy short and free of source-version labels. Keep diagnostic
  codes in the collapsed technical details. Put distinct extra issues
  in a separate collapsed disclosure with a visible count. Announce a selected
  check's new primary error even when its saved result does not change. Do not
  add a session-open link for definition or fitting errors. Successful shortened
  inputs use the same panel with a tertiary information icon and the title
  `Input shortened`; they are not failures. Clear stale errors after repair. Keep
  error and waiting labels still; only Checking animates. Show a retry promise
  only when retry work is scheduled.
  Search keeps its last loaded check destinations after an availability error.
  Show `Could not load checks.` with a keyboard-accessible `Retry` action for
  failed reads, failed availability events, or subscription failures. Keep other
  destinations usable. A successful current snapshot clears the read error;
  a failed subscription also needs a successful subscription retry.
  When Ignored Instructions reports priority sampling, place a small tertiary
  information icon next to its detail title. Its shared tooltip explains that
  likely conflicts are checked first and later checks can reduce the remaining
  unassessed gap. Smart Check cards place evidence limits in the shared
  `Tooltip`, immediately beside the actual card title, such as Git Style or
  Quality Review. Do not add a separate Details heading. Use a lightweight 14px tertiary
  info icon in a keyboard-focusable span. Open on hover or focus, with no button,
  click toggle, control fill, or separate row. Keep source and historical-evidence
  limits readable in the tooltip. Show instruction path and line metadata once.
  Show the main occurrence inline without an occurrence picker or duplicate cards.
  Smart Check findings use a summary-first compact card. Show the saved finding
  observation as soon as the target loads. Keep instruction and action, reads
  under review, task and work, or skill and related work behind a matching
  disclosure, collapsed by default. Do not show transcript
  previews, large evidence skeletons, or a reserved evidence height. Request
  evidence only when the user opens the disclosure. Loading and failure statuses
  stay compact inside it; unavailable evidence never replaces the finding summary
  or creates an empty evidence panel. Keep one useful status and a retry only for
  request failures. Bind the summary, excerpts, and citation destinations to one
  occurrence. Retain that occurrence after a list reorder; replace the complete
  snapshot when the occurrence disappears. Keep loaded details mounted when a
  check or window section becomes inactive. Pause new evidence requests while
  hidden. Returning from a session card keeps the retained occurrence. Hidden
  evidence responses do not emit reader events. Keep the complete snapshot after
  a refresh error. Show task context and decisive earlier events with their source
  labels only inside the disclosure.
  Installed findings show `Assessed input` and optional `Input omissions` for the
  assessment that wrote the displayed status. Render these as generic JSON values
  with their original nested structure, scalar/null meaning, backend explanation,
  and limitations. Do not apply tool/request heuristics or show full original
  output as assessed input after fitting. Keep raw JSON in an optional disclosure.
  Legacy evidence without saved preparation uses explicit `Original source`
  labels and the limitation that exact assessed input was not saved. Its request
  text, tool names, arguments, and results retain readable source fields. Show each finding
  observation once. Snooze failures retain the report and offer an action-specific retry.
  Show review counts once at check level. Keep skipped comparisons separate from
  reviewed answers. Terminal zero-target work uses Nothing to assess in neutral
  ink and stays outside Passed checks. A context-blocked review shows the model
  context message and recorded counts without retrying unchanged inputs.
  Stop Checking when runnable work ends. Keep partial findings visible after
  review stops; unanswered or skipped work does not become a clean result.
  Over-exploring uses one Files read section. Nest each result under its explicit
  request binding. Show each path and request time once, even for repeated reads.
  Label requested limits and returned ranges separately. Keep returned contents
  collapsed behind Show file contents / Hide file contents. Expansion controls
  expose their expanded state. Scope Creep uses Proposed work or Attempted work
  from typed evidence, with Recorded work for older findings. Skill Opportunities
  uses Relevant skill and Recorded work. Paths, commands, and timestamps wrap
  within the reading column at narrow widths and large interface scales.
  Excerpts can grow beyond this minimum. Background refreshes keep the loaded
  content and pause stale citation navigation instead of showing a skeleton.
  Session-card rows use a 2px interline gap inside unchanged 12px vertical card padding.
  A current result with all checks passed uses an outlined ring and tick.
  Session cards keep the passing verdict visible above the title.
  Failed and non-result states keep their explicit verdict wording. Session cards use
  fill alone in the default state, without inset top or bottom edges; their existing hover, tooltip-open, and selected fills
  remain unchanged. Their interaction transitions only the background fill and opts out of the generic
  role-button scale and opacity feedback, so thin Burn Check icons remain raster-stable. Cards within one date group use a 12px gap; date headings retain their existing
  8px separation from the next group. Hover-only repository and time metadata and the decorative
  vendor watermark form a paired opacity crossfade. Both wait for `--duration-fast`, then transition
  linearly over `--duration-medium`; metadata fades in while the watermark fades out. Pointer exit
  reverses the transition without a delay. The same state persists while a card tooltip is open.
  Keep the last completed Burn Check counts on session cards while the session changes.
  Identify previous results in the tooltip and accessible label.
  Before the first result, use a short waiting label.
  Omit retry times, assessment times and details about background work.
  The Burn Check tooltip uses system sans and groups details as Failed, Passed, then Not assessed.
  Its `type-callout` title uses semibold weight; group labels remain medium.
  It reuses the circular Burn Check alert, pass, and neutral icons in a leading 14px column. The
  Failed heading uses the same tertiary ink as other group labels; failed row text uses
  `burn-check-failure-text`, and the failed icon uses `burn-check-failure-fill`. Not-assessed rows omit their repeated “not assessed” suffix. The group
  heading remains the visible and accessible status, so row icons stay decorative. The tooltip has
  no repeated result summary or “Open the session” footer.
  Session-detail check cards and expandable rows share the tooltip's individual-check marks:
  a 14px `CircleAlert` with a 2.5px stroke and `burn-check-failure-fill` for failures,
  and a 14px `CircleCheck` with a 2px stroke and `burn-check-pass-fill` for passes.
  Failure wording and evidence use `burn-check-failure-text`, including card tooltips
  and expanded guidance. Passing row wording stays neutral. Unassessed checks remain
  omitted from the detail cards and rows.
  The usage section of the collapsing popover header starts with provider limits, followed by spend totals when available.
  Subscription usage leads with tokens and shows estimated dollars in the secondary row. Non-subscription usage leads
  with estimated dollars when available and show tokens in the secondary row. Its separator is inset twelve pixels
  from both popover edges. The session toolbar starts eight
  pixels below that rule. The list shows live sessions and sessions with valid activity timestamps
  from the previous three hours. It groups those rows by local calendar date, including Yesterday
  when the window crosses midnight. When the list is empty, say “No current sessions” and explain
  that live sessions and recent activity appear here.
  The list viewport extends to the bottom of the popover. Place “Open all sessions in main window”
  in a 40px target, centered eight pixels above the bottom edge. Position it absolutely over the
  viewport so the list scrolls beneath it. Use `hover:bg-surface-overlay` for an opaque hover fill.
  Add 56px of viewport bottom padding so the final row can scroll clear of the link.
- **Themes** — three sources, in cascade order. The system light/dark preference is the default. A
  platform whose webview exposes live system label/separator/accent tokens picks those up through
  `@supports`, so text and chrome track the OS exactly. Detect native accent support
  separately from system labels: use `-apple-system-accent-color` when available,
  then `-apple-system-control-accent`, otherwise the documented palette. A platform without them takes an explicit
  `<html data-theme="light|dark">` palette, which is deliberately more opaque because there is no
  window material behind it. `prefers-reduced-transparency` makes the window and popover surfaces
  solid in every branch.
- **Platforms** — `<html data-platform>` is set once at startup (`src/lib/platform.ts`); the few
  genuinely platform-specific rules key off that attribute rather than branching in TypeScript. Only
  the design foundation is allowed to read it, so a component never asks what platform it is on.
- **Focus** — the focus ring is keyboard-only on every platform: it paints under
  `html[data-keyboard]`, which `src/lib/focusModality.ts` sets on Tab and clears on any pointer
  press. This is deliberate — webviews paint `:focus-visible` for programmatic and
  window-activation focus too, which would put a ring on a window that simply reopened. Buttons use
  the arrow cursor by default. A full-row disclosure can use `cursor-pointer!` as a click affordance.
- **Motion** — `prefers-reduced-motion: reduce` clamps every animation and transition globally
  (`src/styles/motion.css`). A surface that still needs a hint of movement re-states a short
  duration there, with the reason. The segmented control's reduced-motion fill and the anchored
  content presenter's opacity-only handoff crossfade over 60ms instead of swapping instantly. An
  ambient loop stops instead of shortening: no duration makes a loop acceptable, so the
  activity-row title shimmer in `src/styles/session-rows.css` sets `animation: none` and keeps its
  resting meaning — the title paints as plain primary text. The live-session sweep in
  `src/styles/hud.css` stops the same way and holds a steady brand-tint mark on the next segment
  to light: a colour, not movement.
- **State** — style the headless control primitives via `[data-state]` / `[data-highlighted]`, not
  `:hover`.
- **Scroll edges** — use the shared `ScrollPane` `topEdgeFade` prop when scrolling content needs to
  dissolve into a fixed top boundary. It masks only the viewport contents after `scrollTop > 1`;
  opt into `bottomEdgeFade` to mirror that mask while more content remains below. The bottom
  boundary updates on scroll and content or viewport resize. Keep scrollbars outside both masks;
  keep fixed labels outside `ScrollPane`. Do not recreate the effect with an overlay, fill, backdrop
  blur, or feature-specific gradient.
- **Settings type ladder** — one descending step per level, set by the `ui/` primitives rather than
  per-pane: pane title `type-title-2` (`Pane`) → group header `type-title-3 font-normal!`
  (`SectionGroup`) → row label `type-body` (`Row`) → row description
  `type-footnote text-label-secondary`. Only the pane title is semibold; below it size and contrast
  carry the hierarchy. Hand-rolled rows must match `Row`'s label type.
- **Checks settings**: Use sentence case. Keep one `Model-based checks` group
  with one compact configuration `Card` owned by `ChecksStepSettings`. Normal use
  shows the master toggle and a visible saved-connection list. Keep `Add connection`
  in the list header. Each row has one quiet actions menu with `Edit` and `Remove`.
  An inactive row has an explicit `Use` action; the selected row has a quiet
  selected mark. Selection does not claim connection health or a passed test.
  Keep menu actions keyboard-accessible and restore focus to the row's menu
  trigger after dialog dismissal. Use readable provider/model labels and stable duplicate
  numbers instead of internal IDs. Do not add a connection-name field.
  Keep setup available while checks are off. Do not add a `Decision model`
  heading, nested provider card, or manual Model limits controls.
  Add and edit use one named modal dialog with stacked full-width fields and
  labels above controls. Show the Provider picker only when adding. Omit redundant
  provider subtitles, internal model-code subtitles, field-by-field dividers, and
  nested cards. A saved credential shows a compact Saved state and Change action;
  never insert a fake password. Keep rare credential removal separate from
  connection removal and retain its shared-key warning. Keep secrets out of the
  normal view. The footer has secondary Test connection, Cancel, and one primary
  Add connection or Save action. Keep one short sample-data/charge notice and test
  status by Test. Save does not select another connection. The first saved
  connection becomes selected without enabling checks. Use explicitly selects a
  saved connection; focus alone never changes routing. Use the shared type scale
  and field spacing rather than shrinking text. Keep actions reachable at 200%
  interface size. Contain dialog focus, restore it to the opener, and handle Escape
  like Cancel. Confirm connection removal. Removing the selected connection turns
  checks off and clears selection, including when it is the last connection.
  The empty state keeps Add connection available and preserves saved results.
  Keep Check files and Model usage as full-width accordion rows inside this same
  card, with matching row padding and separators. Both start collapsed. Put the
  short usage summary with its accordion header, not below a closed disclosure.
  Allow that summary to wrap at larger interface sizes. Omit unknown values and
  absent cost estimates. Do not replace them with zero. Hide the usage section
  when it has no current recorded information to show.
  Check files starts collapsed and shows only enabled folders with a confirmed
  positive physical check-file count. Show actual container paths, per-folder
  counts, and a platform-specific open action. Do not show
  an aggregate logical count without reliable discovery readiness. Keep paths
  wrapping and counts distinct from readiness. Omit missing, paused, empty, and
  uncounted folders. Load a fresh list on each visit to Checks settings; do not
  add a Refresh folders control or show old rows during that load. Never present
  an installation template as an openable discovered folder. Usage leads with recorded requests and estimated cost for
  this device. Use one empty sentence instead of zero-filled diagnostic rows.
  Keep supported usage fields when another field has no value. Omit unknown
  request counts and diagnostic explanations from this settings view. Stored
  accounting and delivery safety do not depend on which fields the view shows.
  Put toggle errors beside the toggle, connection read errors and Retry by the
  list, dialog action errors by the actions, and folder-open failures by their
  row. Preserve draft values through recoverable errors. Mark active state
  unconfirmed when recovery readback fails. A confirmed null selection is not a
  read failure. A pending connection operation has an explicit Retry action that
  remains reachable after its row is removed or Settings reopens. Show it beside
  the connection list or in the open editor, not in both places at once. Keep
  typed fields until a result bound to that Save submission proves completion.
  Do not finish an operation from a settings read, search, or render. Keep Run
  checks available to turn off during recovery; block new enablement until the
  operation settles. Native Jev labels omit release
  versions and distinguish connections when several exist. The master-row
  subtitle says that check files define which session data goes to the provider.
  Search reveals and focuses the actual dialog field or secondary disclosure
  once. It does not save, test, open a folder, or change routing. A busy form waits
  before completing search focus. When Model usage has no visible content, its
  search result focuses the Model-based checks group without selecting a control.
  Keep the standard separation between groups.
- **Cloud folder settings**: Use the same folder editor as onboarding. Keep
  saved folders visible while the app rechecks status and workspace access.
  Show one short sync status above the editor. Put sessions uploaded before
  sessions left, then show remaining bytes when available. Omit transfer
  stages and in-flight counts. Keep errors that need action visible.
  Use a lower bound for remaining work while discovery runs.
  Show exact remaining counts and bytes only when the worker supplies them.
  Show `Up to date` only after the worker reports complete coverage and no
  remaining work. Offer a retry when the first read or a refresh fails. Keep
  the upload switch separate from folder consent.
  Show the switch only after approval and when it can change the setting.
  Keep refresh, sync and folder actions in place during a background read.
  Disable **Sync now** and label it **Syncing..** during both automatic and
  manual syncs. Keep manual check results below the live status.
- **CLI card** — the last card in the Agents pane presents the CLI as an internal runtime
  managed by antiburn. Show no description. Show the terminal command line only when that
  command needs a fix.
  Place the secondary version beside “CLI” and keep green Installed beside the runtime
  name, using compact icon-free status badges: `type-caption`, `font-medium!`,
  `rounded-control`, `px-2`, `text-system-green`, `bg-system-green/10` and
  `border-system-green/25`. Keep Test passed as plain green text without an icon. No vertical
  padding; align badges to the title centre. Reserve the title slot for Installed;
  show compact test results beside the maintenance buttons. Use body-sized warning text,
  a state icon and `text-system-orange` below the name when recovery is needed.
  Place a direct Repair action beside recovery warnings while details are collapsed.
  Keep integration management in the agent rows. Use collapsed Technical details
  with compact spacing and content aligned to the card text.
  Technical details groups maintenance actions and startup-test
  scope separately from location and diagnostics. Version does not repeat there.
  Use Stethoscope for Test and Wrench for Repair; omit CLI from their button labels.
  Place a square 32px ghost copy button immediately beside the location label with a 40px hit area.
  Swap its copy glyph for a check on success and show “Copied!” in a reserved
  adjacent slot with `gap-1` for two seconds. Announce the feedback, preserve the selectable
  path on failure, and clear stale copy feedback when runtime status changes. Keep the compatibility export out of Settings: do not expose
  terminal setup, export/removal controls or PATH status. A successful CLI execution test does not establish vendor integration
  success. Use shared buttons, disclosure and Settings row treatments.
  CLI maintenance buttons reserve `min-w-28` for one changing label and a 12px icon.
  Use operation-specific busy labels and `LoaderCircle` with `motion-safe:animate-spin`.
  Disable all CLI actions and reject repeat presses while an operation is pending.
  Keep status text static. Announce Repair completion inline even if status is
  unchanged, beneath maintenance controls; keep startup testing as an explicit next step.
  Label raw troubleshooting output Diagnostic within Technical details. Show no success for
  failed operations, and discard feedback when the underlying runtime status changes.
- **Window chrome** — a window that hides its native title bar owns the drag strip and the matching
  top clearance in the webview; a window that keeps native decorations must not reserve that space.
  Keep that decision in the window's own layout, not in the shared primitives.
- **Sidebar summaries** — Agents and Sessions show their scan counts; Checks shows the
  unsnoozed count as “N to fix”. Limits shows the Overview subscription percentages in
  account order, separated by “ / ”. Use trailing `type-caption`, `label-secondary`,
  tabular figures. No duplicate footer pills. Agents opens a summary page with session
  links and an Agent settings action. Memories shows a file count once known; omit it
  before the first successful read and until onboarding completes. During
  onboarding, the sidebar, menus, and keyboard shortcut keep Settings disabled.
  The completion screen can open the CLI card in Agents for a confirmed CLI problem.
- **Onboarding docking** — completed step cards share a view-transition name with their
  sidebar destination and shrink into that row. Checks and its result dock into Checks.
  Each step after Welcome has Back; Back changes the visible step without restarting
  completed work. Reduced motion applies changes immediately. On compact windows the
  closed navigation drawer provides no visible docking target.
- **Settings text** — a pane starts with its title. Only Agents has a pane description, one line that
  applies to every switch below it. A row shows its label alone when the label is clear.
  `Row` then uses a 44px minimum height. Otherwise add one line. Keep a line about data, cost
  or a consequence visible. Use a website link only when a decision needs more detail.
  Give a card a heading only when the pane title does not already name its content.
  Sessions stays one page, so Settings search finds every row.
- **Settings row information** — `ToggleRow` can move a line that only explains a term behind
  an information icon beside the label. The icon opens the shared `Tooltip` to the right, so it
  does not cover the next row. The switch keeps the same text as its description for assistive
  technology. These rows keep the 44px label-only height. Search focuses the switch, not the icon.
  Use this treatment only for Local checks and **Show live session map**.
- **Overview stacking** — the usage card sits at the top and Recent sessions at the bottom.
  Recent sessions has no card: its heading and rows sit on the window background. Free space
  collects between them.
- **Overview usage banner** — both Usage tabs draw their chart behind the figures, not under
  them: the Cost tab's daily spend by agent, and the Subscription tab's weekly fill and 5-hour
  peaks in `context-stroke` tints. Subscription uses a fixed 0–100% scale with guide lines
  and labels at 0%, 25%, 50%, and 75% inside the plot's right edge, inset by `space-lg`.
  Omit the 100% label but keep the top of the scale at 100%. The plot, dates, and hover
  targets use the full width. Reserve 3rem (`--overview-banner-value-axis`) beside the
  header controls to keep them clear of the labels.
  Axis labels use secondary caption ink and stay outside the plot's fade and entrance animation.
  Cost scales to its own peak and has no value axis. Both plots fade toward the top.
  The figures and the unit tabs share the top
  row; when the figures need the full width to stay side by side, the tabs move to a row above. A date row (every 7 days and "Today") and then the key close the card, and the lower half shows a tooltip for each day:
  a `UsageBannerTip` card with the day's figure and one row and share bar per layer. The
  hovered day takes a faint band, and on the Cost tab the other days' columns dim. With more
  than one subscription account, a figure picks the account the banner draws.
  The usage card has no fill and no outline and takes the page's free height, so the chart grows with the
  window.
- **Overview config checks** — a grid of check cards, as wide as the space allows (at least
  14rem each): the tinted category icon, the check name, its result, and for a failing check
  the estimated burn, with the agents as a watermark. Failing checks come first, highest burn
  first. Every card has the quiet card fill and no outline; a failing card shows its failed count
  in the failure text colour, and every other status is neutral. The category icon is the bare
  glyph in its check colour, with no tinted circle. On hover, a card takes a faint tint of its icon colour.
- **Overview Recent sessions row** — the check icon leads the row, then the title and models,
  tokens, the cost or limit share, the check phrase, and the time, right-aligned, last.
- **Data views** — a view that shows figures (Session Detail, the Overview) keeps the home
  screen's density of styles. One data size per view: every figure, row, and data label is
  `type-body`; hierarchy comes from ink and weight, and size changes are reserved for a hero
  title or figure, guidance prose (`type-callout`), and footnotes. No heading that restates its
  content, and no caption label over a self-evident value — identification that is genuinely
  needed uses an icon with a tooltip. A figure's method belongs in its tooltip, not beside it: a
  hero figure has room for a name and no room for a method. Every horizontal bar uses the usage
  meter (`SegmentedMeter`) silhouette; judgment is carried by ink, never by a multi-color bar.
- **Last-known limits** — a provider limit reading that is kept after its check failed for a
  recoverable reason, past the ten-minute grace period, draws its rings and meters at 60%
  opacity. It carries no warning text and no failure color. Its tooltip gives only the age
  ("Last updated 2 hr ago."), and never an instruction. A window whose period reset since the
  reading shows "—" instead of the old figure.
- **Chart color** — color only where it means a category: blue for context, the token series
  colors for in/out, `cost-cache-read` and `cost-cache-write` for the cache layers, yellow and
  pink for cache marks, brand orange for a compaction or carry, and the `measure` blue wherever
  the view draws a reading. One meaning per color across a view: when two marks share a color
  they never share a shape, and a legend names each. Layers rest in the `chart-rest` greys and
  take their color when the key or the pointer names them. A chart with several layers on one
  category stays on one hue and separates the layers by weight and opacity, so a further layer
  never needs a second hue to stay legible. Layer styling is Tailwind utilities on the SVG
  elements, not stylesheet rules. `waste-warn` is its own token because `brand` is too dark on
  the light surface to read as orange beside `system-red-text`.
- **Verdict cards** — a card groups a name with its verdict; the verdict is the mark alone, with
  the word kept for a screen reader, and the card itself is the affordance that opens the
  explanation. The tooltip holds the evidence and the advice at every width. A pane of cards is a
  query container, and its cards answer their own pane width, not the window's.
- **Main window** — the retained main window opens at 1100 × 600 logical pixels with a normal
  minimum of 1000 × 560. The initial outer frame uses at most 85% of each usable display dimension,
  including native chrome. A smaller work area takes precedence over the normal minimum. Saved
  user sizes can exceed the initial cap and remain constrained to the usable work area. It paints the opaque
  `surface-window` canvas. A shared titlebar spans the window, 40px high at 100%. macOS reserves 78 native logical pixels
  for native traffic lights, matching the 32px center spacing of adjacent toolbar icons. Native button centers target 20 logical pixels below the
  window top, using AppKit coordinate conversion. Horizontal native positions remain unchanged.
  Resize, display-scale, focus, and fullscreen-exit notifications align the buttons synchronously
  on the native main thread. Creation and reveal also align them. Resize correction does not
  enter the asynchronous dispatch queue. Fullscreen leaves the system-owned controls alone.
  Window destruction removes the native notification observers.
  Windows and Linux replace native decorations with this same toolbar and right-aligned
  Minimize, Maximize/Restore, and Close controls. Caption controls use 44 × 40px targets;
  Close uses `system-red-text` over `surface-selected` on hover. Maximize state follows
  native resize events. Linux adds 4px resize edges and 8px corners, hidden when maximized.
  Windows retains native resize hit testing.
  Action errors appear below the controls on `surface-overlay`.
  Back, Forward, and Search use adjacent 32px-wide, 40px-high desktop targets with
  centered 28px-square hover fills. The toolbar overlays the sidebar's top edge.
  macOS views reach the top window edge without an empty row.
  The top 40px of view content also accepts window dragging and double-click maximize
  on non-interactive content. Buttons, links, inputs, tabs, editable text, scrollbars,
  charts, and explicit `data-no-window-drag` regions keep their own input behavior.
  The overlay passes pointer input through to the view; there is no blocking drag sheet.
  Windows and Linux reserve 40px above the detail pane, Overview, and Limits content for right-side caption controls.
  When Cloud requires reauthentication, a separate “Sign in” button beside Settings
  starts GitHub sign-in. Keep the amber dot static. Use system-orange-tint at 10%,
  20% on hover and 30% on press. Mix 80% system-orange with label ink for contrast.
  Keep the label opaque on press and follow the pill shape with the keyboard focus ring.
  Keep both pointer targets 40px tall within the 28px row. Show the sign-in tooltip
  on focus or after 400ms of hover, 8px beyond the divider or above the drawer button.
  Offer “Cancel sign-in” during browser approval. Keep Settings navigation independent.
  Sign-in failures open the recovery control in Settings > Sessions.
  After a successful sidebar sign-in, replace the action with a noninteractive “Signed in”
  status for 1.5 seconds once the window has focus. Use a checkmark, system-green at 10%
  for the pill and 70% system-green mixed with label ink for the text. Background account
  checks and automatic reconnects do not display a confirmation.
  The sidebar stays visible at 220 CSS pixels when the CSS viewport is at least 720px wide.
  Narrower viewports use a modal navigation drawer; its trigger sits below the shared toolbar.
  Navigation starts below the toolbar
  without a brand header or Search row. Search stays after Forward. Command+K / Control+K
  open the palette. Previously saved collapsed preferences do not change this layout.
  Search opens an immediate, top-centered
  command palette on the opaque `surface-overlay` token, with a standalone 40px-square
  close target, labeled result groups and keyboard focus management.
  The Features, Settings, and Checks groups omit repeated group names beneath results.
  Distinct setting paths remain visible.
  The `command-palette-scrim` gently dims the background with 4% black in light mode
  and 12% black in dark mode. The palette opens immediately without background blur.
  Main navigation uses 28px rows, 2px vertical gaps, 14px icons, and 8px icon-to-label gaps.
  `main-window.css` sets this density over `SidebarNav`'s own 36px rows, 8px gaps, 16px icons,
  and 12px icon gaps, which Settings keeps. A top-level item can nest child rows one level deep,
  right below it in the same tablist. A child row needs no icon of its own and carries
  `data-nested`. In the main window its label starts at the parent label column, 30px from the
  row edge (`--main-window-nav-indent`: 8px padding, the 14px icon, and the 8px gap). A child's
  own hairline separator carries `data-nested` too and keeps that same indent. In `SidebarNav`'s
  default density a child row is 32px tall with a 32px `pl-8` indent and an `ml-8` separator.
  Any row's optional trailing count uses the shared `CountPill`
  (`src/components/ui/CountPill.tsx`): the same 16px-high, borderless, `surface-tertiary/40`,
  tertiary-ink, `font-mono type-metadata tabular-nums` pill documented below for a session
  card's `+N` model count. A row with a count sets its accessible name to its label alone, so the
  count digits stay out of the announced name.
  These local geometry rules use the spacing tokens in `main-window.css`; other source lists
  retain their current density. Overview is the default section; Sessions and Burn checks are
  its peers. Burn checks uses the 14px Lucide `Flame` mark and opens from the checks summary
  in the menu-bar popover. A
  Settings action at the bottom opens the existing Settings window. Command+, (Control+, on Windows
  and Linux) also opens Settings without changing the selected section.
  The sidebar material and divider reach the top window edge behind the toolbar controls.
  The sidebar navigation starts below the shared titlebar. The content region scrolls
  independently of the sidebar controls. A view switch is immediate: the window does not animate navigation. Use the
  documented type scale and keyboard-only focus treatment. Hidden or minimized main windows suspend
  presentation work; blur alone does not suspend it. Native close keeps the existing policy: hide for reuse, or quit on Windows/Linux when the tray icon is disabled.

### Main-window search

The palette opens with Command+K or Control+K, focuses its input, and supports arrows, Enter,
and Escape. It has no entrance, exit, or result motion. Dismissal restores the visible Search
trigger. Successful navigation can focus a destination control. Catalog results use Best match,
Features, Settings, and Checks, limited to five per category. Search is navigation only:
Settings opens its separate window at a stable control ID, and a check opens its disclosure.
Neither path executes an action or changes a setting. Queries stay local and are not persisted.

### Interface scaling

Interface size is a reader preference, not a display-resolution heuristic. The operating
system owns display DPI; the shell applies one native webview zoom factor on top of it.
The supported percentages live in `interface-scale.json`: 90, 100, 110, 125, 150, 175, and 200. The default and Actual Size action use 100%. Do not animate zoom or multiply the
type, spacing, radius, or icon tokens by that factor in CSS.

All app-owned web surfaces follow the same saved preference: main window, Settings,
popover, previews, HUD, HUD detail, and nudges. Native menus, traffic lights,
and operating-system notifications retain native sizing. Before revealing a new surface,
the native window owner applies zoom and supplies its geometry. Existing main-window
bounds remain under user control. Preferred utility-window bounds grow with interface
size but fit inside the current monitor's work area.
Settings remains resizable, with a minimum content size of 721 × 480 CSS pixels
multiplied by the interface scale. The extra pixel protects its 720px navigation
breakpoint from native rounding. The minimum updates when scale or monitor changes
and is capped by the available work area after native chrome. Compact Settings
navigation remains a fallback only when the display cannot fit the scaled minimum.

Layout responds to the resulting **CSS viewport**, not physical pixels, screen labels,
or `devicePixelRatio`. Below 720px, main and Settings navigation use a modal drawer with
Escape dismissal and focus restoration. Arrow keys select tabs without closing the
drawer; activation closes it. Settings rows stack controls at a 360px container width.
Constrained surfaces must reflow or scroll; reducing the chosen zoom to fit is not allowed.
Below 720px, Overview stacks usage and provider limits in one full-width column.
Each pane retains its own bounded vertical scroll area; the wide layout stays unchanged.

`styles/interface-scale.css` owns these adaptations. The shell supplies
`--interface-scale` only to preserve native chrome geometry. On macOS,
`--native-titlebar-clearance` is `40px / --interface-scale`, preserving a 40 native
logical pixel band at every preset, including 90%. Settings keeps its content below
it; the main toolbar shares it outside the traffic-light inset.
The main toolbar reserves 78 native logical pixels horizontally for traffic lights.
Its web controls scale horizontally; hover fills stay inside the fixed native-height band.
Windows and Linux have web-owned titlebars: their 40 CSS pixel height and caption controls
scale with the interface. Compact main navigation reserves the toolbar once above its
trigger, rather than adding a second inset inside the workspace. Drawer sidebars use normal
flow, not the wide layout's absolute positioning. Overview's compact grid has two content
rows, with no obsolete titlebar spacer. Search keeps its input and footer fixed while the
results shrink and scroll inside the viewport-bounded dialog.
Below 720 CSS pixels, Checks stacks its collection and detail in two flexible scroll
regions, so the fixed desktop collection width cannot push controls outside the window.

The Interface size control is a presentational primitive. A Settings-owned search adapter
exposes its stable `interfaceSize` target without changing the value on navigation. Its Settings owner invokes
the dedicated scale command; general settings updates cannot change this preference.
The shell owns serialization, persistence, all-surface propagation, geometry conversion,
and consent-gated change analytics. Reusable native window crates accept values and
geometry only; they must not import app settings, commands, or analytics.

Release validation and its native-platform gates are documented in the
[interface-scale QA runbook](../../docs/runbooks/interface-scale-qa.md). Browser fixtures
exercise layout and interactions; they do not prove native zoom, monitor transitions,
traffic-light clearance, or native preview hit testing.

### Main window collection and detail architecture

The 220px navigation sidebar, 340px collection pane, and flexible detail pane remain visible
when the CSS viewport is at least 900px wide. Below 900px, the collection and detail share
one pane. Activating a row opens detail; Back restores the collection's focus and scroll.
Each pane owns its scroll viewport. Generic pane labels are visually hidden;
the session detail owns its toolbar and scroll area. At the 1000px minimum window width,
the detail retains 440px; at the 1100px default width, it receives 540px.
Selection is immediate, with no navigation animation. The generic collection does not auto-select.
Sessions initially selects the newest active session, or the newest session from today in the
local timezone. Older sessions leave the detail empty. Refreshes preserve the user’s selection;
clearing or deleting a selection does not trigger another automatic selection.
An explicit session target from another window reveals and focuses the compact detail pane.
A newer target request can reopen the same session after Back. The session boundary passes
only a reveal revision to the generic pane; ordinary selection and refresh do not create one.
The default collection uses 40px minimum rows, semantic selected fills, and the shared
keyboard-only focus treatment. Arrow keys, Home, and End select rows; Enter focuses the detail
region. Visited sections retain their state and scroll position while hidden.

`MainWindowLayout` owns chrome and columns. `CollectionDetailPane` owns selection and detail
slots; a custom collection slot owns its own viewport, including any virtualization. These
components do not load feature data or subscribe to domain events. The window boundary observes
the CSS viewport through a ref-counted resize subscription. Sessions supplies the existing virtualized
`SessionList` and shared session detail in embedded mode. Selected session rows use `surface-selected/60` for a softer fill in both themes;
hover and tooltip states retain that fill. This yields a 5.4% black tint in light mode and
an 8.4% white tint in dark mode, without reducing text or badge opacity. Sidebar and generic
collection selections keep their full-strength token;
row density, grouping, badges, and tooltips match the menu-bar list. The 340px collection uses
existing title truncation rather than a responsive layout change. Session cards lead structurally with the
token-burn verdict, while the unique title uses `type-body font-medium! text-label` as the primary row identifier.
Titles stay on one line, truncate at rest, and reveal their overflow at about 45px per second with an
interruptible horizontal transition after a deliberate card hover. Reduced motion keeps the truncated resting
title and disables the reveal.
In main-window Sessions, Session sync uses a passive, borderless `session-sync-pill` at the right edge
of the title line, after fork marks. Its translucent fill sits slightly lighter than the row in both themes.
It shares the cost and limit pills' capsule radius,
horizontal padding, and 1px vertical padding. Its 13px Lucide glyph matches their 13px content
line height and uses steady secondary ink in both themes. CloudUpload identifies an active
transfer or finalization and CloudCheck identifies a copy the workspace accepted. Both glyphs
use the same dimensions. The title gives up space first. Local-only rows without an active upload
have no pill. The shared session tooltip names the active upload destination or the workspaces
with accessible synced copies. Use “Syncing to your Personal workspace” or “Syncing to Team workspace:”
for active uploads, and “Synced to your Personal workspace” or “Synced to Team workspace:” for accepted copies.
Show named Team workspaces on a new line after the colon in both states.
When several accessible copies exist, start each status sentence on a new line.
Row focus exposes the same text in the tooltip and accessible description. The pill adds no keyboard stop.
Routine verdict text uses secondary ink; failure wording retains its status colour. One context row
shows the complete first model in semibold secondary ink, keeps its same-size thinking suffix tertiary, adds a separator-free
`+N` count as a 16px-high, borderless muted pill with `surface-tertiary/40`, tertiary ink, and
`font-mono type-metadata tabular-nums`, and exposes the complete source and model context
in a tooltip. The tooltip leads with the vendor icon and name without a redundant Source label,
groups full model identifiers under one Models label, and gives model values primary contrast.
The first model never truncates. Repository moves to the trailing metadata zone
beside the hover timestamp, appears only while the card is hovered, and exists only when the list spans multiple
repositories or it is the row's only context. The trailing repository does not open a second tooltip. On hover,
repository and timestamp anchor to the card's right edge on the model baseline. An 8px inter-group gap
protects the model cluster, including its `+N` pill, from a long truncated repository. Repository and time form one
`font-mono type-metadata tabular-nums` group with a compact 2px gap around their middle
dot; the timestamp never wraps. When the repository name exceeds
18 monospace characters, the visible timestamp drops “ago”; its accessible label remains complete. The model line does
not reserve inline space for the vendor mark. Group labels use sentence case. A
shared `ListDisplayToolbar` places the pinned activity label and the right-aligned `text-tabs` badge metric control on one row with the labels Cost,
Week %, and 5h %. Its accessible group name replaces redundant visible labels. The selected choice uses primary-label ink and a
primary-label hairline underline by default. Set `selectedTone="accent"` to use accent ink for the selected label while retaining the neutral underline. Each option links its
own shared tooltip description to its focusable radio: Cost explains estimated session cost, while Week % and 5h % explain the estimated share
of the provider limit for that window when available. The control crossfades only color and underline opacity over `--duration-quick`; it never slides a moving indicator.

The Sessions collection starts with a contextual filter header. Its first row pairs the primary Sessions heading with one round `CountPill`
with a trailing Filters menu. Its unfilled icon-only trigger uses a 14px descending-line filter icon, the regular control-height token for both dimensions, and the existing expanded pointer target. The descending lines identify filtering; a “Filter sessions” tooltip appears on hover and keyboard focus. Opening the menu clears the trigger tooltip and prevents it from reopening until the menu closes. The trigger has no resting fill or border. It uses secondary ink at rest, primary ink with a circular `surface-hover` fill on hover, and primary ink with `surface-selected` while the menu is open. It retains its accessible Filters name, keyboard focus ring and shared pressed-opacity feedback.
A compact Today or N days control sits immediately before Filters in the right-aligned action group. The Sessions title and count badge form the left-hand group. The badge shows the exact date-range total as soon as the stream supplies it. When a facet is active, a muted dot and “Showing X” follow the badge. The summary counts matches among loaded sessions and its tooltip explains when that number can still change. The badge and summary tooltips open on hover and keyboard focus. The list shows its loading or check status before it reports “No matching sessions.” An atomic polite live region announces the loaded and matching counts. The range uses secondary caption text.
Both collection totals use the regular `CountPill` size: `type-caption` (11px) with `space-lg` (16px) height and minimum width, matching the check-section count dimensions. Filter and overflow counts retain the compact metadata size.
The Filters menu closes after the mouse leaves its bounds and the trigger by more than
`space-sm` (8px), then stays outside for `duration-slow` (300ms). Re-entry cancels the timer.
Associated tooltip surfaces stay inside this grace area. Keyboard input cancels pointer dismissal
until the mouse returns to the menu or trigger; touch keeps tap-away dismissal. Hover-away dismissal does not restore focus to the trigger, so its tooltip stays closed when the pointer is elsewhere. Escape and explicit menu actions retain keyboard focus recovery. Closing or unmounting
removes the timer and pointer listeners. The grace area does not intercept clicks on adjacent controls.
The range uses a quiet `surface-hover` fill on hover with `px-1` horizontal padding and `rounded-control`.
It shows only Today or N days, with no arrow suffix, and keeps its full accessible label and keyboard focus treatment.
It opens Settings → General at the existing activity-range
control. Its tooltip explains that active sessions are always included. Counts, facet choices, and list empty states share the same eligible
calendar-day collection, including active sessions and rows without a transcript id. High-cost classification uses this same collection across
all agents before facets apply. Its automatic threshold is the greater of $2 or three times the median known cost, with at least eight known
costs required. Known zero costs count; unknown costs do not. High-cost badges, counts, and filtering use the same strict above-threshold comparison.
Agent checkboxes support multiple selection. Check result, Session sync, and Spend use single-choice rows. Session sync sits
above Spend and offers All sessions, Local only, and Synced while signed in on a Cloud-enabled build. The Local only and
Synced menu rows place 14px Lucide Laptop and CloudCheck icons before their labels, using secondary ink and a separate
selection checkmark. Both choices have removable chips and contextual counts based on the other facets.
All sessions includes unresolved Cloud statuses.
Saved choices default to All sessions when unset or while Cloud is unavailable. The menu stays
open across choices. Unselected zero-count options stay visible at 50% opacity but are disabled for pointer and keyboard input. Selected options
and each All option stay enabled even with zero matches, so users can remove or reset filters. Agent menu rows pair vendor marks with visible names, accessible menu labels, and
typeahead text. Vendor marks use 14px in menu rows. Active chips use 12px vendor marks centered in a 14px box to balance their visual weight against the 14px check-result marks. Agent chips show only the mark and remove icon; the whole chip provides its vendor-name tooltip. Failed and Passed menu
rows and active chips reuse the shared 14px Burn Check marks and colors. Active facet labels use primary `text-label` ink; remove icons retain their secondary hierarchy. Active pills describe selected constraints and omit counts, including from their accessible removal labels. The menu retains contextual counts for each facet choice. Active chips use the quieter `surface-card` fill at rest and `surface-secondary` on hover in both themes.
Status marks sit 8px from their chip labels; the label or vendor mark sits 4px from its remove icon.
The minimum-spend option reads “$1 or more” in the menu and “≥ $1” in the pill; its accessible name remains “$1 or more”.
The menu selection checkmark remains separate. High cost keeps
its short label in the menu and chip. The menu shows the current threshold as secondary `Over $N` text. The menu row and chip expose a
tooltip: “Based on all agents in this time range: 3× the median session cost, with a $2 minimum.” The chip tooltip also includes the current threshold.
Whole-dollar thresholds omit `.00`; fractional amounts retain cents. Menu hover and keyboard highlight use the sidebar's `surface-selected` fill and primary `label` ink in both themes. The selection checkmark remains the active-filter indicator. Vendor and status colors remain intact;
helper text stays secondary and count badges retain their neutral `CountPill` treatment. Every menu option uses `CountPill`. Active chips wrap across the full header width.
Clear filters appears in a separated menu footer whenever any facet is active. It closes the menu and returns focus to Filters.
No separate Clear column reserves space beside the chips. Keyboard chip removal moves focus to the
next chip, then the previous chip, then Filters. Unknown agent slugs use the registry's generic icon and title-cased fallback name.
The Sessions menu uses the opaque `surface-overlay` token so its background follows the explicit app appearance along with its labels.
The shared menu border and shadow provide elevation without using an input-field fill.

The whole visible chip removes its filter. Header targets extend one `--spacing` unit minus 0.5px beyond each edge. The `gap-2` gaps retain
a 1px gutter so fractional layout rounding does not route edge clicks to a neighbor. Range and Filters extend two spacing units upward into
the available header padding; their lower extension stays clear of the chip row. Sessions metric targets extend two spacing units minus 1px
vertically and 1.5 spacing units minus 0.5px horizontally into the toolbar's existing padding and `gap-3` gaps. Keep a gutter before the first card.
These extensions scale with the actual rem-based layout: at the standard 13px root size, action targets are approximately 29–31px high, facet
targets 26–27px, and metric targets 30.5px. Header and metric controls retain opacity feedback but do not scale on press, so target edges stay
under the pointer throughout the click. Preserve text, underline, toolbar, and card geometry. These metric extensions apply
only inside the main Sessions collection. A decorative 1px separator at 50% token strength follows the header contents with `--space-sm` (8px) above it. The following Sessions
`CollectionToolbar` uses the same `--space-sm` top padding, giving the separator equal 8px spacing above and below, plus the line itself.
The separator aligns with the header's `px-3` content inset and card edges. It stays visible with no active chips and follows wrapped chip rows.
It ignores pointer input and assistive technology.
Filters apply immediately and add no entrance, height,
or stagger animation.
When eligible sessions exist but facets exclude them all, show the primary balanced heading “No matching sessions” and one Clear filters button
as a compact centered group with `mt-3` between the heading and action. Empty states with descriptions keep `mt-4` before their actions.
Omit the decorative icon, explanation, and Change filters action; the visible header supplies scope and filter editing.
Clear filters resets facets and returns focus to Filters while preserving the date range and metric. When the range itself is empty, use a calendar icon, range-aware heading, discovery guidance, and Change time range
to open the same Settings control. Recovery actions wrap in a centered row. Hide the metric toolbar while no rows are visible and retain its selected metric.
Selected zero-count facets remain visible and removable. These recovery treatments belong to the main Sessions collection; shared popover defaults stay unchanged.
The detail toolbar shows the session title. Shared Back and Forward own main-window history;
the popover retains its related-session Back behavior. Embedded adjacent-session shortcuts stay inside the detail pane. Hidden panes pause
hygiene reads, relative-time clocks, and active-row motion. The menu-bar list shares this card presentation
while keeping its existing navigation behavior.

Sessions and Checks share `CollectionHeader`: `px-3 pt-3`, a `min-h-8` title row,
a primary title, a round CountPill total badge and secondary range metadata, and an inset half-opacity
separator with `space-sm` above it. Sessions facets sit between the title row and separator.
Checks retains its screen-reader page heading and shows a visible `Checks` collection title.
Show only the total number in a round `CountPill` beside it, with tabular numerals and an atomic polite
announcement, matching the Sessions count treatment. Align titles, badges, and controls centrally. Count report categories, including snoozed
and unassessed checks, rather than individual session results. Hide the count until a report exists.
Its right-aligned `30 days` is a fixed analysis period, not a range selector. A plain,
keyboard-focusable label explains on hover and focus: “Checks use the last 30 days of sessions.”
Sessions keeps its independent editable activity range. Do not add a Filters action to Checks.
Below the separator, both panes use `CollectionToolbar` with `space-sm` top padding,
`h-8`, `mb-1`, and `px-3`. At the 13px root the latter three resolve to 26px, 3.25px,
and 9.75px. Checks places its failure icon, `Failed checks` label, and category count on
this second row, aligned with Sessions' date/metric row. Burn checks adds no first-card top
inset. Labels use `type-caption`. Passed and Snoozed separators use 8px spacing on each side;
collapsed headings have no bottom margin.
Their disclosure controls retain a 40px minimum hit area.
Resource cards use `session-card` fill, `rounded-control`, 16px padding, and 16px separation.
Project context appears once below the title and actions, using the full text-column width.
Keep it on one line, truncating overflow while retaining the inline folder control.
The folder hover panel reveals the full recorded local path and supports open/copy actions
on pointer hover or keyboard focus.
Related sessions use the shared session cards without a separate count badge or disclosure.
Show all available cards. Lists longer than five cards scroll within the measured height of the
first five cards. Counts and dates use tabular numerals.
The project row keeps a bare 14px folder icon in a 20px target and a `mt-1` count gap.
Resource titles use a 16px vendor column and an 8px gap. Center each vendor against the
first title line. Metadata, affected counts, and session cards share the title text column.
Leave 8px before the session list.
Resource titles and generic finding copy center their first line within a 40px action row.
The actions align with that first line and wrap without negative vertical offsets.
Every finding explanation appears below the header metrics.
All check actions sit at the header’s right edge. Named resource cards contain evidence only.
Do not repeat explanations or check-level actions in the body.
YAML check details show bounded saved evidence from the exact status-writing assessment.
Model evidence separates each named decision's original input, fitted input, and omissions.
Show the saved provider and model, not the current Settings selection. Local evidence uses
the label "Frozen local context" and does not claim that a provider request occurred.
Keep the finding summary visible while evidence loads or fails, and offer Retry after a failed
read. Closing or changing the selected detail discards late responses. YAML status and
explanations do not grant native fix prompts, Auto Fix, verification, burn estimates, or savings.
The collection and detail panes start at the top of the workspace. The collection docks directly to
the sidebar and uses the same `--main-window-collection-width` geometry as Sessions. Its 340px width
does not change by breakpoint. The detail pane remains flexible, and both panes own independent scroll
viewports. Padding belongs inside the panes; no centered report wrapper or outer horizontal
gutter separates the collection from the sidebar. Both surfaces use the same check names, icons, assessed-session
counts, order, token-burn percentages, summaries, and semantic status colors. This parity comes from
shared presentation helpers. Do not copy labels or calculate percentages in either surface. Do not
sum category percentages. Use color only for the compact status icon and metric. Other text and
surfaces stay neutral. The main view shows failed and passed groups. It hides not-assessed rows
by default; show a `Not assessed (N)` disclosure when those rows need to be reachable.
Settled historical coverage gaps use a not-assessed count, not a processing state. Category rows use
separate `session-card` rounded controls and accessible selection buttons. The selected detail uses one short, check-specific
finding sentence below the heading. The prompt action sits at the heading’s right edge. Do not show internal target identities,
repeated observations, repeated guidance, or detail refresh and bounded-list notices. Unused MCP servers, skills, and built-in tools show
named resource rows. Show bounded failed-session lists directly. Opening a card selects it in the
standard Sessions collection and detail layout. Returning to Burn checks preserves the check
selection. A single-target `Fix` opens a small modal that shows the effect, scope, and one
current-to-new value. Multiple targets open a chooser grouped by agent and scope. State a shared
disable action once above the list, not in every row, and identify built-in tool choices as optional. Use the standard `PushButton` and the same
custom checkbox treatment as notification milestones. Selection starts empty, and the primary
review action stays visibly disabled until the reader selects a target. The modal traps focus,
focuses Cancel first, and closes from Cancel, Escape, or the backdrop. At narrow widths, summaries, details, and actions stack without horizontal
scrolling. At constrained detail widths, prose and actions wrap without horizontal scrolling;
the collection-and-detail structure remains unchanged. The cold loading state uses one busy region,
one screen-reader status, the compact collection header, three shaped collection-row skeletons, and one detail skeleton.
A selected check uses the same one-region,
one-status rule with a compact body, action, and sample skeleton. It must not announce each skeleton. The quiet
`Your savings` disclosure appears only when at least one supported estimate exists. Place it below
the check groups in the collection viewport. Its neutral vertical list supports any number of
contributing checks and collapses into the total. Show token and dollar savings together only when
they cover the same scope and period.
Clipboard success replaces `Copy fix prompt` with a disabled `Copied` button for three seconds.
Applied fixes replace `Fix` with a disabled `Change applied` button for three seconds. A current
finding then restores the enabled action. Do not add separate success text below the actions.

The unselected Sessions detail uses a centered, quiet empty state: a decorative 24px
`MessagesSquare` icon on a soft circular surface, a `type-title-2` heading, and a short
`type-body` description in secondary text. Keep the heading balanced and the description
pretty-wrapped. Use no entry animation or extra action; selecting a list row is the action.
The main-window collection slot owns this presentation; menu-bar empty states remain unchanged.

#### Session card state treatment

| State                 | Fill                             | Behavior                                                    |
| --------------------- | -------------------------------- | ----------------------------------------------------------- |
| Rest                  | `session-card`                   | Dark mode is quieter; light mode retains the existing fill. |
| Hover or open tooltip | `surface-secondary/50`           | Applies only to an unselected card.                         |
| Selected              | `surface-selected/60`            | Persists through hover and open tooltips.                   |
| Keyboard focus        | Existing focus-visible treatment | Remains independent of the selected fill.                   |

Apply this treatment to main-window session selection. Do not change the shared color
tokens or the menu-bar list's default appearance to achieve it.

- **Wide Session Detail** — the fixed toolbar holds the compact session summary and
  callout-size section picker. The repo uses `font-mono`. The toolbar uses surface at
  80% opacity, 16px backdrop blur, and 120% saturation. Reduced transparency uses a
  solid surface-window with no blur. Rounded controls have no outline; the active
  tab uses surface and the raised shadow. Tab labels use regular weight.
  The section picker and action group are both 32px tall, with 24px inner controls.
  Within the detail, check row names use body-large (13.5px), figures and table rows use
  body (13px), and descriptions use callout (12px). Section headings
  are screen-reader-only; caption is reserved for compact toolbar metadata.
  There are no inherited size overrides. Content has 40px side padding.
  Cost composition closes the Context tab, below the plot and its key.
  The context plot fills available height with a 192px minimum. Both efficiency tracks
  are 24px tall. Scale labels use the primary data size. The chart key fits as many 8rem columns as the pane allows,
  then shares the remaining width evenly. Columns shrink below 8rem when necessary. The composition legend stacks three rows beneath the bar, with
  names on the left and percentages and ratings aligned on the right.
  Cost, Checks, and Efficiency stack vertically. Checks use two equal columns when
  the content reaches 40rem, and one column below that width. The top cost block pairs
  a large-title total with a component table; it stacks below 40rem. The card fills
  the content width, while its table caps at 640px. A shared surface-card/50 background,
  rounded-popover corners, and 16px padding group the total and table. The table
  label column fits its text up to 12rem, with 12px gaps before the numeric columns.
  The gap between the total and the component table is 48px.
  The table columns sit together at the card’s right edge. The whole cost card uses
  font-mono, including the total, captions, row labels, and figures.
  Checks show documentation as callout
  subtext by default, with findings first and the status beside each name.
  Efficiency guidance uses the full content width. Tools and efficiency figures use
  display without a background. Tools uses brand orange; efficiency uses label ink
  for good and ok readings, and brand orange only for bad readings. Tool cells use
  16px padding.
  These rules apply only to `.session-detail-wide`.

  The Context chart updates geometry without animation when its measured size changes.
  New bucket data can still animate together, without the entrance stagger.

  The Cost tab's burnup chart sits between the cost card and the checks, and shares the
  Context chart's minimum height and resize behavior.

  Efficiency sits at the bottom of the Cost pane when content fits, and follows the
  checks in normal scroll order otherwise. The total appears once in the top cost
  block.

### Main Burn Checks layout

The collection and detail panes fill the workspace height at every supported breakpoint.
Use the shared 340px collection width beside the flexible detail pane. Keep the
screen-reader page heading, but omit a full-width overview, aggregate outcome dial,
and summary card. Put the failed-check heading and count badge on the left of the collection header,
with “30 days” on the right. Use secondary `type-callout` for the period.
Use 8px top, 12px horizontal, and 4px bottom padding from the spacing tokens.
Use a 32px toolbar row to match Sessions, with centered text.
Keep the first card’s 8px viewport inset, matching the Sessions list. The first card begins at 52px.
Keep the screen-reader page heading. Do not give the header a card surface.

The header has no assessment info icon, tooltip, or coverage navigation action.

Do not show processing or not-assessed status in the collection header.
Settled reports without coverage gaps need no permanent assessment sentence.
Keep savings, dollar estimates, verification state, retry paths, and report-backed actions.
Verified savings appear below the check groups in the collection viewport.

Use quiet `type-footnote` section headings with counts in muted `surface-card`
circle badges. Badges have a 16px minimum width and height, tabular numerals,
and a radius of half `space-lg`; larger counts can expand horizontally.
Prefix failed checks with `CircleAlert` and passed checks with `CircleCheck`.
Use `burn-check-failure-fill` for failed icons and `burn-check-pass-fill` for passed icons. The passed group retains its disclosure chevron and keyboard behavior.
Prefix Awaiting verification with a static 14px `Hourglass` in `system-orange`.
Keep its count and separator. Omit the collection helper sentence; use the standard
section-heading margin before the cards.
Place a collapsed Snoozed group below Passed checks with a neutral Clock and a current count badge.
Separate adjacent collection groups with a semantic separator aligned to the card edges,
with 16px above and below the line.
Snoozed rows retain their check card and show a 13px Clock in secondary ink beside the
Snoozed-until or Snoozed-forever label. The selected detail heading provides the direct
BellRing Unsnooze action. A newly snoozed row enters once over `--duration-medium`;
reduced motion disables that movement through the shared motion rule.
Category rows use `rounded-popover`, a 10px gap derived from half `space-xl`,
and the Session-card state recipe: `session-card` at rest,
`surface-secondary/50` on unselected hover, and `surface-selected/60` when selected.
The selected fill persists on hover; keyboard focus remains independent. Omit
selected leading stripes and category-row chevrons.

Main-view check category icons use 16px glyphs with a 1.9px stroke inside
28px circles. Keep the existing 32px grid column. The circle diameter uses
`--space-xl` plus `--space-sm`; the icon and loading skeleton share this geometry.
The skeleton uses a neutral circular fill. `BurnCheckCategoryIcon` maps each detector
to a static `text-check-*` utility. Each category keeps its color for failed, passed, and
snoozed results. These decorative icons do not replace the visible check names.

Circle backgrounds mix `currentColor` with transparent using the shared
`--burn-check-category-tint`: 10% in light mode and 14% in dark mode. Define the
percentage in every palette branch with the category colors. Keep the existing
card surface visible through the tint; do not add a white base or tint the card.
The bright light-mode palette is approved for decorative category icons. Fast mode
uses a deeper gold to distinguish its thin gauge strokes from the circle tint.
The main view uses `BookOpen` for skills; other surfaces keep their existing icons.

| Detector ID            | Icon       | Category token       |
| ---------------------- | ---------- | -------------------- |
| `unusedBuiltInTools`   | `Wrench`   | `check-tools`        |
| `unusedMcpServers`     | `Server`   | `check-mcp`          |
| `modelOverthinking`    | `Brain`    | `check-overthinking` |
| `unusedSkills`         | `BookOpen` | `check-skills`       |
| `overpoweredSubagents` | `Bot`      | `check-subagents`    |
| `oldModelUsage`        | `History`  | `check-old-model`    |
| `overuseOfFastMode`    | `Gauge`    | `check-fast-mode`    |
| `cacheChurn`           | `Database` | `check-cache`        |
| `sessionsOverDepth`    | `Layers3`  | `check-depth`        |

Place neutral 40px vendor watermarks at the bottom-right of category cards, behind the text.
Reuse `session-vendor-watermark` opacity (5% light, 6% dark), with 4px separation for distinct marks.
Use the report’s full-cohort finding agents, or clean agents for a passing category.
Normalize the evidence agent `claude` to the presentation identity `claude-code`.
Deduplicate icon identities, omit unknown agents, and never infer vendors from bounded samples.
Titles use medium `type-body`; outcomes use monospaced, tabular `type-footnote`.
Failed counts use semibold failure ink. Passed counts in failed rows use secondary ink.
A passing row can retain cyan. Keep the shared gradient flame and exact burn estimate
below the counts. Zero remains unlit; small positive estimates retain “<1%”.

Select the first failed category initially, or the first passed category when no
failure exists. Preserve selection while its category exists. Keep details mounted
so session lists, prepared prompts, fix dialogs, and transient action state survive
selection and resizing. Up, Down, Home, and End select categories; Enter focuses the detail.

Keep detail headings above their independent scroll viewports. The heading and body
fill the available detail pane width with 24px horizontal padding on each side.
The divider spans the pane. Failed-session lists remain left-aligned and cap at 960px,
shrinking to the available width on smaller windows. Use shared session-card navigation
and an 8px gap between cards within the Burn Checks report.
Use one reading column at every breakpoint: description, actions when needed,
then sample sessions. Do not split guidance and samples into parallel columns.
The header title uses a left-aligned 960px maximum-width container; its divider stays full width.
Place actions beside each finding in the body, at the reading column’s right edge.
For a generic finding, align actions with its description. For named resources, align them with the resource title.
Constrain each complete resource list to 960px, including titles, actions, descriptions, samples, and dividers.
Separate resources with a quiet divider, 24px space above, and 24px below. Do not nest resource cards around sample cards.
Actions wrap at constrained widths. Heading and body start at the same left inset.

On detail panes at least 760px wide, a decorative 280px vector antiburn dot-grid “a”
can occupy the bottom-right corner. Increase it to 360px when the detail pane reaches 1200px.
Inset the artwork 12px from the right and crop only 12px at the bottom, preserving its right-hand stroke.
Use the existing dot layout in `antiburn-mark.svg`, with its viewBox fitted to the visible dots
and a diagonal transparent-to-7.5% label-color gradient.
Show it only when unused space below the content is at least the current mark size.
Observe viewport and content sizes so expanded samples cannot overlap the mark.
Keep it static, hidden from accessibility, and transparent to pointer input.

Place a noninteractive status pill before the shared metrics, below the detail title.
Use the collection's existing state: a snooze takes precedence over awaiting verification.
Snoozed checks show a 12px `Clock` and the existing localized Snoozed-until or
Snoozed-forever label. Awaiting checks show a static 12px `Hourglass` in `system-orange`
and “Awaiting verification”. Other checks show no status pill.
Use `rounded-full`, `surface-card`, secondary `type-footnote` ink, 8px horizontal
padding, 4px vertical padding, and a 4px icon gap. Keep each pill on one line and let
its metadata row wrap. The icons are decorative. Add no hover, press, or loading motion.
Action buttons retain `rounded-control`; status pills do not use action-button styles.

Detail headings repeat the card’s failed/passed counts and available burn and cost
metadata through the same presentation component. They also show “N session(s) affected”
from the report’s per-session finding count.
Named MCP and skill checks append “affected resource” counts, with “shown” for truncated lists.
Lead with affected sessions, then the shared check metadata. Explain the named check once in its header.
Show each resource’s sanitized project name when available. The local folder panel and
its explicit actions use the full recorded project path; other display labels remain sanitized.
Do not infer configuration filenames.
Show its distinct affected-session count from the backend, never the occurrence or sample count.
Keep generic recommendations outside resource rows; retain cost, availability, and verification details.
Show session cards directly without a failed-session heading or disclosure.
Keep lists of five or fewer cards fully visible. Longer lists scroll within the
measured height of their first five cards, including gaps. Recalculate that height
when content or width changes. Preserve keyboard access to the list and its cards.
Use `ScrollPane` for these longer lists, with its shared scrollbar and both edge fades.
Reserve `pr-3` inside the viewport so the scrollbar stays beside the cards, matching the session pane.
Never sum target occurrences or bounded sample counts to derive affected sessions.
Named findings retain provider marks, names, scopes, and resource-header actions.
Put each check description in a full-width row below the header metrics. Actions follow in a
separate row, so they do not reduce the description width. Order check and resource actions as
Snooze or Unsnooze, Fix when available, then Copy fix prompt. Batch selectable prompt targets.
The check-level action can use generic text for those targets, but it returns no prompt without a target.
Add a quiet “Snooze” action for each finding, including single findings.
It opens the shared menu material with one week, one month, and forever choices.
Its face stays transparent. The same `RemindLaterAction` becomes Unsnooze for a snoozed check;
do not add a separate Unsnooze control.
Named-resource actions remain in their resource headers. Preserve their status and copy feedback.
Loaded details use no enclosing card. Loading, retry, empty, and passed states keep
contained cards. Named findings use quiet separators with no additional horizontal inset.

### Burn Checks action buttons

The report-only `burn-check-action` variant in `burn-checks-report.css` styles
copy, fix, retry, and change-selection controls. Its visible face is 28px high,
with a 40px hit area and a 44px hit area for coarse pointers. Use `type-callout`
labels, 12px icons, 10px horizontal face padding, and `rounded-control`. The
resting face uses a borderless `surface-card` face and `label`. Hover uses neutral
`surface-hover`; press uses `surface-selected`. Do not use accent or brand color
for the resting or hover face. Keep the shared keyboard focus ring. Disabled
and completed states stay neutral. Success icons use `token-in`.

Use natural-width controls in check and named-target details. Keep the copied
state in the same slot.

Failed sessions use the full shared `SessionRow` cards: `session-card` fill,
popover corners, real Burn Check status, title, available model and cost data,
and the neutral vendor watermark. Add a visible source-agent label beside the
model on this surface; wrap the metadata when space is narrow. Retain the shared
hover and focus treatments without scaling or extra entrance motion. Respect
snoozed detectors as the session lists do. Show all available failed sessions from
the bounded backend result in one mixed-agent list, newest first. Deduplicate
sessions by their full source identity. Each card's status describes all checks
assessed for that session.
Empty available samples use neutral explanatory text.

The menu-bar Burn Checks summary uses `surface-card/50` at rest and
`surface-secondary/70` on hover or focus within, with a `duration-fast` colour
transition. Its summary button uses a pointer cursor. Hover does not open the
checks companion; clicking opens Burn Checks in the main window.

The shell shares the top 40px with view content beside the fixed sidebar. Non-interactive
view content accepts dragging there; controls keep their own interactions. Platform caption controls reserve their necessary clearance.
Their info and action buttons retain their normal interactions.

### Floating HUD frame

The HUD paints a 70% frame, white in light and black in dark (`hud-frame`, as `bg-hud-frame`), inside a one-pixel
vertical gradient stroke (`hud-stroke-top` to `hud-stroke-bottom`, drawn by
`.hud-frame::before`), the same at rest and under the pointer. The content sits 10px inside the
stroke on every side, and the window keeps an 8px transparent margin at the
sides. The frame is white in light and
black in dark, so it reads as the system's own
material on either desktop. LEDs and token-map dots
sit on it without rings or shadows; the frame is what holds them apart from
the desktop. The token map draws in HUD pixels on the LED grid, so a dot is
the size of an LED and a sub-agent dot is smaller.

The live LED blinks at the spend rate (`hud-led-blink` under `motion`), and
its lit half takes `mode-<mode>` of the session with the newest turn, so one
animated dot says both how fast the machine spends and what it is doing.
Reduced motion stops the loop; the detail window states the rate in words.

### Notch island

The native HUD owner reports a revisioned layout in native logical points and
its applied WebView scale. The renderer converts the hardware-bound header to
CSS pixels once. The notch gap, header height and fillets stay fixed on
the display. Each wing starts at 30 native points at 100% and grows with interface
size, capped equally by the available space on both sides of the camera gap.
When expanded, the header fills the native-resolved body width. Its wings extend
to the body's side edges, inside the fixed fillet gutters. They can differ in
width when the body is clamped to a display edge; the camera gap stays anchored.
Body padding still uses half the compact wing width, not the expanded wings.
Header marks scale uniformly, with their height capped to leave `space-xs` above
and below them. Their shared size retains the existing 2.5-spacing-unit mark,
1.4-times-wide and 0.4-times-high live LED; no horizontal stretching applies.
The expanded body uses its own
native-resolved width, grows with interface size below the header, and stays
inside the notch display's usable bounds. Long body content scrolls below the
fixed header. The transparent side gutters and header offset come from the same
native layout, not a second renderer placement calculation. Drag preview retains
the floating frame. Scale requests during a drag apply to the HUD after the drop;
other app windows apply the saved preference immediately.

On a display with a notch, the HUD can sit in it. The island is pure black
(`hud-island`, as `bg-hud-island`) in both themes, so it merges with the
notch, and its captions take one light ink (`hud-island-ink`). Monochrome usage
LEDs use that same ink on the island so they stay visible in both themes;
provider accents and floating HUD colors stay unchanged. Collapsed, it
is the notch row alone: a scale-aware wing either side of the notch, with its
bottom corners at a 14px radius and 6px fillets curving out into the bezel
(`.hud-island`, `.hud-island-fillets`). Expanded, the HUD content hangs
below the row, the corners open to 24px and the fillets to 19px
(`.hud-island-open`), over `duration-hud-island` (200ms). The body reveals downward
from the fixed header with a rounded inset clip, opacity, and a 4px upward starting
offset. The clip uses the same 24px bottom radius as the body. Text stays at its
full size as the lower edge unfolds. Closing retracts the clip over 240ms with
`ease-out-quart`, slowing as its lower edge approaches the notch. The body remains
opaque for the first 140ms, then fades over the final `duration-quick` (100ms). Under reduced
motion, it uses `duration-reduced-motion` (60ms) for an opacity crossfade with no movement. Re-entry follows the visible CSS clip, so the hidden lower body cannot reopen the HUD. The window is the notch plus the
wings plus a transparent gutter either side for the fillets. The left wing
holds the live LED, blinking at the spend rate as the floating frame's LED
does, and the right wing shows the spend rate as a four-character figure
(`$12`, `$1.2`, `$.05`) in `type-footnote`, or the top bar's LED when the
rate is below half a cent a minute. The bars do not blink on the island; the
wing LED is the one animated dot. The token map and bars keep their 20
columns and spread over the island's width.

### Project folder actions

Session and Burn Check project rows have a bare 14px folder icon in a 20px target. The folder
panel opens after 300ms of pointer hover or immediately on keyboard focus.
A 200ms leave delay lets the pointer cross the 8px gap into the panel. It stays
open while the pointer or focus is inside. Escape, outside press, window blur,
viewport resize, and surrounding scroll dismiss it. Hover never moves focus.

The shared `.ui-menu` surface uses an opaque `surface-window`, `shadow-popover`,
and `rounded-popover`, with no entry animation. The body portal uses layer 100
and favors the detail pane when its 390px maximum width fits. It clamps to the
window with 8px clearance and flips above the trigger when needed. Content size
changes update its placement, including inline errors. The panel
scrolls internally when its contents exceed the available window height.

The header holds the Project folder label and bare open-folder and copy icons.
Both use 14px glyphs, 20px targets, 8px separation, and color-only hover feedback.
These compact desktop targets follow the approved bare-icon design. Keep button
semantics and keyboard focus indicators without visible button chrome or press
scaling. Action tooltips name the host file manager and Copy path. Copy success
replaces its icon with a check for two seconds and announces the result. Errors
stay inline. The selectable monospace path prefers directory-boundary wraps and
gives the final directory primary ink. No path, folder name, or error text enters
analytics. Unknown project paths hide the control; deleted paths remain copyable.

### Agent connection management

Settings → Agents lists only the agents that a search finds. An agent also stays in the list
while its sessions are hidden, so its switch can show them again, or while its integration
needs attention. One status line replaces the list during the first search and when a search
finds nothing. Until every search completes, the line stays below the agents found so far.

The list uses compact expandable rows. Each row aligns its disclosure,
agent mark/name and a muted, noninteractive account badge on the first line.
The badge uses surface-card fill, label-secondary ink, type-caption, rounded-control,
6px horizontal padding and no vertical padding. Centre the badge vertically with
the vendor name. When a desktop app is detected,
show “Desktop” before the existing login text, separated by a middle dot.
Desktop detection alone must not imply a signed-in account. Do not infer a
“Terminal” login source from the absence of a desktop app. Group searched-location
summary and session count on the second line. Centre the Integration badge and
visibility switch across both lines, with the badge directly before the switch.
Keep desktop-app detection in the account badge; omit its repeated expanded label. Keep the existing first-run discovery controls when management is disabled.
Completed searches show “Searched X locations”, with singular “location” for one
root. Completed searches with no sessions say “No sessions yet”; omit that message
and its separator when there are no search locations. Incomplete searches say
“Searching locations…”. Missing individual paths retain
“Not found”. Session roots, agent app/login, or sessions establish detection.
Every row has an interactive visibility switch.

Start with all rows collapsed; allow one expanded row. The name/chevron opens
Session locations. Only the Integration badge opens directly to Integration.
Order the tabs Session locations, then Integration. Omit prefix icons.
Render the 12px trailing Integration status slot only when a status icon exists;
unavailable states without an icon reserve no empty space. Keep this geometry
stable between selected and unselected states. Show the integration state’s green
check, neutral circle or amber warning with a tooltip and accessible description.
Use medium-weight labels, label ink for the selected tab, and label-secondary ink
for the unselected tab. On pointer hover, restore label ink. Keep the underline
border reserved in both states. Labels stay on one line without shrinking.
Expand and collapse details together over duration-medium (180ms), using
ease-out-quart and a reversible grid track/opacity transition. Clip exiting
content and make it inert and hidden from assistive technology immediately.
Retain it until collapse finishes. Rotate the disclosure chevron on the same
timing. The shared reduced-motion clamp removes height and chevron movement.
Tab hover changes only color over duration-fast; tab selection stays instant.
The integration badge opens the row directly to Integration and focuses that tab.
Tabs support arrow keys, Home and End. Keep switches and badge targets separate.

Use a content-width, 18px-high rounded-control badge with 8px horizontal padding
and a 4px gap: an 11px leading status glyph followed by “Integration” at type-caption/medium.
Do not use a plug in the row badge: it can imply agent connectivity.
Mix success ink with label ink (60% status) for the success heading and tab icon.
Mix warning ink locally from 85% system-orange and 15% label ink for contrast,
including the status heading and tab icon. The amber attention row badge uses
system-orange at 10% for the fill (15% on hover), with a 1px border at 25%.
Tab indicators use status ink without a filled badge.
Keep shared status tokens unchanged. Green Integration/check means
owned registered or active setup; amber Integration/warning means approval,
restart/reload, or changed setup needs action. These describe integration setup, never check execution or verified delivery.
Show a row badge only for actionable attention states: approval required, restart
required, or changed setup. Omit successful and neutral row badges. Keep the green
check and neutral circle available on the Integration tab and keep setup details
reachable through the row disclosure. Missing agents, unconfigured setup, gated
versions and deliberate opt-outs do not create warnings.
Shared runtime blockers override badges. Tooltips and accessible descriptions
explain status. Keep a 40px target (44px for coarse pointers) without overlap.

The feature-owned list shares subgrid columns for two-line identity/discovery
content, the content-width Integration badge and the 32px switch. Size the badge
column to its widest visible content across rows. Keep
12px column gaps, 14px row side padding and a 39px detail inset. Below 440px container width, keep discovery metadata below
the name and use 8px gaps. Coarse pointers keep a 44px-high badge target.
Hover fills the entire row, including the badge and switch columns. Keep
individual keyboard focus indicators and independent badge/switch actions.
Tabs and disclosure controls use 40px minimum heights (44px for coarse pointers).
Use semantic token surfaces and existing controls; do not add entrance motion.

The Integration tab supplies context; add no repeated heading, branding or enclosing
inset card. Lead with a semibold status and muted supporting guidance. Omit redundant
success guidance. Match the status title ink to the row badge’s success or attention
colour when a badge exists. For approval, show a plain numbered list immediately below
the status; omit the duplicate explanatory sentence and reveal button. Group labelled
Refresh status and Repair setup in one quiet maintenance row below
the guidance, wrapping on narrow widths. Use standard secondary `ui-push-button`
faces with 8px horizontal gaps and 40px hit targets (44px for coarse pointers).
Reserve 24px between wrapped lines so hit targets do not overlap. Missing setup files explain the prerequisite
without offering repair.
Omit integration removal and its confirmation from the app.
Refresh and Repair identify their own pending operation with aria-busy and the
existing motion-safe spinner (one linear rotation per second). Repair uses a
leading Wrench while idle and a rotating LoaderCircle with “Repairing…” while
pending, in a single label node. Keep the icon square and prevent flex shrinking. Its
minimum width is 12ch plus space-xl, so changing the label does not resize it.
Keep an atomic polite status line below the actions, reserving one line height.
Show checking/repairing progress, then completion feedback even when status does
not change. Report pending approval/reload accurately; completion does not mean
host acceptance. Errors retain the existing alert and show no success message.
Keep the details component mounted across status changes so feedback survives;
focus Integration when the initiating action changes the status. Reduced motion
keeps text feedback and disables spinner rotation. Do not animate status text,
tabs, or inventory badges for action completion.
Busy state disables integration actions,
not session switches. Put metadata and the separate usage-plugin note inside a collapsed
Technical details disclosure, separated with a divider. Use muted labels and medium-weight
values, wrapping monospace paths, and omit absent fields.
Place runtime/setup availability guidance inside the selected Integration tab.
Show no availability strip above the inventory. Omit Refresh status for unavailable,
shared-runtime blockers or gated setup.
Do not add a general rescan action to the Agents header. Keep the existing
per-integration Refresh status action, its pending spinner and synchronous guard
against repeated presses.
The pane description says: “Switching an agent off hides its sessions. Checks still
run.” The switch changes visibility, not processing. Put update errors above
the card so they remain visible after an integration action fails. The CLI card keeps its
runtime controls. Native compatibility gates remain.

## Promotion panel

The main-window promotion panel uses a 320 × 440 logical-pixel frame in both
announcement and setup views. It sits 8px from the left and bottom window edges,
covering the sidebar footer while open. The covered footer stays hidden and leaves
the tab order until the panel closes. Settings remains below the footer separator.
One YAML-defined promo card appears above the usage controls when its audience
matches. Highest priority wins, with ascending promotion ID as the tie-breaker.
The antiburn for teams card appears in local-only builds and uses `team`.
Use `rounded-popover`, `surface-card`, `p-3` padding and `gap-1` between
its content rows. The header uses a decorative icon, a `type-body font-medium`
label, and an optional neutral badge. YAML `icon` accepts an agent slug,
`megaphone`, `team`, or `team-avatars`. The default megaphone and the team
workspace icon use 14px in secondary ink. Agent marks use 14px and the Claude
mark keeps its orange.
`team-avatars` pairs the two bundled portraits from the announcement. Use
`--control-height-small` (17px) circles with two spacing units of overlap and a
1px `surface-overlay` ring on the front portrait. Keep the pair static.
Let the heading wrap within the card. The `type-caption` subtitle uses
`label-secondary` and balanced wrapping.
Keep this in one text block. Append the optional YAML link label with a 12px right arrow inline,
using `font-medium`, secondary `label-secondary` ink and a `space-xs` label-to-icon gap. Keep the
affordance label and arrow together as the description wraps.
Keep it inside the card's open button. Put the dismiss X in a sibling button
with a 40px target at the upper-right edge. Reserve `space-md` above the card
when the promo is present. Extend the target above the card into
that space so the description can use the full content width. Center the X glyph
on the first header line with the icon, title and badge.
Reveal the X on hover of the card or its full dismissal target, or on keyboard
focus within the card. Keep it visible
on devices without hover. Keep the usage controls and Settings in the same
positions when the card appears or is hidden.
In light mode, use `surface-overlay` to match the larger promo panel’s near-white fill.
Use a 6% `brand-tint` upper-left radial glow fading to transparent at 45%, with
a 1px inset edge using 65% `separator` ink. Do not add an outer shadow. On hover, add
97% `surface-overlay` mixed with 3% `label`, and strengthen the inset edge with 85% `separator` ink.
Use 50% white `input-fill` for NEW, with 85% `label-secondary` mixed with 15% `label`
for slightly stronger gray text. The badge has no border.
In dark mode, keep `surface-card`, `surface-secondary` on hover, a 12% glow, and
`shadow-stats-card` in both states. System and explicit themes match.
Transition only background color and box shadow over `duration-fast`.
The open button opens the promo. If dismissal removes the focused X, move focus
to Settings. NEW uses `type-caption`, `rounded-control`,
`surface-secondary` and `label-secondary`, with a `space-lg` (16px) height.
Keep the header and subtitle clear of clipping.
Hide the launcher during FTUE; allow manual opening after completion while preserving
the automatic cooldown. A configured badge remains visible while its card is available; omission hides it.
Keep the action after activation. Restore focus to it after manual dismissal.
What’s new is reserved for recent changes. Small windows constrain the frame and scroll only
its content. The media cell uses a 32:15 ratio (150px tall at the default width) and bottom-aligned cover fitting.
Light-mode media and its poster switch together through the optional YAML `media.light` variant.
The base source remains the dark-mode fallback. Theme changes reset media failures;
reduced motion still shows the poster. Animated images keep their playback state across focus
changes without swapping sources or resetting playback.
An optional media loop starts after the intro loads and its configured delay elapses.
Keep explanatory results readable while any continuing decorative motion runs.
Use the opaque `surface-overlay`, `rounded-promotion`, and `shadow-promotion`
tokens. The promotion shadow retains the popover shadow in light mode. In dark mode,
it uses `6px 0 18px rgb(0 0 0 / 0.32), 0 2px 6px rgb(0 0 0 / 0.18)`
to separate its right edge from the app. System and explicit themes match.
A pointer-transparent inset `shadow-stats-card` highlights every panel edge,
including media. Promo actions use `brand-action` with white `brand-action-ink`,
`brand-action-hover` for hover and keyboard focus, and `brand-action-pressed` for a press.
All states exceed 4.5:1 text contrast in both themes. These tokens do not change meter fills.
The action retains a 28px visible fill inside a 40px hit area and `type-callout font-medium!` text.
The first visible panel appearance uses the Web Animations API: opacity 0 to 1,
`scale(0.96)` to `scale(1)` from `left bottom`, `duration-medium` (180ms), and `ease-out-quart`.
It plays once per opening, without replaying on focus, screen changes, or overlay restoration.
Keyboard activation opens immediately. Reduced motion uses opacity only for `duration-quick` (100ms). Closing cancels the reveal immediately.
The optional announcement eyebrow uses `type-footnote` with `brand` ink.
The body uses 16px horizontal padding.
The footer uses 12px horizontal padding, 4px vertical padding, and a 48px minimum height.
Both footer actions use `space-xs` (4px) between their label and icon.
Copy controls keep their 60 × 40px target and feedback slot, with a 28px square
hover fill around the icon. The fill aligns with the command box’s right edge
for both steps. Copied feedback replaces the icon in the same slot.
The dismiss circle measures 28px inside a 40px hit area. Its surface-overlay fill
uses 10% opacity at rest and 35% on hover; the opaque label glyph uses a 2.5px stroke for clearer definition. Learn more changes only its text color
on hover and keeps a transparent background.
Use `type-title-2`, `type-body`, `type-callout`, and `type-footnote`. Commands
use muted text, 4px horizontal and 8px vertical padding, and retain selectable wrapping. The panel remains non-modal.

## Sidebar usage limits

Usage limits sit below the promotion card and above Settings. Compact dials use three
columns; brand-tint bars use two. Indicators have 40px targets and scroll within
a 160px maximum height. An empty selection uses a full-width, 40px minimum
“Pin usage limits” row. Align the visible icon and label with Settings and use
secondary ink. Use the same slot for one row of meters and reserve `space-xs`
above the slot when a promotion appears. Keep Settings anchored.
With a visible promotion, keep the icon and label visible in secondary ink.
On hover-capable fine pointers, show a centered 28px-high `surface-hover` fill
inside the 40px target, matching navigation rows and Settings. Transition only
the background over `duration-fast` with `ease-out`.
Without a visible promotion, a hover-capable fine pointer reveals the
left-aligned pin on sidebar entry. Hovering the pin expands and fades in its
label. Fade over `duration-fast` and expand over `duration-medium` with
`ease-out`. Keep the row’s target and icon position fixed. Show the label at
rest on touch. Keyboard focus reveals the control immediately and reduced
motion applies all hover feedback instantly.
Keep the row and the dialog’s pin toggles at full opacity while pressed. In
the dialog, the pin’s fill indicates whether the limit is pinned.

When the pointer activates Close after pinning the first meter or removing the
last, restore focus and then fade the incoming usage content from 60% of its
resting opacity to its resting opacity over `duration-quick` with `ease-out-quart`.
Keep the slot and focus indicator steady. Cancel the fade on reopen. Keyboard
or backdrop dismissal, reduced motion, and other usage changes appear immediately.
The Usage limits dialog uses the existing provider meters, ghost
pin/refresh/close controls, and a Sidebar display selector.

Initial pins select up to three distinct vendors, with Claude and Codex first
when their account-wide weekly limits are available. Their default pins use
weekly limits; other vendors use their fullest available window. Multiple
accounts from one vendor cannot crowd out a second vendor. Saved selections,
including an explicit empty selection, take precedence over these defaults.

The Usage limits empty state uses a centered 24px gauge in a 48px quiet
surface-card circle, type-title-3 heading, and type-body secondary supporting
copy. Keep 24px vertical padding and 12px gaps. Hide Sidebar display until
readings exist. Off state offers Enable live usage; active empty or failed
states offer Check again and Usage settings. Loading shows explanatory copy
without actionable controls. Buttons retain 40px minimum targets; no entry
animation or fabricated meter values. Live usage defaults on; explicit
master and provider opt-outs survive upgrades.

The Usage limits dialog initially focuses its dialog surface, keeping header
actions and their tooltips quiet until interaction. Tab reaches Refresh first.
Sidebar bars show a 1.5px pace tick, 10px tall across the 6px track,
without an outline or horizontal transform, matching the modal meter markers.
Both bar markers use label-tertiary below pace and system-red when the stated
usage reaches or exceeds the elapsed fraction. Unknown usage stays muted. Use the selected window’s elapsed fraction;
omit the tick when timing is unknown. The tooltip uses three compact lines: provider and window,
used percentage and pace, then reset time. Use type-footnote (11px), 2px row
gaps, standard tooltip padding, and no divider or minimum content width. Only
the used percentage gets medium weight. Include account identity when multiple
accounts need distinguishing; retain freshness or error notes when applicable. Open sidebar tooltips above
their trigger, with viewport collision handling. Keep these readings static.

Usage limits uses modal-scrim: neutral black at 10% in light mode and 24% in
dark mode, including system appearance. Keep its opaque surface and existing
shadow. Add no blur or backdrop animation. Search retains command-palette-scrim.

## Onboarding

The 860 × 620 onboarding window uses onboarding paper, ink, edge and action tokens. The welcome logo uses a 0 14px 18px shadow in hsl(25 46% 24% / 0.125). Its copy overrides the base leading with semantic onboarding tokens: title 34px, body 25px, and support 12px/17px. The welcome stage uses the onboarding glow and gradient tokens. Teaching stages use the onboarding stage glow and start/end tokens. The welcome agent label uses onboarding agent label ink. The action uses rounded-onboarding and the hover and pressed action tokens. The copy uses the onboarding title and body type styles; the support uses type-callout. The stage occupies 360px, copy 180px and footer 80px. Examples use isolated synthetic data.

The onboarding welcome vendor marks use monochrome black in light mode and white in dark mode. The app icon retains its color. Teaching frames stay hidden until the themed scene commits; playback starts at readiness. Readiness does not depend on animation frames from a concealed iframe. The demo menu bar reserves its left side for native window controls.

Explicit failures in the entry, step footer, and teaching preview use `text-system-red-text`.
The previews and footers keep their existing live announcements.

## Cloud onboarding

Keep local use available without an account. Present personal and team
cloud workspaces as optional destinations in Antiburn. Keep device approval
separate from folder approval. Show the destination and subfolder choices
before the user confirms an upload. Use the same approval flow on macOS,
Windows, and Linux.

Cloud setup uses the onboarding palette, controls, and motion tokens.
**Use locally for now** appears on the sync introduction. **Back** returns
there from handoff and identity. After sign-in,
**Continue to folders** checks workspace access before opening the editor.
Keep the identity screen and the same action if the check fails. Explicit
failures use `text-system-red-text`. Loading and cancellation use neutral text.

The browser return page copies the colors, type, card, and spacing of the Cloud
sign-in pages, not the Desktop tokens. The logo sits above the card. The group
keeps one center, slightly above the center of the window, so a taller card grows
equally up and down. The page has no links or controls.

An approved result adds faint gray dots behind the card. When the page opens, one
pulse in the brand color spreads from behind the card. A click starts the same
pulse at the pointer. Dots near the pointer light up, move with it, and spring
back. The card edge nearest the pointer lights up more as the pointer gets closer.
Nothing else moves. Reduced motion keeps the still dots. Touch screens, narrow
windows, and high contrast show the plain background, as do cancelled and failed
results.

The folder editor displays Added and Suggested folders. Suggestions do not
approve uploads. The user can choose a workspace, resolve folder access, or
remove a folder. Back keeps unconfirmed choices in memory for the current grant.
**Start syncing** confirms those choices. The editor opens completion when the
save succeeds, without waiting for an upload. Report worker status in Settings.

Cloud completion uses the 360/180/80 baseline layout, 600px prompt container,
20px card gap, promotion radius, and staged copy, status, card and character
motion. The stage can shrink at narrow widths so the local tools status and
**Done** stay visible. The full question occupies its final layout and has one
accessible label. Hidden windows pause entrances. Reduced motion shows the text
immediately. `--shadow-cloud-prompt` is `0 2px 4px rgb(0 0 0 / 0.04), 0 10px 24px -6px rgb(0 0 0 / 0.12)`
in Light and `0 2px 5px rgb(0 0 0 / 0.16), 0 12px 26px -6px rgb(0 0 0 / 0.3)` in Dark.

A green 12px tick marks a verified CLI installation. A skill conflict or a
terminal PATH issue does not remove the tick. If setup is pending or the check
is inconclusive, show the same tick with **Ready to continue**. Show repair
guidance for a confirmed CLI problem. The user can open CLI settings or select
**Done**.

The Cloud sign-in card uses an 88px app image, symmetric 36px vertical padding, and an 18px reserved status line to match the prototype. Auth handoff has the prototype footer separator; Learn more keeps its approved plain footer. Identity uses a circular 64px image and a 24px green badge with a 3px paper border and contrasting action ink.

### Folder sync editor

The folder editor uses `src/onboarding/folder-sync-step.css`. **Add folder**
opens the platform folder picker. The standalone debug preview uses the same
editor with synthetic access and save outcomes.

Keep the heading and 80px minimum footer pinned around one scroll region for
Added and Suggested. Use type-title-3 for the Suggested heading. Use 39px horizontal
body insets, an 8px heading gap, a 20px section gap, a bottom-only fade, and a stable
scrollbar gutter. Rows have a 44px minimum height, 22px indentation per level, an
8px trailing inset, a 20px folder glyph and a 12px identity gap. Reserve the
privacy, workspace and removal columns as labels wrap. Center the disclosure
chevron vertically with the folder icon even when the metadata wraps. Reserve
the full 40px disclosure target before the folder icon so the icon tooltip has
its own pointer target. The removal target also measures 40px. Fine-pointer
hover fills measure 16px by 24px for disclosure and 24px square for removal.
Suggested **Add** has a 40px target and a 28px face with the control radius.
In onboarding, use `onboarding-paper`, medium-weight `onboarding-ink`, and a
1px inset `onboarding-edge` outline.
Mix 6% `onboarding-ink` into the face on fine-pointer hover and 12% on press.
Disabled buttons use the common opacity and keep the resting fill. Reduced
motion keeps the press fill and removes the scale. The header **Add folder**
shares the same outline color. **Start syncing** uses the solid primary style.

In onboarding, reserve the first folder position for a neutral **Add folder**
card until the user adds a folder. Mention suggestions only when they appear
below it. If the catalog settles with no suggestions, keep the card below any
added folders and invite the user to add another project. Show **Suggested**
only above real suggestions. When both lists have entries, put **Add folder**
in the header. Keep the same outlined action in each position.

The whole card is one button with one focus stop. Use a 72px minimum height,
a 64px paper folder and subtle dots behind the action. At 490px or less,
place the action below the copy. Keep the folder grounded as the papers
rise on hover (`duration-medium`), press (`duration-quick`) and return
(`duration-fast`). Use `ease-out-quart`. Fade in the first row after pointer
selection without delaying focus. Reduced motion uses only opacity changes
with `duration-reduced-motion`. Settings keeps its existing empty row.

Nested **Review** and Settings Suggested **Add** use a 28px neutral fill on
fine-pointer hover.
Settings uses a 12px gap between the folder list and suggestions. Long paths
use an ellipsis and show the full label on hover. Counts stay together as they
wrap. Below a 420px list width, move actions below the name and stop adding
indent after the second level. Keep the upload status on the left under the
switch and align **Sync now** with the right edge. Show the linked worktree
count as text on the primary checkout.

Workspace controls use Personal and the supplied Team label. The workspace menu
has an opaque surface that mixes onboarding paper with 6% onboarding ink. Match
the Session Filters menu with `surface-selected` and `label` on hover and
keyboard highlight. An inset `label` outline marks keyboard focus. The checkmark
identifies the chosen workspace, and its column stays reserved in every state.
The **Follows** badge uses the control radius and `surface-secondary` fill.
Use `label-secondary` on unhighlighted rows and `label` on the highlighted row.
Center the badge in the menu row and raise its text by 1px for optical alignment.
The parent workspace option keeps the workspace name first and adds a muted
**Follows "folder name"** badge inline. Give the workspace name width first and
keep the badge on one line. Reveal the complete parent name on hover or focus
when it truncates. Open and close the menu immediately. Keep the trigger at its
resting size during press so the menu stays anchored. Explicit Team assignments
show a separate privacy tooltip.
Organization badges explain repository ownership. Blocked folders retain a
Resolve access action and removal control. Parent removal with explicit
descendants offers Remove all or Keep all subfolders in one native dialog.

Setup uses **Add this folder to sync?** and **Add folder**. In Settings, use
**Choose where sessions from ‘{folder}’ sync**. Keep the parent visible and
scroll only the expanded subfolders. Lock the Settings scroll position while
the review is open. Reuse folder identities and workspace
pickers without disclosure, removal controls, or saved labels. Use an 800px
width for every review, including a single folder. Start at 264px tall and
center short lists between the header and footer. Grow with the list and
cap both dimensions to keep 24px clear on every side. In narrow windows, keep the name beside
the workspace and move the path and counts below both. Keep the
30-day upload disclosure and **Add and sync** visible. Use **Add folder**
when uploads are paused.

Confirm an inherited workspace override inline beneath its row. Keep the folder details,
scrolling and footer Cancel available. Disable the pickers and final action until
the user chooses Keep or Change workspace. Focus Keep and reveal the row. Escape
dismisses the inline choice first. Wrap actions in narrow windows.

The **Change where this folder syncs?** dialog shows **Folder** and **Sync to**
in two rows.
Use full names in content-width pills with `surface-secondary` fill and a folder
or workspace icon. Preserve spaces in names and apply middle truncation at the
available width. Reveal the complete name on hover or focus and keep it visible
as a keyboard-focused pill scrolls into view. Use the shared 20px gap above the
actions. In short windows,
scroll the details and keep **Cancel** and **Change workspace** visible.
Show the opt-out during setup and Add folder review for Personal and team destinations when a subfolder
switches away from its parent's workspace. Keep it below the details and align
its checkbox with the first line of the label. During review, remember the destination only
until the review closes. Return focus to the picker after confirmation or cancellation.

Pointer disclosure uses duration-medium and ease-out-quart for linked height,
opacity and chevron transitions. Keyboard reveals and dialogs are immediate.
Button presses use duration-fast and a 0.96 scale. Reduced motion removes these
transitions and scaling. Keep collapsed content inert and maintain visible focus.

## Session sources

Sessions has agent, check-result, spend and date facets. SSH hosts, source filters,
host badges, and host navigation controls are absent. WSL origin labels remain.

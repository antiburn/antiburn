import { SettingsToggleRow } from "./SettingsSearchRows"
import { useState, useSyncExternalStore } from "react"

import { Card } from "../../components/ui/Card"
import { Pane } from "../../components/ui/Pane"
import { SectionGroup } from "../../components/ui/SectionGroup"
import { ToggleRow } from "../../components/ui/ToggleRow"
import { createExternalStore } from "../../lib/externalStore"
import {
  getHudIslandState,
  HUD_ISLAND_OFF,
  isHudIslandAvailable,
  onHudIslandState,
  setHudIsland,
  type HudIslandState,
} from "../../lib/hudIsland"
import {
  HudVisibilitySession,
  isHudTokenMapEnabled,
  setHudTokenMapEnabled,
} from "../../lib/overlayWindow"
import { isMacOS } from "../../lib/platform"
import {
  PlanLimitsSection,
  UsageMetersSection,
  useLiveUsage,
  WorkingWeekSection,
} from "../main-window/overview/stepSettings/LimitsStepSettings"
import type { AppSettingsController } from "./useAppSettings"

/**
 * Usage: where the plan limits come from, and the one switch that turns it
 * off.
 *
 * Provider usage starts by default. This pane preserves the user's opt-out.
 */

export type UsagePaneProps = AppSettingsController

export function UsagePane({ settings, update }: UsagePaneProps) {
  const [hudVisibility] = useState(() => new HudVisibilitySession())
  const hudShown = useSyncExternalStore(
    hudVisibility.subscribe,
    hudVisibility.getSnapshot,
    hudVisibility.getSnapshot,
  )
  const live = useLiveUsage()
  // The island switch shows only on a Mac with a notch. The shell owns the
  // state: the HUD's own drag can put it in the notch or take it out.
  const [islandStore] = useState(() =>
    createExternalStore<{ available: boolean; state: HudIslandState }>({
      initial: { available: false, state: HUD_ISLAND_OFF },
      load: async () => {
        const available = await isHudIslandAvailable().catch(() => false)
        const state = available
          ? await getHudIslandState().catch(() => HUD_ISLAND_OFF)
          : HUD_ISLAND_OFF
        return { available, state }
      },
      subscribe: (set) =>
        onHudIslandState(async (state) => {
          // A state that is not "off" proves a notch. "off" does not, so ask.
          const available =
            state.island !== "off" || (await isHudIslandAvailable().catch(() => false))
          set({ available, state })
        }),
    }),
  )
  const island = useSyncExternalStore(islandStore.subscribe, islandStore.getSnapshot)

  const [tokenMapShown, setTokenMapShown] = useState(isHudTokenMapEnabled)
  function handleTokenMapChange(next: boolean) {
    setTokenMapShown(setHudTokenMapEnabled(next))
  }

  function handleHudChange(next: boolean) {
    hudVisibility.set(next)
  }

  const inNotch = island.state.island !== "off"

  function handleIslandChange(next: boolean) {
    void setHudIsland(next)
      .then(() => islandStore.refresh())
      .catch(() => undefined)
  }

  return (
    <Pane title="Usage">
      <PlanLimitsSection settings={settings} update={update} />

      <WorkingWeekSection settings={settings} update={update} />

      {isMacOS() && (
        <SectionGroup title="Floating HUD">
          <Card>
            <SettingsToggleRow
              searchId="floatingHud"
              description="Always-on-top plan limits. Drag to a screen edge to dock."
              checked={hudShown}
              onChange={handleHudChange}
            />
            <ToggleRow
              label="Show live session map"
              info="Appears when two or more agents are active. More dots mean faster token use; colours show the kind of work."
              checked={tokenMapShown}
              onChange={handleTokenMapChange}
            />
            {hudShown && island.available && (
              <ToggleRow
                label="Show in notch"
                checked={inNotch}
                onChange={handleIslandChange}
              />
            )}
          </Card>
        </SectionGroup>
      )}

      <UsageMetersSection settings={settings} update={update} live={live} />
    </Pane>
  )
}

import { useState } from "react"

import { Card } from "../../components/ui/Card"
import { Pane } from "../../components/ui/Pane"
import { InterfaceSizeControl } from "../../components/ui/InterfaceSizeControl"
import { SegmentedControl } from "../../components/ui/SegmentedControl"
import { INTERFACE_SCALE_PRESETS, type InterfaceScaleChange } from "../../lib/interfaceScale"
import type { ThemePreference } from "../../lib/ipc"
import { isMacOS } from "../../lib/platform"
import { SettingsRow, SettingsToggleRow } from "./SettingsSearchRows"
import { saveInterfaceScale, type AppSettingsController } from "./useAppSettings"

export type GeneralPaneProps = AppSettingsController

const THEMES: ReadonlyArray<{ value: ThemePreference; label: string }> = [
  { value: "system", label: "System" },
  { value: "light", label: "Light" },
  { value: "dark", label: "Dark" },
]

/**
 * General preferences: menu bar, Dock, login behavior, theme, and interface size.
 *
 * "System" is the absence of a theme override, not a third palette. The token
 * layer follows the OS when no `data-theme` is set.
 */
export function GeneralPane({ settings, update, loaded }: GeneralPaneProps) {
  const [scaleError, setScaleError] = useState(false)
  const [savingScale, setSavingScale] = useState(false)
  async function changeScale(change: InterfaceScaleChange): Promise<void> {
    setSavingScale(true)
    setScaleError(false)
    try {
      await saveInterfaceScale(change)
    } catch {
      setScaleError(true)
    } finally {
      setSavingScale(false)
    }
  }

  const macOS = isMacOS()
  const trayRequired = macOS && !settings.dockIconVisible
  const dockRequired = macOS && !settings.trayIconVisible
  const trayDisabled = !loaded || trayRequired
  const dockDisabled = !loaded || dockRequired
  const recoveryDescription = "Keep one icon visible so you can reopen antiburn."
  const trayRequiredTooltip = "Turn on Show in Dock first."
  const dockRequiredTooltip = "Turn on Show in menubar first."

  return (
    <Pane title="General">
      <Card>
        <SettingsToggleRow
          searchId="trayIcon"
          description={
            trayRequired
              ? recoveryDescription
              : macOS
                ? undefined
                : "When hidden, closing the main window quits antiburn."
          }
          checked={settings.trayIconVisible}
          onChange={(next) => void update({ trayIconVisible: next })}
          disabled={trayDisabled}
          dimmed={trayDisabled}
          disabledTooltip={trayRequired ? trayRequiredTooltip : undefined}
        />
        {macOS && (
          <SettingsToggleRow
            searchId="dockIcon"
            description={dockRequired ? recoveryDescription : undefined}
            checked={settings.dockIconVisible}
            onChange={(next) => void update({ dockIconVisible: next })}
            disabled={dockDisabled}
            dimmed={dockDisabled}
            disabledTooltip={dockRequired ? dockRequiredTooltip : undefined}
          />
        )}
        <SettingsToggleRow
          searchId="startAtLogin"
          checked={settings.launchAtLogin}
          onChange={(next) => void update({ launchAtLogin: next })}
        />
      </Card>
      <Card>
        <SettingsRow
          searchId="theme"
          trailing={
            <SegmentedControl
              options={THEMES}
              value={settings.theme}
              ariaLabel="Theme"
              onChange={(theme) => void update({ theme })}
            />
          }
        />
        <SettingsRow
          searchId="interfaceSize"
          trailing={
            <InterfaceSizeControl
              percent={settings.interfaceScalePercent}
              presets={INTERFACE_SCALE_PRESETS}
              disabled={!loaded || savingScale}
              onChange={(percent) => void changeScale({ kind: "set", percent })}
              onReset={() => void changeScale({ kind: "reset" })}
            />
          }
        >
          {scaleError && (
            <p role="alert" className="mt-1 type-footnote text-system-red-text">
              Could not change interface size. Try again.
            </p>
          )}
        </SettingsRow>
      </Card>
    </Pane>
  )
}

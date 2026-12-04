import { RefreshCw } from "lucide-react"
import { useCallback, useSyncExternalStore, type ReactNode } from "react"

import { Card } from "../../../../components/ui/Card"
import { PushButton } from "../../../../components/ui/PushButton"
import { SectionGroup } from "../../../../components/ui/SectionGroup"
import { scanNow } from "../../../../lib/ipc"
import { scanStatusStore, withKnownAgents } from "../../../../lib/scanStatusStore"
import { scanStatusLabel } from "../../../popover/ScanStatusBar"
import { SettingsRow, SettingsToggleRow } from "../../../settings/SettingsSearchRows"
import type { AppSettingsController } from "../../../settings/useAppSettings"

/**
 * Render session monitoring and scan actions.
 */

/** The "Keep looking for new sessions" row. */
export function MonitoringSection({
  settings,
  update,
}: Pick<AppSettingsController, "settings" | "update">) {
  return (
    <SectionGroup title="Monitoring">
      <Card>
        <SettingsToggleRow
          searchId="monitoring"
          description="This option allows antiburn to read your session files in the background while you work. If you turn it off then they will only be read while the app or menu bar dropdown are open."
          checked={!settings.discoveryPaused}
          onChange={(next) => void update({ discoveryPaused: !next })}
        />
      </Card>
    </SectionGroup>
  )
}

/** Show and refresh the scan over the current session window. */
export function ScanningSection({ discoveryPaused }: { discoveryPaused: boolean }) {
  const scanStatus = useSyncExternalStore(
    scanStatusStore.subscribe,
    scanStatusStore.getSnapshot,
  )
  const running = scanStatus?.running === true

  const handleRescan = useCallback(async () => {
    const status = await scanNow().catch(() => null)
    if (status) scanStatusStore.set(withKnownAgents(status))
  }, [])

  const recentStatus = scanStatusLabel(scanStatus, discoveryPaused)

  return (
    <SectionGroup title="Scanning">
      <Card>
        <SettingsRow
          searchId="sourceScanning"
          trailing={
            <PushButton
              className="gap-1.5"
              disabled={running}
              onClick={() => void handleRescan()}
            >
              <RefreshCw size={12} aria-hidden="true" />
              {running ? "Scanning…" : "Rescan"}
            </PushButton>
          }
        >
          <ScanRowText status={recentStatus}>
            Antiburn scans for sessions active in the last 30 days.
          </ScanRowText>
        </SettingsRow>
      </Card>
    </SectionGroup>
  )
}

function ScanRowText({ children, status }: { children: ReactNode; status: string }) {
  return (
    <div className="mt-0.5 flex justify-between gap-x-2 type-footnote text-pretty text-label-secondary">
      <span>{children}</span>
      <span className="shrink-0">{status}</span>
    </div>
  )
}

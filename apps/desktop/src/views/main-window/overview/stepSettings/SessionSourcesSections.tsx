import { RefreshCw } from "lucide-react"
import { useCallback, useSyncExternalStore, type ReactNode } from "react"

import { Card } from "../../../../components/ui/Card"
import { PushButton } from "../../../../components/ui/PushButton"
import { SectionGroup } from "../../../../components/ui/SectionGroup"
import { cancelScan, scanHistory, scanNow } from "../../../../lib/ipc"
import { olderSessionsStatus } from "../../../../lib/presentation/scanStatusCopy"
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

/**
 * The two scans: the routine one over the last 30 days, and the historical
 * one over older sessions, as far back as retention allows. Each row says
 * what its own scan did.
 */
export function ScanningSection({ discoveryPaused }: { discoveryPaused: boolean }) {
  const scanStatus = useSyncExternalStore(
    scanStatusStore.subscribe,
    scanStatusStore.getSnapshot,
  )
  const running = scanStatus?.running === true
  const history = scanStatus?.history
  const historyPassRunning = running && history?.passRunning === true

  const handleRescan = useCallback(async () => {
    const status = await scanNow().catch(() => null)
    if (status) scanStatusStore.set(withKnownAgents(status))
  }, [])

  const handleScanOlder = useCallback(async () => {
    const status = await scanHistory().catch(() => null)
    if (status) scanStatusStore.set(withKnownAgents(status))
  }, [])

  const handleStopOlder = useCallback(async () => {
    const status = await cancelScan().catch(() => null)
    if (status) scanStatusStore.set(withKnownAgents(status))
  }, [])

  // While the historical pass runs, the recent row reports its own last pass.
  const recentStatus = scanStatusLabel(
    historyPassRunning && scanStatus ? { ...scanStatus, running: false } : scanStatus,
    discoveryPaused,
  )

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
              {running && !historyPassRunning ? "Scanning…" : "Rescan"}
            </PushButton>
          }
        >
          <ScanRowText status={recentStatus}>
            Sessions from the last 30 days. antiburn checks these every 5 minutes and when files
            change.
          </ScanRowText>
        </SettingsRow>
        <SettingsRow
          searchId="historicalScan"
          trailing={
            historyPassRunning ? (
              <PushButton onClick={() => void handleStopOlder()}>Stop</PushButton>
            ) : (
              <PushButton
                disabled={history?.state === "none"}
                onClick={() => void handleScanOlder()}
              >
                Scan now
              </PushButton>
            )
          }
        >
          <ScanRowText status={olderSessionsStatus(history, discoveryPaused)}>
            Sessions older than 30 days, as far back as Keep session data allows. Read once
            after setup.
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

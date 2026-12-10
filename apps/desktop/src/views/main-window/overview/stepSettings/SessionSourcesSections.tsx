import { RefreshCw } from "lucide-react"
import { useCallback, useRef, useState, useSyncExternalStore, type ReactNode } from "react"

import { MiddleTruncatedPath } from "../../../../components/presentation/MiddleTruncatedPath"
import { Card } from "../../../../components/ui/Card"
import { PushButton } from "../../../../components/ui/PushButton"
import { Row } from "../../../../components/ui/Row"
import { SectionGroup } from "../../../../components/ui/SectionGroup"
import { ToggleSwitch } from "../../../../components/ui/ToggleSwitch"
import { scanNow } from "../../../../lib/ipc"
import { scanStatusStore, withKnownAgents } from "../../../../lib/scanStatusStore"
import { scanStatusLabel } from "../../../popover/ScanStatusBar"
import { SettingsRow, SettingsToggleRow } from "../../../settings/SettingsSearchRows"
import type { AppSettingsController } from "../../../settings/useAppSettings"
import type { SourcesSession, SourcesSnapshot } from "./SourcesSession"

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

/** Let readers manage scan choices saved before local history included all folders. */
export function SavedScanSettings({
  local,
  sources,
}: {
  local: SourcesSnapshot
  sources: SourcesSession
}) {
  const running = useRef(false)
  const [pending, setPending] = useState(false)
  const [error, setError] = useState("")
  const excluded = local.repositories.filter((folder) => !folder.enabled)
  if (!excluded.length && !local.scanRoots.length && !local.folderError && !error) return null

  async function run(change: () => Promise<void>) {
    if (running.current) return
    running.current = true
    setPending(true)
    setError("")
    try {
      await change()
    } catch (cause) {
      setError(typeof cause === "string" ? cause : "Could not update scan settings. Try again.")
    } finally {
      running.current = false
      setPending(false)
    }
  }

  return (
    <SectionGroup title="Saved scan settings">
      <Card>
        {local.folderError && (
          <Row
            label={<span role="alert">{local.folderError}</span>}
            trailing={
              <PushButton
                disabled={pending}
                onClick={() => void run(sources.reloadScanSettings)}
              >
                Retry
              </PushButton>
            }
          />
        )}
        {excluded.map((folder) => {
          const name = folder.repoRoot ?? folder.suspectedPath ?? folder.fullName
          return (
            <Row
              key={folder.key}
              label={<MiddleTruncatedPath path={name} displayPath={name} />}
              description="Local scanning is off."
              trailing={
                <PushButton
                  ariaLabel={`Scan ${name} again`}
                  disabled={pending}
                  onClick={() => void run(() => sources.restoreFolder(folder.key))}
                >
                  Scan again
                </PushButton>
              }
            />
          )
        })}
        {local.scanRoots.map(({ path, enabled }) => (
          <Row
            key={path}
            label={<MiddleTruncatedPath path={path} displayPath={path} />}
            description="Search location for local repositories."
            trailing={
              <div className="flex items-center gap-2">
                <ToggleSwitch
                  aria-label={`Scan search location ${path}`}
                  checked={enabled}
                  aria-disabled={pending}
                  onCheckedChange={(next) => void run(() => sources.toggleRoot(path, next))}
                />
                <PushButton
                  ariaLabel={`Remove search location ${path}`}
                  disabled={pending}
                  onClick={() => void run(() => sources.removeRoot(path))}
                >
                  Remove
                </PushButton>
              </div>
            }
          />
        ))}
        {error && (
          <p role="alert" className="px-4 py-2 type-footnote text-label">
            {error}
          </p>
        )}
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

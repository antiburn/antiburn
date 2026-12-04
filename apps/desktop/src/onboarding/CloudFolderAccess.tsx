import { useState } from "react"
import { FolderLock } from "lucide-react"
import type { FolderAccessOutcome } from "../lib/types/repository"
import type { CloudSession } from "./CloudSession"
import { changeFolderWithFocus } from "./cloudFolderFocus"

/** Ask only for locations named by the current session-folder listing. */
export function CloudFolderAccess({
  dirs,
  foldersId,
  session,
}: {
  dirs: readonly string[]
  foldersId: string
  session: CloudSession
}) {
  const [pending, setPending] = useState<string>()
  const [results, setResults] = useState<
    Partial<Record<string, FolderAccessOutcome["outcome"] | "error">>
  >({})
  const [settingsError, setSettingsError] = useState(false)
  if (!dirs.length) return null

  const request = async (dir: string) => {
    setPending(dir)
    try {
      const { outcome, refresh } = await session.requestFolderAccess(dir)
      setResults((previous) => ({ ...previous, [dir]: outcome }))
      await refresh
    } catch {
      setResults((previous) => ({ ...previous, [dir]: "error" }))
    } finally {
      setPending(undefined)
    }
  }

  return (
    <section
      aria-label="More folders need access"
      className="border-t border-separator px-4 py-3"
    >
      <div className="flex items-center gap-2">
        <FolderLock size={16} aria-hidden className="shrink-0 text-onboarding-muted" />
        <h2 className="type-callout font-medium">More folders need access</h2>
      </div>
      <p className="type-footnote text-onboarding-muted">
        Allow access to find folders from your sessions on this Mac.
      </p>
      {dirs.map((dir) => {
        const result = results[dir]
        const denied = result === "denied" || result === "recorded-denial"
        return (
          <div
            key={dir}
            className="mt-2 flex flex-wrap items-center justify-between gap-x-3 gap-y-1"
          >
            <span className="type-callout">{dir}</span>
            <div className="flex flex-wrap items-center gap-2">
              {denied && (
                <button
                  type="button"
                  className="cloud-folder-retry"
                  onClick={async () => {
                    setSettingsError(false)
                    try {
                      await session.openFolderAccessSettings()
                    } catch {
                      setSettingsError(true)
                    }
                  }}
                >
                  Open System Settings
                </button>
              )}
              <button
                type="button"
                className="cloud-folder-retry"
                aria-label={
                  denied || result === "granted"
                    ? `Check ${dir} access again`
                    : `Allow ${dir} access`
                }
                aria-disabled={pending !== undefined || undefined}
                onClick={(event) => {
                  if (pending !== undefined) return
                  void changeFolderWithFocus(event.currentTarget, foldersId, undefined, () =>
                    request(dir),
                  )
                }}
              >
                {denied || result === "granted" ? "Check access again" : "Allow access"}
              </button>
            </div>
            {(pending === dir || denied || result) && (
              <p role="status" className="basis-full type-footnote text-onboarding-muted">
                {pending === dir && result !== "granted"
                  ? `Waiting for macOS to check ${dir}…`
                  : denied
                    ? `Allow antiburn to read ${dir} in Files and Folders, then check access again.`
                    : result === "granted"
                      ? `Access allowed. Checking ${dir} for session folders…`
                      : `Could not check access to ${dir}. Try again.`}
              </p>
            )}
          </div>
        )
      })}
      {settingsError && (
        <p role="status" className="type-footnote text-onboarding-muted">
          Open System Settings → Privacy &amp; Security → Files and Folders.
        </p>
      )}
    </section>
  )
}

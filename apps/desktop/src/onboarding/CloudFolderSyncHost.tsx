import {
  useRef,
  useState,
  useSyncExternalStore,
  type ComponentType,
  type ReactNode,
} from "react"
import { PushButton } from "../components/ui/PushButton"
import {
  chooseCloudFolder,
  type CloudFolderSyncBinding,
  type CloudFolderSyncPort,
  type CloudFolderSyncSnapshot,
  type CloudFolderSyncStatus,
} from "../lib/cloudFolderSync"
import { openFolderAccessSettings } from "../lib/ipc"
import { CloudFolderSyncStep } from "./CloudFolderSyncStep"
import {
  createFolderSyncDraft,
  getFolderSyncReady,
  getReviewedFolderAssignments,
} from "./folderSyncDraft"

/** Observe the account's catalog and durable status without replacing a newer reply. */
class FolderSyncReader {
  private value: {
    snapshot?: CloudFolderSyncSnapshot
    failed: boolean
    waitingForStatus?: boolean
  } = { failed: false }
  private generation = 0
  private readId = 0
  private saveRevision = 0
  private readonly port: CloudFolderSyncPort
  private readonly binding: CloudFolderSyncBinding

  constructor(port: CloudFolderSyncPort, binding: CloudFolderSyncBinding) {
    this.port = port
    this.binding = binding
  }

  private listeners = new Set<() => void>()
  getSnapshot = () => this.value

  private publish(value: typeof this.value) {
    this.value = value
    for (const listener of this.listeners) listener()
  }

  accept(snapshot: CloudFolderSyncSnapshot) {
    if (!this.value.snapshot || snapshot.sequence >= this.value.snapshot.sequence)
      this.publish({ snapshot, failed: false })
  }

  /** Keep the committed choices even if a new status read fails. */
  commit(revision: string, saved: CloudFolderSyncSnapshot["saved"]) {
    const { snapshot } = this.value
    if (!snapshot) return
    ++this.saveRevision
    this.publish({
      snapshot: { ...snapshot, revision, saved },
      failed: false,
      waitingForStatus: true,
    })
    void this.refresh()
  }

  refresh = async (checkAccess = false) => {
    const generation = this.generation
    const saveRevision = this.saveRevision
    const readId = ++this.readId
    const current = () => generation === this.generation && saveRevision === this.saveRevision
    try {
      const snapshot = await this.port.read(this.binding, checkAccess)
      if (
        current() &&
        (readId === this.readId || snapshot.sequence > (this.value.snapshot?.sequence ?? -1))
      )
        this.accept(snapshot)
    } catch {
      if (current() && readId === this.readId) this.publish({ ...this.value, failed: true })
    }
  }

  subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    const generation = ++this.generation
    let stop: (() => void) | undefined
    let reading = false
    let changed = false
    const recheck = async () => {
      changed = true
      if (reading) return
      reading = true
      while (changed && generation === this.generation) {
        changed = false
        await this.refresh()
      }
      reading = false
    }
    void this.port
      .watch(() => void recheck())
      .then((cleanup) => {
        if (generation === this.generation) stop = cleanup
        else cleanup()
      })
      .catch(() => {
        // Reads still work if the event stream cannot attach.
      })
      .finally(() => {
        void recheck()
      })
    return () => {
      ++this.generation
      stop?.()
      this.listeners.delete(listener)
    }
  }
}

const countFormat = new Intl.NumberFormat()
const byteFormat = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 })

function byteCount(bytes: number) {
  const units = ["B", "KB", "MB", "GB", "TB"]
  const unit = bytes === 0 ? 0 : Math.min(units.length - 1, Math.floor(Math.log10(bytes) / 3))
  return `${byteFormat.format(bytes / 1000 ** unit)} ${units[unit]}`
}

/** Only complete coverage can produce exact counts or Up to date. */
export function folderSyncStatusMessage(status: CloudFolderSyncStatus) {
  switch (status.state) {
    case "idle":
      return "Sync has not started"
    case "paused":
      return "Uploads are paused on this device"
    case "discovering":
      return `Discovering sessions · ${countFormat.format(status.uploadsLeft)} known ${status.uploadsLeft === 1 ? "upload" : "uploads"} left`
    case "current": {
      const { sessionsLeft, uploadsLeft, bytesLeft } = status
      if (uploadsLeft === 0 && sessionsLeft === 0) return "Up to date"
      const sessions = `${countFormat.format(sessionsLeft)} ${sessionsLeft === 1 ? "session" : "sessions"} left`
      const uploads = `${countFormat.format(uploadsLeft)} ${uploadsLeft === 1 ? "upload" : "uploads"} left`
      return [sessions, uploads, bytesLeft === null ? null : `${byteCount(bytesLeft)} left`]
        .filter(Boolean)
        .join(" · ")
    }
    case "incomplete":
      return {
        "folder-access": "Some folders need access",
        "workspace-access": "Some workspaces need access",
        activity: "Could not verify activity dates for some sessions",
        source: "Could not check all session sources",
      }[status.reason]
  }
}

const unavailableMessage = {
  "device-access": "Update device access to sync folders.",
  "workspace-access": "Check workspace access before syncing folders.",
  "capture-unavailable": "Could not check whether this device can upload sessions.",
  "folder-access": "Check folder access before saving these choices.",
}
const subscribeWhileHidden = () => () => {
  // A hidden editor keeps its last snapshot without a desktop subscription.
}

/** Settings owns its searchable pause control, while this host owns the IPC action. */
export type FolderSyncSettingsControls = {
  snapshot: CloudFolderSyncSnapshot
  saving: boolean
  pause: (paused: boolean) => void
}

/** Use a new host key when the account or grant changes. Back only hides the onboarding draft. */
export function CloudFolderSyncHost({
  port,
  binding,
  active = true,
  onBack,
  onContinueLocally,
  onStart,
  onStarted,
  settingsControls: SettingsControls,
  wrapEditor,
}: {
  port: CloudFolderSyncPort
  binding: CloudFolderSyncBinding
  active?: boolean
  onBack?: () => void
  onContinueLocally?: () => void
  onStart?: () => void
  onStarted?: () => void
  settingsControls?: ComponentType<FolderSyncSettingsControls>
  wrapEditor?: (editor: ReactNode, loading?: boolean) => ReactNode
}) {
  const [reader] = useState(() => new FolderSyncReader(port, binding))
  const { snapshot, failed, waitingForStatus } = useSyncExternalStore(
    active ? reader.subscribe : subscribeWhileHidden,
    reader.getSnapshot,
  )
  const [syncAction, setSyncAction] = useState<"sync" | "pause" | null>(null)
  const [refreshing, setRefreshing] = useState(false)
  const [actionError, setActionError] = useState<string | null>(null)
  const writing = useRef(false)
  const checking = useRef(false)
  const settings = !!SettingsControls

  async function checkAgain() {
    if (checking.current) return
    checking.current = true
    setRefreshing(true)
    try {
      await reader.refresh(true)
    } finally {
      checking.current = false
      setRefreshing(false)
    }
  }

  async function runSyncAction(action: "sync" | "pause", paused?: boolean) {
    if (writing.current) return
    writing.current = true
    setSyncAction(action)
    setActionError(null)
    try {
      reader.accept(
        await (action === "sync" ? port.syncNow(binding) : port.setPaused(binding, !!paused)),
      )
    } catch {
      setActionError(
        action === "sync"
          ? "Could not start sync. Try Sync now again."
          : "Could not change the upload setting. Try again.",
      )
    } finally {
      writing.current = false
      setSyncAction(null)
    }
  }

  if (!snapshot) {
    const loading = (
      <div hidden={!active} className={settings ? "px-4 py-3" : "folder-sync-body"}>
        <p role={failed ? "alert" : "status"} className="type-callout text-label-secondary">
          {failed ? "Could not load Cloud folders." : "Checking Cloud folders…"}
        </p>
        <div className="flex flex-wrap items-center gap-2">
          {failed && (
            <button
              type="button"
              className="ui-push-button aria-disabled:opacity-50"
              aria-busy={refreshing || undefined}
              aria-disabled={refreshing || undefined}
              onClick={() => void checkAgain()}
            >
              Try again
            </button>
          )}
          {onBack && <PushButton onClick={onBack}>Back</PushButton>}
          {onContinueLocally && (
            <PushButton onClick={onContinueLocally}>Continue locally</PushButton>
          )}
        </div>
      </div>
    )
    return wrapEditor ? wrapEditor(loading, !failed) : loading
  }
  const reason =
    snapshot.availability === "ready" ? null : unavailableMessage[snapshot.availability]
  const status = snapshot.status
  const workspaceCount = snapshot.inputs.workspaces.filter(
    (workspace) => !workspace.unavailableReason,
  ).length
  const notice = (reason || failed || settings) && (
    <div className="flex flex-wrap items-center gap-2 type-footnote text-label-secondary">
      {settings && workspaceCount > 0 && snapshot.availability !== "workspace-access" && (
        <span aria-live="polite">
          {workspaceCount} {workspaceCount === 1 ? "workspace" : "workspaces"}
        </span>
      )}
      {settings && (
        <span role="status">
          {failed
            ? "Could not check sync status."
            : waitingForStatus
              ? "Checking sync status…"
              : folderSyncStatusMessage(status)}
        </span>
      )}
      {!settings && failed && <span role="status">Could not check Cloud folders.</span>}
      {reason && (
        <span role="status">
          {!settings && snapshot.availability === "device-access"
            ? "Continue locally, then update device access in Settings > Sessions."
            : reason}
        </span>
      )}
      {(settings || failed || (reason && snapshot.availability !== "device-access")) && (
        <button
          type="button"
          className="ui-push-button aria-disabled:opacity-50"
          aria-busy={refreshing || undefined}
          aria-disabled={refreshing || undefined}
          onClick={() => void checkAgain()}
        >
          {failed || snapshot.availability === "capture-unavailable"
            ? "Try again"
            : "Refresh workspaces"}
        </button>
      )}
      {settings && snapshot.hasApprovals && snapshot.deviceUploadEnabled && !reason && (
        <button
          type="button"
          className="ui-push-button aria-disabled:opacity-50"
          aria-busy={syncAction === "sync" || undefined}
          aria-disabled={!!syncAction || undefined}
          onClick={() => void runSyncAction("sync")}
        >
          Sync now
        </button>
      )}
      {status.state === "incomplete" && status.reason === "folder-access" && (
        <PushButton
          onClick={() =>
            void openFolderAccessSettings().catch(() =>
              setActionError("Could not open folder access settings. Try again."),
            )
          }
        >
          Open folder access settings
        </PushButton>
      )}
      {actionError && <span role="alert">{actionError}</span>}
    </div>
  )
  const editor = (
    <CloudFolderSyncStep
      active={active}
      settings={settings}
      inputs={snapshot.inputs}
      seed={snapshot.saved}
      notice={settings ? undefined : notice}
      confirmation={{
        revision: snapshot.revision,
        available: snapshot.availability === "ready",
        needsApprovalIds: snapshot.needsApprovalIds,
        save: async (draft, expectedRevision, reapproveFolderId) => {
          const { roots, assignments, excludedIds, reviewedIds = [] } = draft
          const savedDraft = createFolderSyncDraft(snapshot.inputs, snapshot.saved)
          const savedAssignments = new Map(
            getReviewedFolderAssignments(snapshot.inputs, savedDraft).map(
              ({ folderId, workspaceId }) => [folderId, workspaceId],
            ),
          )
          const approveFolderIds = getFolderSyncReady(snapshot.inputs, draft)
            .filter(
              ({ folderId, workspaceId }) =>
                !settings ||
                folderId === reapproveFolderId ||
                savedAssignments.get(folderId) !== workspaceId,
            )
            .map(({ folderId }) => folderId)
          onStart?.()
          const result = await port.save(binding, {
            expectedRevision,
            mode: settings ? "settings" : "onboarding",
            selection: { roots, assignments, excludedIds, reviewedIds },
            assignments: getReviewedFolderAssignments(snapshot.inputs, draft),
            approveFolderIds,
          })
          if (result.outcome === "conflict") {
            await reader.refresh()
            return {
              message: "Saved folder choices changed. Reload them before saving.",
              conflict: true,
            }
          }
          if (result.outcome === "blocked") {
            await reader.refresh()
            return { message: unavailableMessage[result.reason] }
          }
          reader.commit(result.revision, result.saved)
          onStarted?.()
          return { revision: result.revision, saved: result.saved }
        },
      }}
      actions={{
        pickFolder: async () => {
          const path = await chooseCloudFolder()
          if (typeof path !== "string") return { kind: "cancelled" }
          const result = await port.inspect(binding, path)
          reader.accept(result.snapshot)
          const folders = (reader.getSnapshot().snapshot ?? result.snapshot).inputs.folders
          return { kind: "picked", folderId: result.folderId, folders }
        },
        requestAccess: async (folderId) => {
          const result = await port.requestAccess(binding, folderId)
          reader.accept(result)
          const current = reader.getSnapshot().snapshot ?? result
          const folder = current.inputs.folders.find((folder) => folder.id === folderId)
          return folder?.access === "ready" ? "granted" : "denied"
        },
        onBack: onBack ?? (() => {}),
        onContinueLocally: onContinueLocally ?? (() => {}),
      }}
    />
  )
  return (
    <>
      {settings && <div className="border-t border-separator px-4 py-2">{notice}</div>}
      {SettingsControls && (
        <SettingsControls
          snapshot={snapshot}
          saving={syncAction === "pause"}
          pause={(paused) => void runSyncAction("pause", paused)}
        />
      )}
      {wrapEditor ? wrapEditor(editor) : editor}
    </>
  )
}

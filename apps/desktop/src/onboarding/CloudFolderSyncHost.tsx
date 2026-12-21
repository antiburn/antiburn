import {
  useRef,
  useState,
  useSyncExternalStore,
  type ComponentType,
  type ReactNode,
} from "react"
import { Tooltip } from "../components/presentation/Tooltip"
import { PushButton } from "../components/ui/PushButton"
import {
  savedFolderRevision,
  type CloudFolderSyncBinding,
  type CloudFolderSyncPort,
  type CloudFolderSyncSnapshot,
  type CloudFolderSyncStatus,
} from "../lib/cloudFolderSync"
import { openFolderAccessSettings } from "../lib/ipc"
import { isMacOS } from "../lib/platform"
import { CloudFolderSyncStep } from "./CloudFolderSyncStep"
import {
  CloudUploadStatusReader,
  cloudSyncCheckMessage,
  cloudUploadMessage,
} from "./CloudUploadStatus"
import {
  createFolderSyncDraft,
  getFolderSyncReady,
  getReviewedFolderAssignments,
  omitRedundantWorktreeReviews,
} from "./folderSyncDraft"

/** Observe the account's catalog and durable status without replacing a newer reply. */
class FolderSyncReader {
  private value: {
    snapshot?: CloudFolderSyncSnapshot
    failed: boolean
  } = { failed: false }
  private generation = 0
  private readId = 0
  private saveRevision = 0
  private countExpiryTimer?: ReturnType<typeof setTimeout>
  private readonly port: CloudFolderSyncPort
  private readonly binding: CloudFolderSyncBinding

  constructor(port: CloudFolderSyncPort, binding: CloudFolderSyncBinding) {
    this.port = port
    this.binding = binding
  }

  private listeners = new Set<() => void>()
  getSnapshot = () => this.value

  /** Ignore picker and access replies after the editor or its revision changes. */
  folderActionIsCurrent() {
    const generation = this.generation
    const revision = this.value.snapshot?.revision
    return () => generation === this.generation && revision === this.value.snapshot?.revision
  }

  private publish(value: typeof this.value) {
    this.value = value
    for (const listener of this.listeners) listener()
  }

  private scheduleCountExpiry() {
    clearTimeout(this.countExpiryTimer)
    if (this.listeners.size === 0) return
    const expiresAt = Math.min(
      ...(this.value.snapshot?.inputs.folders.map(
        ({ sessionCount }) => sessionCount?.expiresAtEpoch ?? Infinity,
      ) ?? []),
    )
    if (!Number.isFinite(expiresAt)) return
    const delay = Math.min(Math.max(1000, expiresAt * 1000 - Date.now()), 2_147_483_647)
    this.countExpiryTimer = setTimeout(() => void this.refresh(), delay)
  }

  accept(snapshot: CloudFolderSyncSnapshot) {
    const previous = this.value.snapshot
    if (
      !previous ||
      (snapshot.sequence >= previous.sequence &&
        savedFolderRevision(snapshot.revision) >= savedFolderRevision(previous.revision))
    ) {
      this.publish({ snapshot, failed: false })
      this.scheduleCountExpiry()
    }
  }

  /** Keep the committed choices even if a new status read fails. */
  commit(revision: string, saved: CloudFolderSyncSnapshot["saved"]) {
    const { snapshot } = this.value
    if (!snapshot || savedFolderRevision(revision) < savedFolderRevision(snapshot.revision))
      return
    ++this.saveRevision
    this.publish({
      snapshot: { ...snapshot, revision, saved },
      failed: false,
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
      if (current() && readId === this.readId) {
        const snapshot = this.value.snapshot
        if (!snapshot) {
          this.publish({ ...this.value, failed: true })
          return
        }
        const now = Date.now() / 1000
        const folders = snapshot.inputs.folders.map((folder) => {
          if ((folder.sessionCount?.expiresAtEpoch ?? Infinity) > now) return folder
          const expired = { ...folder }
          delete expired.sessionCount
          return expired
        })
        this.publish({
          ...this.value,
          snapshot: { ...snapshot, inputs: { ...snapshot.inputs, folders } },
          failed: true,
        })
        this.scheduleCountExpiry()
      }
    }
  }

  subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    this.scheduleCountExpiry()
    const generation = ++this.generation
    let stop: (() => void) | undefined
    let reading = false
    let changed = false
    let catalogRetry: ReturnType<typeof setTimeout> | undefined
    let catalogRetries = 0
    const recheck = async () => {
      clearTimeout(catalogRetry)
      catalogRetry = undefined
      changed = true
      if (reading) return
      reading = true
      while (changed && generation === this.generation) {
        changed = false
        await this.refresh()
      }
      reading = false
      if (
        generation === this.generation &&
        (this.value.failed || (this.value.snapshot?.catalogPending && catalogRetries < 20))
      ) {
        catalogRetry = setTimeout(
          () => {
            ++catalogRetries
            void recheck()
          },
          this.value.failed ? 5000 : 1000,
        )
      } else if (!this.value.snapshot?.catalogPending) catalogRetries = 0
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
      clearTimeout(this.countExpiryTimer)
      clearTimeout(catalogRetry)
      stop?.()
      this.listeners.delete(listener)
    }
  }
}

const unavailableMessage = {
  "device-access": "Update device access to sync.",
  "workspace-access": "Check workspace access.",
  "capture-unavailable": "Sync unavailable on this device.",
  "folder-access": "Check folder access before saving.",
}
const emptyFolderInputs: CloudFolderSyncSnapshot["inputs"] = {
  folders: [],
  suggestionIds: [],
  workspaces: [],
}
const subscribeWhileHidden = () => () => {
  // A hidden editor keeps its last snapshot without a desktop subscription.
}

/** Settings owns its searchable pause control, while this host owns the IPC action. */
export type FolderSyncSettingsControls = {
  status: CloudFolderSyncStatus | undefined
  targetPending: boolean
  saving: boolean
  pause: (paused: boolean) => void
  statusLine: ReactNode
  setupAction: ReactNode
}

/** Account actions remain usable while the folder catalog or worker is busy. */
export type FolderSyncSettingsAccount = {
  workspaceCount: number | null
  refresh: () => Promise<void>
  showDeviceRecovery: boolean
}

/** Use a new host key when the account or grant changes. Back only hides the onboarding draft. */
export function CloudFolderSyncHost({
  port,
  binding,
  active = true,
  onBack,
  onStart,
  onStarted,
  settingsControls: SettingsControls,
  renderAccount,
  deviceRecovery,
  wrapEditor,
}: {
  port: CloudFolderSyncPort
  binding: CloudFolderSyncBinding
  active?: boolean
  onBack?: () => void
  onStart?: () => void
  onStarted?: () => void
  settingsControls?: ComponentType<FolderSyncSettingsControls>
  renderAccount?: (controls: FolderSyncSettingsAccount) => ReactNode
  deviceRecovery?: ReactNode
  wrapEditor?: (editor: ReactNode, loading?: boolean) => ReactNode
}) {
  const [reader] = useState(() => new FolderSyncReader(port, binding))
  const { snapshot, failed } = useSyncExternalStore(
    active ? reader.subscribe : subscribeWhileHidden,
    reader.getSnapshot,
  )
  const [refreshing, setRefreshing] = useState(false)
  const checking = useRef(false)
  const addFolderButton = useRef<HTMLButtonElement>(null)
  const settings = !!SettingsControls

  const [statusReader] = useState(() => new CloudUploadStatusReader(port, binding))
  const upload = useSyncExternalStore(
    active && settings ? statusReader.subscribe : subscribeWhileHidden,
    statusReader.getSnapshot,
  )
  const [request, setRequest] = useState<{ revision: number; id: number } | null>(null)
  const [startingSync, setStartingSync] = useState(false)
  const [pausing, setPausing] = useState(false)
  const [syncErrorRevision, setSyncErrorRevision] = useState<number>()
  const [pauseErrorRevision, setPauseErrorRevision] = useState<number>()
  const sendingRequest = useRef(false)
  const savingPause = useRef(false)
  const uploadStatus =
    active &&
    upload.status &&
    (!snapshot || upload.status.savedRevision >= savedFolderRevision(snapshot.revision))
      ? upload.status
      : undefined
  const statusUnavailable = upload.failed && (!uploadStatus || !upload.recovering)
  // Trust the first fresh read even if the worker no longer has the requested check.
  const startingCheck = startingSync || (request !== null && upload.checkingAction === true)
  const syncPending = startingCheck || (!upload.failed && uploadStatus?.syncing === true)
  const canCheck = uploadStatus && (uploadStatus.hasApprovals || uploadStatus.hasHeldRecovery)
  const uploadActionEnabled = canCheck && uploadStatus.workerReady && uploadStatus.deviceAccess
  const syncDisabled =
    !uploadActionEnabled ||
    uploadStatus.paused ||
    syncPending ||
    upload.checkingAction ||
    upload.failed ||
    pausing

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

  async function syncNow() {
    if (syncDisabled || sendingRequest.current || savingPause.current) return
    const current = statusReader.getSnapshot()
    if (current.checkingAction || current.failed || current.status !== uploadStatus) return
    sendingRequest.current = true
    setStartingSync(true)
    setRequest(null)
    setSyncErrorRevision(undefined)
    const revision = uploadStatus.savedRevision
    try {
      const id = await port.syncNow(binding, revision)
      if (id !== null) setRequest({ revision, id })
    } catch {
      setSyncErrorRevision(revision)
    } finally {
      statusReader.refreshAfterSyncRequest()
      sendingRequest.current = false
      setStartingSync(false)
    }
  }

  async function setPaused(paused: boolean) {
    if (!uploadStatus || savingPause.current) return
    savingPause.current = true
    setPausing(true)
    setPauseErrorRevision(undefined)
    const revision = uploadStatus.savedRevision
    try {
      await port.setPaused(binding, revision, paused)
      statusReader.applyPause(revision, paused)
    } catch {
      setPauseErrorRevision(revision)
    } finally {
      savingPause.current = false
      setPausing(false)
      statusReader.refresh()
    }
  }

  const setupUnavailable =
    !canCheck && snapshot?.availability !== "ready" ? snapshot?.availability : undefined
  const needsDeviceAccess =
    uploadStatus?.deviceAccess === false || setupUnavailable === "device-access"
  const account = renderAccount?.({
    workspaceCount: snapshot?.workspaceCount ?? null,
    refresh: async () => {
      await port.refreshWorkspaces(binding)
      await reader.refresh()
    },
    showDeviceRecovery: !needsDeviceAccess || !deviceRecovery,
  })
  const retryFolders = (
    <button
      type="button"
      className="ui-push-button aria-disabled:opacity-50"
      aria-busy={refreshing || undefined}
      aria-disabled={refreshing || undefined}
      onClick={() => void checkAgain()}
    >
      Try again
    </button>
  )

  const statusNotice = statusUnavailable
    ? uploadStatus?.paused
      ? "Sync paused · could not check sync status"
      : "Could not check sync status"
    : !uploadStatus
      ? "Checking sync status…"
      : setupUnavailable
        ? unavailableMessage[setupUnavailable]
        : needsDeviceAccess && !uploadStatus.hasApprovals
          ? unavailableMessage["device-access"]
          : undefined
  const message =
    statusNotice || !uploadStatus
      ? undefined
      : cloudUploadMessage(uploadStatus, startingCheck, upload.measuredBytesLeft)
  const checkResult =
    uploadStatus && !startingSync && !upload.failed
      ? syncErrorRevision === uploadStatus.savedRevision
        ? "Could not start the check. Select Sync now to try again."
        : request?.revision === uploadStatus.savedRevision
          ? cloudSyncCheckMessage(uploadStatus, request.id)
          : undefined
      : undefined
  const statusText = message?.text ?? statusNotice
  const statusLine = (
    <div className="mt-2 flex min-w-0 flex-col gap-2 type-footnote text-label-secondary">
      <div className="flex min-w-0 items-center gap-2">
        <Tooltip label={statusText}>
          <span
            className="min-w-0 flex-1 truncate tabular-nums"
            tabIndex={uploadStatus ? 0 : -1}
            title={statusText}
          >
            {statusText}
          </span>
        </Tooltip>
        <span className="sr-only" role="status">
          {message?.announcement ?? statusNotice}
        </span>
        {(syncPending || !uploadStatus || canCheck) && (
          <button
            type="button"
            className="ui-push-button shrink-0 whitespace-nowrap aria-disabled:opacity-50"
            aria-label={syncPending ? "Syncing.." : "Sync now"}
            aria-busy={syncPending || undefined}
            aria-disabled={syncDisabled || undefined}
            tabIndex={uploadStatus ? undefined : -1}
            onClick={() => void syncNow()}
          >
            <span className="grid" aria-hidden>
              <span className={`col-start-1 row-start-1 ${syncPending ? "invisible" : ""}`}>
                Sync now
              </span>
              <span className={`col-start-1 row-start-1 ${syncPending ? "" : "invisible"}`}>
                Syncing..
              </span>
            </span>
          </button>
        )}
      </div>
      {upload.failed && (
        <PushButton className="self-start" onClick={statusReader.refreshFresh}>
          Retry sync status
        </PushButton>
      )}
      {checkResult && checkResult !== `${message?.announcement}.` && (
        <span role="status">{checkResult}</span>
      )}
      {uploadStatus && pauseErrorRevision === uploadStatus.savedRevision && (
        <span role="alert">Could not change the sync setting.</span>
      )}
    </div>
  )
  const setupAction = upload.failed ? null : needsDeviceAccess ? (
    deviceRecovery
  ) : setupUnavailable ? (
    <PushButton onClick={() => void checkAgain()}>Try again</PushButton>
  ) : (
    uploadStatus &&
    !uploadStatus.hasApprovals &&
    snapshot?.availability === "ready" && (
      <PushButton onClick={() => addFolderButton.current?.click()}>Choose a folder</PushButton>
    )
  )
  const uploadControls = SettingsControls && (
    <SettingsControls
      status={
        uploadActionEnabled && (uploadStatus.hasApprovals || uploadStatus.paused)
          ? uploadStatus
          : undefined
      }
      targetPending={
        !uploadStatus || (!uploadStatus.hasApprovals && !needsDeviceAccess && !snapshot)
      }
      saving={pausing}
      pause={(paused) => void setPaused(paused)}
      statusLine={statusLine}
      setupAction={setupAction}
    />
  )
  const availability = snapshot?.availability
  const reason =
    availability && availability !== "ready" ? unavailableMessage[availability] : null
  const notice = (reason || failed) && (
    <div className="flex flex-wrap items-center gap-2 type-footnote text-label-secondary">
      {failed &&
        (snapshot ? (
          <span role="status">Could not check folders to sync.</span>
        ) : (
          <span role="alert">Could not load folders to sync.</span>
        ))}
      {reason && (
        <span role="status">
          {!settings && availability === "device-access"
            ? "If Back returns you to account setup, select Back again. On the sync introduction, select Use locally for now, then update device access in Settings > Sessions."
            : reason}
        </span>
      )}
      {(failed || (reason && availability !== "device-access")) && retryFolders}
    </div>
  )
  const editor = (
    <CloudFolderSyncStep
      active={active}
      settings={settings}
      onRetryUploadStatus={upload.failed ? statusReader.refreshFresh : undefined}
      uploadPaused={upload.failed || pausing ? undefined : uploadStatus?.paused}
      addFolderButton={addFolderButton}
      inputs={snapshot?.inputs ?? emptyFolderInputs}
      notice={settings && !failed ? undefined : notice}
      {...(snapshot && {
        seed: snapshot.saved,
        confirmation: {
          revision: snapshot.revision,
          available: snapshot.availability === "ready",
          needsApprovalIds: snapshot.needsApprovalIds,
          save: async (draft, expectedRevision, reapproveFolderId) => {
            const selected = omitRedundantWorktreeReviews(
              snapshot.inputs,
              draft,
              snapshot.saved.reviewedIds,
            )
            const { roots, assignments, excludedIds, reviewedIds = [] } = selected
            const savedDraft = createFolderSyncDraft(snapshot.inputs, snapshot.saved)
            const savedAssignments = new Map(
              getReviewedFolderAssignments(snapshot.inputs, savedDraft).map(
                ({ folderId, workspaceId }) => [folderId, workspaceId],
              ),
            )
            const approveFolderIds = getFolderSyncReady(snapshot.inputs, selected)
              .filter(
                ({ folderId, workspaceId }) =>
                  !settings ||
                  folderId === reapproveFolderId ||
                  savedAssignments.get(folderId) !== workspaceId,
              )
              .map(({ folderId }) => folderId)
            const reviewed = new Set(reviewedIds)
            const reviewedAssignments = getReviewedFolderAssignments(snapshot.inputs, selected)
            const assigned = new Set(reviewedAssignments.map(({ folderId }) => folderId))
            const replacedCheckoutApprovals = Object.fromEntries(
              Object.entries(draft.replacedCheckoutApprovals ?? {}).filter(
                ([old, replacement]) => !reviewed.has(old) && assigned.has(replacement),
              ),
            )
            onStart?.()
            const pendingSave = port.save(binding, {
              expectedRevision,
              mode: settings ? "settings" : "onboarding",
              selection: { roots, assignments, excludedIds, reviewedIds },
              assignments: reviewedAssignments,
              approveFolderIds,
              ...(Object.keys(replacedCheckoutApprovals).length > 0 && {
                replacedCheckoutApprovals,
              }),
            })
            const recoverStart = async () => {
              if (settings) return false
              const durable = await port.readStatus(binding).catch(() => null)
              if (
                !durable?.onboardingComplete ||
                durable.savedRevision < savedFolderRevision(expectedRevision)
              )
                return false
              onStarted?.()
              return true
            }
            const result = await pendingSave.catch(async (error: unknown) => {
              if (await recoverStart()) return null
              throw error
            })
            if (result === null || (result.outcome === "conflict" && (await recoverStart())))
              return { revision: expectedRevision, saved: snapshot.saved }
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
            statusReader.refresh()
            onStarted?.()
            return { revision: result.revision, saved: result.saved }
          },
        },
      })}
      actions={{
        pickFolder: async () => {
          const current = reader.folderActionIsCurrent()
          const result = await port.pick(binding)
          if (
            !result ||
            !current() ||
            result.snapshot.revision !== reader.getSnapshot().snapshot?.revision
          )
            return { kind: "cancelled" }
          reader.accept(result.snapshot)
          const folders = (reader.getSnapshot().snapshot ?? result.snapshot).inputs.folders
          return { kind: "picked", folderId: result.folderId, folders }
        },
        requestAccess: async (folderId) => {
          const isCurrent = reader.folderActionIsCurrent()
          const result = await port.requestAccess(binding, folderId)
          if (!isCurrent() || result.revision !== reader.getSnapshot().snapshot?.revision)
            return "cancelled"
          reader.accept(result)
          const current = reader.getSnapshot().snapshot ?? result
          const folder = current.inputs.folders.find((folder) => folder.id === folderId)
          return {
            state: folder?.accessState ?? (folder?.access === "ready" ? "ready" : "denied"),
            folders: current.inputs.folders,
          }
        },
        ...(isMacOS() ? { openAccessSettings: openFolderAccessSettings } : {}),
        onBack: onBack ?? (() => {}),
      }}
    />
  )
  return (
    <>
      {account}
      {uploadControls}
      {wrapEditor
        ? wrapEditor(<div aria-busy={(!snapshot && !failed) || undefined}>{editor}</div>)
        : editor}
    </>
  )
}

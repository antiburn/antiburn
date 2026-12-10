import * as DropdownMenu from "@radix-ui/react-dropdown-menu"
import {
  Check,
  ChevronDown,
  ChevronRight,
  Folder as FolderIcon,
  FolderGit2,
  FolderLock,
  GitBranch,
  Info,
  MessageSquare,
  Plus,
  User,
  Users,
  X,
} from "lucide-react"
import {
  useCallback,
  useContext,
  useId,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
} from "react"
import { siGithub } from "simple-icons"
import { Tooltip, TooltipPortalContext } from "../components/presentation/Tooltip"
import { ScrollPane } from "../components/ui/ScrollPane"
import { cloudWorkspaceLabel } from "../lib/cloudDestination"
import { mergePickedFolders } from "./folderSyncCatalog"
import {
  addFolderToDraft,
  confirmFolderOverlap,
  createFolderSyncDraft,
  getFolderSyncMembership,
  getFolderSyncOverlap,
  getFolderSyncReady,
  getFolderSyncRemoval,
  getFolderSyncRows,
  getFolderSyncSuggestions,
  removeFolderFromDraft,
  setFolderAccess,
  setFolderExpanded,
  setFolderWorkspace,
  type Folder,
  type FolderPickerChanges,
  type FolderSyncActions,
  type FolderSyncDraft,
  type FolderSyncInputs,
  type FolderSyncRow,
  type FolderSyncSeed,
  type Workspace,
} from "./folderSyncDraft"
import "./onboarding.css"
import "./folder-sync-step.css"

const privacyNotice =
  "Teammates can read these sessions if your team’s privacy settings allow it."
const focusable = 'button:not(:disabled), [tabindex="0"], [href], input:not(:disabled)'
function workspaceLabel(workspace: Workspace) {
  return cloudWorkspaceLabel(workspace.kind, workspace.label)
}
function WorkspaceValue({
  workspace,
  emptyLabel = "Workspace unavailable",
}: {
  workspace: Workspace | undefined
  emptyLabel?: string
}) {
  if (!workspace) return <span>{emptyLabel}</span>
  const Icon = workspace.kind === "team" ? Users : User
  return (
    <>
      <Icon size={14} aria-hidden />
      <span>{workspaceLabel(workspace)}</span>
    </>
  )
}
/** Keep the menu and tooltip in the current dialog's top layer. */
function WorkspacePicker({
  folder,
  workspaces,
  value,
  explicit,
  onChange,
  disabled = false,
}: {
  folder: Folder
  workspaces: readonly Workspace[]
  value: string | null
  explicit: boolean
  onChange: (value: string) => void
  disabled?: boolean
}) {
  const [menu, setMenu] = useState<"pointer" | "immediate" | null>(null)
  const container = useContext(TooltipPortalContext)
  const trigger = useRef<HTMLButtonElement>(null)
  const pointerOpen = useRef(false)
  const tabTarget = useRef<HTMLElement | null>(null)
  const selected = workspaces.find((workspace) => workspace.id === value)
  const emptyLabel = value === null ? "Choose workspace" : "Workspace unavailable"
  const label = selected ? workspaceLabel(selected) : emptyLabel
  const attachMenu = useCallback((node: HTMLDivElement | null) => {
    if (!node) return
    let attached = true
    queueMicrotask(() => {
      if (!attached || !node.isConnected) return
      const option =
        node.querySelector<HTMLElement>(
          '[data-folder-workspace-option][data-state="checked"]',
        ) ?? node.querySelector<HTMLElement>("[data-folder-workspace-option]")
      option?.focus({ preventScroll: true })
    })
    const dismiss = () => setMenu(null)
    document.addEventListener("scroll", dismiss, true)
    return () => {
      attached = false
      document.removeEventListener("scroll", dismiss, true)
    }
  }, [])
  return (
    <div className="folder-sync-workspace">
      <span className="folder-sync-info-slot">
        {explicit && selected?.kind === "team" && (
          <Tooltip label={privacyNotice}>
            <button
              type="button"
              className="folder-sync-info"
              aria-label={`Team privacy for ${folder.name}`}
            >
              <Info size={14} aria-hidden />
            </button>
          </Tooltip>
        )}
      </span>
      <DropdownMenu.Root
        open={menu !== null}
        onOpenChange={(open) => {
          setMenu(open ? (pointerOpen.current ? "pointer" : "immediate") : null)
          pointerOpen.current = false
        }}
        modal={false}
      >
        <DropdownMenu.Trigger asChild>
          <button
            ref={trigger}
            type="button"
            disabled={disabled}
            className="folder-sync-picker type-footnote rounded-control"
            aria-label={`Workspace for ${folder.name}, ${label}`}
            title={label}
            onPointerDown={(event) => {
              pointerOpen.current =
                event.pointerType === "mouse" && event.button === 0 && !event.ctrlKey
            }}
            onKeyDown={() => {
              pointerOpen.current = false
            }}
          >
            <WorkspaceValue workspace={selected} emptyLabel={emptyLabel} />
            <ChevronDown size={12} aria-hidden />
          </button>
        </DropdownMenu.Trigger>
        <DropdownMenu.Portal container={container ?? undefined}>
          <DropdownMenu.Content
            className="ui-menu folder-sync-menu"
            data-pointer-open={menu === "pointer"}
            sideOffset={4}
            align="end"
            collisionPadding={8}
            collisionBoundary={container ?? undefined}
            ref={attachMenu}
            onCloseAutoFocus={(event) => {
              const button = trigger.current
              if (!button?.isConnected) {
                event.preventDefault()
                return
              }
              const dialog = document.querySelector<HTMLDialogElement>("dialog[open]")
              if (dialog && !dialog.contains(button)) {
                event.preventDefault()
                dialog.querySelector<HTMLElement>("[data-dialog-cancel]")?.focus()
                return
              }
              if (tabTarget.current) {
                event.preventDefault()
                tabTarget.current.focus()
                tabTarget.current = null
              }
            }}
            onKeyDown={(event) => {
              if (event.key !== "Tab") return
              event.preventDefault()
              const scope = container ?? trigger.current?.closest("main") ?? document
              const controls = [...scope.querySelectorAll<HTMLElement>(focusable)].filter(
                (node) => !node.closest('[inert], [hidden], [role="menu"], dialog:not([open])'),
              )
              const index = controls.indexOf(trigger.current!)
              tabTarget.current = controls[index + (event.shiftKey ? -1 : 1)] ?? trigger.current
              setMenu(null)
            }}
          >
            <DropdownMenu.RadioGroup value={value ?? ""}>
              {workspaces.map((workspace) => (
                <DropdownMenu.RadioItem
                  key={workspace.id}
                  value={workspace.id}
                  onSelect={() => onChange(workspace.id)}
                  className="ui-menu-item folder-sync-option"
                  data-folder-workspace-option
                >
                  <WorkspaceValue workspace={workspace} />
                  <DropdownMenu.ItemIndicator>
                    <Check size={14} aria-hidden />
                  </DropdownMenu.ItemIndicator>
                </DropdownMenu.RadioItem>
              ))}
            </DropdownMenu.RadioGroup>
          </DropdownMenu.Content>
        </DropdownMenu.Portal>
      </DropdownMenu.Root>
    </div>
  )
}
/** The caller owns confirmation state and restores focus after this dialog closes. */
export function FolderSyncConfirmation({
  title,
  description,
  onCancel,
  children,
}: {
  title: string
  description?: string
  onCancel: () => void
  children: ReactNode
}) {
  const id = useId()
  const [container, setContainer] = useState<HTMLDialogElement | null>(null)
  const attach = useCallback((node: HTMLDialogElement | null) => {
    if (!node) return
    setContainer(node)
    node.showModal()
    node.querySelector<HTMLElement>("[data-dialog-cancel]")?.focus()
    return () => node.close()
  }, [])
  return (
    <dialog
      ref={attach}
      className="folder-sync-dialog"
      aria-labelledby={id}
      aria-describedby={description ? `${id}-description` : undefined}
      onCancel={(event) => {
        event.preventDefault()
        onCancel()
      }}
      onKeyDown={(event) => {
        if (event.key !== "Tab" || event.defaultPrevented) return
        const controls = [
          ...event.currentTarget.querySelectorAll<HTMLElement>(focusable),
        ].filter((node) => !node.closest('[inert], [hidden], [role="menu"]'))
        const first = controls[0],
          last = controls.at(-1)
        if (document.activeElement === (event.shiftKey ? first : last)) {
          event.preventDefault()
          ;(event.shiftKey ? last : first)?.focus()
        }
      }}
    >
      <TooltipPortalContext value={container}>
        <h2 id={id} className="type-title-3">
          {title}
        </h2>
        {description && (
          <p id={`${id}-description`} className="type-body text-onboarding-muted">
            {description}
          </p>
        )}
        {children}
      </TooltipPortalContext>
    </dialog>
  )
}
function Identity({
  folder,
  blocked = false,
  childCount = 0,
}: {
  folder: Folder
  blocked?: boolean
  childCount?: number
}) {
  const Icon = blocked ? FolderLock : folder.kind === "repository" ? FolderGit2 : FolderIcon
  const counts = folder.counts
  return (
    <>
      <Icon size={20} className="folder-sync-glyph text-onboarding-muted" aria-hidden />
      <div className="folder-sync-identity">
        <div className="folder-sync-title">
          <strong className="type-title-3 font-medium!">{folder.name}</strong>
          {folder.organizationLabel && (
            <Tooltip
              label={`This repository’s GitHub origin matches ${folder.organizationLabel}’s organization.`}
            >
              <button
                type="button"
                className="folder-sync-badge type-caption"
                aria-label={`${folder.organizationLabel} GitHub organization for ${folder.name}`}
              >
                <svg viewBox="0 0 24 24" width={11} height={11} aria-hidden>
                  <path d={siGithub.path} fill="currentColor" />
                </svg>
                {folder.organizationLabel}
              </button>
            </Tooltip>
          )}
        </div>
        <div className="folder-sync-metadata type-callout text-onboarding-muted">
          <span>{folder.displayPath}</span>
          {blocked && <span className="folder-sync-warning">Access needed</span>}
          <>
            {counts?.sessions !== undefined && (
              <span>
                <MessageSquare size={12} aria-hidden />
                {counts.sessions} {counts.sessions === 1 ? "session" : "sessions"}
              </span>
            )}
            {!!counts?.clones && (
              <span>
                <GitBranch size={12} aria-hidden />
                {counts.clones} {counts.clones === 1 ? "clone" : "clones"}
              </span>
            )}
            {!!counts?.worktrees && (
              <span>
                <GitBranch size={12} aria-hidden />
                {counts.worktrees} {counts.worktrees === 1 ? "worktree" : "worktrees"}
              </span>
            )}
            {childCount > 0 && (
              <span>
                {childCount} {childCount === 1 ? "subfolder" : "subfolders"}
              </span>
            )}
          </>
        </div>
      </div>
    </>
  )
}
type Pending =
  | { kind: "overlap"; folder: Folder; workspaceId: string | null }
  | { kind: "remove"; folder: Folder }
  | { kind: "workspace"; folder: Folder; workspaceId: string; parent: Folder; follows: boolean }
type FocusRequest =
  | { kind: "row"; id: string; reveal: boolean }
  | { kind: "workspace" | "access"; id: string }
  | { kind: "element"; element: HTMLElement | null }
  | { kind: "ordinary"; id: string }
  | { kind: "add" }
/** Own an in-memory draft. Keep this mounted when inactive to retain choices and scroll position. */
export function CloudFolderSyncStep({
  inputs: hostInputs,
  seed,
  actions,
  active = true,
}: {
  inputs: FolderSyncInputs
  seed?: FolderSyncSeed
  actions: FolderSyncActions
  active?: boolean
}) {
  const [pickedFolders, setPickedFolders] = useState<FolderPickerChanges | null>(null)
  const inputs = pickedFolders
    ? { ...hostInputs, folders: mergePickedFolders(hostInputs.folders, pickedFolders) }
    : hostInputs
  const latestHostInputs = useRef(hostInputs)
  const [draft, setDraft] = useState(() => createFolderSyncDraft(inputs, seed))
  const [pending, setPending] = useState<Pending | null>(null)
  const [busy, setBusy] = useState(false)
  const [announcement, setAnnouncement] = useState("")
  const errorId = useId()
  const [pickError, setPickError] = useState<"heading" | "empty" | null>(null)
  const [accessErrorId, setAccessErrorId] = useState<string | null>(null)
  const [startError, setStartError] = useState(false)
  const mounted = useRef(false),
    inFlight = useRef(false),
    entered = useRef(false)
  const generation = useRef(0)
  const root = useRef<HTMLElement | null>(null)
  const viewport = useRef<HTMLDivElement | null>(null)
  const addButton = useRef<HTMLButtonElement | null>(null)
  const opener = useRef<HTMLElement | null>(null)
  const [focusRequest, setFocusRequest] = useState<FocusRequest | null>(null)
  const [motionId, setMotionId] = useState<string | null>(null)
  const rows = getFolderSyncRows(inputs, draft),
    suggestions = getFolderSyncSuggestions(inputs, draft),
    ready = getFolderSyncReady(inputs, draft)
  const showHeadingPickError =
    pickError === "heading" || (pickError === "empty" && rows.length > 0)
  const showStartError = startError && ready.length > 0
  const byId = new Map(inputs.folders.map((folder) => [folder.id, folder]))
  const workspaces = new Map(inputs.workspaces.map((workspace) => [workspace.id, workspace]))
  const rowId = (id: string) => `folder-sync-row-${encodeURIComponent(id)}`
  const attachRoot = useCallback(
    (node: HTMLElement | null) => {
      root.current = node
      if (!node) return
      mounted.current = active
      if (active) {
        inFlight.current = false
        setBusy(false)
        if (entered.current)
          queueMicrotask(() => {
            if (mounted.current) addButton.current?.focus({ preventScroll: true })
          })
        else {
          node.querySelector<HTMLElement>("h1")?.focus({ preventScroll: true })
          entered.current = true
        }
      }
      return () => {
        mounted.current = false
        generation.current += 1
      }
    },
    [active],
  )
  function announce(message: string) {
    setAnnouncement(message)
  }
  function restoreOpener() {
    setFocusRequest({ kind: "element", element: opener.current })
    setPending(null)
  }
  function focusRow(next: FolderSyncDraft, id: string, reveal = true, catalog = inputs) {
    const blockedBy = getFolderSyncMembership(catalog, next, id).blockedBy
    const targetId =
      blockedBy && getFolderSyncMembership(catalog, next, blockedBy).covered ? blockedBy : id
    setFocusRequest({ kind: "row", id: targetId, reveal })
  }
  async function requestAccess(next: FolderSyncDraft, id: string, catalog = inputs) {
    const protectedId = getFolderSyncMembership(catalog, next, id).blockedBy
    if (!protectedId) return
    const name = catalog.folders.find((folder) => folder.id === protectedId)?.name
    const token = generation.current
    inFlight.current = true
    setBusy(true)
    const retryId = getFolderSyncMembership(catalog, next, protectedId).covered
      ? protectedId
      : id
    if (accessErrorId === retryId) setAccessErrorId(null)
    try {
      const outcome = await actions.requestAccess(protectedId)
      if (!mounted.current || generation.current !== token) return
      const updated = setFolderAccess(next, protectedId, outcome === "granted")
      focusRow(updated, id, true, catalog)
      setDraft(updated)
      announce(`${name}: ${outcome === "granted" ? "access allowed" : "access needed"}.`)
    } catch {
      if (mounted.current && generation.current === token) {
        setAccessErrorId(retryId)
        setFocusRequest({ kind: "access", id: retryId })
      }
    } finally {
      if (mounted.current && generation.current === token) {
        inFlight.current = false
        setBusy(false)
      }
    }
  }
  function addFolder(id: string, catalog = inputs) {
    const folder = catalog.folders.find((entry) => entry.id === id)
    if (!folder) return
    const overlap = getFolderSyncOverlap(catalog, draft, id)
    if (overlap.affectedRoots.length) {
      setPending({ kind: "overlap", folder, workspaceId: overlap.sharedWorkspaceId })
      return
    }
    const membership = getFolderSyncMembership(catalog, draft, id)
    const next = addFolderToDraft(catalog, draft, id)
    setMotionId(null)
    setDraft(next)
    if (membership.covered || membership.excludedBy) focusRow(next, id, true, catalog)
    else setFocusRequest({ kind: "ordinary", id })
    const blocker = catalog.folders.find((entry) => entry.id === membership.blockedBy)
    if (membership.covered && blocker) announce(`${folder.name} is under ${blocker.name}.`)
    else
      announce(
        `${folder.name} ${membership.covered ? "is already on the sync list" : "added"}.`,
      )
    if (!membership.covered) void requestAccess(next, id, catalog)
  }
  async function pickFolder(element: HTMLElement) {
    if (inFlight.current) return
    opener.current = element
    inFlight.current = true
    setBusy(true)
    setPickError(null)
    const token = generation.current
    try {
      const outcome = await actions.pickFolder(inputs.folders)
      if (!mounted.current || generation.current !== token) return
      inFlight.current = false
      setBusy(false)
      if (outcome.kind === "picked") {
        const nextPicked = outcome.changes
          ? {
              additions: [...(pickedFolders?.additions ?? []), ...outcome.changes.additions],
              parentChanges: [
                ...(pickedFolders?.parentChanges ?? []),
                ...outcome.changes.parentChanges,
              ],
            }
          : pickedFolders
        const host = latestHostInputs.current
        setPickedFolders(nextPicked)
        addFolder(outcome.folderId, {
          ...host,
          folders: nextPicked ? mergePickedFolders(host.folders, nextPicked) : host.folders,
        })
      } else setFocusRequest({ kind: "element", element })
    } catch {
      if (mounted.current && generation.current === token) {
        inFlight.current = false
        setBusy(false)
        setPickError(element === addButton.current ? "heading" : "empty")
        setFocusRequest({ kind: "element", element })
      }
    }
  }
  function changeWorkspace(
    row: FolderSyncRow,
    parent: FolderSyncRow | null,
    workspaceId: string,
  ) {
    if (workspaceId === row.workspaceId && (row.assignment === "inherited" || !parent)) return
    opener.current =
      document
        .getElementById(rowId(row.folder.id))
        ?.querySelector<HTMLElement>(".folder-sync-picker") ?? null
    if (row.assignment === "inherited" && parent) {
      setPending({
        kind: "workspace",
        folder: row.folder,
        workspaceId,
        parent: parent.folder,
        follows: row.children.some((child) => child.assignment === "inherited"),
      })
      return
    }
    const workspace = workspaces.get(workspaceId)
    if (workspace) commitWorkspace(row.folder, workspace)
  }
  function commitWorkspace(folder: Folder, workspace: Workspace) {
    setDraft(setFolderWorkspace(inputs, draft, folder.id, workspace.id))
    setPending(null)
    setFocusRequest({ kind: "workspace", id: folder.id })
    announce(`${folder.name} will use ${workspaceLabel(workspace)}.`)
  }
  function remove(folder: Folder, choice: "all" | "keep" = "all") {
    const removal = getFolderSyncRemoval(inputs, draft, folder.id)
    const membership = getFolderSyncMembership(inputs, draft, folder.id)
    const next = removeFolderFromDraft(inputs, draft, folder.id, choice)
    if (accessErrorId && !getFolderSyncMembership(inputs, next, accessErrorId).covered)
      setAccessErrorId(null)
    setDraft(next)
    setPending(null)
    if (choice === "keep" && removal.immediateChildren.length)
      focusRow(next, removal.immediateChildren[0]!.folderId)
    else if (
      membership.rootId !== folder.id &&
      folder.parentId &&
      getFolderSyncMembership(inputs, next, folder.parentId).covered
    )
      focusRow(next, folder.parentId)
    else setFocusRequest({ kind: "add" })
    const count = removal.includedCount - 1
    const subfolders = `${count} ${count === 1 ? "subfolder" : "subfolders"}`
    const result = choice === "keep" ? "kept" : "removed"
    announce(
      `${folder.name} removed.${removal.requiresChoice ? ` ${subfolders} ${result}.` : ""}`,
    )
  }
  function renderRows(
    branches: readonly FolderSyncRow[],
    depth = 0,
    parent: FolderSyncRow | null = null,
  ): ReactNode {
    return branches.map((row) => (
      <li key={row.folder.id}>
        <div
          id={rowId(row.folder.id)}
          tabIndex={-1}
          role="group"
          className="folder-sync-row"
          data-folder-id={row.folder.id}
          style={{ "--folder-depth": depth } as CSSProperties}
          aria-label={`${row.folder.name}, ${row.folder.displayPath}`}
        >
          {!row.blockedBy && row.children.length > 0 && (
            <button
              type="button"
              disabled={busy}
              className="folder-sync-disclosure"
              aria-label={`Subfolders of ${row.folder.name}`}
              aria-expanded={row.expanded}
              aria-controls={`${rowId(row.folder.id)}-children`}
              onClick={(event) => {
                const panel = document.getElementById(`${rowId(row.folder.id)}-children`)
                if (row.expanded && panel?.contains(document.activeElement))
                  event.currentTarget.focus()
                setMotionId(event.detail > 0 ? row.folder.id : null)
                setDraft(setFolderExpanded(draft, row.folder.id, !row.expanded))
              }}
            >
              <ChevronRight
                size={12}
                aria-hidden
                className="folder-sync-chevron"
                data-expanded={row.expanded}
                data-motion={motionId === row.folder.id}
              />
            </button>
          )}
          <Identity
            folder={row.folder}
            blocked={!!row.blockedBy}
            childCount={!row.expanded ? row.children.length : 0}
          />
          <div className="folder-sync-actions">
            {row.blockedBy ? (
              <button
                type="button"
                disabled={busy}
                className="folder-sync-resolve type-footnote"
                aria-label={`Resolve access for ${row.folder.name}`}
                aria-describedby={
                  accessErrorId === row.folder.id ? `${errorId}-access` : undefined
                }
                onClick={() => {
                  void requestAccess(draft, row.folder.id)
                }}
              >
                Resolve access
              </button>
            ) : (
              <WorkspacePicker
                folder={row.folder}
                workspaces={inputs.workspaces}
                value={row.workspaceId}
                explicit={row.assignment === "explicit"}
                disabled={busy}
                onChange={(id) => changeWorkspace(row, parent, id)}
              />
            )}
            <button
              type="button"
              disabled={busy}
              className="folder-sync-remove"
              aria-label={`Remove ${row.folder.name}`}
              onClick={(event) => {
                opener.current = event.currentTarget
                if (getFolderSyncRemoval(inputs, draft, row.folder.id).requiresChoice)
                  setPending({ kind: "remove", folder: row.folder })
                else remove(row.folder)
              }}
            >
              <X size={14} aria-hidden />
            </button>
          </div>
        </div>
        {row.blockedBy && accessErrorId === row.folder.id && (
          <p
            id={`${errorId}-access`}
            className="px-2 pb-2 text-right type-footnote text-system-red-text"
            role="alert"
          >
            Could not resolve folder access. Try Resolve access again.
          </p>
        )}
        {!row.blockedBy && row.children.length > 0 && (
          <div
            id={`${rowId(row.folder.id)}-children`}
            className="folder-sync-children"
            data-expanded={row.expanded}
            data-motion={motionId === row.folder.id}
            inert={!row.expanded}
            aria-hidden={!row.expanded}
          >
            <div>
              <ul>{renderRows(row.children, depth + 1, row)}</ul>
            </div>
          </div>
        )}
      </li>
    ))
  }
  const pendingOverlap =
    pending?.kind === "overlap" ? getFolderSyncOverlap(inputs, draft, pending.folder.id) : null
  const pendingRemoval =
    pending?.kind === "remove" ? getFolderSyncRemoval(inputs, draft, pending.folder.id) : null
  const pendingWorkspaceId =
    pending && "workspaceId" in pending
      ? (pendingOverlap?.sharedWorkspaceId ?? pending.workspaceId)
      : null
  const pendingWorkspace = pendingWorkspaceId ? workspaces.get(pendingWorkspaceId) : undefined
  function summary(ids: readonly { folderId: string; workspaceId: string }[]) {
    return (
      <ul className="folder-sync-confirm-list">
        {ids.map(({ folderId, workspaceId }) => {
          const folder = byId.get(folderId)
          if (!folder) return null
          return (
            <li key={folderId}>
              <div>
                <strong>{folder.name}</strong>
                <span className="type-footnote text-onboarding-muted">
                  {folder.displayPath}
                </span>
              </div>
              <span className="folder-sync-workspace-value">
                <WorkspaceValue workspace={workspaces.get(workspaceId)} />
              </span>
            </li>
          )
        })}
      </ul>
    )
  }
  return (
    <main ref={attachRoot} className="onboarding-shell folder-sync-step">
      <div data-tauri-drag-region className="onboarding-drag-region" />
      <section className="folder-sync-body">
        <header className="folder-sync-heading">
          <h1 tabIndex={-1} className="type-cloud-folder-title">
            Folders to sync to <span className="text-brand">antiburn</span>
          </h1>
          <div className="folder-sync-byline">
            <p className="type-onboarding-body text-onboarding-muted">
              Choose folders and subfolders to include when you start syncing.
            </p>
            <button
              ref={addButton}
              type="button"
              disabled={busy}
              className="folder-sync-add onboarding-secondary type-body"
              aria-describedby={showHeadingPickError ? `${errorId}-pick` : undefined}
              onClick={(event) => {
                void pickFolder(event.currentTarget)
              }}
            >
              <Plus size={14} aria-hidden />
              Add folder
            </button>
          </div>
          {showHeadingPickError && (
            <p
              id={`${errorId}-pick`}
              className="text-right type-footnote text-system-red-text"
              role="alert"
            >
              Could not choose a folder. Try Add folder again.
            </p>
          )}
        </header>
        <ScrollPane
          className="folder-sync-scroll"
          viewportClassName="folder-sync-viewport"
          viewportRef={viewport}
          viewportLabel="Folders to sync and suggestions"
          viewportTabIndex={0}
          bottomEdgeFade
        >
          <div className="folder-sync-lists">
            <section aria-label="Added folders">
              {rows.length ? (
                <ul className="folder-sync-panel">{renderRows(rows)}</ul>
              ) : (
                <div className="folder-sync-empty">
                  <FolderIcon size={20} aria-hidden />
                  <div>
                    <strong className="type-callout">No folders added yet</strong>
                    <p className="type-callout text-onboarding-muted">
                      <button
                        disabled={busy}
                        type="button"
                        aria-describedby={pickError === "empty" ? `${errorId}-pick` : undefined}
                        onClick={(event) => {
                          void pickFolder(event.currentTarget)
                        }}
                        className="folder-sync-inline-add"
                      >
                        Add a folder
                      </button>{" "}
                      {suggestions.length
                        ? "or choose a suggestion below."
                        : "to sync its sessions."}
                    </p>
                    {pickError === "empty" && (
                      <p
                        id={`${errorId}-pick`}
                        className="type-footnote text-system-red-text"
                        role="alert"
                      >
                        Could not choose a folder. Try Add a folder again.
                      </p>
                    )}
                  </div>
                </div>
              )}
            </section>
            {suggestions.length > 0 && (
              <section aria-labelledby="folder-sync-suggested-title">
                <h2 id="folder-sync-suggested-title" className="type-title-3">
                  Suggested
                </h2>
                <ul className="folder-sync-panel">
                  {suggestions.map((folder) => (
                    <li key={folder.id}>
                      <div className="folder-sync-row folder-sync-suggestion">
                        <Identity
                          folder={folder}
                          childCount={
                            inputs.folders.filter(
                              (candidate) => candidate.parentId === folder.id,
                            ).length
                          }
                        />
                        <button
                          type="button"
                          className="folder-sync-suggest-add type-footnote"
                          disabled={busy}
                          aria-label={`Add ${folder.name}`}
                          onClick={(event) => {
                            opener.current = event.currentTarget
                            addFolder(folder.id)
                          }}
                        >
                          <Plus size={12} aria-hidden />
                          Add
                        </button>
                      </div>
                    </li>
                  ))}
                </ul>
              </section>
            )}
          </div>
        </ScrollPane>
      </section>
      <footer className="onboarding-footer">
        <button
          type="button"
          className="onboarding-secondary"
          disabled={busy}
          onClick={actions.onBack}
        >
          Back
        </button>
        <div className="onboarding-actions">
          <button
            type="button"
            className="onboarding-secondary"
            disabled={busy}
            onClick={actions.onContinueLocally}
          >
            Continue locally
          </button>
          {showStartError && (
            <p
              id={`${errorId}-start`}
              className="type-footnote text-system-red-text"
              role="alert"
            >
              Could not confirm folder choices. Try Start syncing again.
            </p>
          )}
          <button
            type="button"
            className="onboarding-primary"
            disabled={busy || ready.length === 0}
            aria-describedby={showStartError ? `${errorId}-start` : undefined}
            onClick={async (event) => {
              if (inFlight.current) return
              const element = event.currentTarget
              const token = generation.current
              inFlight.current = true
              setBusy(true)
              setStartError(false)
              const snapshot = Object.freeze(
                ready.map((folder) => Object.freeze({ ...folder })),
              )
              try {
                await actions.startSync(snapshot)
              } catch {
                if (mounted.current && token === generation.current) {
                  setStartError(true)
                  setFocusRequest({ kind: "element", element })
                }
              } finally {
                if (mounted.current && token === generation.current) {
                  inFlight.current = false
                  setBusy(false)
                }
              }
            }}
          >
            Start syncing
          </button>
        </div>
      </footer>
      <div role="status" aria-live="polite" aria-atomic="true" className="sr-only">
        {announcement}
      </div>
      {pending && (
        <FolderSyncConfirmation
          title={
            pending.kind === "overlap"
              ? `Add ${pending.folder.name}?`
              : pending.kind === "remove"
                ? `Remove ${pending.folder.name}?`
                : `Change ${pending.folder.name}’s workspace?`
          }
          onCancel={restoreOpener}
        >
          {pending.kind === "overlap" && pendingOverlap && (
            <>
              <p>
                The{" "}
                {pendingOverlap.affectedRoots.length === 1
                  ? "subfolder below will"
                  : "subfolders below will"}{" "}
                be listed under {pending.folder.name} and keep{" "}
                {pendingOverlap.affectedRoots.length === 1 ? "its" : "their"} settings.
              </p>
              {summary(pendingOverlap.affectedRoots)}
              <p>You can change these choices before starting sync.</p>
              <div className="folder-sync-confirm-workspace">
                <span>Workspace for {pending.folder.name}</span>
                {pendingOverlap.sharedWorkspaceId ? (
                  <span className="folder-sync-workspace-value">
                    <WorkspaceValue workspace={pendingWorkspace} />
                  </span>
                ) : (
                  <WorkspacePicker
                    folder={pending.folder}
                    workspaces={inputs.workspaces}
                    value={pending.workspaceId}
                    explicit
                    onChange={(workspaceId) => setPending({ ...pending, workspaceId })}
                  />
                )}
              </div>
              <div className="folder-sync-dialog-actions">
                <button type="button" data-dialog-cancel onClick={restoreOpener}>
                  Cancel
                </button>
                <button
                  type="button"
                  className="onboarding-primary"
                  disabled={!pendingWorkspace || !pendingOverlap.affectedRoots.length}
                  onClick={() => {
                    if (!pendingWorkspace) return
                    const next = confirmFolderOverlap(
                      inputs,
                      draft,
                      pending.folder.id,
                      pendingWorkspace.id,
                    )
                    setDraft(next)
                    setPending(null)
                    setMotionId(null)
                    focusRow(next, pending.folder.id)
                    announce(
                      `${pending.folder.name} added. Existing subfolders kept their workspaces.`,
                    )
                    void requestAccess(next, pending.folder.id)
                  }}
                >
                  Add {pending.folder.name}
                </button>
              </div>
            </>
          )}
          {pending.kind === "remove" && pendingRemoval && (
            <>
              <p>
                You’re removing {pending.folder.name}. Keep all its subfolders on the sync list
                with their current workspaces, or remove them all.
              </p>
              {summary(pendingRemoval.immediateChildren)}
              <div className="folder-sync-dialog-actions">
                <button type="button" data-dialog-cancel onClick={restoreOpener}>
                  Cancel
                </button>
                <button type="button" onClick={() => remove(pending.folder, "all")}>
                  Remove all
                </button>
                <button
                  type="button"
                  className="onboarding-primary"
                  onClick={() => remove(pending.folder, "keep")}
                >
                  Keep all subfolders
                </button>
              </div>
            </>
          )}
          {pending.kind === "workspace" && (
            <>
              {pendingWorkspace ? (
                <p>
                  {pending.folder.name} will use{" "}
                  <strong>{workspaceLabel(pendingWorkspace)}</strong> and stop inheriting its
                  workspace from {pending.parent.name}.
                </p>
              ) : (
                <p>
                  This workspace is no longer available. Cancel and choose another workspace.
                </p>
              )}
              {pendingWorkspace && pending.follows && (
                <p>
                  Subfolders that follow {pending.folder.name} will also use{" "}
                  {workspaceLabel(pendingWorkspace)}.
                </p>
              )}
              <div className="folder-sync-dialog-actions">
                <button type="button" data-dialog-cancel onClick={restoreOpener}>
                  Cancel
                </button>
                {pendingWorkspace && (
                  <button
                    type="button"
                    className="onboarding-primary"
                    onClick={() => commitWorkspace(pending.folder, pendingWorkspace)}
                  >
                    Use {workspaceLabel(pendingWorkspace)}
                  </button>
                )}
              </div>
            </>
          )}
        </FolderSyncConfirmation>
      )}
      <span
        hidden
        ref={(node) => {
          if (!node) return
          latestHostInputs.current = hostInputs
          const request = focusRequest
          if (!request || pending || busy) return
          setFocusRequest(null)
          const row = "id" in request ? document.getElementById(rowId(request.id)) : null
          let target: HTMLElement | null = addButton.current
          if (request.kind === "element")
            target = request.element?.isConnected ? request.element : addButton.current
          else if (request.kind === "workspace")
            target = row?.querySelector<HTMLElement>(".folder-sync-picker") ?? addButton.current
          else if (request.kind === "access") {
            row?.scrollIntoView?.({ block: "nearest" })
            target =
              row?.querySelector<HTMLElement>(".folder-sync-resolve") ?? addButton.current
          } else if (request.kind === "row") {
            target = row
            if (request.reveal) row?.scrollIntoView?.({ block: "nearest" })
          } else if (request.kind === "ordinary") {
            const bounds = viewport.current?.getBoundingClientRect()
            const fits = (element: HTMLElement) => {
              const rect = element.getBoundingClientRect()
              return !!bounds && rect.top >= bounds.top && rect.bottom <= bounds.bottom - 24
            }
            target =
              row && fits(row)
                ? row
                : ([
                    ...(root.current?.querySelectorAll<HTMLElement>(
                      ".folder-sync-suggest-add",
                    ) ?? []),
                  ].find(fits) ?? addButton.current)
          }
          target?.focus({ preventScroll: true })
        }}
      />
    </main>
  )
}

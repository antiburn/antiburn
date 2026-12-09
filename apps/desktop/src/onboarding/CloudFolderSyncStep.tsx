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
  type RefObject,
} from "react"
import { siGithub } from "simple-icons"
import { Tooltip, TooltipPortalContext } from "../components/presentation/Tooltip"
import { ScrollPane } from "../components/ui/ScrollPane"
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
  return workspace.kind === "team" && workspace.label.trim().toLowerCase() === "personal"
    ? `${workspace.label} (Team)`
    : workspace.label
}
function WorkspaceValue({ workspace }: { workspace: Workspace }) {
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
  const selectedLabel = selected
    ? `${workspaceLabel(selected)}${selected.unavailableReason ? " (access needed)" : ""}`
    : "Choose workspace"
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
            aria-label={`Workspace for ${folder.name}, ${selectedLabel}`}
            title={selectedLabel}
            onPointerDown={(event) => {
              pointerOpen.current =
                event.pointerType === "mouse" && event.button === 0 && !event.ctrlKey
            }}
            onKeyDown={() => {
              pointerOpen.current = false
            }}
          >
            {selected && !selected.unavailableReason ? (
              <WorkspaceValue workspace={selected} />
            ) : (
              <span>{selectedLabel}</span>
            )}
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
            ref={(node) => {
              if (!node) return
              queueMicrotask(() => {
                if (!node.isConnected) return
                const option =
                  node.querySelector<HTMLElement>(
                    '[data-folder-workspace-option][data-state="checked"]:not([data-disabled])',
                  ) ??
                  node.querySelector<HTMLElement>(
                    "[data-folder-workspace-option]:not([data-disabled])",
                  )
                option?.focus({ preventScroll: true })
              })
              const dismiss = () => setMenu(null)
              document.addEventListener("scroll", dismiss, true)
              return () => document.removeEventListener("scroll", dismiss, true)
            }}
            onCloseAutoFocus={(event) => {
              const dialog = document.querySelector<HTMLDialogElement>("dialog[open]")
              if (dialog && !dialog.contains(trigger.current)) {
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
                  disabled={!!workspace.unavailableReason}
                  onSelect={() => onChange(workspace.id)}
                  className="ui-menu-item folder-sync-option"
                  data-folder-workspace-option
                >
                  {workspace.unavailableReason ? (
                    <span>{workspaceLabel(workspace)} (access needed)</span>
                  ) : (
                    <WorkspaceValue workspace={workspace} />
                  )}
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
function Confirmation({
  title,
  onCancel,
  children,
}: {
  title: string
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
        {children}
      </TooltipPortalContext>
    </dialog>
  )
}
const countScope =
  "Counts show local sessions active in the last 30 days. Collapsed folders include subfolders."

function Identity({
  folder,
  blocked = false,
  childCount = 0,
  includeSubfolders = childCount > 0,
}: {
  folder: Folder
  blocked?: boolean
  childCount?: number
  includeSubfolders?: boolean
}) {
  const Icon = blocked ? FolderLock : folder.kind === "repository" ? FolderGit2 : FolderIcon
  const counts = folder.counts
  const sessionCount = folder.sessionCount
  let sessionLabel: string | undefined
  if (sessionCount) {
    const count = includeSubfolders ? sessionCount.subtree : sessionCount.exact
    if (sessionCount.status !== "lower-bound" || count > 0) {
      sessionLabel = `${count} ${count === 1 ? "session" : "sessions"}`
      if (sessionCount.status === "last-checked") sessionLabel += " (last checked)"
      if (sessionCount.status === "lower-bound") sessionLabel = `At least ${sessionLabel}`
    }
  } else if (counts?.sessions !== undefined) {
    sessionLabel = `${counts.sessions} ${counts.sessions === 1 ? "session" : "sessions"}`
  }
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
            {sessionLabel && (
              <span aria-description={countScope}>
                <MessageSquare size={12} aria-hidden />
                {sessionLabel}
              </span>
            )}
            {!!counts?.clones && (
              <span>
                <GitBranch size={12} aria-hidden />
                {counts.clones} {counts.clones === 1 ? "clone" : "clones"}
              </span>
            )}
            {counts?.worktrees !== undefined && (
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
  | {
      kind: "add" | "overlap"
      folder: Folder
      workspaceId: string | null
      catalog: FolderSyncInputs
    }
  | { kind: "approve"; folder: Folder; workspaceId: string }
  | { kind: "remove"; folder: Folder }
  | {
      kind: "workspace"
      folder: Folder
      workspaceId: string
      parent: Folder | null
      follows: boolean
    }
type FocusRequest =
  | { kind: "row"; id: string; reveal: boolean }
  | { kind: "workspace"; id: string }
  | { kind: "element"; element: HTMLElement | null }
  | { kind: "ordinary"; id: string }
  | { kind: "add" }
  | { kind: "start" }

/** Durable saves return a revision only for the edit that the desktop committed. */
export type FolderSyncEditorConfirmation = {
  revision: string
  available: boolean
  needsApprovalIds: readonly string[]
  save(
    draft: FolderSyncDraft,
    revision: string,
    reapproveFolderId?: string,
  ): Promise<
    { revision: string; saved: FolderSyncSeed } | { message: string; conflict?: boolean }
  >
}

/** Own an in-memory draft. Keep this mounted when inactive to retain choices and scroll position. */
export function CloudFolderSyncStep({
  inputs: hostInputs,
  seed,
  actions,
  active = true,
  settings = false,
  confirmation,
  notice,
  addFolderButton,
}: {
  inputs: FolderSyncInputs
  seed?: FolderSyncSeed
  actions: FolderSyncActions
  active?: boolean
  settings?: boolean
  confirmation?: FolderSyncEditorConfirmation
  notice?: ReactNode
  addFolderButton?: RefObject<HTMLButtonElement | null>
}) {
  const [pickedCatalog, setPickedCatalog] = useState<readonly Folder[] | null>(null)
  const inputs = pickedCatalog ? { ...hostInputs, folders: pickedCatalog } : hostInputs
  const [draft, setDraft] = useState(() => createFolderSyncDraft(inputs, seed))
  const [revision, setRevision] = useState(confirmation?.revision)
  const [pending, setPending] = useState<Pending | null>(null)
  const [busy, setBusy] = useState(false)
  const [saveError, setSaveError] = useState<{ message: string; conflict?: boolean } | null>(
    null,
  )
  const [announcement, setAnnouncement] = useState("")
  const startButton = useRef<HTMLButtonElement | null>(null)
  const mounted = useRef(false),
    inFlight = useRef(false),
    entered = useRef(false)
  const generation = useRef(0)
  const root = useRef<HTMLElement | null>(null)
  const viewport = useRef<HTMLDivElement | null>(null)
  const internalAddButton = useRef<HTMLButtonElement | null>(null)
  const addButton = addFolderButton ?? internalAddButton
  const opener = useRef<HTMLElement | null>(null)
  const [focusRequest, setFocusRequest] = useState<FocusRequest | null>(null)
  const [motionId, setMotionId] = useState<string | null>(null)
  const rows = getFolderSyncRows(inputs, draft),
    suggestions = getFolderSyncSuggestions(inputs, draft),
    ready = getFolderSyncReady(inputs, draft)
  const byId = new Map(inputs.folders.map((folder) => [folder.id, folder]))
  const workspaces = new Map(inputs.workspaces.map((workspace) => [workspace.id, workspace]))
  const available = confirmation?.available ?? true
  const canChooseWorkspace = inputs.workspaces.some((item) => !item.unavailableReason)
  const rowId = (id: string) => `folder-sync-row-${encodeURIComponent(id)}`
  if (settings && !pending && !busy && !saveError && revision !== confirmation?.revision) {
    setRevision(confirmation?.revision)
    setDraft({ ...createFolderSyncDraft(inputs, seed), expansion: draft.expansion })
  }
  const attachRoot = useCallback(
    (node: HTMLElement | null) => {
      root.current = node
      if (!node) return
      mounted.current = active
      if (active) {
        inFlight.current = false
        setBusy(false)
        if (!settings) {
          const token = generation.current
          if (entered.current)
            queueMicrotask(() => {
              if (mounted.current && token === generation.current)
                addButton.current?.focus({ preventScroll: true })
            })
          else {
            node.querySelector<HTMLElement>("h1")?.focus({ preventScroll: true })
            queueMicrotask(() => {
              if (mounted.current && token === generation.current) entered.current = true
            })
          }
        }
      }
      return () => {
        mounted.current = false
        generation.current += 1
      }
    },
    [active, addButton, settings],
  )
  function announce(message: string) {
    setAnnouncement(message)
  }
  function restoreOpener() {
    if (inFlight.current) return
    setFocusRequest({ kind: "element", element: opener.current })
    setPending(null)
    setSaveError(null)
  }
  async function confirm(
    next: FolderSyncDraft,
    afterSave: () => void,
    reapproveFolderId?: string,
  ) {
    if (!confirmation || !revision || inFlight.current) return
    const token = generation.current
    inFlight.current = true
    setBusy(true)
    setSaveError(null)
    try {
      const result = await confirmation.save(next, revision, reapproveFolderId)
      if (!mounted.current || generation.current !== token) return
      if ("message" in result) setSaveError(result)
      else {
        setRevision(result.revision)
        setDraft({ ...createFolderSyncDraft(inputs, result.saved), expansion: next.expansion })
        afterSave()
      }
    } catch {
      if (mounted.current && generation.current === token)
        setSaveError({ message: "Could not save folder choices. Try again." })
    } finally {
      if (mounted.current && generation.current === token) {
        inFlight.current = false
        setBusy(false)
        if (!settings && document.activeElement === document.body)
          setFocusRequest({ kind: "start" })
      }
    }
  }
  function applyEdit(next: FolderSyncDraft, afterSave: () => void) {
    if (settings) void confirm(next, afterSave)
    else {
      setDraft(next)
      afterSave()
    }
  }
  function reloadSaved() {
    if (!confirmation) return
    setRevision(confirmation.revision)
    setDraft({ ...createFolderSyncDraft(inputs, seed), expansion: draft.expansion })
    restoreOpener()
    if (!settings) setFocusRequest({ kind: "start" })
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
    try {
      const outcome = await actions.requestAccess(protectedId)
      if (!mounted.current || generation.current !== token) return
      const updated = confirmation
        ? next
        : setFolderAccess(next, protectedId, outcome === "granted")
      focusRow(updated, id, true, catalog)
      setDraft(updated)
      announce(`${name}: ${outcome === "granted" ? "access allowed" : "access needed"}.`)
    } catch {
      if (mounted.current && generation.current === token) {
        focusRow(next, id, true, catalog)
        announce(`Could not resolve access for ${name}. Try Resolve access again.`)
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
      const workspace = workspaces.get(overlap.sharedWorkspaceId ?? "")
      setPending({
        kind: "overlap",
        folder,
        catalog,
        workspaceId: workspace?.unavailableReason ? null : (workspace?.id ?? null),
      })
      return
    }
    const membership = getFolderSyncMembership(catalog, draft, id)
    if (settings && !membership.covered) {
      setPending({ kind: "add", folder, workspaceId: null, catalog })
      return
    }
    const next = addFolderToDraft(catalog, draft, id)
    setMotionId(null)
    setDraft(next)
    if (membership.covered || membership.excludedBy) focusRow(next, id, true, catalog)
    else setFocusRequest({ kind: "ordinary", id })
    if (membership.covered && membership.blockedBy)
      announce(`${folder.name} is under ${byId.get(membership.blockedBy)!.name}.`)
    else
      announce(
        `${folder.name} ${membership.covered ? "is already on the sync list" : "added"}.`,
      )
    if (!membership.covered && !confirmation) void requestAccess(next, id, catalog)
  }
  async function pickFolder(element: HTMLElement) {
    if (inFlight.current) return
    opener.current = element
    inFlight.current = true
    setBusy(true)
    const token = generation.current
    try {
      const outcome = await actions.pickFolder(inputs.folders)
      if (!mounted.current || generation.current !== token) return
      inFlight.current = false
      setBusy(false)
      if (outcome.kind === "picked") {
        if (outcome.folders && !confirmation) setPickedCatalog(outcome.folders)
        addFolder(
          outcome.folderId,
          outcome.folders ? { ...inputs, folders: outcome.folders } : inputs,
        )
      } else setFocusRequest({ kind: "element", element })
    } catch {
      if (mounted.current && generation.current === token) {
        inFlight.current = false
        setBusy(false)
        announce("Could not choose a folder. Try Add folder again.")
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
    if (settings || (row.assignment === "inherited" && parent)) {
      setPending({
        kind: "workspace",
        folder: row.folder,
        workspaceId,
        parent: row.assignment === "inherited" ? (parent?.folder ?? null) : null,
        follows: row.children.some((child) => child.assignment === "inherited"),
      })
      return
    }
    commitWorkspace(row.folder, workspaceId)
  }
  function commitWorkspace(folder: Folder, workspaceId: string) {
    applyEdit(setFolderWorkspace(inputs, draft, folder.id, workspaceId), () => {
      setPending(null)
      setFocusRequest({ kind: "workspace", id: folder.id })
      announce(`${folder.name} will use ${workspaceLabel(workspaces.get(workspaceId)!)}.`)
    })
  }
  function remove(folder: Folder, choice: "all" | "keep" = "all") {
    const removal = getFolderSyncRemoval(inputs, draft, folder.id)
    const membership = getFolderSyncMembership(inputs, draft, folder.id)
    const next = removeFolderFromDraft(inputs, draft, folder.id, choice)
    applyEdit(next, () => {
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
      announce(
        `${folder.name} removed.${removal.requiresChoice ? ` ${Math.max(0, removal.includedCount - 1)} subfolders ${choice === "keep" ? "kept" : "removed"}.` : ""}`,
      )
    })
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
            includeSubfolders={!row.expanded && row.children.length > 0}
          />
          <div className="folder-sync-actions">
            {row.blockedBy ? (
              <button
                type="button"
                disabled={busy}
                className="folder-sync-resolve type-footnote"
                aria-label={`Resolve access for ${row.folder.name}`}
                onClick={() => {
                  void requestAccess(draft, row.folder.id)
                }}
              >
                Resolve access
              </button>
            ) : (
              <div className="min-w-0">
                <WorkspacePicker
                  folder={row.folder}
                  workspaces={inputs.workspaces}
                  value={row.workspaceId}
                  explicit={row.assignment === "explicit"}
                  disabled={busy || !canChooseWorkspace}
                  onChange={(id) => changeWorkspace(row, parent, id)}
                />
                {settings && confirmation?.needsApprovalIds.includes(row.folder.id) && (
                  <button
                    type="button"
                    disabled={
                      busy ||
                      !available ||
                      !workspaces.has(row.workspaceId) ||
                      !!workspaces.get(row.workspaceId)?.unavailableReason
                    }
                    className="folder-sync-resolve type-footnote"
                    aria-label={`Review sync for ${row.folder.name}`}
                    onClick={(event) => {
                      opener.current = event.currentTarget
                      setPending({
                        kind: "approve",
                        folder: row.folder,
                        workspaceId: row.workspaceId,
                      })
                    }}
                  >
                    Review sync
                  </button>
                )}
              </div>
            )}
            <button
              type="button"
              disabled={busy}
              className="folder-sync-remove"
              aria-label={`Remove ${row.folder.name}`}
              onClick={(event) => {
                opener.current = event.currentTarget
                if (
                  settings ||
                  getFolderSyncRemoval(inputs, draft, row.folder.id).requiresChoice
                )
                  setPending({ kind: "remove", folder: row.folder })
                else remove(row.folder)
              }}
            >
              <X size={14} aria-hidden />
            </button>
          </div>
        </div>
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
    pending?.kind === "overlap"
      ? getFolderSyncOverlap(pending.catalog, draft, pending.folder.id)
      : null
  const pendingRemoval =
    pending?.kind === "remove" ? getFolderSyncRemoval(inputs, draft, pending.folder.id) : null
  const pendingWorkspace =
    pending && "workspaceId" in pending ? workspaces.get(pending.workspaceId ?? "") : undefined
  const addConfirmation =
    pending && (pending.kind === "overlap" || pending.kind === "add") && pendingWorkspace
      ? (pending.kind === "overlap" ? confirmFolderOverlap : addFolderToDraft)(
          pending.catalog,
          draft,
          pending.folder.id,
          pendingWorkspace.id,
        )
      : null
  const canConfirmWorkspace =
    !busy &&
    available &&
    !!pendingWorkspace &&
    !pendingWorkspace.unavailableReason &&
    !saveError?.conflict
  const cancelDialog = (
    <button type="button" disabled={busy} data-dialog-cancel onClick={restoreOpener}>
      Cancel
    </button>
  )
  function summary(ids: readonly { folderId: string; workspaceId: string }[]) {
    return (
      <ul className="folder-sync-confirm-list">
        {ids.map(({ folderId, workspaceId }) => (
          <li key={folderId}>
            <div>
              <strong>{byId.get(folderId)?.name ?? "Unavailable folder"}</strong>
              <span className="type-footnote text-onboarding-muted">
                {byId.get(folderId)?.displayPath}
              </span>
            </div>
            <span className="folder-sync-workspace-value">
              {workspaces.get(workspaceId)?.label ?? "Workspace unavailable"}
            </span>
          </li>
        ))}
      </ul>
    )
  }
  const Root = settings ? "div" : "main"
  const list = (
    <div className="folder-sync-lists">
      <p className="type-callout text-onboarding-muted">
        {countScope} Only supported Codex logs include file changes.
      </p>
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
                  disabled={busy || !canChooseWorkspace}
                  type="button"
                  onClick={(event) => {
                    void pickFolder(event.currentTarget)
                  }}
                  className="folder-sync-inline-add"
                >
                  Add a folder
                </button>{" "}
                {suggestions.length ? "or choose a suggestion below." : "to sync its sessions."}
              </p>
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
                      inputs.folders.filter((candidate) => candidate.parentId === folder.id)
                        .length
                    }
                  />
                  <button
                    type="button"
                    className="folder-sync-suggest-add type-footnote"
                    disabled={busy || !canChooseWorkspace}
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
  )
  return (
    <Root
      ref={attachRoot}
      hidden={!active}
      className={
        active
          ? settings
            ? "folder-sync-step"
            : "onboarding-shell folder-sync-step"
          : "hidden!"
      }
    >
      {!settings && <div data-tauri-drag-region className="onboarding-drag-region" />}
      <section className={settings ? "grid gap-2" : "folder-sync-body"}>
        <header className="folder-sync-heading">
          {!settings && (
            <h1 tabIndex={-1} className="type-cloud-folder-title">
              Folders to sync to <span className="text-brand">antiburn</span>
            </h1>
          )}
          <div className="folder-sync-byline">
            {settings ? (
              <div>
                <h2 className="type-body text-label">Cloud folders</h2>
                <p className="type-footnote text-label-secondary">Choose folders to sync.</p>
              </div>
            ) : (
              <p className="type-onboarding-body text-onboarding-muted">
                {confirmation
                  ? "Sync full sessions from approved folders and matching Git checkouts, starting with the last 30 days."
                  : "Choose folders and subfolders to include when you start syncing."}
              </p>
            )}
            <button
              ref={addButton}
              type="button"
              disabled={busy || !canChooseWorkspace}
              className={
                settings
                  ? "ui-push-button shrink-0"
                  : "folder-sync-add onboarding-secondary type-body"
              }
              onClick={(event) => void pickFolder(event.currentTarget)}
            >
              <Plus size={14} aria-hidden />
              Add folder
            </button>
          </div>
        </header>
        {notice}
        {settings ? (
          list
        ) : (
          <ScrollPane
            className="folder-sync-scroll"
            viewportClassName="folder-sync-viewport"
            viewportRef={viewport}
            viewportLabel="Folders to sync and suggestions"
            viewportTabIndex={0}
            bottomEdgeFade
          >
            {list}
          </ScrollPane>
        )}
      </section>
      {!settings && (
        <footer className="onboarding-footer">
          <button
            type="button"
            className="onboarding-secondary"
            disabled={busy}
            onClick={actions.onBack}
          >
            Back
          </button>
          {saveError && (
            <div className="type-callout text-system-red-text" role="alert">
              {saveError.message}
              {saveError.conflict && (
                <button className="onboarding-secondary" onClick={reloadSaved}>
                  Reload saved folders
                </button>
              )}
            </div>
          )}
          <div className="onboarding-actions">
            <button
              type="button"
              className="onboarding-secondary"
              disabled={busy}
              onClick={actions.onContinueLocally}
            >
              Continue locally
            </button>
            <button
              ref={startButton}
              type="button"
              className="onboarding-primary"
              disabled={busy || !available || ready.length === 0 || saveError?.conflict}
              onClick={async () => {
                if (inFlight.current) return
                if (confirmation) {
                  await confirm(draft, () => {})
                  return
                }
                const token = generation.current
                inFlight.current = true
                setBusy(true)
                const snapshot = Object.freeze(
                  ready.map((folder) => Object.freeze({ ...folder })),
                )
                try {
                  await actions.startSync?.(snapshot)
                } catch {
                  if (mounted.current && token === generation.current)
                    announce("Could not confirm folder choices. Try Start syncing again.")
                } finally {
                  inFlight.current = false
                  if (mounted.current && token === generation.current) setBusy(false)
                }
              }}
            >
              Start syncing
            </button>
          </div>
        </footer>
      )}
      <div role="status" aria-live="polite" aria-atomic="true" className="sr-only">
        {announcement}
      </div>
      {pending && (
        <Confirmation
          title={
            pending.kind === "approve"
              ? `Sync ${pending.folder.name}?`
              : pending.kind === "overlap" || pending.kind === "add"
                ? `Add ${pending.folder.name}?`
                : pending.kind === "remove"
                  ? `Remove ${pending.folder.name}?`
                  : `Change ${pending.folder.name}’s workspace?`
          }
          onCancel={restoreOpener}
        >
          {settings &&
            pending.kind !== "remove" &&
            pending.workspaceId !== null &&
            confirmation && (
              <p>
                This sends full matching sessions to{" "}
                {workspaces.get(pending.workspaceId)?.label ?? "the selected workspace"}.
                Matching Git checkouts can also sync. New approvals include the last 30 days of
                activity.
              </p>
            )}
          {pending.kind === "approve" && (
            <>
              <div className="folder-sync-dialog-actions">
                {cancelDialog}
                <button
                  type="button"
                  className="onboarding-primary"
                  disabled={!canConfirmWorkspace}
                  onClick={() =>
                    void confirm(
                      draft,
                      () => {
                        setPending(null)
                        setFocusRequest({ kind: "workspace", id: pending.folder.id })
                      },
                      pending.folder.id,
                    )
                  }
                >
                  Sync folder
                </button>
              </div>
            </>
          )}
          {(pending.kind === "add" || (pending.kind === "overlap" && pendingOverlap)) && (
            <>
              {pendingOverlap && (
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
                </>
              )}
              <div className="folder-sync-confirm-workspace">
                <span>Workspace for {pending.folder.name}</span>
                {!settings &&
                pendingOverlap?.sharedWorkspaceId &&
                pendingWorkspace &&
                !pendingWorkspace.unavailableReason ? (
                  <span className="folder-sync-workspace-value">
                    <WorkspaceValue workspace={pendingWorkspace} />
                  </span>
                ) : (
                  <WorkspacePicker
                    folder={pending.folder}
                    workspaces={inputs.workspaces}
                    value={pending.workspaceId}
                    explicit
                    disabled={busy || !!saveError?.conflict}
                    onChange={(workspaceId) => setPending({ ...pending, workspaceId })}
                  />
                )}
              </div>
              {settings && addConfirmation && (
                <p>
                  Includes the known subfolders of {pending.folder.name}. You can change their
                  choices after adding the folder.
                </p>
              )}
              <div className="folder-sync-dialog-actions">
                {cancelDialog}
                <button
                  type="button"
                  className="onboarding-primary"
                  disabled={!canConfirmWorkspace}
                  onClick={() => {
                    if (!addConfirmation) return
                    applyEdit(addConfirmation, () => {
                      setPending(null)
                      setMotionId(null)
                      focusRow(addConfirmation, pending.folder.id)
                      announce(`${pending.folder.name} added.`)
                      if (!confirmation) void requestAccess(addConfirmation, pending.folder.id)
                    })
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
                {pendingRemoval.requiresChoice
                  ? `Keep all subfolders of ${pending.folder.name} with their current workspaces, or remove them all.`
                  : `Stop syncing ${pending.folder.name}${pendingRemoval.includedCount > 1 ? " and its subfolders" : ""}?`}
              </p>
              {pendingRemoval.requiresChoice && summary(pendingRemoval.immediateChildren)}
              <div className="folder-sync-dialog-actions">
                {cancelDialog}
                <button
                  type="button"
                  disabled={busy || !!saveError?.conflict}
                  onClick={() => remove(pending.folder, "all")}
                >
                  {pendingRemoval.requiresChoice ? "Remove all" : "Remove folder"}
                </button>
                {pendingRemoval.requiresChoice && (
                  <button
                    type="button"
                    className="onboarding-primary"
                    disabled={busy || !!saveError?.conflict}
                    onClick={() => remove(pending.folder, "keep")}
                  >
                    Keep all subfolders
                  </button>
                )}
              </div>
            </>
          )}
          {pending.kind === "workspace" && (
            <>
              <p>
                {pending.folder.name} will use{" "}
                <strong>
                  {workspaces.get(pending.workspaceId)?.label ?? "an unavailable workspace"}
                </strong>
                {pending.parent &&
                  ` and stop inheriting its workspace from ${pending.parent.name}`}
                .
              </p>
              {pending.follows && (
                <p>
                  Subfolders that follow {pending.folder.name} will also use{" "}
                  {workspaces.get(pending.workspaceId)?.label ?? "an unavailable workspace"}.
                </p>
              )}
              <div className="folder-sync-dialog-actions">
                {cancelDialog}
                <button
                  type="button"
                  className="onboarding-primary"
                  disabled={!canConfirmWorkspace}
                  onClick={() => commitWorkspace(pending.folder, pending.workspaceId)}
                >
                  Use {workspaces.get(pending.workspaceId)?.label ?? "workspace"}
                </button>
              </div>
            </>
          )}
          {settings && saveError && (
            <div className="type-callout text-system-red-text" role="alert">
              {saveError.message}
              {saveError.conflict && (
                <button className="ui-push-button" onClick={reloadSaved}>
                  Reload saved folders
                </button>
              )}
            </div>
          )}
        </Confirmation>
      )}
      <span
        hidden
        ref={() => {
          const request = focusRequest
          if (!request || pending || busy) return
          setFocusRequest(null)
          const row = "id" in request ? document.getElementById(rowId(request.id)) : null
          let target: HTMLElement | null = addButton.current
          if (request.kind === "start") target = startButton.current
          else if (request.kind === "element")
            target = request.element?.isConnected ? request.element : addButton.current
          else if (request.kind === "workspace")
            target = row?.querySelector<HTMLElement>(".folder-sync-picker") ?? addButton.current
          else if (request.kind === "row") {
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
    </Root>
  )
}

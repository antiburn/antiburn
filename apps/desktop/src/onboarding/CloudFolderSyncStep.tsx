import * as DropdownMenu from "@radix-ui/react-dropdown-menu"
import {
  Check,
  ChevronDown,
  ChevronRight,
  Folder as FolderIcon,
  Info,
  Plus,
  User,
  Users,
  X,
} from "lucide-react"
import {
  Component,
  useCallback,
  useContext,
  useId,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
  type RefObject,
} from "react"
import { MiddleTruncatedPath } from "../components/presentation/MiddleTruncatedPath"
import { Tooltip, TooltipPortalContext } from "../components/presentation/Tooltip"
import { ScrollPane } from "../components/ui/ScrollPane"
import { folderSyncUploadScope, savedFolderRevision } from "../lib/cloudFolderSync"
import { FolderSyncIdentity } from "./FolderSyncIdentity"
import { mergePickedFolders } from "./folderSyncCatalog"
import {
  resolveReviewAccess,
  reviewMatchesCatalog,
  reviewRows,
  startFolderReview,
  type FolderReview,
} from "./folderSyncReview"
import {
  addFolderToDraft,
  confirmFolderOverlap,
  createFolderSyncDraft,
  folderAccessState,
  getFolderSyncMembership,
  getFolderSyncOverlap,
  getFolderSyncReady,
  getFolderSyncRemoval,
  getFolderSyncRows,
  getFolderSyncSuggestions,
  getFolderSyncWorkspace,
  getFolderSyncWorktreeDuplicates,
  getReviewedFolderAssignments,
  getSuggestedCheckouts,
  isFolderAncestor,
  omitRedundantWorktreeReviews,
  removeFolderFromDraft,
  reviewAccessibleBranch,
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
/** Show the complete name in a tooltip when the pill has too little space. */
function WorkspaceChangeName({ name, icon }: { name: string; icon: ReactNode }) {
  return (
    <Tooltip label={<span className="wrap-anywhere">{name}</span>} keepOpenOnFocus>
      <span tabIndex={0} className="folder-sync-change-name type-body">
        {icon}
        <MiddleTruncatedPath displayPath={name} />
      </span>
    </Tooltip>
  )
}
/** Keep the menu and tooltip in the current dialog's top layer. */
function WorkspacePicker({
  folder,
  workspaces,
  value,
  explicit,
  onChange,
  active = true,
  disabled = false,
  parentWorkspace,
}: {
  folder: Folder
  workspaces: readonly Workspace[]
  value: string | null
  explicit: boolean
  onChange: (value: string, trigger: HTMLButtonElement | null) => void
  active?: boolean
  disabled?: boolean
  parentWorkspace?: { id: string; folderName: string } | undefined
}) {
  const [menuOpen, setMenuOpen] = useState(false)
  if (!active && menuOpen) setMenuOpen(false)
  const container = useContext(TooltipPortalContext)
  const trigger = useRef<HTMLButtonElement>(null)
  const inheritedWorkspaceName = useRef<HTMLSpanElement>(null)
  const badgeName = useRef<HTMLSpanElement>(null)
  const tabTarget = useRef<HTMLElement | null>(null)
  const selected = workspaces.find((workspace) => workspace.id === value)
  const pinnedToParentDestination = explicit && parentWorkspace?.id === value
  const selectedOption =
    value === null
      ? ""
      : !explicit && parentWorkspace?.id === value
        ? "follow-parent"
        : `workspace:${value}`
  const options = workspaces.flatMap((workspace) => {
    const followsParent = workspace.id === parentWorkspace?.id
    const option = { workspace, followsParent }
    // A saved override and the parent rule can point to the same workspace.
    return followsParent && pinnedToParentDestination
      ? [{ workspace, followsParent: false }, option]
      : [option]
  })
  const selectedLabel = selected
    ? `${workspaceLabel(selected)}${selected.unavailableReason ? " (access needed)" : ""}`
    : value === null
      ? "Choose workspace"
      : "Workspace unavailable"
  const attachMenu = useCallback((node: HTMLDivElement | null) => {
    if (!node) return
    let attached = true
    queueMicrotask(() => {
      if (!attached || !node.isConnected) return
      const option =
        node.querySelector<HTMLElement>(
          '[data-folder-workspace-option][data-state="checked"]:not([data-disabled])',
        ) ??
        node.querySelector<HTMLElement>("[data-folder-workspace-option]:not([data-disabled])")
      option?.focus({ preventScroll: true })
    })
    const dismiss = () => setMenuOpen(false)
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
      <DropdownMenu.Root open={menuOpen} onOpenChange={setMenuOpen} modal={false}>
        <DropdownMenu.Trigger asChild>
          <button
            ref={trigger}
            type="button"
            disabled={!active || disabled}
            className="folder-sync-picker type-footnote rounded-control"
            aria-label={`Workspace for ${folder.name}, ${selectedLabel}`}
            title={selectedLabel}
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
            sideOffset={4}
            align="end"
            collisionPadding={8}
            collisionBoundary={container ?? undefined}
            ref={attachMenu}
            onCloseAutoFocus={(event) => {
              const button = trigger.current
              const nextControl = tabTarget.current
              tabTarget.current = null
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
              if (nextControl?.isConnected) {
                event.preventDefault()
                nextControl.focus()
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
              setMenuOpen(false)
            }}
          >
            <DropdownMenu.RadioGroup value={selectedOption}>
              {options.map(({ workspace, followsParent }) => {
                const workspaceName = workspaceLabel(workspace)
                const optionValue = followsParent
                  ? "follow-parent"
                  : `workspace:${workspace.id}`
                const parentName = followsParent ? parentWorkspace?.folderName : undefined
                const relationship =
                  parentName === undefined ? undefined : `Follows "${parentName}"`
                const destination = workspace.unavailableReason
                  ? `${workspaceName} (access needed)`
                  : workspaceName
                const Icon = workspace.kind === "team" ? Users : User
                const option = (
                  <DropdownMenu.RadioItem
                    key={optionValue}
                    value={optionValue}
                    disabled={!!workspace.unavailableReason}
                    onSelect={() => {
                      if (!pinnedToParentDestination || optionValue !== selectedOption)
                        onChange(workspace.id, trigger.current)
                    }}
                    textValue={destination}
                    className="ui-menu-item folder-sync-option"
                    aria-label={destination}
                    aria-description={relationship}
                    data-folder-workspace-option
                  >
                    {workspace.unavailableReason ? (
                      <span aria-hidden />
                    ) : (
                      <Icon size={14} aria-hidden />
                    )}
                    <span className="folder-sync-option-label">
                      <span
                        ref={relationship ? inheritedWorkspaceName : undefined}
                        className={relationship ? "truncate" : "min-w-0 wrap-anywhere"}
                      >
                        {destination}
                      </span>
                      {relationship && (
                        <span className="folder-sync-follow-badge type-footnote">
                          <span className="folder-sync-follow-badge-text">
                            Follows &quot;
                            <span ref={badgeName} className="truncate">
                              {parentName}
                            </span>
                            &quot;
                          </span>
                        </span>
                      )}
                    </span>
                    <DropdownMenu.ItemIndicator>
                      <Check size={14} aria-hidden />
                    </DropdownMenu.ItemIndicator>
                  </DropdownMenu.RadioItem>
                )
                return relationship ? (
                  <Tooltip
                    key={optionValue}
                    label={
                      <span className="wrap-anywhere">
                        <span className="block" aria-hidden>
                          {destination}
                        </span>
                        {relationship}
                      </span>
                    }
                    showWhen={() =>
                      [inheritedWorkspaceName.current, badgeName.current].some(
                        (name) => name && name.scrollWidth > name.clientWidth,
                      )
                    }
                    onEscapeKeyDown={() => setMenuOpen(false)}
                  >
                    {option}
                  </Tooltip>
                ) : (
                  option
                )
              })}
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
  folderReview,
  onCancel,
  children,
  actions,
}: {
  title: string
  description?: string
  folderReview?: boolean
  onCancel: () => void
  children: ReactNode
  /** Keep these actions visible below the scrollable body. */
  actions?: ReactNode
}) {
  const id = useId()
  const [container, setContainer] = useState<HTMLDialogElement | null>(null)
  const attach = useCallback((node: HTMLDialogElement | null) => {
    if (!node) return
    setContainer(node)
    const cancel = node.querySelector<HTMLElement>("[data-dialog-cancel]")
    cancel?.setAttribute("autofocus", "")
    node.showModal()
    cancel?.focus()
    return () => node.close()
  }, [])
  return (
    <dialog
      ref={attach}
      className="folder-sync-dialog"
      data-folder-review={folderReview}
      data-fixed-actions={actions !== undefined || undefined}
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
        {actions === undefined ? (
          children
        ) : (
          <>
            <div className="folder-sync-dialog-body">{children}</div>
            <div className="folder-sync-dialog-actions">{actions}</div>
          </>
        )}
      </TooltipPortalContext>
    </dialog>
  )
}

type FolderListProps = {
  catalog: FolderSyncInputs
  preserveRemovalPosition: boolean
  showCard: boolean
  primaryByWorktree: ReadonlyMap<string, string>
  addFolderControl: RefObject<HTMLButtonElement | null>
  children: ReactNode
}
type ScrollAnchor = {
  viewport: Element
  rows: readonly { element: HTMLElement; top: number }[]
  removalScrollTop?: number
  restoreAddFocus?: boolean
  focused?: { element: Element; folderId: string; parentId: string | null } | undefined
}

function rowId(id: string) {
  return `folder-sync-row-${encodeURIComponent(id)}`
}

/** Find the visible control for a row in a closed folder. */
function closedFolderControl(row: HTMLElement | null) {
  const selector = ".folder-sync-children[inert]"
  const panels = row?.closest<HTMLElement>(selector)
  if (!panels) return null
  let outermost = panels
  for (let panel = panels.parentElement?.closest<HTMLElement>(selector); panel;) {
    outermost = panel
    panel = panel.parentElement?.closest<HTMLElement>(selector)
  }
  return document.querySelector<HTMLButtonElement>(`[aria-controls="${outermost.id}"]`)
}

function FolderAccessActions({
  folder,
  disabled,
  error,
  onChoose,
  onCheck,
  onOpenSettings,
}: {
  folder: Folder
  disabled: boolean
  error?: string | undefined
  onChoose(element: HTMLElement): void
  onCheck(): void
  onOpenSettings?: () => void
}) {
  const errorId = useId()
  const state = folderAccessState(folder)
  const pickAgain = state === "missing" || state === "unsupported"
  const action = pickAgain
    ? "Choose folder again"
    : state === "requires-access"
      ? folder.accessState === undefined
        ? "Resolve access"
        : "Allow access"
      : "Check again"
  return (
    <div className="flex min-w-0 flex-wrap items-center justify-end">
      {state === "denied" && onOpenSettings && (
        <button
          type="button"
          disabled={disabled}
          className="folder-sync-resolve type-footnote"
          aria-label={`Open System Settings for ${folder.name}`}
          onClick={onOpenSettings}
        >
          Open System Settings
        </button>
      )}
      <button
        type="button"
        disabled={disabled}
        className="folder-sync-resolve type-footnote"
        data-folder-access-retry
        aria-label={`${action} for ${folder.name}`}
        aria-describedby={error ? errorId : undefined}
        onClick={(event) => {
          if (pickAgain) onChoose(event.currentTarget)
          else onCheck()
        }}
      >
        {action}
      </button>
      {error && (
        <p
          id={errorId}
          role="alert"
          className="basis-full text-right type-footnote text-system-red-text"
        >
          {error}
        </p>
      )}
    </div>
  )
}

/** Keep a visible row in place across catalog updates and onboarding removals. */
class FolderList extends Component<FolderListProps, object, ScrollAnchor | null> {
  private list: HTMLDivElement | null = null

  getSnapshotBeforeUpdate(previous: FolderListProps): ScrollAnchor | null {
    const list = this.list
    const removing = this.props.preserveRemovalPosition && !previous.preserveRemovalPosition
    if (!list) return null
    const restoreAddFocus =
      previous.showCard !== this.props.showCard &&
      document.activeElement === previous.addFolderControl.current
    if (!removing && !restoreAddFocus && previous.catalog === this.props.catalog) return null
    let viewport = list.parentElement
    while (viewport && !/auto|scroll/.test(getComputedStyle(viewport).overflowY))
      viewport = viewport.parentElement
    const scroller = viewport ?? document.scrollingElement
    if (!scroller) return null
    const { top, bottom } = viewport?.getBoundingClientRect() ?? {
      top: 0,
      bottom: window.innerHeight,
    }
    const rows = [...list.querySelectorAll<HTMLElement>("[data-folder-id]")].flatMap(
      (element) => {
        const rect = element.getBoundingClientRect()
        if (
          rect.bottom <= top ||
          rect.top >= bottom ||
          (removing && (rect.height === 0 || element.closest("[inert]")))
        )
          return []
        return [{ element, top: rect.top - (removing ? top : 0) }]
      },
    )
    if (removing) return { viewport: scroller, rows, removalScrollTop: scroller.scrollTop }

    // Menus can move focus into a portal. Their trigger still belongs to the row.
    const control = list.contains(document.activeElement)
      ? document.activeElement
      : list.querySelector('.folder-sync-picker[data-state="open"]')
    const focused = control?.closest("[data-folder-id]")
    const folderId = focused?.getAttribute("data-folder-id")
    return {
      viewport: scroller,
      restoreAddFocus,
      focused:
        control && folderId
          ? {
              element: control,
              folderId,
              parentId:
                previous.catalog.folders.find(({ id }) => id === folderId)?.parentId ?? null,
            }
          : undefined,
      rows: [
        ...rows.filter(({ element }) => element === focused),
        ...rows.filter(({ element }) => element !== focused),
      ],
    }
  }

  componentDidUpdate(_previous: FolderListProps, _state: object, anchor: ScrollAnchor | null) {
    if (!anchor) return
    if (anchor.removalScrollTop !== undefined) {
      if (anchor.removalScrollTop !== 0 && this.list) {
        const top =
          anchor.viewport === document.scrollingElement
            ? 0
            : anchor.viewport.getBoundingClientRect().top
        for (const row of anchor.rows) {
          // A retained subfolder can move to a top-level row. Only Added folders have row IDs.
          const element = row.element.id ? document.getElementById(row.element.id) : row.element
          if (!element || !this.list.contains(element) || element.closest("[inert]")) continue
          anchor.viewport.scrollTop += element.getBoundingClientRect().top - top - row.top
          return
        }
      }
      anchor.viewport.scrollTop = anchor.removalScrollTop
      return
    }
    const row = anchor.rows.find(({ element }) => element.isConnected)
    if (row) anchor.viewport.scrollTop += row.element.getBoundingClientRect().top - row.top
    if (anchor.restoreAddFocus && document.activeElement === document.body)
      this.props.addFolderControl.current?.focus()
    const focused = anchor.focused
    if (focused && !focused.element.isConnected && document.activeElement === document.body) {
      const primaryId = this.props.primaryByWorktree.get(focused.folderId)
      const replacement = primaryId ? document.getElementById(rowId(primaryId)) : null
      const parent = focused.parentId ? document.getElementById(rowId(focused.parentId)) : null
      const target =
        closedFolderControl(replacement) ??
        replacement ??
        closedFolderControl(parent) ??
        parent?.querySelector<HTMLButtonElement>(".folder-sync-disclosure") ??
        parent ??
        this.props.addFolderControl.current
      target?.focus({
        preventScroll: !this.props.showCard || target !== this.props.addFolderControl.current,
      })
    }
  }

  render() {
    return (
      <div
        className="folder-sync-lists"
        ref={(element) => {
          this.list = element
        }}
      >
        {this.props.children}
      </div>
    )
  }
}

function focusReviewChoice(button: HTMLButtonElement | null) {
  if (!button) return
  button.focus({ preventScroll: true })
  button.closest(".folder-sync-dialog-actions")?.scrollIntoView?.({ block: "nearest" })
}
type Pending =
  | (FolderReview & {
      change?:
        | {
            folder: Folder
            workspaceId: string
            trigger: HTMLButtonElement | null
            movesSubfolders: boolean
          }
        | undefined
      skippedDestinations?: readonly string[]
    })
  | {
      kind: "add" | "overlap"
      folder: Folder
      workspaceId: string | null
      catalog: FolderSyncInputs
    }
  | { kind: "approve"; folder: Folder; workspaceId: string }
  | { kind: "remove"; folder: Folder; catalog: FolderSyncInputs }
  | {
      kind: "workspace"
      folder: Folder
      workspaceId: string
      movingFromParentWorkspace: boolean
      returningToParentWorkspace: boolean
      movesSubfolders: boolean
      offerWorkspacePromptOptOut: boolean
    }
type FocusRequest =
  | { kind: "row"; id: string; reveal: boolean }
  | { kind: "removal"; id: string | null }
  | { kind: "workspace"; id: string }
  | { kind: "element"; element: HTMLElement | null }
  | { kind: "picker"; element: HTMLElement }
  | ({ kind: "access" } & AccessControl)
  | { kind: "ordinary"; id: string; fadeIn: boolean }
  | { kind: "add" }
  | { kind: "start" }

type AccessControl = { id: string; dialog: boolean }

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
  onRetryUploadStatus,
  uploadPaused,
  confirmation,
  notice,
  addFolderButton,
}: {
  inputs: FolderSyncInputs
  seed?: FolderSyncSeed
  actions: FolderSyncActions
  active?: boolean
  settings?: boolean
  /** Only a current Settings status can enable an addition. */
  onRetryUploadStatus?: (() => void) | undefined
  uploadPaused?: boolean | undefined
  confirmation?: FolderSyncEditorConfirmation
  notice?: ReactNode
  addFolderButton?: RefObject<HTMLButtonElement | null>
}) {
  const [pickedFolders, setPickedFolders] = useState<FolderPickerChanges | null>(null)
  const latestHostInputs = useRef(hostInputs)
  const inputs =
    !confirmation && pickedFolders
      ? { ...hostInputs, folders: mergePickedFolders(hostInputs.folders, pickedFolders) }
      : hostInputs
  const [draft, setDraft] = useState(() =>
    createFolderSyncDraft(inputs, seed, { preview: !confirmation }),
  )
  const canChooseWorkspace = inputs.workspaces.some((item) => !item.unavailableReason)
  const [review, setReview] = useState({
    revision: confirmation?.revision,
    workspacesVerified: canChooseWorkspace,
  })
  const { revision, workspacesVerified } = review
  const [pending, setPending] = useState<Pending | null>(null)
  if (!active && pending?.kind === "review") setPending(null)
  const skippedWorkspacePrompts = useRef(new Set<string>())
  const skipWorkspacePrompt = useRef<HTMLInputElement>(null)
  const [busy, setBusy] = useState(false)
  const [saveError, setSaveError] = useState<{ message: string; conflict?: boolean } | null>(
    null,
  )
  const errorId = useId()
  const [pickError, setPickError] = useState<"primary" | "empty" | null>(null)
  const [accessError, setAccessError] = useState<(AccessControl & { message: string }) | null>(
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
  const [openSuggestions, setOpenSuggestions] = useState<Readonly<Record<string, boolean>>>({})
  const rows = getFolderSyncRows(inputs, draft)
  const suggestions = getFolderSyncSuggestions(inputs, draft)
  const showCard = !settings && (rows.length === 0 || suggestions.length === 0)
  const primaryByWorktree = getFolderSyncWorktreeDuplicates(rows, inputs.workspaces, {
    keepVisibleIds: confirmation?.needsApprovalIds ?? [],
    savedReviewedIds: seed?.reviewedIds ?? [],
  })
  const savedReviewedIds = new Set(seed?.reviewedIds)
  const ready = getFolderSyncReady(inputs, draft).filter(
    ({ folderId }) => !primaryByWorktree.has(folderId) || savedReviewedIds.has(folderId),
  )
  const showPickerError = pickError === "primary" || (pickError === "empty" && rows.length > 0)
  const startError = confirmation || ready.length > 0 ? saveError : null
  const needsApproval = new Set(confirmation?.needsApprovalIds)
  const readyIds = new Set(ready.map(({ folderId }) => folderId))
  const suggestedParents = new Set(suggestions.map(({ id }) => id))
  const representedCheckoutIds = new Set(readyIds)
  for (const folder of inputs.folders) {
    if (
      folder.parentId &&
      suggestedParents.has(folder.parentId) &&
      folder.kind === "repository" &&
      !folder.checkoutPending &&
      folderAccessState(folder) === "ready"
    )
      representedCheckoutIds.add(folder.id)
  }
  const byId = new Map(inputs.folders.map((folder) => [folder.id, folder]))
  const workspaces = new Map(inputs.workspaces.map((workspace) => [workspace.id, workspace]))
  const available = confirmation?.available ?? true
  const latestRevision = confirmation?.revision
  if (
    (settings || revision === undefined) &&
    !pending &&
    !busy &&
    !saveError &&
    revision !== latestRevision
  ) {
    setReview({ revision: latestRevision, workspacesVerified: canChooseWorkspace })
    setDraft({ ...createFolderSyncDraft(inputs, seed), expansion: draft.expansion })
  } else if (
    !settings &&
    !workspacesVerified &&
    canChooseWorkspace &&
    revision !== undefined &&
    latestRevision !== undefined &&
    savedFolderRevision(revision) === savedFolderRevision(latestRevision)
  ) {
    // The first verified workspace list can replace an unknown list if saved choices did not change.
    setReview({ revision: latestRevision, workspacesVerified: true })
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
              if (mounted.current && token === generation.current) addButton.current?.focus()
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
  function closeWorkspaceChange() {
    if (pending?.kind === "review" && pending.change) {
      if (pending.change.trigger)
        setFocusRequest({ kind: "picker", element: pending.change.trigger })
      setPending({ ...pending, change: undefined })
    } else restoreOpener()
  }
  function restoreOpener() {
    if (inFlight.current) return
    setFocusRequest({ kind: "element", element: opener.current })
    setPending(null)
    setSaveError(null)
    if (accessError?.dialog) setAccessError(null)
  }
  async function confirm(
    next: FolderSyncDraft,
    afterSave: () => void,
    reapproveFolderId?: string,
  ) {
    if (!mounted.current || !confirmation || !revision || inFlight.current) return
    const token = generation.current
    inFlight.current = true
    setBusy(true)
    setSaveError(null)
    try {
      const result = await confirmation.save(next, revision, reapproveFolderId)
      if (!settings && !("message" in result)) skippedWorkspacePrompts.current.clear()
      if (!mounted.current || generation.current !== token) return
      if ("message" in result) setSaveError(result)
      else {
        setReview({ revision: result.revision, workspacesVerified: canChooseWorkspace })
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
    setReview({ revision: confirmation.revision, workspacesVerified: canChooseWorkspace })
    setDraft({ ...createFolderSyncDraft(inputs, seed), expansion: draft.expansion })
    skippedWorkspacePrompts.current.clear()
    restoreOpener()
    if (!settings) setFocusRequest({ kind: "start" })
  }
  function folderFocusId(next: FolderSyncDraft, id: string, catalog: FolderSyncInputs) {
    const blockedBy = getFolderSyncMembership(catalog, next, id).blockedBy
    return blockedBy && getFolderSyncMembership(catalog, next, blockedBy).covered
      ? blockedBy
      : id
  }
  function focusRow(next: FolderSyncDraft, id: string, reveal = true, catalog = inputs) {
    setFocusRequest({ kind: "row", id: folderFocusId(next, id, catalog), reveal })
  }
  async function requestAccess(
    next: FolderSyncDraft,
    id: string,
    catalog = inputs,
    pendingPick = false,
  ) {
    if (!mounted.current || inFlight.current) return
    const protectedId = pendingPick ? id : getFolderSyncMembership(catalog, next, id).blockedBy
    if (!protectedId) return
    const name = catalog.folders.find((folder) => folder.id === protectedId)?.name
    const retryId =
      pendingPick || getFolderSyncMembership(catalog, next, protectedId).covered
        ? protectedId
        : id
    const retry = { id: retryId, dialog: pendingPick }
    const token = generation.current
    inFlight.current = true
    setBusy(true)
    if (accessError?.id === retry.id && accessError.dialog === retry.dialog)
      setAccessError(null)
    try {
      const outcome = await actions.requestAccess(protectedId)
      if (!mounted.current || generation.current !== token) return
      if (outcome === "cancelled") return
      const state = typeof outcome === "object" ? outcome.state : outcome
      const granted = state === "granted" || state === "ready"
      if (pendingPick && granted && typeof outcome === "object") {
        const checked = { ...catalog, folders: outcome.folders }
        const branch = outcome.folders.filter(({ id }) =>
          isFolderAncestor(checked, protectedId, id),
        )
        const ids = new Set(branch.map(({ id }) => id))
        // Only an explicit access check can add its verified children to this review.
        setPending((current) => {
          if (current?.kind === "review") {
            const updatedCatalog = {
              ...current.catalog,
              folders: [...current.catalog.folders.filter(({ id }) => !ids.has(id)), ...branch],
            }
            return {
              ...current,
              catalog: updatedCatalog,
              selection: reviewAccessibleBranch(
                updatedCatalog,
                current.selection,
                current.folder.id,
              ),
            }
          }
          return current &&
            (current.kind === "add" || current.kind === "overlap") &&
            current.folder.id === protectedId
            ? {
                ...current,
                catalog: {
                  ...current.catalog,
                  folders: [
                    ...current.catalog.folders.filter(({ id }) => !ids.has(id)),
                    ...branch,
                  ],
                },
              }
            : current
        })
      }
      const updated = confirmation ? next : setFolderAccess(next, protectedId, granted)
      if (!pendingPick) {
        focusRow(updated, id, true, catalog)
        setDraft(updated)
      }
      announce(`${name}: ${granted ? "access allowed" : "access needed"}.`)
    } catch {
      if (mounted.current && generation.current === token) {
        setAccessError({ ...retry, message: "Could not check folder access. Try again." })
        setFocusRequest({ kind: "access", ...retry })
      }
    } finally {
      if (mounted.current && generation.current === token) {
        inFlight.current = false
        setBusy(false)
      }
    }
  }
  const openAccessSettings =
    actions.openAccessSettings &&
    (() => {
      void Promise.resolve()
        .then(() => actions.openAccessSettings?.())
        .catch(() => {
          announce("Could not open System Settings. Try again.")
        })
    })
  function addFolder(id: string, catalog = inputs, pointer = false) {
    const folder = catalog.folders.find((entry) => entry.id === id)
    if (!folder) return
    const membership = getFolderSyncMembership(catalog, draft, id)
    if (settings && !membership.covered) {
      const next = startFolderReview(catalog, draft, folder)
      if (next) {
        setSaveError(null)
        setPending(next)
      } else announce("Check workspace access.")
      return
    }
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
    if (!membership.covered && membership.rootId && !membership.excludedBy) {
      setPending({
        kind: "add",
        folder,
        workspaceId: membership.rootId
          ? (getFolderSyncWorkspace(catalog, draft, membership.rootId)?.workspaceId ?? null)
          : null,
        catalog,
      })
      return
    }
    const next = addFolderToDraft(catalog, draft, id)
    setMotionId(null)
    setDraft(next)
    if (membership.covered || membership.excludedBy) focusRow(next, id, true, catalog)
    else
      setFocusRequest({
        kind: "ordinary",
        id,
        fadeIn: pointer && !settings && rows.length === 0,
      })
    const blocker = catalog.folders.find((entry) => entry.id === membership.blockedBy)
    if (membership.covered && blocker) announce(`${folder.name} is under ${blocker.name}.`)
    else
      announce(
        `${folder.name} ${membership.covered ? "is already on the sync list" : "added"}.`,
      )
    if (!membership.covered && !confirmation) void requestAccess(next, id, catalog)
  }
  async function pickFolder(
    element: HTMLElement,
    accessControl?: AccessControl,
    pointer = false,
  ) {
    if (!mounted.current || inFlight.current) return
    if (!accessControl?.dialog) opener.current = element
    inFlight.current = true
    setBusy(true)
    if (accessControl) {
      if (accessError?.id === accessControl.id && accessError.dialog === accessControl.dialog)
        setAccessError(null)
    } else setPickError(null)
    const token = generation.current
    try {
      const outcome = await actions.pickFolder(inputs.folders)
      if (!mounted.current || generation.current !== token) return
      inFlight.current = false
      setBusy(false)
      if (outcome.kind === "picked") {
        if (confirmation) {
          addFolder(
            outcome.folderId,
            outcome.folders ? { ...inputs, folders: outcome.folders } : inputs,
            pointer,
          )
        } else {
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
          addFolder(
            outcome.folderId,
            {
              ...host,
              folders: nextPicked ? mergePickedFolders(host.folders, nextPicked) : host.folders,
            },
            pointer,
          )
        }
      } else setFocusRequest({ kind: "picker", element })
    } catch {
      if (mounted.current && generation.current === token) {
        inFlight.current = false
        setBusy(false)
        if (accessControl)
          setAccessError({ ...accessControl, message: "Could not choose a folder. Try again." })
        else setPickError(settings && element !== addButton.current ? "empty" : "primary")
        setFocusRequest({ kind: "picker", element })
      }
    }
  }
  function changeWorkspace(
    row: FolderSyncRow,
    parent: FolderSyncRow | null,
    workspaceId: string,
  ) {
    if (workspaceId === row.workspaceId && (row.assignment === "inherited" || !parent)) return
    const workspace = workspaces.get(workspaceId)
    if (!workspace || workspace.unavailableReason) return
    opener.current =
      document
        .getElementById(rowId(row.folder.id))
        ?.querySelector<HTMLElement>(".folder-sync-picker") ?? null
    const movingFromParentWorkspace =
      row.assignment === "inherited" && parent !== null && parent.workspaceId !== workspaceId
    if (settings || (row.assignment === "inherited" && parent)) {
      const movesSubfolders =
        row.workspaceId !== workspaceId &&
        row.children.some(
          (child) =>
            child.assignment === "inherited" && !primaryByWorktree.has(child.folder.id),
        )
      const rememberedDestination = skippedWorkspacePrompts.current.has(workspaceId)
      if (
        !settings &&
        movingFromParentWorkspace &&
        rememberedDestination &&
        !movesSubfolders &&
        available &&
        !busy &&
        !saveError?.conflict
      ) {
        commitWorkspace(row.folder, workspace)
        return
      }
      setPending({
        kind: "workspace",
        folder: row.folder,
        workspaceId,
        movingFromParentWorkspace,
        returningToParentWorkspace:
          row.assignment === "explicit" && parent?.workspaceId === workspaceId,
        movesSubfolders,
        offerWorkspacePromptOptOut:
          !settings && movingFromParentWorkspace && !rememberedDestination,
      })
      return
    }
    commitWorkspace(row.folder, workspace)
  }
  /** Remember a destination only after its workspace choice updates the setup draft. */
  function commitWorkspace(folder: Folder, workspace: Workspace, skipNextPrompt = false) {
    const next = setFolderWorkspace(
      inputs,
      draft,
      folder.id,
      workspace.id,
      seed?.reviewedIds,
      confirmation?.needsApprovalIds,
    )
    if (next === draft) return
    applyEdit(next, () => {
      if (!settings && skipNextPrompt) {
        skippedWorkspacePrompts.current.add(workspace.id)
      }
      setPending(null)
      setFocusRequest({ kind: "workspace", id: folder.id })
      announce(`${folder.name} will use ${workspaceLabel(workspace)}.`)
    })
  }
  function remove(folder: Folder, choice: "all" | "keep" = "all", catalog = inputs) {
    const removal = getFolderSyncRemoval(catalog, draft, folder.id)
    const membership = getFolderSyncMembership(catalog, draft, folder.id)
    const next = removeFolderFromDraft(catalog, draft, folder.id, choice)
    applyEdit(next, () => {
      if (accessError && !getFolderSyncMembership(catalog, next, accessError.id).covered)
        setAccessError(null)
      setPending(null)
      let preferredId = choice === "keep" ? removal.immediateChildren[0]?.folderId : undefined
      if (
        !preferredId &&
        membership.rootId !== folder.id &&
        folder.parentId &&
        getFolderSyncMembership(inputs, next, folder.parentId).covered
      )
        preferredId = folder.parentId
      if (!settings)
        setFocusRequest({
          kind: "removal",
          id: preferredId ? folderFocusId(next, preferredId, inputs) : null,
        })
      else if (preferredId) focusRow(next, preferredId)
      else setFocusRequest({ kind: "add" })
      const count = removal.includedCount - 1
      const subfolders = `${count} ${count === 1 ? "subfolder" : "subfolders"}`
      const result = choice === "keep" ? "kept" : "removed"
      announce(
        `${folder.name} removed.${removal.requiresChoice ? ` ${subfolders} ${result}.` : ""}`,
      )
    })
  }
  function renderRow(row: FolderSyncRow, depth: number, parent: FolderSyncRow | null) {
    const children = row.children.filter(
      (child) =>
        !primaryByWorktree.has(child.folder.id) &&
        (!child.folder.checkoutPending ||
          child.assignment === "explicit" ||
          child.blockedBy ||
          needsApproval.has(child.folder.id) ||
          child.children.length > 0 ||
          child.reviewableChildren.length > 0),
    )
    const childCount = children.length + row.reviewableChildren.length
    const blocker = row.blockedBy ? (byId.get(row.blockedBy) ?? row.folder) : null
    const parentWorkspace =
      parent && !draft.roots.some(({ folderId }) => folderId === row.folder.id)
        ? { id: parent.workspaceId, folderName: parent.folder.name }
        : undefined
    return (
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
          {!row.blockedBy && childCount > 0 && (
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
          <FolderSyncIdentity
            folder={row.folder}
            blocked={!!blocker && !blocker.accessPending}
            childCount={!row.expanded ? childCount : 0}
            showWorktreeCount={
              !row.folder.primaryCheckoutId || !readyIds.has(row.folder.primaryCheckoutId)
            }
          />
          <div className="folder-sync-actions">
            {blocker?.accessPending ? (
              <span>Checking access...</span>
            ) : blocker ? (
              <FolderAccessActions
                folder={blocker}
                disabled={busy}
                error={
                  !accessError?.dialog && accessError?.id === row.folder.id
                    ? accessError.message
                    : undefined
                }
                onChoose={(element) =>
                  void pickFolder(element, { id: row.folder.id, dialog: false })
                }
                onCheck={() => void requestAccess(draft, row.folder.id)}
                {...(openAccessSettings ? { onOpenSettings: openAccessSettings } : {})}
              />
            ) : (
              <div className="min-w-0">
                <WorkspacePicker
                  folder={row.folder}
                  workspaces={inputs.workspaces}
                  value={row.workspaceId}
                  explicit={row.assignment === "explicit"}
                  active={active}
                  disabled={busy || !canChooseWorkspace}
                  parentWorkspace={parentWorkspace}
                  onChange={(id) => changeWorkspace(row, parent, id)}
                />
                {settings && needsApproval.has(row.folder.id) && (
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
            <Tooltip label="Remove folder">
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
                    setPending({ kind: "remove", folder: row.folder, catalog: inputs })
                  else remove(row.folder)
                }}
              >
                <X size={14} aria-hidden />
              </button>
            </Tooltip>
          </div>
        </div>
        {!row.blockedBy && childCount > 0 && (
          <div
            id={`${rowId(row.folder.id)}-children`}
            className="folder-sync-children"
            data-expanded={row.expanded}
            data-motion={motionId === row.folder.id}
            inert={!row.expanded}
            aria-hidden={!row.expanded}
          >
            <div>
              <ul>
                {children.map((child) => renderRow(child, depth + 1, row))}
                {row.reviewableChildren.map((child) => (
                  <li key={child.id}>
                    <div
                      className="folder-sync-row"
                      data-folder-id={child.id}
                      style={{ "--folder-depth": depth + 1 } as CSSProperties}
                    >
                      <FolderSyncIdentity folder={child} />
                      <button
                        type="button"
                        disabled={busy || !canChooseWorkspace}
                        className="folder-sync-suggest-add type-footnote"
                        aria-label={`Review ${child.name}`}
                        onClick={(event) => {
                          opener.current = event.currentTarget
                          addFolder(child.id)
                        }}
                      >
                        Review
                      </button>
                    </div>
                  </li>
                ))}
              </ul>
            </div>
          </div>
        )}
      </li>
    )
  }
  const pendingOverlap =
    pending?.kind === "overlap"
      ? getFolderSyncOverlap(pending.catalog, draft, pending.folder.id)
      : null
  const pendingRemoval =
    pending?.kind === "remove"
      ? getFolderSyncRemoval(pending.catalog, draft, pending.folder.id)
      : null
  const pendingWorkspace =
    pending && "workspaceId" in pending ? workspaces.get(pending.workspaceId ?? "") : undefined
  const pendingWorkspaceLabel = pendingWorkspace && workspaceLabel(pendingWorkspace)
  const workspaceChangeDestination =
    pending?.kind === "workspace" && pendingWorkspace && !pendingWorkspace.unavailableReason
      ? pendingWorkspace
      : null
  const offerWorkspacePromptOptOut =
    pending?.kind === "workspace" && pending.offerWorkspacePromptOptOut
  const addConfirmation =
    pending && (pending.kind === "overlap" || pending.kind === "add") && pendingWorkspace
      ? (pending.kind === "overlap" ? confirmFolderOverlap : addFolderToDraft)(
          pending.catalog,
          draft,
          pending.folder.id,
          pendingWorkspace.id,
        )
      : null
  const pendingFolder = pending && (byId.get(pending.folder.id) ?? pending.folder)
  const pendingAccess =
    pendingFolder &&
    (pending?.kind === "add" || pending?.kind === "overlap") &&
    pendingFolder.accessState &&
    folderAccessState(pendingFolder) !== "ready"
      ? pendingFolder
      : null
  const reviewedChildren =
    pending && "catalog" in pending && addConfirmation
      ? getReviewedFolderAssignments(
          pending.catalog,
          omitRedundantWorktreeReviews(pending.catalog, addConfirmation, seed?.reviewedIds),
        ).filter(
          ({ folderId }) =>
            folderId !== pending.folder.id &&
            isFolderAncestor(pending.catalog, pending.folder.id, folderId),
        )
      : []
  const canConfirmWorkspace =
    !busy &&
    available &&
    !pendingAccess &&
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
        {ids.map(({ folderId, workspaceId }) => {
          const workspace = workspaces.get(workspaceId)
          return (
            <li key={folderId}>
              <div>
                <strong>{byId.get(folderId)?.name ?? "Unavailable folder"}</strong>
                <span className="type-footnote text-onboarding-muted">
                  {byId.get(folderId)?.displayPath}
                </span>
              </div>
              <span className="folder-sync-workspace-value">
                {workspace ? <WorkspaceValue workspace={workspace} /> : "Workspace unavailable"}
              </span>
            </li>
          )
        })}
      </ul>
    )
  }
  const addLabel = (
    <>
      <Plus size={14} aria-hidden />
      Add folder
    </>
  )
  const pickErrorId = showPickerError ? `${errorId}-pick` : undefined
  const pickerError = showPickerError && (
    <p id={pickErrorId} role="alert" className="text-right type-footnote text-system-red-text">
      Could not choose a folder. Try Add folder again.
    </p>
  )
  const addControl = (
    <button
      ref={addButton}
      type="button"
      disabled={busy || !canChooseWorkspace}
      aria-label="Add folder"
      aria-describedby={
        showCard ? [`${errorId}-prompt`, pickErrorId].filter(Boolean).join(" ") : pickErrorId
      }
      className={
        showCard
          ? "folder-sync-card"
          : settings
            ? "ui-push-button shrink-0"
            : "folder-sync-add onboarding-secondary type-body"
      }
      onClick={(event) => void pickFolder(event.currentTarget, undefined, event.detail > 0)}
    >
      {showCard ? (
        <>
          <span aria-hidden className="folder-sync-art">
            <span className="folder-sync-rear" />
            <span className="folder-sync-page" />
            <span className="folder-sync-pocket" />
          </span>
          <span id={`${errorId}-prompt`} className="folder-sync-card-copy">
            <span className="type-title-3">
              {rows.length
                ? "Have another project to sync?"
                : "Have a project you want to sync?"}
            </span>{" "}
            <span className="type-body-large text-onboarding-muted">
              {suggestions.length
                ? "Add your own folder or use a suggestion below."
                : "Choose the folder where you keep it."}
            </span>
          </span>
          <span aria-hidden className="folder-sync-add onboarding-secondary type-body">
            {addLabel}
          </span>
        </>
      ) : (
        addLabel
      )}
    </button>
  )
  let reviewDialog: ReactNode = null
  if (active && pending?.kind === "review") {
    const pick = { ...pending, ...resolveReviewAccess(pending, byId) }
    const reviewChange = pick.change
    const savedIds = seed?.reviewedIds ?? []
    const branch = reviewRows(pick, savedIds)
    const [parent, ...children] = branch
    const count = children.length
    const stale =
      revision !== latestRevision ||
      !!saveError?.conflict ||
      !parent ||
      !reviewMatchesCatalog(pick, inputs, savedIds)
    const blockedId = branch.find(({ row }) => row.blockedBy)?.row.blockedBy
    const blocked = blockedId
      ? (byId.get(blockedId) ?? pick.catalog.folders.find((item) => item.id === blockedId))
      : null
    const missing = branch.find(
      ({ row }) =>
        !workspaces.has(row.workspaceId) || workspaces.get(row.workspaceId)?.unavailableReason,
    )
    const disabled =
      !!reviewChange ||
      busy ||
      stale ||
      !available ||
      !confirmation ||
      !!blockedId ||
      !!missing ||
      pick.needsChoice ||
      uploadPaused === undefined
    const intro = !count
      ? "0 subfolders found."
      : pick.hasSavedChoices
        ? "Subfolders follow the parent workspace. Saved choices stay in place unless you change them."
        : inputs.workspaces.length === 1 && !missing
          ? `This folder and its subfolders will sync to ${workspaceLabel(inputs.workspaces[0]!)}.`
          : "Subfolders follow the parent workspace unless you choose another."
    function updateReview(folder: Folder, id: string, remember: boolean) {
      const catalog = { ...pick.catalog, workspaces: inputs.workspaces }
      const selection = setFolderWorkspace(
        catalog,
        pick.selection,
        folder.id,
        id,
        savedIds,
        confirmation?.needsApprovalIds,
      )
      if (getFolderSyncWorkspace(catalog, selection, folder.id)?.workspaceId !== id) return
      if (pick.change?.trigger)
        setFocusRequest({ kind: "picker", element: pick.change.trigger })
      setPending({
        ...pick,
        catalog,
        selection,
        needsChoice: false,
        change: undefined,
        ...(remember ? { skippedDestinations: [...(pick.skippedDestinations ?? []), id] } : {}),
      })
      setSaveError(null)
    }
    function renderChoice({ row, depth, parent: ancestor }: (typeof branch)[number]) {
      const { folder } = row
      const change = reviewChange?.folder.id === folder.id ? reviewChange : undefined
      const destination = change && workspaces.get(change.workspaceId)
      const current = workspaces.get(row.workspaceId)
      const canChange =
        destination &&
        !destination.unavailableReason &&
        !busy &&
        !stale &&
        !blockedId &&
        available
      const pendingParent = pick.needsChoice && (!ancestor || row.assignment === "inherited")
      return (
        <div
          key={folder.id}
          data-choosing={change ? true : undefined}
          className="folder-sync-row"
          role="group"
          aria-label={`${folder.name}, ${folder.displayPath}`}
          style={{ "--folder-depth": depth } as CSSProperties}
        >
          <FolderSyncIdentity
            folder={folder}
            blocked={!!row.blockedBy && !byId.get(row.blockedBy)?.accessPending}
            childCount={depth === 0 ? count : 0}
            collapsed={false}
          />
          <div className="folder-sync-actions">
            <WorkspacePicker
              folder={folder}
              workspaces={inputs.workspaces}
              value={pendingParent ? null : row.workspaceId}
              explicit={row.assignment === "explicit"}
              disabled={
                !!reviewChange ||
                busy ||
                stale ||
                !!blockedId ||
                (pick.needsChoice && !!ancestor)
              }
              parentWorkspace={
                ancestor && !pick.needsChoice
                  ? { id: ancestor.workspaceId, folderName: ancestor.folder.name }
                  : undefined
              }
              onChange={(id, trigger) => {
                const workspace = workspaces.get(id)
                if (!workspace || workspace.unavailableReason || (pick.needsChoice && ancestor))
                  return
                if (ancestor && row.assignment === "inherited" && ancestor.workspaceId !== id) {
                  const movesSubfolders = row.children.some(
                    (child) => child.assignment === "inherited",
                  )
                  if (movesSubfolders || !pick.skippedDestinations?.includes(id)) {
                    setPending({
                      ...pick,
                      change: { folder, workspaceId: id, trigger, movesSubfolders },
                    })
                    return
                  }
                }
                updateReview(folder, id, false)
              }}
            />
          </div>
          {change && ancestor && (
            <div
              className="folder-review-change"
              role="group"
              aria-label={`Confirm workspace for ${folder.name}`}
            >
              {destination && !destination.unavailableReason ? (
                <div className="folder-review-question type-body">
                  Use{" "}
                  <WorkspaceChangeName
                    name={workspaceLabel(destination)}
                    icon={
                      destination.kind === "team" ? (
                        <Users size={14} aria-hidden />
                      ) : (
                        <User size={14} aria-hidden />
                      )
                    }
                  />{" "}
                  instead of following {ancestor.folder.name}?
                </div>
              ) : (
                <p role="alert">This workspace is no longer available.</p>
              )}
              {change.movesSubfolders && (
                <p className="type-footnote text-onboarding-muted">
                  Subfolders that follow this folder will also switch.
                </p>
              )}
              <div className="folder-review-change-actions">
                {canChange && !pick.skippedDestinations?.includes(change.workspaceId) && (
                  <label className="folder-sync-skip-prompt type-body">
                    <input type="checkbox" ref={skipWorkspacePrompt} />
                    <span>Don’t ask again for this workspace</span>
                  </label>
                )}
                <div className="folder-sync-dialog-actions">
                  <button type="button" ref={focusReviewChoice} onClick={closeWorkspaceChange}>
                    {current ? `Keep ${workspaceLabel(current)}` : "Keep current choice"}
                  </button>
                  <button
                    type="button"
                    className="onboarding-primary"
                    disabled={!canChange}
                    onClick={() => {
                      if (canChange)
                        updateReview(
                          folder,
                          change.workspaceId,
                          !!skipWorkspacePrompt.current?.checked,
                        )
                    }}
                  >
                    Change workspace
                  </button>
                </div>
              </div>
            </div>
          )}
        </div>
      )
    }
    reviewDialog = (
      <FolderSyncConfirmation
        title={`Choose where sessions from ‘${pick.folder.name}’ sync`}
        description={intro}
        folderReview
        onCancel={closeWorkspaceChange}
      >
        <div className="folder-sync-panel folder-sync-settings folder-review-list">
          {parent && renderChoice(parent)}
          {count > 0 && (
            <ScrollPane
              className="folder-review-scroll"
              viewportClassName="folder-review-viewport"
              viewportLabel="Subfolders"
              viewportTabIndex={0}
              bottomEdgeFade
            >
              {children.map(renderChoice)}
            </ScrollPane>
          )}
        </div>
        {stale ? (
          <div className="folder-review-issue type-callout text-system-red-text" role="alert">
            Saved folder choices changed. Reload them before saving.
            <button
              type="button"
              className="ui-push-button"
              disabled={busy}
              onClick={reloadSaved}
            >
              Reload saved folders
            </button>
          </div>
        ) : blocked?.accessPending ? (
          <span role="status" className="type-callout text-onboarding-muted">
            Checking access...
          </span>
        ) : blocked ? (
          <div className="folder-review-issue type-callout">
            <span>Check folder access for {blocked.name} before saving.</span>
            <FolderAccessActions
              folder={blocked}
              disabled={busy}
              error={
                accessError?.dialog && accessError.id === blocked.id
                  ? accessError.message
                  : undefined
              }
              onChoose={(element) => void pickFolder(element, { id: blocked.id, dialog: true })}
              onCheck={() => void requestAccess(draft, blocked.id, pick.catalog, true)}
              {...(openAccessSettings ? { onOpenSettings: openAccessSettings } : {})}
            />
          </div>
        ) : onRetryUploadStatus && !missing && !saveError && available ? (
          <div className="folder-review-issue type-callout text-system-red-text" role="alert">
            Could not check sync status.
            <button
              type="button"
              className="ui-push-button"
              disabled={busy}
              onClick={onRetryUploadStatus}
            >
              Retry sync status
            </button>
          </div>
        ) : (
          (missing || saveError || !available || uploadPaused === undefined) && (
            <div role="alert" className="type-callout text-system-red-text">
              {missing
                ? `Choose an available workspace for ${missing.row.folder.name}.`
                : (saveError?.message ??
                  (!available ? "Check workspace access." : "Checking upload status…"))}
            </div>
          )
        )}
        <div className="folder-review-footer">
          <p className="type-callout text-onboarding-muted">
            <strong className="text-onboarding-ink">
              {uploadPaused
                ? "Uploads wait until you resume sync."
                : uploadPaused === false
                  ? "Sync starts immediately."
                  : "Check upload status before adding."}
            </strong>{" "}
            Full sessions active in the last 30 days can upload, including sessions from
            matching Git checkouts.
          </p>
          <div className="folder-sync-dialog-actions">
            {cancelDialog}
            <button
              type="button"
              className="onboarding-primary"
              disabled={disabled}
              onClick={() => {
                if (disabled) return
                applyEdit(pick.selection, () => {
                  setPending(null)
                  setMotionId(null)
                  focusRow(pick.selection, pick.folder.id)
                  announce(`${pick.folder.name} added.`)
                })
              }}
            >
              {uploadPaused ? "Add folder" : "Add and sync"}
            </button>
          </div>
        </div>
      </FolderSyncConfirmation>
    )
  }
  const Root = settings ? "div" : "main"
  const list = (
    <FolderList
      catalog={inputs}
      preserveRemovalPosition={focusRequest?.kind === "removal"}
      showCard={showCard}
      primaryByWorktree={primaryByWorktree}
      addFolderControl={addButton}
    >
      {(settings || rows.length > 0) && (
        <section aria-label="Added folders">
          {rows.length ? (
            <ul className="folder-sync-panel">{rows.map((row) => renderRow(row, 0, null))}</ul>
          ) : (
            <div className="folder-sync-empty">
              <FolderIcon size={20} aria-hidden />
              <div>
                <strong className="type-callout">No folders added yet</strong>
                <p className="type-callout text-onboarding-muted">
                  <button
                    disabled={busy || !canChooseWorkspace}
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
                    role="alert"
                    className="type-footnote text-system-red-text"
                  >
                    Could not choose a folder. Try Add a folder again.
                  </p>
                )}
              </div>
            </div>
          )}
        </section>
      )}
      {showCard && (
        <div className="folder-sync-card-slot">
          {addControl}
          {pickerError}
        </div>
      )}
      {suggestions.length > 0 && (
        <section aria-labelledby="folder-sync-suggested-title">
          <h2 id="folder-sync-suggested-title" className="type-title-3">
            Suggested
          </h2>
          <ul className="folder-sync-panel">
            {suggestions.map((folder) => {
              const children = getSuggestedCheckouts(inputs, folder.id, representedCheckoutIds)
              const expanded = Boolean(openSuggestions[folder.id])
              const childrenId = `${rowId(folder.id)}-suggested-checkouts`
              return (
                <li key={folder.id}>
                  <div
                    className="folder-sync-row folder-sync-suggestion"
                    data-folder-id={folder.id}
                  >
                    {children.length > 0 && (
                      <button
                        type="button"
                        className="folder-sync-disclosure"
                        aria-label={`Repositories in ${folder.name}`}
                        aria-expanded={expanded}
                        aria-controls={childrenId}
                        onClick={() =>
                          setOpenSuggestions({ ...openSuggestions, [folder.id]: !expanded })
                        }
                      >
                        <ChevronRight
                          size={12}
                          aria-hidden
                          className="folder-sync-chevron"
                          data-expanded={expanded}
                        />
                      </button>
                    )}
                    <FolderSyncIdentity
                      folder={folder}
                      childCount={expanded ? 0 : children.length}
                    />
                    <button
                      type="button"
                      className="folder-sync-suggest-add type-footnote"
                      disabled={busy || !canChooseWorkspace}
                      aria-label={`Add ${folder.name}`}
                      onClick={(event) => {
                        opener.current = event.currentTarget
                        addFolder(folder.id, inputs, event.detail > 0)
                      }}
                    >
                      <Plus size={12} aria-hidden />
                      Add
                    </button>
                  </div>
                  {children.length > 0 && (
                    <div
                      id={childrenId}
                      className="folder-sync-children"
                      data-expanded={expanded}
                      inert={!expanded}
                      aria-hidden={!expanded}
                    >
                      <div>
                        <ul>
                          {children.map((child) => (
                            <li key={child.id}>
                              <div
                                className="folder-sync-row"
                                data-folder-id={child.id}
                                style={{ "--folder-depth": 1 } as CSSProperties}
                              >
                                <FolderSyncIdentity folder={child} />
                              </div>
                            </li>
                          ))}
                        </ul>
                      </div>
                    </div>
                  )}
                </li>
              )
            })}
          </ul>
        </section>
      )}
    </FolderList>
  )
  return (
    <Root
      ref={attachRoot}
      hidden={!active}
      inert={!active}
      className={
        active
          ? settings
            ? "folder-sync-step folder-sync-settings"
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
                <h2 className="type-body text-label">Folders to sync</h2>
                {rows.length === 0 && (
                  <p className="type-footnote text-label-secondary">Choose folders to sync.</p>
                )}
              </div>
            ) : (
              <p className="type-onboarding-body text-onboarding-muted">
                Antiburn syncs sessions from the folders and subfolders you select.
              </p>
            )}
            {!showCard && addControl}
          </div>
          {!showCard && pickerError}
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
          {startError && (
            <div className="type-callout text-system-red-text" role="alert">
              <span id={`${errorId}-start`}>{startError.message}</span>
              {startError.conflict && (
                <button className="onboarding-secondary" onClick={reloadSaved}>
                  Reload saved folders
                </button>
              )}
            </div>
          )}
          <div className="onboarding-actions">
            <button
              ref={startButton}
              type="button"
              className="onboarding-primary"
              aria-description={confirmation ? folderSyncUploadScope : undefined}
              aria-describedby={!confirmation && startError ? `${errorId}-start` : undefined}
              title={confirmation ? folderSyncUploadScope : undefined}
              disabled={
                !active || busy || !available || ready.length === 0 || saveError?.conflict
              }
              onClick={async () => {
                if (!mounted.current || inFlight.current) return
                if (confirmation) {
                  await confirm(draft, () => {})
                  return
                }
                const token = generation.current
                inFlight.current = true
                setBusy(true)
                setSaveError(null)
                const snapshot = Object.freeze(
                  ready.map((folder) => Object.freeze({ ...folder })),
                )
                try {
                  await actions.startSync?.(snapshot)
                  skippedWorkspacePrompts.current.clear()
                } catch {
                  if (mounted.current && token === generation.current) {
                    setSaveError({
                      message: "Could not confirm folder choices. Try Start syncing again.",
                    })
                    setFocusRequest({ kind: "start" })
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
      )}
      <div role="status" aria-live="polite" aria-atomic="true" className="sr-only">
        {announcement}
      </div>
      {reviewDialog}
      {active && pending && pending.kind !== "review" && (
        <FolderSyncConfirmation
          title={
            pending.kind === "approve"
              ? `Sync ${pending.folder.name}?`
              : pending.kind === "add"
                ? "Add this folder to sync?"
                : pending.kind === "overlap"
                  ? `Add ${pending.folder.name}?`
                  : pending.kind === "remove"
                    ? `Remove ${pending.folder.name}?`
                    : "Change where this folder syncs?"
          }
          onCancel={restoreOpener}
          actions={
            pending.kind === "workspace" ? (
              <>
                {cancelDialog}
                {workspaceChangeDestination && (
                  <button
                    type="button"
                    className="onboarding-primary"
                    disabled={!canConfirmWorkspace}
                    onClick={() =>
                      commitWorkspace(
                        pending.folder,
                        workspaceChangeDestination,
                        offerWorkspacePromptOptOut && skipWorkspacePrompt.current?.checked,
                      )
                    }
                  >
                    Change workspace
                  </button>
                )}
              </>
            ) : undefined
          }
        >
          {settings &&
            pending.kind !== "remove" &&
            pending.kind !== "workspace" &&
            pending.workspaceId !== null &&
            confirmation && (
              <p>
                Sync full sessions to {pendingWorkspaceLabel ?? "the selected workspace"}.
                Includes matching Git checkouts and activity from the last 30 days.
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
                  {!addConfirmation && summary(pendingOverlap.affectedRoots)}
                </>
              )}
              {pendingAccess ? (
                <FolderAccessActions
                  folder={pendingAccess}
                  disabled={busy}
                  error={
                    accessError?.dialog && accessError.id === pendingAccess.id
                      ? accessError.message
                      : undefined
                  }
                  onChoose={(element) =>
                    void pickFolder(element, { id: pendingAccess.id, dialog: true })
                  }
                  onCheck={() => void requestAccess(draft, pendingAccess.id, inputs, true)}
                  {...(openAccessSettings ? { onOpenSettings: openAccessSettings } : {})}
                />
              ) : (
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
              )}
              {reviewedChildren.length > 0 && !pendingAccess && (
                <>
                  <p>Subfolders included in this choice:</p>
                  {summary(reviewedChildren)}
                </>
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
                  {pending.kind === "add" ? "Add folder" : `Add ${pending.folder.name}`}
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
                  onClick={() => remove(pending.folder, "all", pending.catalog)}
                >
                  {pendingRemoval.requiresChoice ? "Remove all" : "Remove folder"}
                </button>
                {pendingRemoval.requiresChoice && (
                  <button
                    type="button"
                    className="onboarding-primary"
                    disabled={busy || !!saveError?.conflict}
                    onClick={() => remove(pending.folder, "keep", pending.catalog)}
                  >
                    Keep all subfolders
                  </button>
                )}
              </div>
            </>
          )}
          {pending.kind === "workspace" && (
            <>
              {workspaceChangeDestination ? (
                <>
                  <dl className="folder-sync-change-names">
                    <div>
                      <dt className="type-footnote text-onboarding-muted">Folder</dt>
                      <dd>
                        <WorkspaceChangeName
                          name={pending.folder.name}
                          icon={<FolderIcon size={14} aria-hidden />}
                        />
                      </dd>
                    </div>
                    <div>
                      <dt className="type-footnote text-onboarding-muted">Sync to</dt>
                      <dd>
                        <WorkspaceChangeName
                          name={workspaceLabel(workspaceChangeDestination)}
                          icon={
                            workspaceChangeDestination.kind === "team" ? (
                              <Users size={14} aria-hidden />
                            ) : (
                              <User size={14} aria-hidden />
                            )
                          }
                        />
                      </dd>
                    </div>
                  </dl>
                  {settings && confirmation && (
                    <p>
                      Sync full sessions, including matching Git checkouts and activity from the
                      last 30 days.
                    </p>
                  )}
                  {pending.movingFromParentWorkspace && (
                    <p>This folder will use a different workspace than its parent</p>
                  )}
                  {pending.returningToParentWorkspace && (
                    <p>This folder will use the same workspace as its parent.</p>
                  )}
                  {pending.movesSubfolders && (
                    <p>Subfolders that use this folder’s workspace will also switch.</p>
                  )}
                  {offerWorkspacePromptOptOut && (
                    <label className="folder-sync-skip-prompt type-body">
                      <input
                        ref={skipWorkspacePrompt}
                        type="checkbox"
                        disabled={!canConfirmWorkspace}
                      />
                      <span>Don’t ask again for this workspace</span>
                    </label>
                  )}
                </>
              ) : (
                <p>This workspace is no longer available. Choose a different workspace.</p>
              )}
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
        </FolderSyncConfirmation>
      )}
      <span
        hidden
        ref={(node) => {
          if (!node) return
          latestHostInputs.current = hostInputs
          const request = focusRequest
          if (
            !active ||
            !request ||
            busy ||
            (pending && request.kind !== "access" && request.kind !== "picker")
          )
            return
          setFocusRequest(null)
          const id = "id" in request ? request.id : null
          const primaryId = id ? primaryByWorktree.get(id) : undefined
          const row = id ? document.getElementById(rowId(primaryId ?? id)) : null
          let target: HTMLElement | null = addButton.current
          if (request.kind === "start") target = startButton.current
          else if (request.kind === "element")
            target = request.element?.isConnected ? request.element : addButton.current
          else if (request.kind === "picker") {
            const dialog = root.current?.querySelector("dialog[open]")
            target = dialog
              ? dialog.contains(request.element)
                ? request.element
                : dialog.querySelector<HTMLElement>("[data-dialog-cancel]")
              : request.element.isConnected
                ? request.element
                : addButton.current
          } else if (request.kind === "access") {
            const scope = request.dialog ? root.current?.querySelector("dialog[open]") : row
            if (!request.dialog) scope?.scrollIntoView?.({ block: "nearest" })
            target =
              scope?.querySelector<HTMLElement>("[data-folder-access-retry]") ??
              scope?.querySelector<HTMLElement>("[data-dialog-cancel]") ??
              addButton.current
          } else if (request.kind === "workspace")
            target =
              closedFolderControl(row) ??
              (primaryId ? row : row?.querySelector<HTMLElement>(".folder-sync-picker")) ??
              addButton.current
          else if (request.kind === "row") {
            target = closedFolderControl(row) ?? row ?? addButton.current
            if (request.reveal) target?.scrollIntoView?.({ block: "nearest" })
          } else if (
            request.kind === "removal" &&
            (request.id || showCard) &&
            viewport.current
          ) {
            const bounds = viewport.current.getBoundingClientRect()
            const preferred = request.id ? (closedFolderControl(row) ?? row) : addButton.current
            const fits = (element: HTMLElement) => {
              if (element.closest("[inert]")) return false
              const rect = element.getBoundingClientRect()
              return rect.height > 0 && rect.top >= bounds.top && rect.bottom <= bounds.bottom
            }
            if (preferred && fits(preferred)) {
              target = preferred
            } else {
              const addedRows = viewport.current.querySelectorAll<HTMLElement>(
                '[data-folder-id][tabindex="-1"]',
              )
              target =
                [...addedRows].find(fits) ??
                (showCard && rows.length ? viewport.current : addButton.current)
            }
          } else if (request.kind === "ordinary") {
            if (request.fadeIn && row?.animate) {
              const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches
              const style = getComputedStyle(row)
              const duration = reduced ? "--duration-reduced-motion" : "--duration-fast"
              row.animate([{ opacity: reduced ? 0.9 : 0.75 }, { opacity: 1 }], {
                duration: Number.parseFloat(style.getPropertyValue(duration)),
                easing: style.getPropertyValue("--ease-out-quart").trim(),
              })
            }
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
          target?.focus({ preventScroll: !showCard || target !== addButton.current })
          target?.focus({ preventScroll: true })
          if (request.kind === "picker" && target?.matches(".folder-sync-picker"))
            target.scrollIntoView?.({ block: "nearest" })
          target?.focus({ preventScroll: true })
        }}
      />
    </Root>
  )
}

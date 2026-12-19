/** Stable catalog identities and destination identities. */
export type FolderId = string
export type WorkspaceId = string
/** The desktop distinguishes permission, path, and temporary failures. */
export type FolderAccessState =
  "ready" | "requires-access" | "denied" | "missing" | "unsupported" | "unavailable"
/** A host folder. The path is a display label, never a filesystem input. */
export type Folder = {
  id: FolderId
  parentId: FolderId | null
  name: string
  displayPath: string
  kind: "folder" | "repository"
  access: "ready" | "requires-access"
  accessState?: FolderAccessState
  accessPending?: boolean
  /** Display grouping only. This ID does not change ancestry or approval. */
  primaryCheckoutId?: FolderId
  /** Both checkouts report the same unambiguous fetch origin. The worker verifies it again. */
  sameOriginAsPrimary?: boolean
  /** The host has not resolved grouping for this checkout. Keep explicit choices available. */
  checkoutPending?: boolean
  organizationLabel?: string
  counts?: { sessions?: number; clones?: number; worktrees?: number }
  sessionCount?: {
    status: "current" | "last-checked" | "lower-bound"
    exact: number
    subtree: number
    expiresAtEpoch?: number
  }
}
/** A destination supplied by the host. */
export type Workspace = {
  id: WorkspaceId
  kind: "personal" | "team"
  label: string
  unavailableReason?: "workspace-access"
}
/** The standalone step's catalog and suggestion inputs. */
export type FolderSyncInputs = {
  folders: readonly Folder[]
  suggestionIds: readonly FolderId[]
  workspaces: readonly Workspace[]
}
/** Ordered explicit roots used to initialize a draft. */
export type FolderSyncSeed = {
  roots: readonly { folderId: FolderId; workspaceId: WorkspaceId }[]
  assignments?: Readonly<Record<FolderId, WorkspaceId>>
  excludedIds?: readonly FolderId[]
  /** Once set, only the reviewed folder IDs can inherit an assignment. */
  reviewedIds?: readonly FolderId[]
}
/** Catalog changes based on the folder list passed to the picker. */
export type FolderPickerChanges = {
  additions: readonly Folder[]
  parentChanges: readonly {
    folderId: FolderId
    before: FolderId | null
    after: FolderId | null
  }[]
}
/** A picker selects a folder and can return changes to the catalog. */
export type PickerOutcome =
  | {
      kind: "picked"
      folderId: FolderId
      folders?: readonly Folder[]
      changes?: FolderPickerChanges
    }
  | { kind: "cancelled" }
export type AccessOutcome =
  | FolderAccessState
  | "granted"
  | "cancelled"
  | { state: FolderAccessState; folders: readonly Folder[] }
/** One ready assignment for the Start callback. */
export type ReadyFolder = {
  folderId: FolderId
  workspaceId: WorkspaceId
  assignment: "explicit" | "inherited"
}
/** The host owns picker, access, Start, and navigation effects. */
export type FolderSyncActions = {
  pickFolder(folders: readonly Folder[]): PickerOutcome | Promise<PickerOutcome>
  requestAccess(folderId: FolderId): AccessOutcome | Promise<AccessOutcome>
  openAccessSettings?(): void | Promise<void>
  startSync?(ready: readonly ReadyFolder[]): void | Promise<void>
  onBack(): void
}
/** The draft stores intent independently of derived membership and rows. */
export type FolderSyncDraft = {
  roots: readonly { folderId: FolderId; workspaceId: WorkspaceId }[]
  assignments: Readonly<Record<FolderId, WorkspaceId>>
  excludedIds: readonly FolderId[]
  /** Preview only. Map an excluded folder to the former root that still has retained children. */
  retainedExclusionScopes?: Readonly<Record<FolderId, FolderId>>
  /** Save-time verification only. Map each removed checkout approval to its replacement. */
  replacedCheckoutApprovals?: Readonly<Record<FolderId, FolderId>>
  reviewedIds?: readonly FolderId[] | undefined
  grantedAccessIds: readonly FolderId[]
  expansion: Readonly<Record<FolderId, boolean>>
}
/** A row has all included children, including those below a collapsed disclosure. */
export type FolderSyncRow = {
  folder: Folder
  workspaceId: WorkspaceId
  assignment: ReadyFolder["assignment"]
  blockedBy: FolderId | null
  expanded: boolean
  children: readonly FolderSyncRow[]
  reviewableChildren: readonly Folder[]
}
/** Structural membership remains detectable under a protected ancestor. */
export type FolderSyncMembership = {
  covered: boolean
  rootId: FolderId | null
  excludedBy: FolderId | null
  blockedBy: FolderId | null
}
/** The existing roots that a proposed parent would absorb. */
export type FolderSyncOverlap = {
  affectedRoots: readonly { folderId: FolderId; workspaceId: WorkspaceId }[]
  sharedWorkspaceId: WorkspaceId | null
}
/** Removal choices include immediate children and all included descendants. */
export type FolderSyncRemoval = {
  requiresChoice: boolean
  immediateChildren: readonly ReadyFolder[]
  includedCount: number
}

type Index = { byId: Map<FolderId, Folder>; children: Map<FolderId, Folder[]> }
function hasWorkspace(inputs: FolderSyncInputs, workspaceId: WorkspaceId): boolean {
  return inputs.workspaces.some((workspace) => workspace.id === workspaceId)
}
function eligibleWorkspaceIds(workspaces: readonly Workspace[]) {
  return new Set(
    workspaces.filter((workspace) => !workspace.unavailableReason).map(({ id }) => id),
  )
}
function indexFolders(inputs: FolderSyncInputs): Index {
  const byId = new Map(inputs.folders.map((folder) => [folder.id, folder]))
  const children = new Map<FolderId, Folder[]>()
  for (const folder of inputs.folders) {
    if (folder.parentId === null) continue
    const siblings = children.get(folder.parentId)
    if (siblings) siblings.push(folder)
    else children.set(folder.parentId, [folder])
  }
  return { byId, children }
}

/** Read the typed result when the desktop supplies it. Older fixtures use the legacy gate. */
export function folderAccessState(folder: Folder): FolderAccessState {
  return folder.accessState ?? folder.access
}

function blockingFolder(index: Index, draft: FolderSyncDraft, chain: readonly FolderId[]) {
  return (
    chain.find((id) => {
      const folder = index.byId.get(id)
      if (!folder) return false
      return (
        folderAccessState(folder) !== "ready" &&
        (folder.accessState !== undefined || !draft.grantedAccessIds.includes(id))
      )
    }) ?? null
  )
}
function ancestry(index: Index, folderId: FolderId): FolderId[] {
  const ids: FolderId[] = []
  const seen = new Set<FolderId>()
  let folder = index.byId.get(folderId)
  while (folder && !seen.has(folder.id)) {
    seen.add(folder.id)
    ids.unshift(folder.id)
    folder = folder.parentId === null ? undefined : index.byId.get(folder.parentId)
  }
  return ids
}
/** Resolve exact ancestry by stable IDs. */
export function isFolderAncestor(
  inputs: FolderSyncInputs,
  ancestorId: FolderId,
  folderId: FolderId,
): boolean {
  return ancestry(indexFolders(inputs), folderId).includes(ancestorId)
}
/** Start an independent draft. Only previews track exclusions under removed roots. */
export function createFolderSyncDraft(
  inputs: FolderSyncInputs,
  seed?: FolderSyncSeed,
  { preview = false } = {},
): FolderSyncDraft {
  const draft: FolderSyncDraft = {
    roots: seed?.roots.map((root) => ({ ...root })) ?? [],
    assignments: seed?.assignments ?? {},
    excludedIds: seed?.excludedIds ?? [],
    ...(preview ? { retainedExclusionScopes: {} } : {}),
    reviewedIds: seed?.reviewedIds ?? [],
    grantedAccessIds: [],
    expansion: {},
  }
  if (seed?.reviewedIds !== undefined || !draft.roots.length) return draft
  const index = indexFolders(inputs)
  return draft.roots.reduce((next, { folderId }) => reviewBranch(index, next, folderId), draft)
}
function membership(
  index: Index,
  draft: FolderSyncDraft,
  folderId: FolderId,
): FolderSyncMembership {
  const chain = ancestry(index, folderId)
  let rootId: FolderId | null = null
  for (const id of chain) if (draft.roots.some((root) => root.folderId === id)) rootId = id
  if (rootId === null)
    return { covered: false, rootId: null, excludedBy: null, blockedBy: null }
  const relevant = chain.slice(chain.indexOf(rootId))
  const excludedBy = relevant.find((id) => draft.excludedIds.includes(id)) ?? null
  if (excludedBy) return { covered: false, rootId, excludedBy, blockedBy: null }
  const blockedBy = blockingFolder(index, draft, chain)
  const covered = draft.reviewedIds === undefined || draft.reviewedIds.includes(folderId)
  return { covered, rootId, excludedBy: null, blockedBy: covered ? blockedBy : null }
}
/** Locate included, excluded, and blocked folders without relying on visible rows. */
export function getFolderSyncMembership(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  folderId: FolderId,
): FolderSyncMembership {
  return membership(indexFolders(inputs), draft, folderId)
}
function effective(
  index: Index,
  draft: FolderSyncDraft,
  folderId: FolderId,
): ReadyFolder | null {
  const state = membership(index, draft, folderId)
  const root = draft.roots.find((entry) => entry.folderId === state.rootId)
  if (!state.covered || !root) return null
  let workspaceId = root.workspaceId
  let assignment: ReadyFolder["assignment"] = "explicit"
  const chain = ancestry(index, folderId)
  for (const id of chain.slice(chain.indexOf(root.folderId) + 1)) {
    const explicit = draft.assignments[id]
    if (explicit === undefined) assignment = "inherited"
    else {
      workspaceId = explicit
      assignment = "explicit"
    }
  }
  return { folderId, workspaceId, assignment }
}
/** Read an effective destination, including one behind a protected ancestor. */
export function getFolderSyncWorkspace(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  folderId: FolderId,
): ReadyFolder | null {
  return effective(indexFolders(inputs), draft, folderId)
}
/** Find the nearest reviewed destination above a newly discovered folder. */
export function inheritedFolderWorkspace(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  folderId: FolderId,
) {
  const index = indexFolders(inputs)
  for (const id of ancestry(index, folderId).slice(0, -1).reverse()) {
    if (draft.excludedIds.includes(id)) break
    const parent = effective(index, draft, id)
    if (parent) return parent.workspaceId
  }
}
/** Roots expand by default; nested branches collapse by default. */
function isFolderExpanded(draft: FolderSyncDraft, folderId: FolderId): boolean {
  return draft.expansion[folderId] ?? draft.roots.some((root) => root.folderId === folderId)
}

/** A later catalog row can sit between two reviewed folders without joining their selection. */
function includedChildren(index: Index, draft: FolderSyncDraft, folderId: FolderId): Folder[] {
  return (index.children.get(folderId) ?? []).flatMap((child) => {
    const member = membership(index, draft, child.id)
    if (member.rootId === child.id || member.excludedBy) return []
    return member.covered ? [child] : includedChildren(index, draft, child.id)
  })
}

/** Keep an unreviewed clone out of the display when its origin is already represented. */
function hasReviewedCheckout(
  index: Index,
  draft: FolderSyncDraft,
  folder: Folder,
  eligible: ReadonlySet<WorkspaceId>,
) {
  if (!folder.primaryCheckoutId || !folder.sameOriginAsPrimary || index.children.has(folder.id))
    return false
  const primaryId = folder.primaryCheckoutId
  const representsOrigin = (id: FolderId) => {
    const member = membership(index, draft, id)
    return member.covered && !member.blockedBy && !index.byId.get(id)?.checkoutPending
  }
  let representative: FolderId | undefined = primaryId
  if (!representsOrigin(primaryId)) {
    representative = undefined
    for (const peer of index.byId.values()) {
      if (
        peer.primaryCheckoutId === primaryId &&
        peer.sameOriginAsPrimary &&
        (representative === undefined || peer.id < representative) &&
        representsOrigin(peer.id)
      )
        representative = peer.id
    }
  }
  if (representative === undefined) return false
  const workspaceId = effective(index, draft, representative)?.workspaceId
  return workspaceId !== undefined && eligible.has(workspaceId)
}

/** Derive the list tree. Access hides a blocked branch's children. */
export function getFolderSyncRows(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  { showBlockedChildren = false } = {},
): readonly FolderSyncRow[] {
  const index = indexFolders(inputs)
  const eligible = eligibleWorkspaceIds(inputs.workspaces)
  function build(
    folder: Folder,
    workspaceId: WorkspaceId,
    assignment: ReadyFolder["assignment"],
  ): FolderSyncRow {
    const blockedBy = blockingFolder(index, draft, ancestry(index, folder.id))
    const children =
      blockedBy && !showBlockedChildren
        ? []
        : includedChildren(index, draft, folder.id).map((child) => {
            const explicit = draft.assignments[child.id]
            return build(
              child,
              explicit ?? workspaceId,
              explicit === undefined ? "inherited" : "explicit",
            )
          })
    return {
      folder,
      workspaceId,
      assignment,
      blockedBy,
      expanded: isFolderExpanded(draft, folder.id),
      children,
      reviewableChildren: blockedBy
        ? []
        : (index.children.get(folder.id) ?? []).filter((child) => {
            const state = membership(index, draft, child.id)
            return (
              child.kind === "repository" &&
              folderAccessState(child) === "ready" &&
              !child.checkoutPending &&
              !state.covered &&
              !state.excludedBy &&
              !hasReviewedCheckout(index, draft, child, eligible)
            )
          }),
    }
  }
  return draft.roots.flatMap((root) => {
    const folder = index.byId.get(root.folderId)
    return folder ? [build(folder, root.workspaceId, "explicit")] : []
  })
}
/** Filter covered suggestions in their supplied order. */
export function getFolderSyncSuggestions(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
): readonly Folder[] {
  const index = indexFolders(inputs)
  return inputs.suggestionIds.flatMap((id) => {
    const folder = index.byId.get(id)
    const checkouts = index.children
      .get(id)
      ?.filter((child) => child.kind === "repository" && folderAccessState(child) === "ready")
    if (
      folder?.checkoutPending ||
      (checkouts?.length && checkouts.every((child) => child.checkoutPending))
    )
      return []
    return folder && !membership(index, draft, id).covered ? [folder] : []
  })
}

/** Preview only the readable, direct repositories supplied for this suggestion. */
export function getSuggestedCheckouts(
  inputs: FolderSyncInputs,
  parentId: FolderId,
  representedCheckoutIds: ReadonlySet<FolderId>,
) {
  return inputs.folders.filter(
    (folder) =>
      folder.parentId === parentId &&
      folder.kind === "repository" &&
      folderAccessState(folder) === "ready" &&
      !folder.checkoutPending &&
      (!folder.sameOriginAsPrimary ||
        !folder.primaryCheckoutId ||
        !representedCheckoutIds.has(folder.primaryCheckoutId)),
  )
}

/** Use the catalog primary or the reviewed checkout with the lowest ID. Keep diverged saved rules visible. */
export function getFolderSyncWorktreeDuplicates(
  roots: readonly FolderSyncRow[],
  workspaces: readonly Workspace[],
  {
    keepVisibleIds = [],
    savedReviewedIds = [],
  }: {
    keepVisibleIds?: readonly FolderId[]
    savedReviewedIds?: readonly FolderId[]
  } = {},
) {
  const byId = new Map<FolderId, FolderSyncRow>()
  const peerByPrimary = new Map<FolderId, FolderSyncRow>()
  function visit(rows: readonly FolderSyncRow[]) {
    for (const row of rows) {
      byId.set(row.folder.id, row)
      const { primaryCheckoutId, sameOriginAsPrimary } = row.folder
      const peer = primaryCheckoutId ? peerByPrimary.get(primaryCheckoutId) : undefined
      if (
        primaryCheckoutId &&
        sameOriginAsPrimary &&
        !row.blockedBy &&
        !row.folder.checkoutPending &&
        (!peer || row.folder.id < peer.folder.id)
      )
        peerByPrimary.set(primaryCheckoutId, row)
      visit(row.children)
    }
  }
  visit(roots)
  const primaryByWorktree = new Map<FolderId, FolderId>()
  const keepVisible = new Set(keepVisibleIds)
  const saved = new Set(savedReviewedIds)
  const eligible = eligibleWorkspaceIds(workspaces)
  for (const [id, row] of byId) {
    const primaryId = row.folder.primaryCheckoutId
    if (
      !primaryId ||
      !row.folder.sameOriginAsPrimary ||
      row.assignment !== "inherited" ||
      row.blockedBy ||
      row.folder.checkoutPending ||
      row.children.length ||
      row.reviewableChildren.length ||
      keepVisible.has(id)
    )
      continue
    const primary = byId.get(primaryId)
    const representative =
      primary &&
      !primary.folder.primaryCheckoutId &&
      !primary.folder.checkoutPending &&
      !primary.blockedBy
        ? primary
        : peerByPrimary.get(primaryId)
    if (
      representative &&
      representative.folder.id !== id &&
      eligible.has(representative.workspaceId) &&
      (!saved.has(id) || row.workspaceId === representative.workspaceId)
    )
      primaryByWorktree.set(id, representative.folder.id)
  }
  return primaryByWorktree
}

/** Keep saved folder rules. Omit new inherited rules represented by a checkout with the same origin. */
export function omitRedundantWorktreeReviews(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  savedReviewedIds: readonly FolderId[] = [],
): FolderSyncDraft {
  if (!draft.reviewedIds) return draft
  const duplicates = getFolderSyncWorktreeDuplicates(
    getFolderSyncRows(inputs, draft),
    inputs.workspaces,
  )
  if (!duplicates.size) return draft
  const saved = new Set(savedReviewedIds)
  return {
    ...draft,
    reviewedIds: draft.reviewedIds.filter((id) => !duplicates.has(id) || saved.has(id)),
  }
}
/** Find the roots that can move under a new or restored parent without clearing other exclusions. */
export function getFolderSyncOverlap(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  folderId: FolderId,
): FolderSyncOverlap {
  const index = indexFolders(inputs)
  if (membership(index, draft, folderId).covered)
    return { affectedRoots: [], sharedWorkspaceId: null }
  const affectedRoots = draft.roots.filter((root) => {
    const chain = ancestry(index, root.folderId)
    const parentIndex = chain.indexOf(folderId)
    return (
      parentIndex >= 0 &&
      parentIndex < chain.length - 1 &&
      !chain.slice(parentIndex + 1).some((id) => draft.excludedIds.includes(id))
    )
  })
  const firstRoot = affectedRoots[0]
  const sharedWorkspaceId =
    firstRoot &&
    affectedRoots.every((root) => root.workspaceId === firstRoot.workspaceId) &&
    hasWorkspace(inputs, firstRoot.workspaceId)
      ? firstRoot.workspaceId
      : null
  return { affectedRoots, sharedWorkspaceId }
}
function reveal(index: Index, draft: FolderSyncDraft, folderId: FolderId): FolderSyncDraft {
  const expansion = { ...draft.expansion }
  for (const id of ancestry(index, folderId).slice(0, -1)) expansion[id] = true
  return { ...draft, expansion }
}

/** Add the known branch at the time of the edit. Later catalog entries stay unapproved. */
function reviewBranch(
  index: Index,
  draft: FolderSyncDraft,
  folderId: FolderId,
): FolderSyncDraft {
  if (draft.reviewedIds === undefined) return draft
  const reviewed = new Set(draft.reviewedIds)
  function visit(id: FolderId) {
    if (draft.excludedIds.includes(id)) return
    reviewed.add(id)
    for (const child of index.children.get(id) ?? []) {
      if (!child.checkoutPending || reviewed.has(child.id)) visit(child.id)
    }
  }
  visit(folderId)
  return { ...draft, reviewedIds: [...reviewed] }
}
/** Expand a pending review only after an explicit access check returns the branch. */
export function reviewAccessibleBranch(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  id: FolderId,
) {
  return reviewBranch(indexFolders(inputs), draft, id)
}
/** Add a root, restore its exclusion, or reveal its existing row. Confirm overlaps separately. */
export function addFolderToDraft(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  folderId: FolderId,
  workspaceId = inputs.workspaces.find(
    (item) => item.kind === "personal" && !item.unavailableReason,
  )?.id ?? inputs.workspaces.find((item) => !item.unavailableReason)?.id,
): FolderSyncDraft {
  const index = indexFolders(inputs)
  if (!index.byId.has(folderId)) return draft
  const state = membership(index, draft, folderId)
  if (state.covered) return reveal(index, draft, state.blockedBy ?? folderId)
  if (getFolderSyncOverlap(inputs, draft, folderId).affectedRoots.length) return draft
  if (state.excludedBy === folderId) return restoreFolderInDraft(inputs, draft, folderId)
  if (!workspaceId || !hasWorkspace(inputs, workspaceId)) return draft
  return reviewBranch(
    index,
    {
      ...clearFolderExclusion(draft, folderId),
      roots: [...draft.roots, { folderId, workspaceId }],
    },
    folderId,
  )
}
function clearFolderExclusion(draft: FolderSyncDraft, folderId: FolderId): FolderSyncDraft {
  if (!draft.excludedIds.includes(folderId)) return draft
  const next = { ...draft, excludedIds: draft.excludedIds.filter((id) => id !== folderId) }
  if (draft.retainedExclusionScopes?.[folderId] !== undefined) {
    const retainedExclusionScopes = { ...draft.retainedExclusionScopes }
    delete retainedExclusionScopes[folderId]
    next.retainedExclusionScopes = retainedExclusionScopes
  }
  return next
}
/** Clear one exclusion while preserving unrelated excluded branches. */
export function restoreFolderInDraft(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  folderId: FolderId,
): FolderSyncDraft {
  const index = indexFolders(inputs)
  if (membership(index, draft, folderId).excludedBy !== folderId) return draft
  return reveal(
    index,
    reviewBranch(index, clearFolderExclusion(draft, folderId), folderId),
    folderId,
  )
}
/** Absorb existing roots in one update and make their choices explicit. */
export function confirmFolderOverlap(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  folderId: FolderId,
  workspaceId: WorkspaceId,
): FolderSyncDraft {
  const index = indexFolders(inputs)
  const overlap = getFolderSyncOverlap(inputs, draft, folderId)
  if (!overlap.affectedRoots.length || !hasWorkspace(inputs, workspaceId)) return draft
  const affected = new Set(overlap.affectedRoots.map((root) => root.folderId))
  const first = draft.roots.findIndex((root) => affected.has(root.folderId))
  const roots = draft.roots.filter((root) => !affected.has(root.folderId))
  const excludedParent = membership(index, draft, folderId).excludedBy === folderId
  if (!excludedParent) roots.splice(first, 0, { folderId, workspaceId })
  const assignments = { ...draft.assignments }
  if (excludedParent) assignments[folderId] = workspaceId
  for (const root of overlap.affectedRoots) assignments[root.folderId] = root.workspaceId
  let next: FolderSyncDraft = {
    ...clearFolderExclusion(draft, folderId),
    roots,
    assignments,
  }
  next = reviewBranch(index, next, folderId)
  for (const root of overlap.affectedRoots) next = reveal(index, next, root.folderId)
  return next
}
/** Set a destination. Moving the representative replaces inherited checkout rules with its origin rule. */
export function setFolderWorkspace(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  folderId: FolderId,
  workspaceId: WorkspaceId,
  savedReviewedIds: readonly FolderId[] = [],
  keepVisibleIds: readonly FolderId[] = [],
): FolderSyncDraft {
  const index = indexFolders(inputs)
  const state = membership(index, draft, folderId)
  if (!state.covered || !hasWorkspace(inputs, workspaceId)) return draft
  let next: FolderSyncDraft
  if (state.rootId === folderId) {
    const roots = draft.roots.map((root) =>
      root.folderId === folderId ? { ...root, workspaceId } : root,
    )
    next = { ...draft, roots }
  } else {
    const inherited = restoreFolderInheritance(draft, folderId)
    next =
      effective(index, inherited, folderId)?.workspaceId === workspaceId
        ? inherited
        : { ...draft, assignments: { ...draft.assignments, [folderId]: workspaceId } }
  }
  if (!savedReviewedIds.length || !next.reviewedIds) return next
  const duplicates = getFolderSyncWorktreeDuplicates(
    getFolderSyncRows(inputs, next),
    inputs.workspaces,
    { keepVisibleIds },
  )
  const previouslyHidden = getFolderSyncWorktreeDuplicates(
    getFolderSyncRows(inputs, draft),
    inputs.workspaces,
    { keepVisibleIds, savedReviewedIds },
  )
  const saved = new Set(savedReviewedIds)
  const assignments = { ...next.assignments }
  const replacedCheckoutApprovals = { ...next.replacedCheckoutApprovals }
  const reviewedIds = next.reviewedIds.filter((id) => {
    const representative = duplicates.get(id)
    if (
      id === folderId ||
      !saved.has(id) ||
      !representative ||
      previouslyHidden.get(id) !== representative
    )
      return true
    if (
      effective(index, draft, representative)?.workspaceId !==
      effective(index, next, representative)?.workspaceId
    ) {
      replacedCheckoutApprovals[id] = representative
      return false
    }
    // An edit outside the representative's branch cannot move a hidden folder approval.
    const previousWorkspace = effective(index, draft, id)?.workspaceId
    if (previousWorkspace && previousWorkspace !== effective(index, next, id)?.workspaceId)
      assignments[id] = previousWorkspace
    return true
  })
  return {
    ...next,
    reviewedIds,
    assignments,
    ...(Object.keys(replacedCheckoutApprovals).length ? { replacedCheckoutApprovals } : {}),
  }
}
/** Remove a nested assignment so it follows its parent. */
function restoreFolderInheritance(draft: FolderSyncDraft, folderId: FolderId): FolderSyncDraft {
  const assignments = { ...draft.assignments }
  delete assignments[folderId]
  return { ...draft, assignments }
}
/** Grant or revoke synthetic access to a protected folder. */
export function setFolderAccess(
  draft: FolderSyncDraft,
  folderId: FolderId,
  granted: boolean,
): FolderSyncDraft {
  const ids = new Set(draft.grantedAccessIds)
  if (granted) ids.add(folderId)
  else ids.delete(folderId)
  return { ...draft, grantedAccessIds: [...ids] }
}
/** Override one disclosure state. */
export function setFolderExpanded(
  draft: FolderSyncDraft,
  folderId: FolderId,
  expanded: boolean,
): FolderSyncDraft {
  return { ...draft, expansion: { ...draft.expansion, [folderId]: expanded } }
}
function includedBranch(index: Index, draft: FolderSyncDraft, folderId: FolderId): FolderId[] {
  if (!membership(index, draft, folderId).covered) return []
  return [
    folderId,
    ...includedChildren(index, draft, folderId).flatMap((child) =>
      includedBranch(index, draft, child.id),
    ),
  ]
}
/** Describe a removal, including overrides below collapsed or blocked branches. */
export function getFolderSyncRemoval(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  folderId: FolderId,
): FolderSyncRemoval {
  const index = indexFolders(inputs)
  const included = includedBranch(index, draft, folderId)
  const immediateChildren = includedChildren(index, draft, folderId).flatMap((child) => {
    const value = effective(index, draft, child.id)
    return value ? [value] : []
  })
  return {
    requiresChoice: included.slice(1).some((id) => draft.assignments[id] !== undefined),
    immediateChildren,
    includedCount: included.length,
  }
}
/** Remove all included descendants or keep immediate children as ordered roots. */
export function removeFolderFromDraft(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  folderId: FolderId,
  choice: "all" | "keep" = "all",
): FolderSyncDraft {
  const index = indexFolders(inputs)
  const state = membership(index, draft, folderId)
  if (!state.covered || !state.rootId) return draft
  const retained =
    choice === "keep" ? getFolderSyncRemoval(inputs, draft, folderId).immediateChildren : []
  const isRoot = state.rootId === folderId
  const roots = [...draft.roots]
  const at = roots.findIndex((root) => root.folderId === state.rootId)
  const inserted = retained.map(({ folderId: id, workspaceId }) => ({
    folderId: id,
    workspaceId,
  }))
  if (isRoot) roots.splice(at, 1, ...inserted)
  else if (inserted.length) roots.splice(at + 1, 0, ...inserted)
  const assignments = { ...draft.assignments }
  const reviewed = draft.reviewedIds && new Set(draft.reviewedIds)
  const previewScopes = draft.retainedExclusionScopes
  const parentRoot = membership(index, { ...draft, roots }, folderId).rootId
  const needsExclusion = !isRoot || parentRoot !== null
  if (isRoot) {
    delete assignments[folderId]
    if (!needsExclusion) reviewed?.delete(folderId)
  }
  let excludedIds = needsExclusion
    ? [...new Set([...draft.excludedIds, folderId])]
    : [...draft.excludedIds]
  if (isRoot && choice === "all")
    for (const folder of inputs.folders) {
      const chain = ancestry(index, folder.id)
      if (!chain.includes(folderId) || roots.some((root) => chain.includes(root.folderId)))
        continue
      delete assignments[folder.id]
      reviewed?.delete(folder.id)
      const excludedAt = excludedIds.indexOf(folder.id)
      if (excludedAt >= 0 && !previewScopes?.[folder.id]) excludedIds.splice(excludedAt, 1)
    }
  for (const child of retained) delete assignments[child.folderId]
  const retainedExclusionScopes: Record<FolderId, FolderId> = {}
  if (previewScopes) {
    const remainingBranches = new Set(roots.flatMap((root) => ancestry(index, root.folderId)))
    const rootIds = new Set(roots.map((root) => root.folderId))
    const discardedBranches = new Set<FolderId>()
    if (isRoot && retained.length === 0) discardedBranches.add(folderId)
    excludedIds = excludedIds.filter((id) => {
      const chain = ancestry(index, id)
      const priorScope = previewScopes[id]
      if (chain.some((ancestor) => rootIds.has(ancestor))) {
        if (priorScope) retainedExclusionScopes[id] = priorScope
        return true
      }
      const scope =
        isRoot && retained.length && chain.includes(folderId) ? folderId : priorScope
      if (!scope) return true
      if (remainingBranches.has(scope)) {
        retainedExclusionScopes[id] = scope
        return true
      }
      discardedBranches.add(id)
      reviewed?.delete(id)
      return false
    })
    if (discardedBranches.size) {
      for (const id of Object.keys(assignments)) {
        const chain = ancestry(index, id)
        if (chain.some((ancestor) => rootIds.has(ancestor))) continue
        if (
          discardedBranches.has(id) ||
          chain.some((ancestor) => discardedBranches.has(ancestor))
        )
          delete assignments[id]
      }
    }
  }
  const reviewedIds = reviewed && [...reviewed]
  return {
    ...draft,
    roots,
    assignments,
    excludedIds,
    reviewedIds,
    ...(previewScopes ? { retainedExclusionScopes } : {}),
  }
}

/** Return the effective assignments that the user reviewed, including blocked folders. */
export function getReviewedFolderAssignments(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
): readonly (ReadyFolder & { blockedBy: FolderId | null })[] {
  const index = indexFolders(inputs)
  return inputs.folders.flatMap((folder) => {
    const assignment = effective(index, draft, folder.id)
    return assignment
      ? [{ ...assignment, blockedBy: membership(index, draft, folder.id).blockedBy }]
      : []
  })
}

/** Traverse included folders with current folder and workspace access. Counts do not matter. */
export function getFolderSyncReady(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
): readonly ReadyFolder[] {
  const index = indexFolders(inputs)
  const ready: ReadyFolder[] = []
  function visit(
    folderId: FolderId,
    workspaceId: WorkspaceId,
    assignment: ReadyFolder["assignment"],
  ): void {
    const folder = index.byId.get(folderId)
    if (
      !folder ||
      draft.excludedIds.includes(folderId) ||
      (draft.reviewedIds !== undefined && !draft.reviewedIds.includes(folderId)) ||
      blockingFolder(index, draft, ancestry(index, folderId))
    )
      return
    if (
      inputs.workspaces.some(
        (workspace) => workspace.id === workspaceId && !workspace.unavailableReason,
      )
    )
      ready.push({ folderId, workspaceId, assignment })
    for (const child of includedChildren(index, draft, folderId)) {
      const explicit = draft.assignments[child.id]
      visit(
        child.id,
        explicit ?? workspaceId,
        explicit === undefined ? "inherited" : "explicit",
      )
    }
  }
  for (const root of draft.roots) visit(root.folderId, root.workspaceId, "explicit")
  return ready
}

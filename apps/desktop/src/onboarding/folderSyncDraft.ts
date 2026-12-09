/** Stable catalog identities and destination identities. */
export type FolderId = string
export type WorkspaceId = string
/** A host folder. The path is a display label, never a filesystem input. */
export type Folder = {
  id: FolderId
  parentId: FolderId | null
  name: string
  displayPath: string
  kind: "folder" | "repository"
  access: "ready" | "requires-access"
  organizationLabel?: string
  counts?: { sessions?: number; clones?: number; worktrees?: number }
}
/** A destination supplied by the host. */
export type Workspace = { id: WorkspaceId; kind: "personal" | "team"; label: string }
/** The standalone step's catalog and suggestion inputs. */
export type FolderSyncInputs = {
  folders: readonly Folder[]
  suggestionIds: readonly FolderId[]
  workspaces: readonly Workspace[]
}
/** Ordered explicit roots used to initialize a draft. */
export type FolderSyncSeed = {
  roots: readonly { folderId: FolderId; workspaceId: WorkspaceId }[]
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
  { kind: "picked"; folderId: FolderId; changes?: FolderPickerChanges } | { kind: "cancelled" }
export type AccessOutcome = "granted" | "denied"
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
  startSync(ready: readonly ReadyFolder[]): void | Promise<void>
  onBack(): void
  onContinueLocally(): void
}
/** The draft stores intent independently of derived membership and rows. */
export type FolderSyncDraft = {
  roots: readonly { folderId: FolderId; workspaceId: WorkspaceId }[]
  assignments: Readonly<Record<FolderId, WorkspaceId>>
  excludedIds: readonly FolderId[]
  retainedExclusionScopes: Readonly<Record<FolderId, FolderId>>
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
function indexFolders(inputs: FolderSyncInputs): Index {
  const byId = new Map(inputs.folders.map((folder) => [folder.id, folder]))
  const children = new Map<FolderId, Folder[]>()
  for (const folder of inputs.folders)
    if (folder.parentId !== null)
      children.set(folder.parentId, [...(children.get(folder.parentId) ?? []), folder])
  return { byId, children }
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
/** Start an independent draft from a host seed. */
export function createFolderSyncDraft(
  _inputs: FolderSyncInputs,
  seed?: FolderSyncSeed,
): FolderSyncDraft {
  return {
    roots: seed?.roots.map((root) => ({ ...root })) ?? [],
    assignments: {},
    excludedIds: [],
    retainedExclusionScopes: {},
    grantedAccessIds: [],
    expansion: {},
  }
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
  const blockedBy =
    chain.find(
      (id) =>
        index.byId.get(id)?.access === "requires-access" &&
        !draft.grantedAccessIds.includes(id),
    ) ?? null
  return { covered: true, rootId, excludedBy: null, blockedBy }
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
/** Roots expand by default; nested branches collapse by default. */
function isFolderExpanded(draft: FolderSyncDraft, folderId: FolderId): boolean {
  return draft.expansion[folderId] ?? draft.roots.some((root) => root.folderId === folderId)
}
/** Derive the list tree. Access hides a blocked branch's children. */
export function getFolderSyncRows(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
): readonly FolderSyncRow[] {
  const index = indexFolders(inputs)
  function build(
    folder: Folder,
    workspaceId: WorkspaceId,
    assignment: ReadyFolder["assignment"],
  ): FolderSyncRow {
    const blockedBy =
      ancestry(index, folder.id).find(
        (id) =>
          index.byId.get(id)?.access === "requires-access" &&
          !draft.grantedAccessIds.includes(id),
      ) ?? null
    const children = blockedBy
      ? []
      : (index.children.get(folder.id) ?? [])
          .filter((child) => !draft.excludedIds.includes(child.id))
          .map((child) => {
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
    return folder && !membership(index, draft, id).covered ? [folder] : []
  })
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
/** Add a root, restore its exclusion, or reveal its existing row. Confirm overlaps separately. */
export function addFolderToDraft(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  folderId: FolderId,
  workspaceId = inputs.workspaces.find((item) => item.kind === "personal")?.id ??
    inputs.workspaces[0]?.id,
): FolderSyncDraft {
  const index = indexFolders(inputs)
  if (!index.byId.has(folderId)) return draft
  const state = membership(index, draft, folderId)
  if (state.covered) return reveal(index, draft, state.blockedBy ?? folderId)
  if (getFolderSyncOverlap(inputs, draft, folderId).affectedRoots.length) return draft
  if (state.excludedBy === folderId) return restoreFolderInDraft(inputs, draft, folderId)
  if (!workspaceId || !hasWorkspace(inputs, workspaceId)) return draft
  return {
    ...clearFolderExclusion(draft, folderId),
    roots: [...draft.roots, { folderId, workspaceId }],
  }
}

function clearFolderExclusion(draft: FolderSyncDraft, folderId: FolderId): FolderSyncDraft {
  if (!draft.excludedIds.includes(folderId)) return draft
  const retainedExclusionScopes = { ...draft.retainedExclusionScopes }
  delete retainedExclusionScopes[folderId]
  return {
    ...draft,
    excludedIds: draft.excludedIds.filter((id) => id !== folderId),
    retainedExclusionScopes,
  }
}

/** Clear one exclusion while preserving unrelated excluded branches. */
export function restoreFolderInDraft(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  folderId: FolderId,
): FolderSyncDraft {
  const index = indexFolders(inputs)
  if (membership(index, draft, folderId).excludedBy !== folderId) return draft
  return reveal(index, clearFolderExclusion(draft, folderId), folderId)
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
  for (const root of overlap.affectedRoots) next = reveal(index, next, root.folderId)
  return next
}
/** Assign a destination or restore mock-parity inheritance when it matches the parent. */
export function setFolderWorkspace(
  inputs: FolderSyncInputs,
  draft: FolderSyncDraft,
  folderId: FolderId,
  workspaceId: WorkspaceId,
): FolderSyncDraft {
  const index = indexFolders(inputs)
  const state = membership(index, draft, folderId)
  if (!state.covered || !hasWorkspace(inputs, workspaceId)) return draft
  if (state.rootId === folderId)
    return {
      ...draft,
      roots: draft.roots.map((root) =>
        root.folderId === folderId ? { ...root, workspaceId } : root,
      ),
    }
  const parentId = index.byId.get(folderId)?.parentId
  if (parentId && effective(index, draft, parentId)?.workspaceId === workspaceId)
    return restoreFolderInheritance(draft, folderId)
  return { ...draft, assignments: { ...draft.assignments, [folderId]: workspaceId } }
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
    ...(index.children.get(folderId) ?? []).flatMap((child) =>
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
  const immediateChildren = (index.children.get(folderId) ?? []).flatMap((child) => {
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
  const exclusions = isRoot
    ? [...draft.excludedIds]
    : [...new Set([...draft.excludedIds, folderId])]
  const retainedExclusionScopes: Record<FolderId, FolderId> = {}
  const rootIds = new Set(roots.map((root) => root.folderId))
  const remainingBranches = new Set(roots.flatMap((root) => ancestry(index, root.folderId)))
  const discardedBranches = new Set<FolderId>()
  if (isRoot && !retained.length) discardedBranches.add(folderId)
  const excludedIds = exclusions.filter((id) => {
    const chain = ancestry(index, id)
    const priorScope = draft.retainedExclusionScopes[id]
    if (chain.some((ancestor) => rootIds.has(ancestor))) {
      if (priorScope) retainedExclusionScopes[id] = priorScope
      return true
    }

    // Keep exclusions from the removed branch while it still has retained roots.
    const scope = isRoot && retained.length && chain.includes(folderId) ? folderId : priorScope
    if (!scope || !remainingBranches.has(scope)) {
      discardedBranches.add(id)
      return false
    }
    retainedExclusionScopes[id] = scope
    return true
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
  for (const child of retained) delete assignments[child.folderId]
  return { ...draft, roots, assignments, excludedIds, retainedExclusionScopes }
}
/** Return accessible assignments to current workspaces in display order. */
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
      ancestry(index, folderId).some(
        (id) =>
          index.byId.get(id)?.access === "requires-access" &&
          !draft.grantedAccessIds.includes(id),
      )
    )
      return
    if (hasWorkspace(inputs, workspaceId)) ready.push({ folderId, workspaceId, assignment })
    for (const child of index.children.get(folderId) ?? []) {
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

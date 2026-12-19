import {
  addFolderToDraft,
  confirmFolderOverlap,
  folderAccessState,
  getFolderSyncOverlap,
  getFolderSyncRows,
  inheritedFolderWorkspace,
  getReviewedFolderAssignments,
  omitRedundantWorktreeReviews,
  type Folder,
  type FolderSyncDraft,
  type FolderSyncInputs,
  type FolderSyncRow,
} from "./folderSyncDraft"

/** Keep the picked catalog and proposed choices separate from the saved editor. */
export type FolderReview = {
  kind: "review"
  folder: Folder
  catalog: FolderSyncInputs
  selection: FolderSyncDraft
  needsChoice: boolean
  hasSavedChoices: boolean
}

/** Only the final confirmation can submit the selection. */
export function startFolderReview(
  catalog: FolderSyncInputs,
  saved: FolderSyncDraft,
  folder: Folder,
): FolderReview | null {
  const overlap = getFolderSyncOverlap(catalog, saved, folder.id)
  const available = catalog.workspaces.filter((item) => !item.unavailableReason)
  const inherited = inheritedFolderWorkspace(catalog, saved, folder.id)
  const shared = available.find((item) => item.id === overlap.sharedWorkspaceId)
  const destination =
    available.find((item) => item.id === inherited)?.id ??
    shared?.id ??
    available.find((item) => item.kind === "personal")?.id ??
    (available.length === 1 ? available[0]?.id : undefined)
  // Build the visible hierarchy even if the user must choose between teams.
  const provisional = destination ?? available[0]?.id
  if (!provisional) return null
  const hasSavedChoices = overlap.affectedRoots.length > 0
  const selection = (hasSavedChoices ? confirmFolderOverlap : addFolderToDraft)(
    catalog,
    saved,
    folder.id,
    provisional,
  )
  return {
    kind: "review",
    folder,
    catalog,
    selection,
    hasSavedChoices,
    needsChoice: !destination,
  }
}

/** Finish the initial saved-folder checks without importing later folders or changing ancestry. */
export function resolveReviewAccess(
  review: FolderReview,
  byId: ReadonlyMap<string, Folder>,
): FolderReview {
  const { catalog } = review
  if (!catalog.folders.some((folder) => folder.accessPending)) return review
  const folders = catalog.folders.map((folder) => {
    if (!folder.accessPending) return folder
    const checked = byId.get(folder.id)
    if (!checked || checked.accessPending) return folder
    return {
      ...folder,
      access: checked.access,
      accessState: folderAccessState(checked),
      accessPending: false,
    }
  })
  return { ...review, catalog: { ...catalog, folders } }
}

/** Return the selected branch only. A blocked parent must keep its known children visible. */
export function reviewRows(review: FolderReview, savedIds: readonly string[]) {
  const { catalog, selection, folder } = review
  const visible = omitRedundantWorktreeReviews(catalog, selection, savedIds)
  const rows = getFolderSyncRows(catalog, visible, { showBlockedChildren: true })
  const branch: { row: FolderSyncRow; depth: number; parent?: FolderSyncRow | undefined }[] = []
  function visit(row: FolderSyncRow, parent?: FolderSyncRow, depth = 0) {
    if (parent || row.folder.id === folder.id) {
      branch.push({ row, parent, depth })
      for (const child of row.children) visit(child, row, depth + 1)
    } else {
      for (const child of row.children) visit(child)
    }
  }
  for (const root of rows) visit(root)
  return branch
}

/** A later catalog can change ancestry or checkout grouping without changing the saved revision. */
export function reviewMatchesCatalog(
  review: FolderReview,
  latest: FolderSyncInputs,
  savedIds: readonly string[],
) {
  if (
    review.catalog.folders === latest.folders &&
    review.catalog.workspaces === latest.workspaces
  )
    return true
  function assignments(inputs: FolderSyncInputs) {
    const selection = omitRedundantWorktreeReviews(inputs, review.selection, savedIds)
    return getReviewedFolderAssignments(inputs, selection)
  }
  const before = assignments(review.catalog)
  const after = new Map(assignments(latest).map((item) => [item.folderId, item]))
  return (
    before.length === after.size &&
    before.every((item) => {
      const current = after.get(item.folderId)
      return (
        current?.workspaceId === item.workspaceId &&
        current.assignment === item.assignment &&
        current.blockedBy === item.blockedBy
      )
    })
  )
}

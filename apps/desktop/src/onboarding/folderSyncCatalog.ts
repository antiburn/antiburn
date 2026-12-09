import type { Folder, FolderId } from "./folderSyncDraft"

/** Picker changes to apply over the latest host catalog. */
export type PickedFolders = {
  additions: ReadonlyMap<FolderId, Folder>
  parents: ReadonlyMap<FolderId, { before: FolderId | null; after: FolderId | null }>
}

/** Keep the host's folder data. Apply a picked parent while the host still has the old parent. */
export function mergePickedFolders(
  host: readonly Folder[],
  picked: PickedFolders,
): readonly Folder[] {
  const folders = new Map(host.map((folder) => [folder.id, folder]))
  for (const [id, folder] of picked.additions) if (!folders.has(id)) folders.set(id, folder)
  return [...folders.values()].map((folder) => {
    const parent = picked.parents.get(folder.id)
    return parent && folder.parentId === parent.before
      ? { ...folder, parentId: parent.after }
      : folder
  })
}

/** Save only picker additions and parent changes. The picker returns a full snapshot. */
export function recordPickedFolders(
  picked: PickedFolders,
  before: readonly Folder[],
  after: readonly Folder[],
): PickedFolders {
  const previousFolders = new Map(before.map((folder) => [folder.id, folder]))
  const additions = new Map(picked.additions)
  const parents = new Map(picked.parents)
  for (const folder of after) {
    const previous = previousFolders.get(folder.id)
    if (!previous) additions.set(folder.id, folder)
    else if (previous.parentId !== folder.parentId) {
      const priorChange = parents.get(folder.id)
      parents.set(folder.id, {
        before:
          priorChange?.after === previous.parentId ? priorChange.before : previous.parentId,
        after: folder.parentId,
      })
    }
  }
  return { additions, parents }
}

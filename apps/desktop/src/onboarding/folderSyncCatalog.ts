import type { Folder, FolderPickerChanges } from "./folderSyncDraft"

/** Keep host folder data. Apply picker changes in order when the old parent matches. */
export function mergePickedFolders(
  host: readonly Folder[],
  picked: FolderPickerChanges,
): readonly Folder[] {
  const folders = new Map(host.map((folder) => [folder.id, folder]))
  for (const folder of picked.additions) {
    if (!folders.has(folder.id)) folders.set(folder.id, folder)
  }
  for (const change of picked.parentChanges) {
    const folder = folders.get(change.folderId)
    if (folder && folder.parentId === change.before)
      folders.set(folder.id, { ...folder, parentId: change.after })
  }
  return [...folders.values()]
}

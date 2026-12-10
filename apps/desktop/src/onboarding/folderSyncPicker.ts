import { homeDir } from "@tauri-apps/api/path"
import { open } from "@tauri-apps/plugin-dialog"
import type { Folder, PickerOutcome } from "./folderSyncDraft"

function pathKey(path: string, home: string) {
  if (path === "~" || path.startsWith("~/")) path = `${home}${path.slice(1)}`
  const windows = /^[a-z]:[\\/]|^\\\\/i.test(path)
  const normalized = windows ? path.replaceAll("\\", "/").toLowerCase() : path
  return normalized.replace(/\/+$/, "") || "/"
}

function contains(parent: string, child: string) {
  return child !== parent && child.startsWith(parent === "/" ? parent : `${parent}/`)
}

/** Choose one directory and reconcile its path with the preview catalog. */
export async function pickFolderSyncDirectory(
  folders: readonly Folder[],
): Promise<PickerOutcome> {
  const path = await open({ title: "Choose a folder", directory: true, multiple: false })
  if (path === null) return { kind: "cancelled" }
  return inspectPreviewFolder(folders, path)
}

/** Describe a preview path without reading the chosen directory. */
export async function inspectPreviewFolder(
  folders: readonly Folder[],
  path: string,
): Promise<Extract<PickerOutcome, { kind: "picked" }>> {
  const home = (await homeDir()).replace(/[\\/]+$/, "")
  const key = pathKey(path, home)
  const paths = folders.map((folder) => ({ folder, key: pathKey(folder.displayPath, home) }))
  const existing = paths.find((entry) => entry.key === key)
  if (existing) return { kind: "picked", folderId: existing.folder.id }

  const parent = paths.reduce<(typeof paths)[number] | undefined>((nearest, entry) => {
    return contains(entry.key, key) && (!nearest || entry.key.length > nearest.key.length)
      ? entry
      : nearest
  }, undefined)
  const keysById = new Map(paths.map((entry) => [entry.folder.id, entry.key]))
  const folderId = `picked:${key}`
  const parentChanges = paths.flatMap((entry) => {
    const current = entry.folder
    const currentParent = current.parentId && keysById.get(current.parentId)
    return contains(key, entry.key) && (!currentParent || !contains(key, currentParent))
      ? [{ folderId: current.id, before: current.parentId, after: folderId }]
      : []
  })
  const parts = /^[a-z]:[\\/]|^\\\\/i.test(path) ? path.split(/[\\/]/) : path.split("/")
  return {
    kind: "picked",
    folderId,
    changes: {
      additions: [
        {
          id: folderId,
          parentId: parent?.folder.id ?? null,
          name: parts.filter(Boolean).at(-1) ?? path,
          displayPath: path,
          kind: "folder",
          access: "ready",
          counts: { sessions: 0 },
        },
      ],
      parentChanges,
    },
  }
}

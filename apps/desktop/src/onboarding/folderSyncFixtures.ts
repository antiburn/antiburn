import type { Folder, FolderSyncInputs, FolderSyncSeed, Workspace } from "./folderSyncDraft"

/** Named synthetic previews share a stable catalog and workspace identity. */
export const folderSyncScenarios = [
  "empty",
  "no-suggestions",
  "large",
  "overlap-shared",
  "overlap-mixed",
  "removal",
  "access-parent",
  "nested-review",
  "workspace-change",
] as const

/** A scenario accepted by the folder editor preview. */
export type FolderSyncScenario = (typeof folderSyncScenarios)[number]

/** Synthetic scenarios supply catalog data and initial folder choices. */
export type FolderSyncFixture = {
  inputs: FolderSyncInputs
  seed: FolderSyncSeed
}

export const personalWorkspaceId = "personal"
export const teamWorkspaceId = "studio-team"
const workspaces: readonly Workspace[] = [
  { id: personalWorkspaceId, kind: "personal", label: "Personal" },
  { id: teamWorkspaceId, kind: "team", label: "Studio Team" },
]
const folder = (
  id: string,
  parentId: string | null,
  name: string,
  displayPath: string,
  options: Partial<Folder> = {},
): Folder => ({ id, parentId, name, displayPath, kind: "folder", access: "ready", ...options })
const folders: readonly Folder[] = [
  folder("work", null, "Work", "~/Work", { counts: { sessions: 10 } }),
  folder("projects", "work", "Projects", "~/Work/Projects", { counts: { sessions: 16 } }),
  folder("antiburn", "projects", "Antiburn", "~/Work/Projects/Antiburn", {
    kind: "repository",
    organizationLabel: "Studio Team",
    counts: { sessions: 128, clones: 2, worktrees: 3 },
  }),
  folder("app", "antiburn", "Desktop app", "~/Work/Projects/Antiburn/Desktop app", {
    counts: { sessions: 42 },
  }),
  folder("website", "projects", "Website", "~/Work/Projects/Website", {
    kind: "repository",
    counts: { sessions: 48, worktrees: 1 },
  }),
  folder("experiments", "projects", "Experiments", "~/Work/Projects/Experiments", {
    counts: { sessions: 8 },
  }),
  folder("design", "work", "Design", "~/Work/Design", { counts: { sessions: 18 } }),
  folder("research", "work", "Research", "~/Work/Research", { counts: { sessions: 24 } }),
  folder("prototypes", "work", "Prototypes", "~/Work/Prototypes", { counts: { sessions: 19 } }),
  folder("studio", null, "Studio", "~/Studio", {
    kind: "repository",
    organizationLabel: "Studio Team",
    counts: { sessions: 34, worktrees: 2 },
  }),
  folder("studio-brand", "studio", "Brand", "~/Studio/Brand", {
    kind: "repository",
    counts: { sessions: 12 },
  }),
  folder("studio-campaigns", "studio", "Campaigns", "~/Studio/Campaigns", {
    counts: { sessions: 8 },
  }),
  folder("sandbox", null, "Sandbox", "~/Sandbox", { counts: { sessions: 12 } }),
  folder("archive", null, "Archive", "~/Archive", { counts: { sessions: 6 } }),
  folder("archive-2025", "archive", "2025", "~/Archive/2025", { counts: { sessions: 4 } }),
  folder("desktop", null, "Desktop", "~/Desktop", { access: "requires-access" }),
  folder("documents", null, "Documents", "~/Documents", { access: "requires-access" }),
  folder("downloads", null, "Downloads", "~/Downloads", { access: "requires-access" }),
  folder("tooling", null, "Tooling", "~/Code/Tooling", {
    kind: "repository",
    organizationLabel: "Studio Team",
    counts: { sessions: 62, worktrees: 2 },
  }),
  folder("client-portal", null, "Client portal", "~/Code/Client portal", {
    kind: "repository",
    organizationLabel: "Studio Team",
    counts: { sessions: 73, worktrees: 1 },
  }),
  folder("docs-site", null, "Docs site", "~/Code/Docs site", {
    kind: "repository",
    counts: { sessions: 31, worktrees: 1 },
  }),
  folder("learning", null, "Learning", "~/Learning", { counts: { sessions: 11 } }),
  folder("new-project", null, "New project", "~/New project", { counts: { sessions: 0 } }),
  folder("protected-parent", null, "Protected parent", "~/Protected parent", {
    access: "requires-access",
    counts: { sessions: 2 },
  }),
  folder(
    "protected-child",
    "protected-parent",
    "Protected child",
    "~/Protected parent/Protected child",
    { counts: { sessions: 1 } },
  ),
  folder("projects-archive", null, "Projects-archive", "~/Work/Projects-archive", {
    counts: { sessions: 3 },
  }),
]
const suggestionIds = ["studio", "sandbox", "archive", "design"] as const
const root = (folderId: string, workspaceId = personalWorkspaceId) => ({
  folderId,
  workspaceId,
})

/** Create deterministic preview data without sharing mutable draft state. */
export function createFolderSyncFixture(scenario: FolderSyncScenario): FolderSyncFixture {
  const inputs = { folders, suggestionIds, workspaces }
  if (scenario === "workspace-change") {
    return {
      inputs: {
        ...inputs,
        folders: folders.map((entry) => {
          if (entry.id === "studio")
            return {
              ...entry,
              name: "Studio Customer Platform Infrastructure and Developer Experience Projects",
            }
          if (entry.id === "studio-brand")
            return { ...entry, name: "customer-platform-infrastructure" }
          return entry
        }),
        workspaces: workspaces.map((workspace) =>
          workspace.kind === "team"
            ? { ...workspace, label: "Antiburn Research and Platform Engineering" }
            : workspace,
        ),
      },
      seed: { roots: [root("studio")] },
    }
  }
  if (scenario === "no-suggestions") {
    return { inputs: { ...inputs, suggestionIds: [] }, seed: { roots: [] } }
  }
  if (scenario === "nested-review") {
    return { inputs, seed: { roots: [root("studio")], reviewedIds: ["studio"] } }
  }
  let roots: FolderSyncSeed["roots"] = []
  if (scenario === "large")
    roots = [
      root("projects", teamWorkspaceId),
      root("documents"),
      root("tooling", teamWorkspaceId),
      root("research"),
      root("client-portal", teamWorkspaceId),
      root("prototypes"),
      root("docs-site", teamWorkspaceId),
      root("learning"),
    ]
  if (scenario === "overlap-shared") roots = [root("studio-brand"), root("studio-campaigns")]
  if (scenario === "overlap-mixed")
    roots = [root("studio-brand"), root("studio-campaigns", teamWorkspaceId)]
  if (scenario === "removal") roots = [root("projects"), root("studio", teamWorkspaceId)]
  if (scenario === "access-parent") roots = [root("protected-parent")]
  return { inputs, seed: { roots } }
}

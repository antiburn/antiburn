import {
  Folder as FolderIcon,
  FolderGit2,
  FolderLock,
  GitBranch,
  MessageSquare,
} from "lucide-react"
import { siGithub } from "simple-icons"
import { Tooltip } from "../components/presentation/Tooltip"
import type { Folder } from "./folderSyncDraft"

const countScope = "Local sessions from the last 30 days. Collapsed folders include subfolders."

export function FolderSyncIdentity({
  folder,
  blocked = false,
  childCount = 0,
  collapsed = childCount > 0,
  showWorktreeCount = true,
}: {
  folder: Folder
  blocked?: boolean
  childCount?: number
  collapsed?: boolean
  showWorktreeCount?: boolean
}) {
  const isRepository = folder.kind === "repository"
  const Icon = blocked ? FolderLock : isRepository ? FolderGit2 : FolderIcon
  const counts = folder.counts
  const worktrees = counts?.worktrees
  const sessionCount = folder.sessionCount
  const hasSessions = (sessionCount?.subtree ?? counts?.sessions ?? 0) > 0
  let iconLabel = hasSessions ? "Folder with sessions" : "Local folder"
  if (blocked) iconLabel = "Access needed"
  else if (isRepository) iconLabel = "Git repository"

  let sessionLabel: string | undefined
  if (sessionCount) {
    const count = collapsed ? sessionCount.subtree : sessionCount.exact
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
      <Tooltip label={iconLabel}>
        <span className="inline-flex" role="img" aria-label={iconLabel} tabIndex={0}>
          <Icon size={20} className="folder-sync-glyph text-onboarding-muted" aria-hidden />
        </span>
      </Tooltip>
      <div className="folder-sync-identity">
        <div className="folder-sync-title">
          <strong className="type-title-3 font-medium!" title={folder.name}>
            {folder.name}
          </strong>
          {folder.organizationLabel && (
            <Tooltip
              label={`This repository’s GitHub origin matches ${folder.organizationLabel}’s organization.`}
            >
              <span
                className="folder-sync-badge type-caption"
                role="img"
                aria-label={`${folder.organizationLabel} GitHub organization for ${folder.name}`}
                tabIndex={0}
              >
                <svg viewBox="0 0 24 24" width={11} height={11} aria-hidden>
                  <path d={siGithub.path} fill="currentColor" />
                </svg>
                {folder.organizationLabel}
              </span>
            </Tooltip>
          )}
        </div>
        <div className="folder-sync-metadata type-callout text-onboarding-muted">
          <span className="folder-sync-path" title={folder.displayPath}>
            {folder.displayPath}
          </span>
          {blocked && <span className="folder-sync-warning">Access needed</span>}
          <>
            {sessionLabel && (
              <span aria-description={countScope} title={countScope}>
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
            {showWorktreeCount && !!worktrees && (
              <span>
                <GitBranch size={12} aria-hidden />
                {worktrees} {worktrees === 1 ? "worktree" : "worktrees"}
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

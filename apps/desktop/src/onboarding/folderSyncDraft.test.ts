import { describe, expect, it } from "vitest"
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
  getFolderSyncWorkspace,
  getFolderSyncWorktreeDuplicates,
  getReviewedFolderAssignments,
  getSuggestedCheckouts,
  isFolderAncestor,
  omitRedundantWorktreeReviews,
  removeFolderFromDraft,
  restoreFolderInDraft,
  setFolderAccess,
  setFolderExpanded,
  setFolderWorkspace,
} from "./folderSyncDraft"
import {
  createFolderSyncFixture,
  personalWorkspaceId,
  teamWorkspaceId,
} from "./folderSyncFixtures"

const ids = (value: readonly { folderId: string }[]) => value.map((item) => item.folderId)

it("keeps empty suggestions separate and accepts a zero-session folder", () => {
  const { inputs, seed } = createFolderSyncFixture("empty")
  let draft = createFolderSyncDraft(inputs, seed)
  expect(draft.roots).toEqual([])
  expect(getFolderSyncSuggestions(inputs, draft).map((item) => item.id)).toEqual([
    "studio",
    "sandbox",
    "archive",
    "design",
  ])
  expect(getFolderSyncReady(inputs, draft)).toEqual([])
  draft = addFolderToDraft(inputs, draft, "new-project")
  expect(getFolderSyncReady(inputs, draft)).toEqual([
    { folderId: "new-project", workspaceId: personalWorkspaceId, assignment: "explicit" },
  ])
  expect(inputs.folders.find((item) => item.id === "new-project")?.counts?.sessions).toBe(0)
})

it("uses exact catalog ancestry and prevents duplicates under collapsed and blocked parents", () => {
  const { inputs } = createFolderSyncFixture("empty")
  expect(isFolderAncestor(inputs, "projects", "app")).toBe(true)
  expect(isFolderAncestor(inputs, "projects", "projects-archive")).toBe(false)
  let draft = addFolderToDraft(inputs, createFolderSyncDraft(inputs), "projects")
  draft = setFolderExpanded(draft, "antiburn", false)
  const before = draft.roots
  draft = addFolderToDraft(inputs, draft, "app")
  expect(draft.roots).toEqual(before)
  expect(draft.expansion.antiburn).toBe(true)
  draft = addFolderToDraft(inputs, draft, "protected-parent")
  expect(getFolderSyncMembership(inputs, draft, "protected-child")).toEqual({
    covered: true,
    rootId: "protected-parent",
    excludedBy: null,
    blockedBy: "protected-parent",
  })
  draft = addFolderToDraft(inputs, draft, "protected-child")
  expect(ids(draft.roots)).toEqual(["projects", "protected-parent"])
  expect(getFolderSyncRows(inputs, draft).at(-1)?.children).toEqual([])
})

it("keeps new descendants outside a reviewed branch until explicitly added", () => {
  const { inputs } = createFolderSyncFixture("empty")
  const seed = { roots: [], reviewedIds: [] }
  const draft = addFolderToDraft(inputs, createFolderSyncDraft(inputs, seed), "projects")
  const latest = {
    ...inputs,
    folders: [
      ...inputs.folders,
      {
        id: "new-child",
        parentId: "projects",
        name: "New child",
        displayPath: "~/Projects/New child",
        kind: "folder" as const,
        access: "ready" as const,
      },
    ],
    suggestionIds: ["new-child"],
  }
  expect(ids(getReviewedFolderAssignments(latest, draft))).not.toContain("new-child")
  expect(getFolderSyncSuggestions(latest, draft).map(({ id }) => id)).toEqual(["new-child"])
  const added = addFolderToDraft(latest, draft, "new-child", teamWorkspaceId)
  expect(
    getFolderSyncReady(latest, added).filter(({ folderId }) => folderId === "new-child"),
  ).toEqual([{ folderId: "new-child", workspaceId: teamWorkspaceId, assignment: "explicit" }])

  const removed = removeFolderFromDraft(latest, added, "new-child")
  expect(removed.excludedIds).toContain("new-child")
  expect(removed.reviewedIds).toContain("new-child")
  expect(getFolderSyncMembership(latest, removed, "new-child").excludedBy).toBe("new-child")
})

it("does not create a separate folder approval for a worktree represented by its primary", () => {
  const { inputs } = createFolderSyncFixture("empty")
  const catalog = {
    ...inputs,
    folders: [
      ...inputs.folders,
      {
        id: "worktree",
        parentId: "projects",
        primaryCheckoutId: "antiburn",
        sameOriginAsPrimary: true,
        name: "Antiburn hotfix",
        displayPath: "~/Projects/Antiburn hotfix",
        kind: "repository" as const,
        access: "ready" as const,
      },
    ],
  }
  const empty = createFolderSyncDraft(catalog)
  const draft = addFolderToDraft(catalog, empty, "projects")
  const moved = setFolderWorkspace(catalog, draft, "antiburn", teamWorkspaceId)
  expect(
    getFolderSyncWorktreeDuplicates(getFolderSyncRows(catalog, moved), catalog.workspaces),
  ).toEqual(new Map([["worktree", "antiburn"]]))
  const added = omitRedundantWorktreeReviews(catalog, moved)
  expect(ids(getFolderSyncReady(catalog, added))).toContain("antiburn")
  expect(ids(getReviewedFolderAssignments(catalog, added))).not.toContain("worktree")
  const reopened = createFolderSyncDraft(catalog, {
    ...added,
    reviewedIds: added.reviewedIds ?? [],
  })
  expect(getFolderSyncRows(catalog, reopened)[0]?.reviewableChildren).not.toContainEqual(
    expect.objectContaining({ id: "worktree" }),
  )
  const originless = {
    ...catalog,
    folders: catalog.folders.map((folder) =>
      folder.id === "worktree" ? { ...folder, sameOriginAsPrimary: false } : folder,
    ),
  }
  expect(
    ids(getFolderSyncReady(originless, omitRedundantWorktreeReviews(originless, draft))),
  ).toContain("worktree")
  expect(
    ids(
      getFolderSyncReady(catalog, omitRedundantWorktreeReviews(catalog, moved, ["worktree"])),
    ),
  ).toContain("worktree")
  const changedPrimary = setFolderWorkspace(
    catalog,
    draft,
    "antiburn",
    teamWorkspaceId,
    draft.reviewedIds,
  )
  expect(changedPrimary.reviewedIds).not.toContain("worktree")
  expect(changedPrimary.replacedCheckoutApprovals).toEqual({ worktree: "antiburn" })
  expect(ids(getReviewedFolderAssignments(catalog, changedPrimary))).not.toContain("worktree")
  const changedAgain = setFolderWorkspace(
    catalog,
    changedPrimary,
    "website",
    teamWorkspaceId,
    draft.reviewedIds,
  )
  expect(changedAgain.replacedCheckoutApprovals).toEqual({ worktree: "antiburn" })
  expect(
    createFolderSyncDraft(catalog, {
      ...changedAgain,
      reviewedIds: changedAgain.reviewedIds ?? [],
    }).replacedCheckoutApprovals,
  ).toBeUndefined()
  const recovering = setFolderWorkspace(
    catalog,
    draft,
    "antiburn",
    teamWorkspaceId,
    draft.reviewedIds,
    ["worktree"],
  )
  expect(getFolderSyncWorkspace(catalog, recovering, "worktree")?.workspaceId).toBe(
    personalWorkspaceId,
  )
  const blocked = {
    ...catalog,
    folders: catalog.folders.map((folder) =>
      folder.id === "worktree" ? { ...folder, accessState: "denied" as const } : folder,
    ),
  }
  const changedWithBlocked = setFolderWorkspace(
    blocked,
    draft,
    "antiburn",
    teamWorkspaceId,
    draft.reviewedIds,
  )
  expect(getReviewedFolderAssignments(blocked, changedWithBlocked)).toContainEqual({
    folderId: "worktree",
    workspaceId: personalWorkspaceId,
    assignment: "inherited",
    blockedBy: "worktree",
  })

  const unavailable = {
    ...catalog,
    workspaces: catalog.workspaces.map((workspace) =>
      workspace.id === teamWorkspaceId
        ? { ...workspace, unavailableReason: "workspace-access" as const }
        : workspace,
    ),
  }
  expect(omitRedundantWorktreeReviews(unavailable, moved).reviewedIds).toContain("worktree")
  expect(
    getFolderSyncWorktreeDuplicates(
      getFolderSyncRows(unavailable, moved),
      unavailable.workspaces,
    ),
  ).toEqual(new Map())
  expect(getFolderSyncRows(unavailable, reopened)[0]?.reviewableChildren).toContainEqual(
    expect.objectContaining({ id: "worktree" }),
  )
  const unrelated = setFolderWorkspace(
    catalog,
    moved,
    "website",
    teamWorkspaceId,
    draft.reviewedIds,
  )
  expect(getFolderSyncWorkspace(catalog, unrelated, "worktree")?.workspaceId).toBe(
    personalWorkspaceId,
  )
  expect(
    getFolderSyncWorktreeDuplicates(getFolderSyncRows(catalog, unrelated), catalog.workspaces, {
      savedReviewedIds: ["worktree"],
    }),
  ).toEqual(new Map())
  const secondTeam = "second-team"
  const twoTeams = {
    ...catalog,
    workspaces: [
      ...catalog.workspaces,
      { id: secondTeam, kind: "team" as const, label: "Second Team" },
    ],
  }
  const movedAgain = setFolderWorkspace(
    twoTeams,
    moved,
    "antiburn",
    secondTeam,
    draft.reviewedIds,
  )
  expect(getFolderSyncWorkspace(twoTeams, movedAgain, "antiburn")?.workspaceId).toBe(secondTeam)
  expect(getFolderSyncWorkspace(twoTeams, movedAgain, "worktree")?.workspaceId).toBe(
    personalWorkspaceId,
  )
  expect(movedAgain.replacedCheckoutApprovals).toBeUndefined()
  expect(
    getFolderSyncWorktreeDuplicates(
      getFolderSyncRows(twoTeams, movedAgain),
      twoTeams.workspaces,
      {
        savedReviewedIds: ["worktree"],
      },
    ),
  ).toEqual(new Map())
  expect(
    ids(getFolderSyncReady(catalog, addFolderToDraft(catalog, empty, "worktree"))),
  ).toEqual(["worktree"])
})

it("keeps pending checkouts out of a new review without changing saved approvals", () => {
  const { inputs } = createFolderSyncFixture("empty")
  const clone = {
    id: "clone",
    parentId: "projects",
    name: "Antiburn clone",
    displayPath: "~/Projects/Antiburn clone",
    kind: "repository",
    access: "ready",
    checkoutPending: true,
  } as const
  const pending = { ...inputs, folders: [...inputs.folders, clone] }
  expect(getSuggestedCheckouts(pending, "projects", new Set())).not.toContain(clone)
  const draft = addFolderToDraft(pending, createFolderSyncDraft(pending), "projects")
  expect(draft.reviewedIds).not.toContain(clone.id)
  const saved = createFolderSyncDraft(pending, {
    roots: draft.roots,
    reviewedIds: [...(draft.reviewedIds ?? []), clone.id],
  })
  expect(ids(getReviewedFolderAssignments(pending, saved))).toContain(clone.id)

  const grouped = {
    ...inputs,
    folders: [
      ...inputs.folders,
      {
        ...clone,
        checkoutPending: false,
        primaryCheckoutId: "antiburn",
        sameOriginAsPrimary: true,
      },
    ],
  }
  expect(ids(getReviewedFolderAssignments(grouped, draft))).not.toContain(clone.id)
  expect(getFolderSyncRows(grouped, draft)[0]?.reviewableChildren).toEqual([])
})

it("groups automatic clones and worktrees without hiding separate folder choices", () => {
  const { inputs } = createFolderSyncFixture("empty")
  const clone = {
    id: "stack-rebase",
    parentId: "projects",
    primaryCheckoutId: "antiburn",
    sameOriginAsPrimary: true,
    name: "antiburn-stack-rebase",
    displayPath: "~/Work/Projects/antiburn-stack-rebase",
    kind: "repository",
    access: "ready",
  } as const
  const worktree = {
    ...clone,
    id: "stack-routing",
    name: "antiburn-stack-routing",
    displayPath: "~/Work/Projects/antiburn-stack-routing",
  }
  const catalog = { ...inputs, folders: [...inputs.folders, clone, worktree] }
  const suggestions = getSuggestedCheckouts(catalog, "projects", new Set(["antiburn"]))
  expect(suggestions.map(({ id }) => id)).toEqual(["antiburn", "website"])

  const draft = addFolderToDraft(catalog, createFolderSyncDraft(catalog), "projects")
  const rows = getFolderSyncRows(catalog, draft)
  expect(getFolderSyncWorktreeDuplicates(rows, catalog.workspaces)).toEqual(
    new Map([
      [clone.id, "antiburn"],
      [worktree.id, "antiburn"],
    ]),
  )
  expect(
    getFolderSyncWorktreeDuplicates(rows, catalog.workspaces, { keepVisibleIds: [clone.id] }),
  ).toEqual(new Map([[worktree.id, "antiburn"]]))
  const selected = omitRedundantWorktreeReviews(catalog, draft, [clone.id])
  expect(ids(getFolderSyncReady(catalog, selected))).toContain(clone.id)
  expect(ids(getFolderSyncReady(catalog, selected))).not.toContain(worktree.id)
  const movedParent = setFolderWorkspace(
    catalog,
    selected,
    "projects",
    teamWorkspaceId,
    selected.reviewedIds,
  )
  expect(movedParent.reviewedIds).not.toContain(clone.id)
  expect(movedParent.assignments[clone.id]).toBeUndefined()
  expect(getFolderSyncWorkspace(catalog, movedParent, "antiburn")?.workspaceId).toBe(
    teamWorkspaceId,
  )

  const manual = addFolderToDraft(catalog, createFolderSyncDraft(catalog), worktree.id)
  const combined = confirmFolderOverlap(catalog, manual, "projects", personalWorkspaceId)
  const teamChoice = setFolderWorkspace(catalog, combined, worktree.id, teamWorkspaceId)
  for (const choice of [combined, teamChoice]) {
    expect(
      getFolderSyncWorktreeDuplicates(
        getFolderSyncRows(catalog, choice),
        catalog.workspaces,
      ).has(worktree.id),
    ).toBe(false)
  }

  const laterCatalog = {
    ...catalog,
    folders: [
      ...catalog.folders,
      { ...clone, id: "nested", parentId: worktree.id, name: "Nested repository" },
    ],
  }
  const added = addFolderToDraft(inputs, createFolderSyncDraft(inputs), "projects")
  expect(getFolderSyncRows(laterCatalog, added)[0]?.reviewableChildren).toEqual([worktree])
})

it("keeps a selected checkout group together when the catalog finds a primary elsewhere", () => {
  const { inputs } = createFolderSyncFixture("empty")
  const original = inputs.folders.find(({ id }) => id === "antiburn")!
  const primary = {
    ...original,
    id: "new-primary",
    parentId: "other-projects",
    displayPath: "~/Other/antiburn",
  }
  const member = { primaryCheckoutId: primary.id, sameOriginAsPrimary: true } as const
  const clone = { ...original, ...member, id: "clone", displayPath: "~/Work/Projects/clone" }
  const catalog = {
    ...inputs,
    folders: [
      ...inputs.folders.map((folder) =>
        folder.id === original.id ? { ...folder, ...member } : folder,
      ),
      clone,
      primary,
      {
        ...original,
        id: "other-projects",
        name: "Other",
        kind: "folder" as const,
        parentId: null,
        displayPath: "~/Other",
      },
    ],
  }
  const draft = addFolderToDraft(inputs, createFolderSyncDraft(inputs), "projects")
  expect(getFolderSyncRows(catalog, draft)[0]?.reviewableChildren).toEqual([])
  const saved = { ...draft, reviewedIds: [...(draft.reviewedIds ?? []), clone.id] }
  const rows = getFolderSyncRows(catalog, saved)
  expect(getFolderSyncWorktreeDuplicates(rows, catalog.workspaces)).toEqual(
    new Map([[clone.id, original.id]]),
  )
  expect(omitRedundantWorktreeReviews(catalog, saved).reviewedIds).not.toContain(clone.id)
  const moved = setFolderWorkspace(catalog, saved, original.id, teamWorkspaceId)
  expect(
    getFolderSyncWorktreeDuplicates(getFolderSyncRows(catalog, moved), catalog.workspaces),
  ).toEqual(new Map([[clone.id, original.id]]))

  const extraRoot = addFolderToDraft(catalog, saved, "other-projects", teamWorkspaceId)
  const collapsed = setFolderExpanded(extraRoot, "other-projects", false)
  expect(
    getFolderSyncWorktreeDuplicates(getFolderSyncRows(catalog, collapsed), catalog.workspaces),
  ).toEqual(new Map([[clone.id, primary.id]]))
})

it("keeps a reviewed child visible when the catalog finds an intermediate folder", () => {
  const { inputs } = createFolderSyncFixture("empty")
  const draft = createFolderSyncDraft(inputs, {
    roots: [{ folderId: "projects", workspaceId: personalWorkspaceId }],
    assignments: { app: teamWorkspaceId },
    reviewedIds: ["projects", "app"],
  })
  expect(getFolderSyncRows(inputs, draft)[0]?.children.map(({ folder }) => folder.id)).toEqual([
    "app",
  ])
  expect(ids(getFolderSyncReady(inputs, draft))).toEqual(["projects", "app"])
  expect(getFolderSyncRemoval(inputs, draft, "projects").requiresChoice).toBe(true)
})

describe("workspace inheritance", () => {
  it("propagates through descendants, preserves explicit branches, and restores mock-parity inheritance", () => {
    const { inputs, seed } = createFolderSyncFixture("removal")
    let draft = createFolderSyncDraft(inputs, seed)
    expect(getFolderSyncWorkspace(inputs, draft, "studio-brand")).toEqual({
      folderId: "studio-brand",
      workspaceId: teamWorkspaceId,
      assignment: "inherited",
    })
    draft = setFolderWorkspace(inputs, draft, "studio-brand", personalWorkspaceId)
    expect(getFolderSyncWorkspace(inputs, draft, "studio-brand")?.assignment).toBe("explicit")
    draft = setFolderWorkspace(inputs, draft, "studio", personalWorkspaceId)
    expect(getFolderSyncWorkspace(inputs, draft, "studio-brand")?.workspaceId).toBe(
      personalWorkspaceId,
    )
    expect(getFolderSyncWorkspace(inputs, draft, "studio-brand")?.assignment).toBe("explicit")
    draft = setFolderWorkspace(inputs, draft, "studio-brand", personalWorkspaceId)
    expect(getFolderSyncWorkspace(inputs, draft, "studio-brand")?.assignment).toBe("inherited")
  })

  it("keeps a collapsed explicit grandchild in the ready payload", () => {
    const { inputs } = createFolderSyncFixture("empty")
    let draft = addFolderToDraft(inputs, createFolderSyncDraft(inputs), "work")
    draft = setFolderWorkspace(inputs, draft, "projects", teamWorkspaceId)
    draft = setFolderWorkspace(inputs, draft, "antiburn", personalWorkspaceId)
    draft = setFolderExpanded(draft, "projects", false)
    expect(
      getFolderSyncReady(inputs, draft).find((item) => item.folderId === "antiburn"),
    ).toEqual({
      folderId: "antiburn",
      workspaceId: personalWorkspaceId,
      assignment: "explicit",
    })
    expect(
      getFolderSyncReady(inputs, draft).find((item) => item.folderId === "app")?.workspaceId,
    ).toBe(personalWorkspaceId)
  })
})

describe("overlap", () => {
  it("does not mutate on a proposal or cancellation and preserves shared explicit choices", () => {
    const { inputs, seed } = createFolderSyncFixture("overlap-shared")
    const draft = createFolderSyncDraft(inputs, seed)
    const overlap = getFolderSyncOverlap(inputs, draft, "studio")
    expect(ids(overlap.affectedRoots)).toEqual(["studio-brand", "studio-campaigns"])
    expect(overlap.sharedWorkspaceId).toBe(personalWorkspaceId)
    expect(addFolderToDraft(inputs, draft, "studio")).toBe(draft)
    expect(ids(draft.roots)).toEqual(["studio-brand", "studio-campaigns"])
    const confirmed = confirmFolderOverlap(inputs, draft, "studio", personalWorkspaceId)
    expect(ids(confirmed.roots)).toEqual(["studio"])
    expect(getFolderSyncWorkspace(inputs, confirmed, "studio-brand")?.assignment).toBe(
      "explicit",
    )
    expect(getFolderSyncWorkspace(inputs, confirmed, "studio-campaigns")?.assignment).toBe(
      "explicit",
    )
    expect(confirmed.expansion.studio).toBe(true)
  })

  it("requires a chosen parent destination for mixed roots and preserves their order", () => {
    const { inputs, seed } = createFolderSyncFixture("overlap-mixed")
    const draft = createFolderSyncDraft(inputs, seed)
    expect(getFolderSyncOverlap(inputs, draft, "studio").sharedWorkspaceId).toBeNull()
    const confirmed = confirmFolderOverlap(inputs, draft, "studio", teamWorkspaceId)
    expect(ids(getFolderSyncReady(inputs, confirmed))).toEqual([
      "studio",
      "studio-brand",
      "studio-campaigns",
    ])
    expect(getFolderSyncReady(inputs, confirmed).map((item) => item.workspaceId)).toEqual([
      teamWorkspaceId,
      personalWorkspaceId,
      teamWorkspaceId,
    ])
    expect(getFolderSyncReady(inputs, confirmed).map((item) => item.assignment)).toEqual([
      "explicit",
      "explicit",
      "explicit",
    ])
  })
})

describe("removal and restoration", () => {
  it("excludes a deep branch without excluding its sibling and restores only that branch", () => {
    const { inputs } = createFolderSyncFixture("empty")
    let draft = addFolderToDraft(inputs, createFolderSyncDraft(inputs), "work")
    draft = removeFolderFromDraft(inputs, draft, "antiburn")
    expect(ids(getFolderSyncReady(inputs, draft))).not.toContain("antiburn")
    expect(ids(getFolderSyncReady(inputs, draft))).toContain("website")
    expect(getFolderSyncMembership(inputs, draft, "app").excludedBy).toBe("antiburn")
    draft = restoreFolderInDraft(inputs, draft, "antiburn")
    expect(ids(getFolderSyncReady(inputs, draft))).toContain("app")
    expect(draft.expansion.projects).toBe(true)
  })

  it("re-adds an excluded leaf as a usable root when its parent is also excluded", () => {
    const { inputs } = createFolderSyncFixture("empty")
    let draft = addFolderToDraft(inputs, createFolderSyncDraft(inputs), "projects")
    draft = removeFolderFromDraft(inputs, draft, "app")
    draft = removeFolderFromDraft(inputs, draft, "antiburn")
    draft = addFolderToDraft(inputs, draft, "app")
    expect(getFolderSyncMembership(inputs, draft, "app")).toMatchObject({
      covered: true,
      rootId: "app",
    })
    expect(ids(getFolderSyncReady(inputs, draft))).toContain("app")
    expect(ids(getFolderSyncReady(inputs, draft))).not.toContain("antiburn")
    expect(ids(removeFolderFromDraft(inputs, draft, "app").roots)).toEqual(["projects"])
  })

  it("keeps an independent root behind an unrelated exclusion when restoring an ancestor", () => {
    const { inputs } = createFolderSyncFixture("empty")
    let draft = addFolderToDraft(inputs, createFolderSyncDraft(inputs), "work")
    draft = removeFolderFromDraft(inputs, draft, "antiburn")
    draft = removeFolderFromDraft(inputs, draft, "projects")
    draft = addFolderToDraft(inputs, draft, "app", teamWorkspaceId)
    draft = addFolderToDraft(inputs, draft, "website")

    expect(getFolderSyncOverlap(inputs, draft, "work").affectedRoots).toEqual([])
    expect(ids(getFolderSyncOverlap(inputs, draft, "projects").affectedRoots)).toEqual([
      "website",
    ])
    const restored = confirmFolderOverlap(inputs, draft, "projects", personalWorkspaceId)
    expect(ids(restored.roots)).toEqual(["work", "app"])
    expect(getFolderSyncReady(inputs, restored)).toContainEqual({
      folderId: "app",
      workspaceId: teamWorkspaceId,
      assignment: "explicit",
    })
    expect(ids(getFolderSyncReady(inputs, restored))).not.toContain("antiburn")
  })

  it("clears a parent’s own exclusion when it absorbs a root outside its excluded ancestor", () => {
    const { inputs } = createFolderSyncFixture("empty")
    let draft = addFolderToDraft(inputs, createFolderSyncDraft(inputs), "work")
    draft = removeFolderFromDraft(inputs, draft, "antiburn")
    draft = removeFolderFromDraft(inputs, draft, "projects")
    draft = addFolderToDraft(inputs, draft, "app", teamWorkspaceId)
    draft = confirmFolderOverlap(inputs, draft, "antiburn", teamWorkspaceId)
    expect(ids(draft.roots)).toEqual(["work", "antiburn"])
    expect(getFolderSyncReady(inputs, draft)).toContainEqual({
      folderId: "app",
      workspaceId: teamWorkspaceId,
      assignment: "explicit",
    })
    expect(ids(getFolderSyncReady(inputs, draft))).not.toContain("projects")
  })

  it("removes inherited children in one click and clears top-level draft choices", () => {
    const { inputs, seed } = createFolderSyncFixture("removal")
    const draft = createFolderSyncDraft(inputs, seed)
    expect(getFolderSyncRemoval(inputs, draft, "studio").requiresChoice).toBe(false)
    const removed = removeFolderFromDraft(inputs, draft, "studio")
    expect(ids(removed.roots)).toEqual(["projects"])
    expect(getFolderSyncSuggestions(inputs, removed).map((item) => item.id)).toContain("studio")
    expect(ids(addFolderToDraft(inputs, removed, "studio").roots)).toEqual([
      "projects",
      "studio",
    ])
  })

  it("offers all-or-nothing when an explicit descendant is collapsed", () => {
    const { inputs } = createFolderSyncFixture("empty")
    let draft = addFolderToDraft(inputs, createFolderSyncDraft(inputs), "work")
    draft = setFolderWorkspace(inputs, draft, "antiburn", teamWorkspaceId)
    draft = setFolderExpanded(draft, "projects", false)
    draft = removeFolderFromDraft(inputs, draft, "website")
    const decision = getFolderSyncRemoval(inputs, draft, "projects")
    expect(decision.requiresChoice).toBe(true)
    expect(ids(decision.immediateChildren)).toEqual(["antiburn", "experiments"])
    expect(decision.includedCount).toBe(4)
    expect(ids(getFolderSyncReady(inputs, draft))).toContain("antiburn")
    const all = removeFolderFromDraft(inputs, draft, "projects", "all")
    expect(ids(getFolderSyncReady(inputs, all))).toEqual([
      "work",
      "design",
      "research",
      "prototypes",
    ])
    expect(all.excludedIds).toContain("projects")
    const restored = restoreFolderInDraft(inputs, all, "projects")
    expect(ids(getFolderSyncReady(inputs, restored))).not.toContain("website")
    expect(getFolderSyncWorkspace(inputs, restored, "antiburn")?.workspaceId).toBe(
      teamWorkspaceId,
    )
  })

  it("keeps all immediate children of a root with effective destinations", () => {
    const { inputs, seed } = createFolderSyncFixture("removal")
    let draft = createFolderSyncDraft(inputs, seed)
    draft = setFolderWorkspace(inputs, draft, "studio-brand", personalWorkspaceId)
    const kept = removeFolderFromDraft(inputs, draft, "studio", "keep")
    expect(ids(kept.roots)).toEqual(["projects", "studio-brand", "studio-campaigns"])
    expect(
      getFolderSyncReady(inputs, kept).filter((item) => item.folderId.startsWith("studio-")),
    ).toEqual([
      { folderId: "studio-brand", workspaceId: personalWorkspaceId, assignment: "explicit" },
      { folderId: "studio-campaigns", workspaceId: teamWorkspaceId, assignment: "explicit" },
    ])
    expect(ids(getFolderSyncOverlap(inputs, kept, "studio").affectedRoots)).toEqual([
      "studio-brand",
      "studio-campaigns",
    ])
  })

  it("preserves deeper overrides under children retained from a root", () => {
    const { inputs } = createFolderSyncFixture("empty")
    let draft = addFolderToDraft(inputs, createFolderSyncDraft(inputs), "projects")
    draft = setFolderWorkspace(inputs, draft, "app", teamWorkspaceId)
    const kept = removeFolderFromDraft(inputs, draft, "projects", "keep")
    expect(ids(kept.roots)).toEqual(["antiburn", "website", "experiments"])
    expect(getFolderSyncWorkspace(inputs, kept, "app")).toEqual({
      folderId: "app",
      workspaceId: teamWorkspaceId,
      assignment: "explicit",
    })
  })

  it("keeps excluded siblings out when re-adding a root after Keep all subfolders", () => {
    const { inputs } = createFolderSyncFixture("empty")
    let draft = addFolderToDraft(inputs, createFolderSyncDraft(inputs), "projects")
    draft = removeFolderFromDraft(inputs, draft, "website")
    draft = setFolderWorkspace(inputs, draft, "antiburn", teamWorkspaceId)
    const kept = removeFolderFromDraft(inputs, draft, "projects", "keep")
    const restored = confirmFolderOverlap(inputs, kept, "projects", personalWorkspaceId)
    expect(ids(getFolderSyncReady(inputs, restored))).not.toContain("website")
    expect(getFolderSyncWorkspace(inputs, restored, "antiburn")?.workspaceId).toBe(
      teamWorkspaceId,
    )
  })

  it.each(["preview", "reloaded saved choices"] as const)(
    "clears an orphaned sibling exclusion only in the preview: %s",
    (mode) => {
      const { inputs } = createFolderSyncFixture("empty")
      const preview = mode === "preview"
      let draft = addFolderToDraft(
        inputs,
        createFolderSyncDraft(inputs, undefined, { preview }),
        "projects",
      )
      draft = removeFolderFromDraft(inputs, draft, "website")
      draft = setFolderWorkspace(inputs, draft, "antiburn", teamWorkspaceId)
      draft = removeFolderFromDraft(inputs, draft, "projects", "keep")
      if (!preview) {
        const { roots, assignments, excludedIds, reviewedIds = [] } = draft
        draft = createFolderSyncDraft(inputs, { roots, assignments, excludedIds, reviewedIds })
      }
      draft = removeFolderFromDraft(inputs, draft, "antiburn")
      expect(draft.excludedIds).toContain("website")
      draft = removeFolderFromDraft(inputs, draft, "experiments")
      expect(draft.excludedIds.includes("website")).toBe(!preview)
      draft = addFolderToDraft(inputs, draft, "work")
      expect(ids(getFolderSyncReady(inputs, draft)).includes("website")).toBe(preview)
    },
  )

  it("keeps a retained exclusion when an unrelated removal occurs under a temporary root", () => {
    const { inputs } = createFolderSyncFixture("empty")
    const app = inputs.folders.find((folder) => folder.id === "app")!
    const catalog = {
      ...inputs,
      folders: [
        ...inputs.folders,
        {
          ...app,
          id: "app-child",
          parentId: app.id,
          name: "Child",
          displayPath: `${app.displayPath}/Child`,
        },
      ],
    }
    let draft = addFolderToDraft(
      catalog,
      createFolderSyncDraft(catalog, undefined, { preview: true }),
      "projects",
    )
    draft = removeFolderFromDraft(catalog, draft, "app-child")
    draft = removeFolderFromDraft(catalog, draft, "antiburn")
    draft = removeFolderFromDraft(catalog, draft, "projects", "keep")
    draft = addFolderToDraft(catalog, draft, "app")

    const withoutOtherRemoval = removeFolderFromDraft(catalog, draft, "app")
    const withoutExperiments = removeFolderFromDraft(catalog, draft, "experiments")
    const after = removeFolderFromDraft(catalog, withoutExperiments, "app")
    expect(ids(after.roots)).toEqual(["website"])
    expect(after.excludedIds).toEqual(withoutOtherRemoval.excludedIds)
    expect(after.excludedIds).toContain("app-child")

    const restored = confirmFolderOverlap(catalog, after, "projects", personalWorkspaceId)
    const restoredParent = restoreFolderInDraft(catalog, restored, "antiburn")
    expect(ids(getFolderSyncReady(catalog, restoredParent))).toContain("app")
    expect(ids(getFolderSyncReady(catalog, restoredParent))).not.toContain("app-child")
  })

  it.each(["all", "keep"] as const)(
    "clears excluded descendant overrides when %s leaves no retained root",
    (choice) => {
      const { inputs } = createFolderSyncFixture("empty")
      let draft = addFolderToDraft(
        inputs,
        createFolderSyncDraft(inputs, undefined, { preview: true }),
        "projects",
      )
      draft = setFolderWorkspace(inputs, draft, "app", teamWorkspaceId)
      draft = removeFolderFromDraft(inputs, draft, "antiburn")
      draft = removeFolderFromDraft(inputs, draft, "projects", choice)
      if (choice === "keep") {
        draft = removeFolderFromDraft(inputs, draft, "website")
        expect(draft.assignments.app).toBe(teamWorkspaceId)
        draft = removeFolderFromDraft(inputs, draft, "experiments")
      }

      expect(draft.excludedIds).not.toContain("antiburn")
      expect(draft.assignments.app).toBeUndefined()
      const restored = addFolderToDraft(inputs, draft, "work")
      expect(getFolderSyncWorkspace(inputs, restored, "app")).toEqual({
        folderId: "app",
        workspaceId: personalWorkspaceId,
        assignment: "inherited",
      })
    },
  )

  it("keeps nested children outside an excluded parent and restores through overlap", () => {
    const { inputs } = createFolderSyncFixture("empty")
    let draft = addFolderToDraft(inputs, createFolderSyncDraft(inputs), "work")
    draft = setFolderWorkspace(inputs, draft, "antiburn", teamWorkspaceId)
    const kept = removeFolderFromDraft(inputs, draft, "projects", "keep")
    expect(ids(kept.roots)).toEqual(["work", "antiburn", "website", "experiments"])
    expect(getFolderSyncMembership(inputs, kept, "antiburn").rootId).toBe("antiburn")
    expect(ids(getFolderSyncReady(inputs, kept))).toContain("app")
    expect(ids(getFolderSyncOverlap(inputs, kept, "projects").affectedRoots)).toEqual([
      "antiburn",
      "website",
      "experiments",
    ])
    const restored = confirmFolderOverlap(inputs, kept, "projects", personalWorkspaceId)
    expect(ids(restored.roots)).toEqual(["work"])
    expect(getFolderSyncMembership(inputs, restored, "projects").covered).toBe(true)
    expect(getFolderSyncWorkspace(inputs, restored, "antiburn")?.workspaceId).toBe(
      teamWorkspaceId,
    )
  })
})

it("gates a protected branch until access and includes ready siblings", () => {
  const { inputs, seed } = createFolderSyncFixture("access-parent")
  let draft = createFolderSyncDraft(inputs, seed)
  draft = addFolderToDraft(inputs, draft, "new-project")
  expect(getFolderSyncReady(inputs, draft)).toEqual([
    { folderId: "new-project", workspaceId: personalWorkspaceId, assignment: "explicit" },
  ])
  expect(getFolderSyncMembership(inputs, draft, "protected-child").blockedBy).toBe(
    "protected-parent",
  )
  draft = setFolderAccess(draft, "protected-parent", true)
  expect(ids(getFolderSyncReady(inputs, draft))).toEqual([
    "protected-parent",
    "protected-child",
    "new-project",
  ])
  expect(getFolderSyncRows(inputs, draft)[0]?.children.map((row) => row.folder.id)).toEqual([
    "protected-child",
  ])
})

it("preserves a protected ancestor gate for independently kept or picked children", () => {
  const { inputs, seed } = createFolderSyncFixture("access-parent")
  const original = createFolderSyncDraft(inputs, seed)
  const kept = removeFolderFromDraft(inputs, original, "protected-parent", "keep")
  expect(ids(kept.roots)).toEqual(["protected-child"])
  expect(getFolderSyncMembership(inputs, kept, "protected-child").blockedBy).toBe(
    "protected-parent",
  )
  expect(getFolderSyncRows(inputs, kept)[0]?.blockedBy).toBe("protected-parent")
  expect(getFolderSyncReady(inputs, kept)).toEqual([])
  const picked = addFolderToDraft(inputs, createFolderSyncDraft(inputs), "protected-child")
  expect(getFolderSyncMembership(inputs, picked, "protected-child").blockedBy).toBe(
    "protected-parent",
  )
  expect(getFolderSyncReady(inputs, picked)).toEqual([])
  expect(
    ids(getFolderSyncReady(inputs, setFolderAccess(kept, "protected-parent", true))),
  ).toEqual(["protected-child"])
})

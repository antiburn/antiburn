import { expect, it, vi } from "vitest"
import { CloudSession } from "./CloudSession"
import {
  cloudProjectFixture,
  ongoingStatus,
  projectGroup,
} from "./__tests__/cloudProjectFixtures"
import { emptyCloudSnapshot, type CloudSnapshot } from "../lib/cloud"

const personal = "synthetic-personal"
const team = "synthetic-team"
const group = projectGroup()

const policy = (destinationId: string, policyRevision: string, selected: boolean) =>
  ongoingStatus({
    destinationId,
    policyRevision,
    status: "ready",
    consentVersion: "desktop-project-sync-v1",
    projects: selected ? group.projects : [],
    projectChoices: { [group.id]: selected },
  })

/** Start a session with workspace and folder evidence from synthetic desktop responses. */
async function savedProjectFixture(
  from = personal,
  targetExists = true,
  personalStatus?: ReturnType<typeof ongoingStatus>,
) {
  const fixture = cloudProjectFixture()
  const { port, ongoing } = fixture
  const savedPersonal =
    personalStatus ??
    (from === personal || targetExists
      ? policy(personal, "personal-before", from === personal)
      : ongoingStatus())
  const savedTeam =
    from === team || targetExists ? policy(team, "team-before", from === team) : undefined
  ongoing.status.mockResolvedValue({
    ...savedPersonal,
    teamStatuses: savedTeam ? [savedTeam] : [],
  })
  port.workspaces = vi.fn<NonNullable<typeof port.workspaces>>(async () => [
    { id: personal, kind: "personal", name: "Personal" },
    { id: team, kind: "team", name: "Team" },
  ])
  const session = new CloudSession(port, { analytics: false })
  const stop = session.subscribe(vi.fn())
  await vi.waitFor(() => expect(session.getSnapshot().projects?.loaded).toBe(true))
  return { ...fixture, session, stop }
}

it.each([
  [personal, team],
  [team, personal],
])("removes %s before adding the same folder to %s", async (from, to) => {
  const { session, ongoing, emitSync, stop } = await savedProjectFixture(from)
  try {
    const removed = policy(from, "removed", false)
    ongoing.setProject
      .mockImplementationOnce(async () => {
        // Team removal reports the saved rule without reading transfer counters.
        if (from === team) {
          removed.status = "reauth_required"
          removed.storageKnown = false
        }
        emitSync(removed)
        return removed
      })
      .mockResolvedValueOnce(policy(to, "added", true))

    await expect(
      session.moveSavedProject(session.getSnapshot(), group.id, from, to),
    ).resolves.toBe("clear_draft")

    expect(ongoing.setProject.mock.calls).toEqual([
      [
        {
          accountId: "synthetic-account",
          destinationId: from,
          groupId: group.id,
          selected: false,
          projects: [],
          folderPaths: group.folderPaths,
          expectedPolicyRevision: from === personal ? "personal-before" : "team-before",
          expectedRemovals: group.projects,
        },
      ],
      [
        {
          accountId: "synthetic-account",
          destinationId: to,
          groupId: group.id,
          selected: true,
          projects: group.projects,
          folderPaths: group.folderPaths,
          expectedPolicyRevision: to === personal ? "personal-before" : "team-before",
          moveFrom: { destinationId: from, policyRevision: "removed" },
        },
      ],
    ])
    expect(session.getSnapshot().uploadActionError).toBeNull()
    expect(ongoing.retry).not.toHaveBeenCalled()
    expect(ongoing.enable).not.toHaveBeenCalled()
  } finally {
    stop()
  }
})

it("creates only the new workspace policy after removal", async () => {
  const { session, ongoing, stop } = await savedProjectFixture(personal, false)
  try {
    ongoing.setProject.mockResolvedValueOnce(policy(personal, "removed", false))
    ongoing.enable.mockResolvedValueOnce(policy(team, "created", true))

    await expect(
      session.moveSavedProject(session.getSnapshot(), group.id, personal, team),
    ).resolves.toBe("clear_draft")

    expect(ongoing.setProject).toHaveBeenCalledOnce()
    expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({
        destinationId: team,
        projects: group.projects,
        projectChoices: { [group.id]: true },
        moveFrom: { destinationId: personal, policyRevision: "removed" },
      }),
    )
    expect(ongoing.setProject.mock.invocationCallOrder[0]).toBeLessThan(
      ongoing.enable.mock.invocationCallOrder[0]!,
    )
  } finally {
    stop()
  }
})

it("keeps the other saved choices of an older target policy after a move", async () => {
  // Only Personal can hold an older saved policy: Team policies load only in the current format.
  const olderPersonal = ongoingStatus({
    policyRevision: "personal-older",
    status: "ready",
    projectChoices: { website: true, docs: false },
  })
  const { session, ongoing, stop } = await savedProjectFixture(team, false, olderPersonal)
  try {
    ongoing.setProject.mockResolvedValueOnce(policy(team, "removed", false))
    ongoing.enable.mockResolvedValueOnce(policy(personal, "created", true))

    await session.moveSavedProject(session.getSnapshot(), group.id, team, personal)

    expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({
        destinationId: personal,
        projectChoices: { website: true, docs: false, [group.id]: true },
      }),
    )
  } finally {
    stop()
  }
})

it.each([false, true])(
  "rejects a queued edit when its displayed source changes (account changes: %s)",
  async (accountChanges) => {
    const { session, ongoing, emit, stop } = await savedProjectFixture()
    try {
      let finishRemoval!: (status: ReturnType<typeof policy>) => void
      ongoing.setProject
        .mockReturnValueOnce(new Promise((resolve) => (finishRemoval = resolve)))
        .mockResolvedValueOnce(policy(team, "moved", true))
        .mockResolvedValueOnce(policy(team, "turned-off", false))
      const context = session.getSnapshot()
      const moving = session.changeSettingsFolder(context, group.id, team)
      const turningOff = session.changeSettingsFolder(context, group.id, null)
      await vi.waitFor(() => expect(ongoing.setProject).toHaveBeenCalledOnce())
      if (accountChanges)
        emit({
          identity: { id: "other-account", login: "Other account" },
          destination: { id: "other-personal", name: "Personal", kind: "personal" },
        })
      finishRemoval(policy(personal, "removed", false))
      await expect(moving).resolves.toBe(!accountChanges)
      await expect(turningOff).resolves.toBe(false)
      if (accountChanges) {
        expect(ongoing.setProject).toHaveBeenCalledOnce()
      } else {
        expect(ongoing.setProject).toHaveBeenCalledTimes(2)
        await expect(
          session.changeSettingsFolder(session.getSnapshot(), group.id, null),
        ).resolves.toBe(true)
        expect(ongoing.setProject).toHaveBeenCalledTimes(3)
        expect(ongoing.setProject).toHaveBeenLastCalledWith(
          expect.objectContaining({
            destinationId: team,
            selected: false,
            expectedPolicyRevision: "moved",
          }),
        )
      }
    } finally {
      stop()
    }
  },
)

it("leaves another workspace's rule alone when it replaces a queued move's displayed source", async () => {
  const { session, port, ongoing, emitSync, stop } = await savedProjectFixture()
  const otherTeam = "other-team"
  try {
    port.workspaces = vi.fn(async () => [
      { id: personal, kind: "personal" as const, name: "Personal" },
      { id: team, kind: "team" as const, name: "Team" },
      { id: otherTeam, kind: "team" as const, name: "Other team" },
    ])
    await session.retryFolderScope()
    const unrelated = { groupId: "other-folder", path: "/Example/Other folder" }
    const initial = { ...policy(personal, "before", true), savedFolders: [unrelated] }
    emitSync(initial)
    const context = session.getSnapshot()
    let finishRemoval!: (status: typeof initial) => void
    ongoing.setProject.mockReturnValueOnce(new Promise((resolve) => (finishRemoval = resolve)))
    const stoppingOther = session.stopSavedProject(context, unrelated.groupId)
    const move = session.changeSettingsFolder(context, group.id, team)
    await vi.waitFor(() => expect(ongoing.setProject).toHaveBeenCalledOnce())

    emitSync({ ...policy(personal, "moved-away", false), savedFolders: [unrelated] })
    emitSync(policy(otherTeam, "moved-here", true))
    finishRemoval({ ...initial, policyRevision: "late-removal", savedFolders: [] })

    await expect(stoppingOther).resolves.toBe(false)
    await expect(move).resolves.toBe(false)
    expect(ongoing.setProject).toHaveBeenCalledOnce()
    expect(ongoing.enable).not.toHaveBeenCalled()
    expect(session.settingsFolderDestinations(group.id)).toEqual([otherTeam])
    expect(session.getSnapshot().uploadActionError).toBeFalsy()
  } finally {
    stop()
  }
})

it("uses a newer policy revision if the displayed folder rules did not change", async () => {
  const { session, ongoing, emitSync, stop } = await savedProjectFixture()
  try {
    const displayed = session.getSnapshot()
    emitSync(policy(personal, "unrelated-change", true))
    ongoing.setProject
      .mockResolvedValueOnce(policy(personal, "stopped", false))
      .mockResolvedValueOnce(policy(team, "moved", true))

    await expect(session.changeSettingsFolder(displayed, group.id, team)).resolves.toBe(true)
    expect(ongoing.setProject).toHaveBeenNthCalledWith(
      1,
      expect.objectContaining({
        expectedPolicyRevision: "unrelated-change",
        destinationId: personal,
        selected: false,
      }),
    )
  } finally {
    stop()
  }
})

it("queues exact saved-folder stops and uses the revision from the preceding receipt", async () => {
  const { session, ongoing, emitSync, stop } = await savedProjectFixture()
  try {
    const first = { groupId: "saved-first", path: "/Example/First" }
    const second = { groupId: "saved-second", path: "/Example/Second" }
    const before = { ...policy(personal, "before", false), savedFolders: [first, second] }
    emitSync(before)
    let finishFirst!: (status: typeof before) => void
    ongoing.setProject
      .mockReturnValueOnce(new Promise((resolve) => (finishFirst = resolve)))
      .mockResolvedValueOnce({ ...before, policyRevision: "second-removed", savedFolders: [] })
    const context = session.getSnapshot()

    const removeFirst = session.stopSavedProject(context, first.groupId)
    const removeSecond = session.stopSavedProject(context, second.groupId)
    await vi.waitFor(() => expect(ongoing.setProject).toHaveBeenCalledOnce())
    finishFirst({ ...before, policyRevision: "first-removed", savedFolders: [second] })

    await expect(removeFirst).resolves.toBe(true)
    await expect(removeSecond).resolves.toBe(true)
    expect(ongoing.setProject).toHaveBeenLastCalledWith(
      expect.objectContaining({
        groupId: second.groupId,
        folderPaths: [second.path],
        expectedPolicyRevision: "first-removed",
        selected: false,
      }),
    )
  } finally {
    stop()
  }
})

it.each(["add", "move", "remove", "stop", "legacy stop"] as const)(
  "reports a failed %s only on the requested surface",
  async (action) => {
    const { session, ongoing, emitSync, stop } = await savedProjectFixture()
    try {
      const exact = { groupId: "unlisted-folder", path: "/Example/Unlisted folder" }
      emitSync({ ...policy(personal, "before", action !== "add"), savedFolders: [exact] })
      ongoing.setProject
        .mockRejectedValueOnce(new Error("Synthetic shared failure"))
        .mockRejectedValueOnce(new Error("Synthetic row failure"))
      await session.setSavedProject(session.getSnapshot(), group.id, false)
      const context = session.getSnapshot()
      expect(context.uploadActionError).toBe("Could not update the folder. Try again.")

      const published: (string | null | undefined)[] = []
      const stopObserving = session.subscribeSnapshot(() =>
        published.push(session.getSnapshot().uploadActionError),
      )
      try {
        const legacy = action === "legacy stop"
        const result =
          action === "stop" || legacy
            ? session.stopSavedProject(context, exact.groupId, undefined, {
                reportSharedError: legacy,
              })
            : session.changeSettingsFolder(context, group.id, action === "remove" ? null : team)
        await expect(result).resolves.toBe(false)
        expect(ongoing.setProject).toHaveBeenCalledTimes(2)
        expect(published.length).toBeGreaterThan(0)
        const messages = legacy ? published.slice(0, -1) : published
        expect(messages.every((message) => message === context.uploadActionError)).toBe(true)
        expect(published.at(-1)).toBe(
          legacy ? "Could not stop sync. Try again." : context.uploadActionError,
        )
        expect(session.getSnapshot().sync).toBe(context.sync)
      } finally {
        stopObserving()
      }
    } finally {
      stop()
    }
  },
)

it("signs out during a confirmed folder write and ignores its late receipt", async () => {
  const { session, port, ongoing, emit, stop } = await savedProjectFixture()
  try {
    let finishRemoval!: (status: ReturnType<typeof policy>) => void
    let finishSignOut!: (status: CloudSnapshot) => void
    ongoing.setProject.mockReturnValueOnce(new Promise((resolve) => (finishRemoval = resolve)))
    port.signOut = vi.fn(
      () => new Promise<CloudSnapshot>((resolve) => (finishSignOut = resolve)),
    )
    const context = session.getSnapshot()
    const moving = session.changeSettingsFolder(context, group.id, team)
    const queued = session.changeSettingsFolder(context, group.id, null)
    await vi.waitFor(() => expect(ongoing.setProject).toHaveBeenCalledOnce())
    expect(session.getSnapshot()).toMatchObject({ accountBusy: false, busy: true })

    const signOut = session.signOut()
    expect(port.signOut).toHaveBeenCalledOnce()
    emit(context.cloud)
    expect(session.getSnapshot()).toMatchObject({
      accountBusy: true,
      busy: true,
      cloud: { identity: null },
      projects: null,
      ongoing: null,
    })
    finishRemoval(policy(personal, "late-removal", false))
    await expect(moving).resolves.toBe(false)
    await expect(queued).resolves.toBe(false)
    expect(ongoing.setProject).toHaveBeenCalledOnce()
    expect(session.getSnapshot()).toMatchObject({ accountBusy: true, busy: true })

    finishSignOut({ ...emptyCloudSnapshot, status: "signed_out" })
    await expect(signOut).resolves.toBe(true)
    expect(session.getSnapshot()).toMatchObject({
      accountBusy: false,
      busy: false,
      cloud: { status: "signed_out" },
      ongoing: null,
    })
  } finally {
    stop()
  }
})

it.each(["signed_out", "reauth_required"] as const)(
  "starts sign-in after %s while an old folder request is settling",
  async (status) => {
    const { session, port, ongoing, emit, stop } = await savedProjectFixture()
    try {
      let finishRemoval!: (status: ReturnType<typeof policy>) => void
      ongoing.setProject.mockReturnValueOnce(
        new Promise((resolve) => (finishRemoval = resolve)),
      )
      const waiting = { ...emptyCloudSnapshot, authEnabled: true, status: "waiting" } as const
      port.begin = vi.fn(async () => waiting)
      const move = session.changeSettingsFolder(session.getSnapshot(), group.id, team)
      await vi.waitFor(() => expect(ongoing.setProject).toHaveBeenCalledOnce())
      emit({ ...emptyCloudSnapshot, authEnabled: true, status })

      expect(session.getSnapshot()).toMatchObject({ busy: true, accountBusy: false })
      await expect(status === "signed_out" ? session.begin() : session.retry()).resolves.toBe(
        true,
      )
      expect(port.begin).toHaveBeenCalledOnce()
      finishRemoval(policy(personal, "late", false))
      await expect(move).resolves.toBe(false)
      expect(session.getSnapshot()).toMatchObject({
        cloud: { status: "waiting" },
        ongoing: null,
      })
      expect(ongoing.setProject).toHaveBeenCalledOnce()
    } finally {
      stop()
    }
  },
)

it("moves only the repository when an exact rule shares its saved anchor", async () => {
  const { session, ongoing, emitSync, stop } = await savedProjectFixture()
  try {
    const anchor = group.projects[0]!
    const exact = { ...anchor, sourcePath: "/Example/another/source" }
    const checkout = "/Example/new/Studio"
    const project = { ...anchor, projectPath: checkout }
    const id = "repo-studio"
    ongoing.groups.mockResolvedValue({
      groups: [
        projectGroup({
          id,
          path: checkout,
          folderPaths: [
            checkout,
            ...Array.from({ length: 140 }, (_, index) => `/Example/worktrees/Studio-${index}`),
          ],
          projects: [project],
          repositoryWide: true,
        }),
      ],
      sourceRoots: [{ sourceKind: anchor.sourceKind, path: anchor.sourcePath }],
      nextCursor: null,
      partial: false,
    })
    await session.loadProjects()
    emitSync({
      ...policy(personal, "repo-before", true),
      projects: [anchor, exact],
      exactProjects: [exact],
      projectChoices: { [id]: true },
      savedFolders: [{ groupId: id, path: anchor.projectPath }],
      repositoryGroupIds: [id],
      repositoryFolders: [{ groupId: id, projects: [anchor] }],
    })
    ongoing.setProject
      .mockResolvedValueOnce({
        ...policy(personal, "repo-removed", false),
        projectChoices: { [id]: false },
        projects: [exact],
        exactProjects: [exact],
      })
      .mockResolvedValueOnce({
        ...policy(team, "repo-added", true),
        projects: [project],
        projectChoices: { [id]: true },
        savedFolders: [{ groupId: id, path: checkout }],
        repositoryGroupIds: [id],
        repositoryFolders: [{ groupId: id, projects: [project] }],
        exactProjects: [],
      })

    await session.moveSavedProject(session.getSnapshot(), id, personal, team)

    expect(ongoing.setProject).toHaveBeenCalledTimes(2)
    expect(ongoing.setProject.mock.calls[0]?.[0]).toEqual({
      accountId: "synthetic-account",
      destinationId: personal,
      groupId: id,
      selected: false,
      projects: [],
      folderPaths: [],
      expectedPolicyRevision: "repo-before",
      expectedRemovals: [anchor],
    })
    expect(ongoing.setProject).toHaveBeenLastCalledWith(
      expect.objectContaining({
        groupId: id,
        destinationId: team,
        selected: true,
        projects: [project],
        folderPaths: [],
        moveFrom: { destinationId: personal, policyRevision: "repo-removed" },
      }),
    )
    expect(session.getSnapshot().uploadActionError).toBeNull()
    expect(session.getSnapshot().ongoing?.exactProjects).toEqual([exact])
  } finally {
    stop()
  }
})

it("only removes the old grant when the user chooses not to sync", async () => {
  const { session, ongoing, emitSync, stop } = await savedProjectFixture()
  try {
    const savedProject = group.projects[0]!
    emitSync({ ...policy(personal, "removed-subset-before", true), projects: [savedProject] })
    await session.moveSavedProject(session.getSnapshot(), group.id, personal, team)
    expect(ongoing.setProject).not.toHaveBeenCalled()

    ongoing.setProject.mockResolvedValueOnce(policy(personal, "removed", false))
    await session.moveSavedProject(session.getSnapshot(), group.id, personal, undefined)
    expect(ongoing.setProject).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({
        selected: false,
        expectedPolicyRevision: "removed-subset-before",
        expectedRemovals: [savedProject],
      }),
    )
    expect(ongoing.enable).not.toHaveBeenCalled()
    expect(session.getSnapshot().ongoing?.projects).toEqual([])
  } finally {
    stop()
  }
})

it("checks Team membership before removal when the target already has saved folders", async () => {
  const { session, ongoing, emitSync, stop } = await savedProjectFixture()
  try {
    const project = { ...group.projects[0]!, projectPath: "/Example/Other" }
    const target = { ...policy(team, "team-before", false), projects: [project] }
    emitSync(target)
    ongoing.status.mockResolvedValueOnce({
      ...policy(personal, "personal-before", true),
      teamStatuses: [
        {
          ...target,
          savedFolders: [{ groupId: "saved-other", path: project.projectPath }],
          folderConfirmationRequired: true,
        },
      ],
    })

    await session.moveSavedProject(session.getSnapshot(), group.id, personal, team)

    expect(ongoing.setProject).not.toHaveBeenCalled()
    expect(ongoing.enable).not.toHaveBeenCalled()
    expect(session.getSnapshot().teamStatuses?.[team]?.folderConfirmationRequired).toBe(true)
    expect(session.getSnapshot().uploadActionError).toMatch(/confirm the saved Team folders/i)
  } finally {
    stop()
  }
})

it.each(["rejects", "wrong workspace", "same revision", "remaining grant"] as const)(
  "does not start the new workspace when the old removal %s",
  async (result) => {
    const { session, ongoing, stop } = await savedProjectFixture()
    try {
      if (result === "rejects") ongoing.setProject.mockRejectedValueOnce(new Error("Failure"))
      else {
        const reply = policy(
          result === "wrong workspace" ? team : personal,
          result === "same revision" ? "personal-before" : "removed",
          false,
        )
        if (result === "remaining grant") reply.projects = group.projects
        ongoing.setProject.mockResolvedValueOnce(reply)
      }

      await expect(
        session.moveSavedProject(session.getSnapshot(), group.id, personal, team),
      ).resolves.toBe("clear_draft")
      expect(ongoing.setProject).toHaveBeenCalledOnce()
      expect(ongoing.enable).not.toHaveBeenCalled()
      expect(session.getSnapshot().uploadActionError).toMatch(/could not confirm.*old/i)
      expect(session.getSnapshot().projects?.targets?.[group.id]).toBeUndefined()
    } finally {
      stop()
    }
  },
)

it("keeps the workspace draft when Team verification fails before removal", async () => {
  const { session, ongoing, emitSync, stop } = await savedProjectFixture()
  try {
    const other = { ...group.projects[0]!, projectPath: "/Example/Other" }
    emitSync({ ...policy(team, "team-before", false), projects: [other] })
    ongoing.status.mockRejectedValueOnce(new Error("Status unavailable"))

    await expect(
      session.moveSavedProject(session.getSnapshot(), group.id, personal, team),
    ).resolves.toBe("keep_draft")

    expect(ongoing.setProject).not.toHaveBeenCalled()
    expect(ongoing.enable).not.toHaveBeenCalled()
    expect(session.getSnapshot().uploadActionError).toMatch(
      /could not verify the Team folder rules/i,
    )
  } finally {
    stop()
  }
})

it.each([
  [personal, team],
  [team, personal],
  [personal, undefined],
])("confirms a rejected removal reply for %s without writing to %s", async (from, to) => {
  const { session, ongoing, stop } = await savedProjectFixture(from)
  try {
    const removed = policy(from, "removed", false)
    ongoing.setProject.mockRejectedValueOnce(new Error("Removal reply unavailable"))
    ongoing.status.mockResolvedValueOnce(
      from === personal
        ? { ...removed, teamStatuses: [policy(team, "read-team", false)] }
        : { ...policy(personal, "read-personal", false), teamStatuses: [removed] },
    )

    await expect(
      session.moveSavedProject(session.getSnapshot(), group.id, from, to),
    ).resolves.toBe("clear_draft")

    const { ongoing: personalPolicy, teamStatuses, uploadActionError } = session.getSnapshot()
    expect(personalPolicy?.policyRevision).toBe(
      from === personal ? "removed" : "personal-before",
    )
    expect(teamStatuses?.[team]?.policyRevision).toBe(from === team ? "removed" : "team-before")
    expect(uploadActionError).toBe(
      "Sync stopped for this folder. Choose a workspace to sync it again.",
    )
    expect(ongoing.setProject).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ destinationId: from, selected: false }),
    )
    await session.startPendingProjects(session.getSnapshot())
    expect(ongoing.setProject).toHaveBeenCalledOnce()
    expect(ongoing.enable).not.toHaveBeenCalled()
  } finally {
    stop()
  }
})

it.each(["foreign status", "account switch", "newer source"] as const)(
  "does not apply removal recovery with %s",
  async (change) => {
    const { session, ongoing, emit, emitSync, stop } = await savedProjectFixture()
    try {
      let finish!: (status: ReturnType<typeof ongoingStatus>) => void
      ongoing.setProject.mockRejectedValueOnce(new Error("Removal reply unavailable"))
      ongoing.status.mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            finish = resolve
          }),
      )
      const pending = session.moveSavedProject(session.getSnapshot(), group.id, personal, team)
      await vi.waitFor(() => expect(finish).toBeTypeOf("function"))
      if (change === "newer source") emitSync(policy(personal, "newer-personal", true))
      if (change === "account switch")
        emit({ identity: { id: "other-account", login: "Other" } })
      const removed = policy(personal, "removed", false)
      if (change === "foreign status") removed.accountId = "other-account"
      finish(removed)
      await expect(pending).resolves.toBe("clear_draft")

      const { ongoing: personalPolicy, uploadActionError } = session.getSnapshot()
      if (change === "account switch") {
        expect(personalPolicy).toBeNull()
        expect(uploadActionError).toBeNull()
      } else {
        expect(personalPolicy?.policyRevision).toBe(
          change === "newer source" ? "newer-personal" : "personal-before",
        )
        expect(uploadActionError).toMatch(/could not confirm.*old/i)
      }
      expect(ongoing.setProject).toHaveBeenCalledOnce()
      expect(ongoing.enable).not.toHaveBeenCalled()
    } finally {
      stop()
    }
  },
)

it("rechecks the rules after a target save fails and requires a fresh workspace choice", async () => {
  const { session, ongoing, stop } = await savedProjectFixture()
  try {
    const removed = policy(personal, "removed", false)
    ongoing.setProject
      .mockResolvedValueOnce(removed)
      .mockRejectedValueOnce(new Error("Failure"))
    ongoing.status.mockResolvedValueOnce({
      ...removed,
      teamStatuses: [policy(team, "team-before", false)],
    })

    await session.moveSavedProject(session.getSnapshot(), group.id, personal, team)
    expect(ongoing.setProject).toHaveBeenCalledTimes(2)
    expect(session.getSnapshot().ongoing?.projects).toEqual([])
    expect(session.getSnapshot().projects?.targets?.[group.id]).toBeUndefined()
    expect(session.getSnapshot().uploadActionError).toBe(
      "Sync stopped for this folder. Choose a workspace to sync it again.",
    )

    await session.startPendingProjects(session.getSnapshot())
    expect(ongoing.setProject).toHaveBeenCalledTimes(2)
    expect(ongoing.enable).not.toHaveBeenCalled()
  } finally {
    stop()
  }
})

it("shows the new workspace if a status read confirms a save whose reply failed", async () => {
  const { session, ongoing, stop } = await savedProjectFixture()
  try {
    const removed = policy(personal, "removed", false)
    const saved = {
      ...policy(team, "saved", true),
      status: "reauth_required" as const,
      storageKnown: false,
    }
    ongoing.setProject
      .mockResolvedValueOnce(removed)
      .mockRejectedValueOnce(new Error("Failure"))
    ongoing.status.mockResolvedValueOnce({ ...removed, teamStatuses: [saved] })

    await session.moveSavedProject(session.getSnapshot(), group.id, personal, team)

    expect(session.getSnapshot().teamStatuses?.[team]?.policyRevision).toBe("saved")
    expect(session.getSnapshot().uploadActionError).toBeNull()
    expect(session.getSnapshot().projects?.targets?.[group.id]).toBeUndefined()
    expect(ongoing.setProject).toHaveBeenCalledTimes(2)
  } finally {
    stop()
  }
})

it("does not claim all sync stopped if the recheck cannot read the new rule", async () => {
  const { session, ongoing, stop } = await savedProjectFixture()
  try {
    ongoing.setProject
      .mockResolvedValueOnce(policy(personal, "removed", false))
      .mockRejectedValueOnce(new Error("Failure"))
    ongoing.status.mockRejectedValueOnce(new Error("Failure"))

    await session.moveSavedProject(session.getSnapshot(), group.id, personal, team)

    expect(session.getSnapshot().uploadActionError).toMatch(
      /^Sync stopped in the old workspace/,
    )
    expect(session.getSnapshot().projects?.targets?.[group.id]).toBeUndefined()
  } finally {
    stop()
  }
})

it("does not claim sync stopped if another workspace gained a grant during the move", async () => {
  const { session, ongoing, stop } = await savedProjectFixture()
  try {
    const removed = policy(personal, "removed", false)
    ongoing.setProject
      .mockResolvedValueOnce(removed)
      .mockRejectedValueOnce(new Error("Failure"))
    ongoing.status.mockResolvedValueOnce({
      ...removed,
      teamStatuses: [
        policy(team, "team-before", false),
        policy("other-team", "other-grant", true),
      ],
    })

    await session.moveSavedProject(session.getSnapshot(), group.id, personal, team)

    expect(session.getSnapshot().teamStatuses?.["other-team"]?.policyRevision).toBe(
      "other-grant",
    )
    expect(session.getSnapshot().uploadActionError).toMatch(
      /^Sync stopped in the old workspace/,
    )
  } finally {
    stop()
  }
})

it.each([
  "source",
  "workspace",
  "signed out",
  "account switched",
  "signed out and back",
] as const)(
  "handles %s changes during a Team preflight without removing any rule",
  async (change) => {
    const { session, ongoing, emit, emitSync, stop } = await savedProjectFixture()
    try {
      const other = { ...group.projects[0]!, projectPath: "/Example/Other" }
      const target = { ...policy(team, "team-before", false), projects: [other] }
      emitSync(target)
      let finish!: (value: ReturnType<typeof ongoingStatus>) => void
      ongoing.status.mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
      const pending = session.moveSavedProject(session.getSnapshot(), group.id, personal, team)
      if (change === "source") {
        const before = session.getSnapshot().cloud.draft
        emit({
          draft: { ...before, folders: [{ path: "/Example/claude/projects", selected: true }] },
        })
      } else if (change === "workspace") {
        emitSync({ ...target, policyRevision: "team-changed" })
      } else if (change === "account switched") {
        emit({ identity: { id: "second-account", login: "Second" } })
      } else {
        const { identity, destination } = session.getSnapshot().cloud
        emit({ identity: null, destination: null, status: "signed_out" })
        if (change === "signed out and back")
          emit({ identity, destination: destination ?? null, status: "signed_in" })
      }
      finish({ ...policy(personal, "personal-before", true), teamStatuses: [target] })
      await expect(pending).resolves.toBe("clear_draft")

      const expected =
        change === "source" || change === "workspace"
          ? "The saved folder or workspace changed. Review the folder choices and try again."
          : null
      expect(session.getSnapshot().uploadActionError).toBe(expected)
      expect(ongoing.setProject).not.toHaveBeenCalled()
      expect(ongoing.enable).not.toHaveBeenCalled()
    } finally {
      stop()
    }
  },
)

it.each([
  "sign-out",
  "account",
  "target revision",
  "stale Team",
  "group members",
  "newer old rule",
] as const)("does not start the new workspace if %s changes during removal", async (change) => {
  const { session, ongoing, emit, emitSync, stop } = await savedProjectFixture()
  try {
    let finish!: (status: ReturnType<typeof ongoingStatus>) => void
    ongoing.setProject.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finish = resolve
        }),
    )
    const pending = session.moveSavedProject(session.getSnapshot(), group.id, personal, team)
    if (change === "sign-out") {
      emit({ identity: null, destination: null, status: "signed_out" })
    } else if (change === "account") {
      emit({ identity: { id: "other-account", login: "Other" } })
    } else if (change === "target revision") {
      emitSync(policy(team, "different-team", false))
    } else if (change === "stale Team") {
      emitSync({ ...policy(team, "team-before", false), folderConfirmationRequired: true })
    } else if (change === "newer old rule") {
      emitSync(policy(personal, "newer-personal", true))
    } else {
      const changedPath = "/Example/worktrees/studio-new"
      ongoing.groups.mockResolvedValueOnce({
        groups: [
          projectGroup({
            folderPaths: [...group.folderPaths, changedPath],
            projects: [...group.projects, { ...group.projects[0]!, projectPath: changedPath }],
          }),
        ],
        sourceRoots: [{ sourceKind: "claude_jsonl", path: group.projects[0]!.sourcePath }],
        nextCursor: null,
        partial: false,
      })
      await session.loadProjects()
    }
    finish(policy(personal, "removed", false))
    await pending

    expect(ongoing.setProject).toHaveBeenCalledOnce()
    expect(ongoing.enable).not.toHaveBeenCalled()
    if (change === "sign-out" || change === "account")
      expect(session.getSnapshot().uploadActionError).toBeNull()
    if (change === "group members")
      expect(session.getSnapshot().projects?.targets?.[group.id]).toBeUndefined()
  } finally {
    stop()
  }
})

it("does not publish a late new rule or draft after the account changes", async () => {
  const { session, ongoing, emit, stop } = await savedProjectFixture()
  try {
    let finish!: (status: ReturnType<typeof ongoingStatus>) => void
    ongoing.setProject.mockResolvedValueOnce(policy(personal, "removed", false))
    ongoing.setProject.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finish = resolve
        }),
    )
    const pending = session.moveSavedProject(session.getSnapshot(), group.id, personal, team)
    await vi.waitFor(() => expect(ongoing.setProject).toHaveBeenCalledTimes(2))
    await session.moveSavedProject(session.getSnapshot(), group.id, personal, team)
    expect(ongoing.setProject).toHaveBeenCalledTimes(2)

    emit({ identity: { id: "other-account", login: "Other" } })
    finish(policy(team, "added", true))
    await pending

    expect(session.getSnapshot().teamStatuses?.[team]).toBeUndefined()
    expect(session.getSnapshot().projects?.targets?.[group.id]).toBeUndefined()
    expect(session.getSnapshot().uploadActionError).toBeNull()
  } finally {
    stop()
  }
})

it.each(["duplicate", "stale Team", "unknown workspace", "stale revision"] as const)(
  "rejects a move before turning anything off for %s",
  async (reason) => {
    const { session, ongoing, emitSync, stop } = await savedProjectFixture()
    try {
      const context = session.getSnapshot()
      if (reason === "duplicate") emitSync(policy(team, "team-before", true))
      if (reason === "stale Team")
        emitSync({ ...policy(team, "team-before", false), folderConfirmationRequired: true })
      if (reason === "stale revision") emitSync(policy(personal, "newer-personal", true))

      await session.moveSavedProject(
        reason === "stale revision" ? context : session.getSnapshot(),
        group.id,
        personal,
        reason === "unknown workspace" ? "unverified-team" : team,
      )
      expect(ongoing.setProject).not.toHaveBeenCalled()
      expect(ongoing.enable).not.toHaveBeenCalled()
      if (reason === "stale Team")
        expect(session.getSnapshot().uploadActionError).toMatch(
          /confirm the saved Team folders/i,
        )
    } finally {
      stop()
    }
  },
)

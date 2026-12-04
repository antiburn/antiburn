import { describe, expect, it } from "vitest"

import type { CloudProjectGroup, CloudWorkspace } from "./cloud"
import {
  cantSyncReason,
  sessionsTabFolders,
  sessionsTabs,
  type SessionFolderSources,
  type SessionsTab,
} from "./sessionFolderTabs"
import type { LocalRepositoryItem } from "./types/repository"

const personal: CloudWorkspace = { id: "ws-personal", name: "Avery", kind: "personal" }
const acme: CloudWorkspace = {
  id: "ws-acme",
  name: "Acme",
  kind: "team",
  githubOrganization: { subject: "synthetic-acme", login: "AcmeCo" },
}
const beta: CloudWorkspace = { id: "ws-beta", name: "beta", kind: "team" }

function group(id: string, overrides: Partial<CloudProjectGroup> = {}): CloudProjectGroup {
  return {
    id,
    name: id,
    path: `/code/${id}`,
    memberPaths: [`/code/${id}`],
    sessionCount: 3,
    worktreeCount: 0,
    isRepository: true,
    groupingComplete: true,
    captureSupported: true,
    indexedAgents: ["claude-code"],
    environment: "native",
    ...overrides,
  }
}

function repo(name: string, overrides: Partial<LocalRepositoryItem> = {}): LocalRepositoryItem {
  return {
    key: name,
    repoName: name,
    fullName: `avery/${name}`,
    status: "accessible",
    repoRoot: `/code/${name}`,
    sessionCount: 2,
    worktreeCount: 0,
    enabled: true,
    isRepository: true,
    ...overrides,
  }
}

function sources(overrides: Partial<SessionFolderSources> = {}): SessionFolderSources {
  return {
    local: [],
    groups: [],
    destinations: () => [],
    savedFolders: [],
    staged: new Map(),
    includeNonRepoFolders: false,
    discoveryComplete: true,
    login: "avery",
    ...overrides,
  }
}

const tabFor = (id: string, workspaces = [personal, acme, beta]) =>
  sessionsTabs(workspaces).find((tab) => tab.id === id) as SessionsTab
const names = (entries: readonly { name: string }[]) => entries.map(({ name }) => name)

describe("sessionsTabs", () => {
  it("puts Local and Personal first, then teams by name", () => {
    expect(sessionsTabs([beta, personal, acme]).map(({ id, label }) => [id, label])).toEqual([
      ["local", "Local"],
      ["personal", "Personal"],
      ["team:ws-acme", "Team · Acme"],
      ["team:ws-beta", "Team · beta"],
    ])
  })

  it("keeps Personal and Team placeholders when signed out", () => {
    const tabs = sessionsTabs(undefined)
    expect(tabs.map(({ id }) => id)).toEqual(["local", "personal", "team"])
    expect(tabs.every((tab) => tab.workspace === undefined)).toBe(true)
  })
})

describe("Local tab", () => {
  const local = tabFor("local")

  it("watches scanned repositories and suggests the rest", () => {
    const result = sessionsTabFolders(
      local,
      sources({
        local: [
          repo("small", { sessionCount: 1 }),
          repo("big", { sessionCount: 9 }),
          repo("off", { enabled: false, status: "disabled" }),
        ],
      }),
    )
    expect(names(result.chosen)).toEqual(["big", "small"])
    expect(names(result.suggested)).toEqual(["off"])
    expect(result.cantSync).toEqual([])
  })

  it("merges clones of one repository and marks partial scanning", () => {
    const result = sessionsTabFolders(
      local,
      sources({
        local: [
          repo("app", { key: "a", sessionCount: 4 }),
          repo("app", { key: "b", repoRoot: "/other/app", sessionCount: 1, enabled: false }),
        ],
      }),
    )
    expect(result.chosen).toHaveLength(1)
    expect(result.chosen[0]).toMatchObject({ sessionCount: 5, partlyScanned: true })
  })

  it("merges clones at different roots and keeps each clone path", () => {
    const result = sessionsTabFolders(
      local,
      sources({
        local: [
          repo("app", { key: "a", repoRoot: "/other/app", enabled: false }),
          repo("app", { key: "b", repoRoot: "/code/app" }),
          repo("app", { key: "c", repoRoot: "/code/app", wslDistro: "Ubuntu" }),
        ],
        groups: [group("app", { memberPaths: ["/code/app", "/wt/app-fix"] })],
      }),
    )
    expect(result.suggested).toEqual([])
    expect(result.chosen).toHaveLength(2)
    expect(result.chosen.find((entry) => !entry.wslDistro)).toMatchObject({
      path: "/code/app",
      groupId: "app",
      worktreePaths: ["/other/app", "/wt/app-fix"],
      partlyScanned: true,
    })
  })

  it("takes the Cloud group of the shown clone and lists every group's paths", () => {
    const result = sessionsTabFolders(
      local,
      sources({
        local: [
          repo("app", { key: "a", repoRoot: "/other/app", enabled: false }),
          repo("app", { key: "b", repoRoot: "/code/app" }),
        ],
        groups: [
          group("other-app", { path: "/other/app", memberPaths: ["/other/app", "/wt/other"] }),
          group("app", { memberPaths: ["/code/app", "/wt/app-fix"] }),
        ],
      }),
    )
    expect(result.chosen[0]).toMatchObject({
      path: "/code/app",
      groupId: "app",
      worktreePaths: ["/other/app", "/wt/app-fix", "/wt/other"],
    })
  })

  it("matches native rows only to native Cloud groups at the same path", () => {
    const result = sessionsTabFolders(
      local,
      sources({
        local: [repo("app")],
        groups: [
          group("native-app", { path: "/code/app", memberPaths: ["/code/app", "/wt/native"] }),
          group("ssh-app", {
            path: "/code/app",
            environment: "ssh:box",
            memberPaths: ["/code/app", "/wt/ssh"],
          }),
        ],
      }),
    )
    expect(result.chosen[0]).toMatchObject({
      groupId: "native-app",
      worktreePaths: ["/wt/native"],
    })
  })

  it("matches a row to a repository-wide group through its member paths", () => {
    const result = sessionsTabFolders(
      local,
      sources({
        local: [repo("app")],
        groups: [
          group("app-wide", {
            path: "/other/app",
            repositoryWide: true,
            memberPaths: ["/other/app", "/code/app", "/wt/app"],
          }),
        ],
      }),
    )
    expect(result.chosen[0]).toMatchObject({
      path: "/code/app",
      groupId: "app-wide",
      worktreePaths: ["/other/app", "/wt/app"],
    })
  })

  it("leaves the group off when only another clone has one, and adds worktree counts", () => {
    const result = sessionsTabFolders(
      local,
      sources({
        local: [
          repo("app", { key: "a", repoRoot: "/other/app", enabled: false, worktreeCount: 1 }),
          repo("app", { key: "b", repoRoot: "/code/app", worktreeCount: 1 }),
          repo("app", { key: "c", repoRoot: "/code/app", worktreeCount: 1 }),
        ],
        groups: [
          group("other-app", { path: "/other/app", memberPaths: ["/other/app", "/wt/other"] }),
        ],
      }),
    )
    expect(result.chosen[0]?.groupId).toBeUndefined()
    expect(result.chosen[0]).toMatchObject({
      path: "/code/app",
      sessionCount: 4,
      worktreeCount: 2,
      worktreePaths: ["/other/app", "/wt/other"],
    })
  })

  it("offers Open for a blocked clone only when its path is known", () => {
    const blocked = (suspectedPath: string | null) =>
      sessionsTabFolders(
        local,
        sources({
          local: [repo("app", { status: "permission_denied", repoRoot: null, suspectedPath })],
        }),
      ).chosen[0]
    expect(blocked(null)).toMatchObject({ path: "", canOpen: false })
    expect(blocked("/code/app")).toMatchObject({ path: "/code/app", canOpen: true })
  })

  it("treats a blank WSL name as native", () => {
    const result = sessionsTabFolders(
      local,
      sources({ local: [repo("app", { wslDistro: " " })], groups: [group("app")] }),
    )
    expect(result.chosen[0]).toMatchObject({ groupId: "app", canOpen: true })
    expect(result.chosen[0]).not.toHaveProperty("wslDistro")
  })

  it("does not match a row to a group with an unknown environment", () => {
    const result = sessionsTabFolders(
      local,
      sources({
        local: [repo("app")],
        groups: [(({ environment: _, ...rest }) => rest)(group("app"))],
      }),
    )
    expect(result.chosen[0]?.groupId).toBeUndefined()
  })

  it("keeps an unknown session count unknown", () => {
    const { sessionCount: _, ...unknown } = repo("app")
    expect(sessionsTabFolders(local, sources({ local: [unknown] })).chosen[0]).toMatchObject({
      sessionCount: null,
    })
  })

  it("shows a repository with no clone on this Mac as missing", () => {
    const result = sessionsTabFolders(
      local,
      sources({ local: [repo("gone", { status: "not_cloned", repoRoot: null })] }),
    )
    expect(result.chosen[0]).toMatchObject({ name: "gone", missing: true, canOpen: false })
  })

  it("drops a missing repository that the user turned off", () => {
    const result = sessionsTabFolders(
      local,
      sources({
        local: [repo("old", { status: "not_cloned", repoRoot: null, enabled: false })],
      }),
    )
    expect(result).toEqual({ chosen: [], suggested: [], cantSync: [] })
  })

  it("hides non-repository folders until the user includes them", () => {
    const notes = repo("notes", { isRepository: false })
    expect(sessionsTabFolders(local, sources({ local: [notes] })).chosen).toEqual([])
    expect(
      names(
        sessionsTabFolders(local, sources({ local: [notes], includeNonRepoFolders: true }))
          .chosen,
      ),
    ).toEqual(["notes"])
  })

  it("lists worktree paths from the matching Cloud group", () => {
    const result = sessionsTabFolders(
      local,
      sources({
        local: [repo("app")],
        groups: [group("app", { memberPaths: ["/code/app", "/wt/app-fix"] })],
      }),
    )
    expect(result.chosen[0]?.worktreePaths).toEqual(["/wt/app-fix"])
  })
})

describe("Team tab", () => {
  const team = tabFor("team:ws-acme")

  it("suggests GitHub organization matches and never pre-selects them", () => {
    const result = sessionsTabFolders(
      team,
      sources({
        groups: [
          group("api", { githubOrganization: "acmeco" }),
          group("other", { githubOrganization: "someone" }),
          group("plain"),
        ],
      }),
    )
    expect(result.chosen).toEqual([])
    expect(names(result.suggested)).toEqual(["api"])
  })

  it("shows saved folders with their other destinations", () => {
    const result = sessionsTabFolders(
      team,
      sources({
        groups: [group("api", { githubOrganization: "AcmeCo" })],
        destinations: () => ["ws-acme", "ws-personal"],
      }),
    )
    expect(result.chosen[0]).toMatchObject({
      name: "api",
      staged: false,
      otherDestinations: ["ws-personal"],
    })
    expect(result.suggested).toEqual([])
  })

  it("shows a staged add as chosen and staged", () => {
    const result = sessionsTabFolders(
      team,
      sources({ groups: [group("api")], staged: new Map([["api", "ws-acme"]]) }),
    )
    expect(result.chosen[0]).toMatchObject({ name: "api", staged: true })
  })

  it("hides a folder that is staged to move away", () => {
    const result = sessionsTabFolders(
      team,
      sources({
        groups: [group("api")],
        destinations: () => ["ws-acme"],
        staged: new Map([["api", "ws-beta"]]),
      }),
    )
    expect(result.chosen).toEqual([])
    expect(
      sessionsTabFolders(
        tabFor("team:ws-beta"),
        sources({
          groups: [group("api")],
          destinations: () => ["ws-acme"],
          staged: new Map([["api", "ws-beta"]]),
        }),
      ).chosen[0],
    ).toMatchObject({ name: "api", staged: true, otherDestinations: [] })
  })

  it("marks a staged folder as pending when Sync now drops its other destinations", () => {
    const result = sessionsTabFolders(
      team,
      sources({
        groups: [group("api")],
        destinations: () => ["ws-acme", "ws-personal"],
        staged: new Map([["api", "ws-acme"]]),
      }),
    )
    expect(result.chosen[0]).toMatchObject({ staged: true, otherDestinations: [] })
  })

  it("shows one clone rule of a repository-wide group as its own row", () => {
    const wide = group("api", {
      repositoryWide: true,
      memberPaths: ["/code/api", "/other/api"],
    })
    const rules = sources({
      groups: [wide],
      destinations: () => [],
      savedFolders: [{ path: "/other/api", destination: "ws-acme" }],
    })
    expect(sessionsTabFolders(team, rules)).toMatchObject({
      chosen: [{ path: "/other/api", missing: false, canOpen: true, worktreePaths: [] }],
      suggested: [],
    })
    expect(sessionsTabFolders(tabFor("personal"), rules)).toEqual({
      chosen: [],
      suggested: [],
      cantSync: [],
    })
  })

  it("shows a saved rule that discovery did not find as missing", () => {
    const result = sessionsTabFolders(
      team,
      sources({ savedFolders: [{ path: "/code/old-api", destination: "ws-acme" }] }),
    )
    expect(result.chosen[0]).toMatchObject({ name: "old-api", missing: true })
    expect(
      sessionsTabFolders(
        team,
        sources({
          savedFolders: [{ path: "/code/old-api", destination: "ws-acme" }],
          discoveryComplete: false,
        }),
      ).chosen,
    ).toEqual([])
  })

  it("shows a found folder as saved when a rule here covers its path", () => {
    const result = sessionsTabFolders(
      team,
      sources({
        groups: [group("api", { githubOrganization: "AcmeCo" })],
        destinations: () => [],
        savedFolders: [{ path: "/code/api", destination: "ws-acme" }],
      }),
    )
    expect(result.chosen).toHaveLength(1)
    expect(result.chosen[0]).toMatchObject({ name: "api", missing: false, staged: false })
    expect(result.suggested).toEqual([])
  })

  it("shows a saved rule as missing when only an SSH group has its path", () => {
    const result = sessionsTabFolders(
      team,
      sources({
        groups: [group("api", { environment: "ssh:box", groupingComplete: false })],
        savedFolders: [{ path: "/code/api", destination: "ws-acme" }],
      }),
    )
    expect(result.chosen[0]).toMatchObject({ path: "/code/api", missing: true })
  })

  it("does not repeat a saved rule that a group already covers", () => {
    const result = sessionsTabFolders(
      team,
      sources({
        groups: [group("api", { memberPaths: ["/code/api", "/wt/api-2"] })],
        destinations: () => ["ws-acme"],
        savedFolders: [{ path: "/wt/api-2", destination: "ws-acme" }],
      }),
    )
    expect(names(result.chosen)).toEqual(["api"])
  })

  it("gives can't-sync reasons only after discovery finishes", () => {
    const groups = [group("gem", { captureSupported: false, indexedAgents: ["gemini"] })]
    expect(
      sessionsTabFolders(team, sources({ groups, discoveryComplete: false })).cantSync,
    ).toEqual([])
    expect(sessionsTabFolders(team, sources({ groups })).cantSync).toEqual([
      expect.objectContaining({ reason: { kind: "agents", agents: ["gemini"] } }),
    ])
  })

  it("gives WSL and unchecked non-repository folders a reason when non-repository folders are hidden", () => {
    const groups = [
      group("wsl", { captureSupported: false, isRepository: false, environment: "wsl:ubuntu" }),
      group("stale", { captureSupported: false, isRepository: false, discoveryStale: true }),
      group("notes", { captureSupported: false, isRepository: false }),
    ]
    expect(
      sessionsTabFolders(team, sources({ groups })).cantSync.map(({ entry, reason }) => [
        entry.name,
        reason.kind,
      ]),
    ).toEqual([
      ["stale", "check_failed"],
      ["wsl", "wsl"],
    ])
  })

  it("never suggests a WSL folder and keeps the local distribution name", () => {
    const groups = [group("wsl", { githubOrganization: "AcmeCo", environment: "wsl:ubuntu" })]
    const result = sessionsTabFolders(
      team,
      sources({ groups, local: [repo("wsl", { wslDistro: "Ubuntu" })] }),
    )
    expect(result.suggested).toEqual([])
    expect(result.cantSync).toEqual([
      expect.objectContaining({
        entry: expect.objectContaining({ wslDistro: "Ubuntu" }),
        reason: { kind: "wsl", distro: "Ubuntu" },
      }),
    ])
  })

  it("shows a clone rule when its repository-wide group is saved to another destination", () => {
    const wide = group("api", {
      repositoryWide: true,
      memberPaths: ["/code/api", "/other/api"],
    })
    const rules = sources({
      groups: [wide],
      destinations: () => ["ws-personal"],
      savedFolders: [{ path: "/other/api", destination: "ws-acme" }],
    })
    expect(sessionsTabFolders(team, rules).chosen).toMatchObject([
      { path: "/other/api", missing: false },
    ])
  })

  it("keeps a blocked folder with an unknown session count in the can't-sync list", () => {
    const groups = [group("wsl", { environment: "wsl:ubuntu", sessionCount: null })]
    expect(sessionsTabFolders(team, sources({ groups })).cantSync).toMatchObject([
      { reason: { kind: "wsl" } },
    ])
  })

  it("matches a shared member path to the same group in any order", () => {
    const wide = group("b-wide", { repositoryWide: true, memberPaths: ["/code/app", "/wt/a"] })
    const other = group("a-other", { path: "/other/app", memberPaths: ["/wt/a"] })
    const local = [repo("app", { repoRoot: "/wt/a" })]
    const groupIds = (groups: CloudProjectGroup[]) => {
      const tab = sessionsTabFolders(tabFor("local"), sources({ groups, local }))
      return [...tab.chosen, ...tab.suggested].map((entry) => entry.groupId)
    }
    expect(groupIds([wide, other])).toEqual(["b-wide"])
    expect(groupIds([other, wide])).toEqual(["b-wide"])
  })

  it("hides the clone rules of a repository-wide group that is staged to move away", () => {
    const wide = group("api", {
      repositoryWide: true,
      memberPaths: ["/code/api", "/other/api"],
    })
    const result = sessionsTabFolders(
      team,
      sources({
        groups: [wide],
        savedFolders: [{ path: "/other/api", destination: "ws-acme" }],
        staged: new Map([["api", "ws-beta"]]),
      }),
    )
    expect(result.chosen).toEqual([])
  })

  it("marks a saved group that discovery no longer finds as missing", () => {
    const gone = group("api", {
      discoveryMissing: true,
      captureSupported: false,
      canOpen: true,
    })
    const saved = sessionsTabFolders(
      team,
      sources({
        groups: [gone],
        destinations: () => ["ws-acme"],
        savedFolders: [{ path: "/code/api", destination: "ws-acme" }],
      }),
    )
    expect(saved.chosen).toMatchObject([{ groupId: "api", missing: true, canOpen: false }])
    const unsaved = sessionsTabFolders(team, sources({ groups: [gone] }))
    expect(unsaved).toEqual({ chosen: [], suggested: [], cantSync: [] })
  })

  it("matches an exact path to the same group in any order", () => {
    const gone = group("a-gone", { path: "/code/app", discoveryMissing: true })
    const found = group("b-found", { path: "/code/app", memberPaths: ["/code/app", "/wt/b"] })
    const local = [repo("app")]
    const groupIds = (groups: CloudProjectGroup[]) =>
      sessionsTabFolders(tabFor("local"), sources({ groups, local })).chosen.map(
        (entry) => entry.groupId,
      )
    expect(groupIds([gone, found])).toEqual(["b-found"])
    expect(groupIds([found, gone])).toEqual(["b-found"])
  })

  it("matches a found member path before a missing exact path", () => {
    const gone = group("a-gone", { path: "/code/app", discoveryMissing: true })
    const wide = group("b-wide", {
      path: "/other/app",
      repositoryWide: true,
      memberPaths: ["/other/app", "/code/app"],
    })
    const local = [repo("app")]
    const groupIds = (groups: CloudProjectGroup[]) =>
      sessionsTabFolders(tabFor("local"), sources({ groups, local })).chosen.map(
        (entry) => entry.groupId,
      )
    expect(groupIds([gone, wide])).toEqual(["b-wide"])
    expect(groupIds([wide, gone])).toEqual(["b-wide"])
  })

  it("gives a local row no group ID when only a missing group has its path", () => {
    const gone = group("a-gone", { path: "/code/app", discoveryMissing: true })
    const [row] = sessionsTabFolders(
      tabFor("local"),
      sources({ groups: [gone], local: [repo("app")] }),
    ).chosen
    expect(row).toBeDefined()
    expect(row!.groupId).toBeUndefined()
  })

  it("trims the local distribution name in the WSL reason", () => {
    const groups = [group("wsl", { environment: "wsl:ubuntu" })]
    const result = sessionsTabFolders(
      team,
      sources({ groups, local: [repo("wsl", { wslDistro: " Ubuntu " })] }),
    )
    expect(result.cantSync[0]?.reason).toEqual({ kind: "wsl", distro: "Ubuntu" })
  })

  it("leaves another owner's folders out of the can't-sync list", () => {
    const groups = [
      group("theirs", { captureSupported: false, githubOrganization: "OtherCo" }),
      group("ours", { captureSupported: false, githubOrganization: "acmeco" }),
      group("unowned", { captureSupported: false }),
    ]
    expect(
      names(sessionsTabFolders(team, sources({ groups })).cantSync.map(({ entry }) => entry)),
    ).toEqual(["ours", "unowned"])
    expect(
      names(
        sessionsTabFolders(tabFor("personal"), sources({ groups })).cantSync.map(
          ({ entry }) => entry,
        ),
      ),
    ).toEqual(["unowned"])
  })

  it("leaves folders with no sessions out of the can't-sync list", () => {
    const groups = [group("empty", { captureSupported: false, sessionCount: 0 })]
    expect(sessionsTabFolders(team, sources({ groups })).cantSync).toEqual([])
  })

  it("shows nothing on a placeholder tab", () => {
    const placeholder = tabFor("team", [personal])
    expect(sessionsTabFolders(placeholder, sources({ groups: [group("api")] }))).toEqual({
      chosen: [],
      suggested: [],
      cantSync: [],
    })
  })
})

describe("Personal tab", () => {
  it("suggests the login's repositories and folders with no owner", () => {
    const result = sessionsTabFolders(
      tabFor("personal"),
      sources({
        groups: [
          group("mine", { githubOrganization: "Avery" }),
          group("local-only"),
          group("work", { githubOrganization: "AcmeCo" }),
        ],
      }),
    )
    expect(names(result.suggested)).toEqual(["local-only", "mine"])
    expect(result.chosen).toEqual([])
  })
})

describe("cantSyncReason", () => {
  it("names WSL first, with the distribution", () => {
    expect(
      cantSyncReason(group("w", { captureSupported: false, environment: "wsl:ubuntu" })),
    ).toEqual({ kind: "wsl", distro: "ubuntu" })
  })

  it("treats a native environment as not WSL", () => {
    expect(
      cantSyncReason(group("n", { captureSupported: false, environment: "native" })),
    ).toEqual({ kind: "no_eligible_sessions" })
  })

  it("gives the SSH host ID instead of asking for a retry", () => {
    expect(
      cantSyncReason(
        group("s", {
          captureSupported: false,
          environment: "ssh:11111111-2222-3333-4444-555555555555",
          groupingComplete: false,
        }),
      ),
    ).toEqual({ kind: "ssh", hostId: "11111111-2222-3333-4444-555555555555" })
  })

  it("gives a WSL folder with only Antigravity sessions the WSL reason", () => {
    expect(
      cantSyncReason(
        group("w", {
          captureSupported: false,
          environment: "wsl:ubuntu",
          indexedAgents: ["antigravity"],
        }),
      ).kind,
    ).toBe("wsl")
  })

  it("gives a supported group with no environment its own reason", () => {
    const unknown = group("u", { captureSupported: true, indexedAgents: ["claude"] })
    delete unknown.environment
    expect(cantSyncReason(unknown)).toEqual({ kind: "unknown_environment" })
    expect(cantSyncReason({ ...unknown, environment: "other:host" })).toEqual({
      kind: "unknown_environment",
    })
  })

  it("asks for a retry when the check did not finish", () => {
    expect(cantSyncReason(group("s", { discoveryStale: true }))).toEqual({
      kind: "check_failed",
    })
    expect(cantSyncReason(group("g", { groupingComplete: false }))).toEqual({
      kind: "check_failed",
    })
  })

  it("names the agents when none of them can sync", () => {
    expect(
      cantSyncReason(group("a", { captureSupported: false, indexedAgents: ["antigravity"] })),
    ).toEqual({ kind: "agents", agents: ["antigravity"] })
  })

  it("falls back to a general reason when a supported agent is present", () => {
    expect(
      cantSyncReason(
        group("m", { captureSupported: false, indexedAgents: ["antigravity", "codex"] }),
      ),
    ).toEqual({ kind: "no_eligible_sessions" })
  })
})

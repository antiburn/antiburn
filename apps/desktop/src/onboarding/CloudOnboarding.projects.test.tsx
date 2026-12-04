import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react"
import { expect, it, vi } from "vitest"
import type { CloudOngoingPort, CloudOngoingStatus, CloudWorkspace } from "../lib/cloud"
import { CloudOnboarding } from "./CloudOnboarding"
import { CloudSession } from "./CloudSession"
import {
  cloudProjectFixture,
  ongoingStatus,
  projectGroup,
} from "./__tests__/cloudProjectFixtures"

const personal = { id: "synthetic-personal", name: "Personal", kind: "personal" } as const
const team = { id: "synthetic-team", name: "Example Team", kind: "team" } as const
const teamWithOrganization = (login: string, subject = "42"): CloudWorkspace => ({
  ...team,
  githubOrganization: { subject, login },
})

type ProjectPage = Awaited<ReturnType<CloudOngoingPort["groups"]>>

function teamProjectPage(group = projectGroup({ githubOrganization: "example-org" })) {
  const { sourceKind, sourcePath } = group.projects[0]!
  return {
    groups: [group],
    sourceRoots: [{ sourceKind, path: sourcePath }],
    nextCursor: null,
    partial: false,
  } satisfies ProjectPage
}

function renderTeamSuggestion(
  { port, ongoing }: ReturnType<typeof cloudProjectFixture>,
  listing: ProjectPage,
  workspaces = async (): Promise<CloudWorkspace[]> => [
    personal,
    teamWithOrganization("example-org"),
  ],
  firstPage = listing,
) {
  port.ongoing!.previewGroups = vi.fn(async () => listing)
  port.workspaces = workspaces
  ongoing.groups.mockResolvedValue(firstPage)
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  render(
    <CloudOnboarding
      session={session}
      analytics={false}
      onBack={vi.fn()}
      onComplete={vi.fn()}
    />,
  )
  return session
}

async function choosePersonalDestination() {
  const destination = await screen.findByRole<HTMLSelectElement>("combobox", {
    name: /Sync destination for Studio/,
  })
  await waitFor(() => expect(destination).toBeEnabled())
  if (destination.value !== personal.id)
    fireEvent.change(destination, { target: { value: personal.id } })
  return destination
}

it("uses Start as explicit grouped consent without saving row defaults", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const done = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  const destination = await choosePersonalDestination()
  expect(destination).toHaveValue(personal.id)
  expect(screen.getByText("1 worktree")).toBeVisible()
  expect(screen.queryByText("/Example/claude/projects/studio")).not.toBeInTheDocument()
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(screen.queryByRole("checkbox")).not.toBeInTheDocument()
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(start).toHaveAccessibleDescription(expect.stringContaining("Sync full sessions"))
  expect(screen.getByText("1 folder selected", { exact: true })).toBeVisible()
  expect(document.querySelector("footer")).not.toContainElement(
    screen.getByText("1 folder selected"),
  )
  expect(document.querySelector("footer")?.querySelectorAll("p")).toHaveLength(0)
  expect(screen.getByRole("button", { name: "Continue locally" })).toHaveClass(
    "onboarding-secondary",
  )
  expect(start).toBeEnabled()
  fireEvent.click(start)
  expect(await screen.findByRole("heading", { name: "Syncing your sessions" })).toBeVisible()
  expect(ongoing.enable).toHaveBeenCalledOnce()
  expect(screen.getByText("Local tools unavailable")).toBeVisible()
  expect(screen.queryByRole("progressbar")).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: /Retry|Remove/ })).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole("button", { name: "Done" }))
  expect(done).toHaveBeenCalledOnce()
})

it("keeps a newer workspace draft when the first folder save finishes", async () => {
  const { port, ongoing, emit } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal, team])
  let finishSave!: () => void
  ongoing.enable.mockImplementationOnce(
    (consent) =>
      new Promise((resolve) => {
        finishSave = () => {
          emit({ syncEnabled: true })
          resolve(
            ongoingStatus({
              status: "ready",
              consentVersion: consent.version,
              selectedSources: consent.selectedSources,
              projects: consent.projects,
              projectChoices: consent.projectChoices,
            }),
          )
        }
      }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const picker = await choosePersonalDestination()
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  await waitFor(() => expect(ongoing.enable).toHaveBeenCalledOnce())
  expect(picker).toBeEnabled()
  fireEvent.change(picker, { target: { value: team.id } })
  expect(picker).toHaveValue(team.id)

  await act(async () => finishSave())
  expect(screen.getByRole("heading", { name: "Choose sources for antiburn" })).toBeVisible()
  expect(screen.getByRole("button", { name: "Save folder changes" })).toBeEnabled()
  expect(picker).toHaveValue(team.id)
  expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({ destinationId: personal.id }),
  )
  expect(ongoing.setProject).not.toHaveBeenCalled()
})

it.each([false, true])(
  "requires an explicit Personal destination with the only workspace (preview: %s)",
  async (withPreview) => {
    const { port, ongoing } = cloudProjectFixture()
    if (withPreview)
      port.ongoing!.previewGroups = vi.fn(async () => ({
        groups: [],
        sourceRoots: [],
        nextCursor: null,
        partial: false,
      }))
    port.workspaces = vi.fn(async () => [personal])
    render(
      <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
    )

    const destination = await screen.findByRole("combobox", {
      name: "Sync destination for Studio: /Example/Studio",
    })
    await waitFor(() => expect(destination).toBeEnabled())
    const start = screen.getByRole("button", { name: "Start syncing" })
    expect(destination).toHaveValue("")
    expect(start).toBeDisabled()
    expect(ongoing.enable).not.toHaveBeenCalled()

    fireEvent.change(destination, { target: { value: personal.id } })
    expect(start).toBeEnabled()
    fireEvent.click(start)
    await waitFor(() => expect(ongoing.enable).toHaveBeenCalledOnce())
  },
)

it.each([false, true])(
  "rechecks choices from the early folder preview (binding changes: %s)",
  async (changed) => {
    const { port, ongoing } = cloudProjectFixture()
    const group = projectGroup()
    const first = group.projects[0]!
    const source = { sourceKind: first.sourceKind, path: first.sourcePath }
    const early = { groups: [group], sourceRoots: [source], nextCursor: null, partial: false }
    let finishListing!: (page: typeof early) => void
    const full = new Promise<typeof early>((resolve) => {
      finishListing = resolve
    })
    port.ongoing!.previewGroups = vi.fn(async () => early)
    ongoing.groups.mockReturnValue(full)
    port.workspaces = vi.fn(async () => [personal, team])
    render(
      <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
    )

    const destination = await screen.findByRole("combobox", {
      name: "Sync destination for Studio: /Example/Studio",
    })
    expect(screen.getByText("Checking more folders…")).toBeVisible()
    fireEvent.change(destination, { target: { value: team.id } })
    expect(destination).toHaveValue(team.id)
    expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
    expect(ongoing.enable).not.toHaveBeenCalled()

    const finalPath = "/Example/New Worktree"
    await act(async () =>
      finishListing({
        ...early,
        groups: changed
          ? [
              {
                ...group,
                folderPaths: [...group.folderPaths, finalPath],
                projects: [...group.projects, { ...first, projectPath: finalPath }],
              },
            ]
          : [group],
      }),
    )
    await waitFor(() =>
      expect(screen.queryByText("Checking more folders…")).not.toBeInTheDocument(),
    )
    expect(destination).toHaveValue(changed ? "" : team.id)
    if (changed) expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
    else expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled()
    expect(ongoing.enable).not.toHaveBeenCalled()
  },
)

it("orders folders by name and path even when refresh changes their arrival order", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const anchor = projectGroup().projects[0]!
  const source = { sourceKind: anchor.sourceKind, path: anchor.sourcePath }
  const workspace = teamWithOrganization("example-org")
  const group = (name: string, available = true) =>
    projectGroup({
      id: name,
      label: name,
      path: `/Example/${name}`,
      folderPaths: [`/Example/${name}`],
      projects: available ? [{ ...anchor, projectPath: `/Example/${name}` }] : [],
      captureSupported: available,
    })
  const listing = {
    groups: [
      group("Zulu"),
      group("Hidden", false),
      group("Alpha"),
      { ...group("Alpha"), id: "second-alpha", path: "/Example/second/Alpha" },
      {
        ...group("Studio"),
        githubOrganization: "example-org",
      },
    ],
    sourceRoots: [source],
    nextCursor: null,
    partial: false,
  }
  port.ongoing!.previewGroups = vi.fn(async () => ({ ...listing, groups: [] }))
  port.workspaces = vi.fn(async () => [personal, workspace])
  ongoing.groups.mockResolvedValue(listing)
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  render(
    <CloudOnboarding
      session={session}
      analytics={false}
      onBack={vi.fn()}
      onComplete={vi.fn()}
    />,
  )

  const picker = await screen.findByRole("combobox", {
    name: "Sync destination for Studio: /Example/Studio",
  })
  expect(picker).toHaveValue(team.id)
  expect(
    screen.getByRole("button", { name: "Example Team GitHub organization for Studio" }),
  ).toBeVisible()
  expect(screen.queryByText("Hidden")).not.toBeInTheDocument()
  const labels = () =>
    screen.getAllByRole("combobox").map((choice) => choice.getAttribute("aria-label"))
  const expected = [
    "Sync destination for Alpha: /Example/Alpha",
    "Sync destination for Alpha: /Example/second/Alpha",
    "Sync destination for Studio: /Example/Studio",
    "Sync destination for Zulu: /Example/Zulu",
  ]
  expect(labels()).toEqual(expected)
  ongoing.groups.mockResolvedValue({ ...listing, groups: [...listing.groups].reverse() })
  await act(async () => session.loadProjects())
  expect(labels()).toEqual(expected)
  expect(screen.getByRole("combobox", { name: /Sync destination for Studio/ })).toBe(picker)
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("keeps the folder byline and recognizes a saved repository at a new checkout", async () => {
  const { port, ongoing, emitSync } = cloudProjectFixture()
  const path = "/Example/new/Studio"
  const anchor = projectGroup().projects[0]!
  const group = projectGroup({
    id: "repo-studio",
    path,
    folderPaths: [path],
    worktreeCount: 0,
    repositoryWide: true,
    projects: [{ ...anchor, projectPath: path }],
  })
  ongoing.groups.mockResolvedValue({
    groups: [group],
    sourceRoots: [{ sourceKind: anchor.sourceKind, path: anchor.sourcePath }],
    nextCursor: null,
    partial: false,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )

  await choosePersonalDestination()
  expect(
    screen.getByText("Sync full sessions from selected folders and their linked worktrees."),
  ).toBeVisible()
  act(() =>
    emitSync(
      ongoingStatus({
        status: "ready",
        consentVersion: "desktop-project-sync-v1",
        projects: [anchor],
        exactProjects: [],
        repositoryGroupIds: [group.id],
        repositoryFolders: [{ groupId: group.id, projects: [anchor] }],
        savedFolders: [{ groupId: group.id, path: anchor.projectPath }],
      }),
    ),
  )
  const saved = screen.getByRole("combobox", { name: `Sync destination for Studio: ${path}` })
  expect(saved).toHaveValue(personal.id)
  expect(saved).toBeEnabled()
  expect(
    saved.closest(".cloud-folder-row")?.querySelector("[data-selected=true]"),
  ).not.toBeNull()
  expect(screen.getByText("1 folder selected")).toBeVisible()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(ongoing.setProject).not.toHaveBeenCalled()
})

it("requires a folder destination and distinguishes Personal from a Team with the same name", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal, { ...team, name: personal.name }])
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const workspace = await screen.findByRole("combobox", {
    name: "Sync destination for Studio: /Example/Studio",
  })
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(workspace).toHaveValue("")
  expect(screen.getByRole("option", { name: "Personal" })).toBeEnabled()
  expect(start).toBeDisabled()
  expect(screen.getByRole("option", { name: "Personal (Team)" })).toBeEnabled()
  fireEvent.change(workspace, { target: { value: "synthetic-team" } })
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(workspace).toHaveValue(team.id)
  fireEvent.change(workspace, { target: { value: "synthetic-personal" } })
  expect(workspace).toHaveValue(personal.id)
  expect(start).toBeEnabled()
  fireEvent.click(start)
  await waitFor(() =>
    expect(ongoing.enable).toHaveBeenCalledWith(
      expect.objectContaining({
        destinationId: "synthetic-personal",
        projectChoices: { studio: true },
      }),
    ),
  )
})

it("requires the user to choose the only verified workspace", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal])
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const destination = await screen.findByRole("combobox", {
    name: "Sync destination for Studio: /Example/Studio",
  })
  expect(destination).toHaveValue("")
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  fireEvent.change(destination, { target: { value: personal.id } })
  expect(screen.getByText("1 folder selected")).toBeVisible()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("hides a folder when Desktop cannot verify its worktrees", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups.mockResolvedValue({
    groups: [projectGroup({ groupingComplete: false, captureSupported: false })],
    sourceRoots: [],
    nextCursor: null,
    partial: false,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(
    await screen.findByText("No selectable folders found in your available sessions."),
  ).toBeVisible()
  expect(screen.queryByText("/Example/Studio")).not.toBeInTheDocument()
  expect(screen.queryByText("Worktrees not verified")).not.toBeInTheDocument()
  expect(screen.queryByText("1 worktree")).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
})

it("uses the existing account to save folder consent only for the chosen Team", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const begin = vi.spyOn(port, "begin")
  port.workspaces = vi.fn(async () => [personal, team])
  ongoing.enable.mockResolvedValueOnce(
    ongoingStatus({
      status: "ready",
      destinationId: "synthetic-team",
      consentVersion: "desktop-project-sync-v1",
      projects: projectGroup().projects,
    }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  fireEvent.change(
    await screen.findByRole("combobox", { name: /Sync destination for Studio/ }),
    {
      target: { value: "synthetic-team" },
    },
  )
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(screen.getByRole("combobox", { name: /Sync destination for Studio/ })).toHaveValue(
    team.id,
  )
  const start = screen.getByRole("button", { name: "Start syncing" })
  await waitFor(() => expect(start).toBeEnabled())
  fireEvent.click(start)
  expect(await screen.findByRole("heading", { name: "Syncing your sessions" })).toBeVisible()
  expect(begin).not.toHaveBeenCalled()
  expect(screen.queryByRole("button", { name: "Start syncing" })).not.toBeInTheDocument()
  expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({
      destinationId: "synthetic-team",
      projects: projectGroup().projects,
    }),
  )
})

it("confirms a mixed draft and retries only the folder route that failed", async () => {
  const { port, ongoing, emit } = cloudProjectFixture()
  const docsProject = {
    sourceKind: "claude_jsonl" as const,
    sourcePath: "/Example/claude/projects/docs",
    projectPath: "/Example/Docs",
  }
  ongoing.groups.mockResolvedValue({
    groups: [
      projectGroup(),
      projectGroup({
        id: "docs",
        label: "Docs",
        path: docsProject.projectPath,
        folderPaths: [docsProject.projectPath],
        worktreeCount: 0,
        projects: [docsProject],
      }),
    ],
    sourceRoots: [
      { sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" },
      { sourceKind: docsProject.sourceKind, path: docsProject.sourcePath },
    ],
    nextCursor: null,
    partial: false,
  })
  let personalStatus = ongoingStatus()
  ongoing.status.mockImplementation(async () => personalStatus)
  ongoing.enable
    .mockImplementationOnce(async (consent) => {
      personalStatus = ongoingStatus({
        status: "ready",
        consentVersion: consent.version,
        projects: consent.projects,
        selectedSources: consent.selectedSources,
        projectChoices: consent.projectChoices,
      })
      emit({ syncEnabled: true })
      return personalStatus
    })
    .mockRejectedValueOnce(new Error("Team unavailable"))
    .mockImplementationOnce(async (consent) =>
      ongoingStatus({
        status: "ready",
        destinationId: team.id,
        consentVersion: consent.version,
        projects: consent.projects,
        selectedSources: consent.selectedSources,
        projectChoices: consent.projectChoices,
      }),
    )
  port.workspaces = vi.fn(async () => [personal, team])
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )

  const studio = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  const docs = screen.getByRole("combobox", { name: /Sync destination for Docs/ })
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(studio).toHaveValue("")
  expect(docs).toHaveValue("")
  fireEvent.change(studio, { target: { value: personal.id } })
  fireEvent.change(docs, { target: { value: team.id } })
  await waitFor(() => expect(docs).toBeEnabled())
  expect(screen.getByText("2 folders selected")).toBeVisible()
  expect(screen.getByText("Each folder uploads only to its selected workspace.")).toBeVisible()
  expect(start).toBeEnabled()
  expect(ongoing.enable).not.toHaveBeenCalled()

  fireEvent.click(start)
  expect(
    await screen.findByText(/Could not confirm folder sync for Example Team/),
  ).toBeVisible()
  act(() => emit({ syncEnabled: true }))
  expect(screen.getByText(/Could not confirm folder sync for Example Team/)).toBeVisible()
  expect(screen.queryByRole("button", { name: "Done" })).not.toBeInTheDocument()
  expect(ongoing.enable).toHaveBeenNthCalledWith(
    1,
    expect.objectContaining({
      destinationId: personal.id,
      projects: projectGroup().projects,
    }),
  )
  expect(ongoing.enable).toHaveBeenNthCalledWith(
    2,
    expect.objectContaining({ destinationId: team.id, projects: [docsProject] }),
  )
  const savedPicker = screen.getByRole("combobox", { name: /Sync destination for Studio/ })
  expect(savedPicker).toHaveValue(personal.id)
  expect(savedPicker).toBeEnabled()
  expect(screen.getByRole("combobox", { name: /Sync destination for Docs/ })).toHaveValue(
    team.id,
  )

  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  expect(await screen.findByRole("heading", { name: "Syncing your sessions" })).toBeVisible()
  expect(ongoing.enable).toHaveBeenCalledTimes(3)
  expect(ongoing.enable).toHaveBeenNthCalledWith(
    3,
    expect.objectContaining({ destinationId: team.id, projects: [docsProject] }),
  )
})

it("does not save the next workspace when a refresh leaves its folder unchecked", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const studio = projectGroup()
  const docsPath = "/Example/Docs"
  const docs = projectGroup({
    id: "docs",
    label: "Docs",
    path: docsPath,
    worktreeCount: 0,
    folderPaths: [docsPath],
    projects: [{ ...studio.projects[0]!, projectPath: docsPath }],
  })
  const listing = {
    groups: [studio, docs],
    sourceRoots: [
      { sourceKind: studio.projects[0]!.sourceKind, path: studio.projects[0]!.sourcePath },
    ],
    nextCursor: null,
    partial: false,
  }
  ongoing.groups.mockResolvedValueOnce(listing)
  port.workspaces = vi.fn(async () => [personal, team])
  let savePersonal!: () => void
  ongoing.enable.mockImplementationOnce(
    (consent) =>
      new Promise((resolve) => {
        savePersonal = () =>
          resolve(
            ongoingStatus({
              status: "ready",
              consentVersion: consent.version,
              projects: consent.projects,
              projectChoices: consent.projectChoices,
            }),
          )
      }),
  )
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  render(
    <CloudOnboarding
      session={session}
      analytics={false}
      onBack={vi.fn()}
      onComplete={vi.fn()}
    />,
  )
  await choosePersonalDestination()
  const picker = screen.getByRole("combobox", { name: /Sync destination for Docs/ })
  fireEvent.change(picker, { target: { value: team.id } })
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  await waitFor(() => expect(ongoing.enable).toHaveBeenCalledOnce())

  let finishListing!: (value: typeof listing) => void
  ongoing.groups.mockReturnValueOnce(new Promise((resolve) => (finishListing = resolve)))
  let read!: Promise<void>
  act(() => {
    read = session.retryFolderScope()
  })
  await waitFor(() => expect(ongoing.groups).toHaveBeenCalledTimes(2))
  expect(picker).toHaveValue(team.id)
  await act(async () => savePersonal())
  expect(
    await screen.findByText(/Could not confirm folder sync for Example Team/),
  ).toBeVisible()
  expect(ongoing.enable).toHaveBeenCalledOnce()
  expect(ongoing.setProject).not.toHaveBeenCalled()
  expect(picker).toHaveValue(team.id)

  await act(async () => {
    finishListing(listing)
    await read
  })
})

it("keeps Start disabled while workspace availability is loading or missing", async () => {
  const { port, ongoing } = cloudProjectFixture()
  let finish!: (workspaces: CloudWorkspace[]) => void
  port.workspaces = vi
    .fn(async (): Promise<CloudWorkspace[]> => [team])
    .mockImplementationOnce(
      () =>
        new Promise<CloudWorkspace[]>((resolve) => {
          finish = resolve
        }),
    )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(await screen.findByText("Checking more folders…")).toBeInTheDocument()
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(start).toBeDisabled()
  const provisional = await screen.findByRole("combobox", {
    name: /Sync destination for Studio/,
  })
  expect(provisional).toBeEnabled()
  expect(provisional).toHaveValue("")
  fireEvent.change(provisional, { target: { value: personal.id } })
  expect(provisional).toHaveValue(personal.id)
  expect(start).toBeDisabled()
  expect(ongoing.groups).toHaveBeenCalledOnce()
  await waitFor(() => expect(port.workspaces).toHaveBeenCalledOnce())
  await act(async () => finish([team]))
  expect(
    await screen.findByText("The selected Cloud workspace is no longer available."),
  ).toBeVisible()
  expect(screen.queryByRole("button", { name: "Refresh folders" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
  expect(provisional).toBeDisabled()
  expect(start).toBeDisabled()
  expect(screen.getByRole("combobox", { name: /Sync destination for Studio/ })).toBe(
    provisional,
  )
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("starts sync for verified folders while a later page is retrying", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup()
  ongoing.groups.mockRejectedValue(new Error("Page unavailable")).mockResolvedValueOnce({
    groups: [group],
    sourceRoots: [{ sourceKind: "claude_jsonl", path: group.projects[0]!.sourcePath }],
    nextCursor: { environment: "native", cwd: "/Example/Next" },
    partial: true,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  fireEvent.click(await screen.findByRole("button", { name: "Load more folders" }))
  expect(await screen.findByText("Still checking for more folders.")).toBeInTheDocument()
  const start = screen.getByRole("button", { name: "Start syncing" })
  const destination = await choosePersonalDestination()
  expect(destination).toHaveValue(personal.id)
  expect(start).toBeEnabled()
  fireEvent.click(start)
  await waitFor(() => expect(ongoing.enable).toHaveBeenCalledOnce())
  expect(ongoing.enable).toHaveBeenCalledWith(
    expect.objectContaining({ projects: group.projects }),
  )
})

it("does not treat a previously checked folder as a new Personal choice", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal, team])
  ongoing.status.mockResolvedValueOnce(
    ongoingStatus({
      status: "ready",
      consentVersion: "desktop-project-sync-v1",
      projectChoices: { studio: true },
    }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(
    screen.getByRole("option", { name: "Choose a workspace", selected: true }),
  ).toBeVisible()
  expect(start).toBeDisabled()
  fireEvent.change(picker, { target: { value: personal.id } })
  expect(start).toBeEnabled()
  expect(picker).toHaveValue(personal.id)
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("observes a replacement Cloud session", async () => {
  const initial = cloudProjectFixture()
  const replacement = cloudProjectFixture()
  const folder = projectGroup({ label: "Replacement" })
  replacement.ongoing.groups.mockResolvedValue({
    groups: [folder],
    sourceRoots: folder.projects.map(({ sourceKind, sourcePath }) => ({
      sourceKind,
      path: sourcePath,
    })),
    nextCursor: null,
    partial: false,
  })
  const props = { analytics: false, onBack: vi.fn(), onComplete: vi.fn() }
  const { rerender } = render(
    <CloudOnboarding
      {...props}
      session={new CloudSession(initial.port, { analytics: false })}
    />,
  )
  expect(
    await screen.findByRole("combobox", { name: /Sync destination for Studio/ }),
  ).toBeVisible()

  rerender(
    <CloudOnboarding
      {...props}
      session={new CloudSession(replacement.port, { analytics: false })}
    />,
  )
  expect(
    await screen.findByRole("combobox", { name: /Sync destination for Replacement/ }),
  ).toBeVisible()
  expect(screen.queryByRole("combobox", { name: /Sync destination for Studio/ })).toBeNull()
})

it("continues with a saved destination while workspace refresh is pending", async () => {
  const { port, ongoing, emit } = cloudProjectFixture()
  emit({ syncEnabled: true })
  port.workspaces = vi.fn(async () => [personal, team])
  ongoing.status.mockResolvedValue(
    ongoingStatus({
      status: "ready",
      projects: projectGroup().projects,
      consentVersion: "desktop-project-sync-v1",
      projectChoices: { studio: true },
    }),
  )
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  render(
    <CloudOnboarding
      session={session}
      analytics={false}
      onBack={vi.fn()}
      onComplete={vi.fn()}
    />,
  )
  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  await waitFor(() => expect(picker).toHaveValue(personal.id))
  expect(picker).toBeEnabled()
  expect(
    picker.closest(".cloud-folder-row")?.querySelector("[data-selected=true]"),
  ).not.toBeNull()
  expect(screen.getByText("1 folder selected")).toBeVisible()
  let finishRefresh!: (workspaces: [typeof personal, typeof team]) => void
  vi.mocked(port.workspaces!).mockReturnValueOnce(
    new Promise((resolve) => {
      finishRefresh = resolve
    }),
  )
  act(() => {
    void session.retryFolderScope()
  })
  await waitFor(() => expect(port.workspaces).toHaveBeenCalledTimes(2))
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(start).toBeEnabled()
  fireEvent.click(start)
  expect(await screen.findByRole("button", { name: "Done" })).toBeEnabled()
  await act(async () => finishRefresh([personal, team]))
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(ongoing.setProject).not.toHaveBeenCalled()
  expect(ongoing.setEnabled).not.toHaveBeenCalled()
})

it("shows a saved destination in the first folder preview", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup()
  const page = await ongoing.groups.getMockImplementation()!(
    { accountId: "synthetic-account", destinationId: personal.id },
    null,
  )
  port.ongoing!.previewGroups = vi.fn(async () => page)
  port.workspaces = vi.fn(async () => [personal, team])
  let finishListing!: (result: typeof page) => void
  ongoing.groups.mockReturnValueOnce(new Promise((resolve) => (finishListing = resolve)))
  ongoing.status.mockResolvedValue(
    ongoingStatus({
      status: "ready",
      consentVersion: "desktop-project-sync-v1",
      projects: group.projects,
    }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  expect(picker).toHaveValue(personal.id)
  expect(within(picker).getByRole("option", { name: team.name })).toBeEnabled()
  fireEvent.change(picker, { target: { value: team.id } })
  expect(picker).toHaveValue(team.id)
  expect(screen.getByRole("button", { name: "Save folder changes" })).toBeDisabled()
  await act(async () => finishListing({ ...page, groups: [], sourceRoots: [], partial: true }))
  expect(picker).toHaveValue(team.id)
  expect(screen.getByRole("button", { name: "Save folder changes" })).toBeDisabled()
  expect(screen.getByText("1 worktree")).toBeVisible()
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(ongoing.setProject).not.toHaveBeenCalled()
})

it("requires review when another window changes a staged folder's saved source", async () => {
  const { port, ongoing, emitSync } = cloudProjectFixture()
  const other = { id: "other-team", name: "Other team", kind: "team" } as const
  const saved = ongoingStatus({
    status: "ready",
    consentVersion: "desktop-project-sync-v1",
    projects: projectGroup().projects,
    projectChoices: { studio: true },
  })
  ongoing.status.mockResolvedValue(saved)
  port.workspaces = vi.fn(async () => [personal, team, other])
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  await waitFor(() => expect(picker).toHaveValue(personal.id))
  fireEvent.change(picker, { target: { value: team.id } })
  act(() => {
    emitSync({ ...saved, policyRevision: "personal-removed", projects: [], projectChoices: {} })
    emitSync({ ...saved, policyRevision: "other-saved", destinationId: other.id })
  })
  expect(picker).toHaveValue(team.id)
  expect(screen.queryByText("Folder changed. Choose again.")).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole("button", { name: "Save folder changes" }))

  expect(await screen.findByText("Folder changed. Choose again.")).toBeVisible()
  expect(picker).toHaveValue(other.id)
  expect(ongoing.setProject).not.toHaveBeenCalled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("keeps the destination staged after verifying that only the old rule was removed", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const saved = ongoingStatus({
    status: "ready",
    consentVersion: "desktop-project-sync-v1",
    projects: projectGroup().projects,
    projectChoices: { studio: true },
  })
  const removed = {
    ...saved,
    policyRevision: "removed",
    projects: [],
    projectChoices: { studio: false },
  }
  ongoing.status.mockResolvedValue(saved)
  port.workspaces = vi.fn(async () => [personal, team])
  ongoing.setProject.mockImplementationOnce(async () => {
    ongoing.status.mockResolvedValue(removed)
    return removed
  })
  ongoing.enable
    .mockRejectedValueOnce(new Error("Synthetic destination failure"))
    .mockResolvedValueOnce({ ...saved, destinationId: team.id, policyRevision: "saved-team" })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  await waitFor(() => expect(picker).toHaveValue(personal.id))
  fireEvent.change(picker, { target: { value: team.id } })
  fireEvent.click(screen.getByRole("button", { name: "Save folder changes" }))

  expect(await screen.findByText("Could not save changes. Try again.")).toBeVisible()
  expect(picker).toHaveValue(team.id)
  expect(ongoing.setProject).toHaveBeenCalledOnce()
  expect(ongoing.enable).toHaveBeenCalledOnce()
  fireEvent.click(screen.getByRole("button", { name: "Save folder changes" }))

  await screen.findByRole("button", { name: "Start syncing" })
  expect(picker).toHaveValue(team.id)
  expect(ongoing.setProject).toHaveBeenCalledOnce()
  expect(ongoing.enable).toHaveBeenNthCalledWith(
    2,
    expect.objectContaining({ destinationId: team.id }),
  )
})

it.each([
  [personal, team],
  [team, personal],
])("keeps a newer Off choice when a move from $0.name finishes", async (from, to) => {
  const { port, ongoing, emit } = cloudProjectFixture()
  const group = projectGroup()
  const policy = (workspace: CloudWorkspace, revision: string, enabled: boolean) =>
    ongoingStatus({
      destinationId: workspace.id,
      policyRevision: revision,
      workspaceName: workspace.name,
      status: "ready",
      consentVersion: "desktop-project-sync-v1",
      projects: enabled ? group.projects : [],
      projectChoices: { [group.id]: enabled },
    })
  const original = policy(personal, "personal-before", from === personal)
  ongoing.status.mockResolvedValue({
    ...original,
    teamStatuses: [policy(team, "team-before", from === team)],
  })
  emit({ syncEnabled: from === personal })
  port.workspaces = vi.fn(async () => [personal, team])
  let finishRemoval!: (status: CloudOngoingStatus) => void
  ongoing.setProject
    .mockReturnValueOnce(new Promise((resolve) => (finishRemoval = resolve)))
    .mockResolvedValueOnce(policy(to, "moved", true))
    .mockResolvedValueOnce(policy(to, "turned-off", false))
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  await waitFor(() => expect(picker).toHaveValue(from.id))

  fireEvent.change(picker, { target: { value: to.id } })
  expect(picker).toHaveValue(to.id)
  expect(ongoing.setProject).not.toHaveBeenCalled()
  fireEvent.click(screen.getByRole("button", { name: "Save folder changes" }))
  await waitFor(() => expect(ongoing.setProject).toHaveBeenCalledOnce())
  expect(picker).toBeEnabled()

  fireEvent.change(picker, { target: { value: "" } })
  expect(picker).toHaveValue("")
  await act(async () => finishRemoval(policy(from, "removed", false)))
  const save = await screen.findByRole("button", { name: "Save folder changes" })
  expect(save).toBeEnabled()
  expect(picker).toHaveValue("")
  expect(screen.getByText("0 folders selected")).toBeVisible()
  expect(ongoing.setProject).toHaveBeenCalledTimes(2)
  expect(ongoing.setProject).toHaveBeenLastCalledWith(
    expect.objectContaining({ destinationId: to.id, selected: true }),
  )

  fireEvent.click(save)
  await waitFor(() =>
    expect(ongoing.setProject).toHaveBeenLastCalledWith(
      expect.objectContaining({
        destinationId: to.id,
        selected: false,
        expectedPolicyRevision: "moved",
      }),
    ),
  )
  expect(await screen.findByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(picker).toHaveValue("")
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("keeps one saved destination of a folder with rules in several workspaces", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup()
  const saved = ongoingStatus({
    status: "ready",
    consentVersion: "desktop-project-sync-v1",
    projects: group.projects,
    projectChoices: { studio: true },
  })
  port.workspaces = vi.fn(async () => [
    personal,
    team,
    { id: "unrelated-team", name: "Unrelated Team", kind: "team" as const },
  ])
  ongoing.status.mockResolvedValue({
    ...saved,
    teamStatuses: [{ ...saved, destinationId: team.id, policyRevision: "team-policy" }],
  })
  ongoing.setProject.mockResolvedValueOnce({
    ...saved,
    policyRevision: "personal-off",
    projects: [],
    projectChoices: { studio: false },
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  await waitFor(() => expect(picker).toHaveDisplayValue("Multiple workspaces"))
  expect(screen.queryByRole("option", { name: "Unrelated Team" })).not.toBeInTheDocument()
  fireEvent.change(picker, { target: { value: team.id } })
  expect(ongoing.setProject).not.toHaveBeenCalled()
  fireEvent.click(screen.getByRole("button", { name: "Save folder changes" }))
  await waitFor(() =>
    expect(ongoing.setProject).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ destinationId: personal.id, selected: false }),
    ),
  )
  const start = await screen.findByRole("button", { name: "Start syncing" })
  expect(start).toBeEnabled()
  expect(picker).toHaveValue(team.id)
  expect(screen.getByText("1 folder selected")).toBeVisible()
  fireEvent.click(start)
  expect(await screen.findByRole("button", { name: "Done" })).toBeEnabled()
  expect(screen.getByRole("heading", { name: "Syncing your sessions" })).toBeVisible()
  expect(ongoing.setProject).toHaveBeenCalledOnce()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it.each(["listed", "unlisted", "no workspace endpoint"] as const)(
  "keeps a saved Team when starting another folder in Personal (%s)",
  async (workspaceList) => {
    const { port, ongoing } = cloudProjectFixture()
    const saved = projectGroup()
    const folder = projectGroup({
      id: "local",
      label: "Local",
      path: "/Example/Local",
      folderPaths: ["/Example/Local"],
      projects: [{ ...saved.projects[0]!, projectPath: "/Example/Local" }],
    })
    ongoing.groups.mockResolvedValue({
      groups: [saved, folder],
      sourceRoots: [
        { sourceKind: saved.projects[0]!.sourceKind, path: saved.projects[0]!.sourcePath },
      ],
      nextCursor: null,
      partial: false,
    })
    if (workspaceList === "no workspace endpoint") delete port.workspaces
    else
      port.workspaces = vi.fn(async () =>
        workspaceList === "listed" ? [personal, team] : [personal],
      )
    ongoing.status.mockResolvedValue(
      ongoingStatus({
        teamStatuses: [
          ongoingStatus({
            status: "ready",
            destinationId: team.id,
            workspaceName: team.name,
            consentVersion: "desktop-project-sync-v1",
            projects: saved.projects,
          }),
        ],
      }),
    )
    render(
      <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
    )
    const savedPicker = await screen.findByRole("combobox", {
      name: /Sync destination for Studio/,
    })
    await waitFor(() => expect(savedPicker).toHaveValue(team.id))
    expect(savedPicker).toBeEnabled()
    expect(savedPicker).toHaveDisplayValue(
      workspaceList === "unlisted" ? `${team.name} (unavailable)` : team.name,
    )
    expect(screen.getByText("1 folder selected")).toBeVisible()
    const next = screen.getByRole("combobox", { name: /Sync destination for Local/ })
    fireEvent.change(next, { target: { value: personal.id } })
    expect(screen.getByText("2 folders selected")).toBeVisible()
    const disclosure =
      "Teammates can read these sessions if your team's privacy settings allow it."
    expect(screen.getByRole("button", { name: "Start syncing" })).toHaveAccessibleDescription(
      expect.stringContaining(disclosure),
    )
    fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
    await waitFor(() => expect(ongoing.enable).toHaveBeenCalledOnce())
    expect(ongoing.enable).toHaveBeenCalledWith(
      expect.objectContaining({ destinationId: personal.id, projects: folder.projects }),
    )
    expect(ongoing.setProject).not.toHaveBeenCalled()
  },
)

it("lets older servers add an explicit Personal choice with the one-workspace switch", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => null)
  ongoing.status.mockResolvedValueOnce(
    ongoingStatus({
      status: "ready",
      consentVersion: "desktop-project-sync-v1",
      projectChoices: { anotherFolder: false },
    }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const toggle = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(toggle).toHaveValue("")
  expect(start).toBeDisabled()
  fireEvent.change(toggle, { target: { value: personal.id } })
  expect(toggle).toHaveValue(personal.id)
  expect(start).toBeEnabled()
  expect(screen.getByText("1 folder selected")).toBeVisible()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("waits for exact folder confirmation before offering Done", async () => {
  const { port, ongoing } = cloudProjectFixture()
  let finish!: (value: CloudOngoingStatus) => void
  ongoing.enable.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finish = resolve
      }),
  )
  const done = vi.fn()
  render(<CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={done} />)
  await choosePersonalDestination()
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  const starting = screen.getByRole("button", { name: "Starting sync…" })
  expect(starting).toBeDisabled()
  expect(starting).toHaveAttribute("aria-busy", "true")
  expect(screen.queryByRole("button", { name: "Done" })).not.toBeInTheDocument()
  await act(async () =>
    finish(
      ongoingStatus({
        status: "ready",
        consentVersion: "desktop-project-sync-v1",
        projects: projectGroup().projects,
      }),
    ),
  )
  fireEvent.click(screen.getByRole("button", { name: "Done" }))
  expect(done).toHaveBeenCalledOnce()
  expect(ongoing.enable).toHaveBeenCalledOnce()
})

it("keeps a failed single-workspace choice selected and ready to retry", async () => {
  const { port, ongoing, emit } = cloudProjectFixture()
  ongoing.enable.mockRejectedValueOnce(new Error("Synthetic unknown result"))
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const folder = await choosePersonalDestination()
  const start = screen.getByRole("button", { name: "Start syncing" })
  fireEvent.click(start)
  expect(await screen.findByText(/Could not confirm folder sync for Personal/)).toBeVisible()
  act(() => emit({ syncEnabled: false }))
  expect(folder).toHaveValue(personal.id)
  expect(start).toBeEnabled()
  expect(screen.queryByRole("button", { name: "Done" })).not.toBeInTheDocument()
  expect(ongoing.enable).toHaveBeenCalledOnce()
  fireEvent.click(start)
  expect(await screen.findByRole("button", { name: "Done" })).toBeEnabled()
  expect(ongoing.enable).toHaveBeenCalledTimes(2)
  expect(ongoing.enable.mock.calls[0]).toEqual(ongoing.enable.mock.calls[1])
})

it("loads another page without approving new members until Start", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups.mockResolvedValueOnce({
    groups: [projectGroup()],
    sourceRoots: [{ sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" }],
    nextCursor: { environment: "native", cwd: "/Example/next" },
    partial: false,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  expect(ongoing.groups).toHaveBeenCalledTimes(1)
  ongoing.groups.mockResolvedValue({
    groups: [
      projectGroup({
        folderPaths: [...projectGroup().folderPaths, "/Example/external/studio-review"],
        worktreeCount: 2,
        projects: [
          ...projectGroup().projects,
          {
            sourceKind: "claude_jsonl",
            sourcePath: "/Example/claude/projects/studio",
            projectPath: "/Example/external/studio-review",
          },
        ],
      }),
    ],
    sourceRoots: [{ sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" }],
    nextCursor: null,
    partial: true,
  })
  fireEvent.click(screen.getByRole("button", { name: "Load more folders" }))
  expect(await screen.findByText("2 worktrees")).toBeVisible()
  expect(screen.getAllByRole("combobox")).toHaveLength(1)
  expect(screen.queryByRole("checkbox")).not.toBeInTheDocument()
  expect(screen.queryByText(/Some folders could not be checked/)).not.toBeInTheDocument()
  expect(ongoing.enable).not.toHaveBeenCalled()
  const destination = screen.getByRole("combobox", { name: /Sync destination for Studio/ })
  fireEvent.change(destination, { target: { value: personal.id } })
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  await waitFor(() => expect(ongoing.enable).toHaveBeenCalledOnce())
  expect(ongoing.enable).toHaveBeenCalledWith(
    expect.objectContaining({
      projects: expect.arrayContaining([
        expect.objectContaining({ projectPath: "/Example/external/studio-review" }),
      ]),
    }),
  )
})

it("does not warn when bounded discovery still has pages to check", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups.mockResolvedValue({
    groups: [projectGroup({ captureSupported: false, projects: [] })],
    sourceRoots: [],
    nextCursor: { environment: "native", cwd: "/Example/next" },
    partial: true,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(await screen.findByRole("button", { name: "Load more folders" })).toBeVisible()
  expect(screen.queryByRole("switch")).not.toBeInTheDocument()
  expect(screen.queryByText(/Could not check uploads/)).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it.each([
  { partial: true, nextCursor: null },
  { partial: false, nextCursor: { environment: "native", cwd: "/Example/Next" } },
])("reports a partial empty result after the final page: %j", async (page) => {
  const { port, ongoing } = cloudProjectFixture()
  const listing = { groups: [], sourceRoots: [], ...page }
  if (page.partial) ongoing.groups.mockResolvedValue(listing)
  else ongoing.groups.mockResolvedValueOnce(listing)
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  if (page.nextCursor) {
    expect(await screen.findByRole("button", { name: "Load more folders" })).toBeVisible()
    expect(screen.queryByText("Folder discovery is incomplete.")).not.toBeInTheDocument()
  } else {
    expect(await screen.findByText("Folder discovery is incomplete.")).toBeVisible()
    expect(screen.getByRole("button", { name: "Retry folder check" })).toBeEnabled()
  }
  expect(screen.queryByText(/No project folders found/)).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Refresh folders" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
  expect(document.querySelector("footer")?.querySelectorAll("p")).toHaveLength(0)
  if (page.nextCursor) {
    let finish!: (page: Awaited<ReturnType<typeof ongoing.groups>>) => void
    ongoing.groups.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finish = resolve
        }),
    )
    fireEvent.click(screen.getByRole("button", { name: "Load more folders" }))
    expect(await screen.findByText("Checking folders…")).toBeVisible()
    expect(screen.queryByText(/No project folders found/)).not.toBeInTheDocument()
    await act(async () =>
      finish({
        groups: [projectGroup()],
        sourceRoots: [{ sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" }],
        nextCursor: null,
        partial: false,
      }),
    )
    const destination = await screen.findByRole("combobox", {
      name: /Sync destination for Studio/,
    })
    expect(destination).toHaveValue("")
    expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  }
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("keeps verified folders selectable without a partial discovery warning", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups.mockResolvedValueOnce({
    groups: [projectGroup()],
    sourceRoots: [{ sourceKind: "claude_jsonl", path: "/Example/claude/projects/studio" }],
    nextCursor: null,
    partial: true,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const destination = await screen.findByRole("combobox", {
    name: /Sync destination for Studio/,
  })
  expect(screen.getByText("1 found")).toBeVisible()
  expect(screen.queryByText("Folder discovery is incomplete.")).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Retry folder check" })).not.toBeInTheDocument()
  fireEvent.change(destination, { target: { value: personal.id } })
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeEnabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("pauses additional native discovery after the foreground wait and resumes on request", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const group = projectGroup({ sessionCount: 7 })
  const { sourceKind, sourcePath } = group.projects[0]!
  const done = {
    groups: [group],
    sourceRoots: [{ sourceKind, path: sourcePath }],
    nextCursor: null,
    partial: false,
  }
  const pending = { ...done, partial: true, retrySamePage: true }
  let finishBatch!: (page: typeof pending) => void
  port.ongoing!.previewGroups = vi.fn(async () => done)
  ongoing.groups
    .mockResolvedValueOnce(pending)
    .mockResolvedValueOnce(pending)
    .mockImplementationOnce(() => new Promise((resolve) => (finishBatch = resolve)))
    .mockResolvedValue(done)
  vi.useFakeTimers()
  try {
    render(
      <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
    )
    await act(() => vi.advanceTimersByTimeAsync(7_100))
    expect(screen.getByText("Folder checks are taking longer than usual.")).toBeVisible()
    expect(screen.getByText("7 sessions")).toBeVisible()
    expect(screen.getByText("1 found")).toBeVisible()
    expect(screen.queryByRole("button", { name: "Check more folders" })).not.toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Retry folder check" })).not.toBeInTheDocument()
    const destination = screen.getByRole("combobox", { name: /Sync destination for Studio/ })
    expect(destination).toBeEnabled()
    const start = screen.getByRole("button", { name: "Start syncing" })
    fireEvent.change(destination, { target: { value: personal.id } })
    expect(destination).toHaveValue(personal.id)
    expect(start).toBeEnabled()
    await act(async () => finishBatch(pending))
    expect(screen.getByText("7 sessions")).toBeVisible()
    expect(screen.getByText("1 found")).toBeVisible()
    expect(screen.getByText("1 folder selected")).toBeVisible()
    expect(screen.queryByText("Checking more folders…")).not.toBeInTheDocument()
    expect(screen.queryByText("More folders may be available.")).not.toBeInTheDocument()
    const more = screen.getByRole("button", { name: "Check more folders" })
    expect(ongoing.groups).toHaveBeenCalledTimes(3)
    await act(async () => fireEvent.click(more))
    expect(screen.queryByRole("button", { name: "Check more folders" })).not.toBeInTheDocument()
    expect(destination).toHaveValue(personal.id)
    expect(ongoing.groups.mock.calls.map(([, cursor]) => cursor)).toEqual([
      null,
      null,
      null,
      null,
    ])
    expect(screen.queryByRole("button", { name: "Retry folder check" })).not.toBeInTheDocument()
    expect(start).toBeEnabled()
    expect(ongoing.enable).not.toHaveBeenCalled()
  } finally {
    vi.useRealTimers()
  }
})

it.each([true, false])(
  "updates visible first-load counts after the foreground wait (index complete: %s)",
  async (complete) => {
    const { port, ongoing } = cloudProjectFixture()
    const group = projectGroup({ sessionCount: 30 })
    const { sourceKind, sourcePath } = group.projects[0]!
    const first = {
      groups: [group],
      sourceRoots: [{ sourceKind, path: sourcePath }],
      nextCursor: { environment: "native", cwd: group.path },
      partial: true,
      retrySamePage: true,
      indexedCountsComplete: true,
    }
    let finish!: (page: ProjectPage) => void
    ongoing.groups.mockResolvedValue(first)
    port.ongoing!.previewGroups = vi.fn(async () => first)
    port.ongoing!.indexedGroups = vi.fn(
      () => new Promise<ProjectPage>((resolve) => (finish = resolve)),
    )
    vi.useFakeTimers()
    try {
      render(
        <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
      )
      await act(() => vi.advanceTimersByTimeAsync(7_100))
      expect(screen.getByText("Checking sessions…")).toBeVisible()
      expect(
        screen.queryByRole("button", { name: "Check more folders" }),
      ).not.toBeInTheDocument()
      await act(async () => {
        finish({
          groups: complete ? [{ ...group, sessionCount: 75 }] : [],
          sourceRoots: [],
          nextCursor: null,
          partial: !complete,
          indexedCountsComplete: complete,
        })
      })
      expect(screen.queryByText("Checking sessions…")).not.toBeInTheDocument()
      expect(
        screen.getByText(complete ? "105 sessions" : "Session count unavailable"),
      ).toBeVisible()
      if (!complete)
        expect(screen.getByRole("button", { name: "Check more folders" })).toBeVisible()
      expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
      expect(ongoing.enable).not.toHaveBeenCalled()
    } finally {
      vi.useRealTimers()
    }
  },
)

it.each([
  { workspace: personal, changed: false },
  { workspace: team, changed: false },
  { workspace: personal, changed: true },
])(
  "starts during discovery only with verified folder bindings ($workspace.name, changed: $changed)",
  async ({ workspace, changed }) => {
    const { port, ongoing } = cloudProjectFixture()
    const group = projectGroup({ sessionCount: 7 })
    const project = group.projects[0]!
    const otherPath = "/Example/Website"
    const other = projectGroup({
      id: "website",
      label: "Website",
      path: otherPath,
      folderPaths: [otherPath],
      projects: [{ ...project, projectPath: otherPath }],
    })
    const listing = {
      groups: [group, other],
      sourceRoots: [{ sourceKind: project.sourceKind, path: project.sourcePath }],
      nextCursor: null,
      partial: true,
      retrySamePage: true,
    }
    const newPath = "/Example/New Worktree"
    const updated = {
      ...group,
      folderPaths: [...group.folderPaths, newPath],
      projects: [{ ...project, projectPath: newPath }, ...group.projects],
    }
    let finishBatch!: (page: typeof listing) => void
    port.ongoing!.previewGroups = vi.fn(async () => listing)
    port.workspaces = vi.fn(async () => [personal, team])
    ongoing.groups
      .mockResolvedValueOnce(listing)
      .mockResolvedValueOnce(listing)
      .mockImplementationOnce(() => new Promise((resolve) => (finishBatch = resolve)))
      .mockImplementation(() => new Promise(() => {}))
    vi.useFakeTimers()
    try {
      render(
        <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
      )
      await act(() => vi.advanceTimersByTimeAsync(7_100))
      expect(finishBatch).toBeTypeOf("function")
      expect(screen.getByText("Folder checks are taking longer than usual.")).toBeVisible()
      const destination = screen.getByRole("combobox", { name: /Sync destination for Studio/ })
      const start = screen.getByRole("button", { name: "Start syncing" })
      fireEvent.change(destination, { target: { value: workspace.id } })
      expect(start).toBeEnabled()
      if (changed) {
        await act(async () => finishBatch({ ...listing, groups: [updated, other] }))
        expect(screen.getByRole("button", { name: "Check more folders" })).toBeVisible()
        expect(start).toBeDisabled()
        fireEvent.click(start)
        expect(ongoing.enable).not.toHaveBeenCalled()
        fireEvent.change(destination, { target: { value: "" } })
        fireEvent.change(destination, { target: { value: workspace.id } })
        expect(start).toBeEnabled()
      }
      await act(async () => fireEvent.click(start))
      expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
        expect.objectContaining({
          destinationId: workspace.id,
          projectChoices: { [group.id]: true },
          projects: (changed ? updated : group).projects,
        }),
      )
      if (!changed) await act(async () => finishBatch(listing))
      expect(ongoing.enable).toHaveBeenCalledOnce()
    } finally {
      vi.useRealTimers()
    }
  },
)

it("suggests Teams for all verified pages when a later page pauses", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const githubOrganization = "example-org"
  const group = projectGroup({ githubOrganization })
  const nextGroup = (id: string, label: string) => {
    const path = `/Example/${label}`
    return projectGroup({
      id,
      label,
      path,
      folderPaths: [path],
      projects: [{ ...group.projects[0]!, projectPath: path }],
      githubOrganization,
    })
  }
  const second = nextGroup("second", "Second")
  const cached = nextGroup("cached", "Cached")
  const secondCursor = { environment: "native", cwd: second.path } as const
  const cachedCursor = { environment: "native", cwd: cached.path } as const
  const sourceRoots = [
    { sourceKind: "claude_jsonl" as const, path: group.projects[0]!.sourcePath },
  ]
  const firstPage = { groups: [group], sourceRoots, nextCursor: secondCursor, partial: false }
  const secondPage = { groups: [second], sourceRoots, nextCursor: cachedCursor, partial: false }
  const cachedPage = { groups: [cached], sourceRoots, nextCursor: null, partial: false }
  let workspaces: CloudWorkspace[] = [personal, team]
  port.workspaces = vi.fn(async () => workspaces)
  port.ongoing!.previewGroups = vi.fn(async () => firstPage)
  ongoing.groups
    .mockResolvedValueOnce(firstPage)
    .mockResolvedValueOnce(secondPage)
    .mockResolvedValue(cachedPage)
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  render(
    <CloudOnboarding
      session={session}
      analytics={false}
      onBack={vi.fn()}
      onComplete={vi.fn()}
    />,
  )

  const cachedDestination = { name: /Sync destination for Cached/ }
  expect(await screen.findByRole("combobox", cachedDestination)).toHaveValue("")

  workspaces = [personal, teamWithOrganization(githubOrganization)]
  ongoing.groups.mockResolvedValueOnce(firstPage).mockResolvedValue({
    ...secondPage,
    partial: true,
    retrySamePage: true,
  })
  await act(async () => session.loadProjects())
  await screen.findByRole("button", { name: "Check more folders" })
  expect(screen.getByRole("combobox", { name: /Sync destination for Studio/ })).toHaveValue(
    team.id,
  )
  expect(screen.getByRole("combobox", { name: /Sync destination for Second/ })).toHaveValue(
    team.id,
  )
  expect(screen.getByRole("combobox", cachedDestination)).toHaveValue("")
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it.each([
  { workspace: personal, choiceId: "studio" },
  { workspace: team, choiceId: "legacy-studio" },
])(
  "clears a Team suggestion after a saved opt-out from $workspace.name arrives",
  async ({ workspace, choiceId }) => {
    const fixture = cloudProjectFixture()
    const { ongoing, emitSync } = fixture
    const group = projectGroup({
      githubOrganization: "example-org",
      legacyOptOutId: "legacy-studio",
    })
    const session = renderTeamSuggestion(fixture, teamProjectPage(group))

    const destination = await screen.findByRole("combobox", {
      name: /Sync destination for Studio/,
    })
    const start = screen.getByRole("button", { name: "Start syncing" })
    await waitFor(() => expect(destination).toHaveValue(team.id))
    const displayed = session.getSnapshot()
    expect(start).toBeEnabled()
    act(() =>
      emitSync(
        ongoingStatus({
          destinationId: workspace.id,
          consentVersion: "desktop-project-sync-v1",
          projectChoices: { [choiceId]: false },
        }),
      ),
    )
    expect(destination).toHaveValue("")
    expect(start).toBeDisabled()
    await act(async () => session.startSync(displayed))
    expect(ongoing.enable).not.toHaveBeenCalled()
    expect(ongoing.setProject).not.toHaveBeenCalled()
  },
)

it("skips a later Team suggestion if its organization changes during a mixed save", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const studio = projectGroup()
  const { sourceKind, sourcePath } = studio.projects[0]!
  const path = "/Example/Docs"
  const docs = projectGroup({
    id: "docs",
    label: "Docs",
    path,
    folderPaths: [path],
    githubOrganization: "example-org",
    projects: [{ sourceKind, sourcePath, projectPath: path }],
  })
  const listing = {
    groups: [studio, docs],
    sourceRoots: [{ sourceKind, path: sourcePath }],
    nextCursor: null,
    partial: false,
  }
  port.ongoing!.previewGroups = vi.fn(async () => listing)
  const workspaces = vi.fn(async () => [personal, teamWithOrganization("example-org")])
  port.workspaces = workspaces
  ongoing.groups.mockResolvedValue(listing)
  let personalStatus = ongoingStatus()
  ongoing.status.mockImplementation(async () => personalStatus)
  let finishPersonal!: () => void
  ongoing.enable.mockImplementationOnce(
    (consent) =>
      new Promise((resolve) => {
        finishPersonal = () => {
          personalStatus = ongoingStatus({
            status: "ready",
            consentVersion: consent.version,
            selectedSources: consent.selectedSources,
            projects: consent.projects,
            projectChoices: consent.projectChoices,
          })
          resolve(personalStatus)
        }
      }),
  )
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  render(
    <CloudOnboarding
      session={session}
      analytics={false}
      onBack={vi.fn()}
      onComplete={vi.fn()}
    />,
  )

  const docsDestination = await screen.findByRole("combobox", {
    name: /Sync destination for Docs/,
  })
  await waitFor(() => expect(docsDestination).toHaveValue(team.id))
  await choosePersonalDestination()
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  await waitFor(() => expect(ongoing.enable).toHaveBeenCalledOnce())

  workspaces.mockResolvedValue([personal, teamWithOrganization("other-org", "43")])
  await act(async () => session.retryFolderScope())
  expect(docsDestination).toHaveValue("")
  await act(async () => finishPersonal())

  expect(screen.getByText(/Could not confirm folder sync for Example Team/)).toBeVisible()
  expect(screen.getByRole("combobox", { name: /Sync destination for Studio/ })).toHaveValue(
    personal.id,
  )
  expect(docsDestination).toHaveValue("")
  expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({ destinationId: personal.id, projects: studio.projects }),
  )
  expect(ongoing.setProject).not.toHaveBeenCalled()
})

it("keeps a saved Team folder and skips the next write when Personal status becomes unavailable", async () => {
  const { port, ongoing, emitSync } = cloudProjectFixture()
  const studio = projectGroup()
  const { sourceKind, sourcePath } = studio.projects[0]!
  const path = "/Example/Docs"
  const docs = projectGroup({
    id: "docs",
    label: "Docs",
    path,
    folderPaths: [path],
    projects: [{ sourceKind, sourcePath, projectPath: path }],
  })
  ongoing.groups.mockResolvedValue({
    groups: [studio, docs],
    sourceRoots: [{ sourceKind, path: sourcePath }],
    nextCursor: null,
    partial: false,
  })
  port.workspaces = vi.fn(async () => [personal, team])
  let teamStatus = ongoingStatus({
    status: "ready",
    destinationId: team.id,
    consentVersion: "desktop-project-sync-v1",
    policyRevision: "team-before",
  })
  ongoing.status.mockImplementation(async () => ongoingStatus({ teamStatuses: [teamStatus] }))
  let finishFirst!: () => void
  ongoing.setProject.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finishFirst = () => {
          teamStatus = {
            ...teamStatus,
            policyRevision: "studio-saved",
            projects: studio.projects,
            projectChoices: { studio: true },
          }
          resolve(teamStatus)
        }
      }),
  )
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  render(
    <CloudOnboarding
      session={session}
      analytics={false}
      onBack={vi.fn()}
      onComplete={vi.fn()}
    />,
  )

  const first = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  await waitFor(() => expect(first).toBeEnabled())
  const second = screen.getByRole("combobox", { name: /Sync destination for Docs/ })
  fireEvent.change(first, { target: { value: team.id } })
  fireEvent.change(second, { target: { value: team.id } })
  fireEvent.click(screen.getByRole("button", { name: "Start syncing" }))
  await waitFor(() =>
    expect(ongoing.setProject).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ groupId: studio.id, destinationId: team.id, selected: true }),
    ),
  )

  act(() => emitSync(ongoingStatus({ status: "storage_unavailable", storageKnown: false })))
  await act(async () => finishFirst())

  expect(screen.getByText(/Could not confirm folder sync for Example Team/)).toBeVisible()
  expect(session.getSnapshot().teamStatuses?.[team.id]?.projects).toEqual(studio.projects)
  expect(session.projectHasSavedPermission(studio.id, teamStatus)).toBe(true)
  expect(session.projectHasSavedPermission(docs.id, teamStatus)).toBe(false)
  expect(ongoing.setProject).toHaveBeenCalledOnce()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("keeps the folder proof when Settings re-adds a Team suggestion", async () => {
  const fixture = cloudProjectFixture()
  const { ongoing } = fixture
  const listing = teamProjectPage()
  const group = listing.groups[0]!
  const session = renderTeamSuggestion(fixture, listing)

  const destination = { name: /Sync destination for Studio/ }
  await waitFor(() => expect(screen.getByRole("combobox", destination)).toHaveValue(team.id))
  act(() => session.selectProject(group.id, true, team.id, true))
  expect(session.onboardingSelectionNeedsReview).toBe(false)
  expect(session.getSnapshot().projects?.suggestedProjectIds?.has(group.id)).toBe(false)

  const addedPath = "/Example/Another Worktree"
  ongoing.groups.mockResolvedValue({
    ...listing,
    groups: [
      {
        ...group,
        folderPaths: [...group.folderPaths, addedPath],
        projects: [...group.projects, { ...group.projects[0]!, projectPath: addedPath }],
      },
    ],
  })
  await act(async () => session.loadProjects())
  expect(screen.getByRole("combobox", destination)).toHaveValue("")
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it.each(["missing", "unsupported", "changed on recovery"] as const)(
  "checks the Team suggestion when a folder becomes %s",
  async (outcome) => {
    const fixture = cloudProjectFixture()
    const { ongoing } = fixture
    const listing = teamProjectPage()
    const group = listing.groups[0]!
    const session = renderTeamSuggestion(fixture, listing)

    const destination = { name: /Sync destination for Studio/ }
    await waitFor(() => expect(screen.getByRole("combobox", destination)).toHaveValue(team.id))

    ongoing.groups.mockResolvedValue({
      ...listing,
      groups: outcome === "missing" ? [] : [{ ...group, captureSupported: false }],
      sourceRoots: [],
    })
    await act(async () => session.loadProjects())
    expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()

    const changedGroup = {
      ...group,
      folderPaths: [...group.folderPaths, "/Example/New Worktree"],
    }
    ongoing.groups.mockResolvedValue({
      ...listing,
      groups: [outcome === "changed on recovery" ? changedGroup : group],
    })
    await act(async () => session.loadProjects())
    expect(screen.getByRole("combobox", destination)).toHaveValue(
      outcome === "changed on recovery" ? "" : team.id,
    )
    expect(ongoing.enable).not.toHaveBeenCalled()
  },
)

it.each([true, false])(
  "keeps folder verification from an empty continuation only when it can resume (%s)",
  async (retrySamePage) => {
    const fixture = cloudProjectFixture()
    const { ongoing } = fixture
    const workspace = teamWithOrganization("example-org")
    const listing = teamProjectPage()
    const group = listing.groups[0]!
    const paused = { ...listing, partial: true, retrySamePage: true }
    let workspaces: CloudWorkspace[] = [personal, team]
    const session = renderTeamSuggestion(fixture, listing, async () => workspaces)

    const destination = await screen.findByRole("combobox", {
      name: /Sync destination for Studio/,
    })
    await waitFor(() => expect(destination).toBeEnabled())
    expect(destination).toHaveValue("")

    workspaces = [personal, workspace]
    ongoing.groups.mockResolvedValue({ ...paused, groups: [] })
    await act(async () => session.loadProjects())
    await screen.findByRole("button", { name: "Check more folders" })
    expect(destination).toBeVisible()
    expect(destination).toHaveValue("")
    expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()

    ongoing.groups.mockResolvedValueOnce(paused).mockResolvedValue({
      ...paused,
      groups: [],
      retrySamePage,
    })
    await act(async () => session.loadProjects())
    expect(destination).toHaveValue(retrySamePage ? team.id : "")
    expect(session.getSnapshot().projects?.groups).toMatchObject([
      { id: group.id, captureSupported: retrySamePage },
    ])
    if (!retrySamePage)
      expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
    expect(ongoing.enable).not.toHaveBeenCalled()
  },
)

it.each([true, false])(
  "retains proof from a later cursor only when its empty reply can resume (%s)",
  async (retrySamePage) => {
    const { port, ongoing } = cloudProjectFixture()
    const group = projectGroup({ githubOrganization: "example-org" })
    const cursor = { environment: "native", cwd: group.path }
    const { sourceKind, sourcePath } = group.projects[0]!
    const first = {
      groups: [],
      sourceRoots: [{ sourceKind, path: sourcePath }],
      nextCursor: cursor,
      partial: false,
      policyGeneration: "1",
    }
    const second = {
      ...first,
      groups: [group],
      nextCursor: null,
      partial: true,
      retrySamePage: true,
    }
    port.workspaces = vi.fn(async () => [personal, teamWithOrganization("example-org")])
    port.ongoing!.previewGroups = vi.fn(async () => first)
    ongoing.groups
      .mockResolvedValueOnce(first)
      .mockResolvedValueOnce(second)
      .mockResolvedValue({ ...second, groups: [], retrySamePage, deferredDirs: ["Downloads"] })
    const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
    render(
      <CloudOnboarding
        session={session}
        analytics={false}
        onBack={vi.fn()}
        onComplete={vi.fn()}
      />,
    )

    await waitFor(() => {
      const calls = ongoing.groups.mock.calls.map(([, cursor]) => cursor)
      expect(calls.slice(0, 3)).toEqual([null, cursor, cursor])
      expect(calls.slice(1)).toEqual(calls.slice(1).map(() => cursor))
      expect(session.getSnapshot().projects?.paging).toBeUndefined()
      if (retrySamePage)
        expect(session.getSnapshot().projects).toMatchObject({
          folderContinuation: "resume",
          deferredDirs: ["Downloads"],
        })
    })
    const destination = screen.getByRole("combobox", { name: /Sync destination for Studio/ })
    expect(destination).toHaveValue(retrySamePage ? team.id : "")
    expect(session.getSnapshot().projects?.groups).toMatchObject([
      { id: group.id, captureSupported: retrySamePage },
    ])
    if (retrySamePage) {
      const callCount = ongoing.groups.mock.calls.length
      ongoing.groups.mockResolvedValue({ ...second, partial: false, retrySamePage: false })
      fireEvent.click(screen.getByRole("button", { name: "Check more folders" }))
      await waitFor(() => expect(ongoing.groups.mock.calls[callCount]?.[1]).toEqual(cursor))
      await waitFor(() => expect(session.getSnapshot().projects?.hasMore).toBe(false))
    }
    expect(ongoing.enable).not.toHaveBeenCalled()
  },
)

it.each(["unchanged", "relinked", "manual", "saved"] as const)(
  "restores only the same unsuperseded Team suggestion after a later page fails (%s)",
  async (outcome) => {
    const { port, ongoing, emitSync } = cloudProjectFixture()
    const studio = projectGroup({ githubOrganization: "example-org" })
    const docs = projectGroup({
      id: "docs",
      label: "Docs",
      githubOrganization: "example-org",
      path: "/Example/Docs",
      folderPaths: ["/Example/Docs"],
      projects: [{ ...studio.projects[0]!, projectPath: "/Example/Docs" }],
    })
    const { sourceKind, sourcePath } = studio.projects[0]!
    const listing = {
      groups: [studio],
      sourceRoots: [{ sourceKind, path: sourcePath }],
      nextCursor: null,
      partial: false,
      policyGeneration: "1",
    }
    const workspaces = vi.fn(async () => [personal, teamWithOrganization("example-org")])
    port.workspaces = workspaces
    port.ongoing!.previewGroups = vi.fn(async () => listing)
    ongoing.groups.mockResolvedValue(listing)
    const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
    render(
      <CloudOnboarding
        session={session}
        analytics={false}
        onBack={vi.fn()}
        onComplete={vi.fn()}
      />,
    )

    const studioDestination = { name: /Sync destination for Studio/ }
    const destination = await screen.findByRole("combobox", studioDestination)
    await waitFor(() => expect(destination).toHaveValue(team.id))
    if (outcome === "manual") fireEvent.change(destination, { target: { value: personal.id } })
    if (outcome === "saved")
      act(() =>
        emitSync(
          ongoingStatus({
            destinationId: team.id,
            consentVersion: "desktop-project-sync-v1",
            projectChoices: { studio: false },
          }),
        ),
      )
    if (outcome === "relinked")
      workspaces.mockResolvedValue([personal, teamWithOrganization("example-org", "43")])

    const nextCursor = { environment: "native", cwd: "/Example/Next" }
    ongoing.groups.mockImplementation(async (_binding, cursor) => {
      if (cursor) throw new Error("Temporary folder read failure")
      return { ...listing, groups: [studio, docs], nextCursor }
    })
    await act(async () => session.loadProjects(false, false))

    expect(session.getSnapshot().projects?.refreshError).toBeTruthy()
    expect(destination).toHaveValue(
      outcome === "unchanged" ? team.id : outcome === "manual" ? personal.id : "",
    )
    expect(screen.getByRole("combobox", { name: /Sync destination for Docs/ })).toHaveValue("")
    expect(session.getSnapshot().projects?.suggestedProjectIds?.has(studio.id)).toBe(
      outcome === "unchanged",
    )
    expect(ongoing.enable).not.toHaveBeenCalled()
  },
)

it.each(["unchanged", "changed", "opted out"] as const)(
  "checks the %s Team choice across a pause before the folder is verified",
  async (outcome) => {
    const fixture = cloudProjectFixture()
    const { ongoing } = fixture
    const listing = teamProjectPage()
    const group = listing.groups[0]!
    const firstPage = {
      ...listing,
      groups: [],
      nextCursor: { environment: "native", cwd: group.path },
    }
    const session = renderTeamSuggestion(fixture, listing)

    const destination = await screen.findByRole("combobox", {
      name: /Sync destination for Studio/,
    })
    await waitFor(() => expect(destination).toHaveValue(team.id))
    if (outcome === "opted out") fireEvent.change(destination, { target: { value: "" } })

    ongoing.groups.mockResolvedValue({ ...firstPage, partial: true, retrySamePage: true })
    await act(async () => session.loadProjects())
    const retry = await screen.findByRole("button", { name: "Check more folders" })
    expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()

    ongoing.groups.mockImplementation(async (_binding, cursor) =>
      cursor
        ? {
            ...listing,
            groups: [
              outcome === "changed"
                ? { ...group, folderPaths: [...group.folderPaths, "/Example/New Worktree"] }
                : group,
            ],
          }
        : firstPage,
    )
    fireEvent.click(retry)
    await waitFor(() => expect(retry).not.toBeInTheDocument())
    expect(destination).toHaveValue(outcome === "unchanged" ? team.id : "")
    expect(ongoing.enable).not.toHaveBeenCalled()
  },
)

it.each([
  "start syncing",
  "opt out",
  "folder changed",
  "organization changed",
  "identity relinked",
  "unchanged organization",
  "match becomes ambiguous",
] as const)(
  "suggests Team sync during a paused scan and respects a later %s",
  async (change) => {
    const fixture = cloudProjectFixture()
    const { ongoing } = fixture
    const workspace = teamWithOrganization("example-org")
    const teamPage = teamProjectPage()
    const group = teamPage.groups[0]!
    const local = projectGroup({
      id: "other",
      label: "Other",
      path: "/Example/Other",
      folderPaths: ["/Example/Other"],
      projects: [{ ...group.projects[0]!, projectPath: "/Example/Other" }],
      githubOrganization: "other-org",
    })
    const listing = { ...teamPage, groups: [group, local] }
    const paused = { ...listing, partial: true, retrySamePage: true }
    const workspaces = vi.fn(async (): Promise<CloudWorkspace[]> => [personal, workspace])
    renderTeamSuggestion(fixture, listing, workspaces, paused)

    const retry = await screen.findByRole("button", { name: "Check more folders" })
    const destination = screen.getByRole("combobox", { name: /Sync destination for Studio/ })
    const start = screen.getByRole("button", { name: "Start syncing" })
    expect(destination).toHaveValue(team.id)
    expect(screen.getByRole("combobox", { name: /Sync destination for Other/ })).toHaveValue("")
    expect(
      screen.getByRole("button", { name: "Example Team GitHub organization for Studio" }),
    ).toBeVisible()
    expect(screen.queryByRole("button", { name: /GitHub organization for Other/ })).toBeNull()
    expect(start).toBeEnabled()
    expect(start).toHaveAccessibleDescription(
      expect.stringContaining(
        "Teammates can read these sessions if your team's privacy settings allow it.",
      ),
    )
    expect(ongoing.enable).not.toHaveBeenCalled()

    if (change === "start syncing") {
      fireEvent.click(start)
      await waitFor(() =>
        expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
          expect.objectContaining({ destinationId: team.id, projects: group.projects }),
        ),
      )
      return
    }
    if (change === "opt out") fireEvent.change(destination, { target: { value: "" } })
    if (change === "identity relinked")
      workspaces.mockResolvedValue([personal, teamWithOrganization("example-org", "43")])
    if (change === "match becomes ambiguous")
      workspaces.mockResolvedValue([
        personal,
        workspace,
        { ...teamWithOrganization("example-org", "43"), id: "another-team" },
      ])
    ongoing.groups.mockResolvedValue({
      ...listing,
      groups: [
        change === "folder changed"
          ? {
              ...group,
              folderPaths: [...group.folderPaths, "/Example/Another Worktree"],
              projects: [
                ...group.projects,
                { ...group.projects[0]!, projectPath: "/Example/Another Worktree" },
              ],
            }
          : change === "organization changed"
            ? { ...group, githubOrganization: "other-org" }
            : group,
        local,
      ],
    })
    fireEvent.click(retry)
    await waitFor(() => expect(retry).not.toBeInTheDocument())
    expect(destination).toHaveValue(change === "unchanged organization" ? team.id : "")
    if (change === "unchanged organization") expect(start).toBeEnabled()
    else expect(start).toBeDisabled()
    if (change === "match becomes ambiguous")
      expect(
        screen.queryByRole("button", { name: /GitHub organization for Studio/ }),
      ).toBeNull()
    expect(ongoing.enable).not.toHaveBeenCalled()
  },
)

it.each([
  { action: "start", workspace: personal },
  { action: "start", workspace: team },
  { action: "retry", workspace: personal },
])(
  "keeps verified folders usable when the native scan pauses ($action, $workspace.name)",
  async ({ action, workspace }) => {
    const { port, ongoing } = cloudProjectFixture()
    const group = projectGroup({ sessionCount: 7 })
    const unchecked = projectGroup({ id: "unchecked", captureSupported: false })
    const { sourceKind, sourcePath } = group.projects[0]!
    const listing = {
      groups: [group, unchecked],
      sourceRoots: [{ sourceKind, path: sourcePath }],
      nextCursor: null,
      partial: false,
    }
    const paused = { ...listing, partial: true, retrySamePage: true }
    let recovered = false
    port.ongoing!.previewGroups = vi.fn(async () => listing)
    port.workspaces = vi.fn(async () => [personal, team])
    ongoing.groups.mockImplementation(async () => (recovered ? listing : paused))
    render(
      <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
    )

    const retry = await screen.findByRole("button", { name: "Check more folders" })
    expect(retry).toHaveClass("text-onboarding-muted", "underline")
    expect(screen.getByText("1 found")).toBeVisible()
    expect(screen.queryByText("More folders may be available.")).not.toBeInTheDocument()
    expect(screen.queryByText("Checking more folders…")).not.toBeInTheDocument()
    expect(screen.getByText("7 sessions")).toBeVisible()
    expect(screen.queryByText(/Calculating count/)).not.toBeInTheDocument()
    const destination = screen.getByRole("combobox", { name: /Sync destination for Studio/ })
    expect(destination).toBeEnabled()
    fireEvent.change(destination, { target: { value: workspace.id } })
    const start = screen.getByRole("button", { name: "Start syncing" })
    expect(start).toBeEnabled()
    expect(ongoing.enable).not.toHaveBeenCalled()
    if (action === "start") {
      fireEvent.click(start)
      await waitFor(() =>
        expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
          expect.objectContaining({
            destinationId: workspace.id,
            projectChoices: { [group.id]: true },
            projects: group.projects,
          }),
        ),
      )
    } else {
      recovered = true
      fireEvent.click(retry)
      await waitFor(() => expect(retry).not.toBeInTheDocument())
      expect(destination).toHaveValue(workspace.id)
      expect(start).toBeEnabled()
      expect(ongoing.enable).not.toHaveBeenCalled()
    }
  },
)

async function prepareFolderRecheck(
  saved?: (studio: ReturnType<typeof projectGroup>) => CloudOngoingStatus,
) {
  const { port, ongoing } = cloudProjectFixture()
  const studio = projectGroup({ canOpen: true })
  const archive = projectGroup({
    id: "archive",
    path: "/Example/Archive",
    label: "Archive",
    folderPaths: ["/Example/Archive"],
    projects: [{ ...studio.projects[0]!, projectPath: "/Example/Archive" }],
  })
  const listing = {
    groups: [studio, archive],
    sourceRoots: [
      { sourceKind: studio.projects[0]!.sourceKind, path: studio.projects[0]!.sourcePath },
    ],
    nextCursor: null,
    partial: false,
  }
  const paused = { ...listing, partial: true, retrySamePage: true }
  const incomplete = { ...paused, groups: [archive] }
  let finish!: (page: typeof listing) => void
  const delayedListing = new Promise<typeof listing>((resolve) => (finish = resolve))
  port.ongoing!.previewGroups = vi.fn(async () => listing)
  const openProjectFolder = vi.fn(async () => {})
  port.ongoing!.openProjectFolder = openProjectFolder
  port.workspaces = vi.fn(async () => [personal, team])
  if (saved) ongoing.status.mockResolvedValue(saved(studio))
  ongoing.groups.mockResolvedValue(paused)
  const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
  render(
    <CloudOnboarding
      session={session}
      analytics={false}
      onBack={vi.fn()}
      onComplete={vi.fn()}
    />,
  )

  const retry = await screen.findByRole("button", { name: "Check more folders" })
  const openStudio = { name: /Show in .* – \/Example\/Studio/ }
  const openAction = screen.getByRole("button", openStudio)
  expect(openAction).toBeEnabled()
  const destination = screen.getByRole("combobox", { name: /Sync destination for Studio/ })
  const archiveDestination = screen.getByRole("combobox", {
    name: /Sync destination for Archive/,
  })
  const start = screen.getByRole("button", { name: "Start syncing" })

  fireEvent.change(archiveDestination, { target: { value: personal.id } })
  async function recheck(focused = destination, initialTarget: string = personal.id) {
    fireEvent.change(destination, { target: { value: initialTarget } })
    ongoing.groups.mockResolvedValueOnce(incomplete).mockReturnValue(delayedListing)
    focused.focus()
    fireEvent.click(retry, { detail: 1 })

    expect(await screen.findByText("Checking folder details…")).toBeVisible()
    expect(screen.queryByRole("button", openStudio)).toBeNull()
    expect(destination).toBeEnabled()
    expect(destination).toHaveValue(initialTarget)
    expect(archiveDestination).toBeEnabled()
    expect(start).toBeDisabled()
  }

  async function finishRecheck(page = listing) {
    await act(async () => finish(page))
    await waitFor(() =>
      expect(screen.queryByText("Checking folder details…")).not.toBeInTheDocument(),
    )
    expect(ongoing.enable).not.toHaveBeenCalled()
  }

  return {
    archive,
    archiveDestination,
    destination,
    finishRecheck,
    listing,
    ongoing,
    openAction,
    openProjectFolder,
    openStudio,
    paused,
    port,
    recheck,
    session,
    start,
    studio,
  }
}

it("moves focus to the editable destination when a recheck removes the folder action", async () => {
  const {
    destination,
    finishRecheck,
    openAction,
    openProjectFolder,
    openStudio,
    recheck,
    start,
    studio,
  } = await prepareFolderRecheck()
  await recheck(openAction)
  expect(destination).toHaveFocus()
  fireEvent.change(destination, { target: { value: team.id } })
  expect(destination).toHaveValue(team.id)
  expect(start).toBeDisabled()

  await finishRecheck()
  expect(destination).toBeEnabled()
  expect(destination).toHaveFocus()
  expect(destination).toHaveValue(team.id)
  fireEvent.click(screen.getByRole("button", openStudio))
  expect(openProjectFolder).toHaveBeenCalledWith(expect.anything(), studio.id)
  expect(start).toBeEnabled()
})

it("keeps focus on another row and allows opting out before a recheck finishes", async () => {
  const { archiveDestination, destination, finishRecheck, recheck, start } =
    await prepareFolderRecheck()
  await recheck(archiveDestination)
  expect(archiveDestination).toHaveFocus()
  destination.focus()
  fireEvent.change(destination, { target: { value: "" } })
  expect(destination).toHaveValue("")
  expect(start).toBeEnabled()

  await finishRecheck()
  expect(destination).toHaveFocus()
  expect(destination).toHaveValue("")
  expect(start).toBeEnabled()
})

it.each([
  ["complete read", false],
  ["partial read", true],
] as const)("requires a new destination after a %s adds a worktree", async (_, partial) => {
  const { archive, destination, finishRecheck, listing, paused, recheck, start, studio } =
    await prepareFolderRecheck()
  await recheck()
  fireEvent.change(destination, { target: { value: team.id } })
  const newWorktree = "/Example/New Worktree"
  const expanded = {
    ...studio,
    folderPaths: [...studio.folderPaths, newWorktree],
    projects: [...studio.projects, { ...studio.projects[0]!, projectPath: newWorktree }],
  }
  await finishRecheck({ ...(partial ? paused : listing), groups: [expanded, archive] })

  expect(destination).toBeEnabled()
  expect(destination).toHaveFocus()
  expect(destination).toHaveValue("")
  expect(screen.getByText("Folder changed. Choose a destination again.")).toBeVisible()
  fireEvent.change(destination, { target: { value: team.id } })
  expect(destination).toHaveValue(team.id)
  expect(screen.queryByText("Folder changed. Choose a destination again.")).toBeNull()
  expect(start).toBeEnabled()
})

it.each([
  ["moves focus to another destination", false],
  ["keeps focus on the active footer button", true],
] as const)("leaves a missing row visible and %s", async (_, focusFooter) => {
  const {
    archive,
    archiveDestination,
    destination,
    finishRecheck,
    listing,
    openStudio,
    recheck,
    start,
  } = await prepareFolderRecheck()
  await recheck()
  expect(destination).toHaveFocus()
  const footer = screen.getByRole("button", { name: "Continue locally" })
  if (focusFooter) footer.focus()
  await finishRecheck({ ...listing, groups: [archive] })

  expect(focusFooter ? footer : archiveDestination).toHaveFocus()

  expect(screen.getByText("Folder unavailable for sync")).toBeVisible()
  expect(screen.getByText("1 found", { exact: true })).toBeVisible()
  expect(screen.queryByText("Checking sessions…")).toBeNull()
  expect(screen.queryByText("Could not check uploads for some folders.")).toBeNull()
  expect(destination).not.toBeInTheDocument()
  expect(screen.queryByRole("button", openStudio)).toBeNull()
  expect(start).toBeEnabled()
})

it("restores focus to the destination when the recheck replaces the session count", async () => {
  const { destination, finishRecheck, recheck } = await prepareFolderRecheck()
  const row = destination.closest<HTMLElement>("[data-cloud-folder]")!
  const sessions = within(row).getByText("12 sessions").closest<HTMLElement>("[tabindex]")!
  await recheck(sessions)

  expect(sessions).not.toBeInTheDocument()
  expect(destination).toHaveFocus()
  await finishRecheck()
})

it("moves focus to another destination when the completed recheck removes worktree details", async () => {
  const { archive, archiveDestination, destination, finishRecheck, listing, recheck } =
    await prepareFolderRecheck()
  await recheck()
  const row = destination.closest<HTMLElement>("[data-cloud-folder]")!
  const worktrees = within(row).getByText("1 worktree")
  worktrees.focus()
  expect(worktrees).toHaveFocus()
  await finishRecheck({ ...listing, groups: [archive] })

  expect(worktrees).not.toBeInTheDocument()
  expect(archiveDestination).toHaveFocus()
})

it("drops the old row when a complete read regroups one of its folder paths", async () => {
  const { archive, destination, finishRecheck, listing, recheck, studio } =
    await prepareFolderRecheck()
  await recheck()
  const repositoryPath = "/Example/Studio Repository"
  const regrouped = {
    ...studio,
    id: "studio-repository",
    label: "Studio repository",
    repositoryWide: true,
    path: repositoryPath,
    folderPaths: [repositoryPath, studio.path],
  }
  await finishRecheck({ ...listing, groups: [archive, regrouped] })

  expect(
    screen.getByRole("combobox", { name: /Sync destination for Studio repository/ }),
  ).toHaveValue("")
  expect(destination).not.toBeInTheDocument()
  expect(screen.queryByText("Folder unavailable for sync")).toBeNull()
  expect(screen.getByText("2 found", { exact: true })).toBeVisible()
})

it("replaces the missing row when its path returns under a new group", async () => {
  const {
    archive,
    destination,
    finishRecheck,
    listing,
    ongoing,
    paused,
    recheck,
    session,
    studio,
  } = await prepareFolderRecheck()
  await recheck()
  await finishRecheck({ ...listing, groups: [archive] })
  expect(screen.getByText("Folder unavailable for sync")).toBeVisible()

  const regrouped = {
    ...studio,
    id: "studio-repository",
    label: "Studio repository",
    repositoryWide: true,
  }
  ongoing.groups.mockResolvedValue({ ...paused, groups: [archive, regrouped] })
  await act(async () => session.loadProjects())
  const replacement = await screen.findByRole("combobox", {
    name: /Sync destination for Studio repository/,
  })
  expect(replacement).toBeEnabled()
  expect(replacement).toHaveValue("")
  expect(destination).not.toBeInTheDocument()
  expect(screen.queryByText("Folder unavailable for sync")).toBeNull()
  expect(screen.getByText("2 found", { exact: true })).toBeVisible()
})

it("lets a missing folder stage a choice when it returns without proof during paging", async () => {
  const { archive, finishRecheck, listing, ongoing, recheck, session, start, studio } =
    await prepareFolderRecheck()
  await recheck()
  await finishRecheck({ ...listing, groups: [archive] })
  expect(screen.getByText("Folder unavailable for sync")).toBeVisible()

  ongoing.groups.mockResolvedValue({
    ...listing,
    groups: [archive, { ...studio, projects: [] }],
    partial: true,
  })
  await act(async () => session.loadProjects())
  const picker = await screen.findByRole("combobox", { name: /Sync destination for Studio/ })
  expect(screen.getByText("Folder details need refresh")).toBeVisible()
  fireEvent.change(picker, { target: { value: team.id } })
  expect(picker).toHaveValue(team.id)
  expect(start).toBeDisabled()
  expect(ongoing.enable).not.toHaveBeenCalled()

  ongoing.groups.mockResolvedValue(listing)
  await act(async () => session.loadProjects())
  expect(picker).toHaveValue("")
  expect(screen.getByText("Folder changed. Choose a destination again.")).toBeVisible()
})

it("keeps the saved exact destination when the path is discovered in a new repository group", async () => {
  const { archive, destination, listing, ongoing, session, studio } =
    await prepareFolderRecheck((folder) =>
      ongoingStatus({
        status: "ready",
        consentVersion: "desktop-project-sync-v1",
        projects: folder.projects,
        exactProjects: folder.projects,
        projectChoices: { [folder.id]: true },
      }),
    )
  expect(destination).toHaveValue(personal.id)
  const regrouped = {
    ...studio,
    id: "studio-repository",
    label: "Studio repository",
    repositoryWide: true,
  }
  ongoing.groups.mockResolvedValue({ ...listing, groups: [archive, regrouped] })
  await act(async () => session.loadProjects())

  expect(destination).toHaveValue(personal.id)
  expect(within(destination).getByRole("option", { name: "Don't sync" })).toBeDisabled()
  expect(
    screen.getByRole("combobox", { name: /Sync destination for Studio repository/ }),
  ).toHaveValue("")
  const context = session.getSnapshot()
  const retired = context.projects!.groups.find(({ id }) => id === studio.id)!
  expect(retired.discoveryMissing).toBe(true)
  expect(await session.checkSettingsFolder(context, retired, personal.id)).toBeUndefined()
  expect(ongoing.enable).not.toHaveBeenCalled()
  expect(ongoing.setProject).not.toHaveBeenCalled()
})

it("holds a pending choice across a partial result with no more pages", async () => {
  const { archive, destination, finishRecheck, listing, ongoing, openStudio, recheck, start } =
    await prepareFolderRecheck()
  await recheck()
  fireEvent.change(destination, { target: { value: team.id } })
  await finishRecheck({ ...listing, groups: [archive], partial: true })

  expect(destination).toHaveValue(team.id)
  expect(start).toBeDisabled()
  expect(screen.getByText("Folder details need refresh")).toBeVisible()
  expect(screen.getByText(/Selected folders need another check/)).toBeVisible()
  expect(screen.queryByRole("button", openStudio)).toBeNull()
  ongoing.groups.mockResolvedValue(listing)
  fireEvent.click(await screen.findByRole("button", { name: "Retry folder check" }))
  await waitFor(() => expect(start).toBeEnabled())
  expect(destination).toHaveValue(team.id)
  expect(screen.getByRole("button", openStudio)).toBeEnabled()
})

it("lets a pending folder switch away from an unavailable workspace", async () => {
  const { destination, finishRecheck, port, recheck, start } = await prepareFolderRecheck()
  vi.mocked(port.workspaces!).mockResolvedValue([personal])
  await recheck(destination, team.id)
  expect(screen.getByRole("option", { name: "Selected workspace unavailable" })).toBeDisabled()
  expect(screen.getByText(/A selected workspace can’t receive uploads/)).toBeVisible()
  fireEvent.change(destination, { target: { value: personal.id } })
  expect(destination).toHaveValue(personal.id)
  expect(start).toBeDisabled()

  await finishRecheck()
  expect(destination).toHaveValue(personal.id)
  expect(start).toBeEnabled()
})

it("starts verified Team folders while an unselected folder still needs refresh", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const studio = projectGroup()
  const siblingFolder = (id: string, label: string) => {
    const path = `/Example/${label}`
    return projectGroup({
      id,
      label,
      path,
      folderPaths: [path],
      projects: [{ ...studio.projects[0]!, projectPath: path }],
    })
  }
  const website = siblingFolder("website", "Website")
  const archive = siblingFolder("archive", "Archive")
  const listing = {
    groups: [studio, website, archive],
    sourceRoots: [
      { sourceKind: studio.projects[0]!.sourceKind, path: studio.projects[0]!.sourcePath },
    ],
    nextCursor: null,
    partial: true,
    retrySamePage: true,
  }
  port.ongoing!.previewGroups = vi.fn(async () => listing)
  port.workspaces = vi.fn(async () => [personal, team])
  ongoing.groups.mockResolvedValue(listing)
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const retry = await screen.findByRole("button", { name: "Check more folders" })
  for (const label of ["Studio", "Website"]) {
    fireEvent.change(
      screen.getByRole("combobox", { name: new RegExp(`Sync destination for ${label}`) }),
      { target: { value: team.id } },
    )
  }
  ongoing.groups.mockResolvedValue({ ...listing, groups: [studio, website] })
  fireEvent.click(retry)
  expect(await screen.findByText("Folder details need refresh")).toBeVisible()
  expect(screen.getByRole("combobox", { name: /Sync destination for Archive/ })).toHaveValue("")
  expect(screen.getByText("2 folders selected")).toBeVisible()
  expect(screen.queryByText(/Selected folders need another check/)).toBeNull()
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(start).toBeEnabled()
  fireEvent.click(start)
  await waitFor(() =>
    expect(ongoing.enable).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({
        destinationId: team.id,
        projectChoices: { studio: true, website: true },
        projects: expect.arrayContaining([...studio.projects, ...website.projects]),
      }),
    ),
  )
  expect(ongoing.enable.mock.calls[0]?.[0].projects).toHaveLength(
    studio.projects.length + website.projects.length,
  )
})

it("explains when the selected Team needs its saved folders confirmed", async () => {
  const { port, ongoing } = cloudProjectFixture()
  port.workspaces = vi.fn(async () => [personal, team])
  ongoing.status.mockResolvedValue(
    ongoingStatus({
      teamStatuses: [
        ongoingStatus({
          status: "ready",
          destinationId: team.id,
          consentVersion: "desktop-project-sync-v1",
          folderConfirmationRequired: true,
          savedFolders: [{ groupId: "existing", path: "/Example/Existing" }],
        }),
      ],
    }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const destination = await choosePersonalDestination()
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(start).toBeEnabled()
  fireEvent.change(destination, { target: { value: team.id } })
  expect(screen.getByText(/Review saved folders for the selected Team/)).toBeVisible()
  expect(start).toBeDisabled()
  fireEvent.change(destination, { target: { value: personal.id } })
  expect(start).toBeEnabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("explains an unreadable saved upload status and retries before starting", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.status.mockResolvedValue(
    ongoingStatus({ storageKnown: false, status: "route_denied" }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const destination = await choosePersonalDestination()
  expect(screen.getByText("Couldn’t check saved uploads.")).toBeVisible()
  const start = screen.getByRole("button", { name: "Start syncing" })
  expect(start).toBeDisabled()
  ongoing.status.mockResolvedValue(ongoingStatus())
  fireEvent.click(screen.getByRole("button", { name: "Retry folder check" }))
  await waitFor(() => expect(start).toBeEnabled())
  expect(destination).toHaveValue(personal.id)
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("shows a complete empty result only after its pending discovery finishes", async () => {
  const { port, ongoing } = cloudProjectFixture()
  let finish!: (page: Awaited<ReturnType<typeof ongoing.groups>>) => void
  ongoing.groups.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finish = resolve
      }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  const message = await screen.findByText("Checking folders…")
  expect(message).toBeVisible()
  expect(message.closest('[role="status"]')).not.toBeNull()
  expect(screen.getAllByText(/checking folders/i)).toEqual([message])
  expect(document.querySelector("#cloud-folder-status")).toHaveTextContent(/^0 found$/)
  expect(screen.queryByText(/No project folders found/)).not.toBeInTheDocument()
  await waitFor(() => expect(ongoing.groups).toHaveBeenCalledOnce())
  await act(async () =>
    finish({
      groups: [],
      sourceRoots: [],
      nextCursor: null,
      partial: false,
    }),
  )
  expect(
    await screen.findByText("No selectable folders found in your available sessions."),
  ).toBeVisible()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("retries a transient folder read without flashing an error or an empty list", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups.mockRejectedValueOnce(new Error("Synthetic discovery failure"))
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  await screen.findByText("Checking folders…")
  expect(screen.queryByText(/could not check your session folders/i)).not.toBeInTheDocument()
  expect(screen.queryByText(/No project folders found/)).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Refresh folders" })).not.toBeInTheDocument()
  expect(
    await screen.findByRole("combobox", { name: /Sync destination for Studio/ }),
  ).toHaveValue("")
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(ongoing.groups).toHaveBeenCalledTimes(2)
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("reloads account setup before retrying discovery after a setup failure", async () => {
  const { port, ongoing, emit } = cloudProjectFixture()
  const healthy = await port.read()
  let finish!: (page: Awaited<ReturnType<typeof ongoing.groups>>) => void
  ongoing.groups.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finish = resolve
      }),
  )
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  await waitFor(() => expect(ongoing.groups).toHaveBeenCalledOnce())
  vi.mocked(port.read).mockResolvedValue(healthy)
  act(() => emit({ setupError: "Synthetic setup failure" }))
  expect(screen.queryByText("Synthetic setup failure")).not.toBeInTheDocument()
  expect(screen.queryByRole("button", { name: "Refresh folders" })).not.toBeInTheDocument()
  expect(ongoing.groups).toHaveBeenCalledOnce()
  await act(async () =>
    finish({
      groups: [],
      sourceRoots: [],
      nextCursor: null,
      partial: false,
    }),
  )
  expect(
    await screen.findByRole("combobox", { name: /Sync destination for Studio/ }),
  ).toHaveValue("")
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(screen.queryByText(/No project folders found/)).not.toBeInTheDocument()
  expect(ongoing.groups).toHaveBeenCalledTimes(2)
  expect(ongoing.enable).not.toHaveBeenCalled()
})

it("explains unqualified folders after a complete check without offering another read", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.groups.mockResolvedValue({
    groups: [projectGroup({ captureSupported: false, projects: [] })],
    sourceRoots: [],
    nextCursor: null,
    partial: false,
  })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )
  expect(await screen.findByText("Could not check uploads for some folders.")).toBeVisible()
  expect(screen.getAllByText("Could not check uploads for some folders.")).toHaveLength(1)
  expect(screen.queryByRole("button", { name: "Refresh folders" })).not.toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Start syncing" })).toBeDisabled()
  expect(document.querySelector("footer")?.querySelectorAll("p")).toHaveLength(0)
})

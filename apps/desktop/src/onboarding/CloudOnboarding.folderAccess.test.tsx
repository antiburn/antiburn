import { act, fireEvent, render, screen } from "@testing-library/react"
import { expect, it, vi } from "vitest"
import type { CloudOngoingPort } from "../lib/cloud"
import { CloudOnboarding } from "./CloudOnboarding"
import { CloudSession } from "./CloudSession"
import { cloudProjectFixture, projectGroup } from "./__tests__/cloudProjectFixtures"

const emptyPage = { groups: [], sourceRoots: [], nextCursor: null, partial: false }

it("offers folder access only after discovery finds a protected session folder", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const request = vi.fn<NonNullable<CloudOngoingPort["folderAccess"]>["request"]>()
  ongoing.folderAccess = { request, openSettings: vi.fn() }
  ongoing.groups.mockResolvedValue(emptyPage)
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )

  await screen.findByText("No selectable folders found in your available sessions.")
  expect(screen.queryByRole("region", { name: "More folders need access" })).toBeNull()
  expect(request).not.toHaveBeenCalled()
})

it.each(["Documents", "Desktop", "Downloads"])(
  "asks once for %s and checks again without granting sync",
  async (dir) => {
    const { port, ongoing } = cloudProjectFixture()
    const group = projectGroup({ label: "Recovered project" })
    const { sourceKind, sourcePath } = group.projects[0]!
    const request = vi.fn<NonNullable<CloudOngoingPort["folderAccess"]>["request"]>(
      async () => ({ outcome: "granted", elapsedMs: 10 }),
    )
    ongoing.folderAccess = { request, openSettings: vi.fn() }
    ongoing.groups
      .mockResolvedValueOnce({ ...emptyPage, deferredDirs: [dir] })
      .mockResolvedValue({
        ...emptyPage,
        groups: [group],
        sourceRoots: [{ sourceKind, path: sourcePath }],
      })
    render(
      <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
    )

    const allow = await screen.findByRole("button", { name: `Allow ${dir} access` })
    expect(request).not.toHaveBeenCalled()
    expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
    fireEvent.click(allow)
    expect(await screen.findByText("Recovered project")).toBeVisible()
    expect(screen.queryByRole("region", { name: "More folders need access" })).toBeNull()
    expect(request).toHaveBeenCalledExactlyOnceWith(dir)
    expect(ongoing.enable).not.toHaveBeenCalled()
  },
)

it("keeps separate recovery actions when macOS remembers a denial", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const request = vi.fn<NonNullable<CloudOngoingPort["folderAccess"]>["request"]>(async () => ({
    outcome: "recorded-denial",
    elapsedMs: 1,
  }))
  const openSettings = vi.fn(async () => {})
  ongoing.folderAccess = { request, openSettings }
  ongoing.groups.mockResolvedValue({ ...emptyPage, deferredDirs: ["Documents", "Desktop"] })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )

  fireEvent.click(await screen.findByRole("button", { name: "Allow Documents access" }))
  expect(
    await screen.findByRole("button", { name: "Check Documents access again" }),
  ).toBeVisible()
  expect(screen.getByRole("button", { name: "Allow Desktop access" })).toBeVisible()
  fireEvent.click(screen.getByRole("button", { name: "Open System Settings" }))
  expect(openSettings).toHaveBeenCalledOnce()
  expect(request).toHaveBeenCalledExactlyOnceWith("Documents")
})

it("keeps another location's recovery action after a grant refresh", async () => {
  const { port, ongoing } = cloudProjectFixture()
  const request = vi.fn<NonNullable<CloudOngoingPort["folderAccess"]>["request"]>(
    async (dir) => ({
      outcome: dir === "Documents" ? "recorded-denial" : "granted",
      elapsedMs: 1,
    }),
  )
  ongoing.folderAccess = { request, openSettings: vi.fn() }
  ongoing.groups.mockResolvedValue({ ...emptyPage, deferredDirs: ["Documents", "Desktop"] })
  render(
    <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
  )

  fireEvent.click(await screen.findByRole("button", { name: "Allow Documents access" }))
  await screen.findByRole("button", { name: "Check Documents access again" })
  ongoing.groups.mockResolvedValue({ ...emptyPage, deferredDirs: ["Documents"] })
  fireEvent.click(screen.getByRole("button", { name: "Allow Desktop access" }))
  await act(async () => {})
  expect(screen.getByRole("button", { name: "Check Documents access again" })).toBeVisible()
  expect(screen.queryByText("Desktop", { exact: true })).toBeNull()
})

it.each([true, false])(
  "rechecks folders after a grant change when visible (%s)",
  async (visible) => {
    const { port, ongoing } = cloudProjectFixture()
    let grantsChanged!: () => void
    const request = vi.fn()
    ongoing.folderAccess = {
      request,
      openSettings: vi.fn(),
      watchGrants: async (listener) => {
        grantsChanged = listener
        return vi.fn<() => void>()
      },
    }
    ongoing.groups.mockResolvedValue(emptyPage)
    const session = new CloudSession(port, { analytics: false, projectMode: "onboarding" })
    const view = (show: boolean) => (
      <CloudOnboarding
        session={session}
        visible={show}
        analytics={false}
        onBack={vi.fn()}
        onComplete={vi.fn()}
      />
    )
    const page = render(view(true))
    await screen.findByText("No selectable folders found in your available sessions.")
    if (!visible) page.rerender(view(false))
    ongoing.groups.mockResolvedValue({ ...emptyPage, deferredDirs: ["Downloads"] })
    await act(async () => grantsChanged())
    if (!visible) {
      expect(ongoing.groups).toHaveBeenCalledOnce()
      page.rerender(view(true))
    }
    expect(await screen.findByRole("button", { name: "Allow Downloads access" })).toBeVisible()
    expect(request).not.toHaveBeenCalled()
  },
)

it("replaces the native onboarding shimmer while the first page is still pending", async () => {
  const { port, ongoing } = cloudProjectFixture()
  ongoing.previewGroups = vi.fn(async () => emptyPage)
  ongoing.groups.mockImplementation(() => new Promise(() => {}))
  vi.useFakeTimers()
  try {
    await act(async () => {
      render(
        <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
      )
    })
    expect(screen.getByText("Checking folders…")).toBeVisible()
    await act(() => vi.advanceTimersByTimeAsync(7_000))
    expect(screen.queryByText("Checking folders…")).toBeNull()
    expect(screen.getByText("Folder checks are taking longer than usual.")).toBeVisible()
    expect(screen.getByRole("button", { name: "Continue locally" })).toBeEnabled()
    expect(ongoing.groups).toHaveBeenCalledOnce()
  } finally {
    vi.useRealTimers()
  }
})

it("does not dispatch a retry that crosses the native onboarding foreground limit", async () => {
  const { port, ongoing } = cloudProjectFixture()
  let failPage!: (error: Error) => void
  ongoing.previewGroups = vi.fn(async () => emptyPage)
  ongoing.groups.mockImplementation(
    () =>
      new Promise((_, reject) => {
        failPage = reject
      }),
  )
  vi.useFakeTimers()
  try {
    await act(async () => {
      render(
        <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
      )
    })
    await act(() => vi.advanceTimersByTimeAsync(6_950))
    await act(async () => failPage(new Error("Temporary folder error")))
    await act(() => vi.advanceTimersByTimeAsync(200))
    expect(screen.getByRole("button", { name: "Retry folder check" })).toBeVisible()
    expect(ongoing.groups).toHaveBeenCalledOnce()
  } finally {
    vi.useRealTimers()
  }
})

it("does not reopen an invalidated page after the foreground limit", async () => {
  const { port, ongoing } = cloudProjectFixture()
  let finishPage!: (page: Awaited<ReturnType<CloudOngoingPort["groups"]>>) => void
  ongoing.previewGroups = vi.fn(async () => emptyPage)
  ongoing.groups.mockImplementation(
    () =>
      new Promise((resolve) => {
        finishPage = resolve
      }),
  )
  vi.useFakeTimers()
  try {
    await act(async () => {
      render(
        <CloudOnboarding port={port} analytics={false} onBack={vi.fn()} onComplete={vi.fn()} />,
      )
    })
    await act(() => vi.advanceTimersByTimeAsync(7_100))
    await act(async () => finishPage({ ...emptyPage, policyGeneration: null }))
    expect(screen.getByRole("button", { name: "Retry folder check" })).toBeVisible()
    expect(ongoing.groups).toHaveBeenCalledOnce()
  } finally {
    vi.useRealTimers()
  }
})

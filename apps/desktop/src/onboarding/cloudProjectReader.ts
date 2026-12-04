import type {
  CloudDestinationBinding,
  CloudPort,
  CloudProjectCursor,
  CloudProjectGroup,
  CloudWorkspace,
} from "../lib/cloud"
import { traceEvent } from "../lib/perfTrace"
import type { ProjectPublishState } from "./cloudProjectDraft"
import {
  mergeProjectPage,
  nextProjectCursor,
  startProjectScan,
  projectPagesByPort,
  type ProjectPages,
} from "./cloudProjectPages"
import {
  cloudCaptureUnsupported,
  cloudFoldersLoading,
  readCloudProjectScope,
  type ProjectScopeObserver,
} from "./cloudProjectScope"
import {
  cloudReadNeedsVerifiedScope,
  cloudReadScopeMessage,
  retryCloudRead,
} from "./cloudReadRetry"
import {
  cloudProjectSourceKey,
  cloudUploadStatusUnknown,
  projectBinding,
  projectViewGroups,
  type CloudViewSnapshot,
} from "./cloudSessionState"

const folderForegroundTimeout = 7_000
const folderReadTimeout = 30_000
const folderListingTimeout = 120_000
const nativeContinuationLimit = 4
const indexedPageAttemptLimit = 32
const folderReadError = "Could not check session folders."
const scopeReadError = "Could not check Cloud setup or workspaces."

function waitForRequest<T>(request: Promise<T>, signal: AbortSignal): Promise<T> {
  return new Promise((resolve, reject) => {
    const abort = () => reject(signal.reason)
    signal.addEventListener("abort", abort, { once: true })
    request.then(resolve, reject).then(() => signal.removeEventListener("abort", abort))
    if (signal.aborted) abort()
  })
}

interface ProjectReaderObserver extends ProjectScopeObserver {
  readonly automaticPaging: boolean
  readonly onboarding: boolean
  isActive: () => boolean
  isVisible: () => boolean
  getPages: () => ProjectPages | undefined
  needsChoiceReview: () => boolean
  publishProjects: (projects: NonNullable<CloudViewSnapshot["projects"]>) => void
  publishWorkspaces: (workspaces: readonly CloudWorkspace[] | undefined) => void
  publishGroups: (
    pages: ProjectPages,
    workspaces: readonly CloudWorkspace[] | undefined,
    state?: ProjectPublishState,
  ) => void
}

interface IndexedReadProgress {
  scope: string
  policy: string | undefined
  scanId: string | undefined
  cursor: CloudProjectCursor | null
  counts: Map<string, number>
  contributions: Map<string, string>
}

type IndexedPage = Awaited<ReturnType<NonNullable<CloudPort["ongoing"]>["groups"]>>

/** Compare indexed counts and cursor boundaries without provider-only metadata. */
function indexedContribution(page: IndexedPage) {
  return JSON.stringify([
    page.nextCursor,
    page.groups
      .filter((group) => group.sessionCount > 0)
      .map((group) => [group.id, group.sessionCount] as const)
      .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)),
  ])
}

/** Avoid requesting the same folder page twice when a view stops waiting for IPC. */
class FolderPageRequests {
  pending: Promise<void> | undefined

  async request<T>(
    read: () => Promise<T>,
    signal: AbortSignal,
    admissionSignal = signal,
  ): Promise<T> {
    while (this.pending) await waitForRequest(this.pending, admissionSignal)
    admissionSignal.throwIfAborted()
    const result = read()
    const release = () => {
      if (this.pending === pending) this.pending = undefined
    }
    const pending = result.then(release, release)
    this.pending = pending
    return waitForRequest(result, signal)
  }
}

/** Own one session's folder reads. The session still owns choices and consent. */
export class CloudProjectReader {
  private read: AbortController | undefined
  private generation = 0
  private pagesRead: Promise<void> | undefined
  private scopeRead: Promise<void> | undefined
  private failedPendingPage: { request: Promise<void>; recheckQueued: boolean } | undefined
  private pendingPageRelease: Promise<void> | undefined
  private readonly folderLane = new FolderPageRequests()
  private pageScope: string | undefined
  private readonly port: CloudPort
  private readonly observer: ProjectReaderObserver
  private automaticCursor: CloudProjectCursor | null | undefined
  private interruptedWriteScope: string | undefined
  private verifiedCounts:
    Pick<IndexedReadProgress, "scope" | "policy" | "counts" | "contributions"> | undefined
  private indexedCountsFresh = false
  private indexedReadProgress: IndexedReadProgress | undefined

  constructor(port: CloudPort, observer: ProjectReaderObserver) {
    this.port = port
    this.observer = observer
  }

  /** Report reads that can still publish results. */
  get hasRead() {
    return !!this.read && !this.read.signal.aborted
  }

  /** Wait for the current listing to end without starting another one. */
  get currentListing() {
    return this.pagesRead
  }

  private scopeKey(binding: CloudDestinationBinding) {
    const { cloud } = this.observer.getSnapshot()
    return JSON.stringify([
      binding,
      cloud.grantId,
      cloud.grantExpiresAt,
      cloudProjectSourceKey(cloud),
    ])
  }

  /** Only rows loaded for the current account, workspace, and sources can be approved. */
  get canUseChoices() {
    const { cloud, projects } = this.observer.getSnapshot()
    const binding = projectBinding(cloud, false)
    return (
      !!binding &&
      !!projects?.loaded &&
      !projects.loading &&
      !projects.scopeInvalid &&
      !projects.error &&
      this.pageScope === this.scopeKey(binding)
    )
  }

  private get automaticPaging() {
    return this.observer.automaticPaging || !!this.port.ongoing?.previewGroups
  }

  /** Follow fresh replies even when cached pages already complete their cursor chain. */
  private get nextCursor() {
    return this.automaticPaging && this.automaticCursor !== undefined
      ? this.automaticCursor
      : nextProjectCursor(this.observer.getPages())
  }

  /** Keep counts incomplete until Settings has checked every page in this refresh. */
  private get hasUnreadAutomaticPages() {
    return this.automaticPaging && this.nextCursor !== undefined
  }

  /** Resume unread Settings pages without replacing the first page on return. */
  get hasPendingAutomaticPages() {
    const { projects } = this.observer.getSnapshot()
    return (
      this.hasUnreadAutomaticPages &&
      this.canUseChoices &&
      !projects?.refreshError &&
      !projects?.folderContinuation
    )
  }

  /** The native onboarding port supports verified totals and a count-only continuation. */
  get usesIndexedCounts() {
    return !this.observer.automaticPaging && !!this.port.ongoing?.indexedGroups
  }

  /** Only a complete, account-bound scan supplies verified onboarding totals. */
  viewProjects(pages: ProjectPages, provisional: boolean, paused: boolean) {
    let groups = projectViewGroups(pages.groups, pages.sources)
    const hasMore =
      !provisional && (this.hasUnreadAutomaticPages || nextProjectCursor(pages) !== undefined)
    if (this.usesIndexedCounts) {
      const binding = projectBinding(this.observer.getSnapshot().cloud, false)
      const scope = binding && !provisional ? this.scopeKey(binding) : undefined
      const policy = pages.pages.values().next().value?.policyGeneration ?? undefined
      const known = this.verifiedCounts
      const verified =
        known && scope === known.scope && (policy === undefined || policy === known.policy)
          ? known.counts
          : undefined
      return {
        hasMore,
        groups: groups.map((group): CloudProjectGroup => {
          const sessionCount =
            verified?.get(group.id) ??
            (verified && this.indexedCountsFresh && !group.discoveryStale ? 0 : null)
          return {
            ...group,
            sessionCount,
            sessionCountStatus:
              sessionCount !== null
                ? this.indexedCountsFresh
                  ? "verified"
                  : "last-checked"
                : paused
                  ? "unavailable"
                  : "checking",
          }
        }),
      }
    }
    const awaitingFirstPage = pages.pages.size === 0
    const awaitingMorePages =
      this.hasUnreadAutomaticPages ||
      (this.automaticPaging && nextProjectCursor(pages) !== undefined)
    if ((awaitingFirstPage || awaitingMorePages) && !paused) {
      const counts = new Map(
        this.observer
          .getSnapshot()
          .projects?.groups.map((group) => [group.id, group.sessionCount]),
      )
      groups = groups.map((group) => {
        const count =
          group.discoveryStale || !this.observer.automaticPaging ? group.sessionCount : null
        return { ...group, sessionCount: counts.get(group.id) ?? count }
      })
    }
    return { groups, hasMore }
  }

  /** Cancel retries without publishing state during account or source changes. */
  abort() {
    this.generation++
    this.failedPendingPage = undefined
    this.read?.abort()
  }

  /** Drop the former account's cached pages, including for other surfaces. */
  forgetCachedPages() {
    projectPagesByPort.delete(this.port)
    this.verifiedCounts = undefined
    this.indexedCountsFresh = false
    this.indexedReadProgress = undefined
  }

  /** Keep displayed pages when a visibility change or sign-out interrupts a read. */
  suspend() {
    this.abort()
    const projects = this.observer.getSnapshot().projects
    if (projects?.paging || projects?.loading || projects?.retrying) {
      const hasMore = projects.paging ? this.nextCursor !== undefined : projects.hasMore
      this.observer.publishProjects({
        ...projects,
        hasMore,
        loaded: projects.loaded && !projects.loading,
        loading: false,
        retrying: false,
        retryStage: undefined,
        paging: this.pendingPaging(hasMore),
      })
    }
  }

  /** Freeze the displayed folder selection before a write. Desktop reads can finish independently. */
  finishRead() {
    const scope = this.hasPendingAutomaticPages ? this.pageScope : undefined
    this.suspend()
    this.interruptedWriteScope = scope
  }

  /** Resume paging that a write paused in the same verified scope. Call after busy clears. */
  resumeAfterWrite() {
    const scope = this.interruptedWriteScope
    this.interruptedWriteScope = undefined
    if (
      scope === undefined ||
      scope !== this.pageScope ||
      !this.observer.isActive() ||
      !this.observer.isVisible() ||
      this.observer.getSnapshot().busy ||
      this.hasRead ||
      !this.hasPendingAutomaticPages
    )
      return
    return this.load(true, true)
  }

  /** Stop waiting when the caller loses its scope. Native IPC can finish independently. */
  request<T>(read: () => Promise<T>, signal: AbortSignal): Promise<T> {
    signal.throwIfAborted()
    return waitForRequest(read(), signal)
  }

  /** Retry the folder pane, or share the current scope read. */
  retryScope() {
    const activeRetry = this.scopeRead ?? (this.usesIndexedCounts ? this.pagesRead : undefined)
    if (this.hasRead && activeRetry) return activeRetry
    if (this.hasRead) this.suspend()
    const resume =
      this.usesIndexedCounts &&
      nextProjectCursor(this.observer.getPages()) !== undefined &&
      this.canUseChoices
    return this.load(resume, true)
  }

  /** Keep one focus-triggered recheck until the failed page releases the worker. */
  queueFailedPageRecheck() {
    const failed = this.failedPendingPage
    if (!failed || failed.request !== this.folderLane.pending || !this.canUseChoices)
      return false
    if (!failed.recheckQueued) {
      failed.recheckQueued = true
      void Promise.all([failed.request, this.pagesRead]).then(() => {
        if (this.failedPendingPage !== failed) return
        this.failedPendingPage = undefined
        const { projects } = this.observer.getSnapshot()
        if (
          this.observer.isActive() &&
          this.observer.isVisible() &&
          !this.hasRead &&
          this.canUseChoices &&
          projects?.hasMore &&
          projects.refreshError
        )
          return this.load(false, true)
      })
    }
    return true
  }

  /** Read bounded pages. Settings follows the remaining cursor chain. */
  load(more: boolean, retryInBackground: boolean) {
    if (this.hasRead) return Promise.resolve()
    this.failedPendingPage = undefined
    if (!more) {
      this.automaticCursor = undefined
      this.indexedCountsFresh = false
    }
    const read = this.readProjectPages(more, retryInBackground, ++this.generation)
    this.pagesRead = read
    if (!more) this.scopeRead = read
    const clear = () => {
      if (this.pagesRead === read) this.pagesRead = undefined
      if (this.scopeRead === read) this.scopeRead = undefined
    }
    void read.then(clear, clear)
    return read
  }

  /** Bound the whole listing to two minutes. Each page has its own idle timeout. */
  private async readProjectPages(
    more: boolean,
    retryInBackground: boolean,
    generation: number,
  ) {
    const listingDeadline = performance.now() + folderListingTimeout
    const nativeOnboarding = this.observer.onboarding && !!this.port.ongoing?.previewGroups
    const previous = this.observer.getSnapshot().projects
    if (nativeOnboarding && (previous?.foregroundElapsed || previous?.folderContinuation))
      this.observer.publishProjects({
        ...previous,
        foregroundElapsed: undefined,
        folderContinuation: undefined,
      })
    const foreground = nativeOnboarding
      ? setTimeout(() => {
          const projects = this.observer.getSnapshot().projects
          if (generation === this.generation && this.observer.isActive() && projects)
            this.observer.publishProjects({ ...projects, foregroundElapsed: true })
        }, folderForegroundTimeout)
      : undefined
    try {
      let loaded = await this.readProjects(more, retryInBackground, listingDeadline)
      while (
        loaded &&
        generation === this.generation &&
        this.hasPendingAutomaticPages &&
        this.observer.isActive() &&
        this.observer.isVisible() &&
        (this.usesIndexedCounts || !this.observer.getSnapshot().projects?.foregroundElapsed)
      ) {
        if (loaded.retrySamePage) {
          traceEvent("cloud.folder_page_deferred")
          const projects = this.observer.getSnapshot().projects!
          this.observer.publishProjects(
            nativeOnboarding
              ? { ...projects, folderContinuation: this.nextCursor ? "resume" : "recheck" }
              : { ...projects, refreshError: folderReadError },
          )
          return
        }
        loaded = await this.readProjects(true, retryInBackground, listingDeadline)
      }
    } finally {
      clearTimeout(foreground)
    }
  }

  /** Read index-only pages when provider work holds the ordinary folder cursor. */
  private async readIndexedCounts(
    binding: CloudDestinationBinding,
    scope: string,
    pages: ProjectPages,
    signal: AbortSignal,
    listingDeadline: number,
    advanced: () => void,
  ): Promise<IndexedReadProgress | "policy-changed" | undefined> {
    const read = this.port.ongoing?.indexedGroups
    if (!read || this.observer.automaticPaging) return
    const policy = pages.pages.values().next().value?.policyGeneration ?? undefined
    const scanId = pages.pages.get(JSON.stringify(null))?.nextCursor?.scanId
    const previous = this.indexedReadProgress
    const progress =
      previous?.scope === scope && previous.policy === policy && previous.scanId === scanId
        ? previous
        : {
            scope,
            policy,
            scanId,
            cursor: null,
            counts: new Map<string, number>(),
            contributions: new Map<string, string>(),
          }
    this.indexedReadProgress = progress
    let pageAttempts = 0
    while (pageAttempts < indexedPageAttemptLimit && performance.now() < listingDeadline) {
      const cursor = progress.cursor
      const key = JSON.stringify(cursor)
      const existing = pages.pages.get(key)
      const reused = existing?.indexedCountsComplete === true
      const page = reused
        ? existing
        : await this.folderLane.request(() => read(binding, cursor), signal)
      if (!reused) pageAttempts++
      signal.throwIfAborted()
      if (page.policyGeneration === null || page.policyGeneration !== policy)
        return "policy-changed"
      if (!page.indexedCountsComplete) {
        if (page.retrySamePage && page.scanAdvanced) {
          advanced()
          continue
        }
        return
      }
      const next = page.nextCursor
      progress.contributions.set(key, indexedContribution(page))
      if (next !== null && progress.contributions.has(JSON.stringify(next))) {
        this.indexedReadProgress = undefined
        throw new Error(folderReadError)
      }
      for (const group of page.groups) {
        progress.counts.set(group.id, (progress.counts.get(group.id) ?? 0) + group.sessionCount)
      }
      progress.cursor = next
      if (next === null) {
        this.indexedReadProgress = undefined
        return progress
      }
      pageAttempts = 0
      advanced()
    }
  }

  /** Save only a complete count for the currently verified folder policy. */
  private acceptIndexedCounts(counts: NonNullable<CloudProjectReader["verifiedCounts"]>) {
    this.indexedReadProgress = undefined
    this.verifiedCounts = counts
    this.indexedCountsFresh = true
  }

  /** Keep pagination disabled until a dispatched folder request releases the worker. */
  private pendingPaging(hasMore: boolean) {
    const pending = hasMore ? this.folderLane.pending : undefined
    if (!pending) return undefined
    if (this.pendingPageRelease !== pending) {
      this.pendingPageRelease = pending
      void pending.then(() => {
        if (this.pendingPageRelease !== pending) return
        this.pendingPageRelease = undefined
        const projects = this.observer.getSnapshot().projects
        if (this.observer.isActive() && !this.hasRead && projects?.paging === "pending") {
          this.observer.publishProjects({ ...projects, paging: undefined })
          if (this.observer.isVisible() && this.hasPendingAutomaticPages)
            void this.load(true, true)
        }
      })
    }
    return "pending" as const
  }

  /** Verify the first page's scope. Later pages keep that scope until an event cancels it. */
  private async readProjects(
    more: boolean,
    retryInBackground: boolean,
    listingDeadline: number,
  ) {
    const { observer } = this
    const port = this.port.ongoing
    const binding = projectBinding(observer.getSnapshot().cloud, !more)
    const { projects: existing, ongoing } = observer.getSnapshot()
    const next = this.nextCursor
    if (
      !observer.isActive() ||
      !observer.isVisible() ||
      (more &&
        (next === undefined ||
          (!this.usesIndexedCounts && this.folderLane.pending) ||
          !this.canUseChoices))
    )
      return
    if (!port || !binding) return
    const remaining = listingDeadline - performance.now()
    if (remaining <= 0) {
      const pages = observer.getPages()
      if (pages && this.usesIndexedCounts && this.canUseChoices) {
        observer.publishGroups(pages, existing?.workspaces, "paused")
      }
      const projects = observer.getSnapshot().projects
      if (projects) observer.publishProjects({ ...projects, refreshError: folderReadError })
      return
    }
    const usableChoices = this.canUseChoices
    const read = (this.read = new AbortController())
    const { signal } = read
    const timeoutError = new Error(folderReadError)
    let idleDeadline = performance.now() + folderReadTimeout
    const expire = () => {
      const remaining = Math.min(idleDeadline, listingDeadline) - performance.now()
      if (remaining > 0) timeout = setTimeout(expire, Math.ceil(remaining))
      else read.abort(timeoutError)
    }
    let timeout = setTimeout(expire, Math.min(folderReadTimeout, Math.ceil(remaining)))
    const retryDeadline = new AbortController()
    signal.addEventListener("abort", () => retryDeadline.abort(signal.reason), { once: true })
    const retrySignal = retryDeadline.signal
    const scopeKey = this.scopeKey(binding)
    const current = () => observer.isActive() && this.read === read && !signal.aborted
    const cached = projectPagesByPort.get(this.port)
    const lastPages = existing?.scopeInvalid
      ? undefined
      : this.pageScope === scopeKey
        ? observer.getPages()
        : cached?.binding === scopeKey
          ? cached.pages
          : undefined
    const previous = !more && lastPages ? startProjectScan(lastPages) : lastPages
    if (!more && previous && usableChoices && existing) {
      observer.publishGroups(previous, existing.workspaces, "refreshing")
    } else
      observer.publishProjects(
        more && existing
          ? { ...existing, paging: "loading", refreshError: undefined }
          : {
              ...cloudFoldersLoading(existing, observer.needsChoiceReview()),
              scopeInvalid: !!existing?.scopeInvalid,
              error: existing?.scopeInvalid ? existing.error : null,
              refreshError: undefined,
            },
      )
    const onExtendedRetry = retryInBackground
      ? (stage: "setup" | "workspaces" | "folders") => {
          const projects = observer.getSnapshot().projects
          if (current() && !retryDeadline.signal.aborted && projects)
            observer.publishProjects(
              more
                ? { ...projects, paging: "retrying" }
                : { ...projects, retrying: true, retryStage: stage },
            )
        }
      : undefined
    const verifyScope =
      !more ||
      (this.usesIndexedCounts && (existing?.refreshError || cloudUploadStatusUnknown(ongoing)))
    let scopeVerified = !verifyScope
    let workspaces = existing?.workspaces
    let cursor = more ? (next ?? null) : null
    let latest: ProjectPages | undefined
    let acceptedIndexedPages: ProjectPages | undefined
    let indexedCountsInvalidated = false
    let retrySamePage = false
    let scanAdvanced = false
    let remainingEmptyRechecks = 1
    let pageContinuations = 0
    let checkedGroupIds = new Set<string>()
    let continueSamePage = false
    const nativeCanContinue = () =>
      !!port.previewGroups &&
      retrySamePage &&
      observer.isVisible() &&
      !observer.getSnapshot().projects?.foregroundElapsed
    const foreground = setTimeout(() => {
      if (port.previewGroups) return
      retryDeadline.abort(timeoutError)
      if (!current()) return
      const keepChoices = this.canUseChoices
      const checkedPages = latest ?? previous
      if (scopeVerified && keepChoices && checkedPages)
        publish(checkedPages, "paused-after-error")
      const projects = observer.getSnapshot().projects!
      const message = scopeVerified ? folderReadError : scopeReadError
      const pendingPage = this.folderLane.pending
      if (more && observer.automaticPaging && keepChoices && pendingPage)
        this.failedPendingPage = { request: pendingPage, recheckQueued: false }
      observer.publishProjects({
        ...projects,
        loading: false,
        retrying: false,
        retryStage: undefined,
        paging: projects.hasMore ? "pending" : undefined,
        error: keepChoices ? null : (projects.error ?? message),
        refreshError: keepChoices ? message : undefined,
      })
    }, folderForegroundTimeout)
    const publish = (
      pages: ProjectPages,
      phase?: "settled" | Exclude<ProjectPublishState, "provisional" | "preview">,
    ) => {
      const foregroundExpired = retryDeadline.signal.aborted
      if (scopeVerified) {
        if (pages === latest && pages.pages.size > 0 && this.automaticPaging) {
          this.automaticCursor = nextProjectCursor(pages)
        }
        if (
          this.usesIndexedCounts &&
          pages !== acceptedIndexedPages &&
          pages.pages.size > 0 &&
          pages.next === null &&
          [...pages.pages.values()].every((page) => page.indexedCountsComplete === true)
        ) {
          acceptedIndexedPages = pages
          const counts = new Map<string, number>()
          for (const page of pages.pages.values()) {
            for (const group of page.groups) {
              counts.set(group.id, (counts.get(group.id) ?? 0) + group.sessionCount)
            }
          }
          this.acceptIndexedCounts({
            scope: scopeKey,
            policy: pages.pages.values().next().value?.policyGeneration ?? undefined,
            counts,
            contributions: new Map(
              [...pages.pages].map(([key, page]) => [key, indexedContribution(page)]),
            ),
          })
        }
        projectPagesByPort.set(this.port, { binding: scopeKey, pages })
        this.pageScope = scopeKey
        const state =
          phase && phase !== "settled"
            ? phase
            : phase === "settled" || foregroundExpired
              ? undefined
              : more
                ? "paging"
                : "refreshing"
        observer.publishGroups(pages, workspaces, state)
      } else if (!usableChoices && !foregroundExpired) {
        this.pageScope = undefined
        observer.publishGroups(
          pages,
          observer.getSnapshot().projects?.workspaces,
          "provisional",
        )
      }
    }
    const restartPolicyScan = () => {
      cursor = null
      this.automaticCursor = undefined
      this.verifiedCounts = undefined
      this.indexedCountsFresh = false
      this.indexedReadProgress = undefined
      latest = startProjectScan(latest ?? previous)
      if (current()) publish(latest, "refreshing")
    }
    const readPolicyPage = async (admissionSignal: AbortSignal) => {
      for (let attempt = 0; ; attempt++) {
        const page = await this.folderLane.request(
          () => port.groups(binding, cursor),
          signal,
          admissionSignal,
        )
        signal.throwIfAborted()
        const first = (latest ?? previous)?.pages.get(JSON.stringify(null))
        if (
          page.policyGeneration !== null &&
          (!first || first.policyGeneration === page.policyGeneration)
        )
          return page

        // A new policy can exclude a folder on any earlier page, even when its cursor still matches.
        restartPolicyScan()
        if (attempt > 0 || observer.getSnapshot().projects?.foregroundElapsed)
          throw new Error(folderReadError)
      }
    }
    const requestPage = async (admissionSignal: AbortSignal) => {
      const page = await readPolicyPage(admissionSignal)
      signal.throwIfAborted()
      const key = JSON.stringify(cursor)
      const fallback = latest ?? previous
      const fallbackPage = fallback?.pages.get(key)
      if (this.usesIndexedCounts && page.indexedCountsComplete !== undefined) {
        const verified = this.verifiedCounts
        const pending = this.indexedReadProgress
        const known = [verified, pending].filter(
          (counts) => counts?.scope === scopeKey && counts.policy === page.policyGeneration,
        )
        if (known.some((counts) => counts?.contributions.has(key))) {
          const currentContribution = page.indexedCountsComplete
            ? indexedContribution(page)
            : undefined
          if (
            currentContribution === undefined
              ? fallbackPage?.indexedCountsComplete !== false ||
                indexedContribution(fallbackPage) !== indexedContribution(page)
              : known.some((counts) => {
                  const contribution = counts?.contributions.get(key)
                  return contribution !== undefined && contribution !== currentContribution
                })
          ) {
            this.indexedCountsFresh = false
            this.indexedReadProgress = undefined
            indexedCountsInvalidated = true
          }
        }
      }
      retrySamePage = !!page.retrySamePage
      scanAdvanced = retrySamePage && !!page.scanAdvanced
      if (scanAdvanced) idleDeadline = performance.now() + folderReadTimeout
      const verifiedGroupIds = new Set(
        page.groups.filter((group) => group.captureSupported).map((group) => group.id),
      )
      continueSamePage =
        retrySamePage &&
        (pageContinuations === 0 ||
          (pageContinuations === 1 &&
            [...verifiedGroupIds].some((id) => !checkedGroupIds.has(id))))
      checkedGroupIds = verifiedGroupIds
      if (
        page.retrySamePage &&
        page.partial &&
        !page.groups.length &&
        !page.nextCursor &&
        fallback &&
        !fallback.next &&
        fallbackPage &&
        fallback.groups.length
      ) {
        // Keep checked display evidence. Counts use the new reply.
        latest = {
          ...fallback,
          pages:
            page.indexedCountsComplete !== undefined
              ? mergeProjectPage(fallback, cursor, page).pages
              : fallback.pages,
          partial: true,
          deferred: cursor,
          deferredDirs: [...new Set([...fallback.deferredDirs, ...(page.deferredDirs ?? [])])],
        }
      } else {
        latest = mergeProjectPage(fallback, cursor, page)
      }
      const continuing = continueSamePage && !retrySignal.aborted
      if (
        current() &&
        (!more ? latest.groups.length || latest.deferredDirs.length : continuing)
      )
        publish(latest, scopeVerified && retrySamePage ? "paging" : undefined)
      return page
    }
    const readPage = () =>
      (retrySignal.aborted
        ? requestPage(signal)
        : retryCloudRead(
            () => requestPage(retrySignal),
            retrySignal,
            (page) => {
              if (retrySignal.aborted) return false
              if (page.retrySamePage) {
                if (continueSamePage) pageContinuations++
                return continueSamePage
              }
              return (
                page.partial &&
                !page.nextCursor &&
                !latest?.groups.length &&
                remainingEmptyRechecks-- > 0
              )
            },
            onExtendedRetry && (() => onExtendedRetry("folders")),
            (error) => cloudReadScopeMessage(error) === undefined,
            () => !observer.getSnapshot().projects?.foregroundElapsed,
          )
      ).then(
        () => ({ ok: true as const }),
        (error: unknown) => ({ ok: false as const, error }),
      )
    try {
      // Folder discovery uses a separate local worker. It does not need the workspace list.
      const previewGroups = observer.automaticPaging ? undefined : port.previewGroups
      const previewing = !more && !!previewGroups && !usableChoices && !previous?.groups.length
      const speculative = !more && !previewing && !observer.getSnapshot().cloud.setupError
      let page = !verifyScope || speculative ? readPage() : undefined
      const preview = previewing
        ? this.folderLane.request(() => previewGroups(binding), signal).catch(() => undefined)
        : undefined
      if (verifyScope) {
        if (observer.onboarding && port.previewGroups) {
          const projects = observer.getSnapshot().projects!
          observer.publishProjects({
            ...projects,
            retryStage: observer.getSnapshot().cloud.setupError ? "setup" : "workspaces",
          })
        }
        const verified = await readCloudProjectScope(
          this.port,
          port,
          binding,
          signal,
          observer,
          (request) => this.request(request, signal),
          (workspaces) => {
            if (current()) observer.publishWorkspaces(workspaces)
          },
          onExtendedRetry,
        )
        if (!current()) return
        const setupError = observer.getSnapshot().cloud.setupError
        if (verified === null || setupError) {
          const projects = observer.getSnapshot().projects!
          observer.publishProjects({
            ...projects,
            ...(setupError === cloudCaptureUnsupported && verified
              ? { workspaces: verified, scopeInvalid: false, error: null }
              : {}),
            loading: false,
            retrying: false,
            retryStage: undefined,
            paging: this.pendingPaging(projects.hasMore),
          })
          return
        }
        scopeVerified = true
        workspaces = verified
        const projects = observer.getSnapshot().projects!
        if (projects.retryStage)
          observer.publishProjects({ ...projects, retryStage: undefined })
        const display = latest ?? (!existing?.scopeInvalid ? previous : undefined)
        if (display?.groups.length) publish(display)
        if (preview) {
          const early = await preview
          if (!current()) return
          if (
            !retrySignal.aborted &&
            early &&
            (early.groups.length || early.deferredDirs?.length)
          ) {
            const previewPage = mergeProjectPage(undefined, null, early)
            observer.publishGroups(previewPage, workspaces, "preview")
            latest = startProjectScan(previewPage)
          }
        }
      }
      page ??= readPage()
      const result = await page
      if (!result.ok) {
        if (
          !speculative ||
          !cloudReadNeedsVerifiedScope(result.error) ||
          !current() ||
          observer.getSnapshot().projects?.foregroundElapsed
        )
          throw result.error
        await requestPage(signal)
      }
      const readDeferredCounts = async () => {
        for (
          let policyRestart = 0;
          current() &&
          !this.indexedCountsFresh &&
          latest &&
          this.usesIndexedCounts &&
          (retrySamePage ||
            (latest.next === null &&
              [...latest.pages.values()].some((page) => page.indexedCountsComplete !== true)));
          policyRestart++
        ) {
          indexedCountsInvalidated = false
          publish(latest, "paging")
          let counts
          try {
            counts = await this.readIndexedCounts(
              binding,
              scopeKey,
              latest,
              signal,
              listingDeadline,
              () => {
                idleDeadline = performance.now() + folderReadTimeout
              },
            )
          } catch (error) {
            signal.throwIfAborted()
            if (cloudReadScopeMessage(error)) throw error
            traceEvent("cloud.indexed_session_count_failed")
            break
          }
          if (counts === "policy-changed") {
            restartPolicyScan()
            if (policyRestart > 0) throw new Error(folderReadError)
            await requestPage(signal)
            continue
          }
          if (counts && current()) {
            this.acceptIndexedCounts(counts)
            publish(latest, "paging")
          }
          break
        }
      }
      await readDeferredCounts()
      for (
        let batch = 0;
        (batch < nativeContinuationLimit || scanAdvanced) && nativeCanContinue() && current();
        batch++
      ) {
        await requestPage(signal)
      }
      if (indexedCountsInvalidated) await readDeferredCounts()
      if (current() && latest) {
        const indexIncomplete =
          this.usesIndexedCounts &&
          !this.indexedCountsFresh &&
          latest.next === null &&
          [...latest.pages.values()].some((page) => !page.indexedCountsComplete)
        publish(
          latest,
          (this.automaticPaging &&
            (retrySamePage ||
              (!this.usesIndexedCounts &&
                latest.next !== null &&
                observer.getSnapshot().projects?.foregroundElapsed))) ||
            indexIncomplete
            ? "paused"
            : this.usesIndexedCounts && this.automaticPaging && latest.next !== null
              ? "paging"
              : "settled",
        )
        if (indexIncomplete && !retrySamePage) {
          const projects = observer.getSnapshot().projects!
          observer.publishProjects({ ...projects, refreshError: folderReadError })
        }
        return { retrySamePage }
      }
    } catch (error) {
      const scopeMessage = cloudReadScopeMessage(error)
      if (
        observer.isActive() &&
        this.read === read &&
        (!signal.aborted || signal.reason === timeoutError)
      ) {
        let projects = observer.getSnapshot().projects!
        const scopeInvalid = projects.scopeInvalid || !!scopeMessage
        const keepChoices = this.canUseChoices && !scopeInvalid
        const checkedPages = latest ?? previous
        if (scopeVerified && keepChoices && checkedPages) {
          publish(checkedPages, "paused-after-error")
          projects = observer.getSnapshot().projects!
        }
        if (more && observer.automaticPaging && keepChoices)
          traceEvent("cloud.folder_page_failed", { timedOut: signal.reason === timeoutError })
        const message = scopeVerified ? folderReadError : scopeReadError
        const hasMore = more ? this.nextCursor !== undefined : projects.hasMore
        observer.publishProjects({
          ...projects,
          hasMore,
          loading: false,
          retrying: false,
          retryStage: undefined,
          paging: this.pendingPaging(hasMore),
          scopeInvalid,
          error: scopeMessage ?? (keepChoices ? null : message),
          refreshError: keepChoices ? message : undefined,
        })
      }
    } finally {
      clearTimeout(foreground)
      clearTimeout(timeout)
      read.abort()
      if (this.read === read) this.read = undefined
    }
  }
}

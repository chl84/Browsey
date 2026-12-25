import { getErrorMessage, normalizeError } from '@/shared/lib/error'
import { get } from 'svelte/store'
import type { Entry, Listing, Location, SortField } from './model/types'
import { isUnderMount, normalizePath, parentPath } from './utils'
import { openEntry } from './services/files.service'
import {
  listDir,
  listRecent,
  listStarred,
  listTrash,
  watchDir,
  listMounts,
} from './services/listing.service'
import { cancelTask } from './services/activity.service'
import { storeColumnWidths, loadSavedColumnWidths } from './services/layout.service'
import { toggleStar as toggleStarService } from './services/star.service'
import { getBookmarks } from './services/bookmarks.service'
import { listNetworkEntries, loadCloudSetupStatus, type CloudSetupStatus } from '../network'
import { emptyListingFacets, mapNameLower, sameLocation } from './state/helpers'
import type { ExplorerCallbacks } from './state/helpers'
import { createSearchSession } from './state/createSearchSession'
import { createSortRefreshDispatcher } from './state/createSortRefreshDispatcher'
import { createFilteringSlice } from './state/filteringSlice'
import { patchEntryStarred, removeEntryByPath } from './state/entryMutations'
import { createPreferenceSlice } from './state/preferencesSlice'
import { sortExplorerEntriesInMemory } from './state/searchSort'
import { createExplorerStores } from './state/stores'
import { isGvfsPath } from './helpers/location'
import { applyDirectoryMetadata, reconcileDirectorySnapshot } from './state/directorySnapshots'

export const createExplorerState = (callbacks: ExplorerCallbacks = {}) => {
  // Store composition root; keep the returned object shape as the stable public API.
  const {
    cols,
    gridTemplate,
    current,
    entries,
    loading,
    error,
    networkNotice,
    filter,
    searchMode,
    searchRunning,
    showHidden,
    hiddenFilesLast,
    highContrast,
    foldersFirst,
    startDirPref,
    confirmDelete,
    sortFieldPref,
    sortDirectionPref,
    sortField,
    sortDirection,
    density,
    archiveName,
    archiveLevel,
    openDestAfterExtract,
    videoThumbs,
    cloudThumbs,
    cloudEnabled,
    hardwareAcceleration,
    ffmpegPath,
    thumbCacheMb,
    mountsPollMs,
    doubleClickMs,
    logLevel,
    scrollbarWidth,
    rclonePath,
    bookmarks,
    partitions,
    history,
    historyIndex,
  } = createExplorerStores()

  // Filtering/faceting slice derived from base stores.
  const {
    visibleEntries,
    filteredEntries,
    columnFilters,
    columnFacets,
    columnFacetsLoading,
    invalidateFacetCache,
    clearFacetCache,
    ensureColumnFacets,
    resetColumnFilter,
    resetAllColumnFilters,
    toggleColumnFilter,
  } = createFilteringSlice({
    entries,
    showHidden,
    hiddenFilesLast,
    foldersFirst,
    filter,
    searchMode,
    current,
  })

  // Search streaming coordination and cancellation guards.
  let searchRunId = 0
  let cancelActiveSearch: (() => void) | null = null
  let activeSearchCancelId: string | null = null
  // In search mode: the query whose results are listed, '' once they were
  // cleared for a new draft, or null while the folder itself is listed.
  let listedQuery: string | null = null
  let resultsSorted = false

  // One load or search owns the listing at a time. Whoever owns it last clears
  // the loading indicator, whichever request turned it on.
  type ActiveLoad = { navigation: boolean; metadata: Map<string, Entry> }
  let activeLoad: ActiveLoad | null = null
  let postponedRefresh: (() => Promise<unknown>) | null = null

  const invalidateSearchRun = () => {
    activeLoad = null
    const cancelId = activeSearchCancelId
    activeSearchCancelId = null
    if (cancelId) {
      void cancelTask(cancelId).catch(() => {})
    }
    searchRunId += 1
    cancelActiveSearch?.()
    cancelActiveSearch = null
  }

  /**
   * Claims the listing. Returns null when a refresh has to wait: refreshing the
   * folder being left must not cancel the navigation away from it.
   */
  const beginLoad = (
    refresh: boolean,
    { silent = false, showLoading = !silent }: { silent?: boolean; showLoading?: boolean },
    refreshLater: () => Promise<unknown>,
  ): ActiveLoad | null => {
    if (refresh && activeLoad?.navigation) {
      postponedRefresh = refreshLater
      return null
    }
    if (refresh) postponedRefresh = null
    if (showLoading) loading.set(true)
    if (silent) {
      // Background work leaves messages alone that the user may still be reading.
      invalidateFacetCache()
    } else {
      clearFacetCache()
      error.set('')
      networkNotice.set('')
    }
    invalidateSearchRun()
    searchRunning.set(false)
    const load: ActiveLoad = { navigation: !refresh, metadata: new Map() }
    activeLoad = load
    return load
  }

  const endLoad = (load: ActiveLoad, listed: boolean) => {
    if (activeLoad !== load) return
    activeLoad = null
    loading.set(false)
    const refresh = postponedRefresh
    postponedRefresh = null
    // The navigation did not leave after all, so catch up on what it held back.
    if (!listed) void refresh?.()
  }

  const showLocation = (path: string) => {
    if (path === get(current)) return
    current.set(path)
    resetAllColumnFilters()
  }

  // Set by a failed background refresh and cleared again by the next good one.
  let refreshError: string | null = null

  let skippedNames = 0
  const reportSkippedNames = (count: number | undefined, refresh: boolean) => {
    const next = count ?? 0
    if (next > (refresh ? skippedNames : 0)) callbacks.onNamesSkipped?.(next)
    skippedNames = next
  }

  const watchFolder = async (path: string) => {
    try {
      await watchDir(path)
    } catch (err) {
      console.warn(`No live updates for ${path}`, err)
    }
  }

  const sortPayload = () => ({
    field: get(sortField),
    direction: get(sortDirection),
  })

  /** The order can change while the backend is still sorting the way it was asked to. */
  const inCurrentOrder = (list: Entry[], requested: ReturnType<typeof sortPayload>) => {
    const sort = sortPayload()
    return sort.field === requested.field && sort.direction === requested.direction
      ? list
      : sortExplorerEntriesInMemory(list, sort)
  }

  const isCloudDirectoryPath = (where: string) => where.startsWith('rclone://')

  const networkNoticeForCloudSetup = (status: CloudSetupStatus) => {
    switch (status.state) {
      case 'binary_missing':
        return 'Cloud folders are unavailable. Install rclone or set Rclone path in Settings > Cloud.'
      case 'invalid_binary_path':
        return 'Cloud folders are unavailable. Fix the Rclone path in Settings > Cloud.'
      case 'config_read_failed':
        return 'Cloud folders are unavailable because Browsey could not read the saved rclone setting. Check Settings > Cloud.'
      case 'runtime_unusable':
        return 'Cloud folders are unavailable. Update rclone, then check Settings > Cloud.'
      case 'no_supported_remotes':
        return 'Cloud folders are not configured yet. Run `rclone config`, then check Settings > Cloud.'
      default:
        return ''
    }
  }

  const refreshNetworkNotice = async (networkEntries: Entry[], isCurrent: () => boolean = () => true) => {
    if (!isCurrent()) return
    networkNotice.set('')
    if (!get(cloudEnabled)) {
      return
    }
    const hasCloudEntries = networkEntries.some((entry) => isCloudDirectoryPath(entry.path))
    if (hasCloudEntries) {
      return
    }
    try {
      const status = await loadCloudSetupStatus()
      if (!isCurrent()) return
      networkNotice.set(networkNoticeForCloudSetup(status))
    } catch {
      if (isCurrent()) networkNotice.set('')
    }
  }

  // Navigation/history and listing load flows.
  const pushHistory = (loc: Location) => {
    const list = get(history)
    const idx = get(historyIndex)
    const last = list[idx]
    if (sameLocation(last, loc)) return
    const next = [...list.slice(0, idx + 1), loc]
    history.set(next)
    historyIndex.set(next.length - 1)
  }

  const userCloudDirectoryErrorMessage = (code: string | undefined, message: string) => {
    const recovery = ' Check Settings > Cloud and run Test connection.'
    switch (code) {
      case 'cancelled':
        return ''
      case 'timeout':
        return `Cloud folder loading timed out. Check the connection and try again.${recovery}`
      case 'network_error':
        return `Cloud folder loading failed because the network or rclone backend is unavailable.${recovery}`
      case 'binary_missing':
        return `Cloud folder loading requires rclone to be installed and available in PATH.${recovery}`
      case 'invalid_config':
        return `Cloud folder loading failed because the configured rclone remote is missing or invalid.${recovery}`
      case 'auth_required':
        return `Cloud sign-in is required or has expired. Reconnect the rclone remote.${recovery}`
      case 'rate_limited':
        return 'The cloud provider is limiting requests. Wait a bit and try again.'
      case 'cloud_disabled':
        return 'Cloud folders via rclone are disabled in Settings.'
      default:
        return `${message}${recovery}`
    }
  }

  type LoadResult = { ok: true } | { ok: false; code?: string; message: string }

  const loadDetailed = async (
    path?: string,
    opts: {
      recordHistory?: boolean
      silent?: boolean
      progressEvent?: string
      showLoadingIndicator?: boolean
      forceRefresh?: boolean
    } = {},
  ): Promise<LoadResult> => {
    const {
      recordHistory = true,
      silent = false,
      progressEvent,
      showLoadingIndicator = !silent,
      forceRefresh = false,
    } = opts
    const refresh = !recordHistory && !!path && path === get(current)
    if (refresh && get(searchMode) && listedQuery !== null && !activeLoad?.navigation) {
      // Refreshing results repeats the search; only an explicit act leaves it.
      if (!silent) await repeatSearch()
      return { ok: true }
    }
    const request = beginLoad(refresh, { silent, showLoading: showLoadingIndicator }, () =>
      get(searchMode) && listedQuery !== null
        ? repeatSearch({ keepError: true })
        : loadDetailed(path, { recordHistory: false, silent: true, forceRefresh }))
    if (!request) return { ok: false, code: 'cancelled', message: '' }
    let listed = false
    const requestedSort = sortPayload()
    try {
      const result = await listDir(path, requestedSort, progressEvent, forceRefresh)
      if (activeLoad !== request) return { ok: false, code: 'cancelled', message: '' }
      const sameDirectory = result.current === get(current)
      const stableRefresh = silent && sameDirectory && isGvfsPath(result.current)
      const previous = get(entries)
      let next = reconcileDirectorySnapshot(sameDirectory ? previous : [], result, stableRefresh, request.metadata)
      next = isGvfsPath(result.current) && !stableRefresh
        ? sortExplorerEntriesInMemory(next, sortPayload())
        : inCurrentOrder(next, requestedSort)
      listed = true
      listedQuery = null
      if (get(error) === refreshError) error.set('')
      showLocation(result.current)
      if (next !== previous) {
        entries.set(next)
        callbacks.onEntriesChanged?.()
      }
      if (!refresh || !sameDirectory) callbacks.onCurrentChange?.(result.current)
      reportSkippedNames(result.unrepresentableNames, refresh)
      if (recordHistory) {
        pushHistory({ type: 'dir', path: result.current })
      }
      if (!stableRefresh) void watchFolder(result.current)
      return { ok: true }
    } catch (err) {
      if (activeLoad !== request) return { ok: false, code: 'cancelled', message: '' }
      const normalized = normalizeError(err)
      if (isCloudDirectoryPath(path ?? '') && normalized.code === 'cancelled') {
        return { ok: false, code: normalized.code, message: normalized.message }
      }
      const message = isCloudDirectoryPath(path ?? '')
        ? userCloudDirectoryErrorMessage(normalized.code, normalized.message)
        : getErrorMessage(err)
      if (silent) refreshError = message
      error.set(message)
      return { ok: false, code: normalized.code, message }
    } finally {
      endLoad(request, listed)
    }
  }

  const load = async (
    path?: string,
    opts: {
      recordHistory?: boolean
      silent?: boolean
      progressEvent?: string
      showLoadingIndicator?: boolean
      forceRefresh?: boolean
    } = {},
  ) => {
    await loadDetailed(path, opts)
  }

  const applyEntryMetadata = (updates: Entry[]) => {
    const pending = new Map(updates.map(entry => [entry.path, entry]))
    // Metadata events can beat the initial list reply. Keep them with that
    // request, and apply only to placeholders in its authoritative snapshot.
    if (activeLoad) {
      for (const [path, entry] of pending) activeLoad.metadata.set(path, entry)
    }
    const previous = get(entries)
    const next = applyDirectoryMetadata(previous, pending)
    if (next !== previous) {
      invalidateFacetCache()
      entries.set(next)
    }
  }

  type View = { type: Exclude<Location['type'], 'dir'>; name: string; label?: string }
  type ViewListing = Omit<Listing, 'pendingMetadataPaths'>

  const loadView = async (
    view: View,
    recordHistory: boolean,
    list: (isActive: () => boolean) => Promise<ViewListing | null>,
    silent = false,
  ): Promise<void> => {
    const refresh = !recordHistory && get(current) === view.name
    const request = beginLoad(refresh, { silent }, () => loadView(view, false, list, true))
    if (!request) return
    let listed = false
    try {
      const isActive = () => activeLoad === request
      const result = await list(isActive)
      if (!isActive() || !result) return
      listed = true
      listedQuery = null
      showLocation(result.current)
      entries.set(result.entries)
      callbacks.onEntriesChanged?.()
      if (!refresh) callbacks.onCurrentChange?.(view.label ?? result.current)
      reportSkippedNames(result.unrepresentableNames, refresh)
      if (recordHistory) {
        pushHistory({ type: view.type })
      }
    } catch (err) {
      if (activeLoad === request) error.set(getErrorMessage(err))
    } finally {
      endLoad(request, listed)
    }
  }

  const loadRecent = (recordHistory = true, applySort = false) =>
    loadView({ type: 'recent', name: 'Recent' }, recordHistory, async () => {
      const result = await listRecent(applySort ? sortPayload() : null)
      return { ...result, entries: mapNameLower(result.entries) }
    })

  const loadStarred = (recordHistory = true) =>
    loadView({ type: 'starred', name: 'Starred' }, recordHistory, async () => {
      const sort = sortPayload()
      const result = await listStarred(sort)
      return { ...result, entries: inCurrentOrder(mapNameLower(result.entries), sort) }
    })

  const listVisibleNetworkEntries = async (forceRefresh: boolean) => {
    const networkEntries = await listNetworkEntries(forceRefresh)
    return get(cloudEnabled)
      ? networkEntries
      : networkEntries.filter((entry) => !isCloudDirectoryPath(entry.path))
  }

  const loadNetwork = (
    recordHistory = true,
    options: { forceRefresh?: boolean } = {},
  ) =>
    loadView({ type: 'network', name: 'Network' }, recordHistory, async (isActive) => {
      const mounts = await listMounts()
      if (!isActive()) return null
      partitions.set(mounts)
      const networkEntries = await listVisibleNetworkEntries(options.forceRefresh === true)
      if (!isActive()) return null
      await refreshNetworkNotice(networkEntries, isActive)
      return { current: 'Network', entries: sortExplorerEntriesInMemory(networkEntries, sortPayload()) }
    })

  const loadTrash = (recordHistory = true) =>
    loadView({ type: 'trash', name: 'Trash', label: 'Wastebasket' }, recordHistory, async () => {
      const sort = sortPayload()
      const result = await listTrash(sort)
      return { ...result, current: 'Trash', entries: inCurrentOrder(mapNameLower(result.entries), sort) }
    })

  const navigateTo = async (loc: Location, recordHistory = false) => {
    switch (loc.type) {
      case 'dir':
        if (callbacks.onNavigateDir) {
          await callbacks.onNavigateDir(loc.path, { recordHistory })
        } else {
          await load(loc.path, { recordHistory })
        }
        break
      case 'recent':
        await loadRecent(recordHistory)
        break
      case 'starred':
        await loadStarred(recordHistory)
        break
      case 'network':
        await loadNetwork(recordHistory)
        break
      case 'trash':
        await loadTrash(recordHistory)
        break
    }
  }

  const goBack = async () => {
    const idx = get(historyIndex)
    if (idx <= 0) return
    historyIndex.set(idx - 1)
    const loc = get(history)[idx - 1]
    await navigateTo(loc, false)
  }

  const goForward = async () => {
    const list = get(history)
    const idx = get(historyIndex)
    if (idx < 0 || idx >= list.length - 1) return
    historyIndex.set(idx + 1)
    await navigateTo(list[idx + 1], false)
  }

  const changeSort = async (field: SortField) => {
    const currentField = get(sortField)
    const currentDir = get(sortDirection)
    if (currentField === field) {
      sortDirection.set(currentDir === 'asc' ? 'desc' : 'asc')
    } else {
      sortField.set(field)
      sortDirection.set('asc')
    }
    await refreshForSort()
  }

  // Sort refresh routing across search/library/network/directory views.
  const refreshForSort = createSortRefreshDispatcher({
    hasActiveSearchSortTarget: () => get(searchMode) && get(filter).trim().length > 0,
    sortActiveSearchEntries: () => {
      resultsSorted = true
      entries.set(sortExplorerEntriesInMemory(get(entries), sortPayload()))
    },
    getCurrentWhere: () => get(current),
    loadRecentForSort: () => loadRecent(false, true),
    loadStarredForSort: () => loadStarred(false),
    loadNetworkForSort: () => loadNetwork(false),
    loadTrashForSort: () => loadTrash(false),
    loadDirectoryForSort: async (where) => {
      if (isCloudDirectoryPath(where) || isGvfsPath(where)) {
        // Drop a refresh that is still in the old order, never a navigation.
        if (isGvfsPath(where) && !activeLoad?.navigation) {
          invalidateSearchRun()
          loading.set(false)
        }
        entries.set(sortExplorerEntriesInMemory(get(entries), sortPayload()))
        callbacks.onEntriesChanged?.()
        return
      }
      await load(where, { recordHistory: false })
    },
  })

  const open = async (entry: Entry) => {
    error.set('')
    try {
      if (entry.kind === 'dir') {
        await load(entry.path)
      } else if (callbacks.onOpenEntry) {
        await callbacks.onOpenEntry(entry)
      } else {
        await openEntry(entry)
      }
    } catch (err) {
      error.set(getErrorMessage(err))
    }
  }

  const toggleStar = async (entry: Entry) => {
    try {
      const newState = await toggleStarService(entry.path, entry.kind === 'dir')
      const where = get(current)
      if (where === 'Starred' && !newState) {
        entries.update((list) => removeEntryByPath(list, entry.path))
      } else {
        entries.update((list) => patchEntryStarred(list, entry.path, newState))
      }
    } catch (err) {
      error.set(getErrorMessage(err))
    }
  }

  const goUp = () => {
    searchRunning.set(false)
    return load(parentPath(get(current)))
  }

  const goHome = () => {
    searchRunning.set(false)
    const pref = (get(startDirPref) ?? '').trim()
    return load(pref || undefined)
  }

  const goToPath = (path: string) => {
    const trimmed = path.trim()
    if (!trimmed) return
    if (trimmed !== get(current)) {
      void load(trimmed)
    }
  }

  // Search mode and streaming orchestration (high-churn hotspot).
  const cancelSearch = () => {
    invalidateSearchRun()
    searchRunning.set(false)
    loading.set(false)
  }

  const clearSearchResults = () => {
    cancelSearch()
    listedQuery = ''
    entries.set([])
    error.set('')
    clearFacetCache()
    callbacks.onEntriesChanged?.()
  }

  const handlePlace = (label: string, path: string) => {
    if (label === 'Recent') {
      void loadRecent()
      return
    }
    if (label === 'Starred') {
      void loadStarred()
      return
    }
    if (label === 'Network') {
      void loadNetwork()
      return
    }
    if (label === 'Wastebasket') {
      void loadTrash()
      return
    }
    if (path) {
      void load(path)
    }
  }

  const searchSession = createSearchSession({
    entries,
    loading,
    error,
    filter,
    searchRunning,
    columnFacets,
    current,
    clearFacetCache,
    emptyListingFacets,
    onEntriesChanged: callbacks.onEntriesChanged,
    reportSkippedNames,
    sortRefreshed: (list) => (resultsSorted ? sortExplorerEntriesInMemory(list, sortPayload()) : list),
    getErrorMessage,
    loadCurrentForEmptyNeedle: () => load(get(current), { recordHistory: false }),
    sortPayload,
    invalidateSearchRun,
    getSearchRunId: () => searchRunId,
    getCancelActiveSearch: () => cancelActiveSearch,
    setCancelActiveSearch: (fn) => {
      cancelActiveSearch = fn
    },
    getActiveSearchCancelId: () => activeSearchCancelId,
    setActiveSearchCancelId: (id) => {
      activeSearchCancelId = id
    },
  })

  const runSearch = (query: string) => {
    listedQuery = query.trim() || null
    resultsSorted = false
    return searchSession(query)
  }

  const repeatSearch = async (options: { keepError?: boolean } = {}) => {
    if (listedQuery) await searchSession(listedQuery, { refresh: true, ...options })
  }

  const toggleMode = async (
    checked: boolean,
    options: {
      reloadOnDisable?: boolean
    } = {},
  ) => {
    const { reloadOnDisable = true } = options
    if (get(searchMode) === checked) {
      return
    }
    searchMode.set(checked)
    if (!checked) {
      cancelSearch()
      filter.set('')
      if (!reloadOnDisable) {
        return
      }
      const curr = get(current)
      if (curr === 'Recent') {
        await loadRecent(false)
      } else if (curr === 'Starred') {
        await loadStarred(false)
      } else if (curr === 'Network') {
        await loadNetwork(false)
      } else if (curr.startsWith('Trash')) {
        await loadTrash(false)
      } else {
        await load(curr, { recordHistory: false })
      }
    }
  }

  let lastMountPaths: string[] = []
  let mountsRequest = 0
  const loadPartitions = async (options: { forceNetworkRefresh?: boolean } = {}) => {
    const request = ++mountsRequest
    const { forceNetworkRefresh = false } = options
    try {
      const result = await listMounts()
      if (request !== mountsRequest) return
      partitions.set(result)
      if (get(current) === 'Network') {
        try {
          const networkEntries = await listVisibleNetworkEntries(forceNetworkRefresh)
          if (request !== mountsRequest || get(current) !== 'Network') return
          entries.set(sortExplorerEntriesInMemory(networkEntries, sortPayload()))
          await refreshNetworkNotice(
            networkEntries,
            () => request === mountsRequest && get(current) === 'Network',
          )
          if (request !== mountsRequest || get(current) !== 'Network') return
          callbacks.onEntriesChanged?.()
        } catch (err) {
          console.error('Failed to list network entries', err)
        }
      }
      if (request !== mountsRequest) return
      const nextPaths = result.map((p) => normalizePath(p.path))
      const currentMountRemoved = lastMountPaths.some((p) => !nextPaths.includes(p) && isUnderMount(get(current), p))
      // Already on the way elsewhere: look again at the next drive list instead.
      if (currentMountRemoved && activeLoad?.navigation) return
      lastMountPaths = nextPaths

      if (currentMountRemoved) {
        const home = await loadDetailed(undefined)
        // Loading clears older messages, so explain the move afterwards.
        if (home.ok) error.set('Volume disconnected. Showing Home instead.')
      }
    } catch (err) {
      console.error('Failed to load mounts', err)
    }
  }

  const loadBookmarks = async () => {
    try {
      const rows = await getBookmarks()
      bookmarks.set(rows)
    } catch (err) {
      console.error('Failed to load bookmarks', err)
    }
  }

  const persistWidths = async () => {
    try {
      await storeColumnWidths(get(cols).map((c) => c.width))
    } catch (err) {
      console.error('Failed to store widths', err)
    }
  }

  const loadSavedWidths = async () => {
    try {
      const saved = await loadSavedColumnWidths()
      if (saved && Array.isArray(saved)) {
        cols.update((list) =>
          list.map((c, i) => {
            if (c.resizable === false) {
              return { ...c, width: Math.max(c.min, c.width) }
            }
            return saved[i] !== undefined ? { ...c, width: Math.max(c.min, saved[i]) } : c
          })
        )
      }
    } catch (err) {
      console.error('Failed to load widths', err)
    }
  }

  // Preferences slice wiring and final state API assembly.
  const {
    setSortFieldPref,
    setSortDirectionPref,
    setArchiveNamePref,
    setArchiveLevelPref,
    toggleShowHidden,
    setShowHiddenPref,
    toggleHiddenFilesLast,
    setHiddenFilesLastPref,
    toggleHighContrast,
    setHighContrastPref,
    toggleFoldersFirst,
    setFoldersFirstPref,
    setStartDirPref,
    loadShowHiddenPref,
    loadHiddenFilesLastPref,
    loadHighContrastPref,
    loadStartDirPref,
    loadConfirmDeletePref,
    toggleConfirmDelete,
    setConfirmDeletePref,
    loadSortPref,
    loadArchiveNamePref,
    loadArchiveLevelPref,
    loadOpenDestAfterExtractPref,
    loadVideoThumbsPref,
    loadCloudThumbsPref,
    loadCloudEnabledPref,
    loadHardwareAccelerationPref,
    loadFfmpegPathPref,
    loadThumbCachePref,
    loadDensityPref,
    setDensityPref,
    toggleOpenDestAfterExtract,
    setOpenDestAfterExtractPref,
    toggleVideoThumbs,
    setVideoThumbsPref,
    toggleCloudThumbs,
    setCloudThumbsPref,
    setCloudEnabledPref,
    setHardwareAccelerationPref,
    setFfmpegPathPref,
    setThumbCachePref,
    setMountsPollPref,
    setDoubleClickMsPref,
    setLogLevelPref,
    setScrollbarWidthPref,
    setRclonePathPref,
    loadMountsPollPref,
    loadDoubleClickMsPref,
    loadLogLevelPref,
    loadScrollbarWidthPref,
    loadRclonePathPref,
    loadFoldersFirstPref,
  } = createPreferenceSlice(
    {
      showHidden,
      hiddenFilesLast,
      highContrast,
      foldersFirst,
      startDirPref,
      confirmDelete,
      sortField,
      sortDirection,
      sortFieldPref,
      sortDirectionPref,
      archiveName,
      archiveLevel,
      openDestAfterExtract,
      videoThumbs,
      cloudThumbs,
      cloudEnabled,
      hardwareAcceleration,
      ffmpegPath,
      thumbCacheMb,
      mountsPollMs,
      doubleClickMs,
      logLevel,
      scrollbarWidth,
      rclonePath,
      density,
    },
    {
      clearFacetCache,
      refreshForSort,
    },
  )

  return {
    applyEntryMetadata,
    cols,
    gridTemplate,
    current,
    entries,
    loading,
    error,
    networkNotice,
    filter,
    searchMode,
    searchRunning,
    hiddenFilesLast,
    foldersFirst,
    confirmDelete,
    startDirPref,
    sortField,
    sortDirection,
    sortFieldPref,
    sortDirectionPref,
    archiveName,
    archiveLevel,
    openDestAfterExtract,
    videoThumbs,
    cloudThumbs,
    cloudEnabled,
    highContrast,
    hardwareAcceleration,
    ffmpegPath,
    thumbCacheMb,
    doubleClickMs,
    logLevel,
    scrollbarWidth,
    rclonePath,
    bookmarks,
    partitions,
    showHidden,
    columnFilters,
    columnFacets,
    columnFacetsLoading,
    invalidateFacetCache,
    visibleEntries,
    filteredEntries,
    density,
    load,
    loadDetailed,
    mountsPollMs,
    loadRecent,
    loadStarred,
    loadNetwork,
    loadTrash,
    cancelSearch,
    clearSearchResults,
    runSearch,
    toggleMode,
    changeSort,
    toggleShowHidden,
    setShowHiddenPref,
    toggleHiddenFilesLast,
    setHiddenFilesLastPref,
    toggleHighContrast,
    setHighContrastPref,
    toggleFoldersFirst,
    setFoldersFirstPref,
    toggleConfirmDelete,
    setConfirmDeletePref,
    setStartDirPref,
    refreshForSort,
    open,
    toggleStar,
    handlePlace,
    goUp,
    goHome,
    goToPath,
    goBack,
    goForward,
    loadBookmarks,
    loadPartitions,
    loadShowHiddenPref,
    loadHiddenFilesLastPref,
    loadHighContrastPref,
    loadStartDirPref,
    loadConfirmDeletePref,
    loadSortPref,
    loadArchiveNamePref,
    loadArchiveLevelPref,
    loadOpenDestAfterExtractPref,
    loadVideoThumbsPref,
    loadCloudThumbsPref,
    loadCloudEnabledPref,
    loadHardwareAccelerationPref,
    loadFfmpegPathPref,
    loadThumbCachePref,
    loadFoldersFirstPref,
    loadDensityPref,
    loadSavedWidths,
    persistWidths,
    setSortFieldPref,
    setSortDirectionPref,
    setDensityPref,
    setArchiveNamePref,
    setArchiveLevelPref,
    toggleOpenDestAfterExtract,
    setOpenDestAfterExtractPref,
    toggleVideoThumbs,
    setVideoThumbsPref,
    toggleCloudThumbs,
    setCloudThumbsPref,
    setCloudEnabledPref,
    setHardwareAccelerationPref,
    setFfmpegPathPref,
    setThumbCachePref,
    setDoubleClickMsPref,
    setLogLevelPref,
    setMountsPollPref,
    setScrollbarWidthPref,
    setRclonePathPref,
    loadDoubleClickMsPref,
    loadLogLevelPref,
    loadMountsPollPref,
    loadScrollbarWidthPref,
    loadRclonePathPref,
    toggleColumnFilter,
    resetColumnFilter,
    ensureColumnFacets,
  }
}

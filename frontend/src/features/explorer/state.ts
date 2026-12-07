import { getErrorMessage, normalizeError } from '@/shared/lib/error'
import { get } from 'svelte/store'
import type { Entry, Location, SortField } from './model/types'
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
  let directoryRequest: { id: number; metadata: Map<string, Entry>; ownsLoading: boolean } | null = null
  const invalidateSearchRun = () => {
    directoryRequest = null
    const cancelId = activeSearchCancelId
    activeSearchCancelId = null
    if (cancelId) {
      void cancelTask(cancelId).catch(() => {})
    }
    searchRunId += 1
    cancelActiveSearch?.()
    cancelActiveSearch = null
  }

  const sortPayload = () => ({
    field: get(sortField),
    direction: get(sortDirection),
  })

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
      case 'cloud_disabled':
        return 'Cloud folders via rclone are disabled in Settings.'
      default:
        return `${message}${recovery}`
    }
  }

  const loadDetailed = async (
    path?: string,
    opts: {
      recordHistory?: boolean
      silent?: boolean
      progressEvent?: string
      showLoadingIndicator?: boolean
      forceRefresh?: boolean
    } = {},
  ) => {
    const {
      recordHistory = true,
      silent = false,
      progressEvent,
      showLoadingIndicator = !silent,
      forceRefresh = false,
    } = opts
    // A silent refresh can replace foreground work before the delayed indicator
    // is visible. Transfer ownership instead of leaving its requested state set.
    const ownsLoading = showLoadingIndicator || directoryRequest?.ownsLoading === true
    if (showLoadingIndicator) {
      loading.set(true)
    }
    clearFacetCache()
    error.set('')
    networkNotice.set('')
    invalidateSearchRun()
    searchRunning.set(false)
    const request = { id: searchRunId, metadata: new Map<string, Entry>(), ownsLoading }
    directoryRequest = request
    const currentAtStart = get(current)
    const requestedSort = sortPayload()
    try {
      const result = await listDir(path, requestedSort, progressEvent, forceRefresh)
      if (directoryRequest !== request || request.id !== searchRunId) return { ok: false as const, code: 'cancelled', message: '' }
      const sameDirectory = result.current === get(current) && currentAtStart === result.current
      const stableRefresh = silent && sameDirectory && isGvfsPath(result.current)
      const previous = get(entries)
      let next = reconcileDirectorySnapshot(sameDirectory ? previous : [], result, stableRefresh, request.metadata)
      if (isGvfsPath(result.current) && !stableRefresh) {
        next = sortExplorerEntriesInMemory(next, requestedSort)
      }
      if (result.current !== get(current)) current.set(result.current)
      if (next !== previous) {
        entries.set(next)
        callbacks.onEntriesChanged?.()
      }
      if (!stableRefresh) callbacks.onCurrentChange?.(result.current)
      if (recordHistory) {
        pushHistory({ type: 'dir', path: result.current })
      }
      if (!stableRefresh) await watchDir(result.current)
      return { ok: true as const }
    } catch (err) {
      if (directoryRequest !== request || request.id !== searchRunId) return { ok: false as const, code: 'cancelled', message: '' }
      const normalized = normalizeError(err)
      if (isCloudDirectoryPath(path ?? '') && normalized.code === 'cancelled') {
        error.set('')
        return { ok: false as const, code: normalized.code, message: normalized.message }
      }
      const message = isCloudDirectoryPath(path ?? '')
        ? userCloudDirectoryErrorMessage(normalized.code, normalized.message)
        : getErrorMessage(err)
      error.set(message)
      return { ok: false as const, code: normalized.code, message }
    } finally {
      if (directoryRequest === request && request.id === searchRunId && request.ownsLoading) {
        loading.set(false)
      }
      if (directoryRequest === request) directoryRequest = null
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
    if (directoryRequest) {
      for (const [path, entry] of pending) directoryRequest.metadata.set(path, entry)
    }
    const previous = get(entries)
    const next = applyDirectoryMetadata(previous, pending)
    if (next !== previous) {
      invalidateFacetCache()
      entries.set(next)
    }
  }

  const loadRecent = async (recordHistory = true, applySort = false) => {
    loading.set(true)
    clearFacetCache()
    error.set('')
    networkNotice.set('')
    invalidateSearchRun()
    const request = searchRunId
    searchRunning.set(false)
    try {
      const sortArg = applySort ? sortPayload() : null
      const result = await listRecent(sortArg)
      if (request !== searchRunId) return
      current.set(result.current)
      entries.set(mapNameLower(result.entries))
      callbacks.onEntriesChanged?.()
      callbacks.onCurrentChange?.(result.current)
      if (recordHistory) {
        pushHistory({ type: 'recent' })
      }
    } catch (err) {
      if (request !== searchRunId) return
      error.set(getErrorMessage(err))
    } finally {
      if (request === searchRunId) loading.set(false)
    }
  }

  const loadStarred = async (recordHistory = true) => {
    loading.set(true)
    clearFacetCache()
    error.set('')
    networkNotice.set('')
    invalidateSearchRun()
    const request = searchRunId
    searchRunning.set(false)
    try {
      const result = await listStarred(sortPayload())
      if (request !== searchRunId) return
      current.set(result.current)
      entries.set(mapNameLower(result.entries))
      callbacks.onEntriesChanged?.()
      callbacks.onCurrentChange?.(result.current)
      if (recordHistory) {
        pushHistory({ type: 'starred' })
      }
    } catch (err) {
      if (request !== searchRunId) return
      error.set(getErrorMessage(err))
    } finally {
      if (request === searchRunId) loading.set(false)
    }
  }

  const loadNetwork = async (
    recordHistory = true,
    options: { forceRefresh?: boolean } = {},
  ) => {
    loading.set(true)
    clearFacetCache()
    error.set('')
    networkNotice.set('')
    invalidateSearchRun()
    const request = searchRunId
    searchRunning.set(false)
    try {
      const mounts = await listMounts()
      if (request !== searchRunId) return
      partitions.set(mounts)
      const listedNetworkEntries = await listNetworkEntries(options.forceRefresh === true)
      if (request !== searchRunId) return
      const networkEntries = get(cloudEnabled)
        ? listedNetworkEntries
        : listedNetworkEntries.filter((entry) => !isCloudDirectoryPath(entry.path))
      // Finish asynchronous setup before publishing the location. Its UI
      // subscribers reset search state and can invalidate this request.
      await refreshNetworkNotice(networkEntries, () => request === searchRunId)
      if (request !== searchRunId) return
      current.set('Network')
      entries.set(sortExplorerEntriesInMemory(networkEntries, sortPayload()))
      callbacks.onEntriesChanged?.()
      callbacks.onCurrentChange?.('Network')
      if (recordHistory) {
        pushHistory({ type: 'network' })
      }
    } catch (err) {
      if (request !== searchRunId) return
      error.set(getErrorMessage(err))
    } finally {
      if (request === searchRunId) loading.set(false)
    }
  }

  const loadTrash = async (recordHistory = true) => {
    loading.set(true)
    clearFacetCache()
    error.set('')
    networkNotice.set('')
    invalidateSearchRun()
    const request = searchRunId
    searchRunning.set(false)
    try {
      const result = await listTrash(sortPayload())
      if (request !== searchRunId) return
      current.set('Trash')
      entries.set(mapNameLower(result.entries))
      callbacks.onEntriesChanged?.()
      callbacks.onCurrentChange?.('Wastebasket')
      if (recordHistory) {
        pushHistory({ type: 'trash' })
      }
    } catch (err) {
      if (request !== searchRunId) return
      error.set(getErrorMessage(err))
    } finally {
      if (request === searchRunId) loading.set(false)
    }
  }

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
      entries.set(sortExplorerEntriesInMemory(get(entries), sortPayload()))
    },
    getCurrentWhere: () => get(current),
    loadRecentForSort: () => loadRecent(false, true),
    loadStarredForSort: () => loadStarred(false),
    loadNetworkForSort: () => loadNetwork(false),
    loadTrashForSort: () => loadTrash(false),
    loadDirectoryForSort: async (where) => {
      if (isCloudDirectoryPath(where) || isGvfsPath(where)) {
        if (isGvfsPath(where)) {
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
      const newState = await toggleStarService(entry.path)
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
    const hadActiveSearch = activeSearchCancelId !== null || get(searchRunning)
    const hadDirectoryLoading = directoryRequest?.ownsLoading === true
    invalidateSearchRun()
    searchRunning.set(false)
    if (hadActiveSearch || hadDirectoryLoading) {
      loading.set(false)
    }
  }

  const clearSearchResults = () => {
    cancelSearch()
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

  const runSearch = createSearchSession({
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
          const networkEntries = await listNetworkEntries(forceNetworkRefresh)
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
      lastMountPaths = nextPaths

      if (currentMountRemoved) {
        error.set('Volume disconnected; returning to Home')
        void load(undefined)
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

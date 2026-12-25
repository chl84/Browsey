<script lang="ts">
  import CloudSaveStatus from '../components/CloudSaveStatus.svelte'
  // --- Imports -------------------------------------------------------------
  import { onMount, onDestroy, tick } from 'svelte'
  import ArchivePasswordModal from '../components/ArchivePasswordModal.svelte'
  import CloudExportModal from '../components/CloudExportModal.svelte'
  import ConfirmActionModal from '@/shared/ui/ConfirmActionModal.svelte'
  import { createEmptyTrashModal } from '../modals/emptyTrashModal'
  import { createRemoveBookmarkModal, formatRemoveBookmarkMessage } from '../modals/removeBookmarkModal'
  import { createUsbFormatModal } from '../modals/createUsbFormatModal'
  import { getErrorMessage } from '@/shared/lib/error'
  import { derived, get } from 'svelte/store'
  import { formatItems, formatSelectionLine, formatSize, parentPath } from '@/features/explorer/utils'
  import { createListState } from '@/features/explorer/state/list.store'
  import { ExplorerShell, useGridVirtualizer, createViewObservers } from '@/features/explorer/ui-shell'
  import { useExplorerData } from '@/features/explorer/hooks/useExplorerData'
  import { createColumnResize } from '@/features/explorer/hooks/createColumnResize'
  import { createColumnHeaderSizing } from '@/features/explorer/hooks/createColumnHeaderSizing'
  import { createExplorerShortcuts } from '@/features/explorer/hooks/createExplorerShortcuts'
  import { createBookmarkModal } from '@/features/explorer/hooks/createBookmarkModal'
  import { useExplorerDragDrop, createClipboard, createHistoryActions, createSelectionActions, createExplorerFileActions, useExplorerFileOps } from '@/features/explorer/file-ops'
  import { useExplorerInputHandlers } from '@/features/explorer/hooks/useExplorerInputHandlers'
  import { findVanishedEntries } from '@/features/explorer/helpers/vanishedEntries'
  import { useModalsController } from '@/features/explorer/hooks/useModalsController'
  import { addBookmark, removeBookmark } from '@/features/explorer/services/bookmarks.service'
  import { ejectDrive } from '@/features/explorer/services/drives.service'
  import FormatUsbModal from '@/features/explorer/components/FormatUsbModal.svelte'
  import { undoAction, redoAction } from '@/features/explorer/services/history.service'
  import { emptyTrash } from '@/features/explorer/services/trash.service'
  import type { Entry, Partition, SortField } from '@/features/explorer/model/types'
  import { toast, showToast } from '@/features/explorer/hooks/useToast'
  import {
    createContextActions,
    createContextMenus,
    createTextContextMenu,
    useContextMenuBlocker,
    useExplorerContextMenuOps,
    type CurrentView,
  } from '@/features/explorer/context'
  import { createSelectionBox, createSelectionPruner, selectedEntries } from '@/features/explorer/selection'
  import {
    createTopbarActions,
    createViewSwitchAnchor,
    useExplorerNavigation,
    useExplorerSearchSession,
  } from '@/features/explorer/navigation'
  import { loadDefaultView, storeDefaultView } from '@/features/explorer/services/settings.service'
  import { DEFAULT_SETTINGS } from '@/features/settings'
  import { createActivity } from '@/features/explorer/hooks/createActivity'
  import {
    DEFAULT_SHORTCUTS,
    loadShortcuts,
    matchesAnyShortcut,
    matchesShortcut,
    resetAllShortcuts,
    setShortcutBinding,
    type ShortcutBinding,
    type ShortcutCommandId,
  } from '@/features/shortcuts'
  import {
    clearBookmarks,
    clearCloudOpenCache,
    clearRecents,
    clearStars,
    clearThumbnailCache,
  } from '@/features/explorer/services/data.service'
  import { createNewFileTypeHint } from '@/features/explorer/hooks/createNewFileTypeHint'
  import { SettingsModal } from '@/features/settings'
  import { anyModalOpen as anyModalOpenStore } from '@/shared/ui/modalOpenState'
  import { createCheckDuplicatesModal } from '@/features/explorer/modals/checkDuplicatesModal'
  import { buildExplorerSelectionText, computeSelectionAnchorRepair } from './explorerPageDerived'
  import {
    createExplorerContextActionsDeps,
    createExplorerContextMenuOpsDeps,
    createExplorerDragDropDeps,
    createExplorerFileOpsDeps,
    createExplorerInputHandlersDeps,
    createExplorerModalsControllerDeps,
    createExplorerNavigationDeps,
  } from './explorerPageDeps'
  import { createExplorerSettingsModalProps } from './createExplorerSettingsModalProps'
  import { createExplorerShellProps, type ExplorerShellProps } from './createExplorerShellProps'
  import CloseWindowDialog from './CloseWindowDialog.svelte'
  import ExplorerPageOverlays from './ExplorerPageOverlays.svelte'
  import { useBookmarkModalFlow } from './useBookmarkModalFlow'
  import { useExplorerPageLifecycle } from './useExplorerPageLifecycle'
  import { useExplorerPageUiState } from './useExplorerPageUiState'
  import { useExplorerViewportLayout } from './useExplorerViewportLayout'
  import { createWheelZoom, DEFAULT_GRID_ZOOM_SIZE } from '../hooks/createWheelZoom'
  import { createZoomController } from '../hooks/createZoomController'
  import {
    activeSystemTheme,
    destroyThemeController,
    initializeThemeController,
    setThemeHighContrast,
    setThemeMode,
    themeMode,
  } from '../theme/themeController'
  import '@/features/explorer/ExplorerLayout.css'

  // --- Types --------------------------------------------------------------
  type ViewMode = 'list' | 'grid'

  /*
   * Temporary ownership boundaries (Phase 2 split plan):
   * - Keep this page as the composition root (DOM refs, top-level render, high-level orchestration).
   * - Prefer extracting pure prop/dependency assembly and page-only glue into pages/* helpers/hooks.
   * - Keep feature behavior inside existing feature hooks/services (navigation, file-ops, input, modals).
   */

  // --- Core UI state -------------------------------------------------------
  let sidebarCollapsed = false

  // Path / mode
  let pathInput = ''
  let mode: 'address' | 'filter' = 'address'
  let viewMode: ViewMode = 'list'
  let gridThumbSize = DEFAULT_GRID_ZOOM_SIZE
  let defaultViewPref: ViewMode = 'list'
  let inputFocused = false
  let filterActive = false
  let isSearchSessionEnabled = false

  // DOM refs & observers
  let rowsElRef: HTMLDivElement | null = null
  let gridElRef: HTMLDivElement | null = null
  let headerElRef: HTMLDivElement | null = null
  let pathInputEl: HTMLInputElement | null = null

  // --- Nav + bookmarks -----------------------------------------------------
  const places = [
    { label: 'Home', path: '~' },
    { label: 'Recent', path: '' },
    { label: 'Starred', path: '' },
    { label: 'Network', path: '' },
    { label: 'Wastebasket', path: 'trash://' },
  ]

  let bookmarks: { label: string; path: string }[] = []
  let partitions: Partition[] = []

  // Modals & dialogs
  const bookmarkModal = createBookmarkModal()
  let bookmarkModalOpen = false
  let bookmarkName = ''
  let bookmarkCandidate: Entry | null = null
  let bookmarkInputEl: HTMLInputElement | null = null
  let renameValue = ''
  let compressName = 'Archive'
  let cloudExportPaths: string[] = []
  let compressLevel = 6
  let newFolderName = 'New folder'
  let newFileName = ''
  let settingsOpen = false
  let aboutOpen = false
  let settingsInitialFilter = ''
  let thumbnailRefreshToken = 0
  let shortcutBindings: ShortcutBinding[] = DEFAULT_SHORTCUTS

  // Drag & clipboard
  const { store: bookmarkStore } = bookmarkModal
  let clipboardMode: 'copy' | 'cut' = 'copy'
  let clipboardPaths = new Set<string>()

  // View / navigation tracking
  let currentView: CurrentView = 'dir'
  let listedPathText = ''
  let hasShownCloudRefreshHint = false
  useContextMenuBlocker()

  // --- Helpers -------------------------------------------------------------
  const isEditableTarget = (target: EventTarget | null) => {
    if (!(target instanceof HTMLElement)) return false
    const tag = target.tagName.toLowerCase()
    return target.isContentEditable || tag === 'input' || tag === 'textarea' || tag === 'select'
  }
  const clipboard = createClipboard()
  const clipboardStore = clipboard.state
  const {
    contextMenu,
    blankMenu,
    openContextMenu,
    closeContextMenu,
    openBlankContextMenu,
    closeBlankContextMenu,
  } = createContextMenus()
  const selectionBox = createSelectionBox()
  const activityApi = createActivity({ onError: showToast })
  const activity = activityApi.activity
  const {
    open: textMenuOpen,
    x: textMenuX,
    y: textMenuY,
    target: textMenuTarget,
    readonly: textMenuReadonly,
    close: closeTextContextMenu,
    handleDocumentContextMenu,
  } = createTextContextMenu()
  const viewObservers = createViewObservers()
  const {
    hint: newFileTypeHint,
    scheduleLookup: scheduleNewFileTypeHintLookup,
    reset: resetNewFileTypeHint,
  } = createNewFileTypeHint()
  const pageUiState = useExplorerPageUiState({
    getSettingsOpen: () => settingsOpen,
    setSettingsOpen: (next) => {
      settingsOpen = next
    },
    setSettingsInitialFilter: (next) => {
      settingsInitialFilter = next
    },
    setAboutOpen: (next) => {
      aboutOpen = next
    },
  })
  const bookmarkModalFlow = useBookmarkModalFlow({
    bookmarkModal,
    getBookmarkInputEl: () => bookmarkInputEl,
    getBookmarks: () => bookmarks,
    setBookmarks: (next) => {
      bookmarks = next
    },
    addBookmarkToStore: (entry) => {
      bookmarksStore.update((list) => [...list, entry])
    },
    persistBookmark: (label, path) => {
      void addBookmark(label, path).catch((err) => {
        bookmarksStore.update((list) => list.filter((bookmark) => bookmark.path !== path))
        showToast(`Could not save the bookmark: ${getErrorMessage(err)}`)
      })
    },
    setModalUiState: ({ open, name, candidate }) => {
      bookmarkModalOpen = open
      bookmarkName = name
      bookmarkCandidate = candidate as Entry | null
    },
  })

  const fsLabel = (fs?: string) => {
    const kind = (fs ?? '').toLowerCase()
    if (kind === 'mtp') return 'MTP device'
    if (kind === 'sftp' || kind === 'ssh') return 'SFTP server'
    if (kind === 'smb' || kind === 'cifs') return 'SMB server'
    if (kind === 'nfs') return 'NFS server'
    if (kind === 'ftp' || kind === 'ftps') return 'FTP server'
    if (kind === 'dav' || kind === 'davs' || kind === 'webdav' || kind === 'webdavs') return 'WebDAV server'
    if (kind === 'afp') return 'AFP server'
    return 'network resource'
  }

  const isCloudPath = (path: string) => path.startsWith('rclone://')

  // --- Data + preferences --------------------------------------------------
  const explorer = useExplorerData({
    activityApi,
    onCurrentChange: (path) => {
      listedPathText = path
      // Arriving somewhere ends the search or filter that belonged to the last place.
      resetInputModeForNavigation(get(searchMode), path)
      if (isCloudPath(path)) {
        if (!hasShownCloudRefreshHint) {
          hasShownCloudRefreshHint = true
          showToast('Cloud folders use manual refresh (F5); live watch is not available yet', 2600)
        }
      }
    },
    onNamesSkipped: (count) => {
      showToast(count === 1
        ? '1 item is not shown because its name is not valid UTF-8. Rename it in a terminal to use it here.'
        : `${count} items are not shown because their names are not valid UTF-8. Rename them in a terminal to use them here.`)
    },
    onOpenEntry: (entry) => fileActions.open(entry),
  })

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
    confirmDelete,
    startDirPref,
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
    columnFilters,
    sortFieldPref,
    sortDirectionPref,
    sortField,
    sortDirection,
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
    setMountsPollPref,
    setDoubleClickMsPref,
    setLogLevelPref,
    setScrollbarWidthPref,
    setRclonePathPref,
    setShowHiddenPref,
    setHiddenFilesLastPref,
    setHighContrastPref,
    setFoldersFirstPref,
    setConfirmDeletePref,
    bookmarks: bookmarksStore,
    partitions: partitionsStore,
    filteredEntries,
    visibleEntries: filterSourceEntries,
    load: loadRaw,
    loadRecent: loadRecentRaw,
    loadStarred: loadStarredRaw,
    loadNetwork: loadNetworkRaw,
    loadTrash: loadTrashRaw,
    cancelSearch,
    clearSearchResults,
    runSearch,
    toggleMode,
    toggleShowHidden,
    toggleHiddenFilesLast,
    toggleHighContrast,
    toggleFoldersFirst,
    toggleConfirmDelete,
    setStartDirPref,
    changeSort,
    open,
    toggleStar,
    goBack: goBackRaw,
    goForward: goForwardRaw,
    loadBookmarks: _loadBookmarks,
    loadPartitions,
    loadSavedWidths: _loadSavedWidths,
    persistWidths,
    toggleColumnFilter,
    resetColumnFilter,
    columnFacets,
    columnFacetsLoading,
    ensureColumnFacets,
  } = explorer

  const selectionActive = selectionBox.active
  const selectionRect = selectionBox.rect
  const COLUMN_RESIZE_SAFETY_MARGIN_PX = 0

  function getListMaxWidth(): number | null {
    // Keep total column widths within the visible list area, including fixed layout overhead.
    const rowsEl = rowsElRef
    if (!rowsEl) return null
    const style = getComputedStyle(rowsEl)
    const paddingLeft = parseFloat(style.paddingLeft) || 0
    const paddingRight = parseFloat(style.paddingRight) || 0
    const visibleContentWidth = Math.max(0, rowsEl.clientWidth - paddingLeft - paddingRight)
    const currentColumns = get(cols)
    const columnsWidth = currentColumns.reduce((sum, col) => sum + col.width, 0)

    let layoutOverhead = 0
    if (headerElRef) {
      const measuredOverhead = headerElRef.scrollWidth - columnsWidth
      if (Number.isFinite(measuredOverhead) && measuredOverhead > 0) {
        layoutOverhead = measuredOverhead
      }
    }

    return Math.max(0, visibleContentWidth - layoutOverhead - COLUMN_RESIZE_SAFETY_MARGIN_PX)
  }

  function clampColumnsToListViewport(): boolean {
    const maxWidth = getListMaxWidth()
    if (maxWidth === null) return false

    const list = get(cols)
    const totalWidth = list.reduce((sum, col) => sum + col.width, 0)
    let overflow = totalWidth - maxWidth
    if (overflow <= 0) return false

    let changed = false
    const next = list.map((col) => ({ ...col }))
    for (let i = next.length - 1; i >= 0 && overflow > 0; i -= 1) {
      if (next[i].resizable === false) continue
      if (next[i].key === 'modified') continue
      const shrinkable = Math.max(0, next[i].width - next[i].min)
      if (shrinkable === 0) continue
      const shrink = Math.min(shrinkable, overflow)
      next[i].width -= shrink
      overflow -= shrink
      changed = true
    }

    if (!changed) return false
    cols.set(next)
    return true
  }

  const focusCurrentView = async () => {
    await tick()
    rowsElRef?.focus()
  }

  const isShortcut = (event: KeyboardEvent, commandId: ShortcutCommandId) => {
    return matchesShortcut(event, shortcutBindings, commandId)
  }

  const applyShortcutBindings = (next: ShortcutBinding[]) => {
    if (Array.isArray(next) && next.length > 0) {
      shortcutBindings = next
    }
  }

  const updateShortcutBinding = async (
    commandId: ShortcutCommandId,
    accelerator: string,
  ) => {
    const next = await setShortcutBinding(commandId, accelerator)
    applyShortcutBindings(next)
  }

  const listContentScrollTop = () => {
    return Math.max(0, rowsElRef?.scrollTop ?? 0)
  }

  let toggleViewModeInFlight = false
  let toggleViewModeRaf: number | null = null

  const cancelToggleViewModeRaf = () => {
    if (toggleViewModeRaf !== null) {
      cancelAnimationFrame(toggleViewModeRaf)
      toggleViewModeRaf = null
    }
  }

  const toggleViewMode = async (fromZoom = false, beforeSwitch?: () => void) => {
    if (toggleViewModeInFlight) return
    if (!fromZoom) zoomController.clearPending()
    toggleViewModeInFlight = true
    cancelToggleViewModeRaf()
    viewAnchor.capture({
      viewMode,
      rowsEl: rowsElRef,
      headerEl: headerElRef,
      gridEl: gridElRef,
      gridCols: getGridCols(),
    })
    const nextMode = viewMode === 'list' ? 'grid' : 'list'
    const switchingToList = nextMode === 'list'

    try {
      // Capture using the old geometry before a coalesced zoom changes it.
      beforeSwitch?.()
      if (switchingToList) {
        viewObservers.disconnectGrid()
      }

      viewMode = nextMode
      selectionBox.active.set(false)
      selectionBox.rect.set({ x: 0, y: 0, width: 0, height: 0 })

      if (switchingToList) {
        gridTotalHeight.set(0)
        await tick()
        scrollTop.set(listContentScrollTop())
        updateViewportHeight()
        recompute(get(filteredEntries))
        toggleViewModeRaf = requestAnimationFrame(() => {
          toggleViewModeRaf = null
          if (viewMode !== 'list') return
          scrollTop.set(listContentScrollTop())
          updateViewportHeight()
          recompute(get(filteredEntries))
          viewAnchor.scroll({
            viewMode,
            rowsEl: rowsElRef,
            headerEl: headerElRef,
            gridEl: gridElRef,
            gridCols: getGridCols(),
          })
        })
      } else {
        await tick()
        recomputeGrid()
        await tick()
        viewAnchor.scroll({
          viewMode,
          rowsEl: rowsElRef,
          headerEl: headerElRef,
          gridEl: gridElRef,
          gridCols: getGridCols(),
        })
      }
      void focusCurrentView()
    } finally {
      toggleViewModeInFlight = false
    }
  }

  // --- Extraction seam: view state + metrics + navigation/search assembly --
  // --- List/grid derived state & handlers ---------------------------------
  const {
    selected,
    anchorIndex,
    caretIndex,
    rowHeight,
    setRowHeight,
    viewportHeight,
    scrollTop,
    rowsEl: rowsElStore,
    headerEl: headerElStore,
    totalHeight,
    visibleEntries,
    start,
    offsetY,
    updateViewportHeight,
    handleResize: handleListResize,
    handleRowsScroll,
    handleRowsKeydown,
    handleRowsClick,
    handleRowClick,
    resetScrollPosition,
    recompute,
  } = createListState()

  $: rowsElStore.set(viewMode === 'list' ? rowsElRef : null)
  $: headerElStore.set(viewMode === 'list' ? headerElRef : null)
  $: {
    gridElRef = viewMode === 'grid' ? rowsElRef : null
    if (viewMode !== 'grid') {
      viewObservers.disconnectGrid()
    }
  }

  let rowsKeydownHandler: ((event: KeyboardEvent) => void) | null = null
  let rowSelectionHandler: ((entry: Entry, absoluteIndex: number, event: MouseEvent) => void) | null = null
  $: rowsKeydownHandler = handleRowsKeydown($filteredEntries)
  $: rowSelectionHandler = handleRowClick($filteredEntries)

  $: bookmarks = $bookmarksStore
  $: partitions = $partitionsStore
  $: {
    const state = $clipboardStore
    clipboardMode = state.mode
    clipboardPaths = state.paths
  }
  $: {
    const state = $bookmarkStore
    bookmarkModalFlow.syncFromStoreState(state)
  }
  let gridCardWidth = 120
  let gridRowHeight = 126
  let gridGap = 8
  const GRID_OVERSCAN = 8

  const viewAnchor = createViewSwitchAnchor({
    filteredEntries,
    rowHeight: get(rowHeight),
    gridRowHeight,
    gridGap,
  })

  const gridConfig = {
    cardWidth: gridCardWidth,
    rowHeight: gridRowHeight,
    gap: gridGap,
    overscan: GRID_OVERSCAN,
  }

  const {
    gridCols: _gridCols,
    getGridCols,
    gridTotalHeight,
    handleGridScroll,
    recomputeGrid,
    ensureGridVisible,
  } = useGridVirtualizer({
    getEntries: () => get(filteredEntries),
    getViewMode: () => viewMode,
    getGridEl: () => gridElRef,
    start,
    offsetY,
    totalHeight,
    visibleEntries,
    config: gridConfig,
  })

  const viewportLayout = useExplorerViewportLayout({
    getViewMode: () => viewMode,
    getGridThumbSize: () => gridThumbSize,
    setSidebarCollapsed: (collapsed) => {
      sidebarCollapsed = collapsed
    },
    listResize: handleListResize,
    recomputeGrid,
    setDensityMetrics: ({ rowHeight: nextRowHeight, gridGap: nextGridGap, gridCardWidth: nextGridCardWidth, gridRowHeight: nextGridRowHeight }) => {
      setRowHeight(nextRowHeight)
      gridGap = nextGridGap
      gridCardWidth = nextGridCardWidth
      gridRowHeight = nextGridRowHeight
      gridConfig.gap = nextGridGap
      gridConfig.cardWidth = nextGridCardWidth
      gridConfig.rowHeight = nextGridRowHeight
    },
    recreateViewAnchor: ({ rowHeight: nextRowHeight, gridGap: nextGridGap, gridRowHeight: nextGridRowHeight }) => {
      viewAnchor.setMetrics({
        rowHeight: nextRowHeight,
        gridRowHeight: nextGridRowHeight,
        gridGap: nextGridGap,
      })
    },
    getFilteredEntries: () => get(filteredEntries),
    getVisibleEntries: () => get(visibleEntries),
    getGridTotalHeight: () => get(gridTotalHeight),
    getTotalHeight: () => get(totalHeight),
    getRowsEl: () => rowsElRef,
    getGridEl: () => gridElRef,
    updateViewportHeight,
    recomputeList: (entriesList) => recompute(entriesList as Entry[]),
  })

  const zoomController = createZoomController({
    getState: () => ({ viewMode, size: gridThumbSize }),
    isBlocked: () => get(anyModalOpenStore),
    onError: error => showToast(`Zoom failed: ${getErrorMessage(error)}`),
    apply: async next => {
      if (next.viewMode !== viewMode) {
        await toggleViewMode(true, () => {
          gridThumbSize = next.size
          viewportLayout.applyDensityMetrics({ recompute: false })
        })
      } else {
        viewAnchor.capture({ viewMode, rowsEl: rowsElRef, headerEl: headerElRef, gridEl: gridElRef, gridCols: getGridCols() })
        gridThumbSize = next.size
        viewportLayout.applyDensityMetrics({ recompute: false })
        // Calculate the final visible window against the new geometry before
        // publishing it. Restore scroll only after the new spacer is committed,
        // so the browser cannot clamp it against the previous content height.
        const targetTop = recomputeGrid((gridCols, viewport) => viewAnchor.takeScrollTarget({ viewMode, gridCols, viewport }))
        await tick()
        if (targetTop !== undefined) gridElRef?.scrollTo({ top: targetTop, behavior: 'auto' })
      }
    },
  })
  const handleZoomWheel = createWheelZoom(zoomController.step, () => get(anyModalOpenStore))
  const handleListingWheel = (event: WheelEvent) => {
    if (!handleZoomWheel(event)) handleWheelCombined(event)
  }

  $: viewportLayout.applyDensityClass($density)
  $: {
    $density
    viewportLayout.applyDensityMetrics()
  }
  $: {
    bookmarkModalFlow.syncDraftNameToModal(bookmarkModalOpen, bookmarkName)
  }

  // Only a folder being listed holds sidebar clicks back. A search can be left any time.
  const folderLoading = derived([loading, searchRunning], ([isLoading, searching]) => isLoading && !searching)
  const navigation = useExplorerNavigation(createExplorerNavigationDeps({
    current,
    loading: folderLoading,
    filteredEntries,
    selected,
    anchorIndex,
    caretIndex,
    rowHeight,
    gridTotalHeight,
    getViewMode: () => viewMode,
    getRowsEl: () => rowsElRef,
    getHeaderEl: () => headerElRef,
    getGridEl: () => gridElRef,
    getGridCols,
    getGridRowHeight: () => gridRowHeight,
    getGridGap: () => gridGap,
    resetScrollPosition,
    loadRaw: (path, opts) => loadRaw(path, opts),
    loadRecentRaw: (recordHistory, applySort) => loadRecentRaw(recordHistory, applySort),
    loadStarredRaw: (recordHistory) => loadStarredRaw(recordHistory),
    loadNetworkRaw: (recordHistory, opts) => loadNetworkRaw(recordHistory, opts),
    loadTrashRaw: (recordHistory) => loadTrashRaw(recordHistory),
    goBackRaw: () => goBackRaw(),
    goForwardRaw: () => goForwardRaw(),
    open: (entry) => open(entry),
    loadPartitions: (opts) => loadPartitions(opts),
    showToast,
    setPathInput: (value) => {
      pathInput = value
    },
  }))
  const {
    viewFromPath,
    loadDir,
    openItemLocation,
    loadRecent,
    loadStarred,
    loadNetwork,
    loadTrash,
    goBack,
    goForward,
    goToPath,
    loadDirIfIdle,
    openPartition,
    handlePlace,
  } = navigation
  $: currentView = viewFromPath($current)
  $: {
    $folderLoading
    navigation.flushPendingNavigation()
  }
  $: {
    $current
    navigation.dropPendingNavIfCurrent()
  }

  const searchSession = useExplorerSearchSession({
    getCurrentPath: () => listedPathText,
    getPathInput: () => pathInput,
    setPathInput: (value) => {
      pathInput = value
    },
    blurPathInput: () => {
      pathInputEl?.blur()
    },
    setMode: (next) => {
      mode = next
    },
    getMode: () => mode,
    isSearchSessionEnabled: () => isSearchSessionEnabled,
    canUseSearch: () => currentView === 'dir',
    clearSearchResults,
    setSearchMode: (value) => searchMode.set(value),
    setFilterValue: (value) => filter.set(value),
    toggleMode: (enabled, opts) => toggleMode(enabled, opts),
    goToPath: (path) => goToPath(path),
    runSearch: (query) => runSearch(query),
  })
  const {
    transitionToAddressMode,
    transitionToFilterMode,
    setSearchModeState,
    submitPath,
    submitSearch,
    enterAddressMode,
    syncSearchSessionWithInput,
    resetInputModeForNavigation,
  } = searchSession

  $: {
    isSearchSessionEnabled = $searchMode
  }

  $: {
    filterActive = mode === 'filter' && pathInput.length > 0
    if (mode === 'filter') {
      filter.set(pathInput)
    }
  }

  $: syncSearchSessionWithInput(pathInput, isSearchSessionEnabled)

  const { startResize } = createColumnResize(cols, persistWidths, getListMaxWidth)
  const columnHeaderSizing = createColumnHeaderSizing(cols)
  const handleColumnResize = (index: number, event: PointerEvent | KeyboardEvent) => {
    columnHeaderSizing.measure()
    startResize(index, event)
  }
  $: columnHeaderSizing.observe(viewMode === 'list' ? headerElRef : null)

  $: {
    $cols
    if (viewMode === 'list' && rowsElRef && headerElRef) {
      clampColumnsToListViewport()
    }
  }

  let selectionText = ''

  $: {
    selectionText = buildExplorerSelectionText({
      entries: $filteredEntries,
      selectedPaths: $selected,
      filterValue: $filter,
      filteredCount: $filteredEntries.length,
      formatSelectionLine,
    })
  }

  // Results arrive in parts, so compare them with the earlier listing when they are complete.
  const pruneSelection = createSelectionPruner(selected)
  $: if (!$searchRunning) pruneSelection($entries)

  // Re-anchor keyboard navigation after returning to a view so arrows start from the selected item.
  $: {
    const repair = computeSelectionAnchorRepair({
      list: $filteredEntries,
      selectedPaths: $selected,
      anchorIndex: $anchorIndex,
      caretIndex: $caretIndex,
    })
    if (repair) {
      if (repair.nextAnchorIndex !== null) anchorIndex.set(repair.nextAnchorIndex)
      if (repair.nextCaretIndex !== null) caretIndex.set(repair.nextCaretIndex)
    }
  }

  const ariaSort = (field: SortField) =>
    $sortField === field ? ($sortDirection === 'asc' ? 'ascending' : 'descending') : 'none'

  const isHidden = (entry: Entry) => entry.hidden === true || entry.name.startsWith('.')

  // --- UI sizing & viewport updates ---------------------------------------
  const handleResize = () => viewportLayout.handleResize()

  // --- Path input focus/blur ----------------------------------------------
  const handleInputFocus = () => {
    inputFocused = true
  }

  const handleInputBlur = () => {
    inputFocused = false
    // The breadcrumbs name the listed folder, also after an address that did not open.
    // The text menu and another window only borrow the focus.
    if (mode === 'address' && !isSearchSessionEnabled && !get(textMenuOpen) && document.hasFocus()) {
      pathInput = listedPathText
    }
  }

  const focusPathInput = () => {
    if (pathInputEl) {
      pathInputEl.focus()
      pathInputEl.select()
    }
  }

  const blurPathInput = () => {
    pathInputEl?.blur()
  }

  const { handleTopbarAction, handleTopbarViewModeChange } = createTopbarActions({
    openSettings: (initialFilter) => pageUiState.openSettings(initialFilter),
    isSearchMode: () => isSearchSessionEnabled,
    setSearchMode: setSearchModeState,
    focusPathInput,
    toggleShowHidden: () => toggleShowHidden(),
    openAbout: pageUiState.openAbout,
    refresh: () => reloadCurrent(),
    getViewMode: () => viewMode,
    toggleViewMode: () => toggleViewMode(),
  })

  const navigateToBreadcrumb = async (path: string) => {
    if (currentView !== 'dir') {
      return
    }
    await goToPath(path)
  }

  const historyActions = createHistoryActions({
    undo: undoAction,
    redo: redoAction,
    refresh: () => reloadCurrent(),
    showToast,
  })
  const shortcuts = createExplorerShortcuts({
    isBookmarkModalOpen: () => get(bookmarkStore).open,
    isShortcut,
    currentView: () => currentView,
    getMode: () => mode,
    isInputFocused: () => inputFocused,
    getPathInput: () => pathInput,
    setPathInput: (value) => { pathInput = value },
    getCurrentPath: () => listedPathText,
    isSearchSessionEnabled: () => isSearchSessionEnabled,
    setSearchMode: setSearchModeState,
    focusPath: focusPathInput,
    transitionToFilterMode, transitionToAddressMode, enterAddressMode,
    getSelectedPaths: () => selectedEntries(get(filteredEntries), get(selected)).map(entry => entry.path),
    getEntries: () => get(entries),
    openBookmarkModal: async (entry) => openBookmarkModal(entry),
    goBack, goForward,
    fileActions: () => fileActions,
    reloadCurrent: () => reloadCurrent(),
    toggleViewMode, toggleShowHidden,
    undo: historyActions.undo,
    redo: historyActions.redo,
    toggleSettings: pageUiState.toggleSettings,
  })
  const { handleGlobalKeydown } = shortcuts

  $: {
    if (viewMode === 'list') {
      // Recompute virtualization when viewport or scroll changes.
      $viewportHeight
      $scrollTop
      recompute($filteredEntries)
    } else {
      // Ensure grid virtualization reruns when entry set changes.
      $filteredEntries
      recomputeGrid()
    }
  }

  $: {
    if (rowsElRef && viewMode === 'list') {
      viewObservers.setupRows(rowsElRef, updateViewportHeight)
      updateViewportHeight()
    }
  }

  $: {
    if (gridElRef && viewMode === 'grid') {
      viewObservers.setupGrid(gridElRef, viewMode, recomputeGrid)
      recomputeGrid()
    }
  }

  // --- Lifecycle: global listeners ---------------------------------------

  const { openBookmarkModal, closeBookmarkModal, confirmBookmark } = bookmarkModalFlow

  const reloadCurrent = async () => {
    if (currentView === 'recent') {
      await loadRecent(false, false, { resetScroll: false })
      return
    }
    if (currentView === 'starred') {
      await loadStarred(false, { resetScroll: false })
      return
    }
    if (currentView === 'network') {
      await loadNetwork(false, { resetScroll: false, forceRefresh: true })
      return
    }
    if (currentView === 'trash') {
      await loadTrash(false, { resetScroll: false })
      return
    }
    if (isSearchSessionEnabled) void dropVanishedResults()
    await loadRaw($current, { recordHistory: false, forceRefresh: true })
  }

  // Repeating a search can take a while. Do not offer files until then that the
  // user just deleted, moved or renamed.
  const dropVanishedResults = async () => {
    const paths = get(selected)
    const vanished = await findVanishedEntries(get(entries).filter((entry) => paths.has(entry.path)))
    if (vanished.size > 0) entries.update((list) => list.filter((entry) => !vanished.has(entry.path)))
  }

  const emptyTrashModal = createEmptyTrashModal({
    emptyTrash,
    isTrashView: () => currentView === 'trash',
    refresh: async () => {
      await reloadCurrent()
      // Listing loaders expose failures through their error store rather
      // than rejecting. Keep refresh failure distinct from deletion failure.
      if (get(error)) throw new Error(get(error))
    },
    showToast,
  })
  const emptyTrashState = emptyTrashModal.state

  const clearThumbnailCacheFromSettings = async () => {
    try {
      const result = await clearThumbnailCache()
      thumbnailRefreshToken += 1
      await reloadCurrent()
      if (result.removed_files > 0) {
        showToast(
          `Cleared thumbnail cache: ${result.removed_files} file${result.removed_files === 1 ? '' : 's'} (${formatSize(result.removed_bytes)})`,
          2200,
        )
      } else {
        showToast('Thumbnail cache already empty', 1800)
      }
    } catch (err) {
      const msg = getErrorMessage(err)
      showToast(`Clear thumbnail cache failed: ${msg}`)
      throw err
    }
  }

  const clearCloudOpenCacheFromSettings = async () => {
    try {
      const result = await clearCloudOpenCache()
      if (result.removed_files > 0) {
        showToast(
          `Cleared cloud file cache: ${result.removed_files} file${result.removed_files === 1 ? '' : 's'} (${formatSize(result.removed_bytes)})`,
          2200,
        )
      } else {
        showToast('Cloud file cache already empty', 1800)
      }
    } catch (err) {
      const msg = getErrorMessage(err)
      showToast(`Clear cloud file cache failed: ${msg}`)
      throw err
    }
  }

  const clearStarsFromSettings = async () => {
    try {
      const removed = await clearStars()
      entries.update((list) =>
        list.map((entry) => (entry.starred ? { ...entry, starred: false } : entry)),
      )
      if (currentView === 'starred') {
        await loadStarred(false, { resetScroll: false })
      }
      if (removed > 0) {
        showToast(`Cleared ${removed} star${removed === 1 ? '' : 's'}`, 1800)
      } else {
        showToast('No stars to clear', 1600)
      }
    } catch (err) {
      const msg = getErrorMessage(err)
      showToast(`Clear stars failed: ${msg}`)
      throw err
    }
  }

  const clearBookmarksFromSettings = async () => {
    try {
      const removed = await clearBookmarks()
      bookmarksStore.set([])
      if (removed > 0) {
        showToast(`Cleared ${removed} bookmark${removed === 1 ? '' : 's'}`, 1800)
      } else {
        showToast('No bookmarks to clear', 1600)
      }
    } catch (err) {
      const msg = getErrorMessage(err)
      showToast(`Clear bookmarks failed: ${msg}`)
      throw err
    }
  }

  const clearRecentsFromSettings = async () => {
    try {
      const removed = await clearRecents()
      if (currentView === 'recent') {
        await loadRecent(false, false, { resetScroll: false })
      }
      if (removed > 0) {
        showToast(`Cleared ${removed} recent item${removed === 1 ? '' : 's'}`, 1800)
      } else {
        showToast('No recents to clear', 1600)
      }
    } catch (err) {
      const msg = getErrorMessage(err)
      showToast(`Clear recents failed: ${msg}`)
      throw err
    }
  }

  // --- Extraction seam: file ops / modals / context / input wiring --------
  const checkDuplicatesModal = createCheckDuplicatesModal({ parentPath })
  const checkDuplicatesState = checkDuplicatesModal.state
  const fileOps = useExplorerFileOps(createExplorerFileOpsDeps({
    currentView: () => currentView,
    getCurrentPath: () => get(current),
    clipboardMode: () => clipboardMode,
    setClipboardPaths: (paths) => {
      clipboardPaths = paths
    },
    shouldOpenDestAfterExtract: () => get(openDestAfterExtract),
    loadPath: (path, opts) => loadRaw(path, opts),
    reloadCurrent: async () => {
      await reloadCurrent()
      const message = get(error)
      if (message) throw new Error(message)
    },
    getDuplicateScanInput: () => {
      const state = get(checkDuplicatesState)
      return {
        target: state.target,
        searchRoot: state.searchRoot,
        scanning: state.scanning,
      }
    },
    duplicateModalStart: () => checkDuplicatesModal.startScan(),
    duplicateModalSetProgress: (percent, label) => checkDuplicatesModal.setProgress(percent, label),
    duplicateModalFinish: (paths) => checkDuplicatesModal.finishScan(paths),
    duplicateModalFail: (error) => checkDuplicatesModal.failScan(error),
    duplicateModalStop: () => checkDuplicatesModal.stopScan(),
    duplicateModalClose: () => checkDuplicatesModal.close(),
    showToast,
    activityApi,
  }))
  const {
    pasteBusy,
    conflictModalOpen,
    conflictList,
    computeDirStats,
    abortDirStats,
    pasteIntoCurrent,
    handlePasteOrMove,
    resolveConflicts,
    canExtractPaths,
    extractEntries,
    stopDuplicateScan,
    closeCheckDuplicatesModal,
    searchCheckDuplicates,
    cancelConflicts,
  } = fileOps
  const archivePasswordState = fileOps.archivePasswordModal.state
  let isSelectionDeleting = () => false
  const {
    deleteModal,
    deleteState,
    openWithModal,
    openWithState,
    propertiesModal,
    propertiesState,
    renameModal,
    renameState,
    advancedRenameModal,
    advancedRenameState,
    newFileModal,
    newFileState,
    newFolderModal,
    newFolderState,
    compressModal,
    compressState,
    actions: modalActions,
  } = useModalsController(createExplorerModalsControllerDeps({
    activityApi,
    reloadCurrent,
    onHiddenChanged: async (updates) => {
      const changed = new Map(updates.map(update => [update.path, update.entry]))
      selected.update(paths => new Set([...paths].map(path => changed.get(path)?.path ?? path)))
      entries.update(list => list.map(entry => changed.get(entry.path) ?? entry))
      await reloadCurrent()
      const message = get(error)
      if (message) throw new Error(message)
    },
    showToast,
    getCurrentPath: () => get(current),
    loadPath: (path, opts) => loadRaw(path, opts),
    parentPath,
    isDeletionBusy: () => isSelectionDeleting(),
    checkDuplicatesModal,
    computeDirStats,
  }))

  $: if ($newFileState.open) {
    scheduleNewFileTypeHintLookup(newFileName)
  } else {
    resetNewFileTypeHint()
  }

  let clearPendingOpenCandidate = () => {}

  const selectionActions = createSelectionActions({
    clipboard,
    activityApi,
    currentView: () => currentView,
    getCurrentPath: () => get(current),
    confirmDeleteEnabled: () => get(explorer.confirmDelete),
    confirmDelete: modalActions.confirmDelete,
    isDeletionBusy: () => deleteModal.isDeleting(),
    reloadCurrent,
    showToast,
  })
  isSelectionDeleting = () => selectionActions.isDeleting()

  const fileActions = createExplorerFileActions({
    selectionActions, activityApi,
    currentView: () => currentView,
    getCurrentPath: () => get(current),
    getSelected: () => get(selected),
    getFilteredEntries: () => get(filteredEntries),
    pasteIntoCurrent,
    startRename: (entry) => { renameValue = entry.name; renameModal.open(entry) },
    openProperties: propertiesModal.open,
    setSelection: (paths, anchor, caret) => {
      selected.set(paths)
      anchorIndex.set(anchor)
      caretIndex.set(caret)
    },
    showToast,
  })

  const contextActions = createContextActions(createExplorerContextActionsDeps({
    getSelectedPaths: () => Array.from($selected),
    getSelectedSet: () => $selected,
    getFilteredEntries: () => $filteredEntries,
    currentView: () => currentView,
    reloadCurrent,
    clipboard,
    selectionActions,
    showToast,
    openWith: (entry) => modalActions.openWith(entry),
    openCompress: (entries) => {
      compressName = modalActions.openCompress(entries, get(archiveName))
      compressLevel = get(archiveLevel)
    },
    openCheckDuplicates: (entry) => {
      modalActions.openCheckDuplicates(entry)
    },
    extractEntries: (entries) => extractEntries(entries),
    prepareExternalCopy: (entries) => { cloudExportPaths = entries.map((entry) => entry.path) },
    startRename: (entry) => {
      renameValue = entry.name
      modalActions.startRename(entry)
    },
    startAdvancedRename: (entries) => {
      advancedRenameModal.open(entries)
    },
    openProperties: (entries) => {
      void modalActions.openProperties(entries)
    },
    openLocation: (entry) => {
      void openItemLocation(entry.path)
    },
  }))
  const contextMenuOps = useExplorerContextMenuOps(createExplorerContextMenuOpsDeps({
    currentView: () => currentView,
    isSearchSessionEnabled: () => isSearchSessionEnabled,
    shortcutBindings: () => shortcutBindings,
    getCurrentPath: () => get(current),
    getContextMenuEntry: () => get(contextMenu).entry,
    getClipboardPathCount: () => clipboardPaths.size,
    getSelectedSet: () => get(selected),
    getFilteredEntries: () => get(filteredEntries),
    setSelection: (paths, anchor, caret) => {
      selected.set(paths)
      anchorIndex.set(anchor)
      caretIndex.set(caret)
    },
    openContextMenu,
    closeContextMenu,
    openBlankContextMenu,
    closeBlankContextMenu,
    loadNetwork,
    openPartition,
    loadPartitions,
    pasteIntoCurrent,
    openNewFolderModal: () => {
      newFolderName = newFolderModal.open()
    },
    openNewFileModal: () => {
      newFileName = newFileModal.open()
    },
    openAdvancedRename: (entries) => {
      advancedRenameModal.open(entries)
    },
    startRename: (entry) => {
      renameValue = entry.name
      modalActions.startRename(entry)
    },
    contextActions,
    showToast,
    onBeforeRowContextMenu: () => {
      clearPendingOpenCandidate()
    },
  }))
  const {
    handleRowContextMenu,
    handleBlankContextMenu,
    handleBlankContextAction,
    handleContextSelect,
  } = contextMenuOps

  const copyCheckDuplicatesList = async () => {
    const list = $checkDuplicatesState.duplicates
    if (list.length === 0) return
    const payload = list.join('\n')
    try {
      await navigator.clipboard.writeText(payload)
      showToast('Duplicate list copied', 1500)
      return
    } catch {
      // Fallback for environments with blocked clipboard API.
    }

    try {
      const ta = document.createElement('textarea')
      ta.value = payload
      ta.setAttribute('readonly', 'true')
      ta.style.position = 'fixed'
      ta.style.left = '-9999px'
      ta.style.top = '0'
      document.body.appendChild(ta)
      try {
        ta.select()
        if (!document.execCommand('copy')) {
          throw new Error('copy command failed')
        }
      } finally {
        ta.remove()
      }
      showToast('Duplicate list copied', 1500)
    } catch (err) {
      const msg = getErrorMessage(err)
      showToast(`Copy failed: ${msg}`)
    }
  }

  const dragDropDeps = createExplorerDragDropDeps({
    currentView: () => currentView,
    currentPath: () => get(current),
    getSelectedSet: () => get(selected),
    getEntries: () => get(filteredEntries),
    handleTrashDrop: selectionActions.trashDropped,
    loadDir: (path: string) => loadDir(path),
    isBlocked: () => get(anyModalOpenStore) || get(loading),
    isSearchActive: () => isSearchSessionEnabled,
    handlePasteOrMove,
    showToast,
  })

  const {
    dragState,
    dragAction,
    dragGhostVisible,
    dragTargetPath,
    dragPathsLength,
    dragging,
    startNativeDrop,
    stopNativeDrop,
    handleRowDragStart,
    handleRowDragEnd,
    handleRowDragEnter,
    handleRowDragOver,
    handleRowDrop,
    handleRowDragLeave,
    handleBreadcrumbDragOver,
    handleBreadcrumbDragLeave,
    handleBreadcrumbDrop,
    handleBookmarkDragOver,
    handleBookmarkDragLeave,
    handleBookmarkDrop,
  } = useExplorerDragDrop(dragDropDeps)

  const inputHandlerDeps = createExplorerInputHandlersDeps({
    getViewMode: () => viewMode,
    getMode: () => mode,
    setPathInput: (value) => {
      pathInput = value
    },
    getPathInput: () => pathInput,
    isInputFocused: () => inputFocused,
    getCurrentPath: () => listedPathText,
    isSearchSessionEnabled: () => isSearchSessionEnabled,
    getRowsEl: () => rowsElRef,
    getHeaderEl: () => headerElRef,
    getFilteredEntries: () => get(filteredEntries),
    getSelected: () => get(selected),
    setSelected: (next) => {
      selected.set(next)
    },
    getAnchorIndex: () => get(anchorIndex),
    setAnchorIndex: (next) => {
      anchorIndex.set(next)
    },
    getCaretIndex: () => get(caretIndex),
    setCaretIndex: (next) => {
      caretIndex.set(next)
    },
    getRowHeight: () => get(rowHeight),
    getDoubleClickMs: () => get(doubleClickMs),
    isEditableTarget,
    hasAppShortcut: (event) => matchesAnyShortcut(event, shortcutBindings),
    handleGlobalKeydown,
    transitionToAddressMode,
    blurPathInput,
    ensureGridVisible,
    getRowsKeydownHandler: () => rowsKeydownHandler,
    getRowSelectionHandler: () => rowSelectionHandler,
    selectionBox,
    getGridCols,
    getGridCardWidth: () => gridCardWidth,
    getGridRowHeight: () => gridRowHeight,
    getGridGap: () => gridGap,
    handleRowsScroll,
    handleGridScroll,
    handleRowsClick,
    currentView: () => currentView,
    loadDir: (path) => loadDir(path),
    openPartition: (path) => openPartition(path),
    canExtractPaths,
    extractEntries,
    open,
    showToast,
    isBlockingModalOpen: () => get(anyModalOpenStore),
    isContextMenuOpen: () => get(contextMenu).open,
    closeContextMenu,
    isBlankMenuOpen: () => get(blankMenu).open,
    closeBlankContextMenu,
    suppressHoverMs: 150,
  })
  const inputHandlers = useExplorerInputHandlers(inputHandlerDeps)
  const {
    handleDocumentKeydown,
    handleOpenEntry,
    handleRowClickWithOpen,
    handleRowsMouseDown,
    handleRowsScrollCombined,
    handleRowsKeydownCombined,
    handleWheelCombined,
    handleRowsClickSafe,
    clearPendingOpenCandidate: clearPendingOpenCandidateHandler,
    cleanupScrollHover,
  } = inputHandlers
  clearPendingOpenCandidate = clearPendingOpenCandidateHandler

  const closeRenameModal = () => {
    renameModal.close()
    renameValue = ''
  }

  const closeNewFolderModal = () => {
    newFolderModal.close()
  }

  const closeNewFileModal = () => {
    newFileModal.close()
  }

  const confirmNewFolder = async () => {
    const base = get(current)
    const created = await newFolderModal.confirm(newFolderName)
    if (!created || get(current) !== base) return
    fileActions.selectCreated(created)
    await tick()
    // Focus the stable collection; the new row may still await cloud refresh
    // or be outside the virtualized viewport. Enter opens the selected path.
    if (get(current) === base && get(selected).has(created) && !get(anyModalOpenStore)) {
      rowsElRef?.focus()
    }
  }

  const confirmNewFile = async () => {
    const created = await newFileModal.confirm(newFileName)
    fileActions.selectCreated(created)
  }

  const confirmRename = async (name: string) => {
    await renameModal.confirm(name)
  }

  const closeCompress = () => {
    compressModal.close()
  }

  const confirmCompress = async (name: string, level: number, password?: string) => {
    await compressModal.confirm(name, level, password)
  }

  const handleSidebarBookmarkSelect = (path: string) => {
    void loadDirIfIdle(path)
  }

  const removeBookmarkModal = createRemoveBookmarkModal({
    removeBookmark,
    onRemoved: (path) => {
      bookmarksStore.update((list) => list.filter((b) => b.path !== path))
    },
    showToast,
  })
  const removeBookmarkState = removeBookmarkModal.state

  const handleSidebarRemoveBookmark = (path: string) => {
    const existing = get(bookmarksStore).find((b) => b.path === path)
    removeBookmarkModal.open(existing ?? { label: path, path })
  }

  const handleSidebarPartitionSelect = (path: string) => {
    void openPartition(path)
  }

  const handleSidebarPartitionEject = async (path: string) => {
    try {
      await ejectDrive(path)
      partitionsStore.update((list) =>
        list.filter((p) => p.path.trim().toUpperCase() !== path.trim().toUpperCase())
      )
      showToast(`Ejected ${path}`)
      await loadPartitions({ forceNetworkRefresh: true })
    } catch (err) {
      showToast(`Eject failed: ${getErrorMessage(err)}`)
    }
  }

  const usbFormatModal = createUsbFormatModal({
    loadPartitions, reloadCurrent, openPath: handleSidebarPartitionSelect, showToast,
  })
  const usbFormatState = usbFormatModal.state
  const handleSidebarPartitionFormat = usbFormatModal.open

  let closeDialog: CloseWindowDialog
  const askBeforeClosing = () => {
    const work = [
      ...(get(pasteBusy) ? ['Copying or moving files'] : []),
      ...(selectionActions.isDeleting() || deleteModal.isDeleting() ? ['Deleting files'] : []),
    ]
    if (work.length > 0) closeDialog.ask(work)
    return work.length > 0
  }

  const handleSettingsDefaultViewChange = (val: 'list' | 'grid') => {
    viewMode = val
    defaultViewPref = val
    void storeDefaultView(val)
  }

  const restoreSettingsDefaults = async () => {
    const defaults = DEFAULT_SETTINGS
    handleSettingsDefaultViewChange(defaults.defaultView)
    setShowHiddenPref(defaults.showHidden)
    setHiddenFilesLastPref(defaults.hiddenFilesLast)
    setFoldersFirstPref(defaults.foldersFirst)
    setConfirmDeletePref(defaults.confirmDelete)
    setStartDirPref(defaults.startDir)
    await setSortFieldPref(defaults.sortField)
    await setSortDirectionPref(defaults.sortDirection)
    setDensityPref(defaults.density)
    await setThemeMode(defaults.themeMode)
    setArchiveNamePref(defaults.archiveName)
    setArchiveLevelPref(defaults.archiveLevel)
    setOpenDestAfterExtractPref(defaults.openDestAfterExtract)
    setVideoThumbsPref(defaults.videoThumbs)
    setCloudThumbsPref(defaults.cloudThumbs)
    await setCloudEnabledPref(defaults.cloudEnabled)
    setHardwareAccelerationPref(defaults.hardwareAcceleration)
    setFfmpegPathPref(defaults.ffmpegPath)
    setThumbCachePref(defaults.thumbCacheMb)
    setMountsPollPref(defaults.mountsPollMs)
    setDoubleClickMsPref(defaults.doubleClickMs)
    setLogLevelPref(defaults.logLevel)
    setHighContrastPref(defaults.highContrast)
    setScrollbarWidthPref(defaults.scrollbarWidth)
    setRclonePathPref(defaults.rclonePath)
    shortcutBindings = await resetAllShortcuts()
  }

  // --- Extraction seam: ExplorerShell prop assembly (Step 2) --------------
  let explorerShellSidebarProps: ExplorerShellProps['sidebarProps']
  let explorerShellTopbarProps: ExplorerShellProps['topbarProps']
  let explorerShellListingProps: ExplorerShellProps['listingProps']
  let explorerShellMenuProps: ExplorerShellProps['menuProps']
  let explorerShellModalProps: ExplorerShellProps['modalProps']
  let explorerShellStatusProps: ExplorerShellProps['statusProps']
  let settingsModalProps: any

  $: ({
    sidebarProps: explorerShellSidebarProps,
    topbarProps: explorerShellTopbarProps,
    listingProps: explorerShellListingProps,
    menuProps: explorerShellMenuProps,
    modalProps: explorerShellModalProps,
    statusProps: explorerShellStatusProps,
  } = createExplorerShellProps({
    sidebarCollapsed,
    places,
    bookmarks,
    partitions,
    handlePlace,
    handleSidebarBookmarkSelect,
    handleEmptyWastebasket: emptyTrashModal.open,
    handleSidebarRemoveBookmark,
    handleBookmarkDragOver,
    handleBookmarkDragLeave,
    handleBookmarkDrop,
    handleSidebarPartitionSelect,
    handleSidebarPartitionEject,
    handleSidebarPartitionFormat,
    mode,
    isSearchSessionEnabled,
    loading: $loading,
    viewMode,
    showHidden: $showHidden,
    activity: $activity,
    handleInputFocus,
    handleInputBlur,
    goBack,
    goForward,
    submitPath,
    submitSearch,
    transitionToAddressMode,
    currentPathValue: $current,
    navigateToBreadcrumb,
    askBeforeClosing,
    handleTopbarAction,
    handleTopbarViewModeChange,
    shortcutBindings,
    errorMessage: $error || $networkNotice,
    searchRunning: $searchRunning,
    filterActive,
    filterValue: $filter,
    cols: $cols,
    gridTemplate: $gridTemplate,
    filterSourceEntries: $filterSourceEntries,
    filteredEntries: $filteredEntries,
    hiddenCount: $entries.length - $filterSourceEntries.length,
    visibleEntries: $visibleEntries,
    columnFilters: $columnFilters,
    columnFacets: $columnFacets,
    columnFacetsLoading: $columnFacetsLoading,
    ensureColumnFacets,
    start: $start,
    offsetY: $offsetY,
    totalHeight: $totalHeight,
    selected: $selected,
    sortField: $sortField,
    sortDirection: $sortDirection,
    isHidden,
    formatSize,
    formatItems,
    clipboardMode,
    clipboardPaths,
    handleRowsScrollCombined,
    handleWheelCombined: handleListingWheel,
    handleRowsKeydownCombined,
    handleRowsMouseDown,
    handleRowsClickSafe,
    handleBlankContextMenu,
    changeSort,
    toggleColumnFilter,
    resetColumnFilter,
    startResize: handleColumnResize,
    ariaSort,
    handleRowClickWithOpen,
    handleOpenEntry,
    handleRowContextMenu,
    toggleStar,
    handleRowDragStart,
    handleRowDragEnd,
    handleRowDragEnter,
    handleRowDragOver,
    handleRowDrop,
    handleRowDragLeave,
    dragTargetPath: $dragTargetPath,
    dragPathsLength: $dragPathsLength,
    dragging: $dragging,
    handleBreadcrumbDragOver,
    handleBreadcrumbDragLeave,
    handleBreadcrumbDrop,
    selectionActive: $selectionActive,
    selectionRect: $selectionRect,
    videoThumbs: $videoThumbs,
    cloudThumbs: $cloudThumbs,
    currentView,
    thumbnailRefreshToken,
    gridThumbSize,
    gridCardWidth,
    gridRowHeight,
    contextMenu: $contextMenu,
    blankMenu: $blankMenu,
    handleContextSelect,
    handleBlankContextAction,
    closeContextMenu,
    closeBlankContextMenu,
    deleteState: $deleteState,
    deleteModal,
    renameState: $renameState,
    confirmRename,
    closeRenameModal,
    advancedRenameState: $advancedRenameState,
    advancedRenameModal,
    compressState: $compressState,
    confirmCompress,
    closeCompress,
    checkDuplicatesState: $checkDuplicatesState,
    checkDuplicatesModal,
    copyCheckDuplicatesList,
    searchCheckDuplicates,
    closeCheckDuplicatesModal,
    newFolderState: $newFolderState,
    confirmNewFolder,
    closeNewFolderModal,
    newFileState: $newFileState,
    newFileTypeHint: $newFileTypeHint,
    confirmNewFile,
    closeNewFileModal,
    openWithState: $openWithState,
    openWithModal,
    propertiesState: $propertiesState,
    propertiesModal,
    bookmarkModalOpen,
    bookmarkCandidate,
    confirmBookmark,
    closeBookmarkModal,
    toastMessage: $toast,
    selectionText,
  }))

  $: settingsModalProps = createExplorerSettingsModalProps({
    settingsInitialFilter,
    defaultViewPref,
    showHidden: $showHidden,
    hiddenFilesLast: $hiddenFilesLast,
    foldersFirst: $foldersFirst,
    confirmDelete: $confirmDelete,
    density: $density,
    themeMode: $themeMode,
    systemThemeName: $activeSystemTheme?.name ?? null,
    highContrast: $highContrast,
    archiveName: $archiveName,
    archiveLevel: $archiveLevel,
    openDestAfterExtract: $openDestAfterExtract,
    videoThumbs: $videoThumbs,
    cloudThumbs: $cloudThumbs,
    cloudEnabled: $cloudEnabled,
    hardwareAcceleration: $hardwareAcceleration,
    ffmpegPath: $ffmpegPath,
    thumbCacheMb: $thumbCacheMb,
    mountsPollMs: $mountsPollMs,
    doubleClickMs: $doubleClickMs,
    logLevel: $logLevel,
    scrollbarWidth: $scrollbarWidth,
    rclonePath: $rclonePath,
    startDir: $startDirPref ?? '~',
    sortField: $sortFieldPref,
    sortDirection: $sortDirectionPref,
    shortcuts: shortcutBindings,
    activityApi,
    onChangeDefaultView: handleSettingsDefaultViewChange,
    onToggleShowHidden: toggleShowHidden,
    onToggleHiddenFilesLast: toggleHiddenFilesLast,
    onToggleHighContrast: toggleHighContrast,
    onToggleFoldersFirst: toggleFoldersFirst,
    onToggleConfirmDelete: toggleConfirmDelete,
    onChangeStartDir: setStartDirPref,
    onChangeDensity: setDensityPref,
    onChangeThemeMode: setThemeMode,
    onChangeArchiveName: setArchiveNamePref,
    onChangeArchiveLevel: setArchiveLevelPref,
    onToggleOpenDestAfterExtract: toggleOpenDestAfterExtract,
    onToggleVideoThumbs: toggleVideoThumbs,
    onToggleCloudThumbs: toggleCloudThumbs,
    onToggleCloudEnabled: setCloudEnabledPref,
    onToggleHardwareAcceleration: setHardwareAccelerationPref,
    onChangeFfmpegPath: setFfmpegPathPref,
    onChangeThumbCacheMb: setThumbCachePref,
    onChangeMountsPollMs: setMountsPollPref,
    onChangeDoubleClickMs: setDoubleClickMsPref,
    onChangeLogLevel: setLogLevelPref,
    onChangeScrollbarWidth: setScrollbarWidthPref,
    onChangeRclonePath: setRclonePathPref,
    onRestoreDefaults: restoreSettingsDefaults,
    onClearThumbCache: clearThumbnailCacheFromSettings,
    onClearCloudOpenCache: clearCloudOpenCacheFromSettings,
    onClearStars: clearStarsFromSettings,
    onClearBookmarks: clearBookmarksFromSettings,
    onClearRecents: clearRecentsFromSettings,
    onChangeSortField: setSortFieldPref,
    onChangeSortDirection: setSortDirectionPref,
    onChangeShortcut: updateShortcutBinding,
    onClose: pageUiState.closeSettings,
  })

  // --- Extraction seam: app lifecycle glue (Step 6) -----------------------
  const pageLifecycle = useExplorerPageLifecycle({
    handleResize,
    loadDefaultView,
    applyDefaultView: (prefView) => {
      defaultViewPref = prefView
      viewMode = prefView
    },
    loadShortcuts,
    applyShortcutBindings,
    startNativeDrop,
    stopNativeDrop,
    fsLabel,
    activityApi,
    activity,
    showToast,
    abortDirStats,
    cleanupScrollHover,
    viewObservers,
    cancelToggleViewModeRaf,
    resetNewFileTypeHint,
    cancelSearch,
    stopDuplicateScan,
  })

  $: setThemeHighContrast($highContrast)

  onDestroy(() => {
    zoomController.destroy()
    columnHeaderSizing.cleanup()
    fileOps.cancelExtraction()
    destroyThemeController()
    pageLifecycle.handlePageDestroy()
  })
  onMount(() => {
    void initializeThemeController()
    return pageLifecycle.initLifecycle()
  })
</script>

<CloudExportModal bind:paths={cloudExportPaths} {activityApi} />
<CloudSaveStatus {activityApi} />

<!-- Render root: keep composition at page level; push glue/helpers out over time. -->
<svelte:document
  on:keydown|capture={handleDocumentKeydown}
  on:contextmenu|capture={handleDocumentContextMenu}
  on:cut|capture={(e) => {
    const target = e.target as HTMLElement | null
    if (target && (target.isContentEditable || ['input', 'textarea'].includes(target.tagName.toLowerCase()))) {
      return
    }
    e.preventDefault()
    e.stopPropagation()
  }}
/>
<ExplorerPageOverlays
  dragGhostVisible={$dragGhostVisible}
  dragGhostX={$dragState.position.x}
  dragGhostY={$dragState.position.y}
  dragGhostCount={$dragState.paths.length}
  dragGhostAllowed={$dragState.target !== null}
  dragGhostAction={$dragAction}
  textMenuOpen={$textMenuOpen}
  textMenuX={$textMenuX}
  textMenuY={$textMenuY}
  textMenuTarget={$textMenuTarget}
  textMenuReadonly={$textMenuReadonly}
  {shortcutBindings}
  {closeTextContextMenu}
  conflictModalOpen={$conflictModalOpen}
  conflictList={$conflictList}
  {cancelConflicts}
  skipConflicts={() => resolveConflicts('skip')}
  renameAllConflicts={() => resolveConflicts('rename')}
  overwriteConflicts={() => resolveConflicts('overwrite')}
  {aboutOpen}
  closeAbout={pageUiState.closeAbout}
>
  <ExplorerShell
    transferPending={$pasteBusy}
    bind:pathInput
    bind:pathInputEl
    bind:rowsEl={rowsElRef}
    bind:headerEl={headerElRef}
    bind:bookmarkName
    bind:bookmarkInputEl
    bind:renameValue
    bind:compressName
    bind:compressLevel
    bind:newFolderName
    bind:newFileName
    sidebarProps={explorerShellSidebarProps}
    topbarProps={explorerShellTopbarProps}
    listingProps={explorerShellListingProps}
    menuProps={explorerShellMenuProps}
    modalProps={explorerShellModalProps}
    statusProps={explorerShellStatusProps}
  />
</ExplorerPageOverlays>
<!-- Dialogs share one layer, so a later one covers those before it. The password
     prompt can appear while another dialog is open and must not hide behind it. -->
<ArchivePasswordModal
  open={$archivePasswordState.open}
  path={$archivePasswordState.path}
  error={$archivePasswordState.error}
  onSubmit={fileOps.archivePasswordModal.submit}
  onCancel={fileOps.cancelExtraction}
/>
{#if settingsOpen}
  <SettingsModal {...settingsModalProps} />
{/if}
<FormatUsbModal
  open={$usbFormatState.target !== null}
  volumeLabel={$usbFormatState.target?.label ?? ''}
  volumePath={$usbFormatState.target?.path ?? ''}
  info={$usbFormatState.info}
  bind:filesystem={$usbFormatState.filesystem}
  bind:label={$usbFormatState.label}
  result={$usbFormatState.result}
  busy={$usbFormatState.busy}
  progress={$usbFormatState.progress}
  error={$usbFormatState.error}
  onRetry={usbFormatModal.retry}
  onConfirm={usbFormatModal.confirm}
  onOpen={usbFormatModal.openResult}
  onCancel={usbFormatModal.close}
/>
<ConfirmActionModal
  open={$emptyTrashState.open}
  busy={$emptyTrashState.busy}
  title="Empty Wastebasket?"
  message="All files and folders in your system Wastebasket will be permanently deleted. This cannot be undone. Cloud providers’ trash is not affected."
  confirmLabel="Empty Wastebasket"
  danger
  onConfirm={() => void emptyTrashModal.confirm()}
  onCancel={emptyTrashModal.close}
/>
<ConfirmActionModal
  open={$removeBookmarkState.target !== null}
  busy={$removeBookmarkState.busy}
  title="Remove bookmark?"
  message={formatRemoveBookmarkMessage($removeBookmarkState.target)}
  confirmLabel="Remove"
  danger
  onConfirm={() => void removeBookmarkModal.confirm()}
  onCancel={removeBookmarkModal.close}
/>
<CloseWindowDialog bind:this={closeDialog} onCancelWork={() => $activity?.cancel?.()} />

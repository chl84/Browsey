import { onMount } from 'svelte'
import { get } from 'svelte/store'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { getErrorMessage } from '@/shared/lib/error'
import { getStartupPath } from '../services/listing.service'
import type { Entry } from '../model/types'
import { createExplorerState } from '../state'
import type { createActivity } from './createActivity'
import { isGvfsPath } from '../helpers/location'

const isCloudPath = (path: string | null | undefined) => !!path && path.startsWith('rclone://')
const CLOUD_DIR_REFRESHED_EVENT = 'cloud-dir-refreshed'

type CloudDirRefreshedEvent = {
  path: string
  entryCount?: number
}

type Options = {
  onEntriesChanged?: () => void
  onCurrentChange?: (path: string) => void
  onOpenEntry?: (entry: Entry) => void | Promise<void>
  initialPath?: string
  partitionsPollMs?: number
  activityApi?: ReturnType<typeof createActivity>
}

export const useExplorerData = (options: Options = {}) => {
  let loadDirForHistory: ((path: string, opts: { recordHistory: boolean }) => Promise<void>) | null = null
  const explorer = createExplorerState({
    onEntriesChanged: options.onEntriesChanged,
    onCurrentChange: options.onCurrentChange,
    onOpenEntry: options.onOpenEntry,
    onNavigateDir: async (path, opts) => {
      if (loadDirForHistory) {
        await loadDirForHistory(path, opts)
      } else {
        await explorer.load(path, opts)
      }
    },
  })

  const {
    load,
    loadDetailed,
    mountsPollMs,
    loadSavedWidths,
    loadBookmarks,
    loadPartitions,
    loadMountsPollPref,
    loadShowHiddenPref,
    loadHiddenFilesLastPref,
    loadHighContrastPref,
    loadScrollbarWidthPref,
    loadFoldersFirstPref,
    loadStartDirPref,
    loadConfirmDeletePref,
    loadSortPref,
    loadDensityPref,
    loadArchiveNamePref,
    loadArchiveLevelPref,
    loadOpenDestAfterExtractPref,
    loadVideoThumbsPref,
    loadCloudThumbsPref,
    loadCloudEnabledPref,
    loadHardwareAccelerationPref,
    loadFfmpegPathPref,
    loadThumbCachePref,
    loadDoubleClickMsPref,
    loadLogLevelPref,
    loadRclonePathPref,
    applyEntryMetadata,
    searchMode,
    loading,
    current,
    highContrast,
    scrollbarWidth,
    startDirPref,
  } = explorer

  const cloudLoadProgressEventName = () =>
    `cloud-list-${Date.now()}-${Math.random().toString(16).slice(2)}`

  const runCloudInteractiveLoad = async (
    path: string,
    opts?: Parameters<typeof load>[1],
  ) => {
    const progressEvent = cloudLoadProgressEventName()
    await options.activityApi?.start(
      'Loading cloud folder…',
      progressEvent,
      () => options.activityApi?.requestCancel(progressEvent),
    )
    const result = await loadDetailed(path, {
      ...(opts ?? {}),
      progressEvent,
      showLoadingIndicator: false,
    })
    if (result?.ok) {
      options.activityApi?.hideSoon(progressEvent)
    } else if (result?.code === 'cancelled') {
      options.activityApi?.clearNow(progressEvent)
      await options.activityApi?.cleanup(false, progressEvent)
    } else {
      options.activityApi?.clearNow(progressEvent)
      await options.activityApi?.cleanup(false, progressEvent)
    }
    return result
  }

  let partitionsPoll: ReturnType<typeof setInterval> | null = null
  let unlistenDirChanged: UnlistenFn | null = null
  let unlistenVolumesChanged: UnlistenFn | null = null
  let volumesRefreshTimer: ReturnType<typeof setTimeout> | null = null
  let unlistenEntryMeta: UnlistenFn | null = null
  let unlistenEntryMetaBatch: UnlistenFn | null = null
  let unlistenCloudDirRefreshed: UnlistenFn | null = null
  let refreshTimer: ReturnType<typeof setTimeout> | null = null
  let gvfsRefresh: ReturnType<typeof setInterval> | null = null
  let gvfsInFlightPath: string | null = null
  let cloudRefreshInFlightPath: string | null = null
  let unsubscribeCurrent: (() => void) | null = null
  let userNavActive = false
  let userNavGen = 0
  let unsubscribeMountsPoll: (() => void) | null = null
  let unsubscribeHighContrast: (() => void) | null = null
  let unsubscribeScrollbarWidth: (() => void) | null = null
  let metaQueue = new Map<string, Entry>()
  let metaTimer: ReturnType<typeof setTimeout> | null = null
  let disposed = false

  const applyHighContrastRootState = (enabled: boolean) => {
    if (typeof document === 'undefined') return
    document.documentElement.dataset.highContrast = enabled ? 'true' : 'false'
  }

  const applyScrollbarWidthRootState = (width: number) => {
    if (typeof document === 'undefined') return
    document.documentElement.style.setProperty('--scrollbar-size', `${width}px`)
  }

  const refreshGvfsPath = (path: string | null | undefined) => {
    if (disposed || get(searchMode) || get(loading)) return
    if (!path || !isGvfsPath(path)) return
    if (userNavActive) return
    // Debounce: skip if same path already refreshing
    if (gvfsInFlightPath === path) return
    // Early bail: path already changed
    if (get(current) !== path) return
    gvfsInFlightPath = path
    void (async () => {
      try {
        await load(path, { recordHistory: false, silent: true })
      } finally {
        // Clear only if we still point at the same path
        if (gvfsInFlightPath === path) {
          gvfsInFlightPath = null
        }
      }
    })()
  }

  const ensureGvfsRefresh = (path: string | null | undefined) => {
    const shouldPoll = isGvfsPath(path)
    if (shouldPoll) {
      if (!gvfsRefresh) {
        gvfsRefresh = setInterval(() => {
          const latest = get(current)
          if (!latest || !isGvfsPath(latest)) return
          refreshGvfsPath(latest)
        }, 5000)
      }
    } else if (gvfsRefresh) {
      clearInterval(gvfsRefresh)
      gvfsRefresh = null
      gvfsInFlightPath = null
    }
  }

  const refreshCloudPath = (path: string | null | undefined) => {
    if (!path || !isCloudPath(path)) return
    if (userNavActive) return
    if (cloudRefreshInFlightPath === path) return
    if (get(current) !== path) return
    cloudRefreshInFlightPath = path
    void (async () => {
      try {
        await load(path, { recordHistory: false, silent: true })
      } finally {
        if (cloudRefreshInFlightPath === path) {
          cloudRefreshInFlightPath = null
        }
      }
    })()
  }

  const setup = async () => {
    if (disposed) return
    void loadSavedWidths()
    void loadBookmarks()
    void loadPartitions()
    await loadMountsPollPref()
    if (disposed) return
    await Promise.all([
      loadShowHiddenPref(),
      loadHiddenFilesLastPref(),
      loadHighContrastPref(),
      loadScrollbarWidthPref(),
      loadFoldersFirstPref(),
      loadStartDirPref(),
      loadConfirmDeletePref(),
      loadSortPref(),
      loadDensityPref(),
      loadArchiveNamePref(),
      loadArchiveLevelPref(),
      loadOpenDestAfterExtractPref(),
      loadVideoThumbsPref(),
      loadCloudThumbsPref(),
      loadCloudEnabledPref(),
      loadHardwareAccelerationPref(),
      loadFfmpegPathPref(),
      loadThumbCachePref(),
      loadDoubleClickMsPref(),
      loadLogLevelPref(),
      loadRclonePathPref(),
    ])
    if (disposed) return

    const setPartitionsPollMs = (ms: number) => {
      if (disposed) return
      if (partitionsPoll) {
        clearInterval(partitionsPoll)
        partitionsPoll = null
      }
      if (ms > 0) {
        partitionsPoll = setInterval(() => {
          void loadPartitions()
        }, ms)
      }
    }

    setPartitionsPollMs(options.partitionsPollMs ?? get(mountsPollMs))
    if (disposed) return

    unsubscribeMountsPoll = mountsPollMs.subscribe((v) => {
      setPartitionsPollMs(v)
    })
    if (disposed) {
      unsubscribeMountsPoll()
      unsubscribeMountsPoll = null
      return
    }

    applyHighContrastRootState(get(highContrast))
    unsubscribeHighContrast = highContrast.subscribe((enabled) => {
      applyHighContrastRootState(enabled)
    })
    if (disposed) {
      unsubscribeHighContrast()
      unsubscribeHighContrast = null
      return
    }

    applyScrollbarWidthRootState(get(scrollbarWidth))
    unsubscribeScrollbarWidth = scrollbarWidth.subscribe((width) => {
      applyScrollbarWidthRootState(width)
    })
    if (disposed) {
      unsubscribeScrollbarWidth()
      unsubscribeScrollbarWidth = null
      return
    }

    try {
      const initial = options.initialPath ?? (await getStartupPath()) ?? (get(startDirPref) ?? undefined)
      if (disposed) return
      await load(initial)
    } catch (error) {
      if (disposed) return
      // An explicit but invalid launch target must not silently open Home.
      explorer.error.set(getErrorMessage(error))
    }
    if (disposed) return
    ensureGvfsRefresh(get(current))
    unsubscribeCurrent = current.subscribe((p) => ensureGvfsRefresh(p))
    if (disposed) {
      unsubscribeCurrent()
      unsubscribeCurrent = null
      return
    }

    const unlistenVolumes = await listen('volumes-changed', () => {
      if (disposed) return
      if (volumesRefreshTimer) clearTimeout(volumesRefreshTimer)
      volumesRefreshTimer = setTimeout(() => {
        volumesRefreshTimer = null
        if (!disposed) void loadPartitions()
      }, 200)
    })
    if (disposed) {
      unlistenVolumes()
      return
    }
    unlistenVolumesChanged = unlistenVolumes
    // Cover devices attached between the initial listing and listener registration.
    void loadPartitions()

    const unlistenDir = await listen<string>('dir-changed', (event) => {
      if (disposed) return
      const curr = get(current)
      const payload = event.payload
      if (!curr || payload === curr) {
        if (refreshTimer) {
          clearTimeout(refreshTimer)
        }
        refreshTimer = setTimeout(() => {
          if (disposed || userNavActive || get(searchMode) || get(loading)) return
          const latest = get(current)
          if (!latest || latest !== payload) return
          if (isGvfsPath(latest)) refreshGvfsPath(latest)
          else void load(latest, { recordHistory: false, silent: true })
        }, 300)
      }
    })
    if (disposed) {
      unlistenDir()
      return
    }
    unlistenDirChanged = unlistenDir

    const unlistenCloudRefresh = await listen<CloudDirRefreshedEvent>(
      CLOUD_DIR_REFRESHED_EVENT,
      (event) => {
        if (disposed) return
        refreshCloudPath(event.payload?.path)
      },
    )
    if (disposed) {
      await unlistenCloudRefresh()
      return
    }
    unlistenCloudDirRefreshed = unlistenCloudRefresh

    const unlistenMeta = await listen<Entry>('entry-meta', (event) => {
      if (disposed) return
      enqueueMetaUpdate(event.payload)
    })
    if (disposed) {
      unlistenMeta()
      return
    }
    unlistenEntryMeta = unlistenMeta

    const unlistenMetaBatch = await listen<Entry[]>('entry-meta-batch', (event) => {
      if (disposed) return
      const updates = event.payload
      if (!Array.isArray(updates) || updates.length === 0) return
      updates.forEach(enqueueMetaUpdate)
    })
    if (disposed) {
      unlistenMetaBatch()
      return
    }
    unlistenEntryMetaBatch = unlistenMetaBatch
  }

  const cleanup = () => {
    if (refreshTimer) {
      clearTimeout(refreshTimer)
      refreshTimer = null
    }
    if (partitionsPoll) {
      clearInterval(partitionsPoll)
      partitionsPoll = null
    }
    if (unsubscribeMountsPoll) {
      unsubscribeMountsPoll()
      unsubscribeMountsPoll = null
    }
    if (unsubscribeHighContrast) {
      unsubscribeHighContrast()
      unsubscribeHighContrast = null
    }
    if (unsubscribeScrollbarWidth) {
      unsubscribeScrollbarWidth()
      unsubscribeScrollbarWidth = null
    }
    if (gvfsRefresh) {
      clearInterval(gvfsRefresh)
      gvfsRefresh = null
    }
    gvfsInFlightPath = null
    cloudRefreshInFlightPath = null
    if (metaTimer) {
      clearTimeout(metaTimer)
      metaTimer = null
    }
    metaQueue.clear()
    if (unlistenDirChanged) {
      unlistenDirChanged()
      unlistenDirChanged = null
    }
    unlistenVolumesChanged?.()
    unlistenVolumesChanged = null
    if (volumesRefreshTimer) clearTimeout(volumesRefreshTimer)
    volumesRefreshTimer = null
    if (unlistenEntryMeta) {
      unlistenEntryMeta()
      unlistenEntryMeta = null
    }
    if (unlistenEntryMetaBatch) {
      unlistenEntryMetaBatch()
      unlistenEntryMetaBatch = null
    }
    if (unlistenCloudDirRefreshed) {
      unlistenCloudDirRefreshed()
      unlistenCloudDirRefreshed = null
    }
    if (unsubscribeCurrent) {
      unsubscribeCurrent()
      unsubscribeCurrent = null
    }
  }

  onMount(() => {
    void setup()
    return () => {
      disposed = true
      cleanup()
    }
  })

  const flushMetaQueue = () => {
    if (metaQueue.size === 0) return
    const pending = metaQueue
    metaQueue = new Map()
    applyEntryMetadata([...pending.values()])
  }

  const enqueueMetaUpdate = (update: Entry) => {
    metaQueue.set(update.path, { ...metaQueue.get(update.path), ...update })
    if (metaTimer) return
    metaTimer = setTimeout(() => {
      metaTimer = null
      flushMetaQueue()
    }, 50)
  }

  const loadUserNav = async (
    path?: Parameters<typeof load>[0],
    opts?: Parameters<typeof load>[1]
  ) => {
    userNavActive = true
    const gen = ++userNavGen
    try {
      if (!opts?.silent && typeof path === 'string' && isCloudPath(path) && options.activityApi) {
        await runCloudInteractiveLoad(path, opts)
        return
      }
      await load(path, opts)
    } finally {
      if (userNavGen === gen) {
        userNavActive = false
      }
    }
  }

  loadDirForHistory = (path, opts) => loadUserNav(path, opts)

  return {
    ...explorer,
    load: loadUserNav,
    cleanup,
  }
}

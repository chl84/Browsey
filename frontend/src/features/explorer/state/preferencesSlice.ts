import { get } from 'svelte/store'
import type { DefaultSortField, Density, SortDirection } from '../model/types'
import {
  loadArchiveLevel,
  loadArchiveName,
  loadCloudEnabled,
  loadConfirmDelete,
  loadDensity,
  loadDoubleClickMs,
  loadLogLevel,
  loadFfmpegPath,
  loadFoldersFirst,
  loadHardwareAcceleration,
  loadHiddenFilesLast,
  loadHighContrast,
  loadMountsPollMs,
  loadOpenDestAfterExtract,
  loadRclonePath,
  loadScrollbarWidth,
  loadShowHidden,
  loadSortDirection,
  loadSortField,
  loadStartDir,
  loadThumbCacheMb,
  loadVideoThumbs,
  loadCloudThumbs,
  storeArchiveLevel,
  storeArchiveName,
  storeCloudEnabled,
  storeConfirmDelete,
  storeDensity,
  storeDoubleClickMs,
  storeLogLevel,
  storeFfmpegPath,
  storeFoldersFirst,
  storeHardwareAcceleration,
  storeHiddenFilesLast,
  storeHighContrast,
  storeMountsPollMs,
  storeOpenDestAfterExtract,
  storeRclonePath,
  storeScrollbarWidth,
  storeShowHidden,
  storeSortDirection,
  storeSortField,
  storeStartDir,
  storeThumbCacheMb,
  storeVideoThumbs,
  storeCloudThumbs,
} from '../services/settings.service'
import type { ExplorerStores } from './stores'

type PreferenceSliceDeps = Pick<
  ExplorerStores,
  | 'showHidden'
  | 'hiddenFilesLast'
  | 'highContrast'
  | 'foldersFirst'
  | 'startDirPref'
  | 'confirmDelete'
  | 'sortField'
  | 'sortDirection'
  | 'sortFieldPref'
  | 'sortDirectionPref'
  | 'archiveName'
  | 'archiveLevel'
  | 'openDestAfterExtract'
  | 'videoThumbs'
  | 'cloudThumbs'
  | 'cloudEnabled'
  | 'hardwareAcceleration'
  | 'ffmpegPath'
  | 'thumbCacheMb'
  | 'mountsPollMs'
  | 'doubleClickMs'
  | 'logLevel'
  | 'scrollbarWidth'
  | 'rclonePath'
  | 'density'
>

type PreferenceSliceOptions = {
  clearFacetCache: () => void
  refreshForSort: () => Promise<void>
}

export const createPreferenceSlice = (
  stores: PreferenceSliceDeps,
  options: PreferenceSliceOptions,
) => {
  const {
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
  } = stores
  const { clearFacetCache, refreshForSort } = options

  // The list can already be in this order after a click on a column header. That
  // changes only the current order, so the preference is stored either way.
  const setSortFieldPref = async (field: DefaultSortField) => {
    sortFieldPref.set(field)
    void storeSortField(field)
    if (get(sortField) === field) return
    sortField.set(field)
    await refreshForSort()
  }

  const setSortDirectionPref = async (dir: SortDirection) => {
    sortDirectionPref.set(dir)
    void storeSortDirection(dir)
    if (get(sortDirection) === dir) return
    sortDirection.set(dir)
    await refreshForSort()
  }

  const setArchiveNamePref = (value: string) => {
    const trimmed = value.trim().replace(/\.zip$/i, '')
    if (trimmed.length === 0) {
      // Allow empty in UI; keep last persisted value until user provides one.
      archiveName.set('')
      return
    }
    archiveName.set(trimmed)
    void storeArchiveName(trimmed)
  }

  const setArchiveLevelPref = (value: number) => {
    const lvl = Math.min(Math.max(Math.round(value), 0), 9)
    archiveLevel.set(lvl)
    void storeArchiveLevel(lvl)
  }

  const toggleShowHidden = () => {
    showHidden.update((v) => {
      const next = !v
      void storeShowHidden(next)
      return next
    })
    clearFacetCache()
  }

  const setShowHiddenPref = (value: boolean) => {
    showHidden.set(value)
    void storeShowHidden(value)
    clearFacetCache()
  }

  const toggleHiddenFilesLast = () => {
    hiddenFilesLast.update((v) => {
      const next = !v
      void storeHiddenFilesLast(next)
      return next
    })
  }

  const setHiddenFilesLastPref = (value: boolean) => {
    hiddenFilesLast.set(value)
    void storeHiddenFilesLast(value)
  }

  const toggleHighContrast = () => {
    highContrast.update((v) => {
      const next = !v
      void storeHighContrast(next)
      return next
    })
  }

  const setHighContrastPref = (value: boolean) => {
    highContrast.set(value)
    void storeHighContrast(value)
  }

  const toggleFoldersFirst = () => {
    foldersFirst.update((v) => {
      const next = !v
      void storeFoldersFirst(next)
      return next
    })
  }

  const setFoldersFirstPref = (value: boolean) => {
    foldersFirst.set(value)
    void storeFoldersFirst(value)
  }

  const setStartDirPref = (value: string) => {
    const next = value.trim()
    startDirPref.set(next || null)
    void storeStartDir(next)
  }

  const loadShowHiddenPref = async () => {
    try {
      const saved = await loadShowHidden()
      if (typeof saved === 'boolean') {
        showHidden.set(saved)
      }
    } catch (err) {
      console.error('Failed to load showHidden setting', err)
    }
  }

  const loadHiddenFilesLastPref = async () => {
    try {
      const saved = await loadHiddenFilesLast()
      if (typeof saved === 'boolean') {
        hiddenFilesLast.set(saved)
      }
    } catch (err) {
      console.error('Failed to load hiddenFilesLast setting', err)
    }
  }

  const loadHighContrastPref = async () => {
    try {
      const saved = await loadHighContrast()
      if (typeof saved === 'boolean') {
        highContrast.set(saved)
      }
    } catch (err) {
      console.error('Failed to load highContrast setting', err)
    }
  }

  const loadStartDirPref = async () => {
    try {
      const saved = await loadStartDir()
      if (typeof saved === 'string' && saved.trim().length > 0) {
        startDirPref.set(saved)
      }
    } catch (err) {
      console.error('Failed to load startDir setting', err)
    }
  }

  const loadConfirmDeletePref = async () => {
    try {
      const saved = await loadConfirmDelete()
      if (typeof saved === 'boolean') {
        confirmDelete.set(saved)
      }
    } catch (err) {
      console.error('Failed to load confirmDelete setting', err)
    }
  }

  const toggleConfirmDelete = () => {
    confirmDelete.update((v) => {
      const next = !v
      void storeConfirmDelete(next)
      return next
    })
  }

  const setConfirmDeletePref = (value: boolean) => {
    confirmDelete.set(value)
    void storeConfirmDelete(value)
  }

  const loadSortPref = async () => {
    try {
      const savedField = await loadSortField()
      if (savedField === 'name' || savedField === 'type' || savedField === 'modified' || savedField === 'size') {
        sortField.set(savedField)
        sortFieldPref.set(savedField)
      } else if (savedField !== null) {
        await storeSortField('name')
        sortField.set('name')
        sortFieldPref.set('name')
      }
      const savedDir = await loadSortDirection()
      if (savedDir === 'asc' || savedDir === 'desc') {
        sortDirection.set(savedDir)
        sortDirectionPref.set(savedDir)
      }
    } catch (err) {
      console.error('Failed to load sort settings', err)
    }
  }

  const loadArchiveNamePref = async () => {
    try {
      const saved = await loadArchiveName()
      if (typeof saved === 'string' && saved.trim().length > 0) {
        archiveName.set(saved.trim())
      }
    } catch (err) {
      console.error('Failed to load archiveName setting', err)
    }
  }

  const loadArchiveLevelPref = async () => {
    try {
      const saved = await loadArchiveLevel()
      if (typeof saved === 'number' && saved >= 0 && saved <= 9) {
        archiveLevel.set(saved)
      }
    } catch (err) {
      console.error('Failed to load archiveLevel setting', err)
    }
  }

  const loadOpenDestAfterExtractPref = async () => {
    try {
      const saved = await loadOpenDestAfterExtract()
      if (typeof saved === 'boolean') {
        openDestAfterExtract.set(saved)
      }
    } catch (err) {
      console.error('Failed to load openDestAfterExtract setting', err)
    }
  }

  const loadVideoThumbsPref = async () => {
    try {
      const saved = await loadVideoThumbs()
      if (typeof saved === 'boolean') {
        videoThumbs.set(saved)
      }
    } catch (err) {
      console.error('Failed to load videoThumbs setting', err)
    }
  }

  const loadCloudThumbsPref = async () => {
    try {
      const saved = await loadCloudThumbs()
      if (typeof saved === 'boolean') {
        cloudThumbs.set(saved)
      }
    } catch (err) {
      console.error('Failed to load cloudThumbs setting', err)
    }
  }

  const loadCloudEnabledPref = async () => {
    try {
      const saved = await loadCloudEnabled()
      if (typeof saved === 'boolean') {
        cloudEnabled.set(saved)
      }
    } catch (err) {
      console.error('Failed to load cloudEnabled setting', err)
    }
  }

  const loadHardwareAccelerationPref = async () => {
    try {
      const saved = await loadHardwareAcceleration()
      if (typeof saved === 'boolean') {
        hardwareAcceleration.set(saved)
      }
    } catch (err) {
      console.error('Failed to load hardwareAcceleration setting', err)
    }
  }

  const loadFfmpegPathPref = async () => {
    try {
      const saved = await loadFfmpegPath()
      if (typeof saved === 'string') {
        ffmpegPath.set(saved)
      }
    } catch (err) {
      console.error('Failed to load ffmpegPath setting', err)
    }
  }

  const loadThumbCachePref = async () => {
    try {
      const saved = await loadThumbCacheMb()
      if (typeof saved === 'number' && saved >= 50 && saved <= 1000) {
        thumbCacheMb.set(saved)
      }
    } catch (err) {
      console.error('Failed to load thumbCacheMb setting', err)
    }
  }

  const loadDensityPref = async () => {
    try {
      const saved = await loadDensity()
      if (saved === 'cozy' || saved === 'compact') {
        density.set(saved)
      }
    } catch (err) {
      console.error('Failed to load density setting', err)
    }
  }

  const setDensityPref = (value: Density) => {
    density.set(value)
    void storeDensity(value)
  }

  const toggleOpenDestAfterExtract = () => {
    openDestAfterExtract.update((v) => {
      const next = !v
      void storeOpenDestAfterExtract(next)
      return next
    })
  }

  const setOpenDestAfterExtractPref = (value: boolean) => {
    openDestAfterExtract.set(value)
    void storeOpenDestAfterExtract(value)
  }

  const toggleVideoThumbs = () => {
    videoThumbs.update((v) => {
      const next = !v
      void storeVideoThumbs(next)
      return next
    })
  }

  const setVideoThumbsPref = (value: boolean) => {
    videoThumbs.set(value)
    void storeVideoThumbs(value)
  }

  const toggleCloudThumbs = () => {
    cloudThumbs.update((v) => {
      const next = !v
      void storeCloudThumbs(next)
      return next
    })
  }

  const setCloudThumbsPref = (value: boolean) => {
    cloudThumbs.set(value)
    void storeCloudThumbs(value)
  }

  const setCloudEnabledPref = async (value: boolean) => {
    cloudEnabled.set(value)
    await storeCloudEnabled(value)
  }

  const setHardwareAccelerationPref = (value: boolean) => {
    hardwareAcceleration.set(value)
    void storeHardwareAcceleration(value)
  }

  const setFfmpegPathPref = (value: string) => {
    const normalized = value.trim()
    ffmpegPath.set(normalized)
    void storeFfmpegPath(normalized)
  }

  const setThumbCachePref = (value: number) => {
    const clamped = Math.min(1000, Math.max(50, Math.round(value)))
    thumbCacheMb.set(clamped)
    void storeThumbCacheMb(clamped)
  }

  const setMountsPollPref = (value: number) => {
    const clamped = Math.min(10000, Math.max(500, Math.round(value)))
    mountsPollMs.set(clamped)
    void storeMountsPollMs(clamped)
  }

  const setDoubleClickMsPref = (value: number) => {
    const clamped = Math.min(600, Math.max(150, Math.round(value)))
    doubleClickMs.set(clamped)
    void storeDoubleClickMs(clamped)
  }

  const setLogLevelPref = (value: 'error' | 'warn' | 'info' | 'debug') => {
    logLevel.set(value)
    void storeLogLevel(value)
  }

  const setScrollbarWidthPref = (value: number) => {
    const clamped = Math.min(16, Math.max(6, Math.round(value)))
    scrollbarWidth.set(clamped)
    void storeScrollbarWidth(clamped)
  }

  const setRclonePathPref = async (value: string) => {
    rclonePath.set(value)
    await storeRclonePath(value)
  }

  const loadMountsPollPref = async () => {
    try {
      const saved = await loadMountsPollMs()
      if (typeof saved === 'number') {
        const clamped = Math.min(10000, Math.max(500, Math.round(saved)))
        mountsPollMs.set(clamped)
      }
    } catch (err) {
      console.error('Failed to load mounts poll setting', err)
    }
  }

  const loadDoubleClickMsPref = async () => {
    try {
      const saved = await loadDoubleClickMs()
      if (typeof saved === 'number') {
        const clamped = Math.min(600, Math.max(150, Math.round(saved)))
        doubleClickMs.set(clamped)
      }
    } catch (err) {
      console.error('Failed to load doubleClickMs setting', err)
    }
  }

  const loadLogLevelPref = async () => {
    try {
      const saved = await loadLogLevel()
      if (saved === 'error' || saved === 'warn' || saved === 'info' || saved === 'debug') {
        logLevel.set(saved)
      }
    } catch (err) {
      console.error('Failed to load logLevel setting', err)
    }
  }

  const loadScrollbarWidthPref = async () => {
    try {
      const saved = await loadScrollbarWidth()
      if (typeof saved === 'number') {
        const clamped = Math.min(16, Math.max(6, Math.round(saved)))
        scrollbarWidth.set(clamped)
      }
    } catch (err) {
      console.error('Failed to load scrollbarWidth setting', err)
    }
  }

  const loadRclonePathPref = async () => {
    try {
      const saved = await loadRclonePath()
      if (typeof saved === 'string') {
        rclonePath.set(saved)
      }
    } catch (err) {
      console.error('Failed to load rclonePath setting', err)
    }
  }

  const loadFoldersFirstPref = async () => {
    try {
      const saved = await loadFoldersFirst()
      if (typeof saved === 'boolean') {
        foldersFirst.set(saved)
      }
    } catch (err) {
      console.error('Failed to load foldersFirst setting', err)
    }
  }

  return {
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
  }
}

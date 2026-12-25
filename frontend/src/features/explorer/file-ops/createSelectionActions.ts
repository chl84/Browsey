import { getErrorCode, getErrorMessage } from '@/shared/lib/error'
import type { Entry } from '../model/types'
import type { CurrentView } from '../context/createContextActions'
import type { DeleteConfirmMode } from '../modals/deleteConfirmModal'
import type { ActivityApi } from '../hooks/createActivity'
import { mustUsePermanentDelete } from '../helpers/deletionPolicy'
import { markSystemClipboardOlder, writeSystemClipboard } from './systemClipboardSync'
import {
  deleteEntries, moveToTrashMany, purgeTrashItems, needsNetworkDeleteConfirmation, needsUndoConfirmation,
} from '../services/trash.service'
import type { ClipboardApi } from './createClipboard'

type Deps = {
  clipboard: ClipboardApi
  activityApi: ActivityApi
  currentView: () => CurrentView
  getCurrentPath: () => string
  confirmDeleteEnabled: () => boolean
  confirmDelete: (entries: Entry[], mode?: DeleteConfirmMode, reason?: string) => void
  isDeletionBusy?: () => boolean
  reloadCurrent: () => Promise<void>
  showToast: (message: string, durationMs?: number) => void
  isWindows?: () => boolean
}

const isCloudPath = (path: string) => path.startsWith('rclone://')

// Keyboard and context menus own selection resolution, not mutation policy.
export const createSelectionActions = (deps: Deps) => {
  const { clipboard, activityApi, currentView, getCurrentPath, confirmDeleteEnabled,
    confirmDelete, reloadCurrent, showToast } = deps
  let deleting = false

  const copyOrCut = async (paths: string[], mode: 'copy' | 'cut') => {
    if (mode === 'cut' && currentView() === 'network') return false
    const result = mode === 'cut' ? await clipboard.cutPaths(paths) : await clipboard.copyPaths(paths)
    const label = mode === 'cut' ? 'Cut' : 'Copied'
    if (!result.ok) {
      showToast(`${mode === 'cut' ? 'Cut' : 'Copy'} failed: ${result.error}`)
      return false
    }
    showToast(label, 1500)
    if (paths.some(isCloudPath)) {
      // Other applications cannot use cloud paths, so the selection stays in this window.
      markSystemClipboardOlder()
    } else {
      // Failure here must not discard Browsey's already populated clipboard.
      void writeSystemClipboard(paths, mode).catch(error => {
        showToast(`${label} (system clipboard unavailable: ${getErrorMessage(error)})`, 2500)
      })
    }
    return true
  }

  const remove = async (entries: Entry[], permanent: boolean, alwaysConfirm = false, trashOnly = false) => {
    if ((!trashOnly && currentView() === 'network') || entries.length === 0) return false
    if (deleting || deps.isDeletionBusy?.()) {
      showToast('Wait for the current deletion to finish or cancel it first.')
      return false
    }
    // Drop sources carry real storage paths, independent of the view currently
    // open. A drop while browsing Wastebasket must never become a purge.
    const inTrash = !trashOnly && currentView() === 'trash'
    const effectivePermanent = permanent || inTrash
    const windows = deps.isWindows?.() ??
      (typeof navigator !== 'undefined' && navigator.userAgent.toLowerCase().includes('windows'))
    if ((!trashOnly && !effectivePermanent && mustUsePermanentDelete(entries, false, inTrash, windows)) ||
      (effectivePermanent && (alwaysConfirm || confirmDeleteEnabled()))) {
      confirmDelete(entries, inTrash ? 'trash' : 'default')
      return true
    }

    const paths = entries.map(entry => entry.path)
    const cloud = !inTrash && paths.some(isCloudPath)
    const label = permanent || inTrash ? 'Deleting…' : 'Moving to trash…'
    const event = `${permanent || inTrash ? 'delete' : 'trash'}-progress-${Date.now()}-${Math.random().toString(16).slice(2)}`
    const location = getCurrentPath()
    const view = currentView()
    const isSameLocation = () => getCurrentPath() === location && currentView() === view
    deleting = true
    let completed = false
    let cancelled = false
    let finishedItems = 0
    let confirmation: Parameters<Deps['confirmDelete']> | null = null
    const onCancel = () => {
      cancelled = true
      void activityApi.requestCancel(event)
    }
    try {
      await activityApi.start(label, event, inTrash ? undefined : onCancel, {
        completeOnReply: cloud,
        onProgress: payload => { if (payload.unit === 'items') finishedItems = payload.items },
      })
      const isCancelled = () => cancelled
      if (inTrash) {
        await purgeTrashItems(entries.map(entry => entry.trash_id ?? entry.path))
      } else if (permanent) {
        await deleteEntries(paths, event, {
          isCancelled, onProgress: payload => activityApi.reportProgress(event, payload),
        })
      } else {
        await moveToTrashMany(paths, event, { isCancelled, finishedItems: () => finishedItems })
      }
      completed = true
      if (cloud && !effectivePermanent) showToast('Moved to cloud trash. Restore items from the provider website.')
      else if (effectivePermanent) showToast('Deleted')
      const refresh = async () => {
        if (!isSameLocation()) return
        try {
          await reloadCurrent()
        } catch {
          if (isSameLocation()) showToast('Delete completed, but refresh took too long. Press F5 to refresh.')
        }
      }
      // Cloud refresh must not hold the operation's progress UI indefinitely.
      if (cloud && permanent) void refresh()
      else await refresh()
      activityApi.hideSoon(event)
      return true
    } catch (error) {
      if (!trashOnly && !inTrash && needsNetworkDeleteConfirmation(error)) {
        confirmation = [entries, permanent ? 'network' : 'network-trash']
        return true
      }
      if (permanent && needsUndoConfirmation(error)) {
        confirmation = [entries, 'without-undo', getErrorMessage(error)]
        return true
      }
      // Refresh partial results without replacing the original failure or retrying.
      if (isSameLocation()) {
        const refreshPartial = async () => {
          try { await reloadCurrent() } catch { /* Keep the mutation error. */ }
        }
        if (cloud) void refreshPartial()
        else await refreshPartial()
      }
      const message = getErrorMessage(error)
      if (getErrorCode(error) === 'cancelled') showToast(message)
      else showToast(`${permanent || inTrash ? 'Delete failed' : 'Move to trash failed'}: ${message}`)
      return false
    } finally {
      try {
        await activityApi.cleanup(true, event)
        if (!completed && !activityApi.hasHideTimer(event)) activityApi.clearNow(event)
      } finally {
        deleting = false
      }
      // A fast confirmation can start the next operation immediately. Do not
      // let the old listener cleanup or clearNow remove that new progress UI.
      if (confirmation) confirmDelete(...confirmation)
    }
  }

  return {
    copy: (paths: string[]) => copyOrCut(paths, 'copy'),
    cut: (paths: string[]) => copyOrCut(paths, 'cut'),
    trash: (entries: Entry[]) => remove(entries, false),
    // Use the same progress, cancellation, refresh and undo-recording commands.
    // This action can never purge the Wastebasket or offer permanent deletion.
    trashDropped: (paths: string[]) => remove(paths.map(path => ({ path, name: path, kind: 'file', iconId: 0 })), false, false, true),
    deletePermanently: (entries: Entry[], alwaysConfirm = false) => remove(entries, true, alwaysConfirm),
    isDeleting: () => deleting,
  }
}

export type SelectionActions = ReturnType<typeof createSelectionActions>

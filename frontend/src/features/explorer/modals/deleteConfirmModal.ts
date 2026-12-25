import { writable, get } from 'svelte/store'
import { getErrorCode, getErrorMessage } from '@/shared/lib/error'
import type { ActivityApi as SharedActivityApi } from '../hooks/createActivity'
import type { Entry } from '../model/types'
import { deleteEntries, moveToTrashMany, needsUndoConfirmation, purgeTrashItems } from '../services/trash.service'

type ActivityApi = Pick<SharedActivityApi, 'start' | 'cleanup' | 'clearNow' | 'hasHideTimer'> &
  Partial<Pick<SharedActivityApi, 'requestCancel' | 'reportProgress'>>

type Deps = {
  activityApi: ActivityApi
  reloadCurrent: () => Promise<void>
  getCurrentPath?: () => string | null
  isDeletionBusy?: () => boolean
  showToast: (msg: string) => void
}

export type DeleteConfirmMode = 'default' | 'trash' | 'network' | 'network-trash' | 'without-undo'

export type DeleteConfirmState = {
  open: boolean
  targets: Entry[]
  mode: DeleteConfirmMode
  /** Why the items cannot be kept for undo, from the backend. */
  reason?: string
}

export const createDeleteConfirmModal = (deps: Deps) => {
  const { activityApi, reloadCurrent, getCurrentPath, showToast } = deps
  const state = writable<DeleteConfirmState>({ open: false, targets: [], mode: 'default' })
  let deleting = false
  const isCloudPath = (path: string) => path.startsWith('rclone://')

  const open = (entries: Entry[], mode: DeleteConfirmState['mode'] = 'default', reason?: string) => {
    if (deleting || deps.isDeletionBusy?.()) { showToast('Wait for the current deletion to finish or cancel it first.'); return }
    if (mode === 'default' && entries.some(entry => entry.network || entry.path.includes('/gvfs/'))) mode = 'network'
    state.set({ open: true, targets: entries, mode, reason })
  }

  const close = () => state.set({ open: false, targets: [], mode: 'default' })

  const confirm = async () => {
    const current = get(state)
    if (!current.open || current.targets.length === 0 || deleting || deps.isDeletionBusy?.()) return
    deleting = true
    const refreshTarget = getCurrentPath?.() ?? null
    const isSameLocation = () => !refreshTarget || !getCurrentPath || getCurrentPath() === refreshTarget
    // The confirmation is complete. Always close the modal so the shared Topbar
    // progress & Cancel button is never trapped behind the modal overlay.
    close()
    const progressEvent = `delete-progress-${Date.now()}-${Math.random().toString(16).slice(2)}`
    const cloudDelete =
      current.mode !== 'trash' && current.targets.length > 0 && current.targets.every((t) => isCloudPath(t.path))
    let cancelled = false
    let undoUnavailable: string | null = null
    try {
      await activityApi.start(
        current.mode === 'network-trash' ? 'Moving to trash / deleting…' : 'Deleting…',
        progressEvent,
        current.mode === 'trash' || !activityApi.requestCancel
          ? undefined
          : () => {
              cancelled = true
              void activityApi.requestCancel?.(progressEvent)
            },
        { completeOnReply: current.targets.some((t) => isCloudPath(t.path)) },
      )
      const options = { networkConfirmed: true, isCancelled: () => cancelled }
      if (current.mode === 'trash') {
        const ids = current.targets.map((t) => t.trash_id ?? t.path)
        await purgeTrashItems(ids)
      } else if (current.mode === 'network-trash') {
        await moveToTrashMany(current.targets.map(t => t.path), progressEvent, options)
      } else {
        await deleteEntries(current.targets.map((t) => t.path), progressEvent, {
          ...options,
          withoutUndo: current.mode === 'without-undo',
          onProgress: payload => activityApi.reportProgress?.(progressEvent, payload),
        })
      }
      const refresh = async () => {
        if (!isSameLocation()) return
        try {
          await reloadCurrent()
        } catch {
          if (!isSameLocation()) return
          showToast(
            cloudDelete
              ? 'Delete completed, but refresh took too long. Press F5 to refresh.'
              : 'Delete completed, but refresh failed. Press F5 to refresh.',
          )
        }
      }
      if (cloudDelete) void refresh()
      else await refresh()
    } catch (err) {
      const msg = getErrorMessage(err)
      if (current.mode !== 'without-undo' && needsUndoConfirmation(err)) {
        undoUnavailable = msg
        return
      }
      if (getErrorCode(err) === 'cancelled') {
        showToast(msg)
      } else {
        console.error('Failed to delete', err)
        showToast(`Delete failed: ${msg}`)
      }
      if (current.targets.length > 1 || ['trash', 'network-trash', 'without-undo'].includes(current.mode)) {
        const refreshPartial = async () => {
          if (!isSameLocation()) return
          try { await reloadCurrent() } catch { /* preserve primary delete failure */ }
        }
        if (cloudDelete) void refreshPartial()
        else await refreshPartial()
      }
    } finally {
      try {
        const hadTimer = activityApi.hasHideTimer(progressEvent)
        await activityApi.cleanup(true, progressEvent)
        if (!hadTimer) {
          activityApi.clearNow(progressEvent)
        }
      } finally {
        deleting = false
      }
      // Nothing was deleted yet. Ask once more, now that undo is out of the question.
      if (undoUnavailable !== null) open(current.targets, 'without-undo', undoUnavailable)
    }
  }

  return {
    state,
    open,
    close,
    confirm,
    isDeleting: () => deleting,
  }
}

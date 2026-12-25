import { invoke } from '@/shared/lib/tauri'
import { deleteCloudDirRecursive, deleteCloudFile, statCloudEntry, trashCloudEntries } from '@/features/network'
import { getErrorMessage, normalizeError, type NormalizedError } from '@/shared/lib/error'
import { cloudLeafName } from '../cloudPaths'
import type { ProgressPayload } from '../hooks/progress'

const isCloudPath = (path: string) => path.startsWith('rclone://')
const isNotFoundError = (error: unknown) => normalizeError(error).code === 'not_found'
const isCancelledError = (error: unknown) => normalizeError(error).code === 'cancelled'

const cancelledError = (message: string): NormalizedError =>
  Object.assign(new Error(message), { code: 'cancelled' })
const asSentence = (message: string) => message.replace(/[.!?]?$/, '.')

// Read-only, lazy capability check for Wastebasket drops. Mutation still
// revalidates through the existing trash backends, with no permanent fallback.
export const canTrashPaths = (paths: string[]) => invoke<boolean>('can_trash_paths', { paths })

export const needsNetworkDeleteConfirmation = (error: unknown) =>
  normalizeError(error).code === 'network_confirmation_required'

/** The items cannot be kept for undo. Nothing was deleted, and the message says why. */
export const needsUndoConfirmation = (error: unknown) =>
  normalizeError(error).code === 'undo_confirmation_required'

export type DeleteOptions = {
  /** The user accepted direct deletion on a server or device. */
  networkConfirmed?: boolean
  /** The user accepted deletion of items that cannot be kept for undo. */
  withoutUndo?: boolean
  /** Asked before each change. Cancel has nothing to stop while no command runs. */
  isCancelled?: () => boolean
  onProgress?: (payload: ProgressPayload) => void
  /** How many items a command that reports its own progress has finished. */
  finishedItems?: () => number
}

/** Cloud changes cannot be undone here, so an error says how far they came. */
const withProgress = (error: unknown, action: string, finished: number, total: number) => {
  const failure = normalizeError(error)
  if (isCancelledError(failure)) {
    failure.message = `${action} cancelled${total > 1 ? ` after ${finished} of ${total} items` : ''}.`
  } else if (finished > 0) {
    failure.message = `${asSentence(failure.message)} Stopped after ${finished} of ${total} items.`
  }
  return failure
}

const mutateNativeEntries = async (
  paths: string[], progressEvent: string | undefined, trash: boolean, options: DeleteOptions,
) => {
  const nothingDone = (message = trash ? 'Move to trash cancelled' : 'Delete cancelled') =>
    cancelledError(`${asSentence(message)} Nothing was ${trash ? 'moved' : 'deleted'}.`)
  const networkPaths = await invoke<string[]>('network_delete_paths', { paths })
  if (options.isCancelled?.()) throw nothingDone()
  // The mixed backend preflights remote trash before mutating any target and
  // owns one cancellation token/progress counter. Local targets keep undo.
  if (networkPaths.length) {
    try {
      return await invoke<void>('network_delete_entries', {
        paths, trash, confirmed: options.networkConfirmed ?? false,
        withoutUndo: options.withoutUndo ?? false, progressEvent,
      })
    } catch (error) {
      // Do not ask for confirmation of what was just cancelled. Neither question comes
      // after anything has been deleted.
      const asks = needsNetworkDeleteConfirmation(error) || needsUndoConfirmation(error)
      throw asks && options.isCancelled?.() ? nothingDone() : error
    }
  }
  if (!paths.length) return
  if (options.withoutUndo) return invoke<void>('delete_entries', { paths, progressEvent, withoutUndo: true })
  try {
    return await invoke<void>(trash ? 'move_to_trash_many' : 'delete_entries', { paths, progressEvent })
  } catch (error) {
    if (needsUndoConfirmation(error) && options.isCancelled?.()) throw nothingDone()
    // Both commands put every item back before they report a cancellation.
    throw isCancelledError(error) ? nothingDone(getErrorMessage(error)) : error
  }
}

const cloudDeleteVerificationError = (path: string) =>
  new Error(
    `Cloud delete could not be verified for "${path}". Refresh and try again.`,
  )

const deleteCloudEntryWhenTypeUnknown = async (
  path: string, progressEvent: string | undefined, stopIfCancelled: () => void,
) => {
  let fileDeleteError: unknown
  try {
    await deleteCloudFile(path, progressEvent)
    return
  } catch (error) {
    if (!isNotFoundError(error)) {
      throw error
    }
    fileDeleteError = error
  }

  stopIfCancelled()
  try {
    await deleteCloudDirRecursive(path, progressEvent)
    return
  } catch (error) {
    if (!isNotFoundError(error)) {
      throw error
    }
    if (isNotFoundError(fileDeleteError)) {
      throw cloudDeleteVerificationError(path)
    }
    throw error
  }
}

const deleteCloudEntries = async (
  paths: string[], progressEvent: string | undefined, { isCancelled, onProgress }: DeleteOptions,
) => {
  const total = paths.length
  let completed = 0
  let deleting: string | null = null
  const report = () => onProgress?.({ unit: 'items', items: completed, total, phase: 'Deleting cloud items…' })
  const stopIfCancelled = () => {
    if (isCancelled?.()) throw cancelledError('Delete cancelled')
  }
  report()
  try {
    for (const path of paths) {
      stopIfCancelled()
      const entry = await statCloudEntry(path)
      stopIfCancelled()
      deleting = path
      if (!entry) await deleteCloudEntryWhenTypeUnknown(path, progressEvent, stopIfCancelled)
      else if (entry.kind === 'dir') await deleteCloudDirRecursive(path, progressEvent)
      else await deleteCloudFile(path, progressEvent)
      deleting = null
      completed += 1
      report()
    }
  } catch (error) {
    const failure = withProgress(error, 'Delete', completed, total)
    if (isCancelledError(failure)) {
      if (deleting) failure.message += ` “${cloudLeafName(deleting)}” was being deleted; check what is left.`
      else if (completed === 0) failure.message = 'Delete cancelled. Nothing was deleted.'
    }
    throw failure
  }
}

export const deleteEntries = async (paths: string[], progressEvent?: string, options: DeleteOptions = {}) => {
  const cloudCount = paths.filter(isCloudPath).length
  if (cloudCount === 0) {
    return mutateNativeEntries(paths, progressEvent, false, options)
  }
  if (cloudCount !== paths.length) {
    throw new Error('Mixed local/cloud delete is not supported yet')
  }
  return deleteCloudEntries(paths, progressEvent, options)
}

export const moveToTrashMany = async (paths: string[], progressEvent?: string, options: DeleteOptions = {}) => {
  if (paths.some(isCloudPath)) {
    if (!paths.every(isCloudPath)) throw new Error('Mixed local/cloud trash is not supported')
    if (options.isCancelled?.()) throw cancelledError('Move to cloud trash cancelled. Nothing was moved.')
    try {
      return await trashCloudEntries(paths, progressEvent)
    } catch (error) {
      throw withProgress(error, 'Move to cloud trash', options.finishedItems?.() ?? 0, paths.length)
    }
  }
  return mutateNativeEntries(paths, progressEvent, true, options)
}

export const purgeTrashItems = (ids: string[]) =>
  invoke<void>('purge_trash_items', { ids })

export const emptyTrash = () => invoke<void>('empty_trash')

export const restoreTrashItems = (ids: string[]) =>
  invoke<void>('restore_trash_items', { ids })

export const removeRecent = (paths: string[]) =>
  invoke<void>('remove_recent', { paths })

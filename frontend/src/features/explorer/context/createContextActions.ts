import { getErrorMessage } from '@/shared/lib/error'
import type { Entry } from '../model/types'
import type { ClipboardApi } from '../file-ops/createClipboard'
import type { SelectionActions } from '../file-ops/createSelectionActions'
import { markSystemClipboardOlder } from '../file-ops/systemClipboardSync'
import { entriesForAction } from '../selection/selection'
import {
  restoreTrashItems,
  removeRecent,
} from '../services/trash.service'

export type CurrentView = 'recent' | 'starred' | 'trash' | 'network' | 'dir'

type Deps = {
  getSelectedPaths: () => string[]
  getSelectedSet: () => Set<string>
  getFilteredEntries: () => Entry[]
  currentView: () => CurrentView
  reloadCurrent: () => Promise<void>
  clipboard: ClipboardApi
  selectionActions: SelectionActions
  showToast: (msg: string, durationMs?: number) => void
  openWith: (entry: Entry) => void
  startRename: (entry: Entry) => void
  startAdvancedRename: (entries: Entry[]) => void
  openProperties: (entries: Entry[]) => Promise<void> | void
  openLocation: (entry: Entry) => Promise<void> | void
  openCompress: (entries: Entry[]) => void
  openCheckDuplicates: (entry: Entry) => void
  extractEntries: (entries: Entry[]) => Promise<void>
  prepareExternalCopy?: (entries: Entry[]) => void
}

export const createContextActions = (deps: Deps) => {
  const {
    getSelectedSet,
    getFilteredEntries,
    currentView,
    reloadCurrent,
    clipboard,
    selectionActions,
    showToast,
    openWith,
    startRename,
    startAdvancedRename,
    openProperties,
    openLocation,
    openCompress,
    openCheckDuplicates,
    extractEntries,
  } = deps

  return async (id: string, entry: Entry | null) => {
    if (id.startsWith('divider')) return
    if (!entry) return

    const entries = entriesForAction(getFilteredEntries(), getSelectedSet(), entry)
    const paths = entries.map((e) => e.path)

    if (id === 'restore') {
      if (currentView() === 'trash') {
        try {
          await restoreTrashItems(entries.map((e) => e.trash_id ?? e.path))
        } catch (err) {
          showToast(`Restore failed: ${getErrorMessage(err)}`)
          // Other items can be back in place already.
          await reloadCurrent().catch(() => {})
          return
        }
        await reloadCurrent().catch(() => {
          showToast('Restore completed, but refresh failed. Press F5 to refresh.')
        })
      }
      return
    }

    if (id === 'copy-path') {
      const result = await clipboard.copyPaths(paths, { writeText: true })
      if (result.ok) {
        markSystemClipboardOlder()
        showToast('Path copied', 1500)
      } else {
        showToast(`Copy failed: ${result.error}`)
      }
      return
    }

    if (id === 'remove-recent') {
      if (currentView() === 'recent') {
        try {
          await removeRecent(paths)
          await reloadCurrent()
        } catch (err) {
          showToast(`Remove failed: ${getErrorMessage(err)}`)
        }
      }
      return
    }

    if (id === 'cut' || id === 'copy') {
      await selectionActions[id](paths)
      return
    }

    if (id === 'open-with') {
      openWith(entry)
      return
    }

    if (id === 'cloud-export') {
      deps.prepareExternalCopy?.(entries)
      return
    }

    if (id === 'open-location') {
      await openLocation(entry)
      return
    }

    if (id === 'rename') {
      startRename(entry)
      return
    }
    if (id === 'rename-advanced') {
      startAdvancedRename(entries)
      return
    }

    if (id === 'compress') {
      openCompress(entries)
      return
    }

    if (id === 'check-duplicates') {
      if (entries.length !== 1 || entries[0].kind !== 'file') {
        showToast('Check for Duplicates is available for one file at a time')
        return
      }
      openCheckDuplicates(entries[0])
      return
    }

    if (id === 'extract') {
      await extractEntries(entries)
      return
    }

    if (id === 'move-trash') {
      await selectionActions.trash(entries)
      return
    }

    if (id === 'delete-permanent') {
      await selectionActions.deletePermanently(entries)
      return
    }

    if (id === 'properties') {
      await openProperties(entries)
      return
    }
  }
}

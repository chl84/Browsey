import { DEFAULT_SHORTCUTS, type ShortcutCommandId } from '@/features/shortcuts'
import type { Entry } from '../model/types'

type ShortcutArgs = {
  isBookmarkModalOpen: () => boolean
  searchMode: () => boolean
  setSearchMode: (value: boolean) => Promise<void>
  focusPath: () => void
  onTypeChar: (char: string) => Promise<boolean> | boolean
  onRemoveChar: () => Promise<boolean> | boolean
  getSelectedPaths: () => string[]
  findEntryByPath: (path: string) => Entry | null
  openBookmarkModal: (entry: Entry) => Promise<void>
  goBack: () => void
  goForward: () => void
  isShortcut: (event: KeyboardEvent, commandId: ShortcutCommandId) => boolean
  onCopy?: () => Promise<boolean> | boolean
  onCut?: () => Promise<boolean> | boolean
  onPaste?: () => Promise<boolean> | boolean
  onRename?: () => Promise<boolean> | boolean
  onDelete?: (permanent: boolean) => Promise<boolean> | boolean
  onDeletePermanentFast?: () => Promise<boolean> | boolean
  onProperties?: () => Promise<boolean> | boolean
  onOpenConsole?: () => Promise<boolean> | boolean
  onRefresh?: () => Promise<boolean> | boolean
  onToggleView?: () => Promise<void> | void
  onToggleHidden?: () => Promise<void> | void
  onSelectAll?: () => Promise<boolean> | boolean
  onUndo?: () => Promise<boolean> | boolean
  onRedo?: () => Promise<boolean> | boolean
  onToggleSettings?: () => Promise<boolean> | boolean
}

export const createGlobalShortcuts = ({
  isBookmarkModalOpen,
  searchMode,
  setSearchMode,
  focusPath,
  onTypeChar,
  onRemoveChar,
  getSelectedPaths,
  findEntryByPath,
  openBookmarkModal,
  goBack,
  goForward,
  isShortcut,
  onCopy,
  onCut,
  onPaste,
  onRename,
  onDelete,
  onDeletePermanentFast,
  onProperties,
  onOpenConsole,
  onRefresh,
  onToggleView,
  onToggleHidden,
  onSelectAll,
  onUndo,
  onRedo,
  onToggleSettings,
}: ShortcutArgs) => {
  const isEditableTarget = (target: EventTarget | null) => {
    if (!(target instanceof HTMLElement)) return false
    const tag = target.tagName.toLowerCase()
    return (
      target.isContentEditable ||
      tag === 'input' ||
      tag === 'textarea' ||
      tag === 'select'
    )
  }

  const handleGlobalKeydown = async (event: KeyboardEvent) => {
    if (isBookmarkModalOpen()) return
    const editable = isEditableTarget(event.target)

    if (!event.ctrlKey && !event.metaKey && !event.altKey) {
      if (editable) return
      // Go by the character typed, not by the key: its place differs between layouts.
      if (/^[\p{L}\p{N}]$/u.test(event.key)) {
        const handled = await onTypeChar(event.key)
        if (handled) {
          event.preventDefault()
          event.stopPropagation()
        }
        return
      }
    }

    const backShortcut = isShortcut(event, 'go_back')
    const forwardShortcut = isShortcut(event, 'go_forward')
    if (event.repeat && !backShortcut && !forwardShortcut) {
      // Holding a key runs its command once, but the WebView must not see the
      // repeats either: it reloads the page on F5.
      if (!editable && DEFAULT_SHORTCUTS.some(({ commandId }) => isShortcut(event, commandId))) {
        event.preventDefault()
        event.stopPropagation()
      }
      return
    }

    if (isShortcut(event, 'open_settings') && onToggleSettings) {
      if (editable) return
      const handled = await onToggleSettings()
      if (handled !== false) {
        event.preventDefault()
        event.stopPropagation()
      }
      return
    }

    if (isShortcut(event, 'search')) {
      if (editable) return
      event.preventDefault()
      event.stopPropagation()
      if (!searchMode()) {
        await setSearchMode(true)
      }
      focusPath()
      return
    }

    if (isShortcut(event, 'bookmarks')) {
      if (editable) return
      event.preventDefault()
      event.stopPropagation()
      const selectedPaths = getSelectedPaths()
      if (selectedPaths.length === 1) {
        const entry = findEntryByPath(selectedPaths[0])
        if (entry && entry.kind === 'dir') {
          await openBookmarkModal(entry)
        }
      }
      return
    }

    if (isShortcut(event, 'copy')) {
      if (editable) return
      if (onCopy) {
        await onCopy()
      }
      event.preventDefault()
      event.stopPropagation()
      return
    }

    if (isShortcut(event, 'cut')) {
      if (editable) return
      if (onCut) {
        await onCut()
      }
      event.preventDefault()
      event.stopPropagation()
      return
    }

    if (isShortcut(event, 'paste')) {
      if (editable) return
      if (onPaste) {
        await onPaste()
      }
      event.preventDefault()
      event.stopPropagation()
      return
    }

    if (isShortcut(event, 'properties') && onProperties) {
      if (editable) return
      const handled = await onProperties()
      if (handled) {
        event.preventDefault()
        event.stopPropagation()
      }
      return
    }

    if (isShortcut(event, 'open_console') && onOpenConsole) {
      if (editable) return
      const handled = await onOpenConsole()
      if (handled) {
        event.preventDefault()
        event.stopPropagation()
      }
      return
    }

    if (isShortcut(event, 'refresh') && onRefresh) {
      if (editable) return
      // Cancel the WebView default synchronously, before waiting for folder I/O.
      // A slow or failed refresh must never become a browser-page reload.
      event.preventDefault()
      event.stopPropagation()
      await onRefresh()
      return
    }

    if (isShortcut(event, 'toggle_view') && onToggleView) {
      if (editable) return
      await onToggleView()
      event.preventDefault()
      event.stopPropagation()
      return
    }

    if (isShortcut(event, 'toggle_hidden') && onToggleHidden) {
      if (editable) return
      await onToggleHidden()
      event.preventDefault()
      event.stopPropagation()
      return
    }

    if (isShortcut(event, 'rename') && onRename) {
      if (editable) return
      const handled = await onRename()
      if (handled) {
        event.preventDefault()
        event.stopPropagation()
      }
      return
    }

    if (isShortcut(event, 'select_all') && onSelectAll) {
      if (editable) return
      const handled = await onSelectAll()
      if (handled) {
        event.preventDefault()
        event.stopPropagation()
      }
      return
    }

    if (isShortcut(event, 'undo') && onUndo) {
      if (editable) return
      const handled = await onUndo()
      if (handled) {
        event.preventDefault()
        event.stopPropagation()
      }
      return
    }

    if (isShortcut(event, 'redo') && onRedo) {
      if (editable) return
      const handled = await onRedo()
      if (handled) {
        event.preventDefault()
        event.stopPropagation()
      }
      return
    }

    if (isShortcut(event, 'delete_permanently') && onDeletePermanentFast) {
      if (editable) return
      const handled = await onDeletePermanentFast()
      if (handled) {
        event.preventDefault()
        event.stopPropagation()
      }
      return
    }

    if (isShortcut(event, 'delete_to_wastebasket') && onDelete) {
      if (editable) return
      const handled = await onDelete(false)
      if (handled) {
        event.preventDefault()
        event.stopPropagation()
      }
      return
    }

    if (backShortcut || forwardShortcut) {
      if (editable) return
      event.preventDefault()
      event.stopPropagation()
      // Holding the key erases a filter or search, and then stops there.
      if (await onRemoveChar() || event.repeat) return
      if (forwardShortcut) {
        void goForward()
      } else {
        void goBack()
      }
    }
  }

  return { handleGlobalKeydown }
}

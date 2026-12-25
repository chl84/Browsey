import { hitTestGridVirtualized } from '../selection/lassoHitTest'
import { isServerAddress } from '../helpers/location'
import { isScrollbarClick } from '../helpers/scrollbar'
import { applyWheelScrollAssist } from '../helpers/wheelScrollHelper'
import { blurTextEntryTargetOnEscape } from '@/shared/lib/escapeBlur'
import type { Entry } from '../model/types'
import { createPrimaryClickGuard } from '../selection/primaryClick'
import type { CurrentView } from '../context/createContextActions'
import { createGridKeyboardHandler } from './createGridKeyboardHandler'

type ViewMode = 'list' | 'grid'
type Mode = 'address' | 'filter'

const AUTO_EXTRACT_ON_OPEN_SUFFIXES = [
  '.tar.gz',
  '.tgz',
  '.tar.bz2',
  '.tbz2',
  '.tar.xz',
  '.txz',
  '.tar.zst',
  '.tzst',
  '.tar',
  '.zip',
  '.7z',
  '.rar',
  '.gz',
  '.bz2',
  '.xz',
  '.zst',
]

const shouldAutoExtractOnOpen = (entry: Entry) => {
  if (entry.kind !== 'file') return false
  const name = entry.name.toLowerCase()
  return AUTO_EXTRACT_ON_OPEN_SUFFIXES.some((suffix) => name.endsWith(suffix))
}

type Deps = {
  getViewMode: () => ViewMode
  getMode: () => Mode
  setPathInput: (value: string) => void
  getPathInput: () => string
  isInputFocused: () => boolean
  getCurrentPath: () => string
  isSearchSessionEnabled: () => boolean
  getRowsEl: () => HTMLDivElement | null
  getHeaderEl: () => HTMLDivElement | null
  getFilteredEntries: () => Entry[]
  getSelected: () => Set<string>
  setSelected: (next: Set<string>) => void
  getAnchorIndex: () => number | null
  setAnchorIndex: (next: number | null) => void
  getCaretIndex: () => number | null
  setCaretIndex: (next: number | null) => void
  getRowHeight: () => number
  getDoubleClickMs: () => number
  isEditableTarget: (target: EventTarget | null) => boolean
  hasAppShortcut: (event: KeyboardEvent) => boolean
  handleGlobalKeydown: (event: KeyboardEvent) => void | Promise<void>
  transitionToAddressMode: (options?: {
    path?: string
    blur?: boolean
    reloadOnDisable?: boolean
    skipToggle?: boolean
  }) => Promise<void>
  blurPathInput: () => void
  ensureGridVisible: (index: number) => void
  getRowsKeydownHandler: () => ((event: KeyboardEvent) => void) | null
  getRowSelectionHandler: () => ((entry: Entry, absoluteIndex: number, event: MouseEvent) => void) | null
  selectionBox: ReturnType<typeof import('../selection/createSelectionBox').createSelectionBox>
  getGridCols: () => number
  getGridCardWidth: () => number
  getGridRowHeight: () => number
  getGridGap: () => number
  handleRowsScroll: () => void
  handleGridScroll: () => void
  handleRowsClick: (event: MouseEvent) => void
  currentView: () => CurrentView
  loadDir: (path: string) => Promise<void>
  openPartition: (path: string) => Promise<void>
  canExtractPaths: (paths: string[]) => Promise<boolean>
  extractEntries: (entries: Entry[]) => Promise<void>
  open: (entry: Entry) => void | Promise<void>
  showToast: (message: string) => void
  isBlockingModalOpen: () => boolean
  isContextMenuOpen: () => boolean
  closeContextMenu: () => void
  isBlankMenuOpen: () => boolean
  closeBlankContextMenu: () => void
  suppressHoverMs?: number
}

export const useExplorerInputHandlers = (deps: Deps) => {
  let selectionDrag = false
  let pendingOpenCandidate: { path: string; atMs: number } | null = null
  let scrollHoverTimer: ReturnType<typeof setTimeout> | null = null

  const LASSO_GUTTER_WIDTH = 3
  const suppressHoverMs = deps.suppressHoverMs ?? 150

  const clearSelection = () => {
    deps.setSelected(new Set())
    deps.setAnchorIndex(null)
    deps.setCaretIndex(null)
  }

  const clearPendingOpenCandidate = () => {
    pendingOpenCandidate = null
  }

  const cleanupScrollHover = () => {
    if (scrollHoverTimer !== null) {
      clearTimeout(scrollHoverTimer)
      scrollHoverTimer = null
    }
    deps.getRowsEl()?.classList.remove('is-scrolling')
  }

  const inLassoGutter = (event: MouseEvent, el: HTMLElement | null) => {
    if (!el) return false
    const rect = el.getBoundingClientRect()
    return event.clientX <= rect.left + LASSO_GUTTER_WIDTH
  }

  const handleOpenEntry = async (entry: Entry) => {
    pendingOpenCandidate = null
    const view = deps.currentView()
    if (entry.kind === 'dir') {
      // The path bar and any search or filter follow once the folder is listed.
      // A starred server has to be connected first, like one in Network.
      const connects = view === 'network' || isServerAddress(entry.path)
      await (connects ? deps.openPartition(entry.path) : deps.loadDir(entry.path))
      return
    }
    if (shouldAutoExtractOnOpen(entry)) {
      if (view === 'trash') {
        // Extracted files would end up inside the trash folder, where nothing lists them.
        deps.showToast('Restore this archive before extracting it.')
        return
      }
      if (await deps.canExtractPaths([entry.path])) {
        await deps.extractEntries([entry])
        return
      }
    }
    deps.open(entry)
  }

  /** Enter opens what the user can see is selected, never just any listed item. */
  const selectedListedEntry = () => {
    const list = deps.getFilteredEntries()
    const selected = deps.getSelected()
    const index = deps.getCaretIndex() ?? deps.getAnchorIndex()
    const current = index === null ? undefined : list[index]
    return current && selected.has(current.path)
      ? current : list.find(entry => selected.has(entry.path))
  }

  const handleGridKeydown = createGridKeyboardHandler({
    getFilteredEntries: () => deps.getFilteredEntries(),
    selected: {
      subscribe: (run) => {
        run(deps.getSelected())
        return () => {}
      },
      set: (next: Set<string>) => deps.setSelected(next),
      update: (updater) => deps.setSelected(updater(deps.getSelected())),
    },
    anchorIndex: {
      subscribe: (run) => {
        run(deps.getAnchorIndex())
        return () => {}
      },
      set: (next: number | null) => deps.setAnchorIndex(next),
      update: (updater) => deps.setAnchorIndex(updater(deps.getAnchorIndex())),
    },
    caretIndex: {
      subscribe: (run) => {
        run(deps.getCaretIndex())
        return () => {}
      },
      set: (next: number | null) => deps.setCaretIndex(next),
      update: (updater) => deps.setCaretIndex(updater(deps.getCaretIndex())),
    },
    getGridCols: deps.getGridCols,
    ensureGridVisible: deps.ensureGridVisible,
    handleOpenEntry,
  })

  const isOpenClickCandidate = (event: MouseEvent) =>
    event.button === 0 &&
    !event.shiftKey &&
    !event.ctrlKey &&
    !event.metaKey &&
    !event.altKey

  const clickTimestampMs = (event: MouseEvent) => {
    const stamp = Number(event.timeStamp)
    return Number.isFinite(stamp) ? stamp : performance.now()
  }

  const resolveDoubleClickMs = () => {
    const configured = deps.getDoubleClickMs()
    return Math.min(600, Math.max(150, Math.round(configured)))
  }

  const handleRowClickWithOpen = (entry: Entry, absoluteIndex: number, event: MouseEvent) => {
    if (!rowClickGuard.accept(event)) {
      pendingOpenCandidate = null
      return
    }
    deps.getRowSelectionHandler()?.(entry, absoluteIndex, event)

    if (!isOpenClickCandidate(event)) {
      pendingOpenCandidate = null
      return
    }

    const nowMs = clickTimestampMs(event)
    const thresholdMs = resolveDoubleClickMs()

    if (
      pendingOpenCandidate &&
      pendingOpenCandidate.path === entry.path &&
      nowMs - pendingOpenCandidate.atMs <= thresholdMs
    ) {
      pendingOpenCandidate = null
      void handleOpenEntry(entry)
      return
    }

    pendingOpenCandidate = { path: entry.path, atMs: nowMs }
  }

  const rowClickGuard = createPrimaryClickGuard()
  const handleRowsMouseDown = (event: MouseEvent) => {
    rowClickGuard.down(event)
    const target = event.target as HTMLElement | null
    if (deps.getViewMode() === 'list') {
      const rowsEl = deps.getRowsEl()
      if (!rowsEl) return
      if (isScrollbarClick(event, rowsEl)) return
      if (inLassoGutter(event, rowsEl)) return
      if (target && target.closest('.row')) return
      event.preventDefault()
      rowsEl.focus()
      const list = deps.getFilteredEntries()
      if (list.length === 0) return
      selectionDrag = false
      const additive = event.ctrlKey || event.metaKey
      const subtractive = !additive && event.shiftKey
      const baseSelection = deps.getSelected()
      const baseAnchor = deps.getAnchorIndex()
      const baseCaret = deps.getCaretIndex()
      deps.selectionBox.start(event, {
        rowsEl,
        headerEl: deps.getHeaderEl(),
        entries: list,
        rowHeight: deps.getRowHeight(),
        onSelect: (paths: Set<string>, anchor: number | null, caret: number | null) => {
          if (subtractive) {
            const next = new Set(baseSelection)
            for (const path of paths) next.delete(path)
            const anchorPath = baseAnchor !== null ? list[baseAnchor]?.path : null
            const caretPath = baseCaret !== null ? list[baseCaret]?.path : null
            deps.setAnchorIndex(anchorPath && next.has(anchorPath) ? baseAnchor : null)
            deps.setCaretIndex(caretPath && next.has(caretPath) ? baseCaret : null)
            deps.setSelected(next)
          } else if (additive) {
            const merged = new Set(baseSelection)
            for (const path of paths) merged.add(path)
            deps.setSelected(merged)
            deps.setAnchorIndex(baseAnchor ?? anchor)
            deps.setCaretIndex(baseCaret ?? caret)
          } else {
            deps.setSelected(paths)
            deps.setAnchorIndex(anchor)
            deps.setCaretIndex(caret)
          }
        },
        onEnd: (didDrag: boolean) => {
          selectionDrag = didDrag
        },
      })
      return
    }

    const gridEl = event.currentTarget as HTMLDivElement | null
    if (!gridEl) return
    if (isScrollbarClick(event, gridEl)) return
    if (inLassoGutter(event, gridEl)) return
    if (target && target.closest('.card')) return
    const gridEntries = deps.getFilteredEntries()
    if (gridEntries.length === 0) return
    const style = getComputedStyle(gridEl)
    const gridPaddingLeft = parseFloat(style.paddingLeft) || 0
    const gridPaddingTop = parseFloat(style.paddingTop) || 0
    event.preventDefault()
    deps.blurPathInput()
    gridEl.focus()
    selectionDrag = false
    const additive = event.ctrlKey || event.metaKey
    const subtractive = !additive && event.shiftKey
    const baseSelection = deps.getSelected()
    const baseAnchor = deps.getAnchorIndex()
    const baseCaret = deps.getCaretIndex()
    deps.selectionBox.start(event, {
      rowsEl: gridEl,
      headerEl: null,
      entries: gridEntries,
      rowHeight: 1,
      hitTest: (rect) =>
        hitTestGridVirtualized(rect, gridEntries, {
          gridCols: deps.getGridCols(),
          cardWidth: deps.getGridCardWidth(),
          cardHeight: deps.getGridRowHeight(),
          gap: deps.getGridGap(),
          paddingLeft: gridPaddingLeft,
          paddingTop: gridPaddingTop,
        }),
      onSelect: (paths: Set<string>, anchor: number | null, caret: number | null) => {
        if (subtractive) {
          const next = new Set(baseSelection)
          for (const path of paths) next.delete(path)
          const anchorPath = baseAnchor !== null ? gridEntries[baseAnchor]?.path : null
          const caretPath = baseCaret !== null ? gridEntries[baseCaret]?.path : null
          deps.setAnchorIndex(anchorPath && next.has(anchorPath) ? baseAnchor : null)
          deps.setCaretIndex(caretPath && next.has(caretPath) ? baseCaret : null)
          deps.setSelected(next)
        } else if (additive) {
          const merged = new Set(baseSelection)
          for (const path of paths) merged.add(path)
          deps.setSelected(merged)
          deps.setAnchorIndex(baseAnchor ?? anchor ?? null)
          deps.setCaretIndex(baseCaret ?? caret ?? null)
        } else {
          deps.setSelected(paths)
          deps.setAnchorIndex(anchor ?? null)
          deps.setCaretIndex(caret ?? null)
        }
      },
      onEnd: (didDrag: boolean) => {
        selectionDrag = didDrag
      },
    })
  }

  const suppressHoverWhileScrolling = () => {
    const el = deps.getRowsEl()
    if (!el) return
    el.classList.add('is-scrolling')
    if (scrollHoverTimer !== null) {
      clearTimeout(scrollHoverTimer)
    }
    scrollHoverTimer = setTimeout(() => {
      scrollHoverTimer = null
      deps.getRowsEl()?.classList.remove('is-scrolling')
    }, suppressHoverMs)
  }

  const handleRowsScrollCombined = () => {
    suppressHoverWhileScrolling()
    if (deps.getViewMode() === 'list') {
      deps.handleRowsScroll()
    } else {
      deps.handleGridScroll()
    }
  }

  const handleRowsKeydownCombined = (event: KeyboardEvent) => {
    if (deps.isBlockingModalOpen() || deps.isEditableTarget(event.target)) return
    if (deps.getViewMode() === 'list') {
      // Individual rows own Enter. The collection needs its own activation
      // when focus returns here after a dialog or a virtualized row disappears.
      if (event.key.toLowerCase() === 'enter' && event.target === deps.getRowsEl()) {
        if (event.defaultPrevented) return
        const entry = selectedListedEntry()
        if (entry) {
          event.preventDefault()
          event.stopPropagation()
          void handleOpenEntry(entry)
        }
        return
      }
      deps.getRowsKeydownHandler()?.(event)
    } else {
      handleGridKeydown(event)
    }
  }

  const handleWheelCombined = (event: WheelEvent) => {
    const rowsEl = deps.getRowsEl()
    if (!rowsEl) return
    applyWheelScrollAssist(rowsEl, event)
  }

  const handleRowsClickSafe = (event: MouseEvent) => {
    if (selectionDrag) {
      selectionDrag = false
      pendingOpenCandidate = null
      return
    }
    if (isScrollbarClick(event, deps.getRowsEl())) return
    if (deps.getViewMode() === 'grid') {
      const target = event.target as HTMLElement | null
      if (target && target.closest('.card')) return
      pendingOpenCandidate = null
      if (deps.getSelected().size > 0) {
        clearSelection()
      }
      return
    }
    pendingOpenCandidate = null
    deps.handleRowsClick(event)
  }

  // The dialog that has focus handles its own Escape. When focus is on the page
  // instead, because a focused button was disabled or removed, the last dialog in
  // the document is the one on top.
  const passEscapeToTopDialog = (event: KeyboardEvent) => {
    if (event.target instanceof Element && event.target.closest('[role="dialog"]')) return
    event.preventDefault()
    event.stopPropagation()
    Array.from(document.querySelectorAll('[role="dialog"]')).at(-1)
      ?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
  }

  const handleDocumentKeydown = (event: KeyboardEvent) => {
    if (event.defaultPrevented) {
      return
    }
    // Menus own their keyboard navigation and activation. This handler runs
    // in capture phase, before their local key handlers.
    if (event.target instanceof Element && event.target.closest('[role="menu"]')) return
    // An open ComboBox consumes Escape locally and restores its trigger focus.
    if (
      event.key === 'Escape' &&
      event.target instanceof Element &&
      event.target.closest('.combo[data-open="true"]')
    ) return
    if (blurTextEntryTargetOnEscape(event)) {
      return
    }

    const key = event.key.toLowerCase()
    const rowsEl = deps.getRowsEl()
    const inRows = rowsEl?.contains(event.target as Node) ?? false

    if (deps.isBlockingModalOpen()) {
      if (key === 'escape') passEscapeToTopDialog(event)
      return
    }

    const commandKey = event.ctrlKey || event.metaKey
    if ((commandKey || event.altKey) && !deps.isEditableTarget(event.target)) {
      if (key === 'control' || key === 'meta' || key === 'alt' || key === 'shift') {
        return
      }
      if (commandKey && event.shiftKey && !event.altKey && key === 'i') {
        return
      }
      const hasAppShortcut = deps.hasAppShortcut(event)
      if (commandKey || hasAppShortcut) {
        event.preventDefault()
        event.stopPropagation()
        // A shortcut on Enter, Tab or an arrow must not also open or move.
        if (hasAppShortcut) void deps.handleGlobalKeydown(event)
        return
      }
    }

    if (
      key === 'tab' &&
      deps.getMode() === 'filter' &&
      !event.shiftKey &&
      rowsEl &&
      !inRows &&
      deps.getPathInput().length > 0
    ) {
      const list = deps.getFilteredEntries()
      if (list.length > 0) {
        event.preventDefault()
        event.stopPropagation()
        deps.setSelected(new Set([list[0].path]))
        deps.setAnchorIndex(0)
        deps.setCaretIndex(0)
        const selector =
          deps.getViewMode() === 'grid'
            ? '.card[data-index="0"]'
            : '.row-viewport .row[data-index="0"]'
        const targetEl = rowsEl.querySelector<HTMLElement>(selector)
        if (targetEl) {
          targetEl.focus()
          targetEl.scrollIntoView({ block: 'nearest' })
        } else {
          rowsEl.focus()
        }
        if (deps.getViewMode() === 'grid') {
          deps.ensureGridVisible(0)
        }
        return
      }
    }

    // A focused button or link owns Enter. With no focus it belongs to the selection.
    const nothingFocused = event.target === document.body || event.target === document.documentElement
    if (key === 'enter' && (inRows || nothingFocused)) {
      if (event.repeat) {
        // Holding Enter must not open a file again or walk down through folders.
        event.preventDefault()
        event.stopPropagation()
        return
      }
      const entry = nothingFocused ? selectedListedEntry() : undefined
      if (entry) {
        event.preventDefault()
        event.stopPropagation()
        const index = deps.getFilteredEntries().indexOf(entry)
        deps.setAnchorIndex(index)
        deps.setCaretIndex(index)
        void handleOpenEntry(entry)
        return
      }
    }

    const arrowNav = ['arrowdown', 'arrowup', 'home', 'end'].includes(key)
    const arrowHoriz = key === 'arrowleft' || key === 'arrowright'
    if (
      (arrowNav || (arrowHoriz && deps.getViewMode() === 'grid')) &&
      !deps.isEditableTarget(event.target) &&
      rowsEl &&
      !inRows
    ) {
      const list = deps.getFilteredEntries()
      if (list.length > 0) {
        event.preventDefault()
        event.stopPropagation()
        rowsEl.focus()
        handleRowsKeydownCombined(event)
        return
      }
    }

    if (key === 'escape') {
      if (deps.isContextMenuOpen()) {
        event.preventDefault()
        event.stopPropagation()
        deps.closeContextMenu()
        return
      }
      if (deps.isBlankMenuOpen()) {
        event.preventDefault()
        event.stopPropagation()
        deps.closeBlankContextMenu()
        return
      }
      if (deps.getMode() === 'filter') {
        event.preventDefault()
        event.stopPropagation()
        void deps.transitionToAddressMode({ path: deps.getCurrentPath(), blur: true })
        return
      }
      if (deps.isSearchSessionEnabled()) {
        event.preventDefault()
        event.stopPropagation()
        void deps.transitionToAddressMode({ path: deps.getCurrentPath(), blur: true })
        return
      }
      if (deps.isInputFocused() && deps.getMode() === 'address') {
        event.preventDefault()
        event.stopPropagation()
        deps.setPathInput(deps.getCurrentPath())
        deps.blurPathInput()
        return
      }
      if (inRows) {
        event.preventDefault()
        event.stopPropagation()
        clearSelection()
        return
      }
      if (deps.getSelected().size > 0) {
        clearSelection()
      }
    }

    void deps.handleGlobalKeydown(event)
  }

  return {
    handleDocumentKeydown,
    handleOpenEntry,
    handleRowClickWithOpen,
    handleRowsMouseDown,
    handleRowsScrollCombined,
    handleRowsKeydownCombined,
    handleWheelCombined,
    handleRowsClickSafe,
    clearPendingOpenCandidate,
    cleanupScrollHover,
    clearSelection,
  }
}

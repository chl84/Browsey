import { onDestroy } from 'svelte'
import { derived, get, writable } from 'svelte/store'
import { getErrorMessage } from '@/shared/lib/error'
import { useDragDrop } from './useDragDrop'
import { createNativeFileDrop, type DropPosition } from './createNativeFileDrop'
import { createDragNavigation } from './createDragNavigation'
import { findDropTarget, isDropDirectoryPath, wastebasketDropPath } from './dropTargets'
import { canTrashPaths } from '../services/trash.service'
import { entriesForAction } from '../selection/selection'
import { normalizePath } from '../utils'
import { resolveDropClipboardMode, type PasteSources } from '../services/clipboard.service'
import { fileDragStartMode, hasNativeFileDragBridge } from './fileDragPayload'
import { cloudDragToken, isCloudDragOffer, prepareCloudDrag, resolveCloudDrag } from './cloudDrag'
import type { Entry } from '../model/types'
import type { CurrentView } from '../context/createContextActions'

type Deps = {
  currentView: () => CurrentView
  currentPath: () => string
  getSelectedSet: () => Set<string>
  /** The entries that are listed, after filters. */
  getEntries: () => Entry[]
  handleTrashDrop?: (paths: string[]) => Promise<boolean>
  loadDir: (path: string) => Promise<void>
  isBlocked: () => boolean
  isSearchActive: () => boolean
  handlePasteOrMove: (dest: string, input: PasteSources) => Promise<boolean>
  showToast: (msg: string, durationMs?: number) => void
}

type Mode = 'copy' | 'cut'
type DragAction = 'copy' | 'move' | 'trash' | null
type Modifiers = Pick<DragEvent, 'ctrlKey' | 'metaKey' | 'shiftKey'>
const isCloudPath = (path: string) => path.startsWith('rclone://')
const mixedSelection = (paths: string[]) => paths.some(isCloudPath) && !paths.every(isCloudPath)
const noModifiers: Modifiers = { ctrlKey: false, metaKey: false, shiftKey: false }
// WebKitGTK can report one gesture both as a DOM drop and as a native drop.
const DUPLICATE_DROP_MS = 2000

export const useExplorerDragDrop = (deps: Deps) => {
  const dragDrop = useDragDrop()
  const dragState = dragDrop.state
  // Position changes must not republish ExplorerShell's complete prop bags.
  const dragTargetPath = derived(dragState, state => state.target)
  const dragPathsLength = derived(dragState, state => state.paths.length)
  const dragging = derived(dragState, state => state.dragging)
  const dragAction = writable<DragAction>(null)
  const dragGhostVisible = writable(false)
  let dragPaths: string[] = []
  let external = false
  let cloudSource: ReturnType<typeof prepareCloudDrag> | null = null
  let incomingCloudToken: string | null = null
  let incomingCloud: Promise<string[]> | null = null
  const receivedCloud = new Map<string, number>()
  const consumeCloud = (token: string) => {
    for (const [offer, expiry] of receivedCloud) if (expiry < Date.now()) receivedCloud.delete(offer)
    if (receivedCloud.has(token)) return false
    if (receivedCloud.size >= 128) receivedCloud.delete(receivedCloud.keys().next().value!)
    receivedCloud.set(token, Date.now() + 120_000)
    return true
  }
  let sourceOutside = false
  let navigating = false
  let transferring = false
  let runningDrop: { paths: string[]; expires: number } | null = null
  let session = 0
  let previewToken = 0
  let modifiers = noModifiers
  let sourceMode: Mode | null = null
  let lastPoint: DropPosition | null = null
  let hoverOpenedAt: DropPosition | null = null
  let highlighted: HTMLElement | null = null
  let listening = false
  // WebKitGTK can finish the DOM source before Tauri delivers its native drop.
  // Keep only a successful same-window completion, never an abandoned offer.
  let completedDrop: {
    paths: string[]
    dest: string
    point: DropPosition
    mode: Mode | null
    expires: number
    cloudToken?: string
    canTrash?: boolean
  } | null = null
  const modeCache = new Map<string, Promise<Mode>>()
  const resolvedModes = new Map<string, Mode>()
  let sourceEntries = new Map<string, Entry>()
  const trashChecks = new Map<string, Promise<boolean>>()
  const trashResults = new Map<string, boolean>()
  const blocked = () => deps.isBlocked() || navigating || transferring
  const samePaths = (a: string[], b: string[]) => a.length === b.length && a.every((path, i) => path === b[i])
  const explainRunningTransfer = () => deps.showToast('Finish or cancel the current transfer first')

  const clearTarget = () => {
    highlighted?.removeAttribute('data-drop-active')
    highlighted = null
    dragDrop.setTarget(null)
    dragAction.set(null)
    previewToken += 1
  }

  const navigation = createDragNavigation({
    canNavigate: () => !blocked() && dragPaths.length > 0,
    open: (path) => {
      if (normalizePath(path) === normalizePath(deps.currentPath())) return
      const token = session
      navigating = true
      navigation.stop()
      clearTarget()
      void deps.loadDir(path).catch(error => {
        deps.showToast(`Could not open folder: ${getErrorMessage(error)}`)
      }).finally(() => {
        navigating = false
        // Do not auto-open a second folder that appears under a stationary pointer.
        if (token === session) hoverOpenedAt = lastPoint ? { ...lastPoint } : null
      })
    },
    onScroll: (point) => updateAt(point),
  })

  const handleRowDragEnd = () => {
    cloudSource?.release()
    cloudSource = null
    incomingCloudToken = null
    incomingCloud = null
    completedDrop = null
    session += 1
    dragPaths = []
    external = false
    sourceOutside = false
    dragGhostVisible.set(false)
    modifiers = noModifiers
    sourceMode = null
    lastPoint = null
    hoverOpenedAt = null
    navigation.stop()
    clearTarget()
    dragDrop.end()
    modeCache.clear()
    resolvedModes.clear()
    sourceEntries.clear()
    trashChecks.clear()
    trashResults.clear()
  }

  const hidePreview = () => {
    dragGhostVisible.set(false)
    navigation.stop()
    clearTarget()
    lastPoint = null
    if (dragPaths.length && !external) sourceOutside = true
  }

  const showPreview = () => {
    if (transferring) return
    sourceOutside = false
    dragGhostVisible.set(dragPaths.length > 0)
  }

  const checkTrash = (paths: string[]): Promise<boolean> => {
    if (!deps.handleTrashDrop || !paths.length || mixedSelection(paths)) return Promise.resolve(false)
    const key = JSON.stringify(paths)
    const cached = trashChecks.get(key)
    if (cached) return cached
    const token = session
    const result = paths.some(isCloudPath)
      ? Promise.resolve(paths.every(path => sourceEntries.get(path)?.capabilities?.canTrash === true))
      : paths.every(isDropDirectoryPath) ? canTrashPaths(paths) : Promise.resolve(false)
    const check = result.catch(() => false).then(allowed => {
      if (token === session) {
        trashResults.set(key, allowed)
        // Capabilities are fetched once, only over Wastebasket. Never repaint
        // a later drag or a different destination when a remote reply arrives.
        if (!transferring && lastPoint && targetAt(lastPoint)?.path === wastebasketDropPath) updateAt(lastPoint)
      }
      return allowed
    })
    trashChecks.set(key, check)
    return check
  }

  const canDrop = (paths: string[], dest: string) => {
    if (blocked() || !paths.length || mixedSelection(paths)) return false
    if (dest === wastebasketDropPath) {
      if (sourceMode === 'copy' || incomingCloudToken) return false
      void checkTrash(paths)
      return trashResults.get(JSON.stringify(paths)) === true
    }
    return isDropDirectoryPath(dest) && dragDrop.canDropOn(paths, dest)
  }

  // External native events carry no modifier keys: always copy incoming files.
  // An explicit local start action matches the native offer. Otherwise use the
  // current internal drop event, never stale keyboard state.
  const resolveMode = (paths: string[], dest: string, keys: Modifiers, native = external): Promise<Mode> => {
    if (native) return Promise.resolve('copy')
    if (sourceMode) return Promise.resolve(sourceMode)
    if (keys.ctrlKey || keys.metaKey) return Promise.resolve('copy')
    if (keys.shiftKey) return Promise.resolve('cut')
    if (paths.some(isCloudPath) || isCloudPath(dest)) return Promise.resolve('copy')
    const key = JSON.stringify([paths, dest])
    const cached = modeCache.get(key)
    if (cached) return cached
    const token = session
    const result = resolveDropClipboardMode(paths, dest, false).then(mode => {
      if (token === session) resolvedModes.set(key, mode)
      return mode
    })
    modeCache.set(key, result)
    return result
  }

  const preview = (dest: string, event?: DragEvent) => {
    const token = ++previewToken
    dragDrop.setTarget(dest)
    if (dest === wastebasketDropPath) {
      dragAction.set('trash')
      if (event?.dataTransfer) event.dataTransfer.dropEffect = 'move'
      return
    }
    const known = external ? 'copy' : sourceMode ?? (modifiers.ctrlKey || modifiers.metaKey ? 'copy'
      : modifiers.shiftKey ? 'cut'
      : dragPaths.some(isCloudPath) || isCloudPath(dest) ? 'copy'
      : resolvedModes.get(JSON.stringify([dragPaths, dest])))
    const action = known === 'copy' ? 'copy' : known === 'cut' ? 'move' : null
    dragAction.set(action)
    // The browser only reads dropEffect synchronously during dragover.
    if (event?.dataTransfer) event.dataTransfer.dropEffect = action ?? 'none'
    void resolveMode([...dragPaths], dest, modifiers).then(mode => {
      if (token !== previewToken || get(dragState).target !== dest || blocked()) return
      const action = mode === 'copy' ? 'copy' : 'move'
      dragAction.set(action)
    }).catch(() => {
      if (token === previewToken) clearTarget()
    })
  }

  const targetAt = (point: DropPosition) => findDropTarget(point,
    deps.currentView() === 'dir' && !deps.isSearchActive() ? deps.currentPath() : null)

  const showTrashCheck = (path: string) => {
    if (path !== wastebasketDropPath || sourceMode === 'copy' || blocked()) return
    const key = JSON.stringify(dragPaths)
    if (trashChecks.has(key) && !trashResults.has(key)) {
      dragDrop.setTarget(path)
      dragAction.set(null)
    }
  }

  const updateAt = (point: DropPosition, event?: DragEvent) => {
    if (transferring) return
    showPreview()
    if (hoverOpenedAt && (hoverOpenedAt.x !== point.x || hoverOpenedAt.y !== point.y)) hoverOpenedAt = null
    lastPoint = point
    dragDrop.setPosition(point.x, point.y)
    const target = blocked() ? null : targetAt(point)
    const allowed = target && canDrop(dragPaths, target.path) ? target : null
    if (allowed) {
      // Recheck every hover, but do not clear/reapply the same destination and
      // highlight: that republishes listing props for pure pointer movement.
      if (highlighted !== allowed.element) {
        highlighted?.removeAttribute('data-drop-active')
        highlighted = allowed.element
        highlighted.setAttribute('data-drop-active', 'true')
      }
      preview(allowed.path, event)
    } else {
      clearTarget()
      if (target) showTrashCheck(target.path)
      if (event?.dataTransfer) event.dataTransfer.dropEffect = 'none'
    }
    if (blocked()) navigation.stop()
    else navigation.update(point, !hoverOpenedAt && allowed && allowed.path !== deps.currentPath() ? allowed : null)
  }

  const performDrop = async (
    dest: string | null,
    paths: string[],
    keys: Modifiers,
    native: boolean,
    completedMode?: Mode | null,
    completedCanTrash?: boolean,
  ) => {
    if (transferring) return
    const trash = dest === wastebasketDropPath
    const accepted = dest !== null && (trash
      ? !blocked() && sourceMode !== 'copy' && !incomingCloudToken && paths.length > 0 && !mixedSelection(paths) && !!deps.handleTrashDrop
      : canDrop(paths, dest))
    const token = session
    hidePreview()
    if (!accepted || !dest) {
      handleRowDragEnd()
      return
    }
    // A DOM self-drop may finish before its duplicate native event arrives.
    // Remember the opaque offer too, not just the original cloud paths.
    if (cloudSource) consumeCloud(cloudSource.token)
    transferring = true
    runningDrop = { paths, expires: Date.now() + DUPLICATE_DROP_MS }
    try {
      if (trash) {
        const trashAllowed = completedCanTrash ?? await checkTrash(paths)
        if (!trashAllowed) {
          if (token === session) deps.showToast('These items cannot be moved to the trash. Nothing was deleted.')
          return
        }
        if (token !== session || deps.isBlocked()) return
        await deps.handleTrashDrop?.([...paths])
        return
      }
      const mode = completedMode ?? await resolveMode(paths, dest, keys, native)
      if (token !== session || deps.isBlocked()) return
      // Snapshot destination, sources and action before entering conflict/paste orchestration.
      await deps.handlePasteOrMove(dest, { paths, mode })
    } catch (error) {
      deps.showToast(`Drop failed: ${getErrorMessage(error)}`)
    } finally {
      transferring = false
      handleRowDragEnd()
    }
  }

  const receiveCloudHover = (token: string, point: DropPosition) => {
    if (incomingCloudToken !== token) {
      handleRowDragEnd()
      external = true
      incomingCloudToken = token
      const generation = session
      incomingCloud = resolveCloudDrag(token, false)
      void incomingCloud.then(paths => {
        if (generation !== session || incomingCloudToken !== token || transferring) return
        dragPaths = [...paths]
        dragState.set({ dragging: true, paths: [...paths], target: null, position: lastPoint ?? point })
        if (lastPoint) updateAt(lastPoint)
      }).catch(() => {
        if (generation === session && !transferring) clearTarget()
      })
    }
    lastPoint = point
    if (dragPaths.length) updateAt(point)
  }

  const nativeDrop = createNativeFileDrop({
    onHover: (paths, point) => {
      if (transferring) return
      const cloudToken = cloudDragToken(paths)
      if (cloudToken) {
        if (receivedCloud.has(cloudToken)) { hidePreview(); return }
        if (cloudSource?.token === cloudToken) updateAt(point)
        else receiveCloudHover(cloudToken, point)
        return
      }
      if (isCloudDragOffer(paths)) { clearTarget(); return }
      if (paths.some(isCloudPath)) {
        clearTarget()
        return
      }
      if (dragPaths.length && !external) {
        if (paths.length === dragPaths.length && paths.every((path, i) => path === dragPaths[i])) {
          updateAt(point)
          return
        }
        if (!sourceOutside) return
        // A different native offer after leaving cannot be this source's return.
        // Recover even when WebKit omitted the previous source's DOM dragend.
        handleRowDragEnd()
      }
      if (!external || paths.length !== dragPaths.length || paths.some((path, i) => path !== dragPaths[i])) {
        external = true
        dragPaths = [...paths]
        dragState.set({ dragging: paths.length > 0, paths: [...paths], target: null, position: point })
      }
      updateAt(point)
    },
    onLeave: () => {
      if (external && !transferring) handleRowDragEnd()
      else hidePreview()
    },
    onDrop: async (paths, point) => {
      if (transferring) {
        const token = cloudDragToken(paths)
        const duplicate = token ? receivedCloud.has(token)
          : runningDrop !== null && runningDrop.expires >= Date.now() && samePaths(paths, runningDrop.paths)
        if (!duplicate) explainRunningTransfer()
        return
      }
      const dest = blocked() ? null : targetAt(point)?.path ?? null
      const cloudToken = cloudDragToken(paths)
      if (cloudToken) {
        const completed = completedDrop
        completedDrop = null
        if (completed?.cloudToken === cloudToken && completed.expires >= Date.now()
          && dest === completed.dest && point.x === completed.point.x && point.y === completed.point.y) {
          if (!consumeCloud(cloudToken)) return
          await performDrop(dest, completed.paths, noModifiers, false, completed.mode, completed.canTrash)
          return
        }
        if (cloudSource?.token === cloudToken) {
          await performDrop(dest, [...dragPaths], modifiers, false)
          return
        }
        if (!dest || dest === wastebasketDropPath) { handleRowDragEnd(); return }
        if (!consumeCloud(cloudToken)) { handleRowDragEnd(); return }
        // Verification is fresh at drop, before conflict checks or any writes.
        // Native incoming references have no authority to move or trash originals.
        const generation = session
        transferring = true
        hidePreview()
        try {
          const sources = await resolveCloudDrag(cloudToken, true)
          if (generation !== session || deps.isBlocked()) return
          transferring = false
          incomingCloudToken = cloudToken
          await performDrop(dest, sources, noModifiers, true, 'copy')
        } finally {
          transferring = false
          handleRowDragEnd()
        }
        return
      }
      if (isCloudDragOffer(paths)) { handleRowDragEnd(); return }
      if (paths.some(isCloudPath)) {
        handleRowDragEnd()
        return
      }
      const completed = completedDrop
      completedDrop = null
      if (completed && completed.expires >= Date.now() && dest === completed.dest
        && point.x === completed.point.x && point.y === completed.point.y
        && paths.length === completed.paths.length && paths.every((path, i) => path === completed.paths[i])) {
        await performDrop(dest, [...paths], noModifiers, false, completed.mode)
        return
      }
      if (dragPaths.length && !external) {
        // URI exports can re-enter this same webview through Tauri's native drop
        // interceptor. Preserve internal modifiers and route exactly once.
        if (paths.length === dragPaths.length && paths.every((path, i) => path === dragPaths[i])) {
          await performDrop(dest, [...dragPaths], modifiers, false)
          return
        }
        if (!sourceOutside) return
        handleRowDragEnd()
      }
      await performDrop(dest, [...paths], noModifiers, true)
    },
    onError: error => deps.showToast(`Drop failed: ${getErrorMessage(error)}`),
  })

  const handleRowDragStart = (entry: Entry, event: DragEvent) => {
    if (blocked() || deps.currentView() === 'network' || deps.currentView() === 'trash') {
      event.preventDefault()
      if (transferring) explainRunningTransfer()
      return
    }
    const dragged = entriesForAction(deps.getEntries(), deps.getSelectedSet(), entry)
    const paths = dragged.map(item => item.path)
    if (mixedSelection(paths)) {
      event.preventDefault()
      deps.showToast('Drag local files and cloud files separately')
      return
    }
    handleRowDragEnd()
    dragPaths = paths
    if (paths.some(isCloudPath)) sourceEntries = new Map(dragged.map(item => [item.path, item]))
    sourceMode = paths.some(isCloudPath) ? null : fileDragStartMode(event)
    modifiers = event
    if (paths.every(isCloudPath) && hasNativeFileDragBridge()) {
      const offer = prepareCloudDrag(paths)
      cloudSource = offer
      void offer.ready.catch(error => {
        if (cloudSource === offer) deps.showToast(`Cloud drag unavailable: ${getErrorMessage(error)}`)
      })
    }
    dragDrop.start(paths, event, cloudSource?.payload)
    dragGhostVisible.set(get(dragState).dragging)
  }

  // Document capture gives every destination (including empty list/grid space and
  // mounted sidebar drives) identical guards and prevents bubbling double transfers.
  const handleDocumentDragOver = (event: DragEvent) => {
    if (!dragPaths.length || external) return
    event.preventDefault()
    event.stopPropagation()
    modifiers = event
    updateAt({ x: event.clientX, y: event.clientY }, event)
  }
  const handleDocumentDrop = (event: DragEvent) => {
    if (!dragPaths.length || external) return
    event.preventDefault()
    event.stopPropagation()
    const target = blocked() ? null : targetAt({ x: event.clientX, y: event.clientY })
    void performDrop(target?.path ?? null, [...dragPaths], event, false)
  }
  const handleDocumentLeave = (event: DragEvent) => {
    if (event.relatedTarget !== null) return
    if (event.target !== document && event.target !== document.documentElement) {
      // A row/child leave is not proof of leaving the webview. Keep the label's
      // DOM node alive between files; native leave/blur handles window exits.
      navigation.stop()
      clearTarget()
      lastPoint = null
      return
    }
    hidePreview()
  }
  const handleBlur = () => {
    if (dragPaths.length && !external && !transferring) {
      // Crossing into another app must not discard the source session.
      // Re-entering Browsey must retain its selection and explicit start action.
      hidePreview()
      return
    }
    if (!transferring) {
      handleRowDragEnd()
      return
    }
    modifiers = noModifiers
    hidePreview()
  }
  const handleKey = (event: KeyboardEvent) => {
    if (event.key === 'Escape') {
      handleRowDragEnd()
      return
    }
    if (!dragPaths.length || external) return
    modifiers = event
    if (lastPoint) updateAt(lastPoint)
  }
  const endUnlessTransferring = (event?: DragEvent) => {
    if (transferring || !dragPaths.length) return
    const dest = get(dragState).target
    const successful = !external && dest && lastPoint && event?.dataTransfer?.dropEffect !== 'none'
      && event?.dataTransfer?.dropEffect !== undefined
    const completed = successful ? { paths: [...dragPaths], dest, point: { ...lastPoint! },
      mode: sourceMode ?? (modifiers.ctrlKey || modifiers.metaKey ? 'copy' : modifiers.shiftKey ? 'cut'
        : resolvedModes.get(JSON.stringify([dragPaths, dest])) ?? null), expires: Date.now() + DUPLICATE_DROP_MS,
      cloudToken: cloudSource?.token,
      canTrash: dest === wastebasketDropPath && dragPaths.some(isCloudPath)
        ? dragPaths.every(path => sourceEntries.get(path)?.capabilities?.canTrash === true)
        : undefined } : null
    handleRowDragEnd()
    completedDrop = completed
  }
  // A fresh press/release can clear abandoned state when DOM dragend was lost.
  // Movement alone (even with buttons === 0) does not prove native DND ended:
  // clearing its source makes the next native hover external and ignores DOM
  // dragover positions, also losing the explicit copy/move action.
  const handlePointerInput = (event: MouseEvent) => {
    if (event.type.endsWith('down')) completedDrop = null
    if (!dragPaths.length || transferring) return
    if (event.type.endsWith('down') || event.buttons === 0) handleRowDragEnd()
  }
  const pointerEvents = ['pointerdown', 'pointerup', 'mousedown', 'mouseup'] as const
  const startNativeDrop = async () => {
    if (!listening) {
      listening = true
      document.addEventListener('dragover', handleDocumentDragOver, true)
      document.addEventListener('drop', handleDocumentDrop, true)
      document.addEventListener('dragleave', handleDocumentLeave, true)
      document.addEventListener('dragend', endUnlessTransferring, true)
      document.addEventListener('keydown', handleKey, true)
      document.addEventListener('keyup', handleKey, true)
      for (const type of pointerEvents) document.addEventListener(type, handlePointerInput, true)
      window.addEventListener('blur', handleBlur)
    }
    await nativeDrop.start()
  }
  const stopNativeDrop = async () => {
    listening = false
    document.removeEventListener('dragover', handleDocumentDragOver, true)
    document.removeEventListener('drop', handleDocumentDrop, true)
    document.removeEventListener('dragleave', handleDocumentLeave, true)
    document.removeEventListener('dragend', endUnlessTransferring, true)
    document.removeEventListener('keydown', handleKey, true)
    document.removeEventListener('keyup', handleKey, true)
    for (const type of pointerEvents) document.removeEventListener(type, handlePointerInput, true)
    window.removeEventListener('blur', handleBlur)
    handleRowDragEnd()
    await nativeDrop.stop()
  }
  onDestroy(() => { void stopNativeDrop() })

  // Component adapters also work independently of document listeners (e.g. tests).
  const handlePathDragOver = (path: string, event: DragEvent) => {
    if (transferring) return
    showPreview()
    modifiers = event
    event.preventDefault()
    if (canDrop(dragPaths, path)) preview(path, event)
    else {
      clearTarget()
      showTrashCheck(path)
      if (event.dataTransfer) event.dataTransfer.dropEffect = 'none'
    }
    dragDrop.setPosition(event.clientX, event.clientY)
  }
  const handlePathDrop = async (path: string, event: DragEvent) => {
    event.preventDefault()
    event.stopPropagation()
    await performDrop(path, [...dragPaths], event, false)
  }
  const handlePathLeave = (path: string, event?: DragEvent) => {
    if (event?.currentTarget instanceof Node && event.relatedTarget instanceof Node
      && event.currentTarget.contains(event.relatedTarget)) return
    if (get(dragState).target === path) clearTarget()
  }
  const handleRowDragOver = (entry: Entry, event: DragEvent) => {
    if (entry.kind === 'dir') handlePathDragOver(entry.path, event)
    else clearTarget()
  }
  return {
    dragState, dragAction, dragGhostVisible, dragTargetPath, dragPathsLength, dragging,
    startNativeDrop, stopNativeDrop,
    handleRowDragStart, handleRowDragEnd: endUnlessTransferring,
    handleRowDragOver, handleRowDragEnter: handleRowDragOver,
    handleRowDrop: (entry: Entry, event: DragEvent) => entry.kind === 'dir'
      ? handlePathDrop(entry.path, event) : Promise.resolve(),
    handleRowDragLeave: (entry: Entry, event: DragEvent) => handlePathLeave(entry.path, event),
    handleBreadcrumbDragOver: handlePathDragOver, handleBookmarkDragOver: handlePathDragOver,
    handleBreadcrumbDrop: handlePathDrop, handleBookmarkDrop: handlePathDrop,
    handleBreadcrumbDragLeave: handlePathLeave, handleBookmarkDragLeave: handlePathLeave,
  }
}

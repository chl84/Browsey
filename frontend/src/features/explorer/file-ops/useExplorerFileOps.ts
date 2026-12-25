import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { cloudDisplayPath, cloudLeafName, joinCloudPath as cloudJoin } from '../cloudPaths'
import { writable, get } from 'svelte/store'
import type { ActivityApi as SharedActivityApi } from '../hooks/createActivity'
import { getErrorMessage, normalizeError } from '@/shared/lib/error'
import {
  copyCloudEntry,
  listCloudEntries,
  listCloudRemotes,
  moveCloudEntry,
  previewCloudConflicts,
  type CloudProviderKind,
} from '@/features/network'
import {
  setClipboardCmd,
  pasteClipboardCmd,
  pasteClipboardPreview,
  type PasteSources,
} from '../services/clipboard.service'
import {
  copyMixedEntryTo,
  moveMixedEntryTo,
  previewMixedTransferConflicts,
} from '../services/transfer.service'
import {
  entryKind,
  dirSizes,
  canExtractPaths as canExtractPathsCmd,
  extractArchive,
  extractArchives,
} from '../services/files.service'
import { checkDuplicatesStream, type DuplicateScanProgress } from '../services/duplicates.service'
import { cancelTask } from '../services/activity.service'
import { clipboardState, setClipboardState, setClipboardPathsState, clearClipboardState } from './clipboard.store'
import {
  clearSharedSystemClipboard,
  foreignSystemClipboard,
  markSystemClipboardSeen,
  readSystemClipboard,
  sharedSystemClipboard,
  type SystemClipboardPaths,
} from './systemClipboardSync'
import { normalizePath, parentPath } from '../utils'
import type { Entry } from '../model/types'
import type { CurrentView } from '../context/createContextActions'
import { createArchivePasswordModal, isArchivePasswordError } from '../modals/archivePasswordModal'

type ConflictItem = {
  src: string
  target: string
  is_dir: boolean
  /** Shares its name with an earlier item of the same paste, not with the destination. */
  repeated?: boolean
}

type PasteOperation = Readonly<{
  dest: string
  skipped?: number
  input: PasteSources
  clipboard: { mode: 'copy' | 'cut'; paths: Set<string> } | null
  /** What the desktop clipboard shows of a cut, to clear when the move is done. */
  desktop: SystemClipboardPaths | null
}>

type PastePolicy = 'rename' | 'overwrite'
type CloudRoute = 'cloud' | 'local_to_cloud' | 'cloud_to_local'
type PasteRoute = 'local' | CloudRoute | 'unsupported'

const isCloudPath = (path: string) => path.startsWith('rclone://')
const CLOUD_REFRESH_DEBOUNCE_MS = 200
const MAX_NAME_CANDIDATES = 1000
const MAX_NAME_LENGTH = 255

const localLeafName = (path: string) => {
  const normalized = normalizePath(path)
  const idx = normalized.lastIndexOf('/')
  return idx >= 0 ? normalized.slice(idx + 1) : normalized
}

const cloudRemoteId = (path: string) => {
  if (!path.startsWith('rclone://')) return null
  const rest = path.slice('rclone://'.length)
  const slash = rest.indexOf('/')
  return slash >= 0 ? rest.slice(0, slash) : rest
}

const localJoin = (dir: string, name: string) => {
  const normalized = normalizePath(dir)
  if (normalized === '/') return `/${name}`
  if (/^[A-Za-z]:\/$/.test(normalized)) return `${normalized}${name}`
  return `${normalized.replace(/\/+$/, '')}/${name}`
}

const byteLength = (value: string) => new TextEncoder().encode(value).length

/** "report-2.txt". The stem gives way when the number would make the name too long. */
const numberedName = (original: string, idx: number) => {
  if (idx === 0) return original
  const compound = ['.tar.gz', '.tar.bz2', '.tar.xz', '.tar.zst', '.tar.zstd', '.tar.lz4']
    .find(ext => original.length > ext.length && original.toLowerCase().endsWith(ext))
  const dot = compound ? original.length - compound.length : original.lastIndexOf('.')
  const hasExt = dot > 0 && dot < original.length - 1
  const stem = [...(hasExt ? original.slice(0, dot) : original)]
  const suffix = `-${idx}${hasExt ? original.slice(dot) : ''}`
  // Some providers count characters and allow longer names than a local disk.
  const maxLength = Math.max(MAX_NAME_LENGTH, original.length)
  const maxBytes = Math.max(MAX_NAME_LENGTH, byteLength(original))
  const tooLong = (name: string) => name.length > maxLength || byteLength(name) > maxBytes
  while (stem.length > 1 && tooLong(stem.join('') + suffix)) stem.pop()
  return stem.join('') + suffix
}

const cloudConflictNameKey = (provider: CloudProviderKind | null, name: string) => {
  switch (provider) {
    case 'onedrive':
      return name.toLowerCase()
    default:
      return name
  }
}

// Only these are known to keep apart names that differ in nothing but case.
const tellsCaseApart = (provider: CloudProviderKind | null) => provider === 'gdrive' || provider === 'nextcloud'

/**
 * A preview answers with linked folders in local paths resolved. Keep the paths the
 * paste was given, or Skip would not find the item again. The name is the same in both.
 */
const withGivenSources = (paths: readonly string[], conflicts: ConflictItem[]): ConflictItem[] => {
  const given = new Set(paths)
  const answered = new Set(conflicts.map(item => item.src))
  const byName = new Map<string, string[]>()
  for (const path of paths) {
    if (answered.has(path)) continue
    const name = localLeafName(path)
    byName.set(name, [...(byName.get(name) ?? []), path])
  }
  return conflicts.map(item => {
    const src = given.has(item.src) ? undefined : byName.get(localLeafName(item.src))?.shift()
    return src === undefined ? item : { ...item, src }
  })
}

const pasteActivityLabel = (mode: 'copy' | 'cut') => (mode === 'cut' ? 'Moving…' : 'Copying…')

type ActivityApi = Pick<SharedActivityApi, 'start' | 'hideSoon' | 'clearNow' | 'cleanup'> &
  Partial<Pick<SharedActivityApi, 'reportProgress'>> & {
    requestCancel: (eventName: string) => Promise<void> | void
  }

type Deps = {
  currentView: () => CurrentView
  getCurrentPath: () => string
  clipboardMode: () => 'copy' | 'cut'
  setClipboardPaths: (paths: Set<string>) => void
  shouldOpenDestAfterExtract: () => boolean
  loadPath: (path: string, opts?: { recordHistory?: boolean; silent?: boolean }) => Promise<void>
  reloadCurrent: () => Promise<void>
  getDuplicateScanInput: () => { target: Entry | null; searchRoot: string; scanning: boolean }
  duplicateModalStart: () => void
  duplicateModalSetProgress: (progressPercent: number, progressLabel: string) => void
  duplicateModalFinish: (paths: string[]) => void
  duplicateModalFail: (error: string) => void
  duplicateModalStop: () => void
  duplicateModalClose: () => void
  showToast: (msg: string, durationMs?: number) => void
  activityApi: ActivityApi
}

export const useExplorerFileOps = (deps: Deps) => {
  let conflictOperation: PasteOperation | null = null
  const pasteBusy = writable(false)
  let extracting = false
  let extractionCancelled = false
  let activeExtractionEvent: string | null = null
  const archivePasswordModal = createArchivePasswordModal()
  const cancelExtraction = () => {
    extractionCancelled = true
    archivePasswordModal.cancel()
    if (activeExtractionEvent) void Promise.resolve(deps.activityApi.requestCancel(activeExtractionEvent)).catch(() => {})
  }
  let duplicateScanToken = 0
  let activeDuplicateProgressEvent: string | null = null
  let unlistenDuplicateProgress: UnlistenFn | null = null
  let dirSizeAbort = 0
  let activeDirSizeProgressEvent: string | null = null
  const conflictModalOpen = writable(false)
  const conflictList = writable<ConflictItem[]>([])
  const cloudRefreshTimers = new Map<string, ReturnType<typeof setTimeout>>()
  const cloudRefreshInFlight = new Map<string, Promise<void>>()
  const cloudRefreshPending = new Set<string>()
  const cloudRefreshLabels = new Map<string, string>()
  const cloudRemoteProviders = new Map<string, CloudProviderKind | null>()

  const clearConflictState = () => {
    conflictModalOpen.set(false)
    conflictList.set([])
    conflictOperation = null
  }

  const clearCutClipboardAfterMoveSuccess = async (operation: PasteOperation) => {
    // A drop does not own the clipboard. A completed paste must not clear a newer selection.
    if (operation.input.mode !== 'cut' || !operation.clipboard) return
    if (get(clipboardState) === operation.clipboard) {
      const remaining = new Set([...operation.clipboard.paths].filter(path => !operation.input.paths.includes(path)))
      if (remaining.size) setClipboardPathsState('cut', remaining)
      else clearClipboardState()
      deps.setClipboardPaths(remaining)
    }
    try {
      await clearSharedSystemClipboard(operation.desktop)
    } catch {
      // Ignore; move already succeeded.
    }
  }

  const reconcilePasteFailure = async (operation: PasteOperation, error: unknown, progressEvent: string, completedSources?: string[], attemptedSources = 0) => {
    try { deps.activityApi.clearNow(progressEvent) } catch { /* Preserve the transfer error. */ }
    try { await deps.activityApi.cleanup(false, progressEvent) } catch { /* Preserve the transfer error. */ }
    if (completedSources?.length) {
      await clearCutClipboardAfterMoveSuccess({ ...operation,
        input: { mode: operation.input.mode, paths: completedSources } })
    }
    let counts = ''
    if (completedSources) {
      counts = `${completedSources.length} completed, ${operation.skipped ?? 0} skipped, ${Number(attemptedSources > completedSources.length)} failed, ${operation.input.paths.length - attemptedSources} not attempted.`
    } else {
      const details = normalizeError(error).details
      if (details && typeof details === 'object') {
        const d = details as Record<string, unknown>
        const count = (value: unknown) => typeof value === 'number' && Number.isSafeInteger(value) && value >= 0 && value <= operation.input.paths.length
        if ((d.completed === null || count(d.completed)) && count(d.skipped) && count(d.failed)
          && count(d.notAttempted) && (d.rolledBack === null || count(d.rolledBack))) {
          counts = `${d.completed === null ? 'Unknown completed count' : `${d.completed} completed`}, ${(d.skipped as number) + (operation.skipped ?? 0)} skipped, ${d.failed} failed, ${d.notAttempted} not attempted, ${d.rolledBack === null ? 'unknown rollback count' : `${d.rolledBack} rolled back`}.`
        }
      }
    }
    let refreshWarning = ''
    try { await deps.reloadCurrent() } catch { refreshWarning = 'Refresh also failed. Press F5 to refresh.' }
    const more = [counts, refreshWarning].filter(Boolean)
    const reason = `Paste failed: ${getErrorMessage(error)}`
    const message = more.length ? [reason.replace(/[.!?]?$/, '.'), ...more].join(' ') : reason
    if (counts) deps.showToast(message, 5000)
    else deps.showToast(message)
    return false
  }

  const releasePasteActivity = async (progressEvent: string) => {
    try {
      await deps.activityApi.cleanup(true, progressEvent)
    } catch {
      // Keep the completion timer and the actual transfer result even when
      // releasing the progress listener fails.
    }
  }

  const classifyPasteRoute = ({ dest, input: { paths: sources } }: PasteOperation): PasteRoute => {
    if (sources.length === 0) return isCloudPath(dest) ? 'cloud' : 'local'
    const sourceCloudCount = sources.filter(isCloudPath).length
    const destCloud = isCloudPath(dest)
    if (sourceCloudCount === 0 && !destCloud) return 'local'
    if (sourceCloudCount === sources.length && destCloud) return 'cloud'
    if (sourceCloudCount === 0 && destCloud) return 'local_to_cloud'
    if (sourceCloudCount === sources.length && !destCloud) return 'cloud_to_local'
    return 'unsupported'
  }

  const runCloudRefreshOnce = async (refreshTarget: string) => {
    const opLabel = cloudRefreshLabels.get(refreshTarget) ?? 'Cloud operation'
    // If the user already navigated away, skip the refresh for this operation.
    if (deps.getCurrentPath() !== refreshTarget) {
      return
    }
    try {
      await deps.reloadCurrent()
    } catch {
      if (deps.getCurrentPath() !== refreshTarget) {
        return
      }
      deps.showToast(
        `${opLabel} completed, but refresh took too long. Press F5 to refresh.`,
        3500,
      )
    }
  }

  const flushCloudRefresh = (refreshTarget: string) => {
    if (cloudRefreshInFlight.has(refreshTarget)) {
      cloudRefreshPending.add(refreshTarget)
      return
    }
    const task = (async () => {
      do {
        cloudRefreshPending.delete(refreshTarget)
        await runCloudRefreshOnce(refreshTarget)
      } while (cloudRefreshPending.has(refreshTarget))
    })()
    cloudRefreshInFlight.set(refreshTarget, task)
    void task.finally(() => {
      cloudRefreshInFlight.delete(refreshTarget)
      if (!cloudRefreshTimers.has(refreshTarget) && !cloudRefreshPending.has(refreshTarget)) {
        cloudRefreshLabels.delete(refreshTarget)
      }
    })
  }

  const refreshCloudViewAfterWrite = (opLabel: string) => {
    const refreshTarget = deps.getCurrentPath()
    cloudRefreshLabels.set(refreshTarget, opLabel)
    const existingTimer = cloudRefreshTimers.get(refreshTarget)
    if (existingTimer) {
      clearTimeout(existingTimer)
    }
    const timer = setTimeout(() => {
      cloudRefreshTimers.delete(refreshTarget)
      flushCloudRefresh(refreshTarget)
    }, CLOUD_REFRESH_DEBOUNCE_MS)
    cloudRefreshTimers.set(refreshTarget, timer)
  }

  const cloudProviderForPath = async (path: string): Promise<CloudProviderKind | null> => {
    const remote = cloudRemoteId(path)
    if (!remote) return null
    if (cloudRemoteProviders.has(remote)) {
      return cloudRemoteProviders.get(remote) ?? null
    }
    try {
      const remotes = await listCloudRemotes()
      for (const entry of remotes) {
        cloudRemoteProviders.set(entry.id, entry.provider)
      }
      if (!cloudRemoteProviders.has(remote)) {
        cloudRemoteProviders.set(remote, null)
      }
      return cloudRemoteProviders.get(remote) ?? null
    } catch {
      // Not remembered: the next paste asks again.
      return null
    }
  }

  type TransferRun = { completed: string[]; attempted: number; cancelled: boolean }

  /**
   * Cloud transfers run one command per item. Under Overwrite an item replaces what the
   * destination already had, never what this paste has written or still has to copy: the
   * later of two equal names gets a number, as under Auto-rename.
   */
  const transferItems = async (
    { dest, input: { paths, mode } }: PasteOperation,
    route: CloudRoute,
    policy: PastePolicy,
    progressEvent: string,
    run: TransferRun,
  ) => {
    const stopIfCancelled = () => {
      if (run.cancelled) throw new Error('Transfer cancelled')
    }
    const toCloud = route !== 'cloud_to_local'
    const names = paths.map(route === 'local_to_cloud' ? localLeafName : cloudLeafName)
    const ignoreCase = (name: string) => name.toLowerCase()
    const writeItem = route === 'cloud'
      ? mode === 'cut' ? moveCloudEntry : copyCloudEntry
      : mode === 'cut' ? moveMixedEntryTo : copyMixedEntryTo

    // Compared as shown, because one Google Drive folder can have two addresses.
    const folder = normalizePath(cloudDisplayPath(dest))
    const inPlace = names.filter((_, index) => normalizePath(cloudDisplayPath(parentPath(paths[index]))) === folder)
    const mayRename = policy === 'rename' || inPlace.length > 0
      || new Set(names.map(ignoreCase)).size < names.length
    const [listing, provider] = toCloud && mayRename
      ? await Promise.all([listCloudEntries(dest, progressEvent), cloudProviderForPath(dest)])
      : [[], null]
    const nameKey = (name: string) => cloudConflictNameKey(provider, name)
    const taken = new Set([...listing.map(entry => entry.name), ...inPlace].map(nameKey))
    // Names that may be one and the same item where the case of a name does not count.
    // A wrong guess here must cost a number in a name, never a file.
    const itemKey = tellsCaseApart(provider) ? (name: string) => name : ignoreCase
    const spared = new Set(inPlace.map(itemKey))

    for (const [index, src] of paths.entries()) {
      stopIfCancelled()
      run.attempted += 1
      deps.activityApi.reportProgress?.(progressEvent, { unit: 'items', items: run.completed.length, total: paths.length,
        phase: `${mode === 'cut' ? 'Moving' : 'Copying'} item ${run.attempted} / ${paths.length}…` })
      const name = names[index]
      if (!name) throw new Error(`Invalid source path: ${src}`)
      const replace = policy === 'overwrite' && !spared.has(itemKey(name))
      for (let idx = 0; ; idx += 1) {
        stopIfCancelled()
        if (idx >= MAX_NAME_CANDIDATES) {
          throw new Error(`No available unique name after ${MAX_NAME_CANDIDATES} candidates`)
        }
        const candidate = numberedName(name, idx)
        if (!replace && taken.has(nameKey(candidate))) continue
        try {
          await writeItem(src, toCloud ? cloudJoin(dest, candidate) : localJoin(dest, candidate), {
            overwrite: replace,
            // The listing can be a minute old, so the backend checks the name itself.
            prechecked: replace,
            progressEvent,
          })
        } catch (error) {
          // Between cloud folders the same code can come from inside a folder that is
          // already partly written, and a new name would split that folder.
          const nameTaken = !replace && route !== 'cloud' && normalizeError(error).code === 'destination_exists'
          if (!nameTaken) throw error
          taken.add(nameKey(candidate))
          continue
        }
        taken.add(nameKey(candidate))
        spared.add(itemKey(candidate))
        break
      }
      run.completed.push(src)
    }
  }

  const runCloudPaste = async (operation: PasteOperation, route: CloudRoute, policy: PastePolicy) => {
    const { mode } = operation.input
    const run: TransferRun = { completed: [], attempted: 0, cancelled: false }
    const progressEvent = `${route === 'cloud' ? 'cloud' : 'mixed'}-${mode}-${Date.now()}-${Math.random().toString(16).slice(2)}`
    try {
      await deps.activityApi.start(
        pasteActivityLabel(mode),
        progressEvent,
        () => {
          run.cancelled = true
          void deps.activityApi.requestCancel(progressEvent)
        },
        { completeOnReply: true },
      )
      await transferItems(operation, route, policy, progressEvent, run)

      if (route === 'cloud_to_local') {
        try {
          await deps.reloadCurrent()
        } catch {
          deps.showToast('Paste completed, but refresh failed. Press F5 to refresh.', 3500)
        }
      }
      deps.activityApi.hideSoon(progressEvent)
      await clearCutClipboardAfterMoveSuccess(operation)
      await releasePasteActivity(progressEvent)
      if (route !== 'cloud_to_local') refreshCloudViewAfterWrite('Paste')
      return true
    } catch (err) {
      return reconcilePasteFailure(operation, err, progressEvent, run.completed, run.attempted)
    }
  }

  const runPaste = async (operation: PasteOperation, policy: PastePolicy = 'rename') => {
    const { dest: target, input: state } = operation
    const route = classifyPasteRoute(operation)
    if (route === 'unsupported') {
      deps.showToast('Mixed local/cloud paste is not supported yet')
      return false
    }
    if (route !== 'local') return runCloudPaste(operation, route, policy)
    const mode = state.mode
    const progressEvent = `${mode}-progress-${Date.now()}-${Math.random().toString(16).slice(2)}`
    let cancelled = false
    try {
      await deps.activityApi.start(
        pasteActivityLabel(mode),
        progressEvent,
        () => {
          cancelled = true
          void deps.activityApi.requestCancel(progressEvent)
        },
        { completeOnReply: true },
      )
      if (cancelled) throw new Error('Transfer cancelled')
      await pasteClipboardCmd(target, policy, progressEvent, state)
      try {
        await deps.reloadCurrent()
      } catch {
        deps.showToast('Paste completed, but refresh failed. Press F5 to refresh.', 3500)
      }
      deps.activityApi.hideSoon(progressEvent)
      await clearCutClipboardAfterMoveSuccess(operation)
      return true
    } catch (err) {
      return reconcilePasteFailure(operation, err, progressEvent)
    } finally {
      await releasePasteActivity(progressEvent)
    }
  }

  /** The dialog lists these too, because only the first item keeps the name. */
  const repeatedNames = async ({ dest, input: { paths } }: PasteOperation, conflicts: ConflictItem[]) => {
    if (paths.length < 2) return []
    const provider = isCloudPath(dest) ? await cloudProviderForPath(dest) : null
    const listed = new Set(conflicts.map(item => item.src))
    const seen = new Set<string>()
    return paths.flatMap((src): ConflictItem[] => {
      const name = isCloudPath(src) ? cloudLeafName(src) : localLeafName(src)
      const key = cloudConflictNameKey(provider, name)
      const repeated = seen.has(key)
      seen.add(key)
      if (!repeated || listed.has(src)) return []
      const target = isCloudPath(dest) ? cloudJoin(dest, name) : localJoin(dest, name)
      return [{ src, target, is_dir: false, repeated: true }]
    })
  }

  const handlePasteOrMove = async (dest: string, input?: PasteSources) => {
    if (get(pasteBusy) || conflictOperation) {
      deps.showToast('Finish or cancel the current transfer first')
      return false
    }
    const clipboard = get(clipboardState)
    const source = input ?? { mode: clipboard.mode, paths: Array.from(clipboard.paths) }
    const operation: PasteOperation = Object.freeze({
      dest,
      input: Object.freeze({ mode: source.mode, paths: Object.freeze([...new Set(source.paths)]) }),
      clipboard: input ? null : clipboard,
      desktop: input || source.mode !== 'cut' || source.paths.some(isCloudPath) ? null : sharedSystemClipboard(),
    })
    if (operation.input.paths.length === 0) {
      deps.showToast('Clipboard is empty')
      return false
    }
    pasteBusy.set(true)
    try {
      const route = classifyPasteRoute(operation)
      if (route === 'unsupported') {
        deps.showToast('Mixed local/cloud paste is not supported yet')
        return false
      }

      if (operation.input.mode === 'cut' && operation.input.paths.some(src => normalizePath(parentPath(src)) === normalizePath(dest))) {
        deps.showToast('Paste failed: Source and destination are the same')
        return false
      }

      const conflicts =
        route === 'cloud'
          ? (await previewCloudConflicts([...operation.input.paths], dest)).map((c) => ({
              src: c.src,
              target: c.target,
              is_dir: c.isDir,
            }))
          : route === 'local_to_cloud' || route === 'cloud_to_local'
            ? (await previewMixedTransferConflicts([...operation.input.paths], dest)).map((c) => ({
                src: c.src,
                target: c.target,
                is_dir: c.isDir,
              }))
          : await pasteClipboardPreview(dest, operation.input)
      if (conflicts && conflicts.length > 0) {
        const destNorm = normalizePath(dest)
        const selfPaste = conflicts.every((c) => normalizePath(parentPath(c.src)) === destNorm)
        if (selfPaste) {
          return await runPaste(operation, 'rename')
        }
        const listed = withGivenSources(operation.input.paths, conflicts)
        conflictList.set([...listed, ...await repeatedNames(operation, listed)])
        conflictOperation = operation
        conflictModalOpen.set(true)
        return false
      }
      return await runPaste(operation, 'rename')
    } catch (err) {
      deps.showToast(`Paste failed: ${getErrorMessage(err)}`)
      return false
    } finally {
      pasteBusy.set(false)
    }
  }

  const pasteIntoCurrent = async () => {
    if (deps.currentView() !== 'dir') {
      deps.showToast('Cannot paste here')
      return false
    }
    const targetDest = deps.getCurrentPath()

    const adoptSystemClipboard = async (sys: SystemClipboardPaths) => {
      await setClipboardCmd([...sys.paths], sys.mode)
      const stubEntries = sys.paths.map((path) => ({
        path,
        name: cloudLeafName(path),
        kind: 'file',
        iconId: 12,
      }))
      setClipboardState(sys.mode, stubEntries as unknown as Entry[])
      markSystemClipboardSeen(sys)
    }

    if (get(pasteBusy) || conflictOperation) {
      deps.showToast('Finish or cancel the current transfer first')
      return false
    }
    // Stay busy while the desktop clipboard is read, so a repeated paste
    // cannot start a second transfer in the meantime.
    pasteBusy.set(true)
    try {
      // A non-empty internal clipboard stays the source of truth unless the
      // desktop clipboard changed since this instance last wrote or read it:
      // the newer copy was then made in another Browsey instance or application.
      const newest = get(clipboardState).paths.size > 0
        ? await foreignSystemClipboard()
        : await readSystemClipboard()
      if (newest) await adoptSystemClipboard(newest)
    } catch (err) {
      // Falling back to the older internal selection would paste the wrong items.
      deps.showToast(`Paste failed: ${getErrorMessage(err)}`)
      return false
    } finally {
      pasteBusy.set(false)
    }

    if (deps.currentView() !== 'dir' || normalizePath(deps.getCurrentPath()) !== normalizePath(targetDest)) {
      return false
    }

    const ok = await handlePasteOrMove(targetDest)
    return ok
  }

  const resolveConflicts = async (policy: PastePolicy | 'skip') => {
    if (get(pasteBusy) || !conflictOperation) return
    const operation = conflictOperation
    const skipped = new Set(get(conflictList).map(item => item.src))
    clearConflictState()
    pasteBusy.set(true)
    try {
      if (policy === 'skip') {
        const paths = operation.input.paths.filter(path => !skipped.has(path))
        if (!paths.length) {
          deps.showToast(`Skipped ${skipped.size} conflicting item${skipped.size === 1 ? '' : 's'}`)
          return
        }
        const filtered: PasteOperation = Object.freeze({ ...operation, skipped: skipped.size,
          input: Object.freeze({ mode: operation.input.mode, paths: Object.freeze(paths) }) })
        deps.showToast(`Skipped ${skipped.size} conflicting item${skipped.size === 1 ? '' : 's'}`)
        await runPaste(filtered, 'rename')
      } else await runPaste(operation, policy)
    } finally {
      pasteBusy.set(false)
    }
  }

  const canExtractPaths = async (paths: string[]): Promise<boolean> => {
    if (paths.length === 0) return false
    try {
      return await canExtractPathsCmd(paths)
    } catch {
      return false
    }
  }

  const extractEntries = async (entriesToExtract: Entry[]) => {
    if (extracting) return
    if (entriesToExtract.length === 0) return
    extracting = true
    extractionCancelled = false
    const allArchives = await canExtractPaths(entriesToExtract.map((entry) => entry.path))
    if (!allArchives) {
      extracting = false
      deps.showToast('Extraction available for archive files only')
      return
    }

    const progressEvent = `extract-progress-${Date.now()}-${Math.random().toString(16).slice(2)}`
    activeExtractionEvent = progressEvent

    const extractWithPassword = async (path: string, initialError?: unknown) => {
      let password: string | undefined
      let error = initialError
      try {
        for (;;) {
          if (extractionCancelled) throw new Error('Extraction cancelled')
          if (error) {
            if (!isArchivePasswordError(error)) throw error
            await deps.activityApi.start('Waiting for archive password…', progressEvent, cancelExtraction)
            if (extractionCancelled) throw new Error('Extraction cancelled')
            const response = await archivePasswordModal.request(path, error)
            if (response === null || extractionCancelled) throw new Error('Extraction cancelled')
            password = response
            // A failed attempt may have advanced the counter. Each retry starts at zero.
            await deps.activityApi.start('Extracting…', progressEvent, cancelExtraction, { completeOnReply: isCloudPath(path) })
            if (extractionCancelled) throw new Error('Extraction cancelled')
          }
          try {
            return password === undefined
              ? await extractArchive(path, progressEvent)
              : await extractArchive(path, progressEvent, password)
          } catch (failure) {
            error = failure
          } finally {
            password = undefined
          }
        }
      } finally {
        password = undefined
        archivePasswordModal.cancel()
      }
    }

    const summarize = (skippedSymlinks: number, skippedOther: number) => {
      const skipParts = []
      if (skippedSymlinks > 0) skipParts.push(`${skippedSymlinks} symlink${skippedSymlinks === 1 ? '' : 's'}`)
      if (skippedOther > 0) skipParts.push(`${skippedOther} entr${skippedOther === 1 ? 'y' : 'ies'}`)
      return skipParts.length > 0 ? ` (skipped ${skipParts.join(', ')})` : ''
    }

    const refreshAfterExtraction = async () => {
      try {
        await deps.reloadCurrent()
        return ''
      } catch {
        // Refresh is not extraction: preserve the actual filesystem outcome.
        return '. Refresh failed. Press F5 to refresh.'
      }
    }
    const reportExtraction = (message: string, needsInspection = false) => {
      if (needsInspection) deps.showToast(message, 12000)
      else deps.showToast(message)
    }

    try {
      await deps.activityApi.start(
        `Extracting${entriesToExtract.length > 1 ? ` ${entriesToExtract.length} items…` : '…'}`,
        progressEvent,
        cancelExtraction,
        { completeOnReply: entriesToExtract.some((entry) => isCloudPath(entry.path)) },
      )
      if (extractionCancelled) throw new Error('Extraction cancelled')
      if (entriesToExtract.length === 1) {
        const entry = entriesToExtract[0]
        const result = await extractWithPassword(entry.path)
        let refreshWarning = ''
        if (deps.shouldOpenDestAfterExtract() && result?.destination) {
          try {
            const kind = isCloudPath(result.destination) ? 'dir' : await entryKind(result.destination)
            const target = kind === 'dir' ? result.destination : parentPath(result.destination)
            await deps.loadPath(target, { recordHistory: true })
          } catch {
            refreshWarning = await refreshAfterExtraction()
          }
        } else {
          refreshWarning = await refreshAfterExtraction()
        }
        const suffix = summarize(result?.skipped_symlinks ?? 0, result?.skipped_entries ?? 0)
        reportExtraction(`Extracted to ${result.destination}${suffix}${refreshWarning}`, Boolean(refreshWarning))
      } else {
        const result = await extractArchives(
          entriesToExtract.map((entry) => entry.path), progressEvent, () => extractionCancelled,
        )
        for (const item of result) {
          if (extractionCancelled) break
          const error = { code: item.error_code, message: item.error }
          if (item.ok || !isArchivePasswordError(error)) continue
          try {
            item.result = await extractWithPassword(item.path, error)
            item.ok = true
            item.error = null
            item.error_code = null
          } catch (failure) {
            const normalized = normalizeError(failure)
            item.error = normalized.message
            item.error_code = normalized.code
            if (normalized.message.toLowerCase().includes('cancelled')) {
              extractionCancelled = true
              break
            }
          }
        }
        const successes = result.filter((item) => item.ok && item.result)
        const failures = result.filter((item) => !item.ok)
        // In batch extraction, keep current location stable even if opening destination is enabled.
        const refreshWarning = await refreshAfterExtraction()
        const totalSkippedSymlinks = successes.reduce(
          (count, item) => count + (item.result?.skipped_symlinks ?? 0),
          0,
        )
        const totalSkippedOther = successes.reduce(
          (count, item) => count + (item.result?.skipped_entries ?? 0),
          0,
        )
        const suffix = summarize(totalSkippedSymlinks, totalSkippedOther)
        const archiveCount = (count: number) => `${count} archive${count === 1 ? '' : 's'}`
        // Keep the existing toast bounded; name the first failures and disclose
        // the remainder rather than rendering hundreds of rows over the window.
        const failureLines = failures.slice(0, 3).map(item => {
          const name = entriesToExtract.find(entry => entry.path === item.path)?.name
            ?? item.path ?? 'Unknown archive'
          return `${name}: ${item.error?.trim() || 'Unknown error'}`
        })
        if (failures.length > failureLines.length) {
          failureLines.push(`… ${archiveCount(failures.length - failureLines.length)} more failed`)
        }
        const details = failureLines.length > 0 ? `\n${failureLines.join('\n')}` : ''
        if (extractionCancelled) {
          reportExtraction(`Extracted ${archiveCount(successes.length)}; extraction cancelled${suffix}${refreshWarning}`, Boolean(refreshWarning))
        } else if (failures.length === 0) {
          reportExtraction(`Extracted ${archiveCount(successes.length)}${suffix}${refreshWarning}`, Boolean(refreshWarning))
        } else if (successes.length === 0) {
          reportExtraction(`Extraction failed for ${archiveCount(failures.length)}${refreshWarning}${details}`, true)
        } else {
          reportExtraction(`Extracted ${archiveCount(successes.length)}, ${failures.length} failed${suffix}${refreshWarning}${details}`, true)
        }
      }
    } catch (err) {
      const msg = getErrorMessage(err)
      // A cancelled/failed extractor may roll back or retain output. Reconcile
      // the listing once, without retrying file work or hiding the primary error.
      const refreshWarning = await refreshAfterExtraction()
      if (msg.toLowerCase().includes('cancelled')) {
        reportExtraction(`Extraction cancelled${refreshWarning}`, Boolean(refreshWarning))
      } else {
        reportExtraction(`Failed to extract: ${msg}${refreshWarning}`, Boolean(refreshWarning))
      }
    } finally {
      extracting = false
      activeExtractionEvent = null
      archivePasswordModal.cancel()
      deps.activityApi.clearNow(progressEvent)
      await deps.activityApi.cleanup(false, progressEvent)
    }
  }

  const duplicateProgressLabel = (payload: DuplicateScanProgress) => {
    if (payload.phase === 'collecting') {
      return `Scanning files: ${payload.scannedFiles} checked, ${payload.candidateFiles} candidate${payload.candidateFiles === 1 ? '' : 's'}`
    }
    if (payload.phase === 'comparing') {
      return `Comparing bytes: ${payload.comparedFiles}/${payload.candidateFiles}`
    }
    return `Finished: ${payload.matchedFiles} identical ${payload.matchedFiles === 1 ? 'file' : 'files'}`
  }

  const cleanupDuplicateProgressListener = async () => {
    if (unlistenDuplicateProgress) {
      await unlistenDuplicateProgress()
      unlistenDuplicateProgress = null
    }
    activeDuplicateProgressEvent = null
  }

  const stopDuplicateScan = async (invalidate = true) => {
    if (invalidate) {
      duplicateScanToken += 1
    }
    const cancelId = activeDuplicateProgressEvent
    deps.duplicateModalStop()
    if (cancelId) {
      try {
        await cancelTask(cancelId)
      } catch {
        // Task likely already completed or cleaned up.
      }
    }
    await cleanupDuplicateProgressListener()
  }

  const closeCheckDuplicatesModal = () => {
    void stopDuplicateScan(true)
      .catch(() => {})
      .finally(() => {
        deps.duplicateModalClose()
      })
  }

  const searchCheckDuplicates = async () => {
    const { target, searchRoot, scanning } = deps.getDuplicateScanInput()
    if (!target) {
      deps.showToast('No target file selected')
      return
    }
    if (!searchRoot.trim()) {
      deps.showToast('Choose a start folder first')
      return
    }
    if (scanning) {
      return
    }

    await stopDuplicateScan(true)
    const runToken = ++duplicateScanToken
    const progressEvent = `duplicates-progress-${Date.now()}-${Math.random().toString(16).slice(2)}`
    activeDuplicateProgressEvent = progressEvent
    deps.duplicateModalStart()

    try {
      unlistenDuplicateProgress = await listen<DuplicateScanProgress>(progressEvent, (event) => {
        if (runToken !== duplicateScanToken) {
          return
        }

        const payload = event.payload
        deps.duplicateModalSetProgress(payload.percent, duplicateProgressLabel(payload))

        if (payload.error) {
          deps.duplicateModalFail(payload.error)
          deps.showToast(`Duplicate scan failed: ${payload.error}`)
          if (activeDuplicateProgressEvent === progressEvent) {
            void cleanupDuplicateProgressListener()
          }
          return
        }

        if (!payload.done) {
          return
        }

        const paths = payload.duplicates ?? []
        deps.duplicateModalFinish(paths)
        if (paths.length === 0) {
          deps.showToast('No identical files found', 1600)
        } else {
          deps.showToast(
            `Found ${paths.length} identical ${paths.length === 1 ? 'file' : 'files'}`,
            1800,
          )
        }

        if (activeDuplicateProgressEvent === progressEvent) {
          void cleanupDuplicateProgressListener()
        }
      })

      if (runToken !== duplicateScanToken) {
        await cleanupDuplicateProgressListener()
        return
      }

      await checkDuplicatesStream({
        targetPath: target.path,
        // A folder name may start or end with a space.
        startPath: searchRoot,
        progressEvent,
      })
    } catch (err) {
      if (runToken !== duplicateScanToken) {
        return
      }
      const msg = getErrorMessage(err)
      deps.duplicateModalFail(msg)
      deps.showToast(`Duplicate scan failed: ${msg}`)
      await cleanupDuplicateProgressListener()
    }
  }

  const computeDirStats = async (
    paths: string[],
    onProgress?: (bytes: number, items: number) => void,
  ): Promise<{ total: number; items: number }> => {
    if (paths.length === 0) return { total: 0, items: 0 }
    if (activeDirSizeProgressEvent) {
      void cancelTask(activeDirSizeProgressEvent).catch(() => {})
      activeDirSizeProgressEvent = null
    }
    const token = ++dirSizeAbort
    const progressEvent = `dir-size-progress-${token}-${Math.random().toString(16).slice(2)}`
    activeDirSizeProgressEvent = progressEvent
    let unlisten: UnlistenFn | null = null
    const partials = new Map<string, { bytes: number; items: number }>()
    try {
      if (onProgress) {
        unlisten = await listen<{ path: string; bytes: number; items: number }>(progressEvent, (event) => {
          if (token !== dirSizeAbort) return
          const { path, bytes, items } = event.payload
          partials.set(path, { bytes, items })
          const totals = Array.from(partials.values()).reduce(
            (acc, value) => {
              acc.bytes += value.bytes
              acc.items += value.items
              return acc
            },
            { bytes: 0, items: 0 },
          )
          onProgress(totals.bytes, totals.items)
        })
      }
      const result = await dirSizes(paths, progressEvent)
      if (token !== dirSizeAbort) {
        void cancelTask(progressEvent).catch(() => {})
        return { total: 0, items: 0 }
      }
      return { total: result.total ?? 0, items: result.total_items ?? 0 }
    } catch (err) {
      console.error('Failed to compute dir sizes', err)
      return { total: 0, items: 0 }
    } finally {
      if (activeDirSizeProgressEvent === progressEvent) {
        activeDirSizeProgressEvent = null
      } else {
        void cancelTask(progressEvent).catch(() => {})
      }
      if (unlisten) {
        await unlisten()
      }
    }
  }

  const abortDirStats = () => {
    if (activeDirSizeProgressEvent) {
      void cancelTask(activeDirSizeProgressEvent).catch(() => {})
      activeDirSizeProgressEvent = null
    }
    dirSizeAbort += 1
  }

  return {
    archivePasswordModal,
    pasteBusy,
    cancelExtraction,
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
    cancelConflicts: clearConflictState,
    hasPendingConflicts: () => get(conflictModalOpen),
  }
}

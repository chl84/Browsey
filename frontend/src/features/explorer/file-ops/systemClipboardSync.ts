import { getErrorCode, getErrorMessage } from '@/shared/lib/error'
import {
  clearSystemClipboard,
  copyPathsToSystemClipboard,
  getSystemClipboardPaths,
} from '../services/clipboard.service'

type ClipboardMode = 'copy' | 'cut'

export type SystemClipboardPaths = Readonly<{ mode: ClipboardMode; paths: readonly string[] }>

const MENU_WAIT_MS = 250

// The desktop clipboard is shared by every Browsey instance, while the internal
// clipboard belongs to this window. To tell a newer copy made elsewhere from a
// stale payload, remember what the desktop held the last time this instance
// made a selection, or wrote, imported or cleared the desktop clipboard.
//   undefined: unknown, so nothing can be proven foreign and the internal clipboard wins.
//   null: the desktop clipboard held no file paths.
let lastSeen: SystemClipboardPaths | null | undefined
// The latest local selection this instance shares with the desktop, in the form the
// desktop returns it. Each write or import makes a new object, so an operation that
// kept the object can tell its own selection from a later one with the same paths.
let shared: SystemClipboardPaths | null = null
let pendingWrites: Promise<void> = Promise.resolve()
let writeGeneration = 0

const isNoPathsError = (error: unknown) =>
  getErrorCode(error) === 'clipboard_empty' ||
  getErrorMessage(error).toLowerCase().includes('no file paths found')

const toSnapshot = (
  content: { mode?: string; paths?: readonly string[] } | null | undefined,
): SystemClipboardPaths | null =>
  content && Array.isArray(content.paths) && content.paths.length > 0
    ? Object.freeze({
        mode: content.mode === 'cut' ? 'cut' : 'copy',
        paths: Object.freeze([...content.paths]),
      })
    : null

const sameItems = (a: readonly string[], b: readonly string[]) => {
  if (a.length !== b.length) return false
  const left = [...a].sort()
  const right = [...b].sort()
  return left.every((item, idx) => item === right[idx])
}

const sameContent = (a: SystemClipboardPaths | null, b: SystemClipboardPaths | null) =>
  a === null || b === null ? a === b : a.mode === b.mode && sameItems(a.paths, b.paths)

const leafNames = (paths: readonly string[]) => paths.map((path) => path.slice(path.lastIndexOf('/') + 1))

/** The desktop returns paths with linked folders resolved, so only the names must match. */
const isReadBackOf = (content: SystemClipboardPaths, paths: readonly string[], mode: ClipboardMode) =>
  content.mode === mode && sameItems(leafNames(content.paths), leafNames(paths))

/** Reads the desktop clipboard. Null when it holds no files; rejects when that is not known. */
export const readSystemClipboard = async (): Promise<SystemClipboardPaths | null> => {
  try {
    return toSnapshot(await getSystemClipboardPaths())
  } catch (error) {
    if (isNoPathsError(error)) return null
    throw error
  }
}

const observe = (): Promise<SystemClipboardPaths | null | undefined> =>
  readSystemClipboard().catch(() => undefined)

/**
 * Publishes paths to the desktop clipboard and resolves with the write itself.
 * Once it settles, the newest write records what the desktop holds: the read-back
 * form of our own paths, or the old payload a failed write left behind, which
 * must not later be mistaken for a newer copy from another application.
 */
export const writeSystemClipboard = (paths: string[], mode: ClipboardMode): Promise<void> => {
  const generation = ++writeGeneration
  shared = null
  const write = Promise.resolve(
    copyPathsToSystemClipboard(paths, mode === 'cut' ? 'cut' : undefined),
  )
  const recorded = write
    .then(() => true, () => false)
    .then(async (written) => {
      const seen = await observe()
      if (generation !== writeGeneration) return
      lastSeen = seen
      shared = written && seen && isReadBackOf(seen, paths, mode) ? seen : null
    })
  pendingWrites = Promise.all([pendingWrites, recorded]).then(() => {})
  return write
}

/**
 * Records that this window just made a selection it does not share with the desktop.
 * Whatever the desktop holds now is older, and stays where it is.
 */
export const markSystemClipboardOlder = () => {
  const generation = ++writeGeneration
  // Our own earlier write may still be on its way and must not look newer afterwards.
  const recorded = pendingWrites.then(async () => {
    const seen = await observe()
    if (generation === writeGeneration) lastSeen = seen
  })
  pendingWrites = Promise.all([pendingWrites, recorded]).then(() => {})
}

/** Records a payload this instance imported from the desktop clipboard. */
export const markSystemClipboardSeen = (content: SystemClipboardPaths) => {
  lastSeen = shared = toSnapshot(content)
}

/**
 * Returns the desktop clipboard only when it holds file paths that changed
 * since this instance last saw it, that is, a copy made in another Browsey
 * instance or another application. Pending writes from this instance are
 * awaited first so its own copy is never read back as foreign.
 *
 * Rejects when the desktop holds a selection that cannot be read. It may be the
 * newest one, so using an older selection instead would be a guess.
 */
export const foreignSystemClipboard = async (): Promise<SystemClipboardPaths | null> => {
  await pendingWrites
  let current: SystemClipboardPaths | null
  try {
    current = await readSystemClipboard()
  } catch (error) {
    if (getErrorCode(error) === 'clipboard_read_failed') throw error
    return null
  }
  if (lastSeen === undefined) return null
  return current && !sameContent(current, lastSeen) ? current : null
}

/**
 * Whether a menu should offer Paste for the desktop clipboard. Also true when that
 * cannot be told, or not quickly: pasting then says what is wrong.
 */
export const systemClipboardMayHaveFiles = (): Promise<boolean> =>
  Promise.race([
    readSystemClipboard().then((content) => content !== null, () => true),
    new Promise<boolean>((resolve) => setTimeout(() => resolve(true), MENU_WAIT_MS)),
  ])

/** The local selection this window shares with the desktop, to clear once it has been moved. */
export const sharedSystemClipboard = () => shared

/** Empties the desktop clipboard only if it still holds this selection. */
export const clearSharedSystemClipboard = async (selection: SystemClipboardPaths | null) => {
  if (!selection || shared !== selection) return
  const current = await readSystemClipboard()
  if (shared !== selection || !sameContent(current, selection)) return
  await clearSystemClipboard()
  if (shared === selection) lastSeen = shared = null
}

export const settleSystemClipboardWritesForTests = () => pendingWrites

export const resetSystemClipboardSyncForTests = () => {
  lastSeen = undefined
  shared = null
  pendingWrites = Promise.resolve()
  writeGeneration = 0
}

import { visibleText } from '@/shared/ui/visibleText'
import { cloudDisplayPath } from '../cloudPaths'
import { normalizePath, parentPath } from '../utils'
import type { Entry } from '../model/types'

// A longer ending is more likely the last words of a title than a file type.
const MAX_EXTENSION_LENGTH = 12

/** A name as shown, with the extension apart so that it stays visible when a long name is cut. */
export const entryNameParts = ({ name, kind }: Pick<Entry, 'name' | 'kind'>) => {
  const dot = kind === 'dir' ? -1 : name.lastIndexOf('.')
  const end = dot > 0 && name.length - dot <= MAX_EXTENSION_LENGTH ? dot : name.length
  return { stem: visibleText(name.slice(0, end)), extension: visibleText(name.slice(end)) }
}

export type FolderContext = {
  currentPath: string
  searchMode: boolean
  /** The query the shown results belong to; empty before a search is run. */
  query: string
}

/** The folder of an item in views that collect items from several folders, otherwise null. */
export const entryFolder = (
  entry: Pick<Entry, 'path'>,
  { currentPath, searchMode, query }: FolderContext,
): string | null => {
  if (!searchMode && currentPath !== 'Recent' && currentPath !== 'Starred') return null
  const folder = cloudDisplayPath(parentPath(entry.path))
  if (searchMode) {
    const root = normalizePath(cloudDisplayPath(currentPath))
    if (folder === root) return query ? 'This folder' : null
    const prefix = root.endsWith('/') ? root : `${root}/`
    if (root && folder.startsWith(prefix)) return visibleText(folder.slice(prefix.length))
  }
  return visibleText(folder)
}

export const entryLocation = (entry: Pick<Entry, 'path'>) => cloudDisplayPath(entry.path)

export type EmptyListReason = {
  searchMode: boolean
  /** What the search field holds; it can differ from the query that was run. */
  draft: string
  query: string
  /** Items left out because hidden files are not shown. */
  hiddenCount: number
  /** Items before the text and column filters. */
  sourceCount: number
}

/** Why a list shows nothing. An empty list is not always an empty folder. */
export const emptyListMessage = ({ searchMode, draft, query, hiddenCount, sourceCount }: EmptyListReason) => {
  if (searchMode && draft.trim() !== query.trim()) return 'Press Enter to search.'
  if (sourceCount > 0) return 'No items match the filter.'
  const where = searchMode && query ? 'found' : 'here'
  return hiddenCount > 0 ? `Only hidden items ${where}.` : `No items ${where}.`
}

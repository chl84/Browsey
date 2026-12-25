export type EntryCapabilities = {
  canList: boolean
  canMkdir: boolean
  canDelete: boolean
  canRename: boolean
  canMove: boolean
  canCopy: boolean
  canTrash: boolean
  canUndo: boolean
  canPermissions: boolean
  canCreateFile?: boolean
  canOpenWith?: boolean
  canArchive?: boolean
  canAdvancedRename?: boolean
  canExternalCopy?: boolean
}

export type Entry = {
  name: string
  nameLower?: string
  path: string
  kind: 'dir' | 'file' | 'link'
  ext?: string | null
  size?: number | null
  items?: number | null
  modified?: string | null
  original_path?: string | null
  trash_id?: string | null
  accessed?: string | null
  created?: string | null
  starred?: boolean
  iconId: number
  hidden?: boolean
  network?: boolean
  readOnly?: boolean
  readDenied?: boolean
  capabilities?: EntryCapabilities | null
  /** Internal view state: metadata is still being read, not a filesystem capability. */
  metadataPending?: boolean
}

export type Listing = {
  current: string
  entries: Entry[]
  pendingMetadataPaths?: string[]
  /** Items left out because their names are not valid UTF-8. */
  unrepresentableNames?: number
}

export type SortField = 'name' | 'type' | 'modified' | 'size'
export type DefaultSortField = SortField
export type SortDirection = 'asc' | 'desc'
export type Density = 'cozy' | 'compact'

export type FilterOption = {
  id: string
  label: string
  description?: string
}

export type ListingFacets = {
  name: FilterOption[]
  type: FilterOption[]
  modified: FilterOption[]
  size: FilterOption[]
}

export type Location =
  | { type: 'dir'; path: string }
  | { type: 'recent' }
  | { type: 'starred' }
  | { type: 'network' }
  | { type: 'trash' }

export type Partition = {
  label: string
  path: string
  fs?: string
  removable?: boolean
  /** On a USB drive that may be formatted. A removable volume can also be on an internal drive. */
  formattable?: boolean
  /** Total block-volume capacity, not free space; omitted when unknown or redundant with root. */
  sizeBytes?: number | null
}

export type Column = {
  key: string
  label: string
  sort: SortField
  width: number
  min: number
  align?: 'left' | 'right' | 'center'
  resizable?: boolean
  sortable?: boolean
}

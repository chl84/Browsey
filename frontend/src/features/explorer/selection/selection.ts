export type EntryLike = { path: string }

export const selectAllPaths = (entries: EntryLike[]) => {
  const next = new Set<string>()
  for (const entry of entries) {
    next.add(entry.path)
  }
  return next
}

export const clearSelection = () => new Set<string>()

/**
 * The selected entries that are listed, in the order shown. Actions use this instead of
 * the selected paths, because a filter can hide selected items.
 */
export const selectedEntries = <T extends EntryLike>(listed: T[], selected: ReadonlySet<string>): T[] =>
  selected.size === 0 ? [] : listed.filter((entry) => selected.has(entry.path))

/** An action on one entry covers the selection it is part of, otherwise that entry alone. */
export const entriesForAction = <T extends EntryLike>(listed: T[], selected: ReadonlySet<string>, entry: T): T[] => {
  if (!selected.has(entry.path)) return [entry]
  const entries = selectedEntries(listed, selected)
  return entries.some((candidate) => candidate.path === entry.path) ? entries : [entry]
}

export const selectRange = (entries: EntryLike[], start: number, end: number) => {
  const next = new Set<string>()
  const lo = Math.max(0, Math.min(start, end))
  const hi = Math.min(entries.length - 1, Math.max(start, end))
  for (let i = lo; i <= hi; i++) {
    next.add(entries[i].path)
  }
  return next
}

export const clampIndex = (idx: number, entries: EntryLike[]) => {
  if (entries.length === 0) return -1
  return Math.max(0, Math.min(idx, entries.length - 1))
}

import { get, type Writable } from 'svelte/store'
import type { EntryLike } from './selection'

/**
 * Drops items from the selection when they leave the folder. An item that has not been
 * listed yet stays selected, for example a new folder before the cloud listing has it.
 */
export const createSelectionPruner = (selected: Writable<Set<string>>) => {
  let previous: EntryLike[] = []

  return (listed: EntryLike[]) => {
    const before = previous
    previous = listed
    const paths = get(selected)
    if (paths.size === 0 || listed === before) return
    const present = new Set<string>()
    for (const { path } of listed) if (paths.has(path)) present.add(path)
    if (present.size === paths.size) return
    const gone = before.filter(({ path }) => paths.has(path) && !present.has(path))
    if (gone.length === 0) return
    const kept = new Set(paths)
    for (const { path } of gone) kept.delete(path)
    selected.set(kept)
  }
}

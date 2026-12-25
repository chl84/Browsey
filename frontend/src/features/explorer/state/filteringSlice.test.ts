import { get } from 'svelte/store'
import { expect, it, vi } from 'vitest'
import type { Entry } from '../model/types'
import { createFilteringSlice } from './filteringSlice'
import { FILTER_DEBOUNCE_MS, mapNameLower } from './helpers'
import { createExplorerStores } from './stores'

vi.mock('@/shared/lib/tauri', () => ({ invoke: vi.fn(), convertFileSrc: vi.fn() }))

it.each(['årsrapport', 'a\u030arsrapport', 'ÅRS'])(
  'the folder filter finds %s however the name stores its accents', needle => {
    vi.useFakeTimers()
    const stores = createExplorerStores()
    const { filteredEntries } = createFilteringSlice(stores)
    const unsubscribe = filteredEntries.subscribe(() => {})
    try {
      const names = ['Årsrapport.pdf', 'A\u030arsrapport.docx', 'Arsrapport.txt']
      stores.entries.set(mapNameLower(names.map((name): Entry => ({ name, path: `/docs/${name}`, kind: 'file', iconId: 0 }))))
      stores.filter.set(needle)
      vi.advanceTimersByTime(FILTER_DEBOUNCE_MS)
      expect(get(filteredEntries).map(entry => entry.name)).toEqual(names.slice(0, 2))
    } finally {
      unsubscribe()
      vi.useRealTimers()
    }
  },
)

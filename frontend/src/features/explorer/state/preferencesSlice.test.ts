import { get } from 'svelte/store'
import { expect, it, vi } from 'vitest'
import { invoke } from '@/shared/lib/tauri'
import { createExplorerStores } from './stores'
import { createPreferenceSlice } from './preferencesSlice'

vi.mock('@/shared/lib/tauri', () => ({ invoke: vi.fn(async () => undefined), convertFileSrc: vi.fn() }))

it('saves a default sort that equals the order the list is already using', async () => {
  const stores = createExplorerStores()
  const prefs = createPreferenceSlice(stores, { clearFacetCache: vi.fn(), refreshForSort: vi.fn(async () => {}) })
  stores.sortFieldPref.set('size'); stores.sortDirectionPref.set('desc')
  stores.sortField.set('name'); stores.sortDirection.set('asc')
  await prefs.setSortFieldPref('name')
  await prefs.setSortDirectionPref('asc')
  expect(get(stores.sortFieldPref)).toBe('name')
  expect(get(stores.sortDirectionPref)).toBe('asc')
  expect(invoke).toHaveBeenCalledWith('store_sort_field', { value: 'name' })
  expect(invoke).toHaveBeenCalledWith('store_sort_direction', { value: 'asc' })
})

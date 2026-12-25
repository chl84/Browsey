import { get, writable } from 'svelte/store'
import { describe, expect, it, vi } from 'vitest'
import { createSelectionPruner } from './createSelectionPruner'
import { entriesForAction, selectedEntries } from './selection'

const listing = (...names: string[]) => names.map(name => ({ path: `/owned/${name}` }))
const paths = (...names: string[]) => new Set(names.map(name => `/owned/${name}`))

describe('selection pruning', () => {
  it('drops only the items that left the folder', () => {
    const selected = writable(paths('a', 'b', 'c'))
    const prune = createSelectionPruner(selected)
    prune(listing('a', 'b', 'c', 'd'))
    prune(listing('a', 'c', 'd', 'new'))
    expect(get(selected)).toEqual(paths('a', 'c'))
    prune(listing('d'))
    expect(get(selected)).toEqual(new Set())
  })

  it('keeps an item that is selected before the listing has it', () => {
    const selected = writable(paths())
    const prune = createSelectionPruner(selected)
    prune(listing('a'))
    selected.set(paths('created'))
    prune(listing('a', 'other'))
    expect(get(selected)).toEqual(paths('created'))
    prune(listing('a', 'other', 'created'))
    prune(listing('a', 'other'))
    expect(get(selected)).toEqual(new Set())
  })

  it('keeps a restored selection when the folder changes', () => {
    const selected = writable(paths('a'))
    const prune = createSelectionPruner(selected)
    prune(listing('a', 'b'))
    selected.set(new Set(['/other/x']))
    prune([{ path: '/other/x' }, { path: '/other/y' }])
    expect(get(selected)).toEqual(new Set(['/other/x']))
  })

  it('does not publish an unchanged selection', () => {
    const selected = writable(paths('a'))
    const prune = createSelectionPruner(selected)
    prune(listing('a', 'b'))
    const changed = vi.fn()
    const stop = selected.subscribe(changed)
    changed.mockClear()
    prune(listing('b', 'a'))
    prune(listing('a', 'c'))
    stop()
    expect(changed).not.toHaveBeenCalled()
  })
})

describe('what an action applies to', () => {
  const [a, b, c] = listing('a', 'b', 'c')

  it('is the selected part of the listing, in the order shown', () => {
    expect(selectedEntries([a, b, c], paths('c', 'hidden', 'a'))).toEqual([a, c])
    expect(selectedEntries([a, b, c], new Set())).toEqual([])
  })

  it('is one entry when that entry is not part of a listed selection', () => {
    expect(entriesForAction([a, b, c], paths('a', 'b', 'hidden'), b)).toEqual([a, b])
    expect(entriesForAction([a, b, c], paths('a', 'b'), c)).toEqual([c])
    expect(entriesForAction([a, b], paths('a', 'b', 'c'), c)).toEqual([c])
  })
})

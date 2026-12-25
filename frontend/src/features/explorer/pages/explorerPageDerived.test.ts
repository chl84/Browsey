import { expect, it } from 'vitest'
import { buildExplorerSelectionText } from './explorerPageDerived'

it.each([[0, '0 results'], [1, '1 result'], [2, '2 results']])('counts %i matches of a filter as "%s"', (filteredCount, text) => {
  expect(buildExplorerSelectionText({
    entries: [], selectedPaths: new Set(), filterValue: 'a', filteredCount, formatSelectionLine: () => '',
  })).toBe(text)
})

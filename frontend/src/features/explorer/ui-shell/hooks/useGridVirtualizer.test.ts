import { afterEach, describe, expect, it, vi } from 'vitest'
import { tick } from 'svelte'
import { get, writable } from 'svelte/store'
import { useGridVirtualizer } from './useGridVirtualizer'
import type { Entry } from '../../model/types'

const listing = (count: number) =>
  Array.from({ length: count }, (_, i) => ({ path: `/mock/${i}`, name: `${i}`, kind: 'file', iconId: 1 } as Entry))

const setup = (count = 1000) => {
  const entries = listing(count)
  const source = { entries }
  const styles = document.createElement('div').style
  styles.padding = '20px 20px 32px'
  const readStyle = vi.fn(() => styles)
  vi.stubGlobal('getComputedStyle', readStyle)
  const grid = { clientWidth: 500, clientHeight: 400, scrollTop: 0 } as HTMLDivElement
  const visibleEntries = writable<Entry[]>([])
  const start = writable(0), offsetY = writable(0), totalHeight = writable(0)
  const config = { cardWidth: 100, rowHeight: 100, gap: 0, overscan: 1 }
  const virtualizer = useGridVirtualizer({ getEntries: () => source.entries, getViewMode: () => 'grid', getGridEl: () => grid,
    visibleEntries, start, offsetY, totalHeight, config })
  return { virtualizer, entries, source, grid, visibleEntries, start, totalHeight, config, readStyle }
}

describe('anchored grid zoom reflow', () => {
  afterEach(() => vi.unstubAllGlobals())

  it('publishes the final anchored window in one calculation without moving the old DOM', () => {
    const { virtualizer, grid, visibleEntries, start, totalHeight, readStyle } = setup()
    const publications: Entry[][] = []
    const unsubscribe = visibleEntries.subscribe(value => publications.push(value))
    const resolve = vi.fn(() => 1000)
    expect(virtualizer.recomputeGrid(resolve)).toBe(1000)
    expect(resolve).toHaveBeenCalledExactlyOnceWith(4, 400)
    expect(readStyle).toHaveBeenCalledExactlyOnceWith(grid)
    expect(grid.scrollTop).toBe(0)
    expect(get(start)).toBe(36)
    expect(get(totalHeight)).toBe(25000)
    expect(get(visibleEntries)[0].path).toBe('/mock/36')
    expect(publications).toHaveLength(2) // Initial store value and final window only.
    unsubscribe()
  })

  it('clamps the anchor against the new content height when zooming out at the bottom', () => {
    const { virtualizer, grid, start, visibleEntries, totalHeight, config } = setup(100)
    grid.scrollTop = 9000
    config.cardWidth = 200
    expect(virtualizer.recomputeGrid(() => 100000)).toBe(4652)
    expect(get(totalHeight)).toBe(5000)
    expect(get(start)).toBe(90)
    expect(get(visibleEntries).at(-1)?.path).toBe('/mock/99')
    config.cardWidth = 100
    expect(virtualizer.recomputeGrid(() => 100000)).toBe(2152)
    expect(get(totalHeight)).toBe(2500)
    expect(get(visibleEntries).at(-1)?.path).toBe('/mock/99')
  })

  it('clamps negative anchors and handles listings shorter than the viewport', () => {
    const { virtualizer, start, visibleEntries } = setup(2)
    expect(virtualizer.recomputeGrid(() => -100)).toBe(0)
    expect(virtualizer.recomputeGrid(() => 100)).toBe(0)
    expect(get(start)).toBe(0)
    expect(get(visibleEntries)).toHaveLength(2)
  })

  it('keeps ordinary scrolling virtualized without an anchor callback', () => {
    const { virtualizer, grid, visibleEntries, start } = setup(100000)
    grid.scrollTop = 1000
    expect(virtualizer.recomputeGrid()).toBe(1000)
    expect(get(start)).toBe(36)
    expect(get(visibleEntries)).toHaveLength(24)
  })
})

describe('grid reflow when the window changes width', () => {
  afterEach(() => vi.unstubAllGlobals())

  // Four columns in 500 px, two in 250.
  const resizable = (count = 1000) => {
    const harness = setup(count)
    const grid = harness.grid as { clientWidth: number; clientHeight: number; scrollTop: number; scrollTo?: unknown }
    grid.scrollTo = ({ top }: { top: number }) => { grid.scrollTop = top }
    harness.virtualizer.recomputeGrid()
    const resize = async (clientWidth: number) => {
      grid.clientWidth = clientWidth
      harness.virtualizer.recomputeGrid()
      await tick()
    }
    return { ...harness, grid, resize }
  }

  it('keeps the item at the top of the view there, and returns to it', async () => {
    const { grid, resize, visibleEntries, start } = resizable()
    grid.scrollTop = 5030
    await resize(250)
    // Item 200 was at the top in row 50 of four columns; it is in row 100 of two.
    expect(grid.scrollTop).toBe(10030)
    expect(get(start)).toBeLessThanOrEqual(200)
    expect(get(visibleEntries).some(entry => entry.path === '/mock/200')).toBe(true)
    await resize(500)
    expect(grid.scrollTop).toBe(5030)
  })

  it('does not drift while the width changes step by step', async () => {
    const { grid, resize } = resizable()
    grid.scrollTop = 5000
    for (const width of [440, 340, 240, 140, 240, 340, 440, 500]) await resize(width)
    expect(grid.scrollTop).toBe(5000)
  })

  it('starts from the new place after the user has scrolled', async () => {
    const { grid, resize } = resizable()
    grid.scrollTop = 5000
    await resize(250)
    grid.scrollTop = 0
    await resize(500)
    expect(grid.scrollTop).toBe(0)
    grid.scrollTop = 400
    await resize(250)
    expect(grid.scrollTop).toBe(800)
  })

  it('does not carry the item of one folder over to the next', async () => {
    const { grid, resize, source } = resizable(40)
    grid.scrollTop = 600
    // Eight columns leave so few rows that the position is limited by the end of the listing.
    await resize(900)
    expect(grid.scrollTop).toBe(152)
    source.entries = listing(1000)
    await resize(500)
    expect(grid.scrollTop).toBeCloseTo(252)
  })

  it('leaves the position alone when the number of columns stays the same', async () => {
    const { grid, resize } = resizable()
    const scrollTo = vi.fn()
    grid.scrollTo = scrollTo
    grid.scrollTop = 5000
    await resize(490)
    expect(scrollTo).not.toHaveBeenCalled()
  })
})

describe('moving to an item with the keyboard', () => {
  afterEach(() => vi.unstubAllGlobals())

  it('draws an item outside the rendered window, scrolls to it and focuses it', async () => {
    const { virtualizer, grid, visibleEntries, start } = setup(1000)
    const focus = vi.fn()
    Object.assign(grid, {
      scrollTo: ({ top }: { top: number }) => { grid.scrollTop = top },
      querySelector: (selector: string) => {
        const index = Number(/data-index="(\d+)"/.exec(selector)![1])
        const rendered = index >= get(start) && index < get(start) + get(visibleEntries).length
        return rendered ? { focus: (options: FocusOptions) => focus(index, options) } : null
      },
    })
    virtualizer.recomputeGrid()
    await virtualizer.ensureGridVisible(999)
    expect(grid.scrollTop).toBe(24600)
    expect(focus).toHaveBeenLastCalledWith(999, { preventScroll: true })
    await virtualizer.ensureGridVisible(998)
    expect(grid.scrollTop).toBe(24600)
    expect(focus).toHaveBeenLastCalledWith(998, { preventScroll: true })
  })
})

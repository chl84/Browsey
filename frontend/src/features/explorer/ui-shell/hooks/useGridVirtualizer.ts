import { tick } from 'svelte'
import { writable, type Writable } from 'svelte/store'
import type { Entry } from '../../model/types'

type GridConfig = {
  cardWidth: number
  rowHeight: number
  gap: number
  overscan: number
}

type Params = {
  getEntries: () => Entry[]
  getViewMode: () => 'list' | 'grid'
  getGridEl: () => HTMLDivElement | null
  start: Writable<number>
  offsetY: Writable<number>
  totalHeight: Writable<number>
  visibleEntries: Writable<Entry[]>
  config: GridConfig
}

export const useGridVirtualizer = ({
  getEntries,
  getViewMode,
  getGridEl,
  start,
  offsetY,
  totalHeight,
  visibleEntries,
  config,
}: Params) => {
  const gridStart = writable(0)
  const gridOffsetY = writable(0)
  const gridTotalHeight = writable(0)
  const gridColsStore = writable(1)
  let gridColsValue = 1
  let scrollRaf: number | null = null
  let layout: { gridEl: HTMLDivElement; cols: number; rowStride: number } | null = null
  // The item at the top of the view. It is kept while the width changes step by step, since taking a
  // new one at every step would drift, and dropped when the user scrolls or the listing changes.
  let topItem: { entries: Entry[]; index: number; offset: number; scrollTop: number } | null = null

  const getGridCols = () => gridColsValue

  const hasScrolledFrom = (scrollTop: number) => Math.abs((getGridEl()?.scrollTop ?? 0) - scrollTop) > 1

  /** Where to scroll to keep the same items in view when columns or row height change, or null. */
  const reflowScrollTop = (gridEl: HTMLDivElement, entries: Entry[], cols: number, rowStride: number) => {
    if (layout?.gridEl !== gridEl || (layout.cols === cols && layout.rowStride === rowStride)) return null
    if (topItem?.entries !== entries || hasScrolledFrom(topItem.scrollTop)) {
      const rows = gridEl.scrollTop / layout.rowStride
      const row = Math.floor(rows)
      topItem = { entries, index: row * layout.cols, offset: rows - row, scrollTop: gridEl.scrollTop }
    }
    return (Math.floor(topItem.index / cols) + topItem.offset) * rowStride
  }

  const recomputeGrid = (resolveScrollTop?: (cols: number, viewport: number) => number | null) => {
    if (getViewMode() !== 'grid') return
    const gridEl = getGridEl()
    if (!gridEl) return
    const list = getEntries()
    const styles = getComputedStyle(gridEl)
    const horizontalPadding = (parseFloat(styles.paddingLeft) || 0) + (parseFloat(styles.paddingRight) || 0)
    const verticalPadding = (parseFloat(styles.paddingTop) || 0) + (parseFloat(styles.paddingBottom) || 0)
    const width = Math.max(0, gridEl.clientWidth - horizontalPadding)
    gridColsValue = Math.max(1, Math.floor((width + config.gap) / (config.cardWidth + config.gap)))
    gridColsStore.set(gridColsValue)
    const rowStride = config.rowHeight + config.gap
    const totalRows = Math.ceil(list.length / gridColsValue)
    const viewport = gridEl.clientHeight
    const totalH = totalRows * rowStride
    const reflowTop = resolveScrollTop ? null : reflowScrollTop(gridEl, list, gridColsValue, rowStride)
    const requestedTop = resolveScrollTop ? resolveScrollTop(gridColsValue, viewport) : reflowTop
    const scrollTop = requestedTop == null ? gridEl.scrollTop
      : Math.max(0, Math.min(requestedTop, totalH + verticalPadding - viewport))
    layout = { gridEl, cols: gridColsValue, rowStride }
    if (reflowTop !== null && topItem) {
      topItem.scrollTop = scrollTop
      // Before the new layout is drawn, the browser would clamp the position to the old height.
      void tick().then(() => { if (getGridEl() === gridEl) gridEl.scrollTo({ top: scrollTop }) })
    }
    const startRow = Math.min(totalRows, Math.max(0, Math.floor(scrollTop / rowStride) - config.overscan))
    const endRow = Math.min(totalRows, Math.ceil((scrollTop + viewport) / rowStride) + config.overscan)
    const startIdx = startRow * gridColsValue
    const endIdx = Math.min(list.length, endRow * gridColsValue)
    gridStart.set(startIdx)
    gridOffsetY.set(startRow * rowStride)
    gridTotalHeight.set(totalH)
    visibleEntries.set(list.slice(startIdx, endIdx))
    start.set(startIdx)
    offsetY.set(startRow * rowStride)
    totalHeight.set(totalH)
    return scrollTop
  }

  const handleGridScroll = () => {
    if (getViewMode() !== 'grid') return
    if (scrollRaf !== null) return
    scrollRaf = requestAnimationFrame(() => {
      scrollRaf = null
      if (topItem && hasScrolledFrom(topItem.scrollTop)) topItem = null
      recomputeGrid()
    })
  }

  /** Scroll to an item and give it the keyboard focus, which tells assistive technology where it is. */
  const ensureGridVisible = async (index: number) => {
    const gridEl = getGridEl()
    const cols = getGridCols()
    if (!gridEl || cols <= 0) return
    const rowStride = config.rowHeight + config.gap
    const row = Math.floor(index / Math.max(1, cols))
    const top = row * rowStride
    const bottom = top + rowStride
    const currentTop = gridEl.scrollTop
    const currentBottom = currentTop + gridEl.clientHeight
    const nextTop = top < currentTop ? top : bottom > currentBottom ? bottom - gridEl.clientHeight : null
    const card = () => gridEl.querySelector<HTMLElement>(`.card[data-index="${index}"]`)
    // An item outside the rendered window must be drawn before it can take the focus.
    if (nextTop !== null && !card()) recomputeGrid(() => nextTop)
    await tick()
    if (nextTop !== null) gridEl.scrollTo({ top: nextTop })
    card()?.focus({ preventScroll: true })
  }

  return {
    gridCols: gridColsStore,
    getGridCols,
    gridStart,
    gridOffsetY,
    gridTotalHeight,
    recomputeGrid,
    handleGridScroll,
    ensureGridVisible,
  }
}

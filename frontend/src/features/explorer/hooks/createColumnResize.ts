import { get, type Writable } from 'svelte/store'
import type { Column } from '../model/types'

const KEYBOARD_STEP = 16
const KEYBOARD_SAVE_DELAY_MS = 300

export const createColumnResize = (
  cols: Writable<Column[]>,
  persist: () => Promise<void>,
  getMaxWidth?: () => number | null,
) => {
  let resizeState: { index: number; startX: number; startWidth: number } | null = null
  let saveTimer: ReturnType<typeof setTimeout> | null = null

  const setWidth = (index: number, width: number) => {
    const list = get(cols)
    const maxWidth = getMaxWidth?.() ?? null

    const otherWidth = list.reduce((sum, col, idx) => (idx === index ? sum : sum + col.width), 0)
    const proposed = Math.max(list[index].min, width)
    const capped =
      maxWidth === null
        ? proposed
        : Math.min(proposed, Math.max(list[index].min, maxWidth - otherWidth))

    cols.set(list.map((c, i) => (i === index ? { ...c, width: capped } : c)))
  }

  /** Starts a drag with the pointer, or takes one step with an arrow key. */
  const startResize = (index: number, event: PointerEvent | KeyboardEvent) => {
    event.preventDefault()
    event.stopPropagation()
    const list = get(cols)
    if (event instanceof KeyboardEvent) {
      setWidth(index, list[index].width + (event.key === 'ArrowRight' ? KEYBOARD_STEP : -KEYBOARD_STEP))
      if (saveTimer !== null) clearTimeout(saveTimer)
      saveTimer = setTimeout(() => {
        saveTimer = null
        void persist()
      }, KEYBOARD_SAVE_DELAY_MS)
      return
    }
    resizeState = {
      index,
      startX: event.clientX,
      startWidth: list[index].width,
    }
    window.addEventListener('pointermove', handleResizeMove)
    window.addEventListener('pointerup', handleResizeEnd, { once: true })
  }

  const handleResizeMove = (event: PointerEvent) => {
    if (!resizeState) return
    setWidth(resizeState.index, resizeState.startWidth + event.clientX - resizeState.startX)
  }

  const handleResizeEnd = () => {
    resizeState = null
    window.removeEventListener('pointermove', handleResizeMove)
    void persist()
  }

  return {
    startResize,
    handleResizeEnd,
  }
}

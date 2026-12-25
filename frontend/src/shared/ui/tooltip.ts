import { visibleText } from './visibleText'

export type TooltipContent = string | (() => string)

type TooltipInput =
  | TooltipContent
  | {
      content: TooltipContent
      delayMs?: number
      /** Selector of the control around the node whose keyboard focus also shows the tooltip. */
      focusOwner?: string
    }

const DEFAULT_DELAY_MS = 750
const EDGE_MARGIN = 8

const toGetter = (input: TooltipContent): (() => string) =>
  typeof input === 'function' ? (input as () => string) : () => input

const parseInput = (input: TooltipInput): { getText: () => string; delayMs: number; focusOwner?: string } => {
  if (typeof input === 'string' || typeof input === 'function') {
    return { getText: toGetter(input), delayMs: DEFAULT_DELAY_MS }
  }
  return {
    getText: toGetter(input.content),
    delayMs: input.delayMs ?? DEFAULT_DELAY_MS,
    focusOwner: input.focusOwner,
  }
}

export function tooltip(node: HTMLElement, input: TooltipInput) {
  const initial = parseInput(input)
  let { getText, delayMs } = initial
  let tooltipEl: HTMLDivElement | null = null
  let showTimer: number | null = null
  const owner = initial.focusOwner ? node.closest<HTMLElement>(initial.focusOwner) : null

  const place = () => {
    if (!tooltipEl) return
    const rect = node.getBoundingClientRect()
    const ttRect = tooltipEl.getBoundingClientRect()
    let left = rect.left + rect.width / 2 - ttRect.width / 2
    left = Math.max(EDGE_MARGIN, Math.min(window.innerWidth - ttRect.width - EDGE_MARGIN, left))
    const above = rect.top - ttRect.height - EDGE_MARGIN
    const below = Math.min(rect.bottom + EDGE_MARGIN, window.innerHeight - ttRect.height - EDGE_MARGIN)
    tooltipEl.style.left = `${left}px`
    tooltipEl.style.top = `${Math.max(EDGE_MARGIN, above >= EDGE_MARGIN ? above : below)}px`
  }

  const hide = () => {
    if (showTimer !== null) {
      clearTimeout(showTimer)
      showTimer = null
    }
    if (tooltipEl) {
      tooltipEl.remove()
      tooltipEl = null
    }
    window.removeEventListener('scroll', handleScroll, true)
    window.removeEventListener('resize', hide)
    window.removeEventListener('keydown', handleKeydown, true)
  }

  const show = () => {
    const text = getText()
    if (!text) {
      hide()
      return
    }
    tooltipEl = document.createElement('div')
    tooltipEl.className = 'browsey-tooltip'
    tooltipEl.textContent = visibleText(text)
    document.body.appendChild(tooltipEl)
    place()
  }

  const handleMove = () => place()
  // Moving to a row can scroll it into view; that must not cancel the tooltip it is waiting for.
  const handleScroll = () => {
    if (tooltipEl) hide()
  }
  const handleKeydown = (event: KeyboardEvent) => {
    if (event.key === 'Escape') hide()
  }

  const scheduleShow = () => {
    if (tooltipEl || showTimer !== null) return
    // File rows carry a tooltip each, so only a pending or visible one listens on the window.
    window.addEventListener('scroll', handleScroll, true)
    window.addEventListener('resize', hide)
    window.addEventListener('keydown', handleKeydown, true)
    showTimer = window.setTimeout(() => {
      showTimer = null
      show()
    }, delayMs)
  }

  // A click also focuses the control, but then the pointer decides what to explain.
  const handleOwnerFocus = () => {
    if (owner?.matches(':focus-visible')) scheduleShow()
  }

  node.addEventListener('mouseenter', scheduleShow)
  node.addEventListener('focus', scheduleShow)
  node.addEventListener('mouseleave', hide)
  node.addEventListener('blur', hide)
  node.addEventListener('mousemove', handleMove)
  owner?.addEventListener('focus', handleOwnerFocus)
  owner?.addEventListener('blur', hide)

  return {
    update(nextInput: TooltipInput) {
      const parsed = parseInput(nextInput)
      getText = parsed.getText
      delayMs = parsed.delayMs
      if (tooltipEl) {
        const text = getText()
        if (text) {
          tooltipEl.textContent = visibleText(text)
          place()
        } else {
          hide()
        }
      }
    },
    destroy() {
      hide()
      node.removeEventListener('mouseenter', scheduleShow)
      node.removeEventListener('focus', scheduleShow)
      node.removeEventListener('mouseleave', hide)
      node.removeEventListener('blur', hide)
      node.removeEventListener('mousemove', handleMove)
      owner?.removeEventListener('focus', handleOwnerFocus)
      owner?.removeEventListener('blur', hide)
    },
  }
}

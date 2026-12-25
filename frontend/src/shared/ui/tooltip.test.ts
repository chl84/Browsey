import { afterEach, describe, expect, it, vi } from 'vitest'
import { tooltip } from './tooltip'

describe('tooltip', () => {
  afterEach(() => {
    vi.useRealTimers()
    document.body.innerHTML = ''
  })

  it('shows after delay and hides on mouseleave', () => {
    vi.useFakeTimers()
    const node = document.createElement('button')
    document.body.appendChild(node)

    const action = tooltip(node, 'Copy path')
    node.dispatchEvent(new MouseEvent('mouseenter', { bubbles: true }))

    expect(document.querySelector('.browsey-tooltip')).toBeNull()

    vi.advanceTimersByTime(750)

    const tooltipEl = document.querySelector('.browsey-tooltip')
    expect(tooltipEl).not.toBeNull()
    expect(tooltipEl?.textContent).toBe('Copy path')

    node.dispatchEvent(new MouseEvent('mouseleave', { bubbles: true }))
    expect(document.querySelector('.browsey-tooltip')).toBeNull()
    action.destroy()
  })

  it('updates text while visible', () => {
    vi.useFakeTimers()
    const node = document.createElement('button')
    document.body.appendChild(node)

    const action = tooltip(node, 'First')
    node.dispatchEvent(new FocusEvent('focus', { bubbles: true }))
    vi.advanceTimersByTime(750)
    expect(document.querySelector('.browsey-tooltip')?.textContent).toBe('First')

    action.update('Second')
    expect(document.querySelector('.browsey-tooltip')?.textContent).toBe('Second')
    action.destroy()
  })

  it.each([0, 750])('dismisses tooltips with Escape after %s ms without consuming the key', (elapsed) => {
    vi.useFakeTimers()
    const node = document.createElement('button')
    document.body.appendChild(node)
    const action = tooltip(node, 'Copy path')

    try {
      node.focus()
      vi.advanceTimersByTime(elapsed)
      const event = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })
      const onKeydown = vi.fn()
      window.addEventListener('keydown', onKeydown, { once: true })
      node.dispatchEvent(event)
      vi.advanceTimersByTime(750)

      expect(document.querySelector('.browsey-tooltip')).toBeNull()
      expect(document.activeElement).toBe(node)
      expect(event.defaultPrevented).toBe(false)
      expect(onKeydown).toHaveBeenCalledOnce()
    } finally {
      action.destroy()
    }
  })

  it('keeps a hovered tooltip visible for other keys and dismisses it with Escape', () => {
    vi.useFakeTimers()
    const node = document.createElement('button')
    document.body.appendChild(node)
    const action = tooltip(node, 'Copy path')

    try {
      node.dispatchEvent(new MouseEvent('mouseenter'))
      vi.advanceTimersByTime(750)
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }))
      expect(document.querySelector('.browsey-tooltip')?.textContent).toBe('Copy path')

      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
      expect(document.querySelector('.browsey-tooltip')).toBeNull()
    } finally {
      action.destroy()
    }
  })

  it('explains a label when the control around it gets the keyboard focus, not when it is clicked', () => {
    vi.useFakeTimers()
    const control = document.createElement('button')
    const label = document.createElement('span')
    control.append(label)
    document.body.append(control)
    const action = tooltip(label, { content: 'Full name', focusOwner: 'button' })
    const focus = (visible: boolean) => {
      control.matches = (selector: string) => selector === ':focus-visible' && visible
      control.dispatchEvent(new FocusEvent('focus'))
      vi.advanceTimersByTime(750)
    }
    focus(false)
    expect(document.querySelector('.browsey-tooltip')).toBeNull()
    focus(true)
    expect(document.querySelector('.browsey-tooltip')?.textContent).toBe('Full name')
    control.dispatchEvent(new FocusEvent('blur'))
    expect(document.querySelector('.browsey-tooltip')).toBeNull()
    action.destroy()
  })

  it('marks hidden characters', () => {
    vi.useFakeTimers()
    const node = document.createElement('span')
    document.body.append(node)
    const action = tooltip(node, 'photo\u202Egpj.jar')
    node.dispatchEvent(new MouseEvent('mouseenter'))
    vi.advanceTimersByTime(750)
    expect(document.querySelector('.browsey-tooltip')?.textContent).toBe('photo‹U+202E›gpj.jar')
    action.destroy()
  })

  it('appears below when there is no room above', () => {
    vi.useFakeTimers()
    const node = document.createElement('span')
    document.body.append(node)
    node.getBoundingClientRect = () => new DOMRect(50, 10, 20, 20)
    const action = tooltip(node, 'Copy path')
    node.dispatchEvent(new MouseEvent('mouseenter'))
    vi.advanceTimersByTime(750)
    expect(document.querySelector<HTMLElement>('.browsey-tooltip')!.style.top).toBe('38px')
    action.destroy()
  })

  it('waits through a scroll but disappears with the next one once shown', () => {
    vi.useFakeTimers()
    const node = document.createElement('span')
    document.body.append(node)
    const action = tooltip(node, 'Copy path')
    node.dispatchEvent(new MouseEvent('mouseenter'))
    window.dispatchEvent(new Event('scroll'))
    vi.advanceTimersByTime(750)
    expect(document.querySelector('.browsey-tooltip')).not.toBeNull()
    window.dispatchEvent(new Event('scroll'))
    expect(document.querySelector('.browsey-tooltip')).toBeNull()
    action.destroy()
  })

  it('removes tooltip on destroy', () => {
    vi.useFakeTimers()
    const node = document.createElement('button')
    document.body.appendChild(node)

    const action = tooltip(node, 'Tooltip text')
    node.dispatchEvent(new MouseEvent('mouseenter', { bubbles: true }))
    vi.advanceTimersByTime(750)
    expect(document.querySelector('.browsey-tooltip')).not.toBeNull()

    action.destroy()
    expect(document.querySelector('.browsey-tooltip')).toBeNull()
  })
})

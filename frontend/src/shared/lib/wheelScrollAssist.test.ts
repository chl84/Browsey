import { afterEach, describe, expect, it } from 'vitest'
import { applyContainedWheelScrollAssist } from './wheelScrollAssist'

const defineScrollableMetrics = (
  el: HTMLElement,
  {
    clientHeight,
    scrollHeight,
    scrollTop = 0,
  }: { clientHeight: number; scrollHeight: number; scrollTop?: number },
) => {
  Object.defineProperty(el, 'clientHeight', { configurable: true, value: clientHeight })
  Object.defineProperty(el, 'scrollHeight', { configurable: true, value: scrollHeight })
  el.scrollTop = scrollTop
}

describe('applyContainedWheelScrollAssist', () => {
  afterEach(() => {
    document.body.innerHTML = ''
  })

  it('scrolls the nearest scrollable ancestor within the boundary', () => {
    const modal = document.createElement('div')
    const panel = document.createElement('div')
    const content = document.createElement('div')

    modal.style.overflowY = 'auto'
    panel.style.overflowY = 'auto'

    defineScrollableMetrics(modal, { clientHeight: 200, scrollHeight: 200, scrollTop: 0 })
    defineScrollableMetrics(panel, { clientHeight: 100, scrollHeight: 300, scrollTop: 0 })

    panel.appendChild(content)
    modal.appendChild(panel)
    document.body.appendChild(modal)

    const event = new WheelEvent('wheel', { deltaY: 40, deltaMode: 0, cancelable: true })
    Object.defineProperty(event, 'target', { configurable: true, value: content })

    const handled = applyContainedWheelScrollAssist(modal, event)

    expect(handled).toBe(true)
    expect(panel.scrollTop).toBeGreaterThan(0)
    expect(modal.scrollTop).toBe(0)
  })

  it('contains wheel defaults when no scrollable ancestor exists', () => {
    const modal = document.createElement('div')
    const content = document.createElement('div')

    modal.style.overflowY = 'hidden'
    defineScrollableMetrics(modal, { clientHeight: 200, scrollHeight: 200, scrollTop: 0 })

    modal.appendChild(content)
    document.body.appendChild(modal)

    const event = new WheelEvent('wheel', { deltaY: 40, deltaMode: 0, cancelable: true })
    Object.defineProperty(event, 'target', { configurable: true, value: content })

    const handled = applyContainedWheelScrollAssist(modal, event)

    expect(handled).toBe(true)
    expect(event.defaultPrevented).toBe(true)
  })

  it('preserves Ctrl-wheel zoom and non-cancelable native wheel bursts', () => {
    const modal = document.createElement('div')
    modal.style.overflowY = 'auto'
    defineScrollableMetrics(modal, { clientHeight: 200, scrollHeight: 600 })
    document.body.append(modal)
    // With its own clock, the burst does not end early when the test runs slowly.
    const wheelAt = (timeStamp: number, options: WheelEventInit) => {
      const event = new WheelEvent('wheel', { deltaY: 40, ...options })
      Object.defineProperties(event, { target: { value: modal }, timeStamp: { value: timeStamp } })
      return event
    }
    for (const options of [{ ctrlKey: true, cancelable: true }, { cancelable: false }]) {
      const event = wheelAt(1_000, options)
      expect(applyContainedWheelScrollAssist(modal, event)).toBe(false)
      expect(event.defaultPrevented).toBe(false)
      expect(modal.scrollTop).toBe(0)
    }
    // Later cancelable events in a native burst also retain their default.
    const event = wheelAt(1_100, { cancelable: true })
    expect(applyContainedWheelScrollAssist(modal, event)).toBe(false)
    expect(event.defaultPrevented).toBe(false)
  })

  it('preserves horizontal scrolling inside a dialog', () => {
    const modal = document.createElement('div')
    document.body.append(modal)
    const event = new WheelEvent('wheel', { deltaX: 40, deltaY: 0, cancelable: true })
    Object.defineProperty(event, 'target', { value: modal })
    expect(applyContainedWheelScrollAssist(modal, event)).toBe(false)
    expect(event.defaultPrevented).toBe(false)
  })
})

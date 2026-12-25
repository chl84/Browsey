import { describe, expect, it } from 'vitest'
import { eventMatchesAccelerator, keyboardEventToAccelerator } from './keymap'

const event = (key: string, init: KeyboardEventInit = {}) => new KeyboardEvent('keydown', { key, ...init })

describe('keys that move focus or activate controls', () => {
  const keys = ['Tab', 'Enter', ' ', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'Home', 'End', 'PageUp', 'PageDown']

  it.each(keys)('are no shortcut on their own or with Shift: %s', (key) => {
    expect(keyboardEventToAccelerator(event(key))).toBeNull()
    expect(keyboardEventToAccelerator(event(key, { shiftKey: true }))).toBeNull()
    const name = key === ' ' ? 'Space' : key
    expect(eventMatchesAccelerator(event(key), name)).toBe(false)
    expect(eventMatchesAccelerator(event(key, { shiftKey: true }), `Shift+${name}`)).toBe(false)
  })

  it.each(keys)('are a shortcut with Ctrl, Cmd or Alt: %s', (key) => {
    const name = key === ' ' ? 'Space' : key
    expect(keyboardEventToAccelerator(event(key, { ctrlKey: true }))).toBe(`Ctrl+${name}`)
    expect(keyboardEventToAccelerator(event(key, { metaKey: true }))).toBe(`Ctrl+${name}`)
    expect(eventMatchesAccelerator(event(key, { altKey: true, shiftKey: true }), `Alt+Shift+${name}`)).toBe(true)
  })

  it('leaves the default shortcuts without a modifier alone', () => {
    for (const key of ['Backspace', 'Delete', 'F5']) expect(keyboardEventToAccelerator(event(key))).toBe(key)
    expect(keyboardEventToAccelerator(event('Delete', { shiftKey: true }))).toBe('Shift+Delete')
  })
})

describe('keyboard layouts', () => {
  it.each([
    ['Cyrillic', '\u0441', 'KeyC', 'Ctrl+C'],
    ['Greek', '\u03C8', 'KeyC', 'Ctrl+C'],
    ['Hebrew', '\u05D1', 'KeyC', 'Ctrl+C'],
    ['Arabic digits', '\u0663', 'Digit3', 'Ctrl+3'],
  ])('falls back to the physical key on %s', (_, key, code, accelerator) => {
    expect(keyboardEventToAccelerator(event(key, { code, ctrlKey: true }))).toBe(accelerator)
    expect(eventMatchesAccelerator(event(key, { code, ctrlKey: true }), accelerator)).toBe(true)
  })

  it('goes by the letter, not the position, on Latin layouts', () => {
    expect(eventMatchesAccelerator(event('z', { code: 'KeyY', ctrlKey: true }), 'Ctrl+Z')).toBe(true)
    expect(eventMatchesAccelerator(event('z', { code: 'KeyY', ctrlKey: true }), 'Ctrl+Y')).toBe(false)
    expect(keyboardEventToAccelerator(event('\u00F8', { code: 'KeyO', ctrlKey: true }))).toBeNull()
    expect(keyboardEventToAccelerator(event(';', { code: 'KeyQ', ctrlKey: true }))).toBeNull()
  })
})

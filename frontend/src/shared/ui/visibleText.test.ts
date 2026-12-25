import { expect, it } from 'vitest'
import { visibleText } from './visibleText'

it.each([
  ['a direction override', 'photo\u202Egpj.jar', 'photo‹U+202E›gpj.jar'],
  ['direction isolates and marks', '\u2066a\u2069\u200F.txt', '‹U+2066›a‹U+2069›‹U+200F›.txt'],
  ['control characters', 'a\nb\tc\u0085.txt', 'a‹U+000A›b‹U+0009›c‹U+0085›.txt'],
  ['invisible characters', 'invoice\u200B.pdf\u00AD\uFEFF', 'invoice‹U+200B›.pdf‹U+00AD›‹U+FEFF›'],
  ['a line separator', 'a\u2028b', 'a‹U+2028›b'],
])('shows %s as a visible mark', (_, name, shown) => {
  expect(visibleText(name)).toBe(shown)
})

it.each(['Årsrapport 2026.pdf', 'שלום.txt', '報告.docx', '👨‍👩‍👧.png', 'می‌خواهم.txt', 'a  b .txt'])(
  'leaves the ordinary name %s unchanged', (name) => {
    expect(visibleText(name)).toBe(name)
  })

it('keeps the line breaks of a message but not other hidden characters', () => {
  expect(visibleText('Copy failed\n\nphoto\u202Egpj.jar', { keepLineBreaks: true })).toBe('Copy failed\n\nphoto‹U+202E›gpj.jar')
})

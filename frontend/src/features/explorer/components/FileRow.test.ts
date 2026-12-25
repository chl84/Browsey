import { mount, tick, unmount } from 'svelte'
import { afterEach, expect, it, vi } from 'vitest'
import FileRow from './FileRow.svelte'

afterEach(() => {
  vi.useRealTimers()
  document.body.innerHTML = ''
})

it('exposes the selected state of a file row to assistive technology', async () => {
  const entry = { name: 'a.txt', path: '/owned/a.txt', kind: 'file' as const, iconId: 0 }
  const component = mount(FileRow, { target: document.body, props: { entry, selected: true } })
  await tick()
  const row = document.querySelector('.row')!
  expect(row.getAttribute('aria-selected') ?? row.getAttribute('aria-pressed')).toBe('true')
  await unmount(component)
})

it('shows the extension and marks characters that would disguise the name, without changing the path', async () => {
  const entry = { name: 'photo\u202Egpj.jar', path: '/owned/photo\u202Egpj.jar', kind: 'file' as const, ext: 'jar', iconId: 0 }
  const component = mount(FileRow, { target: document.body, props: { entry } })
  await tick()
  expect(document.querySelector('.name')!.textContent!.trim()).toBe('photo‹U+202E›gpj.jar')
  expect(document.querySelector<HTMLElement>('.row')!.dataset.path).toBe(entry.path)
  await unmount(component)
})

it.each([
  ['a cut name', 40, 'A long name.txt'],
  ['a name that fits', 200, null],
])('explains only %s in full when hovered', async (_, width, text) => {
  vi.useFakeTimers()
  const entry = { name: 'A long name.txt', path: '/owned/A long name.txt', kind: 'file' as const, iconId: 0 }
  const component = mount(FileRow, { target: document.body, props: { entry } })
  await tick()
  const stem = document.querySelector('.stem')!
  Object.defineProperties(stem, { scrollWidth: { value: 100 }, clientWidth: { value: width } })
  document.querySelector('.name')!.dispatchEvent(new MouseEvent('mouseenter'))
  await vi.advanceTimersByTimeAsync(750)
  expect(document.querySelector('.browsey-tooltip')?.textContent ?? null).toBe(text)
  await unmount(component)
})

it('shows the whole path of a row that shows its folder', async () => {
  vi.useFakeTimers()
  const entry = { name: 'invoice.pdf', path: '/docs/Client A/2026/invoice.pdf', kind: 'file' as const, iconId: 0 }
  const component = mount(FileRow, { target: document.body, props: { entry, folder: 'Client A/2026' } })
  await tick()
  expect(document.querySelector('.folder')!.textContent).toBe('Client A/2026')
  document.querySelector('.name')!.dispatchEvent(new MouseEvent('mouseenter'))
  await vi.advanceTimersByTimeAsync(750)
  expect(document.querySelector('.browsey-tooltip')?.textContent).toBe(entry.path)
  await unmount(component)
})

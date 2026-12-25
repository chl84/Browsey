import { mount, tick, unmount } from 'svelte'
import { createClassComponent } from 'svelte/legacy'
import { get } from 'svelte/store'
import { afterEach, expect, it, vi } from 'vitest'
import { anyModalOpen } from '@/shared/ui/modalOpenState'
import FileList from './FileList.svelte'
import ColumnFilterMenu from './ColumnFilterMenu.svelte'
import { defaultColumns } from '../state/helpers'

const components: ReturnType<typeof mount>[] = []
afterEach(async () => {
  for (const component of components.splice(0)) await unmount(component)
  vi.restoreAllMocks()
  document.body.innerHTML = ''
})

const settle = async () => { for (let i = 0; i < 4; i++) await tick() }
const press = async (key: string, init: KeyboardEventInit = {}) => {
  const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init })
  document.activeElement!.dispatchEvent(event)
  await settle()
  return event
}

it('is opened, used and left with the keyboard alone', async () => {
  const entries = ['a.pdf', 'b.txt', 'c.txt'].map(name => ({
    name, path: `/owned/${name}`, kind: 'file' as const, ext: name.split('.')[1], iconId: 0,
  }))
  const onToggleFilter = vi.fn()
  components.push(mount(FileList, { target: document.body, props: {
    cols: defaultColumns, filterSourceEntries: entries, filteredEntries: entries, visibleEntries: entries, onToggleFilter,
  } }))
  await settle()
  const button = document.querySelector<HTMLButtonElement>('[aria-label="Filter Type"]')!
  button.focus()
  button.click()
  await settle()

  const popup = document.querySelector<HTMLElement>('[role="dialog"]')!
  expect(popup.getAttribute('aria-label')).toBe('Filter by type')
  const boxes = Array.from(popup.querySelectorAll<HTMLInputElement>('input'))
  expect(boxes).toHaveLength(2)
  expect(document.activeElement).toBe(boxes[0])
  expect(get(anyModalOpen)).toBe(true)
  await press('ArrowDown')
  expect(document.activeElement).toBe(boxes[1])
  await press('Tab')
  expect(document.activeElement).toBe(boxes[0])
  await press('Tab', { shiftKey: true })
  boxes[1].click()
  expect(onToggleFilter).toHaveBeenCalledWith('type', 'type:txt', true)

  await press('Escape')
  expect(document.querySelector('[role="dialog"]')).toBeNull()
  expect(document.activeElement).toBe(button)
  expect(get(anyModalOpen)).toBe(false)
})

it('takes the focus while the choices load and hands it to the first one', async () => {
  const popup = createClassComponent({ component: ColumnFilterMenu, target: document.body,
    props: { open: true, loading: true, options: [], anchor: new DOMRect(10, 10, 20, 20) } })
  await settle()
  expect(document.activeElement).toBe(document.querySelector('.filter-card'))
  popup.$set({ loading: false, options: [{ id: 'a', label: 'A' }, { id: 'b', label: 'B' }] })
  await settle()
  expect(document.activeElement).toBe(document.querySelector('.filter-card input'))
  popup.$destroy()
})

it('stays inside a small window', async () => {
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(200)
  vi.stubGlobal('innerWidth', 300)
  vi.stubGlobal('innerHeight', 300)
  components.push(mount(ColumnFilterMenu, { target: document.body,
    props: { open: true, options: [{ id: 'a', label: 'A' }], anchor: new DOMRect(250, 100, 20, 20) } }))
  await settle()
  const card = document.querySelector<HTMLElement>('.filter-card')!
  expect(parseFloat(card.style.left)).toBe(92)
  expect(parseFloat(card.style.top) + parseFloat(card.style.maxHeight)).toBeLessThanOrEqual(292)
  vi.unstubAllGlobals()
})

import { mount, tick, unmount, type ComponentProps } from 'svelte'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import FileGrid from './FileGrid.svelte'

vi.mock('@/shared/lib/tauri', () => ({ invoke: vi.fn(async () => undefined), convertFileSrc: (path: string) => path }))

const components: ReturnType<typeof mount>[] = []
beforeEach(() => {
  vi.stubGlobal('IntersectionObserver', class { observe() {} unobserve() {} disconnect() {} })
})
afterEach(async () => {
  for (const component of components.splice(0)) await unmount(component)
  vi.unstubAllGlobals()
  document.body.innerHTML = ''
})

const entries = ['Client A', 'Client B'].map(folder => ({
  name: 'invoice.pdf', path: `/docs/${folder}/invoice.pdf`, kind: 'file' as const, ext: 'pdf', iconId: 16,
}))

const open = async (props: Partial<ComponentProps<FileGrid>> = {}) => {
  components.push(mount(FileGrid, { target: document.body,
    props: { entries, visibleEntries: entries, thumbnailsEnabled: false, totalHeight: 100, ...props } }))
  await tick()
  return Array.from(document.querySelectorAll<HTMLElement>('.card'))
}

it('exposes which cards are selected and shows names with their extension', async () => {
  const cards = await open({ selected: new Set([entries[1].path]) })
  expect(cards.map(card => card.getAttribute('aria-pressed'))).toEqual(['false', 'true'])
  expect(cards[0].querySelector('.name')!.textContent).toBe('invoice.pdf')
  expect(document.querySelector('.folder')).toBeNull()
})

it('shows which folder each search result is in', async () => {
  const cards = await open({ searchMode: true, currentPath: '/docs', filterValue: 'invoice' })
  expect(cards.map(card => card.querySelector('.folder')!.textContent)).toEqual(['Client A', 'Client B'])
})

it('explains an empty grid, but not while it is still loading', async () => {
  await open({ entries: [], visibleEntries: [], emptyMessage: 'Only hidden items here.' })
  expect(document.body.textContent).toContain('Only hidden items here.')
  document.body.innerHTML = ''
  await open({ entries: [], visibleEntries: [], loading: true })
  expect(document.body.textContent).not.toContain('No items here.')
})

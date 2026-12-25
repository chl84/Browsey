import { mount, tick, unmount } from 'svelte'
import { afterEach, expect, it, vi } from 'vitest'
import Topbar from './Topbar.svelte'

vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({}) }))
vi.mock('@/shared/lib/tauri', () => ({ invoke: vi.fn(async () => ({ minimize: false, maximize: false })), convertFileSrc: vi.fn() }))

const components: ReturnType<typeof mount>[] = []
afterEach(async () => {
  for (const component of components.splice(0)) await unmount(component)
  document.body.innerHTML = ''
})

const crumbs = async (pathInput: string) => {
  components.push(mount(Topbar, { target: document.body, props: { pathInput } }))
  await tick()
  return Array.from(document.querySelectorAll<HTMLElement>('.crumb'), crumb => [crumb.textContent!.trim(), crumb.dataset.dropPath])
}

it('treats a backslash in a Linux folder name as part of the name', async () => {
  expect(await crumbs('/home/u/a\\b/c')).toEqual([
    ['Root', '/'], ['home', '/home'], ['u', '/home/u'], ['a\\b', '/home/u/a\\b'], ['c', '/home/u/a\\b/c'],
  ])
})

it('separates Windows folders by backslash', async () => {
  expect(await crumbs('C:\\Users\\u')).toEqual([['C:', 'C:\\'], ['Users', 'C:\\Users'], ['u', 'C:\\Users\\u']])
})

it('marks hidden characters in a folder name but goes to the real folder', async () => {
  expect((await crumbs('/home/a\u202Eb')).at(-1)).toEqual(['a‹U+202E›b', '/home/a\u202Eb'])
})

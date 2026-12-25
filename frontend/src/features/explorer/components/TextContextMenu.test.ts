import { mount, tick, unmount } from 'svelte'
import { afterEach, expect, it, vi } from 'vitest'
import TextContextMenu from './TextContextMenu.svelte'

const components: ReturnType<typeof mount>[] = []
afterEach(async () => {
  for (const component of components.splice(0)) await unmount(component)
  vi.unstubAllGlobals()
  document.body.innerHTML = ''
})

const cut = async (clipboard: { api?: () => Promise<void>; command: boolean }) => {
  vi.stubGlobal('navigator', { ...navigator, clipboard: clipboard.api ? { writeText: clipboard.api } : undefined })
  document.execCommand = vi.fn(() => clipboard.command)
  const field = document.createElement('input')
  document.body.append(field)
  field.value = 'keep cut keep'
  field.setSelectionRange(5, 9)
  const onClose = vi.fn()
  components.push(mount(TextContextMenu, { target: document.body, props: { open: true, target: field, onClose } }))
  await tick()
  document.querySelector<HTMLButtonElement>('[data-action-id="cut"]')!.click()
  await vi.waitFor(() => expect(onClose).toHaveBeenCalled())
  return field
}

it.each([
  ['the clipboard API', { api: async () => {}, command: false }],
  ['the copy command', { api: async () => { throw new Error('blocked') }, command: true }],
  ['the copy command without the API', { command: true }],
])('removes the text once %s has it', async (_, clipboard) => {
  expect((await cut(clipboard)).value).toBe('keep keep')
})

it('keeps the text when no clipboard took it', async () => {
  const field = await cut({ api: async () => { throw new Error('blocked') }, command: false })
  expect(field.value).toBe('keep cut keep')
  expect([field.selectionStart, field.selectionEnd]).toEqual([5, 9])
})

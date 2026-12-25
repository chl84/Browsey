import { mount, tick, unmount } from 'svelte'
import { afterEach, expect, it } from 'vitest'
import ConflictModal from './ConflictModal.svelte'

const components: ReturnType<typeof mount>[] = []
afterEach(async () => {
  for (const component of components.splice(0)) await unmount(component)
  document.body.innerHTML = ''
})

const open = async (conflicts: { src: string; target: string; is_dir: boolean }[]) => {
  components.push(mount(ConflictModal, { target: document.body, props: { open: true, conflicts } }))
  await tick()
  return document.querySelector('[role="dialog"]')!.textContent!
}

it('says that overwriting merges folders and replaces the files inside them', async () => {
  const text = await open([
    { src: '/a/Photos', target: '/b/Photos', is_dir: true },
    { src: '/a/x.txt', target: '/b/x.txt', is_dir: false },
  ])
  expect(text).toContain('2 items are already present')
  expect(text).toContain('Overwrite merges folders and replaces files with the same name inside them')
  expect(text).toContain('/b/Photos (folder)')
  expect(text).not.toContain('/b/x.txt (folder)')
})

it('does not speak of folders when only files are in the way, and marks hidden characters', async () => {
  const text = await open([{ src: '/a/photo\u202Egpj.jar', target: '/b/photo\u202Egpj.jar', is_dir: false }])
  expect(text).toContain('1 item is already present')
  expect(text).not.toContain('merges folders')
  expect(text).not.toContain('\u202E')
  expect(text).toContain('‹U+202E›')
})

import { mount, tick, unmount } from 'svelte'
import { afterEach, expect, it } from 'vitest'
import ConflictModal from '@/shared/ui/ConflictModal.svelte'

let component: ReturnType<typeof mount> | null = null
afterEach(async () => {
  if (component) await unmount(component)
  component = null
  document.body.innerHTML = ''
})

const show = async (repeated: number, existing = 1) => {
  const item = (src: string, extra = {}) => ({ src, target: `/dest/${src}`, is_dir: false, ...extra })
  component = mount(ConflictModal, { target: document.body, props: { open: true, conflicts: [
    ...Array.from({ length: existing }, (_, i) => item(`existing-${i}`)),
    ...Array.from({ length: repeated }, (_, i) => item(`repeated-${i}`, { repeated: true })),
  ] } })
  await tick()
  return document.querySelector('[role="dialog"]')!.textContent!
}

it('counts equal names inside the paste apart from names in the destination', async () => {
  const text = await show(1, 2)
  expect(text).toContain('2 items are already present in the destination.')
  expect(text).toContain('1 item has the same name as another item you are pasting.')
  expect(text).toContain('Auto-rename and Overwrite keep them all.')
  expect(document.querySelectorAll('.conflicts .row')).toHaveLength(3)
})

it('does not mention equal names when there are none', async () => {
  const text = await show(0)
  expect(text).toContain('1 item is already present in the destination.')
  expect(text).not.toContain('same name')
})

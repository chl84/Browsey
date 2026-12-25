import { mount, tick, unmount } from 'svelte'
import { afterEach, expect, it, vi } from 'vitest'
import DeleteConfirmModal from '../components/DeleteConfirmModal.svelte'

const components: ReturnType<typeof mount>[] = []
afterEach(async () => {
  for (const component of components.splice(0)) await unmount(component)
  document.body.innerHTML = ''
})

it('says why there is no undo, and starts on Cancel', async () => {
  const onConfirm = vi.fn()
  const onCancel = vi.fn()
  components.push(mount(DeleteConfirmModal, { target: document.body, props: {
    open: true, mode: 'without-undo', reason: 'Not enough space to keep “video.mkv” for undo.',
    targetLabel: '/media/disk/video.mkv', onConfirm, onCancel,
  } }))
  await tick()
  const text = document.querySelector('[role="dialog"]')!.textContent!
  expect(text).toContain('Delete without undo?')
  expect(text).toContain('Not enough space to keep “video.mkv” for undo.')
  expect(text).toContain('Nothing has been deleted yet')
  expect(text).toContain('cannot be brought back')
  expect(text).toContain('/media/disk/video.mkv')
  expect(document.activeElement?.textContent).toBe('Cancel')
  ;(document.activeElement as HTMLButtonElement).click()
  expect(onCancel).toHaveBeenCalledOnce()
  expect(onConfirm).not.toHaveBeenCalled()
})

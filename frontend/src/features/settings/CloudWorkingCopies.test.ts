import { mount, tick, unmount } from 'svelte'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import type { CloudWorkingCopyDetails } from '@/features/network'
import CloudWorkingCopies from './CloudWorkingCopies.svelte'

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }))
vi.mock('@/shared/lib/tauri', () => ({ invoke, convertFileSrc: vi.fn() }))
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }))

const copy = (id: string, patch: Partial<CloudWorkingCopyDetails> = {}): CloudWorkingCopyDetails => ({
  id, sourcePath: `rclone://work/${id}.txt`, localPath: `/private/${id}/files/${id}.txt`, originalSize: 8,
  originalModified: null, originalHash: 'hash', createdAt: 1, dirty: false, uploadedPath: null,
  saveStatus: 'saved', storageBytes: 8, cleanupBlockedReason: null, ...patch,
})

let copies: CloudWorkingCopyDetails[] = []
let refusal: unknown = null
const components: ReturnType<typeof mount>[] = []

beforeEach(() => {
  refusal = null
  invoke.mockReset().mockImplementation(async (command: string, args: { id: string }) => {
    if (command === 'cloud_working_copy_overview') return { copies, storageBytes: 0, incomplete: false, retainedEntries: 0 }
    if (command === 'discard_cloud_working_copy') {
      if (refusal) throw refusal
      copies = copies.filter(row => row.id !== args.id)
    }
    return undefined
  })
})
afterEach(async () => {
  for (const component of components.splice(0)) await unmount(component)
  document.body.innerHTML = ''
})

const settle = async () => { for (let i = 0; i < 8; i++) await tick() }
const open = async (rows: CloudWorkingCopyDetails[]) => {
  copies = rows
  components.push(mount(CloudWorkingCopies, { target: document.body }))
  document.querySelector<HTMLButtonElement>('button')!.click()
  await settle()
}
const option = async (label: string) => {
  document.querySelector<HTMLButtonElement>('.copy-actions .combo-btn')!.click()
  await settle()
  return Array.from(document.querySelectorAll<HTMLElement>('[role="option"]')).find(item => item.textContent!.trim() === label)!
}
const choose = async (label: string) => {
  ;(await option(label)).dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true }))
  await settle()
}
const button = (label: string) => Array.from(document.querySelectorAll('button')).filter(item => item.textContent!.trim() === label).at(-1)!
const discards = () => invoke.mock.calls.filter(([command]) => command === 'discard_cloud_working_copy')

it('moves a copy with a conflict to the trash after a confirmation that starts on Cancel', async () => {
  await open([copy('report', { dirty: true, saveStatus: 'conflict' })])
  await choose('Discard local copy…')
  expect(document.body.textContent).toContain('Edits that were not saved to the cloud are not uploaded')
  expect(document.activeElement).toBe(button('Cancel'))
  button('Cancel').click()
  await settle()
  expect(discards()).toHaveLength(0)

  await choose('Discard local copy…')
  button('Discard local copy').click()
  await settle()
  expect(discards()).toEqual([['discard_cloud_working_copy', { id: 'report' }]])
  expect(document.body.textContent).toContain('Local copy moved to the trash. The cloud file was kept.')
  expect(document.querySelectorAll('.copies section')).toHaveLength(0)
})

it('keeps the copy and says why when the discard is refused', async () => {
  refusal = { code: 'conflict', message: 'Wait for the running upload to finish' }
  await open([copy('report', { dirty: true, saveStatus: 'pending' })])
  await choose('Discard local copy…')
  button('Discard local copy').click()
  await settle()
  expect(document.querySelector('[role="alert"]')!.textContent).toBe('Wait for the running upload to finish')
  expect(document.querySelectorAll('.copies section')).toHaveLength(1)
})

it.each([
  ['an upload runs', { dirty: true, saveStatus: 'uploading' }, true],
  ['the copy can simply be removed', {}, true],
  ['saving failed', { dirty: true, saveStatus: 'error' }, false],
  ['extra files hold back the removal', { cleanupBlockedReason: 'Additional files' }, false],
] as const)('offers to discard only when that makes sense: %s', async (_, patch, disabled) => {
  await open([copy('report', patch)])
  expect((await option('Discard local copy…')).getAttribute('aria-disabled') === 'true').toBe(disabled)
})

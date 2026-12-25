import { mount, tick, unmount } from 'svelte'
import { afterEach, expect, it, vi } from 'vitest'
import PropertiesModal from './PropertiesModal.svelte'
import type { PermissionsState } from '../modals/propertiesModal'

const components: ReturnType<typeof mount>[] = []
const permissions: PermissionsState = {
  restriction: 'write_protection', accessSupported: true, ownershipSupported: false,
  ownerName: 'user', groupName: 'user',
  owner: { read: true, write: true, exec: true },
  group: { read: true, write: false, exec: true },
  other: { read: true, write: false, exec: true },
}

afterEach(async () => {
  for (const component of components.splice(0)) await unmount(component)
  document.body.innerHTML = ''
})

const openPermissions = async (value: PermissionsState, onToggleAccess = vi.fn()) => {
  components.push(mount(PropertiesModal, {
    target: document.body,
    props: { open: true, entry: { path: '/media/USB/file.pdf', name: 'file.pdf', kind: 'file', iconId: 0 }, permissions: value, onToggleAccess },
  }))
  await tick()
  const tab = Array.from(document.querySelectorAll<HTMLButtonElement>('.tabs button')).find(button => button.textContent === 'Permissions')!
  tab.click()
  await tick()
  return onToggleAccess
}

it('disables unsupported FAT read/execute and per-group writes while preserving file write protection', async () => {
  const toggle = await openPermissions(permissions)
  const boxes = Array.from(document.querySelectorAll<HTMLInputElement>('input[type="checkbox"]'))
  expect(boxes).toHaveLength(9)
  expect(boxes.filter(box => !box.disabled).map(box => box.getAttribute('aria-label'))).toEqual(['Owner write permission'])
  expect(document.querySelector('.permission-hint')?.textContent).toBe('Only write protection is supported; it applies to everyone.')
  const write = boxes.find(box => !box.disabled)!
  write.click()
  expect(toggle).toHaveBeenCalledWith('owner', 'write', false)
})

it('disables all edits for FAT directories and masks that cannot represent write protection', async () => {
  await openPermissions({ ...permissions, restriction: 'mount_managed' })
  expect(Array.from(document.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')).every(box => box.disabled)).toBe(true)
  expect(document.querySelector('.permission-hint')?.textContent).toBe('Permissions are controlled by mount options.')
})

it('retains all permission controls on ordinary Unix filesystems', async () => {
  await openPermissions({ ...permissions, restriction: null, ownershipSupported: true })
  expect(document.querySelectorAll('input[type="checkbox"]:not(:disabled)')).toHaveLength(9)
  expect(document.querySelector('.permission-hint')).toBeNull()
})

it.each([
  ['read_only', 'This filesystem is mounted read-only.'],
  ['network_managed', 'Permissions are managed by the server.'],
] as const)('disables permission and ownership edits with a short %s explanation', async (restriction, explanation) => {
  await openPermissions({ ...permissions, restriction })
  expect(document.querySelectorAll('input[type="checkbox"]:not(:disabled)')).toHaveLength(0)
  expect(document.querySelector('.permission-hint')?.textContent).toBe(explanation)
  Array.from(document.querySelectorAll<HTMLButtonElement>('.tabs button')).find(button => button.textContent === 'Ownership')!.click()
  await tick()
  expect(document.querySelector('.ownership-hint')?.textContent).toBe(explanation)
  expect(document.querySelectorAll('[role="combobox"]')).toHaveLength(0)
})

it('shows the volume mount point without a Copy drive path button', async () => {
  components.push(mount(PropertiesModal, {
    target: document.body,
    props: { open: true, partition: { label: '/', path: '/', fs: 'btrfs', removable: false }, entry: { name: '/', path: '/', kind: 'dir', iconId: 0 } },
  }))
  await tick()
  const mountRow = Array.from(document.querySelectorAll('.row')).find(row => row.querySelector('.label')?.textContent === 'Mount point')!
  expect(mountRow.querySelector('.value')?.textContent).toBe('/')
  expect(mountRow.querySelector('button')).toBeNull()
  expect(document.body.textContent).not.toContain('Copy drive path')
})

it('shows a file as hidden only for as long as hiding it is under way or done', async () => {
  let finish!: () => void
  const onToggleHidden = vi.fn(() => new Promise<void>(resolve => { finish = resolve }))
  components.push(mount(PropertiesModal, { target: document.body,
    props: { open: true, entry: { path: '/read-only/file.pdf', name: 'file.pdf', kind: 'file', iconId: 0 }, hidden: false, onToggleHidden } }))
  await tick()
  const box = document.querySelector<HTMLInputElement>('input[aria-label="Hidden attribute"]')!
  box.click()
  await tick()
  expect(onToggleHidden).toHaveBeenCalledExactlyOnceWith(true)
  expect([box.checked, box.disabled]).toEqual([true, true])
  finish()
  await vi.waitFor(() => expect(box.disabled).toBe(false))
  // The command failed: nothing changed the state of the item, so the box shows it is not hidden.
  expect(box.checked).toBe(false)
})

it('names the owner and group choices', async () => {
  await openPermissions({ ...permissions, restriction: null, ownershipSupported: true })
  Array.from(document.querySelectorAll<HTMLButtonElement>('.tabs button')).find(button => button.textContent === 'Ownership')!.click()
  await tick()
  const names = Array.from(document.querySelectorAll('.combo-btn'), button => button.getAttribute('aria-labelledby')!.split(' ')
    .map(id => document.getElementById(id)!.textContent!.trim()).join(' '))
  expect(names).toEqual(['User user', 'Group user'])
})

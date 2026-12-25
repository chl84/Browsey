import { mount, tick, unmount, type ComponentProps } from 'svelte'
import { afterEach, expect, it, vi } from 'vitest'
import { DEFAULT_SHORTCUTS } from '@/features/shortcuts'
import SettingsModal from './SettingsModal.svelte'

vi.mock('@/shared/lib/tauri', () => ({ invoke: vi.fn(), convertFileSrc: vi.fn() }))

const components: ReturnType<typeof mount>[] = []
afterEach(async () => {
  for (const component of components.splice(0)) await unmount(component)
  document.body.innerHTML = ''
})

it('keeps Settings open on the first Escape from a dropdown, then closes on the second', async () => {
  const onClose = vi.fn()
  const onChangeDensity = vi.fn()
  const component = mount(SettingsModal, {
    target: document.body,
    props: { open: true, initialFilter: 'Density', onClose, onChangeDensity },
  })
  try {
    await tick()
    const button = document.querySelector<HTMLButtonElement>('.combo-btn')!
    button.focus()
    button.click()
    await tick()
    button.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    await tick()
    expect(onClose).not.toHaveBeenCalled()
    expect(button.getAttribute('aria-expanded')).toBe('false')
    expect(document.activeElement).toBe(button)
    expect(onChangeDensity).not.toHaveBeenCalled()
    button.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    await tick()
    expect(onClose).toHaveBeenCalledOnce()
  } finally {
    await unmount(component)
    document.body.innerHTML = ''
  }
})

it.each(['start directory', 'default archive name', 'zip level', 'ffmpeg path', 'cache size', 'double-click speed', 'scrollbar width'])(
  'names the %s field for assistive technology', async initialFilter => {
    const component = mount(SettingsModal, { target: document.body, props: { open: true, initialFilter, onClose: vi.fn() } })
    await tick()
    const field = document.querySelector<HTMLInputElement>('.settings-table .form-control input')!
    const named = field.hasAttribute('aria-label') || field.hasAttribute('aria-labelledby') || Boolean(field.labels?.length)
    await unmount(component)
    document.body.innerHTML = ''
    expect(named).toBe(true)
  })

it('keeps a typed Rclone path when Settings closes right after the field loses focus', async () => {
  const onChangeRclonePath = vi.fn(async () => {})
  const component = mount(SettingsModal, { target: document.body,
    props: { open: true, initialFilter: 'Rclone path', cloudEnabledValue: true, onClose: vi.fn(), onChangeRclonePath } })
  await tick()
  const input = document.querySelector<HTMLInputElement>('input[placeholder="auto-detect if empty"]')!
  input.focus()
  input.value = '/opt/rclone/rclone'
  input.dispatchEvent(new Event('input', { bubbles: true }))
  await tick()
  input.blur()
  await unmount(component)
  document.body.innerHTML = ''
  await new Promise(resolve => setTimeout(resolve, 250))
  expect(onChangeRclonePath).toHaveBeenCalledWith('/opt/rclone/rclone')
})

const openSettings = async (props: Partial<ComponentProps<SettingsModal>> = {}) => {
  components.push(mount(SettingsModal, { target: document.body, props: { open: true, onClose: vi.fn(), ...props } }))
  await tick(); await tick()
}

it.each([
  ['style', 'Style Dark'],
  ['density', 'Density Cozy'],
  ['default sort field', 'Default sort field Name'],
  ['log level', 'Log level Warn'],
])('reads the label and value of the %s choice', async (initialFilter, name) => {
  await openSettings({ initialFilter })
  const choice = document.querySelector('.settings-table [role="combobox"]')!
  expect(choice.getAttribute('aria-labelledby')!.split(' ')
    .map(id => document.getElementById(id)!.textContent!.trim()).join(' ')).toBe(name)
})

it('names a shortcut by its command, says how to cancel, and stops listening when it loses the focus', async () => {
  const onChangeShortcut = vi.fn()
  await openSettings({ initialFilter: 'rename', shortcuts: DEFAULT_SHORTCUTS, onChangeShortcut })
  const button = document.querySelector<HTMLButtonElement>('.shortcut-key')!
  const name = () => button.getAttribute('aria-labelledby')!.split(' ')
    .map(id => document.getElementById(id)!.textContent!.trim()).join(' ')
  expect(name()).toBe('Rename Ctrl+R')
  button.focus()
  button.click()
  await tick()
  expect(name()).toBe('Rename Press keys (Esc cancels)')
  document.querySelector<HTMLInputElement>('.settings-filter')!.focus()
  await tick()
  expect(name()).toBe('Rename Ctrl+R')
  window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Backspace', cancelable: true }))
  expect(onChangeShortcut).not.toHaveBeenCalled()
})

it('saves a typed Rclone path before cloud folders are turned off', async () => {
  const calls: unknown[] = []
  await openSettings({
    initialFilter: 'rclone', cloudEnabledValue: true,
    onChangeRclonePath: async (value) => { calls.push(value) },
    onToggleCloudEnabled: async (value) => { calls.push(value) },
  })
  const input = document.querySelector<HTMLInputElement>('#settings-rclone-path')!
  input.focus()
  input.value = '/opt/rclone'
  input.dispatchEvent(new Event('input', { bubbles: true }))
  await tick()
  input.blur()
  document.querySelector<HTMLInputElement>('.settings-table input[type="checkbox"]')!.click()
  await vi.waitFor(() => expect(calls).toEqual(['/opt/rclone', false]))
})

it('asks before restoring defaults, starting on Cancel because it cannot be undone', async () => {
  const onRestoreDefaults = vi.fn()
  await openSettings({ onRestoreDefaults })
  document.querySelector<HTMLButtonElement>('.restore-btn')!.click()
  await tick(); await tick()
  expect(document.activeElement?.textContent?.trim()).toBe('Cancel')
  expect(onRestoreDefaults).not.toHaveBeenCalled()
})

import { flushSync, mount, tick, unmount } from 'svelte'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import CloseWindowDialog from './CloseWindowDialog.svelte'

const mocks = vi.hoisted(() => ({
  confirmClose: vi.fn<() => Promise<void>>(),
  closeBlocked: null as ((event: { payload: unknown }) => void) | null,
  unlisten: vi.fn(),
}))
vi.mock('../services/windowControls.service', () => ({ confirmClose: mocks.confirmClose }))
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, run: (event: { payload: unknown }) => void) => {
    if (name === 'close-blocked') mocks.closeBlocked = run
    return mocks.unlisten
  }),
}))

let component: ReturnType<typeof mount> & { ask: (running: string[]) => void }
const onCancelWork = vi.fn()
const dialog = () => document.querySelector('[role="dialog"]')
const button = (text: string) => Array.from(document.querySelectorAll('button')).find(b => b.textContent?.trim() === text)!

beforeEach(async () => {
  vi.clearAllMocks()
  mocks.confirmClose.mockReset().mockResolvedValue()
  component = mount(CloseWindowDialog, { target: document.body, props: { onCancelWork } }) as typeof component
  await tick()
})
afterEach(async () => {
  await unmount(component)
  document.body.innerHTML = ''
})

it('names the running work and keeps working by default', async () => {
  component.ask(['Copying files', 'Copying files', 'Deleting files'])
  await tick()
  expect(dialog()!.textContent).toContain('Still running: Copying files, Deleting files.')
  await vi.waitFor(() => expect(document.activeElement).toBe(button('Keep working')))
  button('Keep working').click()
  await tick()
  expect(dialog()).toBeNull()
  expect(onCancelWork).not.toHaveBeenCalled()
  expect(mocks.confirmClose).not.toHaveBeenCalled()
})

it('opens the same dialog when the backend held back a close request', async () => {
  mocks.closeBlocked!({ payload: { operations: ['Extracting archive'] } })
  await tick()
  expect(dialog()!.textContent).toContain('Still running: Extracting archive.')
  button('Cancel work and close').click()
  await vi.waitFor(() => expect(mocks.confirmClose).toHaveBeenCalledOnce())
  expect(onCancelWork).toHaveBeenCalledOnce()
})

it('stays open with the reason when closing fails, and does not start over while it waits', async () => {
  let fail!: (reason: unknown) => void
  mocks.confirmClose.mockImplementationOnce(() => new Promise((_, reject) => { fail = reject }))
  component.ask(['Moving files'])
  await tick()
  button('Cancel work and close').click()
  await tick()
  // A second request, such as Alt+F4, arrives while the work is being cancelled.
  mocks.closeBlocked!({ payload: { operations: ['Moving files'] } })
  flushSync()
  expect(button('Keep working').disabled).toBe(true)
  fail({ code: 'close_failed', message: 'The window did not close' })
  await vi.waitFor(() => expect(dialog()!.textContent).toContain('Could not close: The window did not close'))
  expect(button('Keep working').disabled).toBe(false)
  expect(mocks.confirmClose).toHaveBeenCalledOnce()
})

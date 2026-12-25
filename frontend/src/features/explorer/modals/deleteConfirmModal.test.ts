import { get } from 'svelte/store'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { createDeleteConfirmModal } from './deleteConfirmModal'
import type { Entry } from '../model/types'

const { deleteEntries, moveToTrashMany, purgeTrashItems } = vi.hoisted(() => ({
  deleteEntries: vi.fn(), moveToTrashMany: vi.fn(), purgeTrashItems: vi.fn(),
}))
vi.mock('../services/trash.service', async () => ({
  ...await vi.importActual<typeof import('../services/trash.service')>('../services/trash.service'),
  deleteEntries, moveToTrashMany, purgeTrashItems,
}))
const entry: Entry = { name: 'large.bin', path: '/mnt/share/large.bin', kind: 'file', iconId: 0, network: true }
const setup = () => {
  const activityApi = { start: vi.fn(), cleanup: vi.fn(), clearNow: vi.fn(), hasHideTimer: () => false, requestCancel: vi.fn() }
  const deps = { activityApi, reloadCurrent: vi.fn(), showToast: vi.fn() }
  return { ...deps, modal: createDeleteConfirmModal(deps) }
}
describe('network deletion confirmation', () => {
  beforeEach(() => vi.resetAllMocks())

  it('labels network deletion and mutates nothing until confirmed', () => {
    const { modal } = setup()
    modal.open([entry])
    expect(get(modal.state).mode).toBe('network')
    expect(deleteEntries).not.toHaveBeenCalled()
    modal.close()
    expect(deleteEntries).not.toHaveBeenCalled()
    expect(moveToTrashMany).not.toHaveBeenCalled()
  })

  it('approves permanent network deletion only from the open dialog', async () => {
    const { modal, activityApi } = setup()
    modal.open([entry])
    await modal.confirm()
    expect(deleteEntries).toHaveBeenCalledWith([entry.path], expect.stringMatching(/^delete-progress-/),
      expect.objectContaining({ networkConfirmed: true, withoutUndo: false }))
    expect(moveToTrashMany).not.toHaveBeenCalled()
    const [_, progressEvent, cancel] = activityApi.start.mock.calls[0]
    cancel()
    expect(activityApi.requestCancel).toHaveBeenCalledWith(progressEvent)
    await modal.confirm()
    expect(deleteEntries).toHaveBeenCalledTimes(1)
  })

  it('retains trash for supported targets when unsupported network trash is approved', async () => {
    const { modal } = setup()
    modal.open([entry], 'network-trash')
    await modal.confirm()
    expect(moveToTrashMany).toHaveBeenCalledWith([entry.path], expect.any(String), expect.objectContaining({ networkConfirmed: true }))
    expect(deleteEntries).not.toHaveBeenCalled()
  })

  it('reports partial failures without retrying the batch', async () => {
    deleteEntries.mockRejectedValueOnce(new Error('1 of 2 items completed; cannot be rolled back'))
    const { modal, showToast } = setup()
    modal.open([entry])
    await modal.confirm()
    expect(showToast).toHaveBeenCalledWith(expect.stringContaining('1 of 2 items completed'))
    expect(deleteEntries).toHaveBeenCalledTimes(1)
    expect(get(modal.state).open).toBe(false)
  })

  it.each(['default', 'trash'] as const)('does not misreport completed %s deletion as failed when listing refresh rejects', async mode => {
    const { modal, reloadCurrent, showToast } = setup()
    reloadCurrent.mockRejectedValueOnce(new Error('Listing unavailable'))
    modal.open([{ ...entry, path: '/owned/report.txt', network: false }], mode)
    await modal.confirm()
    expect(showToast).toHaveBeenCalledExactlyOnceWith('Delete completed, but refresh failed. Press F5 to refresh.')
    expect(mode === 'trash' ? purgeTrashItems : deleteEntries).toHaveBeenCalledOnce()
    expect(get(modal.state).open).toBe(false)
  })
})

describe('permanent deletion without undo', () => {
  const local: Entry = { ...entry, path: '/media/disk/large.bin', network: false }
  const refusal = { code: 'undo_confirmation_required', message: 'Not enough space to keep “large.bin” for undo' }
  beforeEach(() => vi.resetAllMocks())

  it('asks once more with the reason and deletes directly only after that', async () => {
    deleteEntries.mockRejectedValueOnce(refusal)
    const { modal, showToast, reloadCurrent } = setup()
    modal.open([local])
    await modal.confirm()
    expect(get(modal.state)).toEqual({ open: true, targets: [local], mode: 'without-undo', reason: refusal.message })
    expect(showToast).not.toHaveBeenCalled()
    expect(reloadCurrent).not.toHaveBeenCalled()

    await modal.confirm()
    expect(deleteEntries.mock.calls.map(([, , options]) => options.withoutUndo)).toEqual([false, true])
    expect(get(modal.state)).toEqual({ open: false, targets: [], mode: 'default' })
    expect(reloadCurrent).toHaveBeenCalledOnce()
  })

  it('deletes nothing when the second question is answered with Cancel', async () => {
    deleteEntries.mockRejectedValueOnce(refusal)
    const { modal } = setup()
    modal.open([local])
    await modal.confirm()
    modal.close()
    await modal.confirm()
    expect(deleteEntries).toHaveBeenCalledOnce()
  })

  it('opens the second question after the progress of the first attempt is released', async () => {
    deleteEntries.mockRejectedValueOnce(refusal)
    const { modal, activityApi } = setup()
    let release!: () => void
    activityApi.cleanup.mockReturnValueOnce(new Promise<void>(resolve => { release = resolve }))
    modal.open([local])
    const pending = modal.confirm()
    await vi.waitFor(() => expect(activityApi.cleanup).toHaveBeenCalledOnce())
    expect(get(modal.state).open).toBe(false)
    expect(modal.isDeleting()).toBe(true)
    release()
    await pending
    expect(modal.isDeleting()).toBe(false)
    expect(get(modal.state).mode).toBe('without-undo')
  })

  it('never asks a third time, and refreshes what a stopped direct deletion left', async () => {
    deleteEntries.mockRejectedValue(refusal)
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {})
    const { modal, showToast, reloadCurrent } = setup()
    modal.open([local])
    await modal.confirm()
    await modal.confirm()
    expect(get(modal.state).open).toBe(false)
    expect(showToast).toHaveBeenCalledExactlyOnceWith(`Delete failed: ${refusal.message}`)
    expect(reloadCurrent).toHaveBeenCalledOnce()
    consoleError.mockRestore()
  })

  it('passes Cancel on to the running deletion and reports it as such', async () => {
    const { modal, activityApi, showToast } = setup()
    const message = 'Delete cancelled after 1 of 6 items.'
    deleteEntries.mockImplementationOnce(async (_paths: string[], _event: string, options: { isCancelled: () => boolean }) => {
      expect(options.isCancelled()).toBe(false)
      activityApi.start.mock.calls[0][2]()
      expect(options.isCancelled()).toBe(true)
      throw { code: 'cancelled', message }
    })
    modal.open([local])
    await modal.confirm()
    expect(showToast).toHaveBeenCalledExactlyOnceWith(message)
  })
})

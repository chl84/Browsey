import { get } from 'svelte/store'
import { beforeEach, describe, expect, it, vi } from 'vitest'

const { listenMock, eventHandlers } = vi.hoisted(() => ({
  listenMock: vi.fn(),
  eventHandlers: new Map<string, (event: { payload: unknown }) => void>(),
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: listenMock,
}))

vi.mock('../services/activity.service', () => ({
  cancelTask: vi.fn(async () => {}),
}))

import { createActivity } from './createActivity'
import { cancelTask } from '../services/activity.service'

describe('createActivity', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    eventHandlers.clear()
    listenMock.mockImplementation(async (eventName: string, handler: (event: { payload: unknown }) => void) => {
      eventHandlers.set(eventName, handler)
      return async () => {
        eventHandlers.delete(eventName)
      }
    })
  })

  it('releases a listener that finishes registering after cleanup', async () => {
    let register!: (unlisten: () => void) => void
    listenMock.mockReturnValueOnce(new Promise<() => void>(resolve => { register = resolve }))
    const api = createActivity()
    const starting = api.start('Copying…', 'late-registration')
    await vi.waitFor(() => expect(listenMock).toHaveBeenCalledOnce())
    await api.cleanup()
    api.clearNow()
    const unlisten = vi.fn()
    register(unlisten)
    await starting
    expect(unlisten).toHaveBeenCalledOnce()
    expect(get(api.activity)).toBeNull()
  })

  it('ignores cleanup and feedback belonging to an older activity owner', async () => {
    const api = createActivity()
    await api.start('Old task', 'old-owner')
    await api.start('New task', 'new-owner')
    await api.cleanup(true, 'old-owner')
    api.hideSoon('old-owner')
    api.clearNow('old-owner')
    expect(get(api.activity)).toMatchObject({ label: 'New task' })
    expect(api.hasHideTimer()).toBe(false)
    expect(eventHandlers.has('new-owner')).toBe(true)
    eventHandlers.get('new-owner')?.({ payload: { bytes: 1, total: 2 } })
    expect(get(api.activity)).toMatchObject({ label: 'New task', percent: 50 })
    await api.cleanup()
  })

  it.each([false, true])('can cancel an older task without changing the newer activity (failure=%s)', async failure => {
    const onError = vi.fn()
    const api = createActivity({ onError })
    await api.start('Old task', 'old-cancel-owner', () => {})
    await api.start('New task', 'new-cancel-owner', () => {})
    if (failure) vi.mocked(cancelTask).mockRejectedValueOnce(new Error('Old cancel failed'))
    await api.requestCancel('old-cancel-owner')
    expect(cancelTask).toHaveBeenCalledWith('old-cancel-owner')
    expect(get(api.activity)).toMatchObject({ label: 'New task', cancelling: false })
    expect(eventHandlers.has('new-cancel-owner')).toBe(true)
    expect(onError).not.toHaveBeenCalled()
    await api.cleanup()
  })

  it('retains both active listeners when an older registration arrives last', async () => {
    let register!: (unlisten: () => void) => void
    listenMock.mockReturnValueOnce(new Promise<() => void>(resolve => { register = resolve }))
    const api = createActivity()
    const starting = api.start('Old task', 'old-registration')
    await vi.waitFor(() => expect(listenMock).toHaveBeenCalledOnce())
    await api.start('New task', 'new-registration')
    const unlisten = vi.fn()
    register(unlisten)
    await starting
    expect(unlisten).not.toHaveBeenCalled()
    expect(get(api.activity)).toMatchObject({ label: 'New task' })
    await api.cleanupAll()
    expect(eventHandlers.has('new-registration')).toBe(false)
    expect(unlisten).toHaveBeenCalledOnce()
  })

  it('does not clear a new activity when an old cancellation request fails late', async () => {
    let reject!: (error: Error) => void
    vi.mocked(cancelTask).mockReturnValueOnce(new Promise<void>((_resolve, fail) => { reject = fail }))
    const onError = vi.fn()
    const api = createActivity({ onError })
    await api.start('Old task', 'old-cancel', () => {})
    const cancelling = api.requestCancel('old-cancel')
    await api.start('New task', 'new-task', () => {})
    reject(new Error('Old request failed'))
    await cancelling
    expect(get(api.activity)).toMatchObject({ label: 'New task' })
    expect(onError).not.toHaveBeenCalled()
    expect(eventHandlers.has('new-task')).toBe(true)
    await api.cleanup()
  })

  it('formats byte progress details for active transfers', async () => {
    const activityApi = createActivity()

    await activityApi.start('Copying…', 'copy-progress-1')
    const handler = eventHandlers.get('copy-progress-1')
    expect(handler).toBeTypeOf('function')

    handler?.({ payload: { bytes: 1536, total: 4096, finished: false } })

    expect(get(activityApi.activity)).toEqual({
      label: 'Copying…',
      detail: '1.50 KB / 4.00 KB',
      percent: 38,
      cancel: null,
      cancelling: false,
    })
  })

  it('keeps a staged cloud operation cancellable until the command reply, not a child finish', async () => {
    const activityApi = createActivity()
    const cancel = vi.fn()
    await activityApi.start('Compressing…', 'staged', cancel, { completeOnReply: true })
    const handler = eventHandlers.get('staged')
    handler?.({ payload: { bytes: 8, total: 8, finished: true } })
    expect(get(activityApi.activity)).toMatchObject({ percent: null, cancel })
    expect(activityApi.hasHideTimer()).toBe(false)
    handler?.({ payload: { bytes: 0, total: 0, finished: false, phase: 'Uploading archive…' } })
    expect(get(activityApi.activity)).toMatchObject({ label: 'Uploading archive…', percent: null, cancel })
    await activityApi.requestCancel('staged')
    handler?.({ payload: { bytes: 8, total: 8, finished: true } })
    expect(get(activityApi.activity)).toMatchObject({ label: 'Cancelling…', cancel: null })
    expect(activityApi.hasHideTimer()).toBe(false)
    await activityApi.cleanup()
  })

  it('keeps cancellation pending when a preparing or finishing task is not registered', async () => {
    const onError = vi.fn()
    const activityApi = createActivity({ onError })
    await activityApi.start('Copying…', 'preparing', () => {}, { completeOnReply: true })
    vi.mocked(cancelTask).mockRejectedValueOnce({ code: 'task_not_found', message: 'Task not found' })
    await activityApi.requestCancel('preparing')
    expect(get(activityApi.activity)).toMatchObject({ label: 'Cancelling…', cancelling: true })
    expect(onError).not.toHaveBeenCalled()
    expect(eventHandlers.has('preparing')).toBe(true)
    await activityApi.cleanup()
    expect(eventHandlers.has('preparing')).toBe(false)
  })

  it('keeps asking until the running command can be cancelled, and stops asking when the operation ends', async () => {
    vi.useFakeTimers()
    try {
      const notFound = { code: 'task_not_found', message: 'Task not found' }
      const onError = vi.fn()
      const api = createActivity({ onError })
      await api.start('Deleting…', 'late', () => {})
      vi.mocked(cancelTask).mockRejectedValueOnce(notFound).mockRejectedValueOnce(notFound)
      void api.requestCancel('late')
      await vi.advanceTimersByTimeAsync(1000)
      expect(cancelTask).toHaveBeenCalledTimes(3)
      await api.cleanup(false, 'late')

      vi.mocked(cancelTask).mockReset().mockRejectedValue(notFound)
      await api.start('Deleting…', 'ended', () => {})
      void api.requestCancel('ended')
      await vi.advanceTimersByTimeAsync(150)
      const asked = vi.mocked(cancelTask).mock.calls.length
      expect(asked).toBeGreaterThan(1)
      await api.cleanup(true, 'ended')
      await vi.advanceTimersByTimeAsync(1000)
      expect(cancelTask).toHaveBeenCalledTimes(asked)
      expect(onError).not.toHaveBeenCalled()
    } finally {
      vi.mocked(cancelTask).mockReset().mockResolvedValue(undefined)
      vi.useRealTimers()
    }
  })

  it('hands progress to its owner as well as to the display', async () => {
    const onProgress = vi.fn()
    const api = createActivity()
    await api.start('Moving to trash…', 'owned', undefined, { completeOnReply: true, onProgress })
    const payload = { unit: 'items' as const, items: 2, total: 6 }
    eventHandlers.get('owned')?.({ payload })
    expect(onProgress).toHaveBeenCalledExactlyOnceWith(payload)
    await api.cleanup()
  })

  it('still reports an unexpected cancellation failure and releases its listener', async () => {
    const onError = vi.fn()
    const activityApi = createActivity({ onError })
    await activityApi.start('Copying…', 'broken', () => {})
    vi.mocked(cancelTask).mockRejectedValueOnce({ code: 'registry_failed', message: 'Registry unavailable' })
    await activityApi.requestCancel('broken')
    expect(get(activityApi.activity)).toBe(null)
    expect(onError).toHaveBeenCalledWith('Cancel failed: Registry unavailable')
    expect(eventHandlers.has('broken')).toBe(false)
  })

  it('clears byte details while cancelling', async () => {
    const activityApi = createActivity()

    await activityApi.start('Uploading…', 'upload-progress-1', () => {})
    await activityApi.requestCancel('upload-progress-1')

    const handler = eventHandlers.get('upload-progress-1')
    handler?.({ payload: { bytes: 1024, total: 2048, finished: false } })

    expect(get(activityApi.activity)).toEqual({
      label: 'Cancelling…',
      detail: null,
      percent: 50,
      cancel: null,
      cancelling: true,
    })
  })

  it.each(['delete', 'trash'])('formats %s progress as items, not bytes', async (operation) => {
    const activityApi = createActivity()
    const eventName = `${operation}-progress-1`
    await activityApi.start('Deleting…', eventName)
    const handler = eventHandlers.get(eventName)

    handler?.({ payload: { unit: 'items', items: 1, total: 3, finished: false } })
    expect(get(activityApi.activity)).toMatchObject({
      label: 'Deleting…',
      detail: '1 / 3 items',
      percent: 33,
    })
    await activityApi.cleanup()
  })

  it('keeps item units when finalizing deletion of a single photo', async () => {
    const activityApi = createActivity()
    await activityApi.start('Deleting…', 'delete-progress-1')
    eventHandlers.get('delete-progress-1')?.({
      payload: { unit: 'items', items: 1, total: 1, finished: true },
    })

    expect(get(activityApi.activity)).toMatchObject({
      label: 'Finalizing…',
      detail: '1 / 1 item',
      percent: 100,
      cancel: null,
    })
    expect(activityApi.hasHideTimer()).toBe(true)
    await activityApi.cleanup()
  })

  it('does not format large item counts as kilobytes', async () => {
    const activityApi = createActivity()
    await activityApi.start('Deleting…', 'delete-progress-1')
    eventHandlers.get('delete-progress-1')?.({
      payload: { unit: 'items', items: 1024, total: 2048 },
    })

    expect(get(activityApi.activity)).toMatchObject({ detail: '1024 / 2048 items', percent: 50 })
    await activityApi.cleanup()
  })

  it('keeps empty deletion progress indeterminate without a size label', async () => {
    const activityApi = createActivity()
    await activityApi.start('Deleting…', 'delete-progress-1')
    eventHandlers.get('delete-progress-1')?.({
      payload: { unit: 'items', items: 0, total: 0, finished: true },
    })

    expect(get(activityApi.activity)).toMatchObject({ detail: null, percent: null })
    await activityApi.cleanup()
  })

  it('preserves cancellation handling for item progress', async () => {
    const activityApi = createActivity()
    await activityApi.start('Deleting…', 'delete-progress-1', () => {})
    await activityApi.requestCancel('delete-progress-1')
    eventHandlers.get('delete-progress-1')?.({
      payload: { unit: 'items', items: 1, total: 2, finished: false },
    })

    expect(get(activityApi.activity)).toMatchObject({
      label: 'Cancelling…', detail: null, percent: 50, cancel: null, cancelling: true,
    })
    await activityApi.cleanup()
  })

  it('shows measured bytes with an unknown total without inventing a percentage', async () => {
    const api = createActivity()
    await api.start('Uploading…', 'unknown-size', undefined, { completeOnReply: true })
    api.reportProgress('unknown-size', { bytes: 4096, total: 0 })
    expect(get(api.activity)).toMatchObject({ percent: null, detail: '4.00 KB processed' })
    await api.cleanup()
  })

  it('keeps a staged operation cancellable across measured completion and its next phase', async () => {
    const api = createActivity()
    const cancel = vi.fn()
    await api.start('Downloading…', 'staged', cancel, { completeOnReply: true })
    api.reportProgress('staged', { bytes: 100, total: 100, finished: true })
    expect(api.hasHideTimer()).toBe(false)
    expect(get(api.activity)?.cancel).toBe(cancel)
    api.reportProgress('staged', { bytes: 0, total: 0, phase: 'Uploading archive…' })
    api.reportProgress('staged', { bytes: 40, total: 80 })
    expect(get(api.activity)).toMatchObject({ label: 'Uploading archive…', percent: 50, detail: '40 B / 80 B' })
    await api.cleanup()
  })

  it('ignores late events and local reports from an earlier operation', async () => {
    const api = createActivity()
    await api.start('Old task', 'old')
    const oldHandler = eventHandlers.get('old')
    await api.start('New task', 'new')
    oldHandler?.({ payload: { bytes: 100, total: 100, finished: true } })
    api.reportProgress('old', { unit: 'items', items: 10, total: 10 })
    expect(get(api.activity)).toMatchObject({ label: 'New task', percent: null })
    expect(api.hasHideTimer()).toBe(false)
    await api.cleanup()
  })
  it('restores an older transfer with updated progress and cancellation after a newer task finishes', async () => {
    vi.useFakeTimers()
    try {
      const api = createActivity()
      const cancel = () => void api.requestCancel('copy')
      await api.start('Copying…', 'copy', cancel)
      await api.start('Trashing…', 'trash')
      api.reportProgress('copy', { bytes: 3, total: 4 })
      expect(get(api.activity)?.label).toBe('Trashing…')
      expect(eventHandlers.has('copy')).toBe(true)
      api.hideSoon('trash')
      await api.cleanup(true, 'trash')
      await vi.advanceTimersByTimeAsync(1200)
      expect(get(api.activity)).toMatchObject({ label: 'Copying…', percent: 75, cancel })
      get(api.activity)?.cancel?.()
      await Promise.resolve()
      expect(cancelTask).toHaveBeenCalledWith('copy')
      expect(get(api.activity)?.cancelling).toBe(true)
      await api.cleanupAll()
    } finally { vi.useRealTimers() }
  })

  it('keeps an older completion timer from hiding newer work and releases every listener on destroy', async () => {
    vi.useFakeTimers()
    try {
      const api = createActivity()
      await api.start('Old', 'old')
      api.hideSoon('old')
      await api.cleanup(true, 'old')
      await api.start('New', 'new')
      await vi.advanceTimersByTimeAsync(1200)
      expect(get(api.activity)?.label).toBe('New')
      expect(eventHandlers.has('new')).toBe(true)
      await api.cleanupAll()
      expect(eventHandlers.size).toBe(0)
      expect(get(api.activity)).toBeNull()
    } finally { vi.useRealTimers() }
  })

  it('keeps the newest restart when old listener cleanup finishes last', async () => {
    const api = createActivity()
    let release!: () => void
    listenMock.mockResolvedValueOnce(() => new Promise<void>(resolve => { release = resolve }))
    await api.start('First', 'same')
    const older = api.start('Second', 'same')
    await api.start('Third', 'same')
    release()
    await older
    api.reportProgress('same', { bytes: 1, total: 2 })
    expect(get(api.activity)).toMatchObject({ label: 'Third', percent: 50 })
    await api.cleanupAll()
  })

})

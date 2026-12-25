import { beforeEach, describe, expect, it, vi } from 'vitest'

const invokeMock = vi.fn()
const statCloudEntryMock = vi.fn()
const deleteCloudFileMock = vi.fn()
const deleteCloudDirRecursiveMock = vi.fn()
const trashCloudEntriesMock = vi.fn()

vi.mock('@/shared/lib/tauri', () => ({
  invoke: invokeMock,
}))

vi.mock('@/features/network', async () => {
  const actual = await vi.importActual<object>('@/features/network')
  return {
    ...actual,
    statCloudEntry: (...args: unknown[]) => statCloudEntryMock(...args),
    deleteCloudFile: (...args: unknown[]) => deleteCloudFileMock(...args),
    deleteCloudDirRecursive: (...args: unknown[]) => deleteCloudDirRecursiveMock(...args),
    trashCloudEntries: (...args: unknown[]) => trashCloudEntriesMock(...args),
  }
})

describe('deleteEntries', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    invokeMock.mockImplementation(async (cmd: string) => cmd === 'network_delete_paths' ? [] : undefined)
    statCloudEntryMock.mockResolvedValue(null)
    deleteCloudFileMock.mockResolvedValue(undefined)
    deleteCloudDirRecursiveMock.mockResolvedValue(undefined)
  })

  it('only advances cloud item progress after successful deletes and stops at an error', async () => {
    const { deleteEntries } = await import('./trash.service')
    const paths = ['rclone://work/a', 'rclone://work/b', 'rclone://work/c']
    statCloudEntryMock.mockResolvedValue({ kind: 'file' })
    deleteCloudFileMock.mockResolvedValueOnce(undefined).mockRejectedValueOnce(new Error('Denied'))
    const progress = vi.fn()
    await expect(deleteEntries(paths, 'delete', { onProgress: progress })).rejects
      .toThrow('Denied. Stopped after 1 of 3 items.')
    expect(progress.mock.calls.map(([payload]) => [payload.items, payload.total])).toEqual([[0, 3], [1, 3]])
    expect(deleteCloudFileMock).toHaveBeenCalledTimes(2)
  })

  it('uses local delete command for non-cloud paths', async () => {
    const { deleteEntries } = await import('./trash.service')

    await deleteEntries(['/tmp/report.txt'], 'delete-progress-1')

    expect(invokeMock).toHaveBeenCalledWith('delete_entries', {
      paths: ['/tmp/report.txt'],
      progressEvent: 'delete-progress-1',
    })
    expect(statCloudEntryMock).not.toHaveBeenCalled()
  })

  it('routes network deletion without a local backup and requires explicit approval', async () => {
    const { deleteEntries } = await import('./trash.service')
    const path = '/run/user/1000/gvfs/sftp:host=server/large.bin'
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'network_delete_paths') return [path]
      if (cmd === 'network_delete_entries') throw { code: 'network_confirmation_required', message: 'Confirm' }
    })
    await expect(deleteEntries([path], 'progress')).rejects.toMatchObject({ code: 'network_confirmation_required' })
    expect(invokeMock).toHaveBeenCalledWith('network_delete_entries', { paths: [path], trash: false, confirmed: false, withoutUndo: false, progressEvent: 'progress' })
    expect(invokeMock).not.toHaveBeenCalledWith('delete_entries', expect.anything())
  })

  it('keeps mixed local/network targets in one job with shared progress and confirmation', async () => {
    const { deleteEntries } = await import('./trash.service')
    const network = '/mnt/share/large.bin'
    const paths = ['/tmp/local.txt', network]
    invokeMock.mockImplementation(async (cmd: string) => cmd === 'network_delete_paths' ? [network] : undefined)
    await deleteEntries(paths, 'progress', { networkConfirmed: true })
    expect(invokeMock).toHaveBeenCalledWith('network_delete_entries', { paths, trash: false, confirmed: true, withoutUndo: false, progressEvent: 'progress' })
    expect(invokeMock).not.toHaveBeenCalledWith('delete_entries', expect.anything())
  })

  it('never falls back from a failed network trash call to permanent or local deletion', async () => {
    const { moveToTrashMany } = await import('./trash.service')
    const path = '/mnt/share/file'
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'network_delete_paths') return [path]
      throw { code: 'permission_denied', message: 'Denied' }
    })
    await expect(moveToTrashMany([path], 'progress')).rejects.toMatchObject({ code: 'permission_denied' })
    expect(invokeMock).toHaveBeenCalledWith('network_delete_entries', { paths: [path], trash: true, confirmed: false, withoutUndo: false, progressEvent: 'progress' })
    expect(invokeMock).toHaveBeenCalledTimes(2)
  })

  it('sends approval for unsupported trash only after confirmation', async () => {
    const { moveToTrashMany } = await import('./trash.service')
    const path = '/mnt/share/file'
    invokeMock.mockImplementation(async (cmd: string) => cmd === 'network_delete_paths' ? [path] : undefined)
    await moveToTrashMany([path], 'progress', { networkConfirmed: true })
    expect(invokeMock).toHaveBeenCalledWith('network_delete_entries', { paths: [path], trash: true, confirmed: true, withoutUndo: false, progressEvent: 'progress' })
  })

  it('does not mutate files if backend policy lookup fails', async () => {
    const { deleteEntries } = await import('./trash.service')
    invokeMock.mockRejectedValueOnce(new Error('Mount table unavailable'))
    await expect(deleteEntries(['/tmp/file'])).rejects.toThrow('Mount table unavailable')
    expect(invokeMock).toHaveBeenCalledExactlyOnceWith('network_delete_paths', { paths: ['/tmp/file'] })
  })

  it.each([
    ['delete_entries', 'Delete cancelled. Nothing was deleted.'],
    ['move_to_trash_many', 'Move to trash cancelled. Nothing was moved.'],
  ])('starts no %s when Cancel lands while the mounts are looked up', async (command, message) => {
    const { deleteEntries, moveToTrashMany } = await import('./trash.service')
    let cancelled = false
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'network_delete_paths') { cancelled = true; return [] }
    })
    const run = command === 'delete_entries' ? deleteEntries : moveToTrashMany
    await expect(run(['/tmp/file'], 'progress', { isCancelled: () => cancelled }))
      .rejects.toMatchObject({ code: 'cancelled', message })
    expect(invokeMock).toHaveBeenCalledExactlyOnceWith('network_delete_paths', { paths: ['/tmp/file'] })
  })

  it.each([
    ['delete_entries', 'Delete cancelled', 'Delete cancelled. Nothing was deleted.'],
    ['move_to_trash_many', 'Move to trash cancelled; /tmp/b may now be named /tmp/.b. Restart to correct it.',
      'Move to trash cancelled; /tmp/b may now be named /tmp/.b. Restart to correct it. Nothing was moved.'],
  ])('adds to the report of a cancelled %s that everything was put back', async (command, report, message) => {
    const { deleteEntries, moveToTrashMany } = await import('./trash.service')
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'network_delete_paths') return []
      throw { code: 'cancelled', message: report }
    })
    const run = command === 'delete_entries' ? deleteEntries : moveToTrashMany
    await expect(run(['/tmp/a', '/tmp/b'], 'progress')).rejects.toMatchObject({ code: 'cancelled', message })
  })

  it('deletes without undo only when that was accepted, and keeps the backend report of what remains', async () => {
    const { deleteEntries, needsUndoConfirmation } = await import('./trash.service')
    invokeMock.mockImplementation(async (cmd: string, args: { withoutUndo?: boolean }) => {
      if (cmd === 'network_delete_paths') return []
      throw args.withoutUndo
        ? { code: 'cancelled', message: 'Delete cancelled. 2 of 3 items remain.' }
        : { code: 'undo_confirmation_required', message: 'Not enough space to keep “video.mkv” for undo' }
    })
    const refused = await deleteEntries(['/tmp/video.mkv'], 'progress').catch(error => error)
    expect(needsUndoConfirmation(refused)).toBe(true)
    expect(refused.message).toBe('Not enough space to keep “video.mkv” for undo')
    expect(invokeMock.mock.lastCall).toEqual(['delete_entries', { paths: ['/tmp/video.mkv'], progressEvent: 'progress' }])
    await expect(deleteEntries(['/tmp/video.mkv'], 'progress', { withoutUndo: true }))
      .rejects.toMatchObject({ code: 'cancelled', message: 'Delete cancelled. 2 of 3 items remain.' })
    expect(invokeMock.mock.lastCall).toEqual(['delete_entries', { paths: ['/tmp/video.mkv'], progressEvent: 'progress', withoutUndo: true }])
  })

  it.each([
    ['undo_confirmation_required', []],
    ['undo_confirmation_required', ['/mnt/share/file']],
    ['network_confirmation_required', ['/mnt/share/file']],
  ])('does not ask for %s after Cancel', async (code, networkPaths) => {
    const { deleteEntries } = await import('./trash.service')
    let cancelled = false
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'network_delete_paths') return networkPaths
      cancelled = true
      throw { code, message: 'Confirm' }
    })
    await expect(deleteEntries(['/mnt/share/file'], 'progress', { isCancelled: () => cancelled }))
      .rejects.toMatchObject({ code: 'cancelled', message: 'Delete cancelled. Nothing was deleted.' })
  })

  it('asks about undo for a batch that includes a server, and repeats it without undo', async () => {
    const { deleteEntries, needsUndoConfirmation } = await import('./trash.service')
    const paths = ['/mnt/share/file', '/tmp/large']
    const message = 'Not enough space to keep “large” for undo'
    invokeMock.mockImplementation(async (cmd: string, args: { withoutUndo?: boolean }) => {
      if (cmd === 'network_delete_paths') return ['/mnt/share/file']
      if (!args.withoutUndo) throw { code: 'undo_confirmation_required', message }
    })
    const error = await deleteEntries(paths, 'progress', { networkConfirmed: true }).catch(error => error)
    expect(needsUndoConfirmation(error)).toBe(true)
    expect(error.message).toBe(message)
    await deleteEntries(paths, 'progress', { networkConfirmed: true, withoutUndo: true })
    expect(invokeMock.mock.lastCall).toEqual(['network_delete_entries',
      { paths, trash: false, confirmed: true, withoutUndo: true, progressEvent: 'progress' }])
  })

  it.each([
    ['before the first item', 0, 'Delete cancelled. Nothing was deleted.'],
    ['while an item is looked up', 1, 'Delete cancelled after 1 of 3 items.'],
  ])('stops a cloud deletion cancelled %s', async (_when, done, message) => {
    const { deleteEntries } = await import('./trash.service')
    const paths = ['a', 'b', 'c'].map(name => `rclone://work/${name}`)
    let cancelled = false
    statCloudEntryMock.mockImplementation(async (path: string) => {
      if (path === paths[done]) cancelled = true
      return { kind: 'file' }
    })
    await expect(deleteEntries(paths, 'delete', { isCancelled: () => cancelled }))
      .rejects.toMatchObject({ code: 'cancelled', message })
    expect(deleteCloudFileMock.mock.calls.map(([path]) => path)).toEqual(paths.slice(0, done))
  })

  it('names the cloud item whose deletion was interrupted', async () => {
    const { deleteEntries } = await import('./trash.service')
    statCloudEntryMock.mockResolvedValue({ kind: 'dir' })
    deleteCloudDirRecursiveMock.mockResolvedValueOnce(undefined)
      .mockRejectedValueOnce({ code: 'cancelled', message: 'Cloud operation cancelled' })
    await expect(deleteEntries(['rclone://work/a', 'rclone://work/photos', 'rclone://work/c'], 'delete'))
      .rejects.toMatchObject({ code: 'cancelled',
        message: 'Delete cancelled after 1 of 3 items. “photos” was being deleted; check what is left.' })
    expect(deleteCloudDirRecursiveMock).toHaveBeenCalledTimes(2)
  })

  it('does not try the folder deletion after Cancel when the type of a cloud item is unknown', async () => {
    const { deleteEntries } = await import('./trash.service')
    let cancelled = false
    deleteCloudFileMock.mockImplementationOnce(async () => {
      cancelled = true
      throw { code: 'not_found', message: 'file not found' }
    })
    await expect(deleteEntries(['rclone://work/new'], 'delete', { isCancelled: () => cancelled }))
      .rejects.toMatchObject({ code: 'cancelled' })
    expect(deleteCloudDirRecursiveMock).not.toHaveBeenCalled()
  })

  it('says how many items reached the cloud trash before it stopped', async () => {
    const { moveToTrashMany } = await import('./trash.service')
    const paths = ['rclone://work/a', 'rclone://work/b', 'rclone://work/c']
    trashCloudEntriesMock.mockRejectedValueOnce({ code: 'cancelled', message: 'Cloud operation cancelled' })
    await expect(moveToTrashMany(paths, 'trash', { finishedItems: () => 2 }))
      .rejects.toMatchObject({ code: 'cancelled', message: 'Move to cloud trash cancelled after 2 of 3 items.' })
    trashCloudEntriesMock.mockRejectedValueOnce({ code: 'network_error', message: 'Cloud connection failed' })
    await expect(moveToTrashMany(paths, 'trash', { finishedItems: () => 1 }))
      .rejects.toThrow('Cloud connection failed. Stopped after 1 of 3 items.')
    trashCloudEntriesMock.mockClear()
    await expect(moveToTrashMany(paths, 'trash', { isCancelled: () => true })).rejects.toMatchObject({ code: 'cancelled' })
    expect(trashCloudEntriesMock).not.toHaveBeenCalled()
  })

  it('empties the native system trash without lossy per-entry identifiers', async () => {
    const { emptyTrash } = await import('./trash.service')
    await emptyTrash()
    expect(invokeMock).toHaveBeenCalledExactlyOnceWith('empty_trash')
    expect(deleteCloudFileMock).not.toHaveBeenCalled()
    expect(deleteCloudDirRecursiveMock).not.toHaveBeenCalled()
  })

  it('tries file + dir delete when cloud stat is missing', async () => {
    const { deleteEntries } = await import('./trash.service')

    deleteCloudFileMock.mockRejectedValueOnce({
      code: 'not_found',
      message: 'file not found',
    })

    await deleteEntries(['rclone://work/docs/new-folder'], 'delete-progress-2')

    expect(statCloudEntryMock).toHaveBeenCalledWith('rclone://work/docs/new-folder')
    expect(deleteCloudFileMock).toHaveBeenCalledWith(
      'rclone://work/docs/new-folder',
      'delete-progress-2',
    )
    expect(deleteCloudDirRecursiveMock).toHaveBeenCalledWith(
      'rclone://work/docs/new-folder',
      'delete-progress-2',
    )
  })

  it('fails with explicit error when cloud delete cannot be verified', async () => {
    const { deleteEntries } = await import('./trash.service')

    deleteCloudFileMock.mockRejectedValueOnce({
      code: 'not_found',
      message: 'file not found',
    })
    deleteCloudDirRecursiveMock.mockRejectedValueOnce({
      code: 'not_found',
      message: 'directory not found',
    })

    await expect(deleteEntries(['rclone://work/docs/new-folder'])).rejects.toThrow(
      'Cloud delete could not be verified for "rclone://work/docs/new-folder". Refresh and try again.',
    )
  })

  it('uses directory delete when stat says dir', async () => {
    const { deleteEntries } = await import('./trash.service')

    statCloudEntryMock.mockResolvedValueOnce({
      kind: 'dir',
    })

    await deleteEntries(['rclone://work/docs/new-folder'])

    expect(deleteCloudDirRecursiveMock).toHaveBeenCalledWith('rclone://work/docs/new-folder', undefined)
    expect(deleteCloudFileMock).not.toHaveBeenCalled()
  })
})

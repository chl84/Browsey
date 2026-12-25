import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { get } from 'svelte/store'

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async () => async () => {}),
}))

const previewCloudConflictsMock = vi.fn()
const listCloudEntriesMock = vi.fn()
const listCloudRemotesMock = vi.fn()
const copyCloudEntryMock = vi.fn()
const moveCloudEntryMock = vi.fn()

vi.mock('@/features/network', () => ({
  previewCloudConflicts: (...args: unknown[]) => previewCloudConflictsMock(...args),
  listCloudEntries: (...args: unknown[]) => listCloudEntriesMock(...args),
  listCloudRemotes: (...args: unknown[]) => listCloudRemotesMock(...args),
  copyCloudEntry: (...args: unknown[]) => copyCloudEntryMock(...args),
  moveCloudEntry: (...args: unknown[]) => moveCloudEntryMock(...args),
}))

const pasteClipboardPreviewMock = vi.fn()
const pasteClipboardCmdMock = vi.fn()
const setClipboardCmdMock = vi.fn()
const clearSystemClipboardMock = vi.fn()
const getSystemClipboardPathsMock = vi.fn()
const copyPathsToSystemClipboardMock = vi.fn()
const previewMixedTransferConflictsMock = vi.fn()
const copyMixedEntriesMock = vi.fn()
const moveMixedEntriesMock = vi.fn()
const copyMixedEntryToMock = vi.fn()
const moveMixedEntryToMock = vi.fn()
const canExtractPathsMock = vi.fn<(_: string[]) => Promise<boolean>>(async (_paths: string[]) => false)
const extractArchiveMock = vi.fn<
  (_path: string, _progressEvent?: string, _password?: string) => Promise<
    | {
        destination: string
        skipped_symlinks: number
        skipped_entries: number
      }
    | undefined
  >
>(async (_path: string, _progressEvent?: string) => undefined)
const extractArchivesMock = vi.fn<
  (_paths: string[], _progressEvent?: string, _isCancelled?: () => boolean) => Promise<
    Array<{
      path?: string
      ok?: boolean
      result?: {
        destination: string
        skipped_symlinks: number
        skipped_entries: number
      } | null
      error?: string | null
      error_code?: string | null
    }>
  >
>(async (_paths: string[], _progressEvent?: string) => [])

vi.mock('../services/clipboard.service', () => ({
  setClipboardCmd: (...args: unknown[]) => setClipboardCmdMock(...args),
  clearSystemClipboard: (...args: unknown[]) => clearSystemClipboardMock(...args),
  pasteClipboardCmd: (...args: unknown[]) => pasteClipboardCmdMock(...args),
  pasteClipboardPreview: (...args: unknown[]) => pasteClipboardPreviewMock(...args),
  getSystemClipboardPaths: (...args: unknown[]) => getSystemClipboardPathsMock(...args),
  copyPathsToSystemClipboard: (...args: unknown[]) => copyPathsToSystemClipboardMock(...args),
}))

vi.mock('../services/transfer.service', () => ({
  previewMixedTransferConflicts: (...args: unknown[]) => previewMixedTransferConflictsMock(...args),
  copyMixedEntries: (...args: unknown[]) => copyMixedEntriesMock(...args),
  moveMixedEntries: (...args: unknown[]) => moveMixedEntriesMock(...args),
  copyMixedEntryTo: (...args: unknown[]) => copyMixedEntryToMock(...args),
  moveMixedEntryTo: (...args: unknown[]) => moveMixedEntryToMock(...args),
}))

vi.mock('../services/files.service', () => ({
  entryKind: vi.fn(),
  dirSizes: vi.fn(),
  canExtractPaths: (paths: string[]) => canExtractPathsMock(paths),
  extractArchive: (path: string, progressEvent?: string, password?: string) =>
    extractArchiveMock(path, progressEvent, password),
  extractArchives: (paths: string[], progressEvent?: string, isCancelled?: () => boolean) =>
    extractArchivesMock(paths, progressEvent, isCancelled),
}))

vi.mock('../services/duplicates.service', () => ({
  checkDuplicatesStream: vi.fn(),
}))

vi.mock('../services/activity.service', () => ({
  cancelTask: vi.fn(),
}))

import { clipboardState, clearClipboardState, setClipboardPathsState } from './clipboard.store'
import { useExplorerFileOps } from './useExplorerFileOps'
import { markSystemClipboardOlder, resetSystemClipboardSyncForTests, settleSystemClipboardWritesForTests, writeSystemClipboard } from './systemClipboardSync'

beforeEach(() => resetSystemClipboardSyncForTests())

type ActivityApi = {
  start: (label: string, eventName: string, onCancel?: () => void, options?: { completeOnReply?: boolean }) => Promise<void>
  requestCancel: (eventName: string) => Promise<void> | void
  hideSoon: () => void
  clearNow: () => void
  cleanup: (preserveTimer?: boolean) => Promise<void>
}

const activityApi: ActivityApi = {
  start: vi.fn(async () => {}),
  requestCancel: vi.fn(),
  hideSoon: vi.fn(),
  clearNow: vi.fn(),
  cleanup: vi.fn(async () => {}),
}

const createDeps = () => ({
  currentView: () => 'dir' as const,
  getCurrentPath: () => 'rclone://work/dest',
  clipboardMode: () => 'copy' as const,
  setClipboardPaths: vi.fn(),
  shouldOpenDestAfterExtract: () => false,
  loadPath: vi.fn(async () => {}),
  reloadCurrent: vi.fn(async () => {}),
  getDuplicateScanInput: () => ({ target: null, searchRoot: '', scanning: false }),
  duplicateModalStart: vi.fn(),
  duplicateModalSetProgress: vi.fn(),
  duplicateModalFinish: vi.fn(),
  duplicateModalFail: vi.fn(),
  duplicateModalStop: vi.fn(),
  duplicateModalClose: vi.fn(),
  showToast: vi.fn(),
  activityApi,
})

describe('useExplorerFileOps extract recovery', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    clearClipboardState()
    canExtractPathsMock.mockResolvedValue(true)
    extractArchiveMock.mockResolvedValue({
      destination: '/tmp/out',
      skipped_symlinks: 0,
      skipped_entries: 0,
    })
    extractArchivesMock.mockResolvedValue([])
  })

  it('opens the returned cloud extraction folder without a local filesystem probe', async () => {
    const deps = createDeps()
    deps.shouldOpenDestAfterExtract = () => true
    const destination = 'rclone://work/archive-extract-unique'
    extractArchiveMock.mockResolvedValue({ destination, skipped_symlinks: 0, skipped_entries: 0 })
    await useExplorerFileOps(deps).extractEntries([
      { name: 'archive.zip', path: 'rclone://work/archive.zip', kind: 'file', iconId: 0 },
    ])
    expect(deps.loadPath).toHaveBeenCalledWith(destination, { recordHistory: true })
    expect(deps.activityApi.start).toHaveBeenCalledWith('Extracting…', expect.any(String), expect.any(Function), { completeOnReply: true })
  })

  it('prompts for passwords, retries wrong passwords, and forgets them afterwards', async () => {
    extractArchiveMock.mockRejectedValueOnce({ code: 'archive_password_required', message: 'Password required' })
      .mockRejectedValueOnce({ code: 'archive_invalid_password', message: 'Incorrect archive password' })
    const deps = createDeps()
    const fileOps = useExplorerFileOps(deps)
    const pending = fileOps.extractEntries([{ name: 'secret.zip', path: '/tmp/secret.zip', kind: 'file', iconId: 0 }])
    await vi.waitFor(() => expect(get(fileOps.archivePasswordModal.state).open).toBe(true))
    fileOps.archivePasswordModal.submit('wrong')
    await vi.waitFor(() => expect(get(fileOps.archivePasswordModal.state).error).toBe('Incorrect archive password'))
    fileOps.archivePasswordModal.submit(' good password ')
    await pending
    expect(extractArchiveMock.mock.calls.map((call) => call[2])).toEqual([undefined, 'wrong', ' good password '])
    expect(get(fileOps.archivePasswordModal.state)).toEqual({ open: false, path: '', error: '' })
    expect(deps.reloadCurrent).toHaveBeenCalledOnce()
  })

  it('cancels while waiting for a password without retrying extraction', async () => {
    extractArchiveMock.mockRejectedValueOnce({ code: 'archive_password_required', message: 'Password required' })
    const deps = createDeps()
    const fileOps = useExplorerFileOps(deps)
    const pending = fileOps.extractEntries([{ name: 'secret.zip', path: '/tmp/secret.zip', kind: 'file', iconId: 0 }])
    await vi.waitFor(() => expect(get(fileOps.archivePasswordModal.state).open).toBe(true))
    fileOps.cancelExtraction()
    await pending
    expect(extractArchiveMock).toHaveBeenCalledOnce()
    expect(deps.showToast).toHaveBeenCalledWith('Extraction cancelled')
    expect(get(fileOps.archivePasswordModal.state).open).toBe(false)
  })

  it('retries only encrypted batch failures and requests a separate password for each', async () => {
    extractArchivesMock.mockResolvedValueOnce([
      { path: '/tmp/plain.zip', ok: true, result: { destination: '/tmp/plain', skipped_symlinks: 0, skipped_entries: 0 } },
      { path: '/tmp/a.rar', ok: false, error: 'Password required', error_code: 'archive_password_required' },
      { path: '/tmp/b.7z', ok: false, error: 'Password required', error_code: 'archive_password_required' },
    ])
    const deps = createDeps()
    const fileOps = useExplorerFileOps(deps)
    const pending = fileOps.extractEntries(['plain.zip', 'a.rar', 'b.7z'].map((name) => ({ name, path: `/tmp/${name}`, kind: 'file', iconId: 0 })))
    await vi.waitFor(() => expect(get(fileOps.archivePasswordModal.state).path).toBe('/tmp/a.rar'))
    fileOps.archivePasswordModal.submit('first')
    await vi.waitFor(() => expect(get(fileOps.archivePasswordModal.state).path).toBe('/tmp/b.7z'))
    fileOps.archivePasswordModal.submit('second')
    await pending
    expect(extractArchiveMock.mock.calls.map((call) => [call[0], call[2]])).toEqual([['/tmp/a.rar', 'first'], ['/tmp/b.7z', 'second']])
    expect(deps.showToast).toHaveBeenCalledWith('Extracted 3 archives')
  })

  it('surfaces extraction cancellation cleanly and clears activity state', async () => {
    extractArchiveMock.mockRejectedValueOnce(new Error('cancelled by user'))
    const deps = createDeps()
    deps.getCurrentPath = () => '/tmp'
    const fileOps = useExplorerFileOps(deps)

    await fileOps.extractEntries([
      {
        name: 'archive.zip',
        path: '/tmp/archive.zip',
        kind: 'file',
        iconId: 0,
      },
    ])

    expect(canExtractPathsMock).toHaveBeenCalledWith(['/tmp/archive.zip'])
    expect(extractArchiveMock).toHaveBeenCalledTimes(1)
    expect(deps.reloadCurrent).toHaveBeenCalledOnce()
    expect(deps.showToast).toHaveBeenCalledWith('Extraction cancelled')
    expect(activityApi.clearNow).toHaveBeenCalledTimes(1)
    expect(activityApi.cleanup).toHaveBeenCalledTimes(1)
  })

  it('surfaces extraction failure cleanly and clears activity state', async () => {
    extractArchiveMock.mockRejectedValueOnce(new Error('Permission denied'))
    const deps = createDeps()
    deps.getCurrentPath = () => '/tmp'
    const fileOps = useExplorerFileOps(deps)

    await fileOps.extractEntries([
      {
        name: 'archive.zip',
        path: '/tmp/archive.zip',
        kind: 'file',
        iconId: 0,
      },
    ])

    expect(canExtractPathsMock).toHaveBeenCalledWith(['/tmp/archive.zip'])
    expect(extractArchiveMock).toHaveBeenCalledTimes(1)
    expect(deps.reloadCurrent).toHaveBeenCalledOnce()
    expect(deps.showToast).toHaveBeenCalledWith('Failed to extract: Permission denied')
    expect(activityApi.clearNow).toHaveBeenCalledTimes(1)
    expect(activityApi.cleanup).toHaveBeenCalledTimes(1)
  })

  it('names failed batch archives and preserves completed and skipped counts without retrying', async () => {
    extractArchivesMock.mockResolvedValueOnce([
      { path: '/tmp/good.zip', ok: true, result: { destination: '/tmp/good', skipped_symlinks: 1, skipped_entries: 0 } },
      { path: '/tmp/bad.zip', ok: false, error: 'Invalid ZIP archive', error_code: 'archive_open_failed' },
    ])
    const deps = createDeps()
    const ops = useExplorerFileOps(deps)
    await ops.extractEntries(['good.zip', 'bad.zip'].map(name => ({ name, path: `/tmp/${name}`, kind: 'file', iconId: 0 })))
    expect(deps.showToast).toHaveBeenCalledWith(
      'Extracted 1 archive, 1 failed (skipped 1 symlink)\nbad.zip: Invalid ZIP archive', 12000,
    )
    expect(deps.reloadCurrent).toHaveBeenCalledOnce()
    expect(extractArchivesMock).toHaveBeenCalledOnce()
    expect(extractArchiveMock).not.toHaveBeenCalled()
    expect(activityApi.clearNow).toHaveBeenCalledOnce()
  })

  it('keeps the actual batch outcome when listing refresh fails', async () => {
    extractArchivesMock.mockResolvedValueOnce([
      { path: '/tmp/good.zip', ok: true, result: { destination: '/tmp/good', skipped_symlinks: 0, skipped_entries: 0 } },
      { path: '/tmp/bad.zip', ok: false, error: 'Invalid ZIP archive' },
    ])
    const deps = createDeps()
    deps.reloadCurrent.mockRejectedValueOnce(new Error('listing unavailable'))
    await useExplorerFileOps(deps).extractEntries(['good.zip', 'bad.zip'].map(name => ({ name, path: `/tmp/${name}`, kind: 'file', iconId: 0 })))
    expect(deps.showToast).toHaveBeenCalledWith(
      'Extracted 1 archive, 1 failed. Refresh failed. Press F5 to refresh.\nbad.zip: Invalid ZIP archive', 12000,
    )
    expect(extractArchivesMock).toHaveBeenCalledOnce()
  })

  it('does not label successful extraction as failed when listing refresh fails', async () => {
    const deps = createDeps()
    deps.reloadCurrent.mockRejectedValueOnce(new Error('listing unavailable'))
    await useExplorerFileOps(deps).extractEntries([{ name: 'good.zip', path: '/tmp/good.zip', kind: 'file', iconId: 0 }])
    expect(deps.showToast).toHaveBeenCalledWith('Extracted to /tmp/out. Refresh failed. Press F5 to refresh.', 12000)
    expect(extractArchiveMock).toHaveBeenCalledOnce()
  })

  it('refreshes after extraction errors without hiding the original failure or retrying', async () => {
    extractArchiveMock.mockRejectedValueOnce(new Error('Output retained at /tmp/partial'))
    const deps = createDeps()
    deps.reloadCurrent.mockRejectedValueOnce(new Error('listing unavailable'))
    await useExplorerFileOps(deps).extractEntries([{ name: 'bad.zip', path: '/tmp/bad.zip', kind: 'file', iconId: 0 }])
    expect(deps.reloadCurrent).toHaveBeenCalledOnce()
    expect(deps.showToast).toHaveBeenCalledWith(
      'Failed to extract: Output retained at /tmp/partial. Refresh failed. Press F5 to refresh.', 12000,
    )
    expect(extractArchiveMock).toHaveBeenCalledOnce()
  })

  it('bounds batch failure details while keeping the full failed count explicit', async () => {
    const names = ['a.zip', 'b.zip', 'c.zip', 'd.zip']
    extractArchivesMock.mockResolvedValueOnce(names.map(name => ({
      path: `/tmp/${name}`, ok: false, error: 'Invalid ZIP archive',
    })))
    const deps = createDeps()
    await useExplorerFileOps(deps).extractEntries(names.map(name => ({ name, path: `/tmp/${name}`, kind: 'file', iconId: 0 })))
    expect(deps.showToast).toHaveBeenCalledWith(
      'Extraction failed for 4 archives\na.zip: Invalid ZIP archive\nb.zip: Invalid ZIP archive\nc.zip: Invalid ZIP archive\n… 1 archive more failed', 12000,
    )
    expect(extractArchivesMock).toHaveBeenCalledOnce()
    expect(extractArchiveMock).not.toHaveBeenCalled()
  })

  it('keeps completed counts after mid-batch cancellation and warns separately about refresh', async () => {
    let finish!: (results: Awaited<ReturnType<typeof extractArchivesMock>>) => void
    extractArchivesMock.mockReturnValueOnce(new Promise(resolve => { finish = resolve }))
    const deps = createDeps()
    deps.reloadCurrent.mockRejectedValueOnce(new Error('listing unavailable'))
    const ops = useExplorerFileOps(deps)
    const pending = ops.extractEntries(['good.zip', 'pending.zip'].map(name => ({ name, path: `/tmp/${name}`, kind: 'file', iconId: 0 })))
    await vi.waitFor(() => expect(extractArchivesMock).toHaveBeenCalledOnce())
    const isCancelled = extractArchivesMock.mock.calls[0][2]
    expect(isCancelled?.()).toBe(false)
    ops.cancelExtraction()
    expect(isCancelled?.()).toBe(true)
    finish([
      { path: '/tmp/good.zip', ok: true, result: { destination: '/tmp/good', skipped_symlinks: 0, skipped_entries: 0 } },
      { path: '/tmp/pending.zip', ok: false, error: 'Extraction cancelled' },
    ])
    await pending
    expect(deps.showToast).toHaveBeenCalledWith(
      'Extracted 1 archive; extraction cancelled. Refresh failed. Press F5 to refresh.', 12000,
    )
    expect(extractArchiveMock).not.toHaveBeenCalled()
    expect(activityApi.requestCancel).toHaveBeenCalledOnce()
    expect(activityApi.clearNow).toHaveBeenCalledOnce()
    expect(activityApi.cleanup).toHaveBeenCalledOnce()
  })
})

describe('immutable paste and drop operations', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    vi.clearAllMocks()
    clearClipboardState()
    pasteClipboardPreviewMock.mockResolvedValue([])
    previewCloudConflictsMock.mockResolvedValue([])
    previewMixedTransferConflictsMock.mockResolvedValue([])
    pasteClipboardCmdMock.mockResolvedValue(undefined)
    copyCloudEntryMock.mockResolvedValue(undefined)
    copyMixedEntriesMock.mockResolvedValue(undefined)
    clearSystemClipboardMock.mockResolvedValue(undefined)
  })

  afterEach(() => {
    vi.clearAllTimers()
    vi.useRealTimers()
  })

  it.each([
    ['/fixture/gvfs/server/source.bin', '/tmp/dest'],
    ['/tmp/source.bin', '/fixture/gvfs/server/dest'],
  ])('keeps %s transfer busy until cancellation is acknowledged without retry', async (source, target) => {
    const deps = createDeps()
    const ops = useExplorerFileOps(deps)
    let rejectCopy!: (error: unknown) => void
    pasteClipboardCmdMock.mockImplementationOnce(() => new Promise((_resolve, reject) => {
      rejectCopy = reject
    }))
    const pending = ops.handlePasteOrMove(target, { paths: [source], mode: 'copy' })
    await vi.waitFor(() => expect(pasteClipboardCmdMock).toHaveBeenCalledOnce())
    const eventName = pasteClipboardCmdMock.mock.calls[0][2]
    const onCancel = vi.mocked(activityApi.start).mock.calls[0][2]
    expect(onCancel).toBeTypeOf('function')
    onCancel?.()
    expect(activityApi.requestCancel).toHaveBeenCalledWith(eventName)
    expect(activityApi.cleanup).not.toHaveBeenCalled()
    expect(await ops.handlePasteOrMove(target, { paths: [source], mode: 'copy' })).toBe(false)
    expect(pasteClipboardCmdMock).toHaveBeenCalledOnce()
    rejectCopy({ code: 'cancelled', message: 'Copy cancelled; partial output retained; source not removed' })
    expect(await pending).toBe(false)
    expect(deps.reloadCurrent).toHaveBeenCalledOnce()
    expect(activityApi.clearNow).toHaveBeenCalledOnce()
    expect(activityApi.cleanup).toHaveBeenLastCalledWith(true, expect.any(String))
    expect(deps.showToast).toHaveBeenLastCalledWith('Paste failed: Copy cancelled; partial output retained; source not removed')
    expect(pasteClipboardCmdMock).toHaveBeenCalledOnce()
  })

  it.each([
    ['copy', '/fixture/source.txt'], ['cut', '/fixture/source.txt'],
    ['copy', 'rclone://work/source.txt'], ['cut', 'rclone://work/source.txt'],
  ] as const)('honours %s cancellation while cloud metadata is preparing for %s', async (mode, source) => {
    const deps = createDeps()
    const ops = useExplorerFileOps(deps)
    let finishListing!: (entries: unknown[]) => void
    listCloudEntriesMock.mockImplementationOnce(() => new Promise(resolve => { finishListing = resolve }))
    listCloudRemotesMock.mockResolvedValue([])
    setClipboardPathsState(mode, [source])
    const pending = ops.handlePasteOrMove('rclone://work/dest')
    await vi.waitFor(() => expect(listCloudEntriesMock).toHaveBeenCalled())
    expect(listCloudEntriesMock).toHaveBeenCalledWith('rclone://work/dest', vi.mocked(activityApi.start).mock.calls[0][1])
    const onCancel = vi.mocked(activityApi.start).mock.calls[0][2]
    onCancel?.()
    finishListing([])
    expect(await pending).toBe(false)
    for (const command of [copyCloudEntryMock, moveCloudEntryMock, copyMixedEntryToMock, moveMixedEntryToMock]) {
      expect(command).not.toHaveBeenCalled()
    }
    expect(Array.from(get(clipboardState).paths)).toEqual([source])
    expect(deps.showToast).toHaveBeenCalledWith(expect.stringMatching(/Transfer cancelled.*0 completed, 0 skipped, 0 failed, 1 not attempted/), 5000)
    expect(activityApi.cleanup).toHaveBeenCalled()
  })

  it('releases successful local paste listeners without cancelling the completion timer', async () => {
    const deps = createDeps()
    const ops = useExplorerFileOps(deps)
    expect(await ops.handlePasteOrMove('/tmp/dest', { paths: ['/tmp/source'], mode: 'copy' })).toBe(true)
    expect(activityApi.hideSoon).toHaveBeenCalledOnce()
    expect(activityApi.cleanup).toHaveBeenCalledExactlyOnceWith(true, expect.any(String))
    expect(activityApi.clearNow).not.toHaveBeenCalled()
  })

  it.each([
    ['cloud', 'rclone://work/source/file.bin', 'rclone://work/destination'],
    ['upload', '/owned/source/file.bin', 'rclone://work/destination'],
    ['download', 'rclone://work/source/file.bin', '/owned/destination'],
  ])('releases successful %s copy listeners before another activity starts', async (_route, source, destination) => {
    listCloudEntriesMock.mockResolvedValue([])
    listCloudRemotesMock.mockResolvedValue([])
    const deps = createDeps()
    const ops = useExplorerFileOps(deps)
    expect(await ops.handlePasteOrMove(destination, { paths: [source], mode: 'copy' })).toBe(true)
    expect(activityApi.cleanup).toHaveBeenCalledExactlyOnceWith(true, expect.any(String))
    expect(activityApi.hideSoon).toHaveBeenCalledOnce()
    expect(activityApi.clearNow).not.toHaveBeenCalled()
    expect(deps.showToast).not.toHaveBeenCalled()
  })

  it('does not retry or report successful paste as failed when listener cleanup fails', async () => {
    const deps = createDeps()
    vi.mocked(activityApi.cleanup).mockRejectedValueOnce(new Error('listener unavailable'))
    const ops = useExplorerFileOps(deps)
    expect(await ops.handlePasteOrMove('/tmp/dest', { paths: ['/tmp/source'], mode: 'copy' })).toBe(true)
    expect(pasteClipboardCmdMock).toHaveBeenCalledOnce()
    expect(deps.showToast).not.toHaveBeenCalled()
  })

  it('refreshes after local paste failure, keeps the clipboard and never retries', async () => {
    setClipboardPathsState('cut', ['/src/file.txt'])
    const clipboard = get(clipboardState)
    pasteClipboardCmdMock.mockRejectedValueOnce({ code: 'io_error', message: 'Copy retained at /dest/file.txt; source not removed' })
    const deps = createDeps()
    const ops = useExplorerFileOps(deps)
    expect(await ops.handlePasteOrMove('/dest')).toBe(false)
    expect(deps.reloadCurrent).toHaveBeenCalledOnce()
    expect(pasteClipboardCmdMock).toHaveBeenCalledOnce()
    expect(get(clipboardState)).toBe(clipboard)
    expect(clearSystemClipboardMock).not.toHaveBeenCalled()
    expect(deps.showToast).toHaveBeenCalledWith('Paste failed: Copy retained at /dest/file.txt; source not removed')
  })

  it('does not report a successful local move as failed when listing refresh fails', async () => {
    setClipboardPathsState('cut', ['/src/file.txt'])
    const deps = createDeps()
    deps.reloadCurrent.mockRejectedValueOnce(new Error('refresh unavailable'))
    const ops = useExplorerFileOps(deps)
    expect(await ops.handlePasteOrMove('/dest')).toBe(true)
    expect(pasteClipboardCmdMock).toHaveBeenCalledOnce()
    expect(get(clipboardState).paths.size).toBe(0)
    expect(deps.showToast).toHaveBeenCalledWith('Paste completed, but refresh failed. Press F5 to refresh.', 3500)
  })

  it('keeps the original local operation error when recovery refresh also fails', async () => {
    pasteClipboardCmdMock.mockRejectedValueOnce({ code: 'rollback_failed', message: 'Rollback also failed; retained /dest' })
    const deps = createDeps()
    deps.reloadCurrent.mockRejectedValueOnce(new Error('refresh unavailable'))
    const ops = useExplorerFileOps(deps)
    expect(await ops.handlePasteOrMove('/dest', { paths: ['/src/file'], mode: 'copy' })).toBe(false)
    expect(deps.reloadCurrent).toHaveBeenCalledOnce()
    expect(deps.showToast).toHaveBeenCalledWith('Paste failed: Rollback also failed; retained /dest. Refresh also failed. Press F5 to refresh.')
    expect(pasteClipboardCmdMock).toHaveBeenCalledOnce()
  })

  it('preserves local failure and refreshes even if progress listener cleanup fails', async () => {
    pasteClipboardCmdMock.mockRejectedValueOnce(new Error('source changed; copies retained'))
    const deps = createDeps()
    vi.mocked(deps.activityApi.cleanup).mockRejectedValueOnce(new Error('listener unavailable'))
    const ops = useExplorerFileOps(deps)
    expect(await ops.handlePasteOrMove('/dest', { paths: ['/src/file'], mode: 'copy' })).toBe(false)
    expect(deps.reloadCurrent).toHaveBeenCalledOnce()
    expect(deps.showToast).toHaveBeenCalledWith('Paste failed: source changed; copies retained')
    expect(pasteClipboardCmdMock).toHaveBeenCalledOnce()
  })

  it('copies an explicit local drop, never the previously cut cloud file', async () => {
    setClipboardPathsState('cut', ['rclone://work/old.jpg'])
    const previous = get(clipboardState)
    const ops = useExplorerFileOps(createDeps())
    await ops.handlePasteOrMove('/tmp/dest', { paths: ['/tmp/new.jpg'], mode: 'copy' })
    expect(pasteClipboardPreviewMock).toHaveBeenCalledWith('/tmp/dest', { paths: ['/tmp/new.jpg'], mode: 'copy' })
    expect(pasteClipboardCmdMock).toHaveBeenCalledWith('/tmp/dest', 'rename', expect.any(String), { paths: ['/tmp/new.jpg'], mode: 'copy' })
    expect(previewMixedTransferConflictsMock).not.toHaveBeenCalled()
    expect(moveMixedEntryToMock).not.toHaveBeenCalled()
    expect(get(clipboardState)).toBe(previous)
    expect(setClipboardCmdMock).not.toHaveBeenCalled()
    expect(clearSystemClipboardMock).not.toHaveBeenCalled()
  })

  it.each([
    ['local', '/tmp/src/a.txt', '/tmp/dest'],
    ['cloud', 'rclone://work/src/a.txt', 'rclone://work/dest'],
    ['local_to_cloud', '/tmp/src/a.txt', 'rclone://work/dest'],
    ['cloud_to_local', 'rclone://work/src/a.txt', '/tmp/dest'],
  ])('retains %s sources, destination and mode across a conflict dialog', async (route, src, dest) => {
    const conflicts = [{ src, target: `${dest}/a.txt`, is_dir: false, isDir: false }]
    pasteClipboardPreviewMock.mockResolvedValue(conflicts)
    previewCloudConflictsMock.mockResolvedValue(conflicts)
    previewMixedTransferConflictsMock.mockResolvedValue(conflicts)
    setClipboardPathsState('copy', [src])
    const deps = createDeps()
    const ops = useExplorerFileOps(deps)
    await ops.handlePasteOrMove(dest)
    expect(get(ops.conflictModalOpen)).toBe(true)
    setClipboardPathsState('cut', ['rclone://other/unrelated.txt'])
    const newer = get(clipboardState)
    deps.getCurrentPath = () => '/other/folder'
    await ops.resolveConflicts('overwrite')
    if (route === 'local') {
      expect(pasteClipboardCmdMock).toHaveBeenCalledWith(dest, 'overwrite', expect.any(String), { paths: [src], mode: 'copy' })
    } else if (route === 'cloud') {
      expect(copyCloudEntryMock).toHaveBeenCalledWith(src, `${dest}/a.txt`, expect.objectContaining({ overwrite: true }))
    } else {
      expect(copyMixedEntryToMock).toHaveBeenCalledWith(src, `${dest}/a.txt`, expect.objectContaining({ overwrite: true }))
    }
    expect(moveCloudEntryMock).not.toHaveBeenCalled()
    expect(moveMixedEntriesMock).not.toHaveBeenCalled()
    expect(get(clipboardState)).toBe(newer)
    expect(clearSystemClipboardMock).not.toHaveBeenCalled()
    ops.cancelConflicts()
  })

  it('copies input before asynchronous preview and rejects an overlapping drop', async () => {
    let finish!: (items: unknown[]) => void
    pasteClipboardPreviewMock.mockImplementationOnce(() => new Promise(resolve => { finish = resolve }))
    const ops = useExplorerFileOps(createDeps())
    const input: { paths: string[]; mode: 'copy' | 'cut' } = { paths: ['/tmp/original'], mode: 'copy' }
    const first = ops.handlePasteOrMove('/dest', input)
    input.paths[0] = '/tmp/changed'
    input.mode = 'cut'
    expect(await ops.handlePasteOrMove('/other', { paths: ['/tmp/other'], mode: 'cut' })).toBe(false)
    finish([])
    await first
    expect(pasteClipboardCmdMock).toHaveBeenCalledExactlyOnceWith('/dest', 'rename', expect.any(String), { paths: ['/tmp/original'], mode: 'copy' })
  })

  it('keeps the pending operation when a second drop arrives and retires it on cancel', async () => {
    pasteClipboardPreviewMock.mockResolvedValue([{ src: '/src/a', target: '/dest/a', is_dir: false }])
    const ops = useExplorerFileOps(createDeps())
    await ops.handlePasteOrMove('/dest', { paths: ['/src/a'], mode: 'copy' })
    expect(await ops.handlePasteOrMove('/other', { paths: ['/src/b'], mode: 'cut' })).toBe(false)
    expect(pasteClipboardPreviewMock).toHaveBeenCalledTimes(1)
    ops.cancelConflicts()
    await ops.resolveConflicts('overwrite')
    expect(pasteClipboardCmdMock).not.toHaveBeenCalled()
  })

  it('executes a conflict confirmation only once and preserves a newer clipboard', async () => {
    pasteClipboardPreviewMock.mockResolvedValue([{ src: '/src/a', target: '/dest/a', is_dir: false }])
    let finish!: () => void
    pasteClipboardCmdMock.mockImplementationOnce(() => new Promise<void>(resolve => { finish = resolve }))
    setClipboardPathsState('cut', ['/src/a'])
    const ops = useExplorerFileOps(createDeps())
    await ops.handlePasteOrMove('/dest')
    const first = ops.resolveConflicts('overwrite')
    await vi.waitFor(() => expect(pasteClipboardCmdMock).toHaveBeenCalledTimes(1))
    await ops.resolveConflicts('overwrite')
    setClipboardPathsState('cut', ['/src/a']) // Even the same paths can be a new clipboard operation.
    const newer = get(clipboardState)
    finish()
    await first
    expect(pasteClipboardCmdMock).toHaveBeenCalledExactlyOnceWith('/dest', 'overwrite', expect.any(String), { paths: ['/src/a'], mode: 'cut' })
    expect(get(clipboardState)).toBe(newer)
    expect(clearSystemClipboardMock).not.toHaveBeenCalled()
  })

  it('never falls back to an old clipboard for an empty explicit drop', async () => {
    setClipboardPathsState('cut', ['/tmp/old'])
    const ops = useExplorerFileOps(createDeps())
    expect(await ops.handlePasteOrMove('/dest', { paths: [], mode: 'copy' })).toBe(false)
    expect(pasteClipboardPreviewMock).not.toHaveBeenCalled()
    expect(pasteClipboardCmdMock).not.toHaveBeenCalled()
  })
})

describe('useExplorerFileOps local conflict preview', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    clearClipboardState()
    setClipboardCmdMock.mockResolvedValue(undefined)
    clearSystemClipboardMock.mockResolvedValue(undefined)
    pasteClipboardCmdMock.mockResolvedValue(undefined)
    pasteClipboardPreviewMock.mockResolvedValue([])
  })

  it('stays busy through asynchronous preview and a late backend failure', async () => {
    let resolvePreview!: (conflicts: never[]) => void
    let rejectPaste!: (error: Error) => void
    const preview = new Promise<never[]>(resolve => { resolvePreview = resolve })
    const paste = new Promise<void>((_, reject) => { rejectPaste = reject })
    pasteClipboardPreviewMock.mockReturnValueOnce(preview)
    pasteClipboardCmdMock.mockReturnValueOnce(paste)
    setClipboardPathsState('copy', ['/tmp/src/tree'])
    const deps = createDeps()
    deps.getCurrentPath = () => '/tmp/dest'
    const ops = useExplorerFileOps(deps)
    const pending = ops.pasteIntoCurrent()
    expect(get(ops.pasteBusy)).toBe(true)
    expect(await ops.pasteIntoCurrent()).toBe(false)
    await vi.waitFor(() => expect(pasteClipboardPreviewMock).toHaveBeenCalledTimes(1))
    expect(get(ops.pasteBusy)).toBe(true)
    resolvePreview([])
    await vi.waitFor(() => expect(pasteClipboardCmdMock).toHaveBeenCalledTimes(1))
    expect(get(ops.pasteBusy)).toBe(true)
    expect(activityApi.start).toHaveBeenCalledWith('Copying…', expect.any(String), expect.any(Function), { completeOnReply: true })
    rejectPaste(new Error('Late directory metadata failure'))
    expect(await pending).toBe(false)
    expect(deps.showToast).toHaveBeenCalledWith(expect.stringContaining('Late directory metadata failure'))
    expect(get(ops.pasteBusy)).toBe(false)
    expect(pasteClipboardCmdMock).toHaveBeenCalledTimes(1)
  })

  it('opens the local conflict modal when clipboard preview reports conflicts', async () => {
    setClipboardPathsState('copy', ['/tmp/src/report.txt'])
    pasteClipboardPreviewMock.mockResolvedValue([
      {
        src: '/tmp/src/report.txt',
        target: '/tmp/dest/report.txt',
        exists: true,
        is_dir: false,
      },
    ])

    const deps = createDeps()
    deps.getCurrentPath = () => '/tmp/dest'
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('/tmp/dest')

    expect(ok).toBe(false)
    expect(pasteClipboardPreviewMock).toHaveBeenCalledWith('/tmp/dest', {
      paths: ['/tmp/src/report.txt'], mode: 'copy',
    })
    expect(pasteClipboardCmdMock).not.toHaveBeenCalled()
    expect(get(fileOps.conflictModalOpen)).toBe(true)
    expect(get(fileOps.conflictList)).toEqual([
      {
        src: '/tmp/src/report.txt',
        target: '/tmp/dest/report.txt',
        exists: true,
        is_dir: false,
      },
    ])
  })

  it('resolves local conflict modal through the explicit overwrite policy', async () => {
    setClipboardPathsState('copy', ['/tmp/src/report.txt'])
    pasteClipboardPreviewMock.mockResolvedValue([
      {
        src: '/tmp/src/report.txt',
        target: '/tmp/dest/report.txt',
        exists: true,
        is_dir: false,
      },
    ])

    const deps = createDeps()
    deps.getCurrentPath = () => '/tmp/dest'
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('/tmp/dest')
    expect(ok).toBe(false)
    expect(get(fileOps.conflictModalOpen)).toBe(true)

    await fileOps.resolveConflicts('overwrite')

    expect(pasteClipboardCmdMock).toHaveBeenCalledWith(
      '/tmp/dest',
      'overwrite',
      expect.stringMatching(/^copy-progress-/),
      { paths: ['/tmp/src/report.txt'], mode: 'copy' },
    )
    expect(get(fileOps.conflictModalOpen)).toBe(false)
    expect(get(fileOps.conflictList)).toEqual([])
  })
})

describe('useExplorerFileOps cloud conflict preview', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    clearClipboardState()
    setClipboardCmdMock.mockResolvedValue(undefined)
    clearSystemClipboardMock.mockResolvedValue(undefined)
    pasteClipboardCmdMock.mockResolvedValue(undefined)
    pasteClipboardPreviewMock.mockResolvedValue([])
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'copy', paths: [] })
    previewCloudConflictsMock.mockResolvedValue([])
    previewMixedTransferConflictsMock.mockResolvedValue([])
    copyMixedEntriesMock.mockResolvedValue([])
    moveMixedEntriesMock.mockResolvedValue([])
    copyMixedEntryToMock.mockResolvedValue('')
    moveMixedEntryToMock.mockResolvedValue('')
    listCloudEntriesMock.mockResolvedValue([])
    listCloudRemotesMock.mockResolvedValue([])
    copyCloudEntryMock.mockResolvedValue(undefined)
    moveCloudEntryMock.mockResolvedValue(undefined)
  })

  it('copies a selected Drive ID into an ID-addressed folder with a human destination name', async () => {
    const src = 'rclone://Google//gdrive/sourceFolder~source/fileB~same.txt'
    const dest = 'rclone://Google//gdrive/destFolder~dest'
    setClipboardPathsState('copy', [src])
    listCloudRemotesMock.mockResolvedValue([{ id: 'Google', provider: 'gdrive' }])
    const ops = useExplorerFileOps(createDeps())
    expect(await ops.handlePasteOrMove(dest)).toBe(true)
    expect(copyCloudEntryMock).toHaveBeenCalledWith(src, `${dest}/~same.txt`, expect.anything())
    expect(copyCloudEntryMock).toHaveBeenCalledOnce()
  })

  it('uses cloud conflict preview for cloud-to-cloud paste and opens conflict modal', async () => {
    setClipboardPathsState('copy', ['rclone://work/src/report.txt'])
    previewCloudConflictsMock.mockResolvedValue([
      {
        src: 'rclone://work/src/report.txt',
        target: 'rclone://work/dest/report.txt',
        exists: true,
        isDir: false,
      },
    ])

    const deps = createDeps()
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('rclone://work/dest')

    expect(ok).toBe(false)
    expect(previewCloudConflictsMock).toHaveBeenCalledWith(
      ['rclone://work/src/report.txt'],
      'rclone://work/dest',
    )
    expect(pasteClipboardPreviewMock).not.toHaveBeenCalled()
    expect(get(fileOps.conflictModalOpen)).toBe(true)
    expect(get(fileOps.conflictList)).toEqual([
      {
        src: 'rclone://work/src/report.txt',
        target: 'rclone://work/dest/report.txt',
        is_dir: false,
      },
    ])
  })

  it('preserves directory conflict kind from cloud preview', async () => {
    setClipboardPathsState('copy', ['rclone://work/src/Folder'])
    previewCloudConflictsMock.mockResolvedValue([
      {
        src: 'rclone://work/src/Folder',
        target: 'rclone://work/dest/Folder',
        exists: true,
        isDir: true,
      },
    ])

    const deps = createDeps()
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('rclone://work/dest')

    expect(ok).toBe(false)
    expect(get(fileOps.conflictList)).toEqual([
      {
        src: 'rclone://work/src/Folder',
        target: 'rclone://work/dest/Folder',
        is_dir: true,
      },
    ])
  })

  it('uses mixed conflict preview for local-to-cloud paste and opens conflict modal', async () => {
    setClipboardPathsState('copy', ['/tmp/src/report.txt'])
    previewMixedTransferConflictsMock.mockResolvedValue([
      {
        src: '/tmp/src/report.txt',
        target: 'rclone://work/dest/report.txt',
        exists: true,
        isDir: false,
      },
    ])

    const deps = createDeps()
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('rclone://work/dest')

    expect(ok).toBe(false)
    expect(previewMixedTransferConflictsMock).toHaveBeenCalledWith(
      ['/tmp/src/report.txt'],
      'rclone://work/dest',
    )
    expect(previewCloudConflictsMock).not.toHaveBeenCalled()
    expect(pasteClipboardPreviewMock).not.toHaveBeenCalled()
    expect(get(fileOps.conflictModalOpen)).toBe(true)
    expect(get(fileOps.conflictList)).toEqual([
      {
        src: '/tmp/src/report.txt',
        target: 'rclone://work/dest/report.txt',
        is_dir: false,
      },
    ])
  })

  it('uses mixed conflict preview for cloud-to-local paste and opens conflict modal', async () => {
    setClipboardPathsState('copy', ['rclone://work/src/report.txt'])
    previewMixedTransferConflictsMock.mockResolvedValue([
      {
        src: 'rclone://work/src/report.txt',
        target: '/tmp/dest/report.txt',
        exists: true,
        isDir: false,
      },
    ])

    const deps = createDeps()
    deps.getCurrentPath = () => '/tmp/dest'
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('/tmp/dest')

    expect(ok).toBe(false)
    expect(previewMixedTransferConflictsMock).toHaveBeenCalledWith(
      ['rclone://work/src/report.txt'],
      '/tmp/dest',
    )
    expect(previewCloudConflictsMock).not.toHaveBeenCalled()
    expect(pasteClipboardPreviewMock).not.toHaveBeenCalled()
    expect(get(fileOps.conflictModalOpen)).toBe(true)
  })

  it('auto-renames on self-paste conflict in cloud and avoids local clipboard helpers', async () => {
    setClipboardPathsState('copy', ['rclone://work/src/report.txt'])
    previewCloudConflictsMock.mockResolvedValue([
      {
        src: 'rclone://work/src/report.txt',
        target: 'rclone://work/src/report.txt',
        exists: true,
        isDir: false,
      },
    ])
    listCloudEntriesMock.mockResolvedValue([{ name: 'report.txt', path: '', kind: 'file' }])

    const deps = createDeps()
    deps.getCurrentPath = () => 'rclone://work/src'
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('rclone://work/src')

    expect(ok).toBe(true)
    expect(copyCloudEntryMock).toHaveBeenCalledWith(
      'rclone://work/src/report.txt',
      'rclone://work/src/report-1.txt',
      expect.objectContaining({ overwrite: false, prechecked: false }),
    )
    expect(previewCloudConflictsMock).toHaveBeenCalled()
    expect(pasteClipboardPreviewMock).not.toHaveBeenCalled()
    expect(pasteClipboardCmdMock).not.toHaveBeenCalled()
  })

  it('treats OneDrive cloud rename-on-conflict set as case-insensitive', async () => {
    setClipboardPathsState('copy', ['rclone://work/src/report.txt'])
    previewCloudConflictsMock.mockResolvedValue([
      {
        src: 'rclone://work/src/report.txt',
        target: 'rclone://work/src/report.txt',
        exists: true,
        isDir: false,
      },
    ])
    listCloudEntriesMock.mockResolvedValue([{ name: 'Report.txt', path: '', kind: 'file' }])
    listCloudRemotesMock.mockResolvedValue([
      {
        id: 'work',
        label: 'work (OneDrive)',
        provider: 'onedrive',
        rootPath: 'rclone://work',
        capabilities: {
          canList: true,
          canMkdir: true,
          canDelete: true,
          canRename: true,
          canMove: true,
          canCopy: true,
          canTrash: false,
          canUndo: false,
          canPermissions: false,
        },
      },
    ])

    const deps = createDeps()
    deps.getCurrentPath = () => 'rclone://work/src'
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('rclone://work/src')

    expect(ok).toBe(true)
    expect(copyCloudEntryMock).toHaveBeenCalledWith(
      'rclone://work/src/report.txt',
      'rclone://work/src/report-1.txt',
      expect.objectContaining({ overwrite: false, prechecked: false }),
    )
  })

  it('pastes its own cloud selection into a cloud folder without the local clipboard backend', async () => {
    setClipboardPathsState('copy', ['rclone://work/src/report.txt'])
    previewCloudConflictsMock.mockResolvedValue([])
    listCloudEntriesMock.mockResolvedValue([])

    const deps = createDeps()
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.pasteIntoCurrent()

    expect(ok).toBe(true)
    expect(setClipboardCmdMock).not.toHaveBeenCalled()
    expect(pasteClipboardPreviewMock).not.toHaveBeenCalled()
    expect(pasteClipboardCmdMock).not.toHaveBeenCalled()
    expect(copyCloudEntryMock).toHaveBeenCalledWith(
      'rclone://work/src/report.txt',
      'rclone://work/dest/report.txt',
      expect.objectContaining({ overwrite: false, prechecked: false }),
    )
  })

  it('treats cloud paste as successful when refresh fails and shows refresh hint', async () => {
    vi.useFakeTimers()
    try {
      setClipboardPathsState('copy', ['rclone://work/src/report.txt'])
      previewCloudConflictsMock.mockResolvedValue([])
      listCloudEntriesMock.mockResolvedValue([])

      const deps = createDeps()
      deps.reloadCurrent = vi.fn(async () => {
        throw new Error('Cloud operation timed out')
      })
      const fileOps = useExplorerFileOps(deps)

      const ok = await fileOps.pasteIntoCurrent()

      expect(ok).toBe(true)
      expect(copyCloudEntryMock).toHaveBeenCalledWith(
        'rclone://work/src/report.txt',
        'rclone://work/dest/report.txt',
        expect.objectContaining({ overwrite: false, prechecked: false }),
      )

      await vi.advanceTimersByTimeAsync(250)
      await Promise.resolve()

      expect(deps.showToast).toHaveBeenCalledWith(
        'Paste completed, but refresh took too long. Press F5 to refresh.',
        3500,
      )
      const toastCalls = (deps.showToast as unknown as { mock: { calls: unknown[][] } }).mock.calls
      expect(toastCalls.some((args) => String(args[0] ?? '').startsWith('Paste failed:'))).toBe(
        false,
      )
    } finally {
      vi.useRealTimers()
    }
  })

  it('coalesces cloud refresh requests for repeated paste into the same folder', async () => {
    vi.useFakeTimers()
    try {
      setClipboardPathsState('copy', ['rclone://work/src/report.txt'])
      previewCloudConflictsMock.mockResolvedValue([])
      listCloudEntriesMock.mockResolvedValue([])

      const deps = createDeps()
      deps.reloadCurrent = vi.fn(async () => {})
      const fileOps = useExplorerFileOps(deps)

      const first = await fileOps.pasteIntoCurrent()
      const second = await fileOps.pasteIntoCurrent()

      expect(first).toBe(true)
      expect(second).toBe(true)
      expect(deps.reloadCurrent).not.toHaveBeenCalled()

      await vi.advanceTimersByTimeAsync(250)
      await Promise.resolve()

      expect(deps.reloadCurrent).toHaveBeenCalledTimes(1)
    } finally {
      vi.useRealTimers()
    }
  })

  it('shows Moving… activity label for cloud cut paste', async () => {
    setClipboardPathsState('cut', ['rclone://work/src/report.txt'])
    previewCloudConflictsMock.mockResolvedValue([])
    listCloudEntriesMock.mockResolvedValue([])

    const deps = createDeps()
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('rclone://work/dest')

    expect(ok).toBe(true)
    expect(moveCloudEntryMock).toHaveBeenCalledWith(
      'rclone://work/src/report.txt',
      'rclone://work/dest/report.txt',
      expect.objectContaining({ overwrite: false, prechecked: false }),
    )
    expect(activityApi.start).toHaveBeenCalledWith(
      'Moving…',
      expect.stringMatching(/^cloud-cut-/),
      expect.any(Function),
      { completeOnReply: true },
    )
  })

  it('executes local-to-cloud copy via explicit mixed target command', async () => {
    setClipboardPathsState('copy', ['/tmp/src/report.txt'])
    previewMixedTransferConflictsMock.mockResolvedValue([])

    const deps = createDeps()
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('rclone://work/dest')

    expect(ok).toBe(true)
    expect(copyMixedEntryToMock).toHaveBeenCalledWith(
      '/tmp/src/report.txt',
      'rclone://work/dest/report.txt',
      expect.objectContaining({ overwrite: false, prechecked: false }),
    )
    expect(activityApi.start).toHaveBeenCalledWith(
      'Copying…',
      expect.stringMatching(/^mixed-copy-/),
      expect.any(Function),
      { completeOnReply: true },
    )
    expect(deps.reloadCurrent).not.toHaveBeenCalled()
  })

  it('executes cloud-to-local move via explicit mixed target command and clears cut clipboard state', async () => {
    setClipboardPathsState('cut', ['rclone://work/src/report.txt'])
    previewMixedTransferConflictsMock.mockResolvedValue([])

    const deps = createDeps()
    deps.getCurrentPath = () => '/tmp/dest'
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('/tmp/dest')

    expect(ok).toBe(true)
    expect(moveMixedEntryToMock).toHaveBeenCalledWith(
      'rclone://work/src/report.txt',
      '/tmp/dest/report.txt',
      expect.objectContaining({ overwrite: false, prechecked: false }),
    )
    expect(activityApi.start).toHaveBeenCalledWith(
      'Moving…',
      expect.stringMatching(/^mixed-cut-/),
      expect.any(Function),
      { completeOnReply: true },
    )
    expect(deps.reloadCurrent).toHaveBeenCalledTimes(1)
    expect(get(clipboardState).mode).toBe('copy')
    expect(Array.from(get(clipboardState).paths)).toEqual([])
  })

  it('treats cloud-to-local refresh failure as soft failure after mixed write succeeds', async () => {
    setClipboardPathsState('copy', ['rclone://work/src/report.txt'])
    previewMixedTransferConflictsMock.mockResolvedValue([])

    const deps = createDeps()
    deps.getCurrentPath = () => '/tmp/dest'
    deps.reloadCurrent = vi.fn(async () => {
      throw new Error('refresh failed')
    })
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('/tmp/dest')

    expect(ok).toBe(true)
    expect(copyMixedEntryToMock).toHaveBeenCalledWith(
      'rclone://work/src/report.txt',
      '/tmp/dest/report.txt',
      expect.objectContaining({ overwrite: false, prechecked: false }),
    )
    expect(deps.showToast).toHaveBeenCalledWith(
      'Paste completed, but refresh failed. Press F5 to refresh.',
      3500,
    )
  })

  it('refreshes cloud view after mixed local-to-cloud failure to reconcile partial writes', async () => {
    vi.useFakeTimers()
    try {
      setClipboardPathsState('copy', ['/tmp/src/a.txt', '/tmp/src/b.txt'])
      previewMixedTransferConflictsMock.mockResolvedValue([])
      copyMixedEntryToMock
        .mockResolvedValueOnce('rclone://work/dest/a.txt')
        .mockRejectedValueOnce(new Error('second source failed'))

      const deps = createDeps()
      deps.reloadCurrent = vi.fn(async () => {})
      const fileOps = useExplorerFileOps(deps)

      const ok = await fileOps.handlePasteOrMove('rclone://work/dest')

      expect(ok).toBe(false)
      await vi.advanceTimersByTimeAsync(250)
      await Promise.resolve()
      expect(deps.reloadCurrent).toHaveBeenCalledTimes(1)
      expect(deps.showToast).toHaveBeenCalledWith('Paste failed: second source failed. 1 completed, 0 skipped, 1 failed, 0 not attempted.', 5000)
    } finally {
      vi.useRealTimers()
    }
  })

  it('attempts local refresh after mixed cloud-to-local failure to reconcile partial writes', async () => {
    setClipboardPathsState('cut', ['rclone://work/src/a.txt', 'rclone://work/src/b.txt'])
    previewMixedTransferConflictsMock.mockResolvedValue([])
    moveMixedEntryToMock
      .mockResolvedValueOnce('/tmp/dest/a.txt')
      .mockRejectedValueOnce(new Error('second source failed'))

    const deps = createDeps()
    deps.getCurrentPath = () => '/tmp/dest'
    deps.reloadCurrent = vi.fn(async () => {})
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('/tmp/dest')

    expect(ok).toBe(false)
    expect(deps.reloadCurrent).toHaveBeenCalledTimes(1)
    expect(deps.showToast).toHaveBeenCalledWith('Paste failed: second source failed. 1 completed, 0 skipped, 1 failed, 0 not attempted.', 5000)
  })

  it('resolves mixed local-to-cloud rename-on-conflict by retrying explicit target candidates', async () => {
    setClipboardPathsState('copy', ['/tmp/src/report.txt'])
    previewMixedTransferConflictsMock.mockResolvedValue([
      {
        src: '/tmp/src/report.txt',
        target: 'rclone://work/dest/report.txt',
        exists: true,
        isDir: false,
      },
    ])
    copyMixedEntryToMock
      .mockRejectedValueOnce({ code: 'destination_exists', message: 'exists' })
      .mockResolvedValueOnce('rclone://work/dest/report-1.txt')

    const deps = createDeps()
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('rclone://work/dest')
    expect(ok).toBe(false)
    expect(get(fileOps.conflictModalOpen)).toBe(true)

    await fileOps.resolveConflicts('rename')

    expect(copyMixedEntriesMock).not.toHaveBeenCalled()
    expect(copyMixedEntryToMock).toHaveBeenNthCalledWith(
      1,
      '/tmp/src/report.txt',
      'rclone://work/dest/report.txt',
      expect.objectContaining({
        overwrite: false,
        prechecked: false,
      }),
    )
    expect(copyMixedEntryToMock).toHaveBeenNthCalledWith(
      2,
      '/tmp/src/report.txt',
      'rclone://work/dest/report-1.txt',
      expect.objectContaining({ overwrite: false, prechecked: false }),
    )
  })

  it('resolves mixed cloud-to-local rename-on-conflict for move by retrying target candidates', async () => {
    setClipboardPathsState('cut', ['rclone://work/src/report.txt'])
    previewMixedTransferConflictsMock.mockResolvedValue([
      {
        src: 'rclone://work/src/report.txt',
        target: '/tmp/dest/report.txt',
        exists: true,
        isDir: false,
      },
    ])
    moveMixedEntryToMock
      .mockRejectedValueOnce({ code: 'destination_exists', message: 'exists' })
      .mockResolvedValueOnce('/tmp/dest/report-1.txt')

    const deps = createDeps()
    deps.getCurrentPath = () => '/tmp/dest'
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('/tmp/dest')
    expect(ok).toBe(false)
    expect(get(fileOps.conflictModalOpen)).toBe(true)

    await fileOps.resolveConflicts('rename')

    expect(moveMixedEntriesMock).not.toHaveBeenCalled()
    expect(moveMixedEntryToMock).toHaveBeenNthCalledWith(
      1,
      'rclone://work/src/report.txt',
      '/tmp/dest/report.txt',
      expect.objectContaining({ overwrite: false, prechecked: false }),
    )
    expect(moveMixedEntryToMock).toHaveBeenNthCalledWith(
      2,
      'rclone://work/src/report.txt',
      '/tmp/dest/report-1.txt',
      expect.objectContaining({ overwrite: false, prechecked: false }),
    )
  })

  it('avoids same-target overwrite when mixed cloud-to-local rename processes duplicate source leaf names', async () => {
    setClipboardPathsState('copy', [
      'rclone://work/srcA/report.txt',
      'rclone://work/srcB/report.txt',
    ])
    previewMixedTransferConflictsMock.mockResolvedValue([])
    copyMixedEntryToMock.mockResolvedValue('/tmp/dest/report.txt')

    const deps = createDeps()
    deps.getCurrentPath = () => '/tmp/dest'
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('/tmp/dest')

    expect(ok).toBe(true)
    expect(copyMixedEntryToMock).toHaveBeenNthCalledWith(
      1,
      'rclone://work/srcA/report.txt',
      '/tmp/dest/report.txt',
      expect.objectContaining({ overwrite: false, prechecked: false }),
    )
    expect(copyMixedEntryToMock).toHaveBeenNthCalledWith(
      2,
      'rclone://work/srcB/report.txt',
      '/tmp/dest/report-1.txt',
      expect.objectContaining({ overwrite: false, prechecked: false }),
    )
  })

  it('shows Moving… activity label for local cut paste', async () => {
    setClipboardPathsState('cut', ['/tmp/src/report.txt'])
    pasteClipboardPreviewMock.mockResolvedValue([])

    const deps = createDeps()
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('/tmp/dest')

    expect(ok).toBe(true)
    expect(pasteClipboardCmdMock).toHaveBeenCalledWith(
      '/tmp/dest',
      'rename',
      expect.stringMatching(/^cut-progress-/),
      { paths: ['/tmp/src/report.txt'], mode: 'cut' },
    )
    expect(activityApi.start).toHaveBeenCalledWith(
      'Moving…',
      expect.stringMatching(/^cut-progress-/),
      expect.any(Function),
      { completeOnReply: true },
    )
  })

  it('clears cut clipboard state after successful move via handlePasteOrMove', async () => {
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'cut', paths: ['/tmp/src/report.txt'] })
    setClipboardPathsState('cut', ['/tmp/src/report.txt'])
    await writeSystemClipboard(['/tmp/src/report.txt'], 'cut')
    await settleSystemClipboardWritesForTests()
    pasteClipboardPreviewMock.mockResolvedValue([])

    const deps = createDeps()
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.handlePasteOrMove('/tmp/dest')

    expect(ok).toBe(true)
    expect(get(clipboardState).mode).toBe('copy')
    expect(Array.from(get(clipboardState).paths)).toEqual([])
    expect(setClipboardCmdMock).not.toHaveBeenCalled()
    expect(clearSystemClipboardMock).toHaveBeenCalled()
  })

  it('prefers its own cut when nothing shows that the desktop clipboard is newer', async () => {
    setClipboardPathsState('cut', ['/tmp/src/report.txt'])
    getSystemClipboardPathsMock.mockResolvedValue({
      mode: 'copy',
      paths: ['/tmp/other/file.txt'],
    })
    pasteClipboardPreviewMock.mockResolvedValue([])

    const deps = createDeps()
    deps.getCurrentPath = () => '/tmp/dest'
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.pasteIntoCurrent()

    expect(ok).toBe(true)
    expect(setClipboardCmdMock).not.toHaveBeenCalled()
    expect(pasteClipboardCmdMock).toHaveBeenCalledWith(
      '/tmp/dest',
      'rename',
      expect.stringMatching(/^cut-progress-/),
      { paths: ['/tmp/src/report.txt'], mode: 'cut' },
    )
    expect(activityApi.start).toHaveBeenCalledWith(
      'Moving…',
      expect.stringMatching(/^cut-progress-/),
      expect.any(Function),
      { completeOnReply: true },
    )
  })

  it('prefers its own copy when nothing shows that the desktop clipboard is newer', async () => {
    setClipboardPathsState('copy', ['/tmp/src/report.txt'])
    getSystemClipboardPathsMock.mockResolvedValue({
      mode: 'cut',
      paths: ['/tmp/other/file.txt'],
    })
    pasteClipboardPreviewMock.mockResolvedValue([])

    const deps = createDeps()
    deps.getCurrentPath = () => '/tmp/dest'
    const fileOps = useExplorerFileOps(deps)

    const ok = await fileOps.pasteIntoCurrent()

    expect(ok).toBe(true)
    expect(setClipboardCmdMock).not.toHaveBeenCalled()
    expect(pasteClipboardCmdMock).toHaveBeenCalledWith(
      '/tmp/dest',
      'rename',
      expect.stringMatching(/^copy-progress-/),
      { paths: ['/tmp/src/report.txt'], mode: 'copy' },
    )
    expect(activityApi.start).toHaveBeenCalledWith(
      'Copying…',
      expect.stringMatching(/^copy-progress-/),
      expect.any(Function),
      { completeOnReply: true },
    )
  })
})

describe('conflict skip preserves immutable inputs and remaining cut sources', () => {
  beforeEach(() => {
    vi.clearAllMocks(); clearClipboardState()
    for (const mock of [pasteClipboardPreviewMock, previewCloudConflictsMock, previewMixedTransferConflictsMock,
      pasteClipboardCmdMock, copyCloudEntryMock, moveCloudEntryMock, copyMixedEntryToMock, moveMixedEntryToMock,
      listCloudEntriesMock, listCloudRemotesMock, clearSystemClipboardMock]) mock.mockReset()
    listCloudEntriesMock.mockResolvedValue([]); listCloudRemotesMock.mockResolvedValue([])
    pasteClipboardCmdMock.mockResolvedValue([]); copyCloudEntryMock.mockResolvedValue(undefined)
    moveCloudEntryMock.mockResolvedValue(undefined); copyMixedEntryToMock.mockResolvedValue(undefined)
    moveMixedEntryToMock.mockResolvedValue(undefined); clearSystemClipboardMock.mockResolvedValue(undefined)
  })

  it.each(['local', 'cloud', 'mixed'] as const)('skips only conflicting roots on %s and transfers the fresh root', async route => {
    const src = route === 'cloud' ? 'rclone://work/src' : '/src'
    const dest = route === 'local' ? '/dest' : 'rclone://work/dest'
    const deps = createDeps(); deps.getCurrentPath = () => dest
    setClipboardPathsState('copy', [`${src}/blocked`, `${src}/fresh`])
    const preview = { src: `${src}/blocked`, target: `${dest}/blocked`, is_dir: true, isDir: true }
    pasteClipboardPreviewMock.mockResolvedValue([preview]); previewCloudConflictsMock.mockResolvedValue([preview])
    previewMixedTransferConflictsMock.mockResolvedValue([preview])
    const ops = useExplorerFileOps(deps)
    await ops.handlePasteOrMove(dest); await ops.resolveConflicts('skip')
    const mock = route === 'local' ? pasteClipboardCmdMock : route === 'cloud' ? copyCloudEntryMock : copyMixedEntryToMock
    expect(mock).toHaveBeenCalledTimes(1)
    if (route === 'local') expect(mock).toHaveBeenCalledWith(dest, 'rename', expect.any(String), { mode: 'copy', paths: [`${src}/fresh`] })
    else expect(mock).toHaveBeenCalledWith(`${src}/fresh`, `${dest}/fresh`, expect.objectContaining({ overwrite: false }))
    expect(deps.showToast).toHaveBeenCalledWith('Skipped 1 conflicting item')
    expect(get(ops.conflictModalOpen)).toBe(false)
    expect([...get(clipboardState).paths]).toEqual([`${src}/blocked`, `${src}/fresh`])
  })

  it('keeps skipped cut sources on the clipboard and never clears a newer selection', async () => {
    for (const newer of [false, true]) {
      vi.clearAllMocks()
      const deps = createDeps(); deps.getCurrentPath = () => '/dest'
      const select = async (mode: 'copy' | 'cut', paths: string[]) => {
        setClipboardPathsState(mode, paths)
        getSystemClipboardPathsMock.mockResolvedValue({ mode, paths })
        await writeSystemClipboard(paths, mode)
        await settleSystemClipboardWritesForTests()
      }
      await select('cut', ['/src/blocked', '/src/fresh'])
      pasteClipboardPreviewMock.mockResolvedValue([{ src: '/src/blocked', target: '/dest/blocked', is_dir: true }])
      pasteClipboardCmdMock.mockImplementationOnce(async () => { if (newer) await select('copy', ['/new/selection']); return [] })
      const ops = useExplorerFileOps(deps)
      await ops.handlePasteOrMove('/dest'); await ops.resolveConflicts('skip')
      expect([...get(clipboardState).paths]).toEqual(newer ? ['/new/selection'] : ['/src/blocked'])
      expect(clearSystemClipboardMock).toHaveBeenCalledTimes(newer ? 0 : 1)
    }
  })

  it('does not start a transfer or consume the cut clipboard when every root is skipped', async () => {
    const deps = createDeps(); deps.getCurrentPath = () => '/dest'
    setClipboardPathsState('cut', ['/src/blocked'])
    pasteClipboardPreviewMock.mockResolvedValue([{ src: '/src/blocked', target: '/dest/blocked', is_dir: false }])
    const ops = useExplorerFileOps(deps)
    await ops.handlePasteOrMove('/dest'); await ops.resolveConflicts('skip')
    expect(pasteClipboardCmdMock).not.toHaveBeenCalled(); expect(deps.activityApi.start).not.toHaveBeenCalled()
    expect([...get(clipboardState).paths]).toEqual(['/src/blocked'])
    expect(deps.showToast).toHaveBeenCalledWith('Skipped 1 conflicting item')
  })

  it.each(['cloud', 'mixed'] as const)('never replaces one moved item with a same-named item of the same paste (%s)', async route => {
    const root = route === 'cloud' ? 'rclone://work' : '/home/u'
    const sources = [`${root}/2024/IMG_1.jpg`, `${root}/2025/IMG_1.jpg`]
    const target = 'rclone://work/dest/IMG_1.jpg'
    const preview = sources.map(src => ({ src, target, exists: true, isDir: false }))
    previewCloudConflictsMock.mockResolvedValue(preview); previewMixedTransferConflictsMock.mockResolvedValue(preview)
    setClipboardPathsState('cut', sources)
    const ops = useExplorerFileOps(createDeps())
    await ops.handlePasteOrMove('rclone://work/dest'); await ops.resolveConflicts('overwrite')
    const writes = [...moveCloudEntryMock.mock.calls, ...moveMixedEntryToMock.mock.calls]
    expect(writes.filter(([, dst, opts]) => dst === target && opts.overwrite).length).toBeLessThanOrEqual(1)
  })
})

describe('same name twice in one paste', () => {
  const dest = 'rclone://work/dest'
  const provider = (kind: string) => listCloudRemotesMock.mockResolvedValue([{ id: 'work', provider: kind }])
  /** Pastes with Overwrite after a dialog that lists every source, and returns the writes. */
  const overwrite = async (sources: string[], target: string, writer: typeof moveCloudEntryMock, mode: 'copy' | 'cut' = 'cut') => {
    const preview = sources.map(src => ({ src, target: `${target}/${src.split('/').at(-1)}`, isDir: false, is_dir: false }))
    previewCloudConflictsMock.mockResolvedValue(preview); previewMixedTransferConflictsMock.mockResolvedValue(preview)
    setClipboardPathsState(mode, sources)
    const deps = createDeps(); deps.getCurrentPath = () => target
    const ops = useExplorerFileOps(deps)
    await ops.handlePasteOrMove(target); await ops.resolveConflicts('overwrite')
    return writer.mock.calls.map(([src, dst, options]) => [src, dst.slice(target.length + 1), options.overwrite])
  }

  beforeEach(() => {
    vi.clearAllMocks(); clearClipboardState()
    for (const mock of [pasteClipboardPreviewMock, previewCloudConflictsMock, previewMixedTransferConflictsMock,
      pasteClipboardCmdMock, moveCloudEntryMock, moveMixedEntryToMock, copyCloudEntryMock, copyMixedEntryToMock,
      listCloudEntriesMock, listCloudRemotesMock]) mock.mockReset().mockResolvedValue(undefined)
    listCloudEntriesMock.mockResolvedValue([]); listCloudRemotesMock.mockResolvedValue([])
  })

  it('replaces what was there and numbers the later item, past names that are taken', async () => {
    const sources = ['a/IMG.jpg', 'b/IMG.jpg', 'c/IMG.jpg', 'c/IMG-2.jpg'].map(path => `rclone://work/${path}`)
    listCloudEntriesMock.mockResolvedValue([{ name: 'IMG.jpg' }, { name: 'IMG-1.jpg' }])
    provider('gdrive')
    expect(await overwrite(sources, dest, moveCloudEntryMock)).toEqual([
      [sources[0], 'IMG.jpg', true],
      [sources[1], 'IMG-2.jpg', false], // IMG-1.jpg is not part of the paste, so it stays.
      [sources[2], 'IMG-3.jpg', false],
      [sources[3], 'IMG-2-1.jpg', false],
    ])
  })

  it.each([
    ['its path', `${dest}/a.txt`],
    ['a Google Drive address', 'rclone://work//gdrive/F1~dest/X1~a.txt'],
  ])('does not replace an item of the destination, given by %s, that the same paste copies', async (_form, own) => {
    const sources = ['rclone://work/other/a.txt', own, 'rclone://work/other/b.txt']
    listCloudEntriesMock.mockResolvedValue([{ name: 'b.txt' }]) // A listing can be older than the item.
    provider('gdrive')
    expect(await overwrite(sources, dest, copyCloudEntryMock, 'copy')).toEqual([
      [sources[0], 'a-1.txt', false], [own, 'a-2.txt', false], [sources[2], 'b.txt', true],
    ])
  })

  it('counts names that differ only in case as the same on OneDrive, but not on Google Drive', async () => {
    const sources = ['/home/u/a/Report.txt', '/home/u/b/report.txt']
    provider('onedrive')
    expect(await overwrite(sources, dest, moveMixedEntryToMock)).toEqual([
      [sources[0], 'Report.txt', true], [sources[1], 'report-1.txt', false],
    ])
    moveMixedEntryToMock.mockClear()
    provider('gdrive')
    expect(await overwrite(sources, dest, moveMixedEntryToMock)).toEqual([
      [sources[0], 'Report.txt', true], [sources[1], 'report.txt', true],
    ])
  })

  it('never overwrites a case variant where it may be the same file', async () => {
    const sources = ['rclone://work/a/Report.txt', 'rclone://work/b/report.txt']
    // A case-sensitive disk has room for both names.
    expect(await overwrite(sources, '/mnt/disk', moveMixedEntryToMock)).toEqual([
      [sources[0], 'Report.txt', true], [sources[1], 'report.txt', false],
    ])
    // A FAT drive answers that the name is taken by what this paste wrote.
    moveMixedEntryToMock.mockReset().mockResolvedValueOnce('').mockRejectedValueOnce({ code: 'destination_exists', message: 'exists' })
    expect(await overwrite(sources, '/mnt/usb', moveMixedEntryToMock)).toEqual([
      [sources[0], 'Report.txt', true], [sources[1], 'report.txt', false], [sources[1], 'report-1.txt', false],
    ])
  })

  it('does not take the case rule of a provider from a failed lookup, and asks again', async () => {
    const sources = ['rclone://work/a/Report.txt', 'rclone://work/b/report.txt']
    listCloudRemotesMock.mockRejectedValue(new Error('rclone is starting'))
    expect((await overwrite(sources, dest, moveCloudEntryMock))[1]).toEqual([sources[1], 'report.txt', false])
    const lookups = listCloudRemotesMock.mock.calls.length
    previewCloudConflictsMock.mockResolvedValue([])
    const ops = useExplorerFileOps(createDeps())
    for (const src of ['x', 'y']) await ops.handlePasteOrMove(dest, { mode: 'copy', paths: [`rclone://work/${src}`] })
    expect(listCloudRemotesMock.mock.calls.length).toBe(lookups + 2)
  })

  it.each([
    ['local', '/src', '/dest', 'nextcloud', ['photo.jpg', 'photo.jpg']],
    ['OneDrive', 'rclone://work/src', dest, 'onedrive', ['Photo.jpg', 'photo.JPG']],
  ])('lists the later of two equal names in the dialog, and Skip keeps the first (%s)', async (_route, root, target, kind, names) => {
    provider(kind)
    const sources = [`${root}/a/${names[0]}`, `${root}/b/${names[1]}`, `${root}/b/notes.txt`]
    const known = { src: sources[2], target: `${target}/notes.txt`, is_dir: false }
    pasteClipboardPreviewMock.mockResolvedValue([known])
    previewCloudConflictsMock.mockResolvedValue([{ ...known, isDir: false }])
    const deps = createDeps(); deps.getCurrentPath = () => target
    const ops = useExplorerFileOps(deps)
    await ops.handlePasteOrMove(target, { mode: 'copy', paths: sources })
    expect(get(ops.conflictList)).toEqual([
      known, { src: sources[1], target: `${target}/${names[1]}`, is_dir: false, repeated: true },
    ])
    await ops.resolveConflicts('skip')
    expect(deps.showToast).toHaveBeenCalledWith('Skipped 2 conflicting items')
    if (root === '/src') expect(pasteClipboardCmdMock.mock.lastCall?.[3]).toEqual({ mode: 'copy', paths: [sources[0]] })
    else expect(copyCloudEntryMock.mock.calls.map(([src]) => src)).toEqual([sources[0]])
  })

  it('keeps both without a dialog when the destination has neither name', async () => {
    const sources = ['rclone://work/a/IMG.jpg', 'rclone://work/b/IMG.jpg']
    previewCloudConflictsMock.mockResolvedValue([])
    const ops = useExplorerFileOps(createDeps())
    expect(await ops.handlePasteOrMove(dest, { mode: 'copy', paths: sources })).toBe(true)
    expect(copyCloudEntryMock.mock.calls.map(([, dst]) => dst)).toEqual([`${dest}/IMG.jpg`, `${dest}/IMG-1.jpg`])
  })
})

describe('Skip and linked folders', () => {
  it('skips a file that was copied through a linked folder', async () => {
    vi.clearAllMocks(); clearClipboardState()
    // The preview resolves the link: /home/u/link -> /data/real.
    pasteClipboardPreviewMock.mockResolvedValue([{ src: '/data/real/a.txt', target: '/dest/a.txt', is_dir: false }])
    pasteClipboardCmdMock.mockResolvedValue([])
    const deps = createDeps(); deps.getCurrentPath = () => '/dest'
    const ops = useExplorerFileOps(deps)
    await ops.handlePasteOrMove('/dest', { mode: 'copy', paths: ['/home/u/link/a.txt', '/home/u/link/b.txt'] })
    expect(get(ops.conflictList)).toEqual([{ src: '/home/u/link/a.txt', target: '/dest/a.txt', is_dir: false }])
    await ops.resolveConflicts('skip')
    expect(pasteClipboardCmdMock.mock.lastCall?.[3]).toEqual({ mode: 'copy', paths: ['/home/u/link/b.txt'] })
  })
})

describe('Cancel during a paste', () => {
  beforeEach(() => {
    vi.clearAllMocks(); clearClipboardState()
    pasteClipboardPreviewMock.mockResolvedValue([])
    previewCloudConflictsMock.mockResolvedValue([]); previewMixedTransferConflictsMock.mockResolvedValue([])
    listCloudEntriesMock.mockResolvedValue([]); listCloudRemotesMock.mockResolvedValue([])
  })

  it.each([
    ['cloud', 'copy', 'rclone://work/src', 'rclone://work/dest', copyCloudEntryMock],
    ['cloud', 'cut', 'rclone://work/src', 'rclone://work/dest', moveCloudEntryMock],
    ['upload', 'copy', '/src', 'rclone://work/dest', copyMixedEntryToMock],
    ['upload', 'cut', '/src', 'rclone://work/dest', moveMixedEntryToMock],
    ['download', 'cut', 'rclone://work/src', '/dest', moveMixedEntryToMock],
  ] as const)('changes no further item on %s (%s) and says how many were done', async (_route, mode, root, target, writer) => {
    const sources = ['a', 'b', 'c'].map(name => `${root}/${name}`)
    writer.mockReset().mockImplementationOnce(async () => {
      // Lands too late to stop the item it was meant for.
      vi.mocked(activityApi.start).mock.calls[0][2]?.()
    })
    const deps = createDeps(); deps.getCurrentPath = () => target
    expect(await useExplorerFileOps(deps).handlePasteOrMove(target, { mode, paths: sources })).toBe(false)
    expect(writer.mock.calls.map(([src]) => src)).toEqual([sources[0]])
    expect(deps.showToast.mock.lastCall?.[0]).toBe('Paste failed: Transfer cancelled. 1 completed, 0 skipped, 0 failed, 2 not attempted.')
  })

  it('starts no local paste when Cancel comes before the command', async () => {
    vi.mocked(activityApi.start).mockImplementationOnce(async (_label, _event, onCancel) => { onCancel?.() })
    const deps = createDeps(); deps.getCurrentPath = () => '/dest'
    expect(await useExplorerFileOps(deps).handlePasteOrMove('/dest', { mode: 'cut', paths: ['/src/a'] })).toBe(false)
    expect(pasteClipboardCmdMock).not.toHaveBeenCalled()
    expect(deps.showToast).toHaveBeenCalledWith('Paste failed: Transfer cancelled')
  })
})

describe('numbered names', () => {
  const pasteBeside = async (name: string, dest: string) => {
    vi.clearAllMocks(); clearClipboardState()
    copyCloudEntryMock.mockResolvedValue(undefined); listCloudRemotesMock.mockResolvedValue([])
    previewCloudConflictsMock.mockResolvedValue([]); listCloudEntriesMock.mockResolvedValue([{ name }])
    await useExplorerFileOps(createDeps()).handlePasteOrMove(dest, { mode: 'copy', paths: [`rclone://work/src/${name}`] })
    return copyCloudEntryMock.mock.calls[0][1].slice(dest.length + 1) as string
  }
  const bytes = (name: string) => new TextEncoder().encode(name).length

  it('shortens a long name so that the number fits, and keeps the extension', async () => {
    const dest = 'rclone://work/dest'
    expect(await pasteBeside('archive.tar.gz', dest)).toBe('archive-1.tar.gz')
    expect(await pasteBeside('.hidden', dest)).toBe('.hidden-1')
    const ascii = await pasteBeside(`${'a'.repeat(248)}.tar.gz`, dest)
    expect(ascii).toBe(`${'a'.repeat(246)}-1.tar.gz`)
    expect(bytes(ascii)).toBe(255)
    const emoji = await pasteBeside(`${'😀'.repeat(62)}.xhtml`, dest) // 254 bytes
    expect(emoji).toBe(`${'😀'.repeat(61)}-1.xhtml`)
    expect(bytes(emoji)).toBeLessThanOrEqual(255)
  })

  it('does not shorten a longer name that the provider accepts more than needed', async () => {
    const name = `${'報'.repeat(200)}.txt` // 604 bytes, 204 characters
    expect(await pasteBeside(name, 'rclone://work/dest')).toBe(`${'報'.repeat(199)}-1.txt`)
  })
})

describe('unsafe paste and bounded unique names', () => {
  beforeEach(() => {
    vi.clearAllMocks(); clearClipboardState()
    for (const mock of [pasteClipboardPreviewMock, previewCloudConflictsMock, previewMixedTransferConflictsMock,
      pasteClipboardCmdMock, copyCloudEntryMock, moveCloudEntryMock, copyMixedEntryToMock, moveMixedEntryToMock,
      listCloudEntriesMock, listCloudRemotesMock]) mock.mockReset()
    listCloudEntriesMock.mockResolvedValue([]); listCloudRemotesMock.mockResolvedValue([])
    pasteClipboardPreviewMock.mockResolvedValue([]); previewCloudConflictsMock.mockResolvedValue([])
    previewMixedTransferConflictsMock.mockResolvedValue([])
  })
  it.each(['/same', 'rclone://work/same'])('rejects cut in the same parent before preview on %s', async dest => {
    const deps = createDeps(); deps.getCurrentPath = () => dest
    setClipboardPathsState('cut', [`${dest}/source`])
    const ops = useExplorerFileOps(deps); expect(await ops.handlePasteOrMove(dest)).toBe(false)
    expect(deps.showToast).toHaveBeenCalledWith('Paste failed: Source and destination are the same')
    expect(pasteClipboardPreviewMock).not.toHaveBeenCalled(); expect(previewCloudConflictsMock).not.toHaveBeenCalled()
    expect(deps.activityApi.start).not.toHaveBeenCalled(); expect([...get(clipboardState).paths]).toEqual([`${dest}/source`])
  })
  it('bounds exhausted cloud name reservation without dispatching a write', async () => {
    const deps = createDeps(); deps.getCurrentPath = () => 'rclone://work/dest'
    setClipboardPathsState('copy', ['rclone://work/src/a.txt'])
    listCloudEntriesMock.mockResolvedValue(Array.from({ length: 1000 }, (_, i) => ({ name: i ? `a-${i}.txt` : 'a.txt' })))
    const ops = useExplorerFileOps(deps); await ops.handlePasteOrMove('rclone://work/dest')
    expect(copyCloudEntryMock).not.toHaveBeenCalled()
    expect(deps.showToast.mock.lastCall?.[0]).toContain('No available unique name after 1000 candidates')
  })
  it('bounds cloud-to-local destination collisions and never retries an unknown write error', async () => {
    for (const collision of [true, false]) {
      vi.clearAllMocks(); copyMixedEntryToMock.mockReset()
      copyMixedEntryToMock.mockRejectedValue({ code: collision ? 'destination_exists' : 'io_error', message: 'failure' })
      const deps = createDeps(); deps.getCurrentPath = () => '/dest'
      setClipboardPathsState('copy', ['rclone://work/src/a.txt'])
      const ops = useExplorerFileOps(deps); await ops.handlePasteOrMove('/dest')
      expect(copyMixedEntryToMock).toHaveBeenCalledTimes(collision ? 1000 : 1)
      expect([...get(clipboardState).paths]).toEqual(['rclone://work/src/a.txt'])
    }
  })
})

describe('partial batch outcomes and reconciliation', () => {
  beforeEach(() => {
    vi.clearAllMocks(); clearClipboardState()
    for (const mock of [pasteClipboardPreviewMock, previewCloudConflictsMock, previewMixedTransferConflictsMock,
      pasteClipboardCmdMock, copyCloudEntryMock, moveCloudEntryMock, copyMixedEntryToMock, moveMixedEntryToMock,
      listCloudEntriesMock, listCloudRemotesMock, clearSystemClipboardMock]) mock.mockReset()
    listCloudEntriesMock.mockResolvedValue([]); listCloudRemotesMock.mockResolvedValue([])
    clearSystemClipboardMock.mockResolvedValue(undefined)
  })
  it.each(['cloud','mixed'] as const)('reports exact %s partial counts, retains cut sources and preserves both failures', async route => {
    for (const mode of ['copy','cut'] as const) {
      vi.clearAllMocks()
      const source=route==='cloud'?'rclone://work/source':'/source',dest='rclone://work/dest'
      const paths=['a-good.txt','b-failed.txt','c-after.txt','d-skipped.txt'].map(name=>`${source}/${name}`)
      const deps=createDeps();deps.getCurrentPath=()=>dest
      deps.reloadCurrent.mockRejectedValue(new Error('refresh failure'))
      vi.mocked(deps.activityApi.clearNow).mockImplementationOnce(() => { throw new Error('activity clearing failure') })
      vi.mocked(deps.activityApi.cleanup).mockRejectedValueOnce(new Error('listener cleanup failure'))
      setClipboardPathsState(mode,paths)
      const preview=[{src:paths[3],target:`${dest}/d-skipped.txt`,isDir:false}]
      previewCloudConflictsMock.mockResolvedValue(preview);previewMixedTransferConflictsMock.mockResolvedValue(preview)
      const writer=route==='cloud'?(mode==='cut'?moveCloudEntryMock:copyCloudEntryMock):(mode==='cut'?moveMixedEntryToMock:copyMixedEntryToMock)
      writer.mockReset();writer.mockImplementation(async(src:string)=>{if(src===paths[1]) throw {code:'io_error',message:'original read failure'}})
      const ops=useExplorerFileOps(deps);await ops.handlePasteOrMove(dest);await ops.resolveConflicts('skip')
      expect(writer.mock.calls.map(call=>call[0])).toEqual(paths.slice(0,2))
      expect([...get(clipboardState).paths]).toEqual(mode==='cut'?paths.slice(1):paths)
      expect(deps.showToast).toHaveBeenLastCalledWith(expect.stringContaining('original read failure'),5000)
      const message=deps.showToast.mock.lastCall?.[0] as string
      expect(message).toContain('failure. 1 completed, 1 skipped, 1 failed, 1 not attempted. Refresh also failed. Press F5')
      expect(message).not.toContain('listener cleanup failure');expect(message).not.toContain('activity clearing failure')
      expect(deps.reloadCurrent).toHaveBeenCalledOnce()
    }
  })
  it('adds skip counts to local rollback details without dropping the original or refresh error', async () => {
    const deps=createDeps();deps.getCurrentPath=()=>'/dest';deps.reloadCurrent.mockRejectedValue(new Error('refresh'))
    setClipboardPathsState('cut',['/source/good','/source/bad','/source/after','/source/skipped'])
    pasteClipboardPreviewMock.mockResolvedValue([{src:'/source/skipped',target:'/dest/skipped',is_dir:false}])
    pasteClipboardCmdMock.mockRejectedValue({code:'io_error',message:'original permission error',details:{completed:0,skipped:0,failed:1,notAttempted:1,rolledBack:1}})
    const ops=useExplorerFileOps(deps);await ops.handlePasteOrMove('/dest');await ops.resolveConflicts('skip')
    const message=deps.showToast.mock.lastCall?.[0] as string
    expect(message).toContain('original permission error');expect(message).toContain('0 completed, 1 skipped, 1 failed, 1 not attempted, 1 rolled back')
    expect(message).toContain('Refresh also failed');expect([...get(clipboardState).paths]).toHaveLength(4)
    expect(pasteClipboardCmdMock).toHaveBeenCalledOnce()
  })
  it('does not invent completed or rollback counts when rollback is uncertain', async () => {
    const deps=createDeps();deps.getCurrentPath=()=>'/dest';setClipboardPathsState('cut',['/source/good','/source/bad'])
    pasteClipboardPreviewMock.mockResolvedValue([])
    pasteClipboardCmdMock.mockRejectedValue({code:'rollback_failed',message:'copies retained',details:{completed:null,skipped:0,failed:1,notAttempted:0,rolledBack:null}})
    const ops=useExplorerFileOps(deps);await ops.handlePasteOrMove('/dest')
    expect(deps.showToast.mock.lastCall?.[0]).toContain('Unknown completed count')
    expect(deps.showToast.mock.lastCall?.[0]).toContain('unknown rollback count')
    expect([...get(clipboardState).paths]).toEqual(['/source/good','/source/bad'])
  })
})

describe('invalid batch metadata is not reported as completion evidence', () => {
  it.each([-1, 0.5, 9007199254740991])('rejects invalid counter %s and preserves the primary error', async completed => {
    vi.clearAllMocks();clearClipboardState()
    const deps=createDeps();deps.getCurrentPath=()=>'/dest';setClipboardPathsState('cut',['/source/file'])
    pasteClipboardPreviewMock.mockResolvedValue([])
    pasteClipboardCmdMock.mockRejectedValue({code:'io_error',message:'original failure',details:{completed,skipped:0,failed:1,notAttempted:0,rolledBack:0}})
    const ops=useExplorerFileOps(deps);await ops.handlePasteOrMove('/dest')
    expect(deps.showToast).toHaveBeenLastCalledWith('Paste failed: original failure')
    expect([...get(clipboardState).paths]).toEqual(['/source/file'])
  })
})

describe('desktop clipboard shared between Browsey instances', () => {
  const localDeps = () => {
    const deps = createDeps()
    deps.getCurrentPath = () => '/tmp/dest'
    return deps
  }
  const pastedInput = () => pasteClipboardCmdMock.mock.calls.at(-1)?.[3]

  beforeEach(() => {
    vi.clearAllMocks()
    clearClipboardState()
    setClipboardCmdMock.mockResolvedValue(undefined)
    pasteClipboardCmdMock.mockResolvedValue(undefined)
    pasteClipboardPreviewMock.mockResolvedValue([])
    copyPathsToSystemClipboardMock.mockResolvedValue(undefined)
  })

  it('pastes a newer copy from another instance instead of the previously imported one', async () => {
    const fileOps = useExplorerFileOps(localDeps())
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'copy', paths: ['/home/u/A.txt'] })
    expect(await fileOps.pasteIntoCurrent()).toBe(true)
    expect(pastedInput()).toEqual({ mode: 'copy', paths: ['/home/u/A.txt'] })

    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'copy', paths: ['/home/u/B.txt'] })
    expect(await fileOps.pasteIntoCurrent()).toBe(true)
    expect(setClipboardCmdMock).toHaveBeenLastCalledWith(['/home/u/B.txt'], 'copy')
    expect(pastedInput()).toEqual({ mode: 'copy', paths: ['/home/u/B.txt'] })
    expect(Array.from(get(clipboardState).paths)).toEqual(['/home/u/B.txt'])
  })

  it('repeats the same imported copy while the desktop clipboard is unchanged', async () => {
    const fileOps = useExplorerFileOps(localDeps())
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'copy', paths: ['/home/u/A.txt'] })
    await fileOps.pasteIntoCurrent()
    await fileOps.pasteIntoCurrent()
    expect(setClipboardCmdMock).toHaveBeenCalledTimes(1)
    expect(pasteClipboardCmdMock).toHaveBeenCalledTimes(2)
    expect(pastedInput()).toEqual({ mode: 'copy', paths: ['/home/u/A.txt'] })
  })

  it('takes a newer cut from another instance and keeps its mode', async () => {
    const fileOps = useExplorerFileOps(localDeps())
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'copy', paths: ['/home/u/A.txt'] })
    await fileOps.pasteIntoCurrent()
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'cut', paths: ['/home/u/B.txt'] })
    clearSystemClipboardMock.mockResolvedValue(undefined)
    expect(await fileOps.pasteIntoCurrent()).toBe(true)
    expect(pastedInput()).toEqual({ mode: 'cut', paths: ['/home/u/B.txt'] })
  })

  it('keeps its own copy when the desktop read-back uses a different path form', async () => {
    const fileOps = useExplorerFileOps(localDeps())
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'copy', paths: ['/real/B.txt'] })
    setClipboardPathsState('copy', ['/link/B.txt'])
    await writeSystemClipboard(['/link/B.txt'], 'copy')

    expect(await fileOps.pasteIntoCurrent()).toBe(true)
    expect(setClipboardCmdMock).not.toHaveBeenCalled()
    expect(pastedInput()).toEqual({ mode: 'copy', paths: ['/link/B.txt'] })
  })

  it('does not let a stale payload left by a failed desktop write replace its own copy', async () => {
    const fileOps = useExplorerFileOps(localDeps())
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'copy', paths: ['/home/u/A.txt'] })
    copyPathsToSystemClipboardMock.mockRejectedValueOnce(new Error('xclip not found'))
    setClipboardPathsState('copy', ['/home/u/B.txt'])
    await expect(writeSystemClipboard(['/home/u/B.txt'], 'copy')).rejects.toThrow('xclip not found')

    expect(await fileOps.pasteIntoCurrent()).toBe(true)
    expect(setClipboardCmdMock).not.toHaveBeenCalled()
    expect(pastedInput()).toEqual({ mode: 'copy', paths: ['/home/u/B.txt'] })
  })

  it('waits for its own pending desktop write before comparing', async () => {
    const fileOps = useExplorerFileOps(localDeps())
    let desktop = ''
    getSystemClipboardPathsMock.mockImplementation(async () => ({ mode: 'copy', paths: [desktop] }))
    copyPathsToSystemClipboardMock.mockImplementation(async (paths: string[]) => { desktop = paths[0] })
    await writeSystemClipboard(['/home/u/X.txt'], 'copy')
    await settleSystemClipboardWritesForTests()
    desktop = '/home/u/A.txt' // Copied in another instance afterwards.
    getSystemClipboardPathsMock.mockClear()

    let finishWrite: () => void = () => {}
    copyPathsToSystemClipboardMock.mockImplementationOnce((paths: string[]) => new Promise<void>((resolve) => {
      finishWrite = () => { desktop = paths[0]; resolve() }
    }))
    setClipboardPathsState('copy', ['/home/u/B.txt'])
    const write = writeSystemClipboard(['/home/u/B.txt'], 'copy')
    const paste = fileOps.pasteIntoCurrent()
    for (let i = 0; i < 5; i += 1) await Promise.resolve()
    expect(getSystemClipboardPathsMock).not.toHaveBeenCalled()
    finishWrite()
    await write

    expect(await paste).toBe(true)
    expect(setClipboardCmdMock).not.toHaveBeenCalled()
    expect(pastedInput()).toEqual({ mode: 'copy', paths: ['/home/u/B.txt'] })
  })

  it('stops instead of pasting the older selection when a foreign copy cannot be used', async () => {
    const deps = localDeps()
    const fileOps = useExplorerFileOps(deps)
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'copy', paths: ['/home/u/A.txt'] })
    await fileOps.pasteIntoCurrent()
    pasteClipboardCmdMock.mockClear()
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'copy', paths: ['/gone/B.txt'] })
    setClipboardCmdMock.mockRejectedValueOnce(new Error('Path is unavailable: /gone/B.txt'))

    expect(await fileOps.pasteIntoCurrent()).toBe(false)
    expect(pasteClipboardCmdMock).not.toHaveBeenCalled()
    expect(deps.showToast).toHaveBeenCalledWith('Paste failed: Path is unavailable: /gone/B.txt')
  })

  it('falls back to the internal clipboard when the desktop clipboard cannot be read', async () => {
    const deps = localDeps()
    const fileOps = useExplorerFileOps(deps)
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'copy', paths: ['/home/u/A.txt'] })
    await fileOps.pasteIntoCurrent()
    getSystemClipboardPathsMock.mockRejectedValue(new Error('wl-paste not found'))

    expect(await fileOps.pasteIntoCurrent()).toBe(true)
    expect(pastedInput()).toEqual({ mode: 'copy', paths: ['/home/u/A.txt'] })
    expect(deps.showToast).not.toHaveBeenCalledWith(expect.stringContaining('System clipboard'), expect.anything())
  })

  it('keeps the internal clipboard when the desktop clipboard holds text instead of files', async () => {
    const fileOps = useExplorerFileOps(localDeps())
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'copy', paths: ['/home/u/A.txt'] })
    await fileOps.pasteIntoCurrent()
    getSystemClipboardPathsMock.mockRejectedValue(new Error('No file paths found in system clipboard'))

    expect(await fileOps.pasteIntoCurrent()).toBe(true)
    expect(pastedInput()).toEqual({ mode: 'copy', paths: ['/home/u/A.txt'] })
  })

  it('pastes the newer desktop copy into a cloud folder instead of moving an older cut', async () => {
    const fileOps = useExplorerFileOps(createDeps()) // current folder: rclone://work/dest
    previewMixedTransferConflictsMock.mockResolvedValue([])
    listCloudEntriesMock.mockResolvedValue([]); listCloudRemotesMock.mockResolvedValue([])
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'cut', paths: ['/home/u/old.txt'] })
    setClipboardPathsState('cut', ['/home/u/old.txt'])
    await writeSystemClipboard(['/home/u/old.txt'], 'cut')
    await settleSystemClipboardWritesForTests()
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'copy', paths: ['/home/u/newer.txt'] })
    await fileOps.pasteIntoCurrent()
    expect(moveMixedEntryToMock).not.toHaveBeenCalled()
    expect(copyMixedEntryToMock).toHaveBeenCalledWith('/home/u/newer.txt', 'rclone://work/dest/newer.txt', expect.anything())
  })

  it('stops instead of pasting the older selection when the newer one cannot be read', async () => {
    const fileOps = useExplorerFileOps(localDeps())
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'copy', paths: ['/home/u/A.txt'] })
    await fileOps.pasteIntoCurrent()
    pasteClipboardCmdMock.mockClear()
    getSystemClipboardPathsMock.mockRejectedValue({ code: 'clipboard_read_failed', message: 'Clipboard selection is too large' })
    expect(await fileOps.pasteIntoCurrent()).toBe(false)
    expect(pasteClipboardCmdMock).not.toHaveBeenCalled()
  })

  it('leaves a newer desktop clipboard alone when a running cut paste finishes', async () => {
    const fileOps = useExplorerFileOps(localDeps())
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'cut', paths: ['/home/u/A.txt'] })
    clearSystemClipboardMock.mockResolvedValue(undefined)
    setClipboardPathsState('cut', ['/home/u/A.txt'])
    await writeSystemClipboard(['/home/u/A.txt'], 'cut')
    await settleSystemClipboardWritesForTests()
    let finishMove: () => void = () => {}
    pasteClipboardCmdMock.mockImplementationOnce(() => new Promise<void>((resolve) => { finishMove = resolve }))
    const paste = fileOps.pasteIntoCurrent()
    await vi.waitFor(() => expect(pasteClipboardCmdMock).toHaveBeenCalledTimes(1))
    getSystemClipboardPathsMock.mockRejectedValue(new Error('No file paths found in system clipboard'))
    finishMove()
    expect(await paste).toBe(true)
    expect(clearSystemClipboardMock).not.toHaveBeenCalled()
  })

  /** Selects in this window as the copy and cut actions do. */
  const select = async (mode: 'copy' | 'cut', paths: string[], desktop = paths) => {
    setClipboardPathsState(mode, paths)
    getSystemClipboardPathsMock.mockResolvedValue({ mode, paths: desktop })
    await writeSystemClipboard(paths, mode)
    await settleSystemClipboardWritesForTests()
  }

  it.each(['its own', 'an imported'])('clears the desktop clipboard once when %s cut has been moved', async origin => {
    clearSystemClipboardMock.mockResolvedValue(undefined)
    const fileOps = useExplorerFileOps(localDeps())
    if (origin === 'its own') await select('cut', ['/link/A.txt'], ['/real/A.txt'])
    else getSystemClipboardPathsMock.mockResolvedValue({ mode: 'cut', paths: ['/home/u/A.txt'] })
    expect(await fileOps.pasteIntoCurrent()).toBe(true)
    expect(clearSystemClipboardMock).toHaveBeenCalledOnce()
    expect(get(clipboardState).paths.size).toBe(0)
  })

  it('leaves the desktop clipboard alone after moving a cloud selection', async () => {
    const fileOps = useExplorerFileOps(createDeps())
    previewCloudConflictsMock.mockResolvedValue([]); listCloudEntriesMock.mockResolvedValue([])
    listCloudRemotesMock.mockResolvedValue([]); moveCloudEntryMock.mockResolvedValue(undefined)
    await select('cut', ['/home/u/earlier.txt'])
    setClipboardPathsState('cut', ['rclone://work/src/a.txt'])
    markSystemClipboardOlder()
    expect(await fileOps.pasteIntoCurrent()).toBe(true)
    expect(moveCloudEntryMock).toHaveBeenCalledWith('rclone://work/src/a.txt', 'rclone://work/dest/a.txt', expect.anything())
    expect(clearSystemClipboardMock).not.toHaveBeenCalled()
  })

  it.each([
    ['a local copy', 0], ['the same files again', 0], ['a cloud copy', 1],
  ])('clears only the moved cut when %s is made here during the move', async (what, clears) => {
    clearSystemClipboardMock.mockResolvedValue(undefined)
    const fileOps = useExplorerFileOps(localDeps())
    await select('cut', ['/home/u/A.txt'])
    pasteClipboardCmdMock.mockImplementationOnce(async () => {
      if (what === 'a local copy') await select('copy', ['/home/u/B.txt'])
      else if (what === 'the same files again') await select('cut', ['/home/u/A.txt'])
      else { setClipboardPathsState('copy', ['rclone://work/B.txt']); markSystemClipboardOlder() }
    })
    expect(await fileOps.pasteIntoCurrent()).toBe(true)
    expect(clearSystemClipboardMock).toHaveBeenCalledTimes(clears)
    expect(get(clipboardState).paths.size).toBe(1)
  })

  it('pastes a cloud copy made after an earlier selection in another application', async () => {
    const fileOps = useExplorerFileOps(localDeps())
    previewMixedTransferConflictsMock.mockResolvedValue([]); copyMixedEntryToMock.mockResolvedValue('')
    await select('copy', ['/home/u/A.txt'])
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'cut', paths: ['/home/u/other-app.txt'] })
    setClipboardPathsState('copy', ['rclone://work/report.pdf'])
    markSystemClipboardOlder()
    expect(await fileOps.pasteIntoCurrent()).toBe(true)
    expect(pasteClipboardCmdMock).not.toHaveBeenCalled()
    expect(copyMixedEntryToMock).toHaveBeenCalledWith('rclone://work/report.pdf', '/tmp/dest/report.pdf', expect.anything())
  })

  it('takes files from another application into a cloud folder when this window has no selection', async () => {
    const fileOps = useExplorerFileOps(createDeps())
    previewMixedTransferConflictsMock.mockResolvedValue([]); copyMixedEntryToMock.mockResolvedValue('')
    listCloudEntriesMock.mockResolvedValue([]); listCloudRemotesMock.mockResolvedValue([])
    getSystemClipboardPathsMock.mockResolvedValue({ mode: 'copy', paths: ['/home/u/new.txt'] })
    expect(await fileOps.pasteIntoCurrent()).toBe(true)
    expect(copyMixedEntryToMock).toHaveBeenCalledWith('/home/u/new.txt', 'rclone://work/dest/new.txt', expect.anything())
  })

  it.each([true, false])('names the problem instead of an empty clipboard when nothing can be read (own selection: %s)', async own => {
    const deps = localDeps()
    const fileOps = useExplorerFileOps(deps)
    if (own) setClipboardPathsState('cut', ['/home/u/old.txt'])
    getSystemClipboardPathsMock.mockRejectedValue({ code: 'clipboard_read_failed', message: 'The clipboard did not answer in time' })
    expect(await fileOps.pasteIntoCurrent()).toBe(false)
    expect(pasteClipboardCmdMock).not.toHaveBeenCalled()
    expect(deps.showToast).toHaveBeenCalledExactlyOnceWith('Paste failed: The clipboard did not answer in time')
    expect(get(fileOps.pasteBusy)).toBe(false)
  })
})

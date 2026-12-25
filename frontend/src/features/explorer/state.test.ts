import { get } from 'svelte/store'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { Entry, Listing } from './model/types'

const {
  listDirMock,
  listRecentMock,
  listStarredMock,
  listTrashMock,
  watchDirMock,
  listMountsMock,
  listNetworkEntriesMock,
  loadCloudSetupStatusMock,
  searchStreamMock,
  listenMock,
} = vi.hoisted(() => ({
  listDirMock: vi.fn(),
  listRecentMock: vi.fn(),
  listStarredMock: vi.fn(),
  listTrashMock: vi.fn(),
  watchDirMock: vi.fn(),
  listMountsMock: vi.fn(),
  listNetworkEntriesMock: vi.fn(),
  loadCloudSetupStatusMock: vi.fn(),
  searchStreamMock: vi.fn(),
  listenMock: vi.fn(),
}))

vi.mock('@tauri-apps/api/event', () => ({ listen: listenMock }))

vi.mock('./services/listing.service', () => ({
  listDir: listDirMock,
  listRecent: listRecentMock,
  listStarred: listStarredMock,
  listTrash: listTrashMock,
  watchDir: watchDirMock,
  listMounts: listMountsMock,
  searchStream: searchStreamMock,
}))

vi.mock('../network', () => ({
  listNetworkEntries: (...args: unknown[]) => listNetworkEntriesMock(...args),
  loadCloudSetupStatus: (...args: unknown[]) => loadCloudSetupStatusMock(...args),
}))

import { createExplorerState } from './state'

const makeEntry = (name: string, path: string, kind: 'file' | 'dir' = 'file'): Entry => ({
  name,
  path,
  kind,
  iconId: 0,
})

const deferred = <T>() => {
  let resolve!: (value: T) => void
  let reject!: (error: unknown) => void
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no })
  return { promise, resolve, reject }
}

describe('createExplorerState sort refresh behavior', () => {
  afterEach(() => vi.useRealTimers())
  beforeEach(() => {
    listDirMock.mockReset()
    listRecentMock.mockReset().mockResolvedValue({ current: 'Recent', entries: [] })
    listStarredMock.mockReset().mockResolvedValue({ current: 'Starred', entries: [] })
    listTrashMock.mockReset().mockResolvedValue({ current: 'Trash', entries: [] })
    watchDirMock.mockReset().mockResolvedValue(undefined)
    listMountsMock.mockReset().mockResolvedValue([])
    listNetworkEntriesMock.mockReset().mockResolvedValue([])
    loadCloudSetupStatusMock.mockReset().mockResolvedValue({
      state: 'ready',
      configuredPath: null,
      resolvedBinaryPath: '/usr/bin/rclone',
      detectedRemoteCount: 0,
      supportedRemoteCount: 0,
      unsupportedRemoteCount: 0,
      supportedRemotes: [],
    })
  })

  it('clears completed stale search results and facets without changing folder, mode, filters or making a listing request', () => {
    const onEntriesChanged = vi.fn()
    const state = createExplorerState({ onEntriesChanged })
    state.current.set('/generated/owned')
    state.searchMode.set(true)
    state.entries.set([makeEntry('Alpha.TXT', '/generated/owned/nested/Alpha.TXT')])
    state.error.set('old search error')
    state.filter.set('alpha')
    state.columnFilters.update(filters => ({ ...filters, type: new Set(['type:txt']) }))
    state.columnFacets.set({ name: [], type: [{ id: 'type:txt', label: 'txt' }], size: [], modified: [] })
    state.clearSearchResults()
    expect(get(state.entries)).toEqual([])
    expect(get(state.columnFacets)).toEqual({ name: [], type: [], size: [], modified: [] })
    expect(get(state.error)).toBe('')
    expect(get(state.current)).toBe('/generated/owned')
    expect(get(state.searchMode)).toBe(true)
    expect(get(state.filter)).toBe('alpha')
    expect(get(state.columnFilters).type).toEqual(new Set(['type:txt']))
    expect(onEntriesChanged).toHaveBeenCalledOnce()
    expect(listDirMock).not.toHaveBeenCalled()
  })

  it('explicit cloud refresh replaces a cached empty listing without adding navigation history', async () => {
    const state = createExplorerState()
    const path = 'rclone://Generated/fixtures'
    const entry = makeEntry('new.txt', `${path}/new.txt`)
    listDirMock.mockImplementation(async (_path, _sort, _progress, forceRefresh) =>
      ({ current: _path, entries: forceRefresh ? [entry] : [] }))
    await state.load('/previous')
    await state.load(path)
    expect(get(state.entries)).toEqual([])
    await state.load(path, { recordHistory: false, forceRefresh: true })
    expect(get(state.entries)).toEqual([expect.objectContaining(entry)])
    expect(listDirMock).toHaveBeenLastCalledWith(path, expect.anything(), undefined, true)
    await state.goBack()
    expect(get(state.current)).toBe('/previous')
    await state.goForward()
    expect(get(state.current)).toBe(path)
  })

  it.each([true, false])('hands loading ownership to a silent replacement (old finishes first: %s)', async (oldFirst) => {
    vi.useFakeTimers()
    const state = createExplorerState()
    const oldReply = deferred<Listing>(), latestReply = deferred<Listing>()
    listDirMock.mockReturnValueOnce(oldReply.promise).mockReturnValueOnce(latestReply.promise)
    const old = state.load('/dest')
    const latest = state.load('/dest', { silent: true, recordHistory: false })
    if (oldFirst) {
      oldReply.resolve({ current: '/dest', entries: [makeEntry('stale.jpg', '/dest/stale.jpg')] })
      await old
    }
    await vi.advanceTimersByTimeAsync(200)
    expect(get(state.loading)).toBe(true)
    latestReply.resolve({ current: '/dest', entries: [makeEntry('photo.jpg', '/dest/photo.jpg')] })
    await latest
    await vi.advanceTimersByTimeAsync(200)
    expect(get(state.loading)).toBe(false)
    if (!oldFirst) {
      oldReply.resolve({ current: '/old', entries: [] })
      await old
    }
    expect(get(state.current)).toBe('/dest')
    expect(get(state.entries).map(entry => entry.name)).toEqual(['photo.jpg'])
  })

  it('clears inherited loading when the silent replacement fails without surfacing a stale failure', async () => {
    vi.useFakeTimers()
    const state = createExplorerState()
    const oldReply = deferred<Listing>(), latestReply = deferred<Listing>()
    listDirMock.mockReturnValueOnce(oldReply.promise).mockReturnValueOnce(latestReply.promise)
    const old = state.load('/dest')
    const latest = state.load('/dest', { silent: true })
    await vi.advanceTimersByTimeAsync(200)
    latestReply.reject(new Error('Refresh failed'))
    await latest
    await vi.advanceTimersByTimeAsync(200)
    expect(get(state.loading)).toBe(false)
    oldReply.reject(new Error('Stale failure'))
    await old
    expect(get(state.error)).toBe('Refresh failed')
  })

  it('keeps a newer foreground load busy when an older load completes', async () => {
    vi.useFakeTimers()
    const state = createExplorerState()
    const oldReply = deferred<Listing>(), latestReply = deferred<Listing>()
    listDirMock.mockReturnValueOnce(oldReply.promise).mockReturnValueOnce(latestReply.promise)
    const old = state.load('/old')
    const latest = state.load('/new')
    await vi.advanceTimersByTimeAsync(200)
    oldReply.resolve({ current: '/old', entries: [] })
    await old
    await vi.advanceTimersByTimeAsync(200)
    expect(get(state.loading)).toBe(true)
    latestReply.resolve({ current: '/new', entries: [] })
    await latest
    await vi.advanceTimersByTimeAsync(200)
    expect(get(state.loading)).toBe(false)
    expect(get(state.current)).toBe('/new')
  })

  it('clears loading when cancellation abandons a directory request', async () => {
    vi.useFakeTimers()
    const state = createExplorerState()
    const reply = deferred<Listing>()
    listDirMock.mockReturnValueOnce(reply.promise)
    const pending = state.load('/dest')
    await vi.advanceTimersByTimeAsync(200)
    expect(get(state.loading)).toBe(true)
    state.cancelSearch()
    await vi.advanceTimersByTimeAsync(200)
    expect(get(state.loading)).toBe(false)
    reply.resolve({ current: '/dest', entries: [] })
    await pending
    expect(get(state.current)).toBe('')
  })

  it('does not create a loading indicator for an ordinary silent refresh', async () => {
    vi.useFakeTimers()
    const state = createExplorerState()
    const reply = deferred<Listing>()
    listDirMock.mockReturnValueOnce(reply.promise)
    const pending = state.load('/dest', { silent: true })
    await vi.advanceTimersByTimeAsync(500)
    expect(get(state.loading)).toBe(false)
    reply.resolve({ current: '/dest', entries: [] })
    await pending
    expect(get(state.loading)).toBe(false)
  })

  it('does not overwrite a newer mount list with a stale response', async () => {
    const state = createExplorerState()
    let resolveOld!: (mounts: Array<{ path: string; label: string }>) => void
    listMountsMock.mockReturnValueOnce(new Promise((resolve) => { resolveOld = resolve }))
      .mockResolvedValueOnce([{ path: '/new', label: 'New' }])
    const oldRequest = state.loadPartitions()
    await state.loadPartitions()
    resolveOld([{ path: '/old', label: 'Old' }])
    await oldRequest
    expect(get(state.partitions)).toEqual([{ path: '/new', label: 'New' }])
  })

  it('surfaces default-app launch failures without rejecting and clears the error on retry', async () => {
    const onOpenEntry = vi.fn().mockRejectedValueOnce({ code: 'open_failed', message: 'Failed to open: executable missing' }).mockResolvedValueOnce(undefined)
    const state = createExplorerState({ onOpenEntry })
    const file = makeEntry('example.py', '/test/example.py')
    await expect(state.open(file)).resolves.toBeUndefined()
    expect(get(state.error)).toBe('Failed to open: executable missing')
    await state.open(file)
    expect(get(state.error)).toBe('')
    expect(onOpenEntry).toHaveBeenCalledTimes(2)
  })

  it('returns home when the active volume is among several removed volumes', async () => {
    const state = createExplorerState()
    listMountsMock.mockResolvedValueOnce([{ path: '/first', label: 'First' }, { path: '/second', label: 'Second' }])
      .mockResolvedValueOnce([])
    await state.loadPartitions()
    state.current.set('/second/folder')
    listDirMock.mockResolvedValue({ current: '/home', entries: [] })
    await state.loadPartitions()
    await vi.waitFor(() => expect(get(state.current)).toBe('/home'))
  })

  it('does not reload cloud directory from backend on sort toggle', async () => {
    listDirMock.mockResolvedValue({
      current: 'rclone://work/docs',
      entries: [
        makeEntry('alpha.txt', 'rclone://work/docs/alpha.txt'),
        makeEntry('beta.txt', 'rclone://work/docs/beta.txt'),
      ],
    })

    const state = createExplorerState()
    await state.load('rclone://work/docs')

    expect(listDirMock).toHaveBeenCalledTimes(1)
    expect(get(state.entries).map((entry) => entry.name)).toEqual(['alpha.txt', 'beta.txt'])

    await state.changeSort('name')

    expect(listDirMock).toHaveBeenCalledTimes(1)
    expect(get(state.entries).map((entry) => entry.name)).toEqual(['beta.txt', 'alpha.txt'])
  })

  const cameraPath = '/run/user/1000/gvfs/mtp:host=test/DCIM/Camera'
  const photo = (name: string, modified: string | null = null): Entry => ({ ...makeEntry(name, `${cameraPath}/${name}`), modified })

  it('preserves camera file order across metadata-driven background refreshes but allows manual refresh to sort', async () => {
    const state = createExplorerState()
    state.sortField.set('modified')
    listDirMock.mockResolvedValueOnce({ current: cameraPath, entries: [photo('a.jpg'), photo('b.jpg')] })
    await state.load(cameraPath)
    listDirMock.mockResolvedValue({ current: cameraPath, entries: [photo('b.jpg', '2026-01-01 12:00'), photo('a.jpg', '2026-01-02 12:00')] })
    await state.load(cameraPath, { silent: true, recordHistory: false })
    expect(get(state.entries).map(entry => entry.name)).toEqual(['a.jpg', 'b.jpg'])
    expect(get(state.entries)[1].modified).toBe('2026-01-01 12:00')
    expect(watchDirMock).toHaveBeenCalledOnce()
    await state.load(cameraPath, { recordHistory: false })
    expect(get(state.entries).map(entry => entry.name)).toEqual(['b.jpg', 'a.jpg'])
  })

  it('does not replace known metadata with placeholders or move remaining entries when files arrive or disappear', async () => {
    const state = createExplorerState()
    const a = { ...photo('a.jpg', '2026-01-02 12:00'), size: 20, iconId: 14, readOnly: true }
    listDirMock.mockResolvedValueOnce({ current: cameraPath, entries: [a, photo('b.jpg')] })
    await state.load(cameraPath)
    listDirMock.mockResolvedValue({ current: cameraPath, entries: [photo('c.jpg'), { ...photo('a.jpg'), kind: 'dir', iconId: 0, readOnly: false }], pendingMetadataPaths: [`${cameraPath}/a.jpg`] })
    await state.load(cameraPath, { silent: true, recordHistory: false })
    expect(get(state.entries).map(entry => entry.name)).toEqual(['a.jpg', 'c.jpg'])
    expect(get(state.entries)[0]).toMatchObject({ kind: 'file', size: 20, iconId: 14, modified: '2026-01-02 12:00', readOnly: true, metadataPending: true })
  })

  it('uses retained metadata when manually sorting a refreshed placeholder snapshot', async () => {
    const state = createExplorerState()
    state.sortField.set('modified')
    listDirMock.mockResolvedValueOnce({ current: cameraPath, entries: [photo('b.jpg', '2026-01-01 12:00'), photo('a.jpg', '2026-01-02 12:00')] })
    await state.load(cameraPath)
    listDirMock.mockResolvedValue({ current: cameraPath, entries: [photo('a.jpg'), photo('b.jpg')], pendingMetadataPaths: [`${cameraPath}/a.jpg`, `${cameraPath}/b.jpg`] })
    await state.load(cameraPath, { recordHistory: false })
    expect(get(state.entries).map(entry => entry.name)).toEqual(['b.jpg', 'a.jpg'])
  })

  it('applies early metadata when it beats the initial directory reply and ignores updates for other paths', async () => {
    const state = createExplorerState()
    let finish!: (value: unknown) => void
    listDirMock.mockReturnValueOnce(new Promise(resolve => { finish = resolve }))
    const pending = state.load(cameraPath)
    state.applyEntryMetadata([{ ...photo('a.jpg', '2026-01-02 12:00'), size: 200 }, photo('outside.jpg')])
    finish({ current: cameraPath, entries: [photo('a.jpg')], pendingMetadataPaths: [`${cameraPath}/a.jpg`] })
    await pending
    expect(get(state.entries)).toHaveLength(1)
    expect(get(state.entries)[0]).toMatchObject({ size: 200, modified: '2026-01-02 12:00', metadataPending: false })
    state.applyEntryMetadata([{ ...photo('a.jpg'), size: 300 }, photo('outside.jpg')])
    expect(get(state.entries)).toHaveLength(1)
    expect(get(state.entries)[0].size).toBe(300)
  })

  it('ignores a delayed camera refresh after navigation to another directory', async () => {
    const state = createExplorerState()
    listDirMock.mockResolvedValueOnce({ current: cameraPath, entries: [photo('a.jpg')] })
    await state.load(cameraPath)
    let finish!: (value: unknown) => void
    listDirMock.mockReturnValueOnce(new Promise(resolve => { finish = resolve }))
    const old = state.load(cameraPath, { silent: true, recordHistory: false })
    listDirMock.mockResolvedValueOnce({ current: '/local', entries: [makeEntry('local.txt', '/local/local.txt')] })
    await state.load('/local')
    finish({ current: cameraPath, entries: [photo('stale.jpg')] })
    await old
    expect(get(state.current)).toBe('/local')
    expect(get(state.entries).map(entry => entry.path)).toEqual(['/local/local.txt'])
    expect(watchDirMock.mock.calls.map(call => call[0])).toEqual([cameraPath, '/local'])
  })

  it('does not publish unchanged camera snapshots or reset the current-path callback', async () => {
    const onEntriesChanged = vi.fn(), onCurrentChange = vi.fn()
    const state = createExplorerState({ onEntriesChanged, onCurrentChange })
    listDirMock.mockResolvedValue({ current: cameraPath, entries: [photo('a.jpg')] })
    await state.load(cameraPath)
    const before = get(state.entries)
    await state.load(cameraPath, { silent: true, recordHistory: false })
    expect(get(state.entries)).toBe(before)
    expect(onEntriesChanged).toHaveBeenCalledOnce()
    expect(onCurrentChange).toHaveBeenCalledOnce()
  })

  it('sorts GVFS entries in memory and rejects an earlier unsorted background reply', async () => {
    const state = createExplorerState()
    listDirMock.mockResolvedValueOnce({ current: cameraPath, entries: [photo('a.jpg'), photo('b.jpg')] })
    await state.load(cameraPath)
    let finish!: (value: unknown) => void
    listDirMock.mockReturnValueOnce(new Promise(resolve => { finish = resolve }))
    const pending = state.load(cameraPath, { silent: true, recordHistory: false })
    await state.changeSort('name')
    expect(get(state.entries).map(entry => entry.name)).toEqual(['b.jpg', 'a.jpg'])
    finish({ current: cameraPath, entries: [photo('a.jpg'), photo('b.jpg')] })
    await pending
    expect(get(state.entries).map(entry => entry.name)).toEqual(['b.jpg', 'a.jpg'])
    expect(listDirMock).toHaveBeenCalledTimes(2)
  })

  it('reloads local directory from backend on sort toggle', async () => {
    listDirMock
      .mockResolvedValueOnce({
        current: '/tmp/work',
        entries: [makeEntry('a.txt', '/tmp/work/a.txt')],
      })
      .mockResolvedValueOnce({
        current: '/tmp/work',
        entries: [makeEntry('b.txt', '/tmp/work/b.txt')],
      })

    const state = createExplorerState()
    await state.load('/tmp/work')
    await state.changeSort('name')

    expect(listDirMock).toHaveBeenCalledTimes(2)
  })

  it('shows a network onboarding hint when cloud setup is not ready and no cloud entries exist', async () => {
    loadCloudSetupStatusMock.mockResolvedValue({
      state: 'binary_missing',
      configuredPath: null,
      resolvedBinaryPath: null,
      detectedRemoteCount: 0,
      supportedRemoteCount: 0,
      unsupportedRemoteCount: 0,
      supportedRemotes: [],
    })

    const state = createExplorerState()
    state.cloudEnabled.set(true)
    await state.loadNetwork()

    expect(loadCloudSetupStatusMock).toHaveBeenCalledTimes(1)
    expect(get(state.networkNotice)).toContain('Install rclone')
  })

  it.each([
    [
      'invalid_binary_path',
      'Fix the Rclone path in Settings > Cloud.',
    ],
    [
      'config_read_failed',
      'could not read the saved rclone setting',
    ],
    [
      'runtime_unusable',
      'Update rclone',
    ],
    [
      'no_supported_remotes',
      'Run `rclone config`',
    ],
  ] as const)(
    'shows the correct network onboarding hint for %s',
    async (setupState, expectedNoticePart) => {
      loadCloudSetupStatusMock.mockResolvedValue({
        state: setupState,
        configuredPath: null,
        resolvedBinaryPath: '/usr/bin/rclone',
        detectedRemoteCount: 0,
        supportedRemoteCount: 0,
        unsupportedRemoteCount: 0,
        supportedRemotes: [],
      })

      const state = createExplorerState()
      state.cloudEnabled.set(true)
      await state.loadNetwork()

      expect(loadCloudSetupStatusMock).toHaveBeenCalledTimes(1)
      expect(get(state.networkNotice)).toContain(expectedNoticePart)
    },
  )

  it('does not show a network onboarding hint for transient discovery failures', async () => {
    loadCloudSetupStatusMock.mockResolvedValue({
      state: 'discovery_failed',
      configuredPath: null,
      resolvedBinaryPath: '/usr/bin/rclone',
      detectedRemoteCount: 0,
      supportedRemoteCount: 0,
      unsupportedRemoteCount: 0,
      supportedRemotes: [],
    })

    const state = createExplorerState()
    state.cloudEnabled.set(true)
    await state.loadNetwork()

    expect(loadCloudSetupStatusMock).toHaveBeenCalledTimes(1)
    expect(get(state.networkNotice)).toBe('')
  })

  it('does not show a network onboarding hint when cloud setup is ready but no cloud entries are listed yet', async () => {
    loadCloudSetupStatusMock.mockResolvedValue({
      state: 'ready',
      configuredPath: null,
      resolvedBinaryPath: '/usr/bin/rclone',
      detectedRemoteCount: 1,
      supportedRemoteCount: 1,
      unsupportedRemoteCount: 0,
      supportedRemotes: [],
    })

    const state = createExplorerState()
    state.cloudEnabled.set(true)
    await state.loadNetwork()

    expect(loadCloudSetupStatusMock).toHaveBeenCalledTimes(1)
    expect(get(state.networkNotice)).toBe('')
  })

  it('keeps non-cloud network entries usable when cloud setup reports a guided failure state', async () => {
    listNetworkEntriesMock.mockResolvedValue([makeEntry('NAS', 'smb://nas', 'dir')])
    loadCloudSetupStatusMock.mockResolvedValue({
      state: 'runtime_unusable',
      configuredPath: null,
      resolvedBinaryPath: '/usr/bin/rclone',
      detectedRemoteCount: 0,
      supportedRemoteCount: 0,
      unsupportedRemoteCount: 0,
      supportedRemotes: [],
    })

    const state = createExplorerState()
    state.cloudEnabled.set(true)
    await state.loadNetwork()

    expect(get(state.entries).map((entry) => entry.path)).toEqual(['smb://nas'])
    expect(get(state.error)).toBe('')
    expect(get(state.networkNotice)).toContain('Update rclone')
  })

  it('keeps non-cloud network entries usable when cloud setup probing throws', async () => {
    listNetworkEntriesMock.mockResolvedValue([makeEntry('NAS', 'smb://nas', 'dir')])
    loadCloudSetupStatusMock.mockRejectedValue(new Error('rclone rc unavailable'))

    const state = createExplorerState()
    state.cloudEnabled.set(true)
    await state.loadNetwork()

    expect(get(state.entries).map((entry) => entry.path)).toEqual(['smb://nas'])
    expect(get(state.error)).toBe('')
    expect(get(state.networkNotice)).toBe('')
  })

  it('does not show cloud entries or probe cloud setup when cloud is disabled', async () => {
    listNetworkEntriesMock.mockResolvedValue([
      makeEntry('browsey-gdrive (Google Drive)', 'rclone://browsey-gdrive', 'dir'),
      makeEntry('NAS', 'smb://nas', 'dir'),
    ])

    const state = createExplorerState()
    state.cloudEnabled.set(false)
    await state.loadNetwork()

    expect(loadCloudSetupStatusMock).not.toHaveBeenCalled()
    expect(get(state.entries).map((entry) => entry.path)).toEqual(['smb://nas'])
    expect(get(state.networkNotice)).toBe('')
  })

  it('does not probe cloud setup when network already shows cloud entries', async () => {
    listNetworkEntriesMock.mockResolvedValue([
      makeEntry('browsey-gdrive (Google Drive)', 'rclone://browsey-gdrive', 'dir'),
    ])

    const state = createExplorerState()
    state.cloudEnabled.set(true)
    await state.loadNetwork()

    expect(loadCloudSetupStatusMock).not.toHaveBeenCalled()
    expect(get(state.entries)).toHaveLength(1)
    expect(get(state.networkNotice)).toBe('')
  })
  const specialViews = [
    ['loadRecent', 'Recent', listRecentMock],
    ['loadStarred', 'Starred', listStarredMock],
    ['loadNetwork', 'Network', listNetworkEntriesMock],
    ['loadTrash', 'Trash', listTrashMock],
  ] as const
  it.each(specialViews)('%s discards stale results and preserves newer history', async (method, view, service) => {
    const old = deferred<unknown>()
    service.mockReturnValueOnce(old.promise)
    listDirMock.mockImplementation(async path => ({ current: path, entries: [] }))
    const state = createExplorerState()
    await state.load('/generated/before')
    await state.load('/generated/newer')
    const pending = state[method]()
    await vi.waitFor(() => expect(service).toHaveBeenCalledOnce())
    await state.goBack()
    expect(get(state.current)).toBe('/generated/before')
    old.resolve(method === 'loadNetwork' ? [] : { current: view, entries: [] })
    await pending
    expect(get(state.current)).toBe('/generated/before')
    listDirMock.mockClear()
    await state.goForward()
    expect(listDirMock).toHaveBeenCalledOnce()
    expect(get(state.current)).toBe('/generated/newer')
  })
  it.each(specialViews)('%s leaves newer directory loading active', async (method, view, service) => {
    vi.useFakeTimers()
    const old = deferred<unknown>(), next = deferred<Listing>()
    service.mockReturnValueOnce(old.promise)
    listDirMock.mockReturnValueOnce(next.promise)
    const state = createExplorerState()
    const pending = state[method]()
    await vi.advanceTimersByTimeAsync(0)
    const newer = state.load('/generated/newer')
    await vi.advanceTimersByTimeAsync(200)
    expect(get(state.loading)).toBe(true)
    old.resolve(method === 'loadNetwork' ? [] : { current: view, entries: [] })
    await pending
    await vi.advanceTimersByTimeAsync(200)
    expect(get(state.loading)).toBe(true)
    next.resolve({ current: '/generated/newer', entries: [] })
    await newer
    await vi.advanceTimersByTimeAsync(200)
    expect(get(state.loading)).toBe(false)
  })
  it.each(specialViews)('%s ignores an old failure after newer success', async (method, _view, service) => {
    const old = deferred<unknown>()
    service.mockReturnValueOnce(old.promise)
    listDirMock.mockImplementation(async path => ({ current: path, entries: [] }))
    const state = createExplorerState()
    const pending = state[method]()
    await vi.waitFor(() => expect(service).toHaveBeenCalledOnce())
    await state.load('/generated/newer')
    old.reject(new Error('old special-view failure'))
    await pending
    expect(get(state.error)).toBe('')
  })
  it('finishes network setup before location subscribers reset search state', async () => {
    vi.useFakeTimers()
    const status = deferred<unknown>()
    loadCloudSetupStatusMock.mockReturnValueOnce(status.promise)
    listDirMock.mockImplementation(async path => ({ current: path, entries: [] }))
    const state = createExplorerState()
    state.cloudEnabled.set(true)
    await state.load('/before')
    const unsubscribe = state.current.subscribe(where => {
      if (where === 'Network') queueMicrotask(() => state.cancelSearch())
    })
    const loading = state.loadNetwork()
    await vi.advanceTimersByTimeAsync(200)
    expect(get(state.loading)).toBe(true)
    expect(get(state.current)).toBe('/before')
    status.resolve({ state: 'ready' })
    await loading
    await vi.advanceTimersByTimeAsync(200)
    expect(get(state.loading)).toBe(false)
    expect(get(state.current)).toBe('Network')
    await state.goBack()
    expect(get(state.current)).toBe('/before')
    unsubscribe()
  })

  it('does not reset the address field when a background refresh returns the same folder', async () => {
    const onCurrentChange = vi.fn()
    const state = createExplorerState({ onCurrentChange })
    listDirMock.mockResolvedValue({ current: '/downloads', entries: [] })
    await state.load('/downloads')
    await state.load('/downloads', { recordHistory: false, silent: true })
    expect(onCurrentChange).toHaveBeenCalledExactlyOnceWith('/downloads')
  })

  it('keeps a refreshed listing successful when the folder cannot be watched', async () => {
    const state = createExplorerState()
    const entry = makeEntry('a.txt', '/tmp/a.txt')
    listDirMock.mockResolvedValue({ current: '/tmp', entries: [entry] })
    watchDirMock.mockRejectedValue({ code: 'watch_not_allowed', message: 'Watching this path is not allowed' })
    await state.load('/tmp')
    expect(await state.loadDetailed('/tmp', { recordHistory: false, forceRefresh: true })).toEqual({ ok: true })
    expect(get(state.error)).toBe('')
    expect(get(state.entries)).toEqual([expect.objectContaining(entry)])
  })

  it.each(['watcher', 'finished paste'])('a %s refresh of the folder being left does not cancel opening Network', async source => {
    vi.useFakeTimers()
    const state = createExplorerState()
    listDirMock.mockResolvedValue({ current: '/downloads', entries: [] })
    await state.load('/downloads')
    const reply = deferred<Entry[]>()
    listNetworkEntriesMock.mockReturnValueOnce(reply.promise)
    const navigation = state.loadNetwork()
    await state.load('/downloads', source === 'watcher'
      ? { recordHistory: false, silent: true } : { recordHistory: false, forceRefresh: true })
    reply.resolve([makeEntry('NAS', 'smb://nas', 'dir')])
    await navigation
    await vi.advanceTimersByTimeAsync(500)
    expect(get(state.current)).toBe('Network')
    expect(get(state.loading)).toBe(false)
  })

  it('keeps a successful listing free of errors when the folder cannot be watched', async () => {
    const state = createExplorerState()
    listDirMock.mockResolvedValue({ current: '/tmp', entries: [makeEntry('a.txt', '/tmp/a.txt')] })
    watchDirMock.mockRejectedValue({ code: 'watch_not_allowed', message: 'Watching this path is not allowed' })
    expect(await state.loadDetailed('/tmp')).toEqual({ ok: true })
    expect(get(state.entries).map(entry => entry.name)).toEqual(['a.txt'])
    expect(get(state.error)).toBe('')
  })

  it('does not let a watcher that never answers hold up a listed folder', async () => {
    const state = createExplorerState()
    listDirMock.mockResolvedValue({ current: '/mnt/nas', entries: [] })
    watchDirMock.mockReturnValue(new Promise(() => {}))
    await expect(state.loadDetailed('/mnt/nas')).resolves.toEqual({ ok: true })
  })

  it.each(specialViews)('a refresh of %s waits while a folder opens and runs when it does not open', async (method, view, service) => {
    vi.useFakeTimers()
    const state = createExplorerState()
    listDirMock.mockResolvedValueOnce({ current: '/before', entries: [] })
    await state.load('/before')
    await state[method]()
    const reply = deferred<Listing>()
    listDirMock.mockReturnValueOnce(reply.promise)
    const navigation = state.load('/slow')
    service.mockClear()
    await state[method](false)
    expect(service).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(500)
    expect(get(state.loading)).toBe(true)
    reply.reject(new Error('Permission denied'))
    await navigation
    await vi.advanceTimersByTimeAsync(500)
    expect(service).toHaveBeenCalledOnce()
    expect(get(state.current)).toBe(view)
    expect(get(state.loading)).toBe(false)
    // The late refresh must not take the reason for the failure off the screen.
    expect(get(state.error)).toBe('Permission denied')
  })

  it('forgets a refresh that waited once the folder it was for has been left', async () => {
    const state = createExplorerState()
    listDirMock.mockResolvedValueOnce({ current: '/old', entries: [] })
    await state.load('/old')
    const reply = deferred<Listing>()
    listDirMock.mockReturnValueOnce(reply.promise)
    const navigation = state.load('/new')
    await state.load('/old', { recordHistory: false, forceRefresh: true })
    reply.resolve({ current: '/new', entries: [] })
    await navigation
    expect(listDirMock.mock.calls.map(([path]) => path)).toEqual(['/old', '/new'])
    expect(get(state.current)).toBe('/new')
  })

  it.each([
    ['folder', (state: ReturnType<typeof createExplorerState>) => state.load('/next'), listDirMock],
    ['Starred', (state: ReturnType<typeof createExplorerState>) => state.loadStarred(), listStarredMock],
    ['Trash', (state: ReturnType<typeof createExplorerState>) => state.loadTrash(), listTrashMock],
  ] as const)('sorts the %s that arrives after a header click made while it was opening', async (where, open, service) => {
    const state = createExplorerState()
    listDirMock.mockResolvedValueOnce({ current: '/before', entries: [] })
    await state.load('/before')
    const reply = deferred<Listing>()
    service.mockReturnValueOnce(reply.promise)
    const navigation = open(state)
    await state.changeSort('name')
    reply.resolve({ current: where === 'folder' ? '/next' : where, entries: [makeEntry('a.txt', '/a.txt'), makeEntry('b.txt', '/b.txt')] })
    await navigation
    expect(get(state.current)).not.toBe('/before')
    expect(get(state.entries).map(entry => entry.name)).toEqual(['b.txt', 'a.txt'])
  })

  it('does not take a column filter along to another folder, but keeps it when the folder is refreshed', async () => {
    const state = createExplorerState()
    listDirMock.mockImplementation(async path => ({ current: path, entries: [makeEntry('a.txt', `${path}/a.txt`)] }))
    await state.load('/one')
    state.toggleColumnFilter('name', 'name:a-f', true)
    await state.load('/one', { recordHistory: false })
    expect(get(state.columnFilters).name).toEqual(new Set(['name:a-f']))
    await state.load('/two')
    expect(get(state.columnFilters).name).toEqual(new Set())
    state.toggleColumnFilter('type', 'type:txt', true)
    await state.loadRecent()
    expect(get(state.columnFilters).type).toEqual(new Set())
  })

  it('keeps explaining why Home is shown after the volume disappeared', async () => {
    const state = createExplorerState()
    listMountsMock.mockResolvedValueOnce([{ path: '/media/stick', label: 'Stick' }]).mockResolvedValue([])
    listDirMock.mockImplementation(async path => ({ current: path ?? '/home', entries: [] }))
    await state.loadPartitions()
    await state.load('/media/stick/photos')
    await state.loadPartitions()
    expect(get(state.current)).toBe('/home')
    expect(get(state.error)).toContain('Volume disconnected')
    await state.load('/home', { recordHistory: false, silent: true })
    expect(get(state.error)).toContain('Volume disconnected')
  })

  it('does not send the user Home who is already leaving the volume that disappeared', async () => {
    const state = createExplorerState()
    listMountsMock.mockResolvedValueOnce([{ path: '/media/stick', label: 'Stick' }]).mockResolvedValue([])
    listDirMock.mockResolvedValueOnce({ current: '/media/stick', entries: [] })
    await state.loadPartitions()
    await state.load('/media/stick')
    const reply = deferred<Listing>()
    listDirMock.mockReturnValueOnce(reply.promise)
    const navigation = state.load('/projects')
    await state.loadPartitions()
    reply.reject(new Error('Permission denied'))
    await navigation
    // Still on the removed volume, so the next drive list has to notice it again.
    listDirMock.mockResolvedValue({ current: '/home', entries: [] })
    await state.loadPartitions()
    expect(get(state.current)).toBe('/home')
  })

  it('leaves messages alone in a background refresh, except the one an earlier refresh left', async () => {
    const state = createExplorerState()
    listDirMock.mockResolvedValue({ current: '/downloads', entries: [] })
    await state.load('/downloads')
    const refresh = () => state.load('/downloads', { recordHistory: false, silent: true })
    state.error.set('Failed to open: executable missing')
    await refresh()
    expect(get(state.error)).toBe('Failed to open: executable missing')
    listDirMock.mockRejectedValueOnce(new Error('Input/output error'))
    await refresh()
    expect(get(state.error)).toBe('Input/output error')
    await refresh()
    expect(get(state.error)).toBe('')
  })

  it('tells about names it cannot show when a folder opens, and again only when there are more', async () => {
    const onNamesSkipped = vi.fn()
    const state = createExplorerState({ onNamesSkipped })
    const listed = (unrepresentableNames?: number) =>
      listDirMock.mockResolvedValueOnce({ current: '/downloads', entries: [], unrepresentableNames })
    const refresh = () => state.load('/downloads', { recordHistory: false, silent: true })
    listed(2); await state.load('/downloads')
    listed(2); await refresh()
    listed(3); await refresh()
    listed(); await refresh()
    listed(1); await state.load('/downloads')
    expect(onNamesSkipped.mock.calls).toEqual([[2], [3], [1]])
  })

  it('finds a name stored with a separate accent character when filtering', async () => {
    vi.useFakeTimers()
    const state = createExplorerState()
    listDirMock.mockResolvedValue({ current: '/docs', entries: [
      makeEntry('A\u030arsrapport.pdf', '/docs/A\u030arsrapport.pdf'), makeEntry('other.pdf', '/docs/other.pdf'),
    ] })
    const unsubscribe = state.filteredEntries.subscribe(() => {})
    await state.load('/docs')
    state.filter.set('\u00e5rsrapport')
    await vi.advanceTimersByTimeAsync(100)
    expect(get(state.filteredEntries).map(entry => entry.name)).toEqual(['A\u030arsrapport.pdf'])
    unsubscribe()
  })

  it('keeps cloud folders out of Network while cloud is disabled, also when the drive list is polled', async () => {
    listNetworkEntriesMock.mockResolvedValue([
      makeEntry('browsey-gdrive', 'rclone://browsey-gdrive', 'dir'), makeEntry('NAS', 'smb://nas', 'dir'),
    ])
    const state = createExplorerState()
    await state.loadNetwork()
    await state.loadPartitions()
    expect(get(state.entries).map(entry => entry.path)).toEqual(['smb://nas'])
  })
})

describe('createExplorerState search results', () => {
  type Progress = { entries: Entry[]; done: boolean; error?: string; unrepresentableNames?: number }
  let report!: (payload: Progress) => void
  const found = (...names: string[]) => names.map(name => makeEntry(name, `/docs/${name}`))
  const names = (state: ReturnType<typeof createExplorerState>) => get(state.entries).map(entry => entry.name)
  const refresh = (state: ReturnType<typeof createExplorerState>, silent = false) =>
    state.loadDetailed('/docs', { recordHistory: false, forceRefresh: true, silent })

  beforeEach(() => {
    vi.useFakeTimers()
    listDirMock.mockReset().mockResolvedValue({ current: '/docs', entries: found('unrelated.txt') })
    watchDirMock.mockReset().mockResolvedValue(undefined)
    searchStreamMock.mockReset().mockResolvedValue(undefined)
    listenMock.mockReset().mockImplementation(async (_event: string, handler: (event: { payload: Progress }) => void) => {
      report = payload => handler({ payload })
      return () => {}
    })
  })
  afterEach(() => vi.useRealTimers())

  const searched = async (...results: string[]) => {
    const callbacks = { onCurrentChange: vi.fn(), onNamesSkipped: vi.fn() }
    const state = createExplorerState(callbacks)
    await state.load('/docs')
    await state.toggleMode(true)
    await state.runSearch('report')
    report({ entries: found(...results), done: true })
    listDirMock.mockClear()
    callbacks.onCurrentChange.mockClear()
    return { state, callbacks }
  }

  it('repeats the search on refresh and keeps the results until the new ones are complete', async () => {
    const { state, callbacks } = await searched('report-1', 'report-2', 'report-3')
    expect(await refresh(state)).toEqual({ ok: true })
    expect(searchStreamMock).toHaveBeenCalledTimes(2)
    expect(searchStreamMock).toHaveBeenLastCalledWith(expect.objectContaining({ path: '/docs', query: 'report' }))
    expect(names(state)).toEqual(['report-1', 'report-2', 'report-3'])
    expect(get(state.searchRunning)).toBe(true)
    // New finds show up as they arrive; what is gone leaves when the search is done.
    report({ entries: found('report-3', 'report-4'), done: false })
    await vi.advanceTimersByTimeAsync(50)
    expect(names(state)).toEqual(['report-1', 'report-2', 'report-3', 'report-4'])
    report({ entries: found('report-1'), done: false })
    report({ entries: [], done: true })
    expect(names(state)).toEqual(['report-1', 'report-3', 'report-4'])
    await vi.advanceTimersByTimeAsync(500)
    expect(get(state.loading)).toBe(false)
    expect(get(state.searchMode)).toBe(true)
    expect(get(state.filter)).toBe('report')
    expect(listDirMock).not.toHaveBeenCalled()
    expect(callbacks.onCurrentChange).not.toHaveBeenCalled()
  })

  it('keeps the results when the repeated search fails', async () => {
    const { state } = await searched('report-1')
    await refresh(state)
    report({ entries: [], done: true, error: 'Search start directory no longer exists' })
    expect(names(state)).toEqual(['report-1'])
    expect(get(state.error)).toBe('Search start directory no longer exists')
    expect(get(state.searchRunning)).toBe(false)
  })

  it('keeps the results and their filter choices when the repeated search cannot start', async () => {
    const { state } = await searched('report-1')
    const facets = { name: [{ id: 'name:q-z', label: 'Q-Z' }], type: [], modified: [], size: [] }
    state.columnFacets.set(facets)
    searchStreamMock.mockRejectedValueOnce(new Error('Too many searches'))
    await refresh(state)
    await vi.advanceTimersByTimeAsync(0)
    expect(names(state)).toEqual(['report-1'])
    expect(get(state.columnFacets)).toEqual(facets)
    expect(get(state.error)).toBe('Too many searches')
    expect(get(state.loading)).toBe(false)
  })

  it('keeps an order the user chose for the results', async () => {
    const { state } = await searched('report-1', 'report-3')
    await state.changeSort('name')
    expect(names(state)).toEqual(['report-3', 'report-1'])
    await refresh(state)
    report({ entries: found('report-1', 'report-2', 'report-3'), done: true })
    expect(names(state)).toEqual(['report-3', 'report-2', 'report-1'])
  })

  it('does not let a background refresh touch the results', async () => {
    const { state } = await searched('report-1')
    await refresh(state, true)
    expect(searchStreamMock).toHaveBeenCalledOnce()
    expect(listDirMock).not.toHaveBeenCalled()
    expect(names(state)).toEqual(['report-1'])
  })

  it('keeps the list empty on refresh while a changed query has not been submitted', async () => {
    const { state } = await searched('report-1')
    state.clearSearchResults()
    await refresh(state)
    expect(names(state)).toEqual([])
    expect(searchStreamMock).toHaveBeenCalledOnce()
    expect(listDirMock).not.toHaveBeenCalled()
  })

  it('lists the folder on refresh before anything has been searched for', async () => {
    const state = createExplorerState()
    await state.load('/docs')
    await state.toggleMode(true)
    await refresh(state)
    expect(searchStreamMock).not.toHaveBeenCalled()
    expect(names(state)).toEqual(['unrelated.txt'])
  })

  it('leaves the results when the searched folder itself is opened', async () => {
    const { state, callbacks } = await searched('report-1')
    await state.load('/docs')
    expect(names(state)).toEqual(['unrelated.txt'])
    expect(callbacks.onCurrentChange).toHaveBeenCalledExactlyOnceWith('/docs')
  })

  it('keeps the results when a folder found by the search cannot be opened', async () => {
    const { state, callbacks } = await searched('report-1')
    const reply = deferred<Listing>()
    listDirMock.mockReturnValueOnce(reply.promise)
    const navigation = state.load('/docs/report-1')
    await refresh(state)
    expect(searchStreamMock).toHaveBeenCalledOnce()
    reply.reject(new Error('Permission denied'))
    await navigation
    await vi.advanceTimersByTimeAsync(0)
    // The refresh that had to wait repeats the search now.
    expect(searchStreamMock).toHaveBeenCalledTimes(2)
    report({ entries: found('report-1', 'report-2'), done: true })
    expect(names(state)).toEqual(['report-1', 'report-2'])
    expect(get(state.error)).toBe('Permission denied')
    expect(callbacks.onCurrentChange).not.toHaveBeenCalled()
  })

  it('tells about names it cannot show once for a search', async () => {
    const { state, callbacks } = await searched('report-1')
    await state.runSearch('invoice')
    report({ entries: [], done: true, unrepresentableNames: 2 })
    await refresh(state)
    report({ entries: [], done: true, unrepresentableNames: 2 })
    expect(callbacks.onNamesSkipped.mock.calls).toEqual([[2]])
  })
})

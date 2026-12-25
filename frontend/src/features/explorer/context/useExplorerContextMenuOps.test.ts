import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { ContextAction } from './createContextMenus'
import { filterByCapabilities, useExplorerContextMenuOps } from './useExplorerContextMenuOps'
import type { Entry } from '../model/types'

const {
  buildNetworkEntryContextActions, forgetNetworkConnection, ejectDrive, getSystemClipboardPaths, fetchContextMenuActions,
} = vi.hoisted(() => ({
  buildNetworkEntryContextActions: vi.fn(),
  forgetNetworkConnection: vi.fn(), ejectDrive: vi.fn(), getSystemClipboardPaths: vi.fn(), fetchContextMenuActions: vi.fn(),
}))
vi.mock('@/features/network', () => ({ buildNetworkEntryContextActions, forgetNetworkConnection }))
vi.mock('../services/drives.service', () => ({ ejectDrive }))
vi.mock('../services/clipboard.service', () => ({ getSystemClipboardPaths }))
vi.mock('../services/contextMenu.service', () => ({ fetchContextMenuActions }))

const entryWithCaps = (
  path: string,
  caps: NonNullable<Entry['capabilities']>,
): Entry => ({
  path,
  name: 'item',
  kind: 'file',
  iconId: 0,
  capabilities: caps,
})

const action = (id: string): ContextAction => ({ id, label: id })

describe('filterByCapabilities', () => {
  it('removes actions disabled by entry capabilities', () => {
    const actions: ContextAction[] = [
      action('copy'),
      action('cut'),
      action('rename'),
      action('move-trash'),
      action('delete-permanent'),
      action('properties'),
    ]
    const entry = entryWithCaps('rclone://remote/a.txt', {
      canList: true,
      canMkdir: true,
      canDelete: true,
      canRename: false,
      canMove: false,
      canCopy: true,
      canTrash: false,
      canUndo: false,
      canPermissions: false,
    })

    const filtered = filterByCapabilities(actions, [entry]).map((a) => a.id)

    expect(filtered).toEqual(['copy', 'delete-permanent', 'properties'])
  })

  it('keeps actions unchanged when capabilities are missing', () => {
    const actions: ContextAction[] = [action('copy'), action('rename')]
    const entry: Entry = { path: '/tmp/a', name: 'a', kind: 'file', iconId: 0 }

    expect(filterByCapabilities(actions, [entry]).map((a) => a.id)).toEqual(['copy', 'rename'])
  })

  it('recursively hides unsupported cloud additions while retaining allowed siblings', () => {
    const entry = entryWithCaps('rclone://remote/report.txt', {
      canList: true, canMkdir: true, canDelete: true, canRename: true,
      canMove: true, canCopy: true, canTrash: false, canUndo: false, canPermissions: false,
      canOpenWith: true, canArchive: false, canAdvancedRename: true, canExternalCopy: false,
    })
    const actions: ContextAction[] = [action('move-trash'), action('open-with'), action('rename-advanced'),
      action('cloud-export'), { id: 'archive', label: 'Archive', children: [action('compress'), action('extract')] },
      { id: 'other', label: 'Other', children: [action('copy'), action('compress')] }]
    const filtered = filterByCapabilities(actions, [entry])
    expect(filtered.map((item) => item.id)).toEqual(['open-with', 'rename-advanced', 'other'])
    expect(filtered[2].children?.map((item) => item.id)).toEqual(['copy'])
  })
})

type Deps = Parameters<typeof useExplorerContextMenuOps>[0]
const createMenuDeps = (overrides: Partial<Deps> = {}): Deps => ({
  currentView: () => 'dir', isSearchSessionEnabled: () => false, shortcutBindings: () => [],
  getCurrentPath: () => '/tmp', getContextMenuEntry: () => null,
  getClipboardPathCount: () => 0, getSelectedSet: () => new Set(), getFilteredEntries: () => [],
  setSelection: vi.fn(), openContextMenu: vi.fn(), closeContextMenu: vi.fn(),
  openBlankContextMenu: vi.fn(), closeBlankContextMenu: vi.fn(), loadNetwork: vi.fn().mockResolvedValue(undefined),
  openPartition: vi.fn(), loadPartitions: vi.fn(), pasteIntoCurrent: vi.fn(), openNewFolderModal: vi.fn(),
  openNewFileModal: vi.fn(), openAdvancedRename: vi.fn(), startRename: vi.fn(), contextActions: vi.fn(), showToast: vi.fn(),
  ...overrides,
})

describe('Paste in the folder menu', () => {
  const rightClick = (deps: Deps) => useExplorerContextMenuOps(deps).handleBlankContextMenu(new MouseEvent('contextmenu'))
  const offered = (deps: Deps) => vi.mocked(deps.openBlankContextMenu).mock.calls.map(([actions]) => actions.some(item => item.id === 'paste'))

  beforeEach(() => { vi.useFakeTimers(); vi.resetAllMocks() })
  afterEach(() => vi.useRealTimers())

  it('opens at once with Paste when this window has a selection', () => {
    const deps = createMenuDeps({ getClipboardPathCount: () => 2 })
    rightClick(deps)
    expect(offered(deps)).toEqual([true])
    expect(getSystemClipboardPaths).not.toHaveBeenCalled()
  })

  it.each(['/tmp', 'rclone://work/dest'])('offers Paste in %s when another application has files on the clipboard', async path => {
    getSystemClipboardPaths.mockResolvedValue({ mode: 'copy', paths: ['/home/u/other-app.txt'] })
    const deps = createMenuDeps({ getCurrentPath: () => path })
    rightClick(deps)
    await vi.advanceTimersByTimeAsync(0)
    expect(offered(deps)).toEqual([true])
  })

  it('leaves Paste out when the clipboard holds no files', async () => {
    getSystemClipboardPaths.mockRejectedValue({ code: 'clipboard_empty', message: 'No file paths found in system clipboard' })
    const deps = createMenuDeps()
    rightClick(deps)
    await vi.advanceTimersByTimeAsync(0)
    expect(offered(deps)).toEqual([false])
  })

  it('offers Paste, so that pasting can explain itself, when the clipboard cannot be read', async () => {
    getSystemClipboardPaths.mockRejectedValue({ code: 'clipboard_read_failed', message: 'Clipboard selection is too large' })
    const deps = createMenuDeps()
    rightClick(deps)
    await vi.advanceTimersByTimeAsync(0)
    expect(offered(deps)).toEqual([true])
  })

  it('does not keep the menu waiting for a slow clipboard', async () => {
    getSystemClipboardPaths.mockReturnValue(new Promise(() => {}))
    const deps = createMenuDeps()
    rightClick(deps)
    await vi.advanceTimersByTimeAsync(249)
    expect(deps.openBlankContextMenu).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(offered(deps)).toEqual([true])
  })

  it('drops a menu whose folder was left, or that a newer right-click replaced', async () => {
    let answer!: (content: { mode: string; paths: string[] }) => void
    getSystemClipboardPaths.mockImplementation(() => new Promise(resolve => { answer = resolve }))
    let path = '/tmp'
    const deps = createMenuDeps({ getCurrentPath: () => path })
    const ops = useExplorerContextMenuOps(deps)
    ops.handleBlankContextMenu(new MouseEvent('contextmenu'))
    path = '/elsewhere'
    answer({ mode: 'copy', paths: ['/home/u/a'] })
    await vi.advanceTimersByTimeAsync(0)
    expect(deps.openBlankContextMenu).not.toHaveBeenCalled()

    ops.handleBlankContextMenu(new MouseEvent('contextmenu', { clientX: 1 }))
    ops.handleBlankContextMenu(new MouseEvent('contextmenu', { clientX: 2 }))
    await vi.advanceTimersByTimeAsync(250)
    expect(vi.mocked(deps.openBlankContextMenu).mock.calls.map(([, x]) => x)).toEqual([2])
  })
})

it('describes only the selected items that are listed to the menu', async () => {
  vi.resetAllMocks()
  const entries: Entry[] = ['a', 'b'].map(name => ({ name, path: `/tmp/${name}`, kind: 'file', iconId: 0 }))
  fetchContextMenuActions.mockResolvedValue([action('copy')])
  const deps = createMenuDeps({
    getSelectedSet: () => new Set(['/tmp/a', '/tmp/hidden-by-filter', '/tmp/gone']), getFilteredEntries: () => entries,
  })
  await useExplorerContextMenuOps(deps).loadAndOpenContextMenu(entries[0], new MouseEvent('contextmenu'))
  expect(fetchContextMenuActions).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ count: 1, selectionPaths: ['/tmp/a'] }))
  expect(deps.openContextMenu).toHaveBeenCalledOnce()
})

it('gives a starred server the menu for servers, not the one for files', async () => {
  vi.resetAllMocks()
  vi.mocked(fetchContextMenuActions).mockResolvedValue([{ id: 'delete-permanent', label: 'Delete permanently…' }])
  const server = { name: 'SMB (nas/docs)', path: 'smb://nas/docs', kind: 'dir', iconId: 10, network: true, starred: true } as const
  const connect = [{ id: 'open-network-target', label: 'Connect' }]
  buildNetworkEntryContextActions.mockResolvedValue(connect)
  const deps = createMenuDeps({ currentView: () => 'starred', getCurrentPath: () => 'Starred', getFilteredEntries: () => [server] })
  await useExplorerContextMenuOps(deps).loadAndOpenContextMenu(server, new MouseEvent('contextmenu'))
  expect(buildNetworkEntryContextActions).toHaveBeenCalledWith('smb://nas/docs', 1)
  expect(vi.mocked(deps.openContextMenu).mock.calls[0][1]).toEqual(connect)
})

describe('forget saved network connection', () => {
  const path = 'sftp://alice@server/'
  const createDeps = () => createMenuDeps({
    currentView: () => 'network', getCurrentPath: () => 'Network',
    getContextMenuEntry: () => ({ name: 'Server', path, kind: 'dir', iconId: 10, network: true }),
  })

  beforeEach(() => {
    vi.resetAllMocks()
    forgetNetworkConnection.mockResolvedValue(undefined)
  })

  it('removes only the saved address and refreshes without disconnecting or opening it', async () => {
    const deps = createDeps()
    await useExplorerContextMenuOps(deps).handleContextSelect('forget-network-connection')
    expect(forgetNetworkConnection).toHaveBeenCalledWith(path)
    expect(deps.loadNetwork).toHaveBeenCalledWith(false, { resetScroll: false })
    expect(ejectDrive).not.toHaveBeenCalled()
    expect(deps.openPartition).not.toHaveBeenCalled()
    expect(deps.contextActions).not.toHaveBeenCalled()
  })

  it('reports database failure without pretending the address was forgotten', async () => {
    const deps = createDeps()
    forgetNetworkConnection.mockRejectedValueOnce(new Error('Database read-only'))
    await useExplorerContextMenuOps(deps).handleContextSelect('forget-network-connection')
    expect(deps.showToast).toHaveBeenCalledWith('Could not forget connection: Database read-only')
    expect(deps.loadNetwork).not.toHaveBeenCalled()
    expect(ejectDrive).not.toHaveBeenCalled()
  })
})

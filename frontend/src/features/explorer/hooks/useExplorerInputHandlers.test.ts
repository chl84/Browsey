import { mount, tick, unmount } from 'svelte'
import { get } from 'svelte/store'
import { expect, it, vi } from 'vitest'
import PropertiesModal from '../components/PropertiesModal.svelte'
import FileRow from '../components/FileRow.svelte'
import type { Entry } from '../model/types'
import { useExplorerInputHandlers } from './useExplorerInputHandlers'
import { createSelectionBox } from '../selection/createSelectionBox'
import { createListState } from '../state/list.store'

vi.mock('@/shared/lib/tauri', () => ({ invoke: vi.fn(), convertFileSrc: vi.fn() }))

const makeDeps = (): Parameters<typeof useExplorerInputHandlers>[0] => ({
  getViewMode: () => 'list',
  getMode: () => 'address',
  setPathInput: vi.fn(),
  getPathInput: () => '',
  isInputFocused: () => false,
  getCurrentPath: () => '/',
  isSearchSessionEnabled: () => false,
  getRowsEl: () => null,
  getHeaderEl: () => null,
  getFilteredEntries: () => [],
  getSelected: () => new Set(),
  setSelected: vi.fn(),
  getAnchorIndex: () => null,
  setAnchorIndex: vi.fn(),
  getCaretIndex: () => null,
  setCaretIndex: vi.fn(),
  getRowHeight: () => 24,
  getDoubleClickMs: () => 300,
  isEditableTarget: () => false,
  hasAppShortcut: () => false,
  handleGlobalKeydown: vi.fn(),
  transitionToAddressMode: vi.fn(async () => {}),
  blurPathInput: vi.fn(),
  ensureGridVisible: vi.fn(),
  getRowsKeydownHandler: () => null,
  getRowSelectionHandler: () => null,
  selectionBox: createSelectionBox(),
  getGridCols: () => 1,
  getGridCardWidth: () => 100,
  getGridRowHeight: () => 100,
  getGridGap: () => 0,
  handleRowsScroll: vi.fn(),
  handleGridScroll: vi.fn(),
  handleRowsClick: vi.fn(),
  currentView: () => 'dir',
  loadDir: vi.fn(async () => {}),
  openPartition: vi.fn(async () => {}),
  canExtractPaths: vi.fn(async () => false),
  extractEntries: vi.fn(async () => {}),
  open: vi.fn(),
  showToast: vi.fn(),
  isBlockingModalOpen: () => true,
  isContextMenuOpen: () => false,
  closeContextMenu: vi.fn(),
  isBlankMenuOpen: () => false,
  closeBlankContextMenu: vi.fn(),
})

const listingHarness = (view: 'list' | 'grid' = 'list') => {
  const rows = document.createElement('div')
  rows.tabIndex = 0
  document.body.append(rows)
  const old: Entry = { name: 'old.txt', path: '/owned/old.txt', kind: 'file', iconId: 0 }
  const created: Entry = { name: 'New folder', path: '/owned/New folder', kind: 'dir', iconId: 4 }
  const list = [old, created]
  const state = createListState()
  state.selected.set(new Set([created.path]))
  const deps = makeDeps()
  Object.assign(deps, {
    getViewMode: () => view,
    getRowsEl: () => rows,
    getFilteredEntries: () => list,
    getSelected: () => get(state.selected),
    getRowsKeydownHandler: () => state.handleRowsKeydown(list),
    isBlockingModalOpen: () => false,
    isEditableTarget: (target: EventTarget | null) => target instanceof HTMLInputElement,
  })
  const handlers = useExplorerInputHandlers(deps)
  rows.addEventListener('keydown', handlers.handleRowsKeydownCombined)
  document.addEventListener('keydown', handlers.handleDocumentKeydown, true)
  const enter = (init: KeyboardEventInit = {}) => {
    const event = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true, ...init })
    document.activeElement!.dispatchEvent(event)
    return event
  }
  const cleanup = () => {
    document.removeEventListener('keydown', handlers.handleDocumentKeydown, true)
    rows.remove()
  }
  return { rows, list, old, created, state, deps, handlers, enter, cleanup }
}

it.each(['list', 'grid'] as const)('Enter on the %s collection opens the newly selected folder through normal navigation', async view => {
  const h = listingHarness(view)
  try {
    h.rows.focus()
    expect(h.enter().defaultPrevented).toBe(true)
    await Promise.resolve()
    expect(h.deps.loadDir).toHaveBeenCalledExactlyOnceWith(h.created.path)
    expect(h.deps.open).not.toHaveBeenCalled()
  } finally { h.cleanup() }
})

it.each([{ paths: [] }, { paths: ['/owned/missing'] }])('Enter on the list never opens an unrelated item for an empty/stale selection ($paths)', ({ paths }) => {
  const h = listingHarness()
  try {
    h.state.selected.set(new Set(paths))
    h.deps.getCaretIndex = () => 0
    h.rows.focus()
    h.enter()
    expect(h.deps.loadDir).not.toHaveBeenCalled()
    expect(h.deps.open).not.toHaveBeenCalled()
  } finally { h.cleanup() }
})

it('Enter on the list ignores a stale caret and opens the selected file through normal file opening', () => {
  const h = listingHarness()
  try {
    h.state.selected.set(new Set([h.old.path]))
    h.deps.getCaretIndex = () => 1
    h.rows.focus()
    h.enter()
    expect(h.deps.open).toHaveBeenCalledExactlyOnceWith(h.old)
    expect(h.deps.loadDir).not.toHaveBeenCalled()
  } finally { h.cleanup() }
})

it('a focused row still owns Enter and opens exactly once, independently of collection selection', async () => {
  const h = listingHarness()
  const component = mount(FileRow, {
    target: h.rows, props: { entry: h.old, onOpen: h.handlers.handleOpenEntry },
  })
  try {
    await tick()
    h.rows.querySelector<HTMLButtonElement>('.row')!.focus()
    h.enter()
    expect(h.deps.open).toHaveBeenCalledExactlyOnceWith(h.old)
    expect(h.deps.loadDir).not.toHaveBeenCalled()
  } finally { await unmount(component); h.cleanup() }
})

it('a modal or an editable child keeps Enter out of collection navigation', () => {
  const h = listingHarness()
  try {
    h.deps.isBlockingModalOpen = () => true
    h.rows.focus()
    h.enter()
    h.deps.isBlockingModalOpen = () => false
    const input = document.createElement('input')
    h.rows.append(input); input.focus()
    h.enter()
    expect(h.deps.loadDir).not.toHaveBeenCalled()
    expect(h.deps.open).not.toHaveBeenCalled()
  } finally { h.cleanup() }
})

it('ArrowUp from outside the list still transfers focus and navigates through the document handler', () => {
  const h = listingHarness()
  const button = document.createElement('button')
  document.body.append(button)
  try {
    h.state.caretIndex.set(1)
    h.state.anchorIndex.set(1)
    button.focus()
    button.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true, cancelable: true }))
    expect(document.activeElement).toBe(h.rows)
    expect(get(h.state.selected)).toEqual(new Set([h.old.path]))
    expect(get(h.state.caretIndex)).toBe(0)
  } finally { button.remove(); h.cleanup() }
})

it('a context gesture breaks the double-click sequence while preserving the next genuine double click', () => {
  const deps = makeDeps(), select = vi.fn()
  deps.getRowSelectionHandler = () => select
  const handlers = useExplorerInputHandlers(deps)
  const entry = { name: 'sample.txt', path: '/owned/sample.txt', kind: 'file' as const, iconId: 0 }
  const click = (time: number) => {
    const event = new MouseEvent('click', { button: 0, detail: 1 })
    Object.defineProperty(event, 'timeStamp', { value: time })
    handlers.handleRowClickWithOpen(entry, 0, event)
  }
  click(1000)
  handlers.handleRowsMouseDown(new MouseEvent('mousedown', { button: 2 }))
  click(1100)
  handlers.handleRowsMouseDown(new MouseEvent('mousedown', { button: 0 }))
  click(1200)
  expect(deps.open).not.toHaveBeenCalled()
  expect(select).toHaveBeenCalledTimes(2)
  handlers.handleRowsMouseDown(new MouseEvent('mousedown', { button: 0 }))
  click(1300)
  expect(deps.open).toHaveBeenCalledOnce()
})

it('lets the searchable Properties dropdown consume Escape before the document capture handler', async () => {
  const onClose = vi.fn()
  const onSetOwnership = vi.fn()
  const { handleDocumentKeydown } = useExplorerInputHandlers(makeDeps())
  document.addEventListener('keydown', handleDocumentKeydown, true)
  const component = mount(PropertiesModal, {
    target: document.body,
    props: {
      open: true,
      entry: { name: 'mock.txt', path: '/mock/mock.txt', kind: 'file', iconId: 0 },
      ownershipUsers: ['alice', 'bob'],
      ownershipGroups: ['users'],
      permissions: {
        accessSupported: true, ownershipSupported: true, ownerName: 'alice', groupName: 'users',
        owner: null, group: null, other: null,
      },
      onClose,
      onSetOwnership,
    },
  })
  try {
    await tick()
    const ownership = Array.from(document.querySelectorAll<HTMLButtonElement>('.tabs button'))
      .find((button) => button.textContent === 'Ownership')!
    ownership.click()
    await tick()
    const button = document.querySelector<HTMLButtonElement>('.combo-btn')!
    button.click()
    await tick()
    const search = document.querySelector<HTMLInputElement>('.combo-search')!
    await vi.waitFor(() => expect(document.activeElement).toBe(search))
    search.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    await tick()
    expect(onClose).not.toHaveBeenCalled()
    expect(button.getAttribute('aria-expanded')).toBe('false')
    expect(document.activeElement).toBe(button)
    expect(onSetOwnership).not.toHaveBeenCalled()
    button.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    await tick()
    expect(onClose).toHaveBeenCalledOnce()
  } finally {
    document.removeEventListener('keydown', handleDocumentKeydown, true)
    await unmount(component)
    document.body.innerHTML = ''
  }
})

it.each(['focused button', 'stale selection'])('Enter outside the list never opens a listed entry (%s)', async reason => {
  const h = listingHarness()
  const button = document.createElement('button')
  document.body.append(button)
  try {
    if (reason === 'focused button') button.focus()
    else h.state.selected.set(new Set(['/owned/just-trashed.txt']))
    const event = h.enter()
    await Promise.resolve()
    expect(h.deps.open).not.toHaveBeenCalled()
    expect(h.deps.loadDir).not.toHaveBeenCalled()
    if (reason === 'focused button') expect(event.defaultPrevented).toBe(false)
  } finally { button.remove(); h.cleanup() }
})

it('returns the path bar to the listed folder when an opened folder fails to load', async () => {
  let pathBar = '/'
  const deps = makeDeps()
  deps.setPathInput = value => { pathBar = value }
  deps.transitionToAddressMode = vi.fn(async options => { pathBar = options?.path ?? deps.getCurrentPath() })
  await useExplorerInputHandlers(deps).handleOpenEntry({ name: 'private', path: '/private', kind: 'dir', iconId: 0 })
  expect(pathBar).toBe('/')
})

it('Enter with nothing focused opens the selected item although the caret points at another one', () => {
  const h = listingHarness()
  try {
    h.state.selected.set(new Set([h.old.path]))
    h.deps.getCaretIndex = () => 1
    expect(h.enter().defaultPrevented).toBe(true)
    expect(h.deps.open).toHaveBeenCalledExactlyOnceWith(h.old)
    expect(h.deps.loadDir).not.toHaveBeenCalled()
    expect(h.deps.setCaretIndex).toHaveBeenLastCalledWith(0)
    expect(h.deps.setAnchorIndex).toHaveBeenLastCalledWith(0)
  } finally { h.cleanup() }
})

it.each([['list', 'the list'], ['grid', 'the list'], ['list', 'nothing'], ['grid', 'nothing']] as const)(
  'opens once while Enter is held down in the %s with focus on %s', (view, focus) => {
    const h = listingHarness(view)
    try {
      if (focus === 'the list') h.rows.focus()
      h.enter()
      for (let i = 0; i < 5; i += 1) expect(h.enter({ repeat: true }).defaultPrevented).toBe(true)
      expect(h.deps.loadDir).toHaveBeenCalledExactlyOnceWith(h.created.path)
    } finally { h.cleanup() }
  })

it('runs a shortcut on Enter without also opening the selection', () => {
  const h = listingHarness()
  try {
    h.deps.hasAppShortcut = event => event.altKey && event.key === 'Enter'
    h.rows.focus()
    const event = h.enter({ altKey: true })
    expect(h.deps.handleGlobalKeydown).toHaveBeenCalledExactlyOnceWith(event)
    expect(event.defaultPrevented).toBe(true)
    expect(h.deps.loadDir).not.toHaveBeenCalled()
  } finally { h.cleanup() }
})

it('leaves the path bar and a search alone when a folder is opened, because it may fail', async () => {
  const deps = makeDeps()
  deps.isSearchSessionEnabled = () => true
  await useExplorerInputHandlers(deps).handleOpenEntry({ name: 'private', path: '/private', kind: 'dir', iconId: 0 })
  expect(deps.loadDir).toHaveBeenCalledExactlyOnceWith('/private')
  expect(deps.setPathInput).not.toHaveBeenCalled()
  expect(deps.transitionToAddressMode).not.toHaveBeenCalled()
})

it('asks for an archive in the Wastebasket to be restored instead of extracting it there', async () => {
  const deps = makeDeps()
  deps.currentView = () => 'trash'
  deps.canExtractPaths = vi.fn(async () => true)
  const { handleOpenEntry } = useExplorerInputHandlers(deps)
  await handleOpenEntry({ name: 'photos.tar.gz', path: '/trash/files/photos.tar.gz', kind: 'file', iconId: 0 })
  expect(deps.showToast).toHaveBeenCalledExactlyOnceWith('Restore this archive before extracting it.')
  expect(deps.extractEntries).not.toHaveBeenCalled()
  expect(deps.open).not.toHaveBeenCalled()
  await handleOpenEntry({ name: 'photo.jpg', path: '/trash/files/photo.jpg', kind: 'file', iconId: 0 })
  expect(deps.open).toHaveBeenCalledOnce()
})

it('Escape closes the focused dialog, or the one on top when focus was lost to the page', () => {
  const closed: string[] = []
  document.body.innerHTML = '<div role="dialog" id="below"><button></button></div><div role="dialog" id="top"></div>'
  for (const dialog of document.querySelectorAll('[role="dialog"]')) {
    dialog.addEventListener('keydown', () => closed.push(dialog.id))
  }
  const deps = makeDeps()
  const { handleDocumentKeydown } = useExplorerInputHandlers(deps)
  document.addEventListener('keydown', handleDocumentKeydown, true)
  const escape = (target: Element) =>
    target.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
  try {
    escape(document.body)
    expect(closed).toEqual(['top'])
    escape(document.querySelector('#below button')!)
    expect(closed).toEqual(['top', 'below'])
    expect(deps.transitionToAddressMode).not.toHaveBeenCalled()
  } finally {
    document.removeEventListener('keydown', handleDocumentKeydown, true)
    document.body.innerHTML = ''
  }
})

it('connects a starred server before it is opened, and opens other folders directly', async () => {
  const deps = { ...makeDeps(), currentView: () => 'starred' as const }
  const { handleOpenEntry } = useExplorerInputHandlers(deps)
  await handleOpenEntry({ name: 'SMB (nas/docs)', path: 'smb://nas/docs', kind: 'dir', iconId: 0 })
  expect(deps.openPartition).toHaveBeenCalledWith('smb://nas/docs')
  expect(deps.loadDir).not.toHaveBeenCalled()
  for (const path of ['/home/me', 'rclone://work/docs']) {
    await handleOpenEntry({ name: 'folder', path, kind: 'dir', iconId: 0 })
    expect(deps.loadDir).toHaveBeenLastCalledWith(path)
  }
  expect(deps.openPartition).toHaveBeenCalledTimes(1)
})

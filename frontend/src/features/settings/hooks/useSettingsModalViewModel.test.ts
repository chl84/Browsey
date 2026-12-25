import { get } from 'svelte/store'
import { describe, expect, it, vi } from 'vitest'

import { DEFAULT_SETTINGS, rarSupportNote, type Settings } from '../settingsTypes'
import { createSettingsModalViewModel } from './useSettingsModalViewModel'

const buildDeps = () => ({
  onClose: vi.fn(),
  onChangeShortcut: vi.fn(async () => {}),
  onRestoreDefaults: vi.fn(async () => {}),
  onClearThumbCache: vi.fn(async () => {}),
  onClearCloudOpenCache: vi.fn(async () => {}),
  onClearStars: vi.fn(async () => {}),
  onClearBookmarks: vi.fn(async () => {}),
  onClearRecents: vi.fn(async () => {}),
})

describe('createSettingsModalViewModel filtering', () => {
  it('uses current RAR capability wording rather than the old unsupported-extraction claim', () => {
    expect(rarSupportNote).toBe(
      'RAR extraction supports compressed entries and passwords. Creating RAR archives is not supported.',
    )
    const vm = createSettingsModalViewModel(buildDeps())
    vm.filter.set(rarSupportNote)
    expect(vm.buildFilterModel({ ...DEFAULT_SETTINGS })).toMatchObject({
      showArchives: true,
      showRarNoteRow: true,
    })
    vm.filter.set('currently unsupported (fail fast)')
    expect(vm.buildFilterModel({ ...DEFAULT_SETTINGS }).showRarNoteRow).toBe(false)
  })

  it.each(['compressed entries', 'passwords', 'creating rar'])('finds the RAR capability note for %s', filter => {
    const vm = createSettingsModalViewModel(buildDeps())
    vm.filter.set(filter)
    expect(vm.buildFilterModel({ ...DEFAULT_SETTINGS })).toMatchObject({
      showArchives: true,
      showRarNoteRow: true,
    })
  })

  it.each(['recovery', 'undo', 'backups', 'disk space', 'stored data', 'backup details'])('finds backup diagnostics for %s', filter => {
    const vm = createSettingsModalViewModel(buildDeps())
    vm.filter.set(filter)
    expect(vm.buildFilterModel({ ...DEFAULT_SETTINGS }).showData).toBe(true)
  })
  it('shows cloud thumbs row for cloud-thumb specific filter text', () => {
    const vm = createSettingsModalViewModel(buildDeps())
    vm.filter.set('cloud thumbs')

    const model = vm.buildFilterModel({ ...DEFAULT_SETTINGS, cloudThumbs: true })
    expect(model.showThumbnails).toBe(true)
    expect(model.showCloudThumbsRow).toBe(true)
  })

  it('matches cloud thumbs row by network usage helper text', () => {
    const vm = createSettingsModalViewModel(buildDeps())
    vm.filter.set('network usage')

    const model = vm.buildFilterModel({ ...DEFAULT_SETTINGS })
    expect(model.showCloudThumbsRow).toBe(true)
  })

  it('restoreDefaults resets cloudThumbs back to false', () => {
    const vm = createSettingsModalViewModel(buildDeps())
    let next = { ...DEFAULT_SETTINGS, cloudThumbs: true }

    vm.restoreDefaults((value) => {
      next = value
    })

    expect(next.cloudThumbs).toBe(false)
  })

  it('restoreDefaults resets representative Linux-facing settings back to defaults', () => {
    const vm = createSettingsModalViewModel(buildDeps())
    let next: Settings = {
      ...DEFAULT_SETTINGS,
      cloudEnabled: true,
      mountsPollMs: 1200,
      doubleClickMs: 550,
      logLevel: 'debug' as const,
      rclonePath: '/usr/local/bin/rclone',
      scrollbarWidth: 15,
    }

    vm.restoreDefaults((value) => {
      next = value
    })

    expect(next.cloudEnabled).toBe(DEFAULT_SETTINGS.cloudEnabled)
    expect(next.mountsPollMs).toBe(DEFAULT_SETTINGS.mountsPollMs)
    expect(next.doubleClickMs).toBe(DEFAULT_SETTINGS.doubleClickMs)
    expect(next.logLevel).toBe(DEFAULT_SETTINGS.logLevel)
    expect(next.rclonePath).toBe(DEFAULT_SETTINGS.rclonePath)
    expect(next.scrollbarWidth).toBe(DEFAULT_SETTINGS.scrollbarWidth)
  })

  it('restoreDefaults resets the full settings object back to DEFAULT_SETTINGS', () => {
    const vm = createSettingsModalViewModel(buildDeps())
    let next: Settings = {
      startDir: '/tmp/browsey',
      defaultView: 'grid',
      foldersFirst: false,
      hiddenFilesLast: false,
      showHidden: true,
      confirmDelete: false,
      sortField: 'size',
      sortDirection: 'desc',
      density: 'compact',
      themeMode: 'system',
      archiveName: 'Release',
      archiveLevel: 9,
      openDestAfterExtract: true,
      videoThumbs: false,
      cloudThumbs: true,
      cloudEnabled: true,
      hardwareAcceleration: true,
      ffmpegPath: '/usr/local/bin/ffmpeg',
      thumbCacheMb: 512,
      mountsPollMs: 2400,
      doubleClickMs: 450,
      logLevel: 'info',
      rclonePath: '/usr/local/bin/rclone',
      highContrast: true,
      scrollbarWidth: 14,
    }

    vm.restoreDefaults((value) => {
      next = value
    })

    expect(next).toEqual(DEFAULT_SETTINGS)
  })

  it('restoreDefaults can preserve the current filter when requested', () => {
    const vm = createSettingsModalViewModel(buildDeps())
    let next = { ...DEFAULT_SETTINGS, cloudEnabled: true }
    vm.filter.set('cloud')

    vm.restoreDefaults(
      (value) => {
        next = value
      },
      { clearFilter: false },
    )

    expect(next.cloudEnabled).toBe(false)
    expect(vm.buildFilterModel({ ...DEFAULT_SETTINGS }).showCloud).toBe(true)
  })

  it('shows the cloud section for cloud enable filter text', () => {
    const vm = createSettingsModalViewModel(buildDeps())
    vm.filter.set('enable cloud')

    const model = vm.buildFilterModel({ ...DEFAULT_SETTINGS })
    expect(model.showCloud).toBe(true)
    expect(model.showCloudEnabledRow).toBe(true)
  })

  it('shows the performance section for mount refresh helper text', () => {
    const vm = createSettingsModalViewModel(buildDeps())
    vm.filter.set('removable media')

    const model = vm.buildFilterModel({ ...DEFAULT_SETTINGS })
    expect(model.showPerformance).toBe(true)
    expect(model.showMountsPollRow).toBe(true)
  })
})

it.each(['Tab', 'Enter', ' ', 'ArrowDown'])('does not bind the bare navigation key %s', key => {
  const deps = buildDeps()
  const vm = createSettingsModalViewModel(deps)
  vm.beginShortcutCapture('delete_to_wastebasket')
  vm.handleWindowKeydown(new KeyboardEvent('keydown', { key, cancelable: true }), true)
  expect(deps.onChangeShortcut).not.toHaveBeenCalled()
})

describe('shortcut capture', () => {
  const capture = () => {
    const deps = buildDeps()
    const vm = createSettingsModalViewModel(deps)
    vm.beginShortcutCapture('delete_to_wastebasket')
    const press = (key: string, init: KeyboardEventInit = {}) => {
      const event = new KeyboardEvent('keydown', { key, cancelable: true, ...init })
      vm.handleWindowKeydown(event, true)
      return event
    }
    return { deps, vm, press }
  }

  it.each([false, true])('is left with Tab, which moves on as usual (Shift: %s)', (shiftKey) => {
    const { deps, vm, press } = capture()
    expect(press('Tab', { shiftKey }).defaultPrevented).toBe(false)
    expect(get(vm.shortcutCaptureId)).toBeNull()
    expect(deps.onChangeShortcut).not.toHaveBeenCalled()
  })

  it('says why a key on its own is not accepted and keeps waiting', () => {
    const { deps, vm, press } = capture()
    press('Control', { ctrlKey: true })
    expect(get(vm.shortcutCaptureError)).toBe('')
    expect(press('Enter').defaultPrevented).toBe(true)
    expect(get(vm.shortcutCaptureError)).toBe('Press this key together with Ctrl or Alt.')
    press('\u00E6', { ctrlKey: true })
    expect(get(vm.shortcutCaptureError)).toBe('This key cannot be used in a shortcut. Press another one.')
    expect(get(vm.shortcutCaptureId)).toBe('delete_to_wastebasket')
    expect(deps.onChangeShortcut).not.toHaveBeenCalled()
  })

  it('still accepts a navigation key together with Ctrl', () => {
    const { deps, press } = capture()
    press('Enter', { ctrlKey: true })
    expect(deps.onChangeShortcut).toHaveBeenCalledExactlyOnceWith('delete_to_wastebasket', 'Ctrl+Enter')
  })
})

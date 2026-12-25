import { beforeEach, describe, expect, it, vi } from 'vitest'
import {
  clearSharedSystemClipboard,
  foreignSystemClipboard,
  markSystemClipboardOlder,
  markSystemClipboardSeen,
  resetSystemClipboardSyncForTests,
  settleSystemClipboardWritesForTests,
  sharedSystemClipboard,
  systemClipboardMayHaveFiles,
  writeSystemClipboard,
} from './systemClipboardSync'

const clipboard = vi.hoisted(() => ({
  copyPathsToSystemClipboard: vi.fn(), getSystemClipboardPaths: vi.fn(), clearSystemClipboard: vi.fn(),
}))
vi.mock('../services/clipboard.service', () => clipboard)

const empty = { code: 'clipboard_empty', message: 'No file paths found in system clipboard' }
const unreadable = { code: 'clipboard_read_failed', message: 'Clipboard selection is too large' }

/** A desktop clipboard that every test can also change from the outside. */
let desktop: { mode: string; paths: string[] } | null

beforeEach(() => {
  vi.resetAllMocks()
  resetSystemClipboardSyncForTests()
  desktop = null
  clipboard.getSystemClipboardPaths.mockImplementation(async () => {
    if (!desktop) throw empty
    return desktop
  })
  clipboard.copyPathsToSystemClipboard.mockImplementation(async (paths: string[], mode = 'copy') => { desktop = { mode, paths } })
  clipboard.clearSystemClipboard.mockImplementation(async () => { desktop = null })
})

const write = async (paths: string[], mode: 'copy' | 'cut') => {
  await writeSystemClipboard(paths, mode)
  await settleSystemClipboardWritesForTests()
}

describe('which selection is newest', () => {
  it('counts every later selection elsewhere as newer, also one with the same files in another mode', async () => {
    await write(['/a', '/b'], 'copy')
    expect(await foreignSystemClipboard()).toBeNull()
    desktop = { mode: 'copy', paths: ['/b', '/a'] }
    expect(await foreignSystemClipboard()).toBeNull()
    desktop = { mode: 'cut', paths: ['/a', '/b'] }
    expect(await foreignSystemClipboard()).toEqual({ mode: 'cut', paths: ['/a', '/b'] })
  })

  it('keeps an earlier local copy, still on its way to the desktop, older than a cloud copy', async () => {
    let finish!: () => void
    clipboard.copyPathsToSystemClipboard.mockImplementationOnce((paths: string[]) => new Promise<void>(resolve => {
      finish = () => { desktop = { mode: 'copy', paths }; resolve() }
    }))
    const local = writeSystemClipboard(['/a'], 'copy')
    markSystemClipboardOlder()
    finish()
    await local
    expect(await foreignSystemClipboard()).toBeNull()
    desktop = { mode: 'copy', paths: ['/newer'] }
    expect(await foreignSystemClipboard()).toEqual({ mode: 'copy', paths: ['/newer'] })
  })

  it('refuses to guess when the desktop holds a selection that cannot be read', async () => {
    await write(['/a'], 'copy')
    clipboard.getSystemClipboardPaths.mockRejectedValue(unreadable)
    await expect(foreignSystemClipboard()).rejects.toEqual(unreadable)
    clipboard.getSystemClipboardPaths.mockRejectedValue(new Error('wl-paste not found'))
    expect(await foreignSystemClipboard()).toBeNull()
  })
})

describe('clearing after a move', () => {
  it('clears its own cut, in the form the desktop returns it', async () => {
    clipboard.copyPathsToSystemClipboard.mockImplementationOnce(async () => { desktop = { mode: 'cut', paths: ['/real/a'] } })
    await write(['/link/a'], 'cut')
    await clearSharedSystemClipboard(sharedSystemClipboard())
    expect(clipboard.clearSystemClipboard).toHaveBeenCalledOnce()
    expect(sharedSystemClipboard()).toBeNull()
    expect(await foreignSystemClipboard()).toBeNull()
  })

  it.each([
    ['other files', () => { desktop = { mode: 'copy', paths: ['/b'] } }],
    ['text', () => { desktop = null }],
    ['something unreadable', () => { clipboard.getSystemClipboardPaths.mockRejectedValue(unreadable) }],
  ])('leaves %s that came later', async (_what, change) => {
    await write(['/a'], 'cut')
    const cut = sharedSystemClipboard()
    change()
    await clearSharedSystemClipboard(cut).catch(() => {})
    expect(clipboard.clearSystemClipboard).not.toHaveBeenCalled()
  })

  it('leaves a newer selection of its own that is made while the desktop is read', async () => {
    await write(['/a'], 'cut')
    const cut = sharedSystemClipboard()
    clipboard.getSystemClipboardPaths.mockImplementationOnce(async () => {
      markSystemClipboardSeen({ mode: 'cut', paths: ['/a'] })
      return desktop
    })
    await clearSharedSystemClipboard(cut)
    expect(clipboard.clearSystemClipboard).not.toHaveBeenCalled()
  })

  it('does not take what another application holds for its own after a write that had no effect', async () => {
    desktop = { mode: 'cut', paths: ['/theirs'] }
    clipboard.copyPathsToSystemClipboard.mockResolvedValueOnce(undefined)
    await write(['/a'], 'cut')
    expect(sharedSystemClipboard()).toBeNull()
    clipboard.copyPathsToSystemClipboard.mockRejectedValueOnce(new Error('xclip not found'))
    await expect(writeSystemClipboard(['/theirs'], 'cut')).rejects.toThrow('xclip not found')
    await settleSystemClipboardWritesForTests()
    expect(sharedSystemClipboard()).toBeNull()
  })
})

it('offers Paste unless the desktop is known to hold no files', async () => {
  expect(await systemClipboardMayHaveFiles()).toBe(false)
  desktop = { mode: 'copy', paths: ['/a'] }
  expect(await systemClipboardMayHaveFiles()).toBe(true)
  clipboard.getSystemClipboardPaths.mockRejectedValueOnce(unreadable)
  expect(await systemClipboardMayHaveFiles()).toBe(true)
})

import { describe, expect, it, vi } from 'vitest'
import { get } from 'svelte/store'
import {
  createRemoveBookmarkModal,
  formatRemoveBookmarkMessage,
} from './removeBookmarkModal'

const target = { label: 'Saved documents', path: '/mock/Documents' }

const setup = () => {
  const deps = {
    removeBookmark: vi.fn<(path: string) => Promise<void>>().mockResolvedValue(undefined),
    onRemoved: vi.fn<(path: string) => void>(),
    showToast: vi.fn(),
  }
  return { deps, modal: createRemoveBookmarkModal(deps) }
}

describe('remove bookmark confirmation', () => {
  it('formats a warning naming the bookmark and clarifying the folder is kept', () => {
    expect(formatRemoveBookmarkMessage(null)).toBe('')
    expect(formatRemoveBookmarkMessage(target)).toBe(
      'Remove bookmark "Saved documents" (/mock/Documents)? The folder itself will not be deleted.',
    )
    expect(formatRemoveBookmarkMessage({ label: '/mock/Documents', path: '/mock/Documents' })).toBe(
      'Remove bookmark "/mock/Documents"? The folder itself will not be deleted.',
    )
    expect(formatRemoveBookmarkMessage({ label: '   ', path: '/mock/Documents' })).toBe(
      'Remove bookmark "/mock/Documents"? The folder itself will not be deleted.',
    )
  })

  it('does not remove a bookmark before confirmation or after cancellation', async () => {
    const { deps, modal } = setup()
    await modal.confirm()
    modal.open(target)
    expect(deps.removeBookmark).not.toHaveBeenCalled()
    expect(deps.onRemoved).not.toHaveBeenCalled()
    modal.close()
    await modal.confirm()
    expect(deps.removeBookmark).not.toHaveBeenCalled()
    expect(deps.onRemoved).not.toHaveBeenCalled()
  })

  it('locks confirmation and cancellation until removal finishes', async () => {
    const { deps, modal } = setup()
    let finish!: () => void
    deps.removeBookmark.mockReturnValue(new Promise<void>((resolve) => { finish = resolve }))

    modal.open(target)
    const running = modal.confirm()
    await modal.confirm()
    modal.close()
    modal.open({ label: 'Other', path: '/mock/Other' })

    expect(get(modal.state)).toEqual({ target, busy: true })
    expect(deps.removeBookmark).toHaveBeenCalledTimes(1)
    expect(deps.removeBookmark).toHaveBeenCalledWith(target.path)
    expect(deps.onRemoved).not.toHaveBeenCalled()

    finish()
    await running

    expect(get(modal.state)).toEqual({ target: null, busy: false })
    expect(deps.onRemoved).toHaveBeenCalledTimes(1)
    expect(deps.onRemoved).toHaveBeenCalledWith(target.path)
    expect(deps.showToast).not.toHaveBeenCalled()
  })

  it('keeps the bookmark in local state and shows a toast if removal fails', async () => {
    const { deps, modal } = setup()
    deps.removeBookmark.mockRejectedValue({ code: 'bookmarks_write_failed', message: 'database locked' })

    modal.open(target)
    await modal.confirm()

    expect(deps.removeBookmark).toHaveBeenCalledTimes(1)
    expect(deps.onRemoved).not.toHaveBeenCalled()
    expect(deps.showToast).toHaveBeenCalledWith('Could not remove bookmark: database locked')
    expect(get(modal.state)).toEqual({ target: null, busy: false })
  })
})

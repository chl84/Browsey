import { get, writable } from 'svelte/store'
import { getErrorMessage } from '@/shared/lib/error'

export type BookmarkTarget = {
  label: string
  path: string
}

type State = {
  target: BookmarkTarget | null
  busy: boolean
}

type Deps = {
  removeBookmark: (path: string) => Promise<void>
  onRemoved: (path: string) => void
  showToast: (message: string, durationMs?: number) => void
}

export const formatRemoveBookmarkMessage = (target: BookmarkTarget | null): string => {
  if (!target) return ''
  const label = target.label.trim() || target.path
  const location = target.path && target.path !== label ? ` (${target.path})` : ''
  return `Remove bookmark "${label}"${location}? The folder itself will not be deleted.`
}

export const createRemoveBookmarkModal = (deps: Deps) => {
  const state = writable<State>({ target: null, busy: false })

  const open = (target: BookmarkTarget) => {
    if (get(state).busy) return
    state.set({ target, busy: false })
  }

  const close = () => {
    if (get(state).busy) return
    state.set({ target: null, busy: false })
  }

  const confirm = async () => {
    const current = get(state)
    if (!current.target || current.busy) return
    const { target } = current
    state.set({ target, busy: true })
    try {
      await deps.removeBookmark(target.path)
      deps.onRemoved(target.path)
    } catch (error) {
      deps.showToast(`Could not remove bookmark: ${getErrorMessage(error)}`)
    } finally {
      state.set({ target: null, busy: false })
    }
  }

  return { state, open, close, confirm }
}

import { writable } from 'svelte/store'
import { getErrorMessage } from '@/shared/lib/error'
import { cloudDisplayPath } from '../cloudPaths'
import { createFile } from '../services/files.service'

type Deps = {
  getCurrentPath: () => string | null
  loadPath: (path: string) => Promise<void>
  showToast: (msg: string) => void
}

export type NewFileState = {
  open: boolean
  error: string
}

export const createNewFileModal = (deps: Deps) => {
  const { getCurrentPath, loadPath, showToast } = deps
  const state = writable<NewFileState>({ open: false, error: '' })
  let folder: string | null = null
  let busy = false
  let dialogGeneration = 0

  const defaultName = () => ''

  const open = () => {
    ++dialogGeneration
    // A slow navigation can finish behind the dialog. Create where the user asked for it.
    folder = getCurrentPath()
    state.set({ open: true, error: '' })
    return defaultName()
  }

  const close = () => {
    ++dialogGeneration
    state.set({ open: false, error: '' })
  }

  const confirm = async (name: string): Promise<string | null> => {
    const trimmed = name.trim()
    if (!trimmed) {
      state.update((s) => ({ ...s, error: 'File name cannot be empty' }))
      return null
    }
    const base = folder
    if (!base) {
      showToast('No current path')
      return null
    }
    if (busy) return null
    busy = true
    const generation = dialogGeneration
    state.update((s) => ({ ...s, error: '' }))
    try {
      const created: string = await createFile(base, name)
      if (generation === dialogGeneration) close()
      if (getCurrentPath() === base) {
        try { await loadPath(base) }
        catch {
          if (getCurrentPath() === base) showToast('File created, but refresh failed. Press F5 to refresh.')
        }
      } else showToast(`File created in ${cloudDisplayPath(base)}`)
      return created
    } catch (err) {
      const msg = getErrorMessage(err)
      if (generation === dialogGeneration) state.update((s) => ({ ...s, error: msg }))
      else showToast(`File creation failed: ${msg}`)
      return null
    } finally {
      busy = false
    }
  }

  return {
    state,
    open,
    close,
    confirm,
    defaultName,
  }
}

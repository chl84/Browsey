import { invoke } from '@/shared/lib/tauri'

export type WindowControlPolicy = {
  minimize: boolean
  maximize: boolean
}

export const fetchWindowControlPolicy = () =>
  invoke<WindowControlPolicy>('get_window_control_policy')

/** Cancels running work, waits for it to clean up, and closes the window. */
export const confirmClose = () => invoke<void>('confirm_close')

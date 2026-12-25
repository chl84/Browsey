import { invoke } from '@/shared/lib/tauri'

// The backend keeps the kind of a cloud item, so Starred can show it offline.
export const toggleStar = (path: string, isDir: boolean) =>
  invoke<boolean>('toggle_star', { path, isDir })

import { expect, it, vi } from 'vitest'
import { get } from 'svelte/store'
import { createActivity } from './hooks/createActivity'
import { createDeleteConfirmModal } from './modals/deleteConfirmModal'
import type { Entry } from './model/types'

const mocks = vi.hoisted(() => ({ stat: vi.fn(), remove: vi.fn(), cancel: vi.fn() }))
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }))
vi.mock('./services/activity.service', () => ({ cancelTask: mocks.cancel }))
vi.mock('@/features/network', () => ({
  statCloudEntry: mocks.stat, deleteCloudFile: mocks.remove,
  deleteCloudDirRecursive: vi.fn(), trashCloudEntries: vi.fn(),
}))

it('stops a permanent cloud deletion when Cancel lands between two items', async () => {
  mocks.cancel.mockRejectedValue({ code: 'task_not_found', message: 'Task not found or already finished' })
  const activityApi = createActivity()
  mocks.stat.mockImplementation(async (path: string) => {
    if (path.endsWith('/b')) get(activityApi.activity)?.cancel?.()
    return { kind: 'file' }
  })
  const modal = createDeleteConfirmModal({ activityApi, reloadCurrent: vi.fn(async () => {}), showToast: vi.fn() })
  modal.open(['a', 'b', 'c'].map((name): Entry => ({ name, path: `rclone://work/${name}`, kind: 'file', iconId: 0 })))
  await modal.confirm()
  expect(mocks.remove.mock.calls.map(([path]) => path)).toEqual(['rclone://work/a'])
})

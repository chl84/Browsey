import { beforeEach, expect, it, vi } from 'vitest'
import type { Entry } from '../model/types'
import { findVanishedEntries } from './vanishedEntries'

const entryKind = vi.hoisted(() => vi.fn())
vi.mock('../services/files.service', () => ({ entryKind }))

const item = (path: string, kind: Entry['kind'] = 'file'): Entry => ({ path, name: path, kind, iconId: 0 })

beforeEach(() => { entryKind.mockReset() })

it('reports only entries that are certainly gone', async () => {
  entryKind.mockImplementation(async (path: string) => {
    if (path === '/gone.txt') throw { code: 'not_found', message: 'Path does not exist' }
    if (path === '/denied.txt') throw { code: 'permission_denied', message: 'Permission denied' }
    if (path === '/odd.txt') throw new Error('No such file or directory')
    return 'file'
  })
  const entries = ['/kept.txt', '/gone.txt', '/denied.txt', '/odd.txt'].map(path => item(path))
  expect(await findVanishedEntries(entries)).toEqual(new Set(['/gone.txt']))
})

it('does not check links, which may point nowhere, or cloud files', async () => {
  entryKind.mockRejectedValue({ code: 'not_found', message: 'Path does not exist' })
  expect(await findVanishedEntries([item('/dangling', 'link'), item('rclone://work/a.txt')])).toEqual(new Set())
  expect(entryKind).not.toHaveBeenCalled()
})

it('leaves a very large selection to the new listing', async () => {
  const entries = Array.from({ length: 201 }, (_, i) => item(`/many/${i}`))
  expect(await findVanishedEntries(entries)).toEqual(new Set())
  expect(entryKind).not.toHaveBeenCalled()
})

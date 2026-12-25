import { describe, expect, it, vi } from 'vitest'
import type { Entry } from '../model/types'
import { modifiedBucket, modifiedFilterRank, typeLabel } from './columnBuckets'

const makeEntry = (overrides: Partial<Entry>): Entry => ({
  name: 'item',
  path: '/tmp/item',
  kind: 'file',
  iconId: 0,
  ...overrides,
})

describe('typeLabel', () => {
  it('returns dir for directories even when ext is present', () => {
    const entry = makeEntry({
      name: 'folder.with.dot',
      path: '/tmp/folder.with.dot',
      kind: 'dir',
      ext: 'dot',
    })
    expect(typeLabel(entry)).toBe('dir')
  })

  it('returns lowercase ext for files', () => {
    const entry = makeEntry({
      name: 'Report.PDF',
      path: '/tmp/Report.PDF',
      kind: 'file',
      ext: 'PDF',
    })
    expect(typeLabel(entry)).toBe('pdf')
  })
})

it('groups modification dates by calendar day and never overstates their age', () => {
  vi.useFakeTimers()
  vi.setSystemTime(new Date(2026, 11, 25, 9, 0))
  try {
    expect(modifiedBucket('2026-12-25 00:05')?.label).toBe('Today')
    expect(modifiedBucket('2026-12-24 23:00')?.label).toBe('Yesterday')
    expect(modifiedBucket('2026-12-23 21:00')?.label).toBe('2 days ago')
    expect(modifiedBucket('2025-12-24 09:00')?.label).toBe('1 year ago')
  } finally { vi.useRealTimers() }
})

describe('modification date groups', () => {
  const daysBefore = (days: number) => {
    const date = new Date(2026, 11, 25 - days)
    const part = (value: number) => String(value).padStart(2, '0')
    return `${date.getFullYear()}-${part(date.getMonth() + 1)}-${part(date.getDate())} 23:59`
  }

  it.each([
    [-1, 'Today', 0],
    [0, 'Today', 0],
    [1, 'Yesterday', 1],
    [2, '2 days ago', 2],
    [6, '6 days ago', 6],
    [7, '1 week ago', 7],
    [13, '1 week ago', 7],
    [14, '2 weeks ago', 14],
    [29, '4 weeks ago', 28],
    [30, '1 month ago', 30],
    [59, '1 month ago', 30],
    [60, '2 months ago', 60],
    [364, '11 months ago', 330],
    [365, '1 year ago', 365],
    [729, '1 year ago', 365],
    [730, '2 years ago', 730],
  ])('puts a file from %s days ago under %s', (days, label, rank) => {
    vi.useFakeTimers()
    // Early in the day, when files from yesterday evening are only hours old.
    vi.setSystemTime(new Date(2026, 11, 25, 0, 5))
    try {
      expect(modifiedBucket(daysBefore(days))).toEqual({ label, rank })
      expect(modifiedFilterRank(`modified:${label}`)).toBe(rank)
    } finally { vi.useRealTimers() }
  })

  it.each(['', '2026-13-01 10:00', '2026-02-30 10:00', '2026-02-20 24:00', '2026-02-20 10:60', '2026-02-20'])(
    'has no group for the invalid date "%s"', (value) => {
      expect(modifiedBucket(value)).toBeNull()
    })
})

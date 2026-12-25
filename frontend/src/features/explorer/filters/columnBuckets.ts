import type { Entry } from '../model/types'

export type RankedBucket = {
  label: string
  rank: number
}

const MS_PER_DAY = 1000 * 60 * 60 * 24
const KB = 1024
const MB = 1024 * KB
const GB = 1024 * MB
const TB = 1024 * GB

const SIZE_BUCKETS: Array<[number, string]> = [
  [10 * KB, '0–10 KB'],
  [100 * KB, '10–100 KB'],
  [MB, '100 KB–1 MB'],
  [10 * MB, '1–10 MB'],
  [100 * MB, '10–100 MB'],
  [GB, '100 MB–1 GB'],
  [10 * GB, '1–10 GB'],
  [100 * GB, '10–100 GB'],
  [TB, '100 GB–1 TB'],
]

const sizeLabelRank = new Map<string, number>(SIZE_BUCKETS.map(([limit, label]) => [label, limit]))

// Days are counted in UTC, where all of them are equally long.
const calendarDay = (year: number, month: number, day: number) => Date.UTC(year, month, day) / MS_PER_DAY

const parseCalendarDay = (value: string): number | null => {
  const match = value.trim().match(/^(\d{4})-(\d{2})-(\d{2})[ T]([01]\d|2[0-3]):[0-5]\d$/)
  if (!match) return null

  const day = calendarDay(Number(match[1]), Number(match[2]) - 1, Number(match[3]))
  // Reject overflows that Date normalizes (e.g. month 13 -> next year).
  const normalized = new Date(day * MS_PER_DAY).toISOString().slice(0, 10)
  return normalized === `${match[1]}-${match[2]}-${match[3]}` ? day : null
}

const daysSince = (day: number) => {
  const now = new Date()
  return calendarDay(now.getFullYear(), now.getMonth(), now.getDate()) - day
}

const agoBucket = (count: number, unit: string, daysPerUnit: number): RankedBucket => ({
  label: count === 1 ? `1 ${unit} ago` : `${count} ${unit}s ago`,
  rank: count * daysPerUnit,
})

const modifiedRankFromLabel = (label: string): number => {
  if (label === 'Today') return 0
  if (label === 'Yesterday') return 1

  const days = label.match(/^(\d+) days ago$/)
  if (days) return Number(days[1])

  const weeks = label.match(/^(\d+) week(?:s)? ago$/)
  if (weeks) return Number(weeks[1]) * 7

  const months = label.match(/^(\d+) month(?:s)? ago$/)
  if (months) return Number(months[1]) * 30

  const years = label.match(/^(\d+) year(?:s)? ago$/)
  if (years) return Number(years[1]) * 365

  return Number.MAX_SAFE_INTEGER
}

export const typeLabel = (entry: Entry): string => {
  if (entry.kind === 'dir') return 'dir'
  if (entry.ext && entry.ext.length > 0) return entry.ext.toLowerCase()
  if (entry.kind) return entry.kind.toLowerCase()
  return ''
}

export const modifiedBucket = (modified?: string | null): RankedBucket | null => {
  const day = modified ? parseCalendarDay(modified) : null
  if (day === null) return null
  const days = daysSince(day)
  if (days <= 0) return { label: 'Today', rank: 0 }
  if (days === 1) return { label: 'Yesterday', rank: 1 }
  // Rounded down, so that a group never makes its files look older than they are.
  if (days < 7) return agoBucket(days, 'day', 1)
  if (days < 30) return agoBucket(Math.floor(days / 7), 'week', 7)
  // The last days before a year would otherwise count as a twelfth month.
  if (days < 365) return agoBucket(Math.min(11, Math.floor(days / 30)), 'month', 30)
  return agoBucket(Math.floor(days / 365), 'year', 365)
}

export const modifiedFilterRank = (id: string): number => {
  const label = id.startsWith('modified:') ? id.slice('modified:'.length) : id
  return modifiedRankFromLabel(label)
}

export const sizeBucket = (size: number): RankedBucket | null => {
  for (const [limit, label] of SIZE_BUCKETS) {
    if (size <= limit) return { label, rank: limit }
  }
  const over = Math.max(1, Math.floor(size / TB))
  return { label: 'Over 1 TB', rank: over * TB }
}

export const sizeFilterRank = (id: string): number => {
  const label = id.startsWith('size:') ? id.slice('size:'.length) : id
  if (label === 'Over 1 TB') return Number.MAX_SAFE_INTEGER - 1
  return sizeLabelRank.get(label) ?? Number.MAX_SAFE_INTEGER
}

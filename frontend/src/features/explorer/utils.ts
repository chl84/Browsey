import { cloudParentPath } from './cloudPaths'
import { isWindowsPath } from './helpers/location'
import type { Partition } from './model/types'
import { formatSize } from '@/shared/lib/formatSize'

// Path-shaped keys consumed by BrowseyIcon; SVG assets are bundled in the shared sprite.
export const iconPath = (file: string) => `/icons/scalable/${file}`

export const navIcon = (label: string) => {
  switch (label) {
    case 'Home':
      return iconPath('browsey/home.svg')
    case 'Recent':
      return iconPath('browsey/recent.svg')
    case 'Starred':
      return iconPath('browsey/starred.svg')
    case 'Network':
      return iconPath('browsey/network.svg')
    case 'Wastebasket':
      return iconPath('browsey/trash.svg')
    default:
      return iconPath('browsey/this_computer.svg')
  }
}

export const partitionIcon = (part: Partition) => {
  const fs = (part.fs ?? '').toLowerCase()
  if (fs === 'sftp') {
    return iconPath('browsey/network.svg')
  }
  return part.removable ? iconPath('browsey/usb_disk.svg') : iconPath('browsey/disk.svg')
}

export const normalizePath = (p: string) => {
  if (!p) return ''
  const withSlashes = isWindowsPath(p) ? p.replace(/\\/g, '/') : p
  const trimmed = withSlashes.replace(/\/+$/, '')
  if (trimmed === '') return withSlashes.startsWith('/') ? '/' : ''
  if (/^[A-Za-z]:$/.test(trimmed)) return `${trimmed}/`
  return trimmed
}

export const isUnderMount = (path: string, mount: string) => {
  if (!path || !mount) return false
  const p = normalizePath(path)
  const m = normalizePath(mount)
  return p === m || p.startsWith(`${m}/`)
}

export const parentPath = (path: string) => {
  if (path.startsWith('rclone://')) return cloudParentPath(path)
  const normalized = normalizePath(path)
  if (!normalized || normalized === '/') return '/'
  const driveRoot = normalized.match(/^([A-Za-z]:)\/?$/)
  if (driveRoot) return `${driveRoot[1]}/`
  const drivePrefix = normalized.match(/^([A-Za-z]:)\//)
  const idx = normalized.lastIndexOf('/')
  if (idx <= 0) {
    return drivePrefix ? `${drivePrefix[1]}/` : '/'
  }
  if (drivePrefix && idx === drivePrefix[1].length) {
    return `${drivePrefix[1]}/`
  }
  return normalized.slice(0, idx)
}

export { formatSize } from '@/shared/lib/formatSize'

export const formatItems = (count?: number | null) => {
  if (count === null || count === undefined) return ''
  const suffix = count === 1 ? 'item' : 'items'
  return `${count} ${suffix}`
}

export const formatSelectionLine = (count: number, noun: string, bytes?: number) => {
  if (count === 0) return ''
  const sizePart = bytes && bytes > 0 ? ` (${formatSize(bytes)})` : ''
  const suffix = count === 1 ? noun : `${noun}s`
  return `${count} ${suffix} selected${sizePart}`
}

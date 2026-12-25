import { describe, expect, it } from 'vitest'
import { emptyListMessage, entryFolder, entryLocation, entryNameParts } from './entryLabels'

const file = (name: string) => entryNameParts({ name, kind: 'file' })

describe('entry names', () => {
  it.each([
    ['report.docx', 'report', '.docx'],
    ['invoice.pdf.exe', 'invoice.pdf', '.exe'],
    ['archive.tar.gz', 'archive.tar', '.gz'],
    ['README', 'README', ''],
    ['.bashrc', '.bashrc', ''],
    ['Notes. Everything after the first sentence', 'Notes. Everything after the first sentence', ''],
    ['photo\u202Egpj.jar', 'photo‹U+202E›gpj', '.jar'],
  ])('keeps the extension of %s apart', (name, stem, extension) => {
    expect(file(name)).toEqual({ stem, extension })
  })

  it('does not split the name of a folder', () => {
    expect(entryNameParts({ name: 'v1.2', kind: 'dir' })).toEqual({ stem: 'v1.2', extension: '' })
  })
})

describe('entry folders', () => {
  const search = (path: string, currentPath = '/home/u/Documents', query = 'invoice') =>
    entryFolder({ path }, { currentPath, searchMode: true, query })

  it('shows nothing in an ordinary folder', () => {
    expect(entryFolder({ path: '/home/u/a.txt' }, { currentPath: '/home/u', searchMode: false, query: '' })).toBeNull()
  })

  it('is relative to the searched folder', () => {
    expect(search('/home/u/Documents/Client A/2026/invoice.pdf')).toBe('Client A/2026')
    expect(search('/home/u/Documents/invoice.pdf')).toBe('This folder')
    expect(search('/etc/invoice.pdf', '/')).toBe('etc')
    expect(search('rclone://work/Clients/B/invoice.pdf', 'rclone://work')).toBe('Clients/B')
  })

  it('does not mistake a folder with the same beginning for the searched one', () => {
    expect(search('/home/u/Documents 2025/invoice.pdf')).toBe('/home/u/Documents 2025')
  })

  it('says nothing about the items of the folder itself before a search has been run', () => {
    expect(search('/home/u/Documents/invoice.pdf', '/home/u/Documents', '')).toBeNull()
  })

  it.each(['Recent', 'Starred'])('shows the whole path in %s', (currentPath) => {
    expect(entryFolder({ path: '/home/u/Client A/invoice.pdf' }, { currentPath, searchMode: false, query: '' })).toBe('/home/u/Client A')
  })

  it('shows Google Drive addresses by name and marks hidden characters', () => {
    const path = 'rclone://drive//gdrive/id1~Clients/id2~invoice.pdf'
    expect(entryFolder({ path }, { currentPath: 'Starred', searchMode: false, query: '' })).toBe('rclone://drive/Clients')
    expect(entryLocation({ path })).toBe('rclone://drive/Clients/invoice.pdf')
    expect(search('/home/u/Documents/a\u202Eb/invoice.pdf')).toBe('a‹U+202E›b')
  })
})

it.each([
  ['an empty folder', {}, 'No items here.'],
  ['a folder with only hidden items', { hiddenCount: 2 }, 'Only hidden items here.'],
  ['a filter without matches', { sourceCount: 3 }, 'No items match the filter.'],
  ['a search without results', { searchMode: true, draft: 'foo ', query: 'foo' }, 'No items found.'],
  ['a search that found only hidden items', { searchMode: true, draft: 'foo', query: 'foo', hiddenCount: 1 }, 'Only hidden items found.'],
  ['a query that has not been run', { searchMode: true, draft: 'foob', query: 'foo' }, 'Press Enter to search.'],
])('explains %s', (_, reason, message) => {
  expect(emptyListMessage({ searchMode: false, draft: '', query: '', hiddenCount: 0, sourceCount: 0, ...reason })).toBe(message)
})

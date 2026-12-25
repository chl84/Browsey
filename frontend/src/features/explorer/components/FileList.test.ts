import { mount, tick, unmount } from 'svelte'
import { expect, it } from 'vitest'
import FileList from './FileList.svelte'
import { defaultColumns } from '../state/helpers'

it('shows which folder each search result is in', async () => {
  const entries = ['Client A', 'Client B'].map(folder => ({
    name: 'invoice.pdf', path: `/docs/${folder}/invoice.pdf`, kind: 'file' as const, ext: 'pdf', iconId: 16,
  }))
  const component = mount(FileList, { target: document.body,
    props: { cols: defaultColumns, searchMode: true, filteredEntries: entries, visibleEntries: entries, totalHeight: 64 } })
  await tick()
  const rows = Array.from(document.querySelectorAll('.rows .row'))
  expect(rows[0].textContent).toContain('Client A')
  expect(rows[1].textContent).toContain('Client B')
  await unmount(component)
})

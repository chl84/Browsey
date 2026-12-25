import { mount, tick, unmount } from 'svelte'
import { expect, it } from 'vitest'
import FileListHeader from './FileListHeader.svelte'
import { defaultColumns } from '../state/helpers'

it('puts every column filter button in the keyboard tab order', async () => {
  const component = mount(FileListHeader, { target: document.body, props: { cols: defaultColumns } })
  await tick()
  const buttons = Array.from(document.querySelectorAll<HTMLButtonElement>('.filter-btn'))
  expect(buttons.map(button => button.tabIndex)).toEqual([0, 0, 0, 0])
  await unmount(component)
})

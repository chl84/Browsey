import { get } from 'svelte/store'
import { expect, it } from 'vitest'
import { createCheckDuplicatesModal } from './checkDuplicatesModal'

it('lists duplicate paths exactly, including spaces at the ends of names', () => {
  const modal = createCheckDuplicatesModal({ parentPath: path => path.slice(0, path.lastIndexOf('/')) })
  modal.open({ name: 'a', path: '/data/ folder /a', kind: 'file', iconId: 0 })
  expect(get(modal.state).searchRoot).toBe('/data/ folder ')
  const paths = ['/data/copy ', '/data/copy', '/data/copy ', '']
  modal.finishScan(paths)
  expect(get(modal.state)).toMatchObject({ duplicates: ['/data/copy ', '/data/copy'], progressLabel: 'Finished: 2 identical files' })
  modal.setDuplicatePaths(paths)
  expect(get(modal.state).duplicates).toEqual(['/data/copy ', '/data/copy'])
})

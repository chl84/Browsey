import { expect, test, type Page } from '@playwright/test'

type Entry = { name: string; path: string; kind: 'file'; ext: string; size: number; modified: string; iconId: number }
type Control = {
  calls: Array<{ cmd: string; args?: Record<string, unknown> }>
  listingEntries?: Entry[]
  selectionActionsFixture?: boolean
  undoUnavailable?: string
  systemClipboard?: { mode: 'copy' | 'cut'; paths: string[] }
}

const file = (name: string): Entry => ({
  name: `${name}.txt`, path: `/mock/${name}.txt`, kind: 'file', ext: 'txt', size: 10, modified: '2026-02-20 09:15', iconId: 12,
})
const open = async (page: Page, control: Partial<Control>) => {
  await page.addInitScript(control => {
    ;(window as unknown as { __BROWSEY_E2E__: unknown }).__BROWSEY_E2E__ = { calls: [], ...control }
  }, control)
  await page.goto('/')
  await expect(page.locator('.rows .row').first()).toBeVisible()
}
const calls = async (page: Page, cmd: string) =>
  (await page.evaluate(() => (window as unknown as { __BROWSEY_E2E__: Control }).__BROWSEY_E2E__.calls))
    .filter(call => call.cmd === cmd).map(call => call.args)
const row = (page: Page, name: string) => page.locator(`.rows .row[data-path="/mock/${name}.txt"]`)
const status = (page: Page) => page.locator('.statusbar')
const list = async (page: Page, entries: Entry[]) => {
  await page.evaluate(entries => {
    ;(window as unknown as { __BROWSEY_E2E__: Control }).__BROWSEY_E2E__.listingEntries = entries
  }, entries)
  await page.keyboard.press('F5')
}

test('a filter limits Cut and the count to the listed part of the selection', async ({ page }) => {
  await open(page, { selectionActionsFixture: true, listingEntries: ['alpha', 'beta', 'gamma'].map(file) })
  await row(page, 'alpha').click()
  await page.keyboard.press('Control+A')
  await expect(status(page)).toContainText('3 files selected')
  await page.keyboard.press('g')
  await expect(page.locator('.rows .row')).toHaveCount(1)
  await expect(status(page)).toContainText('1 file selected')
  await row(page, 'gamma').click({ button: 'right' })
  await page.getByRole('menuitem', { name: /^Cut\b/ }).click()
  await expect.poll(() => calls(page, 'set_clipboard_cmd')).toEqual([{ paths: ['/mock/gamma.txt'], mode: 'cut' }])
})

test('a file that leaves the folder leaves the selection too', async ({ page }) => {
  const files = ['alpha', 'beta', 'gamma'].map(file)
  await open(page, { listingEntries: files })
  await row(page, 'alpha').click()
  await list(page, files.slice(1))
  await expect(row(page, 'alpha')).toHaveCount(0)
  await row(page, 'beta').click({ modifiers: ['Control'] })
  await row(page, 'gamma').click({ modifiers: ['Control'] })
  await expect(status(page)).toContainText('2 files selected')
  await list(page, files)
  await expect(row(page, 'alpha')).toBeVisible()
  await expect(page.locator('.rows .row.selected')).toHaveCount(2)
  await page.keyboard.press('Control+C')
  await expect.poll(() => calls(page, 'set_clipboard_cmd')).toEqual([{ paths: ['/mock/beta.txt', '/mock/gamma.txt'], mode: 'copy' }])
})

test('permanent deletion asks again, with the reason, before it gives up undo', async ({ page }) => {
  await open(page, { listingEntries: [file('large')], undoUnavailable: 'There is not enough space to keep “large.txt” for undo.' })
  const first = page.getByRole('dialog', { name: 'Delete permanently?', exact: true })
  const second = page.getByRole('dialog', { name: 'Delete without undo?', exact: true })
  const reachSecond = async () => {
    await row(page, 'large').click()
    await page.keyboard.press('Shift+Delete')
    await first.getByRole('button', { name: 'Delete', exact: true }).click()
    await expect(second).toBeVisible()
    await expect(first).toHaveCount(0)
  }
  await reachSecond()
  await expect(second).toContainText('There is not enough space to keep “large.txt” for undo.')
  await expect(second.getByRole('button', { name: 'Cancel', exact: true })).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(second).toHaveCount(0)
  expect(await calls(page, 'delete_entries')).toHaveLength(1)

  await reachSecond()
  await second.getByRole('button', { name: 'Delete', exact: true }).click()
  await expect(second).toHaveCount(0)
  await expect.poll(async () => (await calls(page, 'delete_entries')).map(args => args?.withoutUndo ?? false)).toEqual([false, false, true])
})

for (const files of [true, false]) {
  test(`the folder menu ${files ? 'offers' : 'leaves out'} Paste when another application has ${files ? '' : 'no '}files on the clipboard`, async ({ page }) => {
    await open(page, { systemClipboard: { mode: 'copy', paths: files ? ['/mock/Documents/report.txt'] : [] } })
    await page.getByRole('group', { name: 'File list', exact: true }).click({ button: 'right', position: { x: 3, y: 200 } })
    await expect(page.getByRole('menuitem', { name: 'New Folder…', exact: true })).toBeVisible()
    const paste = page.getByRole('menuitem', { name: /^Paste\b/ })
    if (!files) {
      await expect(paste).toHaveCount(0)
      return
    }
    await paste.click()
    await expect(row(page, 'report')).toBeVisible()
  })
}

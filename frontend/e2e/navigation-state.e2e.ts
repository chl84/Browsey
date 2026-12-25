import { expect, test, type Page } from '@playwright/test'

// The Desktop Chrome profile advertises Windows, which has its own delete flow.
test.use({ userAgent: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0.0.0 Safari/537.36' })

type Call = { cmd: string; args?: Record<string, unknown> }
type Control = { calls: Call[]; windowActions: string[] } & Record<string, unknown>
type Host = { __BROWSEY_E2E__: Control }

const errors = new WeakMap<Page, string[]>()
test.beforeEach(({ page }) => {
  const captured: string[] = []
  errors.set(page, captured)
  page.on('pageerror', error => captured.push(error.message))
})
test.afterEach(({ page }) => { expect(errors.get(page)).toEqual([]) })

const shell = (page: Page) => page.locator('main.shell')
const pathInput = (page: Page) => page.locator('#explorer-path-input')
const crumbs = (page: Page) => page.getByLabel('Path breadcrumbs').getByRole('button')
const bookmark = (page: Page, path: string) => page.locator(`.bookmark[data-drop-path="${path}"]`)
const row = (page: Page, name: string) => page.locator('.row', { has: page.locator('.name', { hasText: name }) })
const file = (name: string, path = `/mock/${name}`) =>
  ({ name, path, kind: 'file', ext: name.split('.').pop(), size: 8, modified: '2026-02-20 09:15', iconId: 12 })

const start = async (page: Page, options: Record<string, unknown> = {}) => {
  await page.addInitScript(given => {
    ;(window as unknown as Host).__BROWSEY_E2E__ = { calls: [], windowActions: [], failCommands: [], ...given }
  }, options)
  await page.goto('/')
  await expect(shell(page)).toHaveAttribute('data-current-path', '/mock')
  await expect(shell(page)).toHaveAttribute('aria-busy', 'false')
}
const set = (page: Page, change: Record<string, unknown>) =>
  page.evaluate(next => { Object.assign((window as unknown as Host).__BROWSEY_E2E__, next) }, change)
const calls = (page: Page, cmd: string) =>
  page.evaluate(name => (window as unknown as Host).__BROWSEY_E2E__.calls.filter(call => call.cmd === name), cmd)
const windowActions = (page: Page) => page.evaluate(() => (window as unknown as Host).__BROWSEY_E2E__.windowActions)
const emit = (page: Page, name: string, detail: unknown) =>
  page.evaluate(([event, value]) => { window.dispatchEvent(new CustomEvent(event as string, { detail: value })) }, [name, detail])
const folderChanged = async (page: Page, path: string) => {
  const before = (await calls(page, 'list_dir')).length
  await emit(page, 'browsey-e2e-dir-changed', path)
  await expect.poll(async () => (await calls(page, 'list_dir')).length).toBeGreaterThan(before)
}
const search = async (page: Page, query: string) => {
  await page.keyboard.press('Control+F')
  await page.getByLabel('Search').fill(query)
  await page.keyboard.press('Enter')
}

test('a folder that does not open leaves the breadcrumbs, the path field and the search results as they were', async ({ page }) => {
  await start(page)
  await set(page, { failCommands: ['list_dir'] })
  await row(page, 'Documents').dblclick()
  await expect(page.getByText('Simulated list_dir failure')).toBeVisible()
  await expect(crumbs(page)).toHaveText(['Root', 'mock'])

  await pathInput(page).fill('/mock/Documents')
  await pathInput(page).press('Enter')
  await expect.poll(async () => (await calls(page, 'list_dir')).at(-1)?.args?.path).toBe('/mock/Documents')
  await row(page, 'notes').click()
  await expect(crumbs(page)).toHaveText(['Root', 'mock'])

  await search(page, 'archive')
  await row(page, 'archive').dblclick()
  await expect.poll(async () => (await calls(page, 'list_dir')).at(-1)?.args?.path).toBe('/mock/Documents/archive')
  await expect(page.getByLabel('Search')).toHaveValue('archive')
  await expect(page.locator('.row')).toHaveCount(1)

  await set(page, { failCommands: [] })
  await row(page, 'archive').dblclick()
  await expect(shell(page)).toHaveAttribute('data-current-path', '/mock/Documents/archive')
  await expect(crumbs(page)).toHaveText(['Root', 'mock', 'Documents', 'archive'])
})

test('an address being typed survives changes in the folder and gives way to the listed folder afterwards', async ({ page }) => {
  await start(page)
  await pathInput(page).fill('/mock/Docu')
  await folderChanged(page, '/mock')
  await expect(pathInput(page)).toBeFocused()
  await expect(pathInput(page)).toHaveValue('/mock/Docu')

  await pathInput(page).click({ button: 'right' })
  await page.getByRole('menuitem', { name: 'Select all' }).click()
  await expect(page.getByRole('menuitem', { name: 'Select all' })).toHaveCount(0)
  await expect(pathInput(page)).toBeFocused()
  await expect(pathInput(page)).toHaveValue('/mock/Docu')

  await row(page, 'notes').click()
  await expect(pathInput(page)).toHaveValue('/mock')
  await expect(crumbs(page)).toHaveText(['Root', 'mock'])
})

test('a bookmark leaves the search, also for the searched folder and while the search is still running', async ({ page }) => {
  await start(page, { bookmarks: [{ label: 'Here', path: '/mock' }, { label: 'Papers', path: '/mock/Documents' }] })
  await search(page, 'report')
  await expect(page.locator('.row')).toHaveCount(1)
  await bookmark(page, '/mock').click()
  await expect(row(page, 'notes')).toBeVisible()
  await expect(crumbs(page)).toHaveText(['Root', 'mock'])

  await set(page, { searchHold: true })
  await search(page, 'notes')
  await expect(shell(page)).toHaveAttribute('aria-busy', 'true')
  await bookmark(page, '/mock/Documents').click()
  await expect(shell(page)).toHaveAttribute('data-current-path', '/mock/Documents')
  await expect(row(page, 'report')).toBeVisible()
  await expect(shell(page)).toHaveAttribute('aria-busy', 'false')
  await set(page, { searchHold: false })
  await page.waitForTimeout(100)
  await expect(page.locator('.row')).toHaveCount(2)
  await expect(crumbs(page)).toHaveText(['Root', 'mock', 'Documents'])
})

test('Enter presses the focused button and opens nothing when the selected file has gone', async ({ page }) => {
  await start(page, { listingEntries: [file('first.txt'), file('second.txt')] })
  await row(page, 'second').click()
  await page.getByRole('button', { name: 'Recent', exact: true }).focus()
  await page.keyboard.press('Enter')
  await expect(shell(page)).toHaveAttribute('data-current-path', 'recent://')
  expect(await calls(page, 'open_entry')).toEqual([])
  await page.getByRole('button', { name: 'Go back', exact: true }).click()

  await row(page, 'first').click()
  await set(page, { listingEntries: [file('second.txt')] })
  await folderChanged(page, '/mock')
  await expect(row(page, 'first')).toHaveCount(0)
  await page.keyboard.press('Enter')
  await page.waitForTimeout(100)
  expect(await calls(page, 'open_entry')).toEqual([])

  await row(page, 'second').click()
  await page.keyboard.press('Enter')
  await expect.poll(async () => (await calls(page, 'open_entry')).length).toBe(1)
})

test('a held Backspace empties the filter without leaving the folder, and any letter starts a new one', async ({ page }) => {
  await start(page)
  await row(page, 'Documents').dblclick()
  await expect(shell(page)).toHaveAttribute('data-current-path', '/mock/Documents')
  await row(page, 'report').click()
  await page.keyboard.type('rep')
  await expect(pathInput(page)).toHaveValue('rep')
  await expect(page.locator('.row')).toHaveCount(1)
  for (let i = 0; i < 8; i += 1) await page.keyboard.down('Backspace')
  await page.keyboard.up('Backspace')
  await expect(page.locator('.row')).toHaveCount(2)
  await expect(shell(page)).toHaveAttribute('data-current-path', '/mock/Documents')

  await page.locator('body').dispatchEvent('keydown', { key: 'ø', code: 'Semicolon', bubbles: true, cancelable: true })
  await expect(pathInput(page)).toHaveValue('ø')
  await page.keyboard.press('Escape')
  await page.keyboard.press('Escape')
  await expect(crumbs(page)).toHaveText(['Root', 'mock', 'Documents'])
  await page.keyboard.press('Backspace')
  await expect(shell(page)).toHaveAttribute('data-current-path', '/mock')
})

test('closing the window while files are deleted offers to keep working', async ({ page }) => {
  const folder = '/run/user/1000/gvfs/sftp:host=server/test'
  await page.addInitScript(path => {
    ;(window as unknown as Host).__BROWSEY_E2E__ = {
      calls: [], windowActions: [], selectionActionsFixture: true, startupPath: path, networkDeleteHold: true,
      listingSnapshot: { current: path, entries: [{ name: 'large.bin', path: `${path}/large.bin`, kind: 'file', iconId: 12, size: 1, network: true }] },
    }
  }, folder)
  await page.goto('/')
  await row(page, 'large').click()
  await page.keyboard.press('Delete')
  await expect(page.getByRole('button', { name: 'Cancel task', exact: true })).toBeVisible()

  const dialog = page.getByRole('dialog', { name: 'Close Browsey while it is working?' })
  const close = page.getByRole('button', { name: 'Close window', exact: true })
  await close.click()
  await expect(dialog).toContainText('Still running: Deleting files.')
  await expect(dialog.getByRole('button', { name: 'Keep working' })).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(dialog).toHaveCount(0)
  expect(await calls(page, 'cancel_task')).toEqual([])
  expect(await windowActions(page)).toEqual([])

  await close.click()
  await dialog.getByRole('button', { name: 'Cancel work and close' }).click()
  await expect.poll(() => windowActions(page)).toEqual(['confirmed close'])
  expect(await calls(page, 'cancel_task')).not.toEqual([])
  await set(page, { networkDeleteHold: false })
})

test('a close request held back by the backend opens the same dialog', async ({ page }) => {
  await start(page)
  await emit(page, 'browsey-e2e-close-blocked', { operations: ['Creating archive', 'Undoing'] })
  const dialog = page.getByRole('dialog', { name: 'Close Browsey while it is working?' })
  await expect(dialog).toContainText('Still running: Creating archive, Undoing.')
  await page.keyboard.press('Escape')
  await expect(dialog).toHaveCount(0)
  expect(await windowActions(page)).toEqual([])
  await emit(page, 'browsey-e2e-close-blocked', { operations: ['Undoing'] })
  await dialog.getByRole('button', { name: 'Cancel work and close' }).click()
  await expect.poll(() => windowActions(page)).toEqual(['confirmed close'])
})

test('Escape closes a password prompt before the dialog it appeared above', async ({ page }) => {
  await start(page, { archivePassword: 'test secret', extractHold: true, listingEntries: [file('photos.zip')] })
  await row(page, 'photos').click({ button: 'right' })
  await page.getByRole('menuitem', { name: /^Extract/ }).click()
  await row(page, 'photos').click({ button: 'right' })
  await page.getByRole('menuitem', { name: /^Properties/ }).click()
  const properties = page.getByRole('dialog', { name: 'Properties' })
  const password = page.getByRole('dialog', { name: 'Archive password' })
  await expect(properties).toBeVisible()
  await set(page, { extractHold: false })
  await expect(password.getByLabel('Password', { exact: true })).toBeFocused()
  // The first Escape leaves the text field, the next one closes its dialog.
  await password.getByLabel('Password', { exact: true }).click()
  await page.keyboard.press('Escape')
  await page.keyboard.press('Escape')
  await expect(password).toHaveCount(0)
  await expect(properties).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(properties).toHaveCount(0)
})

test('an archive in the Wastebasket has to be restored before it is extracted', async ({ page }) => {
  await start(page, { trashEntries: [file('photos.zip', '/trash/files/photos.zip')] })
  await page.getByRole('complementary').getByRole('button', { name: 'Wastebasket', exact: true }).click()
  await row(page, 'photos').dblclick()
  await expect(page.getByText('Restore this archive before extracting it.')).toBeVisible()
  expect(await calls(page, 'extract_archive')).toEqual([])
  expect(await calls(page, 'open_entry')).toEqual([])
})

test('a backslash in a folder name is part of the name', async ({ page }) => {
  const path = '/mock/AC\\DC'
  await start(page, {
    listingEntries: [{ name: 'AC\\DC', path, kind: 'dir', items: 1, iconId: 4 }],
    listingSnapshot: { current: path, entries: [file('back.flac', `${path}/back.flac`)] },
  })
  await row(page, 'AC\\DC').dblclick()
  await expect(row(page, 'back')).toBeVisible()
  await expect(crumbs(page)).toHaveText(['Root', 'mock', 'AC\\DC'])
  await crumbs(page).last().click()
  await expect(shell(page)).toHaveAttribute('data-current-path', path)
  await crumbs(page).nth(1).click()
  await expect(shell(page)).toHaveAttribute('data-current-path', '/mock')
})

test('says how many items are left out because of their names', async ({ page }) => {
  await start(page, { listingSnapshot: { current: '/mock/Documents', entries: [file('kept.txt')], unrepresentableNames: 2 } })
  await row(page, 'Documents').dblclick()
  await expect(row(page, 'kept')).toBeVisible()
  await expect(page.getByText('2 items are not shown because their names are not valid UTF-8.')).toBeVisible()
})

test('Enter opens the selected file after Back was clicked, and presses Back when it has the keyboard focus', async ({ page }) => {
  await start(page)
  await page.locator('.row[data-path="/mock/Documents"]').dblclick()
  await expect(shell(page)).toHaveAttribute('data-current-path', '/mock/Documents')
  const back = page.getByRole('button', { name: 'Go back', exact: true })
  await back.click()
  await expect(shell(page)).toHaveAttribute('data-current-path', '/mock')
  await expect(back).not.toBeFocused()
  await page.keyboard.press('Home')
  await page.keyboard.press('Enter')
  await expect(shell(page)).toHaveAttribute('data-current-path', '/mock/Documents')
  await back.focus()
  await page.keyboard.press('Enter')
  await expect(shell(page)).toHaveAttribute('data-current-path', '/mock')
  await expect(back).toBeFocused()
})

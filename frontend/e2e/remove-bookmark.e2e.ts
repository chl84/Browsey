import { expect, test } from '@playwright/test'

type Control = {
  calls: Array<{ cmd: string; args?: Record<string, unknown> }>
  bookmarks: Array<{ label: string; path: string }>
  removeBookmarkHold?: boolean
  failCommands?: string[]
}

const getControl = () => (window as unknown as { __BROWSEY_E2E__: Control }).__BROWSEY_E2E__

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => {
    ;(window as unknown as { __BROWSEY_E2E__: Control }).__BROWSEY_E2E__ = {
      calls: [],
      bookmarks: [
        { label: 'Saved documents', path: '/mock/Documents' },
        { label: 'Archive', path: '/mock/Documents/archive' },
      ],
    }
  })
  await page.goto('/')
})

test('removing a bookmark warns with Cancel focused and keeps the bookmark when cancelled', async ({ page }) => {
  const bookmark = page.locator('.nav.bookmark[data-drop-path="/mock/Documents"]')
  const removeBtn = bookmark.getByRole('button', { name: 'Remove bookmark', exact: true })
  await removeBtn.click()

  const dialog = page.getByRole('dialog', { name: 'Remove bookmark?' })
  await expect(dialog).toBeVisible()
  await expect(dialog).toContainText('Remove bookmark "Saved documents" (/mock/Documents)?')
  await expect(dialog).toContainText('The folder itself will not be deleted.')
  await expect(dialog.getByRole('button', { name: 'Cancel', exact: true })).toBeFocused()
  await expect(dialog.getByRole('button', { name: 'Remove', exact: true })).toHaveClass(/\bdanger\b/)
  expect((await page.evaluate(getControl)).calls.some((c) => c.cmd === 'remove_bookmark')).toBe(false)

  await dialog.getByRole('button', { name: 'Cancel', exact: true }).click()
  await expect(dialog).toHaveCount(0)
  await expect(bookmark).toBeVisible()
  await expect(removeBtn).toBeFocused()
  expect((await page.evaluate(getControl)).calls.some((c) => c.cmd === 'remove_bookmark')).toBe(false)

  await page.keyboard.press('Enter')
  await expect(dialog).toBeVisible()
  await expect(dialog.getByRole('button', { name: 'Cancel', exact: true })).toBeFocused()
  await page.keyboard.press('Escape')
  await expect(dialog).toHaveCount(0)
  await expect(bookmark).toBeVisible()
  expect((await page.evaluate(getControl)).calls.some((c) => c.cmd === 'remove_bookmark')).toBe(false)
})

test('confirmed removal locks the dialog while saving then removes only the target bookmark', async ({ page }) => {
  await page.evaluate(() => {
    ;(window as unknown as { __BROWSEY_E2E__: Control }).__BROWSEY_E2E__.removeBookmarkHold = true
  })
  const saved = page.locator('.nav.bookmark[data-drop-path="/mock/Documents"]')
  const archive = page.locator('.nav.bookmark[data-drop-path="/mock/Documents/archive"]')
  await saved.getByRole('button', { name: 'Remove bookmark', exact: true }).click()

  const dialog = page.getByRole('dialog', { name: 'Remove bookmark?' })
  await dialog.getByRole('button', { name: 'Remove', exact: true }).click()
  await expect(dialog.getByRole('button', { name: 'Working...' })).toBeDisabled()
  await expect(dialog.getByRole('button', { name: 'Cancel', exact: true })).toBeDisabled()

  await page.keyboard.press('Escape')
  await expect(dialog).toBeVisible()
  await page.locator('.overlay').click({ position: { x: 5, y: 5 } })
  await expect(dialog).toBeVisible()

  await page.evaluate(() => {
    ;(window as unknown as { __BROWSEY_E2E__: Control }).__BROWSEY_E2E__.removeBookmarkHold = false
  })
  await expect(dialog).toHaveCount(0)
  await expect(saved).toHaveCount(0)
  await expect(archive).toBeVisible()

  const calls = (await page.evaluate(getControl)).calls.filter((c) => c.cmd === 'remove_bookmark')
  expect(calls).toHaveLength(1)
  expect(calls[0].args).toEqual({ path: '/mock/Documents' })
})

test('removal failures keep the bookmark in the sidebar and show an error toast', async ({ page }) => {
  await page.evaluate(() => {
    ;(window as unknown as { __BROWSEY_E2E__: Control }).__BROWSEY_E2E__.failCommands = ['remove_bookmark']
  })
  const saved = page.locator('.nav.bookmark[data-drop-path="/mock/Documents"]')
  await saved.getByRole('button', { name: 'Remove bookmark', exact: true }).click()

  const dialog = page.getByRole('dialog', { name: 'Remove bookmark?' })
  await dialog.getByRole('button', { name: 'Remove', exact: true }).click()

  await expect(dialog).toHaveCount(0)
  await expect(saved).toBeVisible()
  await expect(page.getByText(/Could not remove bookmark:/)).toBeVisible()
})

import { expect, test } from '@playwright/test'

// Headless runs hide scrollbars unless told otherwise.
test.use({ launchOptions: { ignoreDefaultArgs: ['--hide-scrollbars'] } })

test('the list and the grid get a scrollbar of the width chosen in Settings', async ({ page }) => {
  await page.addInitScript(() => {
    ;(window as unknown as { __BROWSEY_E2E__: unknown }).__BROWSEY_E2E__ = {
      calls: [], defaultView: 'list', thumbnailFixture: true, performanceFixture: { entries: 500 },
    }
  })
  await page.goto('/')
  const barWidth = (view: string) => page.locator(view).evaluate((element) => {
    const area = element as HTMLElement
    return area.offsetWidth - area.clientWidth
  })
  await expect.poll(() => barWidth('.rows')).toBe(10)
  await page.keyboard.press('Control+s')
  const width = page.locator('#settings-scrollbar-width')
  await width.focus()
  await width.press('End')
  await page.keyboard.press('Escape')
  await expect(page.locator('.settings-modal')).toBeHidden()
  // Chromium gives existing scrollbars the new width only when they are made again.
  await page.keyboard.press('Control+g')
  await expect.poll(() => barWidth('.grid')).toBe(16)
  await page.locator('.grid').focus()
  await page.keyboard.press('Control+g')
  await expect.poll(() => barWidth('.rows')).toBe(16)
})

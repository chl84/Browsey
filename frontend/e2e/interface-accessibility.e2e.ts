import { expect, test, type Locator, type Page } from '@playwright/test'

type Entry = { name: string; path: string; kind: 'dir' | 'file'; ext?: string; size?: number; modified?: string; iconId: number }

const file = (name: string, path = `/mock/${name}`): Entry => ({
  name, path, kind: 'file', ext: name.split('.').at(-1), size: 1280, modified: '2026-02-20 09:15', iconId: 12,
})

const start = async (page: Page, control: Record<string, unknown> = {}) => {
  await page.addInitScript((value) => {
    ;(window as unknown as { __BROWSEY_E2E__: unknown }).__BROWSEY_E2E__ = { calls: [], ...value }
  }, control)
  await page.goto('/')
  await expect(page.locator('.rows .row, .grid .card').first()).toBeVisible()
}

/** Whether an element lies within the window and is not covered or clipped at its centre. */
const reachable = (target: Locator) => target.evaluate((element) => {
  element.scrollIntoView({ block: 'nearest', inline: 'nearest' })
  const box = element.getBoundingClientRect()
  const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
  return box.top >= 0 && box.left >= 0 && box.bottom <= innerHeight + 1 && box.right <= innerWidth + 1
    && !!hit && (element.contains(hit) || hit.contains(element))
})

test('a long grid name keeps its extension in view', async ({ page }) => {
  await start(page, { defaultView: 'grid', listingEntries: [
    file('report.txt'), file('IMG_20260704_181502.jpg'),
    file('Invoice_2026_customer_copy_final_version_signed_and_approved_by_everyone.pdf.exe'),
  ] })
  const ending = (index: number) => page.locator('.card .name').nth(index).evaluate((label) => {
    const top = parseFloat(getComputedStyle(label.querySelector('.lines')!, '::after').top)
    return { shown: top >= 0 && top < label.clientHeight, text: getComputedStyle(label.querySelector('.lines')!, '::after').content }
  })
  expect((await ending(0)).shown).toBe(false)
  expect((await ending(1)).shown).toBe(false)
  expect(await ending(2)).toEqual({ shown: true, text: expect.stringContaining('….exe') })
  // The full name is one tooltip away, from the keyboard too.
  await page.locator('.grid').focus()
  await page.keyboard.press('End')
  await expect(page.locator('.card').nth(2)).toBeFocused()
  await expect(page.locator('.browsey-tooltip')).toContainText('approved_by_everyone.pdf.exe')
})

test('a long list name is cut before its extension and shown in full on keyboard focus', async ({ page }) => {
  const name = `${'A very long name '.repeat(8)}.pdf`
  await start(page, { listingEntries: [file(name), file('short.txt')] })
  const row = page.locator('.row').first()
  expect(await row.locator('.stem').evaluate(stem => stem.scrollWidth > stem.clientWidth)).toBe(true)
  expect(await row.locator('.extension').evaluate(ending => {
    const cell = ending.closest('.col-name')!.getBoundingClientRect(), box = ending.getBoundingClientRect()
    return box.right <= cell.right && ending.scrollWidth <= ending.clientWidth
  })).toBe(true)
  await page.locator('.rows').focus()
  await page.keyboard.press('ArrowDown')
  await expect(row).toBeFocused()
  await expect(page.locator('.browsey-tooltip')).toHaveText(name)
  await page.keyboard.press('ArrowDown')
  await page.waitForTimeout(900)
  await expect(page.locator('.browsey-tooltip')).toHaveCount(0)
})

for (const width of [1000, 420]) {
  test(`search results show their folder at ${width} px in list and grid`, async ({ page }) => {
    await start(page)
    await page.setViewportSize({ width, height: 600 })
    await page.keyboard.press('Control+f')
    await page.getByLabel('Search').fill('report')
    await page.keyboard.press('Enter')
    const folder = page.locator('.folder .last')
    await expect(folder).toHaveText('Documents')
    expect(await folder.evaluate(text => text.scrollWidth <= text.clientWidth)).toBe(true)
    expect(await reachable(folder)).toBe(true)
    await page.locator('.rows').focus()
    await page.keyboard.press('Control+g')
    await expect(page.locator('.card .folder .last')).toHaveText('Documents')
    expect(await reachable(page.locator('.card .folder .last'))).toBe(true)
  })
}

test('arrow keys move the focus through the grid, also to cards that were not drawn yet', async ({ page }) => {
  await start(page, { thumbnailFixture: true, performanceFixture: { entries: 1000 }, defaultView: 'grid' })
  await page.locator('.grid').focus()
  await page.keyboard.press('ArrowRight')
  await expect(page.locator('.card').first()).toBeFocused()
  await expect(page.locator('.card').first()).toHaveAttribute('aria-pressed', 'true')
  await page.keyboard.press('End')
  const last = page.locator('.card[data-path="/mock/photo-999.jpg"]')
  await expect(last).toBeFocused()
  await expect(last).toBeInViewport({ ratio: 0.9 })
  await page.keyboard.press('ArrowUp')
  await expect(last).not.toBeFocused()
  await expect(page.locator('.card.selected')).toBeFocused()
  await page.keyboard.press('Home')
  await expect(page.locator('.card').first()).toBeFocused()
})

for (const theme of [{ themeMode: 'dark' }, { themeMode: 'light' }, { themeMode: 'system' }, { themeMode: 'dark', contrast: true }, { themeMode: 'light', contrast: true }]) {
  test(`keyboard focus is drawn in the ${theme.themeMode}${theme.contrast ? ' high-contrast' : ''} theme`, async ({ page }) => {
    await start(page, { themeMode: theme.themeMode, startupPath: '/mock/Documents' })
    if (theme.contrast) await page.evaluate(() => { document.documentElement.dataset.highContrast = 'true' })
    // A key press first, as a pointer would hide the ring.
    await page.keyboard.press('Shift')
    for (const target of ['[aria-label="Go back"]', '.crumb', '.header-btn', '[aria-label="Filter Type"]', '.rows', '.row']) {
      const control = page.locator(target).first()
      await control.focus()
      const ring = await control.evaluate((element) => {
        const style = getComputedStyle(element)
        const parse = (color: string) => color.match(/[\d.]+/g)!.map(Number)
        const channel = (value: number) => value / 255 <= 0.04045 ? value / 255 / 12.92 : ((value / 255 + 0.055) / 1.055) ** 2.4
        const luminance = (rgb: number[]) => channel(rgb[0]) * 0.2126 + channel(rgb[1]) * 0.7152 + channel(rgb[2]) * 0.0722
        const back = parse(getComputedStyle(document.body).backgroundColor).slice(0, 3)
        const [r, g, b, alpha = 1] = parse(style.outlineColor)
        const drawn = [r, g, b].map((value, index) => value * alpha + back[index] * (1 - alpha))
        const [light, dark] = [luminance(drawn), luminance(back)].sort((a, b) => b - a)
        return { style: style.outlineStyle, width: parseFloat(style.outlineWidth), contrast: (light + 0.05) / (dark + 0.05) }
      })
      expect(ring.style, target).toBe('solid')
      expect(ring.width, target).toBeGreaterThanOrEqual(1)
      expect(ring.contrast, target).toBeGreaterThanOrEqual(3)
    }
  })
}

test('a click in the empty area does not draw a ring around the whole list', async ({ page }) => {
  await start(page)
  const box = (await page.locator('.rows').boundingBox())!
  await page.mouse.click(box.x + box.width / 2, box.y + box.height - 60)
  await expect(page.locator('.rows')).toBeFocused()
  await expect(page.locator('.rows')).toHaveCSS('outline-style', 'none')
})

test('a column filter is set and left with the keyboard', async ({ page }) => {
  await start(page)
  const filter = page.getByRole('button', { name: 'Filter Type', exact: true })
  await page.getByRole('columnheader').filter({ has: filter }).locator('.header-btn').focus()
  await page.keyboard.press('Tab')
  await expect(filter).toBeFocused()
  await page.keyboard.press('Enter')
  const popup = page.getByRole('dialog', { name: 'Filter by type' })
  await expect(popup.getByRole('checkbox').first()).toBeFocused()
  await page.keyboard.press('ArrowDown')
  await page.keyboard.press('Space')
  await expect(page.locator('.rows .row')).toHaveCount(1)
  await page.keyboard.press('Escape')
  await expect(popup).toHaveCount(0)
  await expect(filter).toBeFocused()
})

test('the grid stays at the same photos when the window becomes narrower and wide again', async ({ page }) => {
  await page.setViewportSize({ width: 1600, height: 900 })
  await start(page, { thumbnailFixture: true, performanceFixture: { entries: 1000 }, defaultView: 'grid' })
  const grid = page.locator('.grid')
  const topCard = () => grid.evaluate((element) => {
    const top = element.getBoundingClientRect().top
    return [...element.querySelectorAll<HTMLElement>('.card')].find(card => card.getBoundingClientRect().bottom > top + 40)?.dataset.path
  })
  await grid.evaluate((element) => { element.scrollTop = 6000 })
  await page.waitForTimeout(100)
  const before = await topCard()
  for (const width of [1400, 1100, 800]) await page.setViewportSize({ width, height: 900 })
  await expect(page.locator(`.card[data-path="${before}"]`)).toBeInViewport()
  await expect.poll(async () => {
    const index = (path?: string) => Number(/(\d+)\.jpg$/.exec(path ?? '')?.[1])
    return Math.abs(index(await topCard()) - index(before))
  }).toBeLessThan(6)
  await page.setViewportSize({ width: 1600, height: 900 })
  await expect.poll(topCard).toBe(before)
})

test('all columns can be reached in a narrow window, with the header above them', async ({ page }) => {
  await start(page)
  await page.setViewportSize({ width: 720, height: 600 })
  const rows = page.locator('.rows')
  const offsets = () => page.evaluate(() => {
    const left = (selector: string) => Math.round(document.querySelector(selector)!.getBoundingClientRect().left)
    return { header: left('.header-cell:nth-child(4)'), cell: left('.row .col-size') }
  })
  await rows.evaluate((element) => { element.scrollLeft = element.scrollWidth })
  await expect.poll(async () => { const { header, cell } = await offsets(); return Math.abs(header - cell) }).toBeLessThanOrEqual(1)
  expect(await reachable(page.locator('.row .col-star').first())).toBe(true)
  // Moving along the header by keyboard brings the rows with it.
  await rows.evaluate((element) => { element.scrollLeft = 0 })
  await page.getByRole('button', { name: 'Filter Size', exact: true }).focus()
  await expect.poll(async () => { const { header, cell } = await offsets(); return Math.abs(header - cell) }).toBeLessThanOrEqual(1)
  // Going through the rows does not throw the view sideways.
  await rows.evaluate((element) => { element.scrollLeft = 0; element.focus() })
  await page.keyboard.press('ArrowDown')
  await page.keyboard.press('ArrowDown')
  expect(await rows.evaluate(element => element.scrollLeft)).toBe(0)
})

test('the current folder stays visible at the end of a long path', async ({ page }) => {
  const current = `/mock/${Array.from({ length: 12 }, (_, index) => `folder-${index}`).join('/')}/current`
  await start(page, { startupPath: current, listingSnapshot: { current, entries: [file('a.txt', `${current}/a.txt`)] } })
  await page.setViewportSize({ width: 760, height: 500 })
  const crumbs = page.locator('.crumb')
  const inBar = (index: number) => crumbs.nth(index).evaluate((crumb) => {
    const bar = crumb.closest('.breadcrumb-bar')!.getBoundingClientRect(), box = crumb.getBoundingClientRect()
    return box.left >= bar.left - 1 && box.right <= bar.right + 1
  })
  const last = await crumbs.count() - 1
  await expect(crumbs.nth(last)).toHaveText('current')
  expect(await inBar(last)).toBe(true)
  expect(await inBar(0)).toBe(false)
  await crumbs.first().focus()
  expect(await inBar(0)).toBe(true)
  // A short path still starts at the left edge.
  await crumbs.first().click()
  await page.getByRole('button', { name: 'Home', exact: true }).click()
  await expect(crumbs).toHaveCount(2)
  expect(await crumbs.first().evaluate(crumb => crumb.getBoundingClientRect().left - crumb.closest('.breadcrumb-bar')!.getBoundingClientRect().left)).toBeLessThan(20)
})

test.describe('in the smallest window', () => {
  test.beforeEach(async ({ page }) => {
    await start(page, { cloudFixture: false, archivePassword: 'secret' })
    await page.setViewportSize({ width: 300, height: 300 })
  })

  test('every item of the menus can be reached', async ({ page }) => {
    await page.locator('.row').nth(1).click({ button: 'right', position: { x: 20, y: 10 } })
    for (const item of await page.getByRole('menuitem').all()) expect(await reachable(item)).toBe(true)
    await page.keyboard.press('Escape')
    await page.getByRole('button', { name: 'Main menu' }).click()
    for (const item of await page.locator('.menu button').all()) expect(await reachable(item)).toBe(true)
  })

  test('Settings scrolls and keeps its controls usable', async ({ page }) => {
    await page.keyboard.press('Control+s')
    const settings = page.locator('.settings-modal')
    const box = (await settings.boundingBox())!
    expect(box.y).toBeGreaterThanOrEqual(0)
    expect(box.y + box.height).toBeLessThanOrEqual(300)
    for (const label of ['#settings-start-dir', '#settings-archive-level', '#settings-scrollbar-width', '#settings-rclone-path']) {
      const field = settings.locator(label)
      expect(await reachable(field), label).toBe(true)
      expect((await field.boundingBox())!.width, label).toBeGreaterThan(80)
    }
  })

  test('Properties scrolls, and its lists open inside the window', async ({ page }) => {
    await page.locator('.row').nth(1).click({ button: 'right', position: { x: 20, y: 10 } })
    await page.getByRole('menuitem', { name: 'Properties' }).click()
    const dialog = page.getByRole('dialog', { name: 'Properties' })
    for (const value of await dialog.locator('.basic-rows .value').all()) expect(await reachable(value)).toBe(true)
    await dialog.getByRole('button', { name: 'Ownership', exact: true }).click()
    await dialog.locator('.combo-btn').first().click()
    await expect(dialog.locator('.combo-search')).toBeFocused()
    const list = (await dialog.locator('.combo-list-wrap').boundingBox())!
    expect(list.y).toBeGreaterThanOrEqual(0)
    expect(list.y + list.height).toBeLessThanOrEqual(300)
  })

  test('the column filter stays inside the window', async ({ page }) => {
    const filter = page.getByRole('button', { name: 'Filter Type', exact: true })
    await filter.focus()
    await page.keyboard.press('Enter')
    const box = (await page.getByRole('dialog', { name: 'Filter by type' }).boundingBox())!
    expect(box.x).toBeGreaterThanOrEqual(0)
    expect(box.x + box.width).toBeLessThanOrEqual(300)
    expect(box.y + box.height).toBeLessThanOrEqual(300)
  })
})

test('Home and End select the first and last file of a long list, and Shift extends to them', async ({ page }) => {
  await start(page, { listingEntries: Array.from({ length: 3000 }, (_, i) => file(`${String(i).padStart(4, '0')}.txt`)) })
  const selected = page.locator('.row.selected')
  await page.locator('.row').nth(2).click()
  await page.keyboard.press('End')
  const last = page.locator('.row[data-path="/mock/2999.txt"]')
  // The row is drawn only after the list has scrolled to it, and then has the focus.
  await expect(last).toBeFocused()
  await expect(selected).toHaveCount(1)
  await page.keyboard.press('ArrowUp')
  await expect(page.locator('.row[data-path="/mock/2998.txt"]')).toBeFocused()
  await page.keyboard.press('Home')
  const first = page.locator('.row[data-path="/mock/0000.txt"]')
  await expect(first).toBeFocused()
  await page.keyboard.press('ArrowDown')
  await page.keyboard.press('Shift+End')
  await expect(last).toBeFocused()
  await expect(page.locator('.statusbar')).toContainText('2999 files')
  await page.keyboard.press('Shift+Home')
  await expect(first).toBeFocused()
  await expect(page.locator('.statusbar')).toContainText('2 files')
  // Also when nothing in the list has the focus.
  await page.evaluate(() => (document.activeElement as HTMLElement).blur())
  await page.keyboard.press('End')
  await expect(last).toBeFocused()
})

test('the main menu is walked with the arrow keys, Home and End', async ({ page }) => {
  await start(page)
  await page.getByRole('button', { name: /menu/i }).first().click()
  const menu = page.getByRole('menu', { name: 'Main actions' })
  const items = menu.getByRole('button').or(menu.getByRole('menuitem')).or(menu.getByRole('menuitemcheckbox')).or(menu.getByRole('switch'))
  const count = await items.count()
  await expect(items.first()).toBeFocused()
  for (let index = 1; index < count; index += 1) {
    await page.keyboard.press('ArrowDown')
    await expect(items.nth(index)).toBeFocused()
  }
  await page.keyboard.press('ArrowDown')
  await expect(items.first()).toBeFocused()
  await page.keyboard.press('ArrowUp')
  await expect(items.last()).toBeFocused()
  await page.keyboard.press('Home')
  await expect(items.first()).toBeFocused()
  await page.keyboard.press('End')
  await expect(items.last()).toBeFocused()
  await page.keyboard.press('Escape')
  await expect(menu).toHaveCount(0)
})

test('a column gets wider and narrower with Shift and the arrow keys, and the width is saved', async ({ page }) => {
  await start(page)
  const header = page.locator('.header-btn').first()
  const width = () => page.locator('.header-cell').first().evaluate(cell => cell.getBoundingClientRect().width)
  await header.focus()
  const before = await width()
  await page.keyboard.press('Shift+ArrowLeft')
  await expect.poll(width).toBe(before - 16)
  await page.keyboard.press('Shift+ArrowRight')
  await expect.poll(width).toBe(before)
  await page.keyboard.press('Shift+ArrowLeft')
  // Plain arrow keys still go to the files.
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.row').first()).toBeFocused()
  expect(await width()).toBe(before - 16)
  const saves = () => page.evaluate(() => (window as unknown as { __BROWSEY_E2E__: { calls: Array<{ cmd: string }> } })
    .__BROWSEY_E2E__.calls.filter(call => call.cmd === 'store_column_widths').length)
  await expect.poll(saves).toBe(1)
})

test('the rename preview draws more names as they are scrolled to', async ({ page }) => {
  await start(page, { listingEntries: Array.from({ length: 1000 }, (_, i) => file(`${String(i).padStart(4, '0')}.txt`)) })
  await page.locator('.row').first().click()
  await page.keyboard.press('Control+a')
  await page.locator('.row').first().click({ button: 'right' })
  await page.getByRole('menuitem', { name: 'Rename…' }).click()
  const names = page.locator('.preview li')
  await expect(names).toHaveCount(201)
  await expect(names.last()).toHaveText('800 more…')
  await page.getByLabel('Prefix').fill('new-')
  await expect(names.first()).toContainText('new-0000.txt')
  for (let shown = 200; shown < 1000; shown += 200) {
    await page.locator('.preview-box').evaluate(box => { box.scrollTop = box.scrollHeight })
    await expect(names).toHaveCount(Math.min(shown + 200, 1000) + (shown + 200 < 1000 ? 1 : 0))
  }
  await expect(names.last()).toContainText('new-0999.txt')
})

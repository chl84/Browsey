import { expect, test } from '@playwright/test'

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => {
    const runtime = window as typeof window & {
      __BROWSEY_E2E_UNHANDLED__?: Array<{ type: 'error' | 'rejection'; message: string }>
    }
    runtime.__BROWSEY_E2E_UNHANDLED__ = []
    window.addEventListener('error', (event) => {
      const error = event.error
      const message =
        error instanceof Error
          ? error.stack ?? error.message
          : event.message || 'Unknown window error'
      runtime.__BROWSEY_E2E_UNHANDLED__?.push({ type: 'error', message })
    })
    window.addEventListener('unhandledrejection', (event) => {
      const reason = event.reason
      const message = reason instanceof Error ? reason.stack ?? reason.message : String(reason)
      runtime.__BROWSEY_E2E_UNHANDLED__?.push({ type: 'rejection', message })
    })
  })
})

test.afterEach(async ({ page }) => {
  const unhandled = await page.evaluate(() => {
    const runtime = window as typeof window & {
      __BROWSEY_E2E_UNHANDLED__?: Array<{ type: 'error' | 'rejection'; message: string }>
    }
    return runtime.__BROWSEY_E2E_UNHANDLED__ ?? []
  })
  expect(unhandled).toEqual([])
})

test('opens a directory from list view with keyboard open', async ({ page }) => {
  await page.goto('/')

  await expect(page.getByRole('group', { name: 'File list' })).toBeVisible()

  const rootDirRow = page.locator('.row', {
    has: page.locator('.name', { hasText: 'Documents' }),
  })
  await expect(rootDirRow).toBeVisible()

  await rootDirRow.click()
  await rootDirRow.press('Enter')

  await expect(page.locator('.row .name', { hasText: 'report' })).toBeVisible()
  await expect(page.getByLabel('Path breadcrumbs').getByRole('button', { name: 'Documents' })).toBeVisible()
})

test('launch folder overrides the saved start folder without changing Home', async ({ page }) => {
  await page.addInitScript(() => {
    ;(window as unknown as { __BROWSEY_E2E__: unknown }).__BROWSEY_E2E__ = {
      startupPath: '/mock/Documents', calls: [],
    }
  })
  await page.goto('/')
  await expect(page.locator('.row .name', { hasText: 'report' })).toBeVisible()
  await expect(page.getByLabel('Path breadcrumbs').getByRole('button', { name: 'Documents' })).toBeVisible()
  const listings = await page.evaluate(() => {
    const control = (window as unknown as {
      __BROWSEY_E2E__: { calls: Array<{ cmd: string; args?: { path?: string } }> }
    }).__BROWSEY_E2E__
    return control.calls.filter(({ cmd }) => cmd === 'list_dir').map(({ args }) => args?.path)
  })
  expect(listings).toEqual(['/mock/Documents'])
  await page.getByRole('button', { name: 'Home', exact: true }).click()
  await expect(page.locator('.row .name', { hasText: 'notes' })).toBeVisible()
})

test('invalid launch arguments show an error instead of opening the saved folder', async ({ page }) => {
  await page.addInitScript(() => {
    ;(window as unknown as { __BROWSEY_E2E__: unknown }).__BROWSEY_E2E__ = {
      failCommands: ['get_startup_path'], calls: [],
    }
  })
  await page.goto('/')
  await expect(page.getByText('Error: Simulated get_startup_path failure', { exact: true })).toBeVisible()
  const listingCount = await page.evaluate(() => {
    const control = (window as unknown as {
      __BROWSEY_E2E__: { calls: Array<{ cmd: string }> }
    }).__BROWSEY_E2E__
    return control.calls.filter(({ cmd }) => cmd === 'list_dir').length
  })
  expect(listingCount).toBe(0)
  await page.getByRole('button', { name: 'Home', exact: true }).click()
  await expect(page.locator('.row .name', { hasText: 'notes' })).toBeVisible()
})

test('search finds entries in the current folder scope', async ({ page }) => {
  await page.goto('/')

  const documentsRow = page.locator('.row', {
    has: page.locator('.name', { hasText: 'Documents' }),
  })
  await expect(documentsRow).toBeVisible()
  await documentsRow.click()
  await documentsRow.press('Enter')

  await page.keyboard.press('Control+F')
  const searchInput = page.getByLabel('Search')
  await expect(searchInput).toBeFocused()
  await searchInput.fill('report')
  await page.keyboard.press('Enter')

  await expect(page.locator('.row .name', { hasText: 'report' })).toBeVisible()
  await expect(page.locator('.row .name', { hasText: 'archive' })).toHaveCount(0)
})

test('formats a removable USB through the accessible format dialog', async ({ page }) => {
  await page.addInitScript(() => {
    ;(window as unknown as { __BROWSEY_E2E__?: unknown }).__BROWSEY_E2E__ = {
      partitions: [{ label: 'USB', path: '/mock/USB', fs: 'exfat', removable: true, formattable: true }],
    }
  })
  await page.goto('/')

  const usb = page.getByRole('button', { name: 'USB', exact: true })
  await usb.focus()
  await page.keyboard.press('Shift+F10')
  await expect(page.getByRole('menuitem', { name: 'Format…' })).toBeFocused()
  await page.keyboard.press('Enter')

  await expect(page.getByRole('dialog', { name: 'Format USB drive?' })).toBeVisible()
  await expect(page.getByLabel('Volume name (optional)')).toBeVisible()
  const filesystem = page.getByLabel('Filesystem')
  await filesystem.selectOption('fat32')
  await page.getByLabel('Volume name (optional)').fill('SHARE')
  await page.getByRole('button', { name: 'Format and erase' }).click()

  await expect(page.getByText('USB drive ready')).toBeVisible()
  await expect(page.getByText(/formatted as fat32/i)).toBeVisible()
  await expect(page.getByRole('button', { name: 'Open USB' })).toBeVisible()
})

test('wheel assist handles short-list edge clamp and non-cancelable burst fallback', async ({ page }) => {
  await page.goto('/')
  const rows = page.getByRole('group', { name: 'File list' })
  await expect(rows).toBeVisible()

  const result = await page.evaluate(() => {
    const el = document.querySelector<HTMLElement>('.rows')
    if (!el) {
      return { ok: false as const, reason: 'rows not found' }
    }

    el.style.height = '70px'
    el.style.maxHeight = '70px'
    el.style.flex = '0 0 70px'

    el.scrollTop = 0
    const edgeEvent = new WheelEvent('wheel', { deltaY: -120, deltaMode: 0, cancelable: true })
    const edgeDispatch = el.dispatchEvent(edgeEvent)
    const edgeTop = el.scrollTop

    el.scrollTop = 20
    const e1 = new WheelEvent('wheel', { deltaY: 18, deltaMode: 0, cancelable: true })
    const e2 = new WheelEvent('wheel', { deltaY: 18, deltaMode: 0, cancelable: false })
    const e3 = new WheelEvent('wheel', { deltaY: 18, deltaMode: 0, cancelable: true })
    const d1 = el.dispatchEvent(e1)
    const d2 = el.dispatchEvent(e2)
    const d3 = el.dispatchEvent(e3)

    return {
      ok: true as const,
      edgePrevented: edgeEvent.defaultPrevented,
      edgeDispatch,
      edgeTop,
      burstPrevented: [e1.defaultPrevented, e2.defaultPrevented, e3.defaultPrevented],
      burstDispatch: [d1, d2, d3],
    }
  })

  expect(result.ok).toBeTruthy()
  if (!result.ok) {
    throw new Error(result.reason)
  }
  expect(result.edgePrevented).toBe(true)
  expect(result.edgeDispatch).toBe(false)
  expect(result.edgeTop).toBe(0)
  expect(result.burstPrevented).toEqual([true, false, false])
  expect(result.burstDispatch).toEqual([false, true, true])
})

test('paste failure is surfaced and a following paste can recover', async ({ page }) => {
  await page.addInitScript(() => {
    ;(window as unknown as { __BROWSEY_E2E__?: unknown }).__BROWSEY_E2E__ = {
      systemClipboard: { mode: 'copy', paths: ['/mock/notes.txt'] },
      failCommands: ['paste_clipboard_cmd'],
    }
  })

  await page.goto('/')
  const grid = page.getByRole('group', { name: 'File list' })
  await expect(grid).toBeVisible()
  await grid.click()

  await page.keyboard.press('Control+V')
  await expect(page.locator('.toast .text')).toHaveText(
    'Paste failed: Simulated paste_clipboard_cmd failure',
  )

  await page.evaluate(() => {
    const control = (window as unknown as { __BROWSEY_E2E__?: { failCommands?: string[] } })
      .__BROWSEY_E2E__
    if (control) {
      control.failCommands = []
    }
  })

  await page.keyboard.press('Control+V')
  await expect(page.locator('.row .name', { hasText: 'notes-1' })).toBeVisible()
})

test('advanced rename modal traps Tab focus and closes on Escape', async ({ page }) => {
  await page.goto('/')

  await expect(page.getByRole('group', { name: 'File list' })).toBeVisible()

  const pickTargets = async () => {
    const listRows = page.locator('.row')
    if ((await listRows.count()) >= 2) {
      return {
        first: listRows.nth(0),
        second: listRows.nth(1),
      }
    }
    const gridCards = page.locator('.card')
    return {
      first: gridCards.nth(0),
      second: gridCards.nth(1),
    }
  }

  const targets = await pickTargets()
  await expect(targets.first).toBeVisible()
  await expect(targets.second).toBeVisible()

  await targets.first.click()
  await targets.second.click({ modifiers: ['Shift'] })
  await targets.second.click({ button: 'right' })

  await page.getByRole('menuitem', { name: 'Rename…' }).click()

  const modal = page.locator('.modal.advanced-rename-modal')
  const regexInput = page.locator('#advanced-rename-regex')
  await expect(modal).toBeVisible()
  await expect(regexInput).toBeFocused()

  await page.keyboard.press('Shift+Tab')
  const reverseWrappedInside = await modal.evaluate((node) => {
    const active = document.activeElement
    return !!active && node.contains(active) && (active as HTMLElement).id !== 'advanced-rename-regex'
  })
  expect(reverseWrappedInside).toBe(true)
  await page.keyboard.press('Tab')
  await expect(regexInput).toBeFocused()

  for (let i = 0; i < 10; i += 1) {
    await page.keyboard.press('Tab')
    const focusInside = await modal.evaluate((node) => node.contains(document.activeElement))
    expect(focusInside).toBe(true)
  }

  await page.keyboard.press('Shift+Tab')
  const reverseFocusInside = await modal.evaluate((node) => node.contains(document.activeElement))
  expect(reverseFocusInside).toBe(true)

  // In a text field, Escape only leaves the field.
  await modal.getByRole('button', { name: 'Cancel' }).focus()
  await page.keyboard.press('Escape')
  await expect(modal).toBeHidden()
})

test('settings can change a representative preference and restore defaults', async ({ page }) => {
  await page.goto('/')

  await page.getByRole('button', { name: 'Main menu' }).click()
  await page.getByRole('menuitem', { name: 'Settings…' }).click()

  const settingsModal = page.locator('.settings-modal')
  await expect(settingsModal).toBeVisible()

  const filterInput = settingsModal.getByPlaceholder('Filter settings')
  await filterInput.fill('confirm delete')

  const confirmDeleteCheckbox = settingsModal.getByLabel('Ask before permanent delete')
  await expect(confirmDeleteCheckbox).toBeChecked()

  await confirmDeleteCheckbox.focus()
  await page.keyboard.press('Space')
  await expect(confirmDeleteCheckbox).not.toBeChecked()

  await filterInput.fill('high contrast')
  const highContrastCheckbox = settingsModal.getByLabel('Boost contrast for UI elements')
  await expect(highContrastCheckbox).not.toBeChecked()
  await highContrastCheckbox.click()
  await expect(highContrastCheckbox).toBeChecked()
  await expect
    .poll(() => page.evaluate(() => document.documentElement.dataset.highContrast))
    .toBe('true')

  await filterInput.fill('density')
  await settingsModal.getByRole('combobox', { name: 'Density Cozy' }).click()
  await page.getByRole('option', { name: 'Compact' }).click()
  await expect
    .poll(() =>
      page.evaluate(() => ({
        cozy: document.body.classList.contains('density-cozy'),
        compact: document.body.classList.contains('density-compact'),
      })),
    )
    .toEqual({ cozy: false, compact: true })

  await settingsModal.getByRole('button', { name: 'Restore defaults' }).click()
  await page.getByRole('button', { name: 'Restore defaults' }).last().click()

  await filterInput.fill('confirm delete')
  await expect(confirmDeleteCheckbox).toBeChecked()
  await filterInput.fill('high contrast')
  await expect(highContrastCheckbox).not.toBeChecked()
  await expect
    .poll(() => page.evaluate(() => document.documentElement.dataset.highContrast))
    .toBe('false')
  await filterInput.fill('density')
  await expect
    .poll(() =>
      page.evaluate(() => ({
        cozy: document.body.classList.contains('density-cozy'),
        compact: document.body.classList.contains('density-compact'),
      })),
    )
    .toEqual({ cozy: true, compact: false })
})

test('refreshing while search results are shown keeps the results', async ({ page }) => {
  await page.goto('/')
  await expect(page.locator('.row .name', { hasText: 'notes' })).toBeVisible()
  await page.keyboard.press('Control+F')
  const search = page.getByLabel('Search')
  await expect(search).toBeFocused()
  await search.fill('report')
  await page.keyboard.press('Enter')
  const hit = page.locator('.row', { has: page.locator('.name', { hasText: 'report' }) })
  await expect(hit).toBeVisible()
  await hit.click()
  await page.keyboard.press('F5')
  await page.waitForTimeout(300)
  await expect(search).toHaveValue('report')
  await expect(page.locator('.row')).toHaveCount(1)
})

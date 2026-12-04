import { test, expect, type Page } from '@playwright/test'
import { mkdirSync } from 'node:fs'
import { api, attach, echoBot, setPref, sidePanel, useEnglish, withPrefs } from './sandbox.ts'

const SHOTS = '/tmp/ui1-screenshots'

useEnglish()

async function attachFileToComposer(page: Page, name: string, mime: string, content: string) {
  await page.evaluate(
    ({ name, mime, content }) => {
      const composer = document.querySelector('.composer')
      if (!composer) throw new Error('missing .composer')
      const dt = new DataTransfer()
      dt.items.add(new File([content], name, { type: mime }))
      composer.dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt }))
    },
    { name, mime, content },
  )
}

test('UI-1: single temp Artifact Tab in PanelPane, tabular native preview, role=separator clamp 420-760, and clean close', async () => {
  test.setTimeout(120_000)
  mkdirSync(SHOTS, { recursive: true })
  const { browser, page } = await attach()
  const cdp = await page.context().newCDPSession(page)
  const name = `UI-1 preview ${Date.now()}`
  const restore = await withPrefs(page, {
    listHidden: false,
    detailsPanelWidth: 400,
    panelLayout: [{ tabs: ['details'], shown: 'details' }],
  })
  let botId: string | undefined
  try {
    await setPref(page, 'attachmentViewer:csv', 'data-charts')
    await setPref(page, 'attachmentViewer:xlsx', 'data-charts')
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1500, height: 860, deviceScaleFactor: 1, mobile: false })

    botId = (await echoBot(page, name)).id
    await page.locator('.roster-row', { hasText: name }).click()

    // Ensure NavRail stays pure (no plugin icons).
    await expect(page.locator('.nav-rail [data-plugin-id]')).toHaveCount(0)

    const composer = page.locator('.composer .composer-input')
    await attachFileToComposer(page, 'report.md', 'text/markdown', '# Contract Summary\nLine two of preview')
    await composer.fill('here is report.md')
    await composer.press('Enter')
    await expect(page.locator('.attachment-file-preview', { hasText: 'report.md' })).toBeVisible({ timeout: 15_000 })

    await attachFileToComposer(page, 'metrics.csv', 'text/csv', 'region,revenue\nEast,168000\nWest,92000')
    await composer.fill('here is metrics.csv')
    await composer.press('Enter')
    await expect(page.locator('.attachment-file-preview', { hasText: 'metrics.csv' })).toBeVisible({ timeout: 15_000 })

    // 1. Open report.md -> single temp Artifact Tab inside native PanelPane.
    await page.locator('.attachment-file-preview', { hasText: 'report.md' }).click()
    const panel = sidePanel(page)
    await expect(panel.locator('.preview-panel')).toBeVisible({ timeout: 15_000 })
    await expect(panel.locator('.panel-tabs-row [role="tab"]')).toHaveCount(1)
    await expect(panel.locator('.panel-tabs-row [role="tab"]')).toContainText('report.md')
    await expect(panel.locator('.preview-tabs-row, .file-strip')).toHaveCount(0)
    await expect(panel.locator('.plugin-workbench-bar')).toHaveCount(0)
    await expect(panel.getByRole('button', { name: 'Close preview' })).toHaveCount(0)
    await expect(panel.locator('.preview-document')).toContainText('Contract Summary')

    // Clamped to at least 420px even when detailsPanelWidth started at 400.
    const openBox = (await panel.boundingBox())!
    expect(openBox.width).toBeGreaterThanOrEqual(420)
    expect(openBox.width).toBeLessThanOrEqual(761)
    await expect.poll(async () => Math.round((await page.locator('.side-panel-slot').boundingBox())!.width)).toBeGreaterThanOrEqual(420)
    await page.screenshot({ path: `${SHOTS}/01-preview-md-open.png` })

    // 2. + chooser contains permanent PANEL_VIEWS only, never Preview / temp tab / tabular viewer.
    await panel.getByRole('button', { name: 'Open a view', exact: true }).click()
    await expect(panel.locator('.panel-chooser')).toBeVisible()
    const choices = await panel.locator('.panel-choice').allTextContents()
    expect(choices.some((c) => c.includes('Details'))).toBe(true)
    expect(choices.some((c) => /report\.md|metrics\.csv|Preview|Chart|图表/i.test(c))).toBe(false)
    // Click the temp tab again to return to preview.
    await panel.locator('.panel-tabs-row [role="tab"]').first().click()
    await expect(panel.locator('.preview-panel')).toBeVisible()

    // 3. Click metrics.csv -> reuses exact same single tab, opens native PreviewPanel spreadsheet (not data-charts).
    await page.locator('.attachment-file-preview', { hasText: 'metrics.csv' }).click()
    await expect(panel.locator('.panel-tabs-row [role="tab"]')).toHaveCount(1)
    await expect(panel.locator('.panel-tabs-row [role="tab"]')).toContainText('metrics.csv')
    await expect(panel.locator('[data-plugin-workbench="data-charts"]')).toHaveCount(0)
    await expect(panel.locator('.preview-table')).toContainText('168000')
    await page.screenshot({ path: `${SHOTS}/02-preview-csv-reused.png` })

    // 4. Resize via role="separator" (drag & keyboard), clamped strictly in [420, 760].
    const sep = panel.locator('[role="separator"][aria-orientation="vertical"]')
    await expect(sep).toBeVisible()
    await expect(sep).toHaveAttribute('aria-valuemin', '420')
    const sepMax = Number(await sep.getAttribute('aria-valuemax'))
    expect(sepMax).toBeLessThanOrEqual(760)

    const hBox = (await sep.boundingBox())!
    await page.mouse.move(hBox.x + hBox.width / 2, hBox.y + 200)
    await page.mouse.down()
    await page.mouse.move(hBox.x - 500, hBox.y + 200, { steps: 10 })
    await page.mouse.up()
    await expect.poll(async () => Math.round((await panel.boundingBox())!.width)).toBe(761) // 760 content + 1px handle
    await page.screenshot({ path: `${SHOTS}/03-resized-wide.png` })

    const hBoxWide = (await sep.boundingBox())!
    await page.mouse.move(hBoxWide.x + hBoxWide.width / 2, hBoxWide.y + 200)
    await page.mouse.down()
    await page.mouse.move(hBoxWide.x + 600, hBoxWide.y + 200, { steps: 10 })
    await page.mouse.up()
    await expect.poll(async () => Math.round((await panel.boundingBox())!.width)).toBe(421) // 420 content + 1px handle

    // Keyboard ArrowLeft widens by 24px (420 -> 444).
    await sep.focus()
    await page.keyboard.press('ArrowLeft')
    await expect.poll(async () => Math.round((await panel.boundingBox())!.width)).toBe(445)

    // 5. Close via tab x -> destroys PreviewPanel instance and never pollutes panelLayout.
    await panel.getByRole('button', { name: 'Close metrics.csv', exact: true }).click()
    await expect(page.locator('.preview-panel')).toHaveCount(0)
    await expect(panel).toHaveCount(0)
    await expect(page.locator('.side-panel-slot')).toHaveCSS('width', '0px')

    const storedLayout = await page.evaluate(() => localStorage.getItem('panelLayout') ?? '')
    expect(storedLayout).not.toContain('__artifact_preview__')
    expect(storedLayout).not.toContain('report.md')
    expect(storedLayout).not.toContain('metrics.csv')
    await page.screenshot({ path: `${SHOTS}/04-after-close.png` })
  } finally {
    await cdp.send('Emulation.clearDeviceMetricsOverride').catch(() => {})
    await page.evaluate(() => {
      localStorage.removeItem('attachmentViewer:csv')
      localStorage.removeItem('attachmentViewer:xlsx')
    }).catch(() => {})
    await restore()
    if (botId) await api(page, 'deleteBot', { botId }).catch(() => {})
    await browser.close()
  }
})

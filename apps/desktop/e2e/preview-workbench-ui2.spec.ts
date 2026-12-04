import { test, expect, type Page } from '@playwright/test'
import { mkdirSync, writeFileSync } from 'node:fs'
import { fixtureCommand } from './fixture-command.ts'
import { join, resolve } from 'node:path'
import { api, attach, echoBot, sidePanel, useEnglish, withPrefs } from './sandbox.ts'

const SHOTS = '/tmp/ui2-screenshots'
const fileAgent = resolve(__dirname, '../../../host/tests/fixtures/file_agent.py')

useEnglish()

function utf8(text: string): Uint8Array {
  return new TextEncoder().encode(text)
}

function crc32(bytes: Uint8Array): number {
  let crc = 0xffffffff
  for (let i = 0; i < bytes.length; i += 1) {
    crc ^= bytes[i]!
    for (let bit = 0; bit < 8; bit += 1) {
      crc = (crc & 1) ? ((crc >>> 1) ^ 0xedb88320) : (crc >>> 1)
    }
  }
  return (crc ^ 0xffffffff) >>> 0
}

function buildZip(files: Map<string, Uint8Array>): number[] {
  const chunks: Uint8Array[] = []
  const central: Uint8Array[] = []
  let offset = 0
  for (const [name, body] of files) {
    const nameBytes = utf8(name)
    const sum = crc32(body)
    const local = new Uint8Array(30 + nameBytes.length + body.length)
    const lv = new DataView(local.buffer)
    lv.setUint32(0, 0x04034b50, true)
    lv.setUint16(4, 20, true)
    lv.setUint16(6, 0, true)
    lv.setUint16(8, 0, true)
    lv.setUint32(14, sum, true)
    lv.setUint32(18, body.length, true)
    lv.setUint32(22, body.length, true)
    lv.setUint16(26, nameBytes.length, true)
    local.set(nameBytes, 30)
    local.set(body, 30 + nameBytes.length)
    chunks.push(local)

    const entry = new Uint8Array(46 + nameBytes.length)
    const ev = new DataView(entry.buffer)
    ev.setUint32(0, 0x02014b50, true)
    ev.setUint16(4, 20, true)
    ev.setUint16(6, 20, true)
    ev.setUint16(10, 0, true)
    ev.setUint32(16, sum, true)
    ev.setUint32(20, body.length, true)
    ev.setUint32(24, body.length, true)
    ev.setUint16(28, nameBytes.length, true)
    ev.setUint32(42, offset, true)
    entry.set(nameBytes, 46)
    central.push(entry)
    offset += local.length
  }
  const centralSize = central.reduce((sum, part) => sum + part.length, 0)
  const end = new Uint8Array(22)
  const endV = new DataView(end.buffer)
  endV.setUint32(0, 0x06054b50, true)
  endV.setUint16(8, files.size, true)
  endV.setUint16(10, files.size, true)
  endV.setUint32(12, centralSize, true)
  endV.setUint32(16, offset, true)
  return [...chunks.flatMap((p) => [...p]), ...central.flatMap((p) => [...p]), ...end]
}

function buildMultiSheetXlsx(): number[] {
  return buildZip(new Map([
    ['[Content_Types].xml', utf8(
      '<?xml version="1.0"?>'
      + '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
      + '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
      + '<Default Extension="xml" ContentType="application/xml"/>'
      + '<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>'
      + '<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>'
      + '<Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>'
      + '</Types>',
    )],
    ['xl/workbook.xml', utf8(
      '<?xml version="1.0"?>'
      + '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
      + '<sheets><sheet name="Summary" sheetId="1" r:id="rId1"/><sheet name="EmptySheet" sheetId="2" r:id="rId2"/></sheets>'
      + '</workbook>',
    )],
    ['xl/_rels/workbook.xml.rels', utf8(
      '<?xml version="1.0"?>'
      + '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
      + '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>'
      + '<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>'
      + '</Relationships>',
    )],
    ['xl/worksheets/sheet1.xml', utf8(
      '<?xml version="1.0"?>'
      + '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>'
      + '<row r="1"><c r="A1" t="inlineStr"><is><t>Department</t></is></c><c r="B1" t="inlineStr"><is><t>Amount</t></is></c><c r="C1" t="inlineStr"><is><t>Approved</t></is></c></row>'
      + '<row r="2"><c r="A2" t="inlineStr"><is><t>Solar</t></is></c><c r="B2"><v>168000</v></c><c r="C2" t="inlineStr"><is><t>true</t></is></c></row>'
      + '<row r="3"><c r="A3" t="inlineStr"><is><t>Wind</t></is></c><c r="B3"><v>92000</v></c><c r="C3" t="inlineStr"><is><t>false</t></is></c></row>'
      + '</sheetData></worksheet>',
    )],
    ['xl/worksheets/sheet2.xml', utf8(
      '<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData/></worksheet>',
    )],
  ]))
}

async function attachFileToComposer(page: Page, name: string, mime: string, content: string | number[]) {
  const bytesArr = typeof content === 'string' ? Array.from(new TextEncoder().encode(content)) : content
  await page.evaluate(
    ({ name, mime, bytesArr }) => {
      const composer = document.querySelector('.composer')
      if (!composer) throw new Error('missing .composer')
      const dt = new DataTransfer()
      dt.items.add(new File([new Uint8Array(bytesArr)], name, { type: mime }))
      composer.dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt }))
    },
    { name, mime, bytesArr },
  )
}

test('UI-2: unified spreadsheet stage, single-row toolbar, responsive collapse, and ArtifactCard-aligned file cards', async () => {
  test.setTimeout(120_000)
  mkdirSync(SHOTS, { recursive: true })
  const { browser, page } = await attach()
  const cdp = await page.context().newCDPSession(page)
  const echoName = `UI-2 echo ${Date.now()}`
  const fileBotName = `UI-2 files ${Date.now()}`
  const restore = await withPrefs(page, {
    listHidden: false,
    detailsPanelWidth: 520,
    panelLayout: [{ tabs: ['details'], shown: 'details' }],
  })
  const createdBots: string[] = []

  try {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1500, height: 860, deviceScaleFactor: 1, mobile: false })

    // 1. User chat attachment cards (.md, .csv, multi-sheet .xlsx, and broken .xlsx)
    const echo = await echoBot(page, echoName)
    createdBots.push(echo.id)
    await page.locator('.roster-row', { hasText: echoName }).click()

    const composer = page.locator('.composer .composer-input')
    await composer.fill('warmup')
    await composer.press('Enter')
    await expect(page.locator('.chat-row', { hasText: 'mode agent' }).first()).toBeVisible({ timeout: 15_000 })

    await attachFileToComposer(page, 'contract.md', 'text/markdown', '# Solar Lease Agreement\nMonthly rent is 168000 CNY\nRoof capacity 2.4 MW')
    await composer.fill('check contract.md')
    await composer.press('Enter')

    const mdCard = page.locator('.attachment-file-preview.file-preview-card', { hasText: 'contract.md' })
    await expect(mdCard).toBeVisible({ timeout: 15_000 })
    await mdCard.scrollIntoViewIfNeeded()
    await expect(mdCard.locator('.file-preview-card-stage')).toContainText('Solar Lease Agreement')
    await expect(mdCard.locator('.file-preview-card-footer')).toContainText('contract.md')
    await expect(mdCard.locator('.file-card-detail')).toContainText('MD')
    const mdBox = (await mdCard.boundingBox())!
    expect(mdBox.width).toBeLessThanOrEqual(381)
    expect(mdBox.width).toBeGreaterThanOrEqual(280)
    const stageBox = (await mdCard.locator('.file-preview-card-stage').boundingBox())!
    expect(Math.round(stageBox.height)).toBe(152)

    await attachFileToComposer(page, 'metrics.csv', 'text/csv', 'Region,Revenue,Active\nEast,168000,true\nWest,92000,false')
    await composer.fill('check metrics.csv')
    await composer.press('Enter')

    const csvCard = page.locator('.attachment-file-preview.file-preview-card', { hasText: 'metrics.csv' })
    await expect(csvCard).toBeVisible({ timeout: 15_000 })
    await csvCard.scrollIntoViewIfNeeded()
    await expect(csvCard.locator('.file-preview-snippet-sheet')).toContainText('168000')
    await expect(csvCard.locator('.file-preview-mini-tabs')).toContainText('metrics')

    await attachFileToComposer(
      page,
      'budget.xlsx',
      'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
      buildMultiSheetXlsx(),
    )
    await composer.fill('check budget.xlsx')
    await composer.press('Enter')

    const xlsxCard = page.locator('.attachment-file-preview.file-preview-card', { hasText: 'budget.xlsx' })
    await expect(xlsxCard).toBeVisible({ timeout: 15_000 })
    await xlsxCard.scrollIntoViewIfNeeded()
    await expect(xlsxCard.locator('.file-preview-mini-tabs')).toContainText('Summary')
    await expect(xlsxCard.locator('.file-preview-mini-tabs')).toContainText('EmptySheet')
    await expect(xlsxCard.locator('.file-preview-snippet-sheet')).toContainText('Solar')
    await page.screenshot({ path: `${SHOTS}/01-chat-cards-light.png` })

    // 2. Open budget.xlsx -> native unified PreviewPanel + single-row toolbar
    await xlsxCard.click()
    const panel = sidePanel(page)
    await expect(panel.locator('.preview-panel')).toBeVisible({ timeout: 15_000 })
    await expect(panel.locator('[data-plugin-workbench="data-charts"]')).toHaveCount(0)
    await expect(panel.locator('.preview-sheet-stage')).toBeVisible()

    // Toolbar checks: single row (<= 46px), no Zoom in/out stepper, no toolbar annotation pill.
    const toolbar = panel.locator('.preview-toolbar')
    await expect(toolbar).toBeVisible()
    const tbBox = (await toolbar.boundingBox())!
    expect(tbBox.height).toBeLessThanOrEqual(46)
    await expect(toolbar.getByRole('button', { name: 'Zoom in' })).toHaveCount(0)
    await expect(toolbar.getByRole('button', { name: 'Zoom out' })).toHaveCount(0)
    await expect(toolbar.locator('.preview-toolbar-filename')).toHaveText('budget.xlsx')
    const fnBox = (await toolbar.locator('.preview-toolbar-filename').boundingBox())!
    expect(fnBox.width).toBeLessThanOrEqual(169)
    await expect(toolbar.locator('.preview-toolbar-page')).toHaveText('2 sheets')

    const fitBtn = toolbar.getByRole('button', { name: 'Zoom to fit', exact: true })
    await expect(fitBtn).toHaveAttribute('aria-pressed', 'true')
    const zoomBtn = toolbar.getByRole('button', { name: 'Zoom', exact: true })
    await expect(zoomBtn).toHaveText('Fit')

    // Zoom menu presets 25%/50%/100%/150%/200% + Zoom to fit
    await zoomBtn.click()
    const zoomMenu = panel.getByRole('menu', { name: 'Zoom' })
    await expect(zoomMenu).toBeVisible()
    for (const label of ['25%', '50%', '100%', '150%', '200%', 'Zoom to fit']) {
      await expect(zoomMenu.getByRole('menuitem', { name: label, exact: true })).toBeVisible()
    }
    await expect(zoomMenu.getByRole('menuitem', { name: 'Zoom to fit', exact: true })).toHaveAttribute('aria-current', 'true')
    await zoomMenu.getByRole('menuitem', { name: '150%', exact: true }).click()
    await expect(zoomMenu).toHaveCount(0)
    await expect(zoomBtn).toHaveText('150%')
    await expect(fitBtn).toHaveAttribute('aria-pressed', 'false')

    await zoomBtn.click()
    await expect(zoomMenu.getByRole('menuitem', { name: '150%', exact: true })).toHaveAttribute('aria-current', 'true')
    await zoomMenu.getByRole('menuitem', { name: 'Zoom to fit', exact: true }).click()
    await expect(zoomBtn).toHaveText('Fit')
    await expect(fitBtn).toHaveAttribute('aria-pressed', 'true')

    // Spreadsheet grid: A B C headers, 1 2 3 row numbers, numeric/boolean cell classes
    await expect(panel.locator('.preview-sheet-col').nth(0)).toHaveText('A')
    await expect(panel.locator('.preview-sheet-col').nth(1)).toHaveText('B')
    await expect(panel.locator('.preview-sheet-col').nth(2)).toHaveText('C')
    await expect(panel.locator('.preview-sheet-rownum').nth(0)).toHaveText('1')
    await expect(panel.locator('.preview-sheet-rownum').nth(1)).toHaveText('2')

    const cellB2 = panel.locator('[data-preview-cell="2-2"]')
    const cellC2 = panel.locator('[data-preview-cell="2-3"]')
    await expect(cellB2).toHaveText('168000')
    await expect(cellB2.locator('..')).toHaveClass(/cell-number/)
    await expect(cellC2.locator('..')).toHaveClass(/cell-boolean/)

    // Click B2 -> formula bar updates to B2 + 168000, annotation popover saves & adds .annotated dot
    await cellB2.click()
    await expect(panel.getByTestId('preview-cell-ref')).toHaveText('B2')
    await expect(panel.locator('.preview-formula-value')).toContainText('168000')
    await expect(cellB2.locator('..')).toHaveClass(/selected/)
    await panel.locator('.preview-popover textarea').fill('Verify Q1 solar budget')
    await panel.locator('.preview-popover button.primary').click()
    await expect(cellB2.locator('..')).toHaveClass(/annotated/)
    await expect(panel.locator('.preview-footer')).toContainText('1')
    await panel.locator('.preview-footer').getByRole('button', { name: 'Expand all' }).click()
    await expect(panel.locator('.preview-summary')).toContainText('Verify Q1 solar budget')

    // Search + Locate on spreadsheet
    await toolbar.getByRole('button', { name: 'Search', exact: true }).click()
    const searchInput = panel.locator('.preview-search-bar input')
    await expect(searchInput).toBeVisible()
    await searchInput.fill('92000')
    await expect(panel.locator('.preview-search-count')).toHaveText('1 / 1')
    await expect(panel.locator('[data-preview-cell="3-2"]').locator('..')).toHaveClass(/search-hit-active/)
    await toolbar.getByRole('button', { name: 'Locate', exact: true }).click()
    await expect(panel.locator('[data-preview-cell="3-2"]')).toBeVisible()
    await panel.locator('.preview-search-bar button[aria-label="Close"]').click()

    await page.screenshot({ path: `${SHOTS}/02-sheet-preview-light.png` })

    // Switch to EmptySheet -> "No data in this sheet" while sheet tabs stay visible
    await panel.locator('.preview-sheet-tabs [role="tab"]', { hasText: 'EmptySheet' }).click()
    await expect(panel.locator('.preview-sheet-empty')).toHaveText('No data in this sheet')
    await expect(panel.locator('.preview-sheet-tabs [role="tab"]', { hasText: 'Summary' })).toBeVisible()
    await panel.locator('.preview-sheet-tabs [role="tab"]', { hasText: 'Summary' }).click()
    await expect(cellB2).toBeVisible()

    // 3. Narrow @container (< 480px): resize via role="separator" to 420px -> optional toolbar items hide cleanly
    const sep = panel.locator('[role="separator"][aria-orientation="vertical"]')
    const sepBox = (await sep.boundingBox())!
    await page.mouse.move(sepBox.x + sepBox.width / 2, sepBox.y + 200)
    await page.mouse.down()
    await page.mouse.move(sepBox.x + 400, sepBox.y + 200, { steps: 10 })
    await page.mouse.up()
    await expect.poll(async () => Math.round((await panel.boundingBox())!.width)).toBe(421)
    await expect.poll(async () => Math.abs(Math.round((await panel.locator('.side-panel-content').boundingBox())!.x - (await panel.boundingBox())!.x))).toBeLessThanOrEqual(2)

    await expect(toolbar.locator('.preview-toolbar-page')).toBeHidden()
    await expect(toolbar.getByRole('button', { name: 'Locate', exact: true })).toBeHidden()
    await expect(toolbar.getByRole('button', { name: 'Search', exact: true })).toBeHidden()
    await expect(fitBtn).toBeVisible()
    await expect(zoomBtn).toBeVisible()
    await expect(toolbar.getByRole('button', { name: 'Download', exact: true })).toBeVisible()
    expect((await toolbar.boundingBox())!.height).toBeLessThanOrEqual(46)
    await page.screenshot({ path: `${SHOTS}/03-narrow-toolbar-light.png` })

    // Widen back for dark mode visual check
    const sepBoxNarrow = (await sep.boundingBox())!
    await page.mouse.move(sepBoxNarrow.x + sepBoxNarrow.width / 2, sepBoxNarrow.y + 200)
    await page.mouse.down()
    await page.mouse.move(sepBoxNarrow.x - 160, sepBoxNarrow.y + 200, { steps: 8 })
    await page.mouse.up()

    await expect.poll(async () => Math.round((await panel.boundingBox())!.width)).toBeGreaterThanOrEqual(560)
    await expect.poll(async () => Math.abs(Math.round((await panel.locator('.side-panel-content').boundingBox())!.x - (await panel.boundingBox())!.x))).toBeLessThanOrEqual(2)
    await page.emulateMedia({ colorScheme: 'dark' })
    await expect.poll(async () => panel.locator('.panel-tab.on').evaluate((el) => getComputedStyle(el).backgroundColor)).toBe('rgb(45, 45, 45)')
    await page.screenshot({ path: `${SHOTS}/04-sheet-preview-dark.png` })
    await panel.locator('.preview-sheet-tabs [role="tab"]', { hasText: 'EmptySheet' }).click()
    await page.screenshot({ path: `${SHOTS}/05-empty-sheet-dark.png` })

    // 4. Corrupt .xlsx -> .preview-error-strip with Retry button & never leaks "xlsx.js"
    await page.emulateMedia({ colorScheme: 'light' })
    await attachFileToComposer(
      page,
      'broken.xlsx',
      'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
      [0x50, 0x4b, 0x03, 0x04, 0x00, 0x01],
    )
    await composer.fill('check broken.xlsx')
    await composer.press('Enter')
    const brokenCard = page.locator('.attachment-file-preview.file-preview-card', { hasText: 'broken.xlsx' })
    await expect(brokenCard).toBeVisible({ timeout: 15_000 })
    await brokenCard.click()
    const errorStrip = panel.locator('.preview-error-strip')
    await expect(errorStrip).toBeVisible({ timeout: 10_000 })
    await expect(errorStrip).not.toContainText(/xlsx\.js/i)
    await expect(errorStrip.getByRole('button', { name: 'Retry' })).toBeVisible()

    // 5. Bot-shared FileDownloadCard: report.pdf uses ArtifactCard skeleton while binary.dat stays compact .file-card
    const { bot } = await api<{ bot: { id: string; cwd: string } }>(page, 'createBot', {
      name: fileBotName,
      backend: 'custom',
      command: fixtureCommand(fileAgent),
      connectors: [],
      notify: false,
    })
    createdBots.push(bot.id)
    writeFileSync(join(bot.cwd, 'report.pdf'), '%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Count 2 /Kids [3 0 R 4 0 R] >> endobj\n')
    writeFileSync(join(bot.cwd, 'binary.dat'), new Uint8Array([0x00, 0x01, 0x02, 0x03]))
    writeFileSync(join(bot.cwd, '.hidden'), 'hidden')
    writeFileSync(join(bot.cwd, 'empty'), '')
    await page.locator('.roster-row', { hasText: fileBotName }).click()
    await api(page, 'send', { botId: bot.id, text: 'send default files' })

    const sharedPdfCard = page.locator('.file-card.file-preview-card', { hasText: 'report.pdf' })
    await expect(sharedPdfCard).toBeVisible({ timeout: 15_000 })
    await expect(sharedPdfCard.locator('.file-preview-card-stage')).toBeVisible()
    await expect(sharedPdfCard.locator('.file-preview-card-footer')).toBeVisible()
    await expect(sharedPdfCard.locator('button[title="Download"]')).toBeVisible()

    const binaryCard = page.locator('.file-card', { hasText: 'binary.dat' })
    await expect(binaryCard).toBeVisible()
    await expect(binaryCard).not.toHaveClass(/file-preview-card/)
    await page.screenshot({ path: `${SHOTS}/06-shared-file-cards-light.png` })
  } finally {
    await page.emulateMedia({ colorScheme: null }).catch(() => {})
    await cdp.send('Emulation.clearDeviceMetricsOverride').catch(() => {})
    await restore()
    for (const botId of createdBots) {
      await api(page, 'deleteBot', { botId }).catch(() => {})
    }
    await browser.close()
  }
})

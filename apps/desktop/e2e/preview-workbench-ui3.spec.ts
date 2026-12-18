import { test, expect, type Locator, type Page } from '@playwright/test'
import { createHash } from 'node:crypto'
import { mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { fixtureCommand } from './fixture-command.ts'
import { api, attach, echoBot, frames, sidePanel, useEnglish, withPrefs } from './sandbox.ts'

const SHOTS = '/tmp/ui3-screenshots'
const fileAgent = resolve(__dirname, '../../../host/tests/fixtures/file_agent.py')

useEnglish()

function utf8(text: string): Uint8Array {
  return new TextEncoder().encode(text)
}

function sha256File(path: string): string {
  return createHash('sha256').update(readFileSync(path)).digest('hex')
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

function buildTwoPagePdf(): Buffer {
  const objects = [
    '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n',
    '2 0 obj\n<< /Type /Pages /Count 2 /Kids [3 0 R 4 0 R] >>\nendobj\n',
    '3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 6 0 R >>\nendobj\n',
    '4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 7 0 R >>\nendobj\n',
    '5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n',
  ]
  const stream1 = [
    'BT',
    '/F1 16 Tf',
    '72 700 Td',
    '(Solar Lease Agreement Section One) Tj',
    '0 -28 Td',
    '(Monthly rent payment is 168000 CNY) Tj',
    '0 -28 Td',
    '(Third line coverage verification clause) Tj',
    'ET',
  ].join('\n')
  const stream2 = [
    'BT',
    '/F1 16 Tf',
    '72 700 Td',
    '(Page Two Wind Turbine Rider) Tj',
    '0 -28 Td',
    '(Annual maintenance credit 92000 CNY) Tj',
    'ET',
  ].join('\n')
  objects.push(`6 0 obj\n<< /Length ${Buffer.byteLength(stream1, 'ascii')} >>\nstream\n${stream1}\nendstream\nendobj\n`)
  objects.push(`7 0 obj\n<< /Length ${Buffer.byteLength(stream2, 'ascii')} >>\nstream\n${stream2}\nendstream\nendobj\n`)

  let pdf = '%PDF-1.4\n'
  const offsets: number[] = [0]
  for (const obj of objects) {
    offsets.push(Buffer.byteLength(pdf, 'ascii'))
    pdf += obj
  }
  const xrefOffset = Buffer.byteLength(pdf, 'ascii')
  pdf += `xref\n0 ${objects.length + 1}\n`
  pdf += '0000000000 65535 f \n'
  for (let i = 1; i < offsets.length; i += 1) {
    pdf += `${String(offsets[i]!).padStart(10, '0')} 00000 n \n`
  }
  pdf += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`
  return Buffer.from(pdf, 'ascii')
}

function buildTwoPageDocx(): number[] {
  return buildZip(new Map([
    ['[Content_Types].xml', utf8(
      '<?xml version="1.0" encoding="UTF-8"?>'
      + '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
      + '<Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/>'
      + '<Default Extension="xml" ContentType="application/xml"/>'
      + '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>'
      + '</Types>',
    )],
    ['_rels/.rels', utf8(
      '<?xml version="1.0" encoding="UTF-8"?>'
      + '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
      + '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>'
      + '</Relationships>',
    )],
    ['word/_rels/document.xml.rels', utf8(
      '<?xml version="1.0" encoding="UTF-8"?>'
      + '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"/>',
    )],
    ['word/document.xml', utf8(
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
      + '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
      + '<w:body>'
      + '<w:p><w:r><w:t>Contract Overview First Line Alpha</w:t></w:r></w:p>'
      + '<w:p><w:r><w:t>Delivery Schedule Second Line Beta</w:t></w:r></w:p>'
      + '<w:p><w:r><w:t>Indemnity Cap Third Line Gamma</w:t></w:r></w:p>'
      + '<w:p><w:r><w:br w:type="page"/></w:r></w:p>'
      + '<w:p><w:r><w:t>Payment Schedule Page Two Delta</w:t></w:r></w:p>'
      + '<w:p><w:r><w:t>Final Signoff Terms Epsilon</w:t></w:r></w:p>'
      + '<w:sectPr><w:pgSz w:w="12240" w:h="15840"/></w:sectPr>'
      + '</w:body></w:document>',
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

async function waitStableClientBox(loc: Locator) {
  await loc.scrollIntoViewIfNeeded()
  const read = async () => loc.evaluate((el) => {
    const r = el.getBoundingClientRect()
    return { x: r.left, y: r.top, width: r.width, height: r.height }
  })
  let prev = await read()
  let stable = 0
  for (let i = 0; i < 20; i += 1) {
    // sleep-ok: poll interval waiting for scroll/zoom animation layout to settle
    await new Promise((r) => setTimeout(r, 100))
    const next = await read()
    if (Math.abs(next.x - prev.x) < 0.5 && Math.abs(next.y - prev.y) < 0.5) {
      stable += 1
      if (stable >= 3) return next
    } else {
      stable = 0
    }
    prev = next
  }
  return prev
}

async function selectAcrossLocators(page: Page, start: Locator, end: Locator) {
  const sBox = await waitStableClientBox(start)
  const eBox = await waitStableClientBox(end)
  const startX = sBox.x + Math.min(8, sBox.width * 0.1)
  const startY = sBox.y + sBox.height / 2
  const endX = eBox.x + Math.max(12, eBox.width - 2)
  const endY = eBox.y + eBox.height / 2
  await page.mouse.move(startX, startY)
  await page.mouse.down()
  for (let i = 1; i <= 12; i += 1) {
    await page.mouse.move(startX + ((endX - startX) * i) / 12, startY + ((endY - startY) * i) / 12)
    await frames(page, 1)
  }
  await page.mouse.up()
}

function boxesOverlap(
  a: { x: number; y: number; width: number; height: number },
  b: { x: number; y: number; width: number; height: number },
): boolean {
  return a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y
}

test('UI-3: multi-page PDF & DOCX thumbnails, line-by-line highlights, 294x208 comment editor, markers, and non-destructive draft reflow', async () => {
  test.setTimeout(150_000)
  mkdirSync(SHOTS, { recursive: true })
  const { browser, page } = await attach()
  const cdp = await page.context().newCDPSession(page)
  const fileBotName = `UI-3 files ${Date.now()}`
  const echoName = `UI-3 echo ${Date.now()}`
  const restore = await withPrefs(page, {
    listHidden: false,
    detailsPanelWidth: 560,
    panelLayout: [{ tabs: ['details'], shown: 'details' }],
  })
  const createdBots: string[] = []
  const submitShortcut = process.platform === 'darwin' ? 'Meta+Enter' : 'Control+Enter'

  try {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1500, height: 860, deviceScaleFactor: 1, mobile: false })

    // 1. Multi-page PDF via bot workspace (real file on disk to verify sha256 + mtimeMs stay untouched).
    const { bot: fileBot } = await api<{ bot: { id: string; cwd: string } }>(page, 'createBot', {
      name: fileBotName,
      backend: 'custom',
      command: fixtureCommand(fileAgent),
      connectors: [],
      notify: false,
    })
    createdBots.push(fileBot.id)

    const pdfPath = join(fileBot.cwd, 'report.pdf')
    writeFileSync(pdfPath, buildTwoPagePdf())
    writeFileSync(join(fileBot.cwd, 'binary.dat'), new Uint8Array([0x01]))
    writeFileSync(join(fileBot.cwd, '.hidden'), 'h')
    writeFileSync(join(fileBot.cwd, 'empty'), '')

    const beforePdfSha = sha256File(pdfPath)
    const beforePdfMtime = statSync(pdfPath).mtimeMs

    await page.locator('.roster-row', { hasText: fileBotName }).click()
    await api(page, 'send', { botId: fileBot.id, text: 'send default files' })

    const pdfCard = page.locator('.file-card.file-preview-card', { hasText: 'report.pdf' })
    await expect(pdfCard).toBeVisible({ timeout: 15_000 })
    await pdfCard.click()

    const panel = sidePanel(page)
    await expect(panel.locator('.preview-panel')).toBeVisible({ timeout: 15_000 })

    // Left thumbnail rail renders 2 PDF pages with active aria-current="page"
    const pdfThumbs = panel.locator('.preview-thumb-rail .preview-thumb')
    await expect(pdfThumbs).toHaveCount(2, { timeout: 15_000 })
    await expect(pdfThumbs.nth(0)).toHaveAttribute('aria-current', 'page')
    await expect(pdfThumbs.nth(1)).not.toHaveAttribute('aria-current', 'page')

    // Click thumbnail 2 -> jumps to page 2 & updates active highlight
    await pdfThumbs.nth(1).click()
    await expect(pdfThumbs.nth(1)).toHaveAttribute('aria-current', 'page')
    await expect(panel.locator('.preview-toolbar-page')).toContainText('2 / 2')
    await pdfThumbs.nth(0).click()
    await expect(pdfThumbs.nth(0)).toHaveAttribute('aria-current', 'page')

    // Wait for TextLayer spans on PDF page 1 and drag-select across 2 lines
    const pdfPage1 = panel.locator('.pdf-page-frame[data-pdf-page="1"]')
    const line1Span = pdfPage1.locator('.textLayer span', { hasText: 'Solar Lease Agreement Section One' })
    const line2Span = pdfPage1.locator('.textLayer span', { hasText: 'Monthly rent payment is 168000 CNY' })
    await expect(line1Span).toBeVisible({ timeout: 15_000 })
    await expect(line2Span).toBeVisible()

    await selectAcrossLocators(page, line1Span, line2Span)
    const selPopover = page.locator('.preview-selection-popover')
    await expect(selPopover).toBeVisible({ timeout: 5_000 })
    await expect(selPopover.locator('button')).toHaveCount(2)
    await expect(selPopover.locator('button').nth(0)).toHaveText('Annotation')
    await expect(selPopover.locator('button').nth(1)).toHaveText('Copy')
    await expect(selPopover.getByRole('button', { name: 'Request edit' })).toHaveCount(0)
    const pendingHighlights = pdfPage1.locator('.preview-pt-highlight.pending-selection')
    await expect.poll(() => pendingHighlights.count()).toBeGreaterThanOrEqual(2)

    // IME composing Esc must NOT dismiss popover; plain Esc MUST dismiss popover
    await page.evaluate(() => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', isComposing: true, keyCode: 229, bubbles: true }))
    })
    await expect(selPopover).toBeVisible()
    await page.keyboard.press('Escape')
    await expect(selPopover).toHaveCount(0)

    // Select again -> open 294x208 Comment Editor cleanly without covering selected highlight
    await selectAcrossLocators(page, line1Span, line2Span)
    await expect(selPopover).toBeVisible()
    const selectionBoxesBeforeOpen = await pendingHighlights.evaluateAll((els) =>
      els.map((el) => {
        const r = el.getBoundingClientRect()
        return { x: r.left, y: r.top, width: r.width, height: r.height }
      }),
    )
    await selPopover.getByRole('button', { name: 'Annotation', exact: true }).click()

    const editor = panel.locator('.preview-comment-editor')
    await expect(editor).toBeVisible()
    const editorBox = (await editor.boundingBox())!
    expect(editorBox.width).toBeGreaterThanOrEqual(180)
    expect(editorBox.width).toBeLessThanOrEqual(260)
    expect(editorBox.height).toBeGreaterThanOrEqual(80)
    expect(editorBox.height).toBeLessThanOrEqual(170)
    for (const selBox of selectionBoxesBeforeOpen) {
      expect(boxesOverlap(editorBox, selBox)).toBe(false)
    }

    // Highlight stays visible and aligned when zooming to 150% and back to Fit
    await expect.poll(() => pendingHighlights.count()).toBeGreaterThanOrEqual(2)
    await panel.getByRole('button', { name: 'Zoom', exact: true }).click()
    await page.locator('.preview-zoom-menu button', { hasText: '150%' }).click()
    const pageBox150 = (await pdfPage1.boundingBox())!
    const hlBox150 = (await pendingHighlights.first().boundingBox())!
    expect(hlBox150.x).toBeGreaterThanOrEqual(pageBox150.x - 1)
    expect(hlBox150.x + hlBox150.width).toBeLessThanOrEqual(pageBox150.x + pageBox150.width + 1)
    await panel.getByRole('button', { name: 'Zoom to fit', exact: true }).click()

    // Save with Cmd/Ctrl+Enter -> creates 20x20 marker badge #1 + 252px hover card
    const editorTextarea = editor.locator('textarea')
    await editorTextarea.fill('Verify Q1 solar escalation terms')
    await editorTextarea.press(submitShortcut)
    await expect(editor).toHaveCount(0)

    const marker1 = pdfPage1.locator('.preview-comment-marker').first()
    await expect(marker1).toBeVisible()
    await expect(marker1).toHaveText('1')
    const markerBox = (await marker1.boundingBox())!
    expect(Math.round(markerBox.width)).toBe(20)
    expect(Math.round(markerBox.height)).toBe(20)

    await marker1.hover()
    const hoverCard = pdfPage1.locator('.preview-annotation-card').first()
    await expect(hoverCard).toBeVisible()
    await expect(hoverCard).toContainText('Verify Q1 solar escalation terms')
    expect(Math.round((await hoverCard.boundingBox())!.width)).toBe(252)

    await page.screenshot({ path: `${SHOTS}/01-pdf-workbench-light.png` })

    // Click existing marker -> opens 294x208 editor pre-filled, update text and Save
    await marker1.click()
    await expect(editor).toBeVisible()
    await expect(editor.locator('textarea')).toHaveValue('Verify Q1 solar escalation terms')
    await editor.locator('textarea').fill('Updated Q1 solar terms v2')
    await editor.locator('button.primary').click()
    await expect(editor).toHaveCount(0)
    await marker1.hover()
    await expect(hoverCard).toContainText('Updated Q1 solar terms v2')

    // Original file on disk must be untouched (sha256 + mtimeMs identical)
    expect(sha256File(pdfPath)).toBe(beforePdfSha)
    expect(statSync(pdfPath).mtimeMs).toBe(beforePdfMtime)

    // A new annotation becomes a compact composer chip; the full preview URL is added only when the user sends.
    const line3Span = pdfPage1.locator('.textLayer span', { hasText: 'Third line coverage verification clause' })
    await expect(line3Span).toBeVisible()
    const composer = page.locator('.composer .composer-input')
    await selectAcrossLocators(page, line3Span, line3Span)
    await expect(selPopover).toBeVisible()
    await selPopover.getByRole('button', { name: 'Annotation', exact: true }).click()
    await editor.locator('textarea').fill('Please revise the selected passage.')
    await editor.locator('button.primary').click()
    await expect(editor).toHaveCount(0)
    await panel.getByRole('button', { name: /Send \d+ review notes to chat/ }).click()

    const chips = page.locator('.composer .review-note-chip')
    await expect(chips).toHaveCount(2)
    await expect(chips.first()).toContainText('report.pdf')
    await expect(composer).not.toContainText('codync-preview:')
    await expect(composer).not.toContainText('rects=')
    // Removing one chip leaves the other pending note; deleting a chip must not send anything by itself.
    await chips.first().getByRole('button', { name: 'Clear' }).click()
    await expect(chips).toHaveCount(1)

    // Send the typed text plus the chip: the message carries the compact anchor link, not the composer draft.
    await composer.fill('Please apply these PDF notes')
    await composer.press('Enter')
    await expect(page.locator('.chat-row', { hasText: 'Please apply these PDF notes' })).toBeVisible({ timeout: 15_000 })
    const sentRow = page.locator('.chat-row', { hasText: 'Please apply these PDF notes' })
    await expect(sentRow).toBeVisible({ timeout: 15_000 })
    const sentLink = sentRow.locator('.chat-preview-links button', { hasText: 'report.pdf' }).last()
    await expect(composer).not.toContainText('codync-preview:')
    await expect(chips).toHaveCount(0)
    await sentLink.click()
    await expect(panel.locator('.preview-panel')).toBeVisible()
    await expect(panel.locator('.preview-toolbar-page')).toContainText('1 / 2')
    await expect.poll(() => pdfPage1.locator('.preview-pt-highlight.pending-selection').count()).toBeGreaterThan(0)
    await expect(pdfPage1.locator('.preview-annotation-card')).toHaveCount(0)
    // Dark mode check + screenshot
    await page.emulateMedia({ colorScheme: 'dark' })
    await expect.poll(async () => panel.locator('.panel-tab.on').evaluate((el) => getComputedStyle(el).backgroundColor)).toBe('rgb(45, 45, 45)')
    await page.screenshot({ path: `${SHOTS}/02-pdf-workbench-dark.png` })
    await page.emulateMedia({ colorScheme: 'light' })

    // Narrow panel <= 480px collapses thumbnail rail cleanly; widen restores it
    const sep = panel.locator('[role="separator"][aria-orientation="vertical"]')
    const sepBox = (await sep.boundingBox())!
    await page.mouse.move(sepBox.x + sepBox.width / 2, sepBox.y + 200)
    await page.mouse.down()
    await page.mouse.move(sepBox.x + 300, sepBox.y + 200, { steps: 10 })
    await page.mouse.up()
    await expect.poll(async () => Math.round((await panel.boundingBox())!.width)).toBe(421)
    await expect(panel.locator('.preview-thumb-rail')).toBeHidden()

    const sepNarrow = (await sep.boundingBox())!
    await page.mouse.move(sepNarrow.x + sepNarrow.width / 2, sepNarrow.y + 200)
    await page.mouse.down()
    await page.mouse.move(sepNarrow.x - 160, sepNarrow.y + 200, { steps: 8 })
    await page.mouse.up()
    await expect(panel.locator('.preview-thumb-rail')).toBeVisible()

    // 2. Multi-page DOCX in echo bot chat
    const echo = await echoBot(page, echoName)
    createdBots.push(echo.id)
    await page.locator('.roster-row', { hasText: echoName }).click()

    await composer.fill('warmup docx')
    await composer.press('Enter')
    await expect(page.locator('.chat-row', { hasText: 'mode agent' }).first()).toBeVisible({ timeout: 15_000 })

    await attachFileToComposer(
      page,
      'multi-page.docx',
      'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
      buildTwoPageDocx(),
    )
    await composer.fill('review multi-page.docx')
    await composer.press('Enter')

    const docxCard = page.locator('.attachment-file-preview.file-preview-card', { hasText: 'multi-page.docx' })
    await expect(docxCard).toBeVisible({ timeout: 15_000 })
    await docxCard.click()

    await expect(panel.locator('.docx-stage-content section.codync-docx')).toHaveCount(2, { timeout: 15_000 })
    const docxThumbs = panel.locator('.preview-thumb-rail .preview-thumb')
    await expect(docxThumbs).toHaveCount(2)
    await expect(docxThumbs.nth(0)).toContainText('Contract Overview')
    await expect(docxThumbs.nth(1)).toContainText('Payment Schedule')
    await expect(docxThumbs.nth(0)).toHaveAttribute('aria-current', 'page')

    // Jump to page 2 via thumbnail rail and back to page 1
    await docxThumbs.nth(1).click()
    await expect(docxThumbs.nth(1)).toHaveAttribute('aria-current', 'page')
    await docxThumbs.nth(0).click()
    await expect(docxThumbs.nth(0)).toHaveAttribute('aria-current', 'page')

    // Multi-line selection on DOCX page 1
    const docxPage1 = panel.locator('.docx-stage-content section.codync-docx').nth(0)
    const docxP1 = docxPage1.locator('p span', { hasText: 'Contract Overview First Line Alpha' })
    const docxP2 = docxPage1.locator('p span', { hasText: 'Delivery Schedule Second Line Beta' })
    await expect(docxP1).toBeVisible()
    await expect(docxP2).toBeVisible()
    await panel.locator('.preview-stage-viewport').evaluate((el) => { el.scrollTop = 0 })
    await frames(page, 9)
    await selectAcrossLocators(page, docxP1, docxP2)
    await expect(selPopover).toBeVisible()
    await expect(docxPage1.locator('.preview-pt-highlight.pending-selection')).toHaveCount(2)
    await selPopover.getByRole('button', { name: 'Annotation', exact: true }).click({ timeout: 5000 })
    await expect(editor).toBeVisible({ timeout: 5000 })
    const docxEditorBox = (await editor.boundingBox())!
    expect(docxEditorBox.width).toBeGreaterThanOrEqual(180)
    expect(docxEditorBox.width).toBeLessThanOrEqual(260)
    expect(docxEditorBox.height).toBeGreaterThanOrEqual(80)
    expect(docxEditorBox.height).toBeLessThanOrEqual(170)

    await editor.locator('textarea').fill('Clarify delivery milestone SLA')
    await editor.locator('button.primary').click()
    await expect(editor).toHaveCount(0, { timeout: 5000 })

    const docxMarker = docxPage1.locator('.preview-comment-marker').first()
    await expect(docxMarker).toBeVisible()
    await expect(docxMarker).toHaveText('1')
    await docxMarker.hover()
    await expect(docxPage1.locator('.preview-annotation-card').first()).toContainText('Clarify delivery milestone SLA')
    await page.screenshot({ path: `${SHOTS}/03-docx-workbench-light.png` })

    // DOCX annotations use the same single Annotation entry and stay as a composer chip until send.
    const docxP3 = docxPage1.locator('p span', { hasText: 'Indemnity Cap Third Line Gamma' })
    const echoMsgsBefore = await page.locator('.chat-row').count()
    const docxChips = page.locator('.composer .review-note-chip')
    await expect(docxChips).toHaveCount(0)
    await selectAcrossLocators(page, docxP3, docxP3)
    await expect(selPopover).toBeVisible()
    await expect(selPopover.getByRole('button', { name: 'Request edit' })).toHaveCount(0)
    await selPopover.getByRole('button', { name: 'Annotation', exact: true }).click()
    await editor.locator('textarea').fill('Clarify the indemnity cap')
    await editor.locator('button.primary').click()
    await expect(editor).toHaveCount(0)
    await panel.getByRole('button', { name: /Send \d+ review notes to chat/ }).click()

    await expect(docxChips).toHaveCount(2)
    await expect(docxChips.first()).toContainText('multi-page.docx')
    await expect(composer).not.toContainText('codync-preview:')
    await expect(page.locator('.chat-row')).toHaveCount(echoMsgsBefore)

    await page.emulateMedia({ colorScheme: 'dark' })
    await page.screenshot({ path: `${SHOTS}/04-docx-workbench-dark.png` })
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

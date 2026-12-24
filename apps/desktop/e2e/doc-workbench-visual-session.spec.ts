import { test, expect, type Page } from '@playwright/test'
import { mkdirSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { deflateSync } from 'node:zlib'
import { fixtureCommand } from './fixture-command.ts'
import { api, attach, echoBot, frames, openDetails, setViewport, sidePanel, useEnglish, withPrefs, workBot } from './sandbox.ts'

const subagentAgent = resolve(__dirname, '../../../host/tests/fixtures/subagent_agent.py')

function resolveShotsDir(): string {
  const envDir = process.env.CODYNC_E2E_SHOTS_DIR?.trim() || process.env.CORDYNC_E2E_SHOTS_DIR?.trim()
  const dir = envDir || test.info().outputPath('shots')
  mkdirSync(dir, { recursive: true })
  return dir
}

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

function pngChunk(type: string, data: Uint8Array): Uint8Array {
  const chunk = new Uint8Array(12 + data.length)
  const view = new DataView(chunk.buffer)
  view.setUint32(0, data.length, false)
  chunk.set(utf8(type), 4)
  chunk.set(data, 8)
  view.setUint32(8 + data.length, crc32(chunk.subarray(4, 8 + data.length)), false)
  return chunk
}

function buildSolidPng(width = 24, height = 24, rgba: [number, number, number, number] = [255, 103, 0, 255]): Buffer {
  const signature = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10])
  const ihdr = new Uint8Array(13)
  const ihdrView = new DataView(ihdr.buffer)
  ihdrView.setUint32(0, width, false)
  ihdrView.setUint32(4, height, false)
  ihdr[8] = 8
  ihdr[9] = 6
  const stride = 1 + width * 4
  const raw = new Uint8Array(stride * height)
  for (let y = 0; y < height; y += 1) {
    const rowStart = y * stride
    raw[rowStart] = 0
    for (let x = 0; x < width; x += 1) {
      const px = rowStart + 1 + x * 4
      raw[px] = rgba[0]
      raw[px + 1] = rgba[1]
      raw[px + 2] = rgba[2]
      raw[px + 3] = rgba[3]
    }
  }
  return Buffer.concat([
    signature,
    pngChunk('IHDR', ihdr),
    pngChunk('IDAT', deflateSync(raw)),
    pngChunk('IEND', new Uint8Array(0)),
  ])
}

async function dropComposerFile(page: Page, name: string, mime: string, content: Buffer) {
  const bytesArr = Array.from(content)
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

function buildZip(files: Map<string, Uint8Array>): Buffer {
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
  return Buffer.concat([...chunks, ...central, end])
}

function buildTemplateDocxBase64(): string {
  const zip = buildZip(new Map([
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
      + '<w:p><w:r><w:t>Notice of Acceptance</w:t></w:r></w:p>'
      + '<w:p><w:r><w:t>Client: {{client}}</w:t></w:r></w:p>'
      + '<w:p><w:r><w:t>Settlement Amount: {{amount}}</w:t></w:r></w:p>'
      + '<w:sectPr><w:pgSz w:w="12240" w:h="15840"/></w:sectPr>'
      + '</w:body></w:document>',
    )],
  ]))
  return zip.toString('base64')
}

test('Doc Workbench: edit, diff restore, paged preview, draft/reference isolation with anchors, template fill, layout check & export', async () => {
  test.setTimeout(150_000)
  const shotsDir = resolveShotsDir()
  const { browser, page } = await attach()
  const restore = await withPrefs(page, {
    listHidden: false,
    detailsPanelWidth: 560,
    panelLayout: [{ tabs: ['details'], shown: 'details' }],
  })
  const createdBots: string[] = []

  try {
    const bot = await echoBot(page, `DocWB e2e ${Date.now()}`)
    createdBots.push(bot.id)

    writeFileSync(join(bot.cwd, 'draft-brief.md'), '# Project Brief\nInitial scope clause.\nPending signoff.')
    writeFileSync(join(bot.cwd, 'ref-source.md'), 'Original statutory reference clause.\nPenalty cap is 5%.')
    const tplBase64 = buildTemplateDocxBase64()
    const imported = await api<{ relativePath: string }>(page, 'previewImportDocx', {
      botId: bot.id,
      filename: 'contract-template.docx',
      dataBase64: tplBase64,
      relativePath: 'templates/contract-template.docx',
    })
    expect(imported.relativePath).toBe('templates/contract-template.docx')
    await api(page, 'previewSetRole', { botId: bot.id, relativePath: 'ref-source.md', role: 'reference' })
    await api(page, 'previewSetRole', { botId: bot.id, relativePath: 'templates/contract-template.docx', role: 'template' })

    await page.locator('.roster-row', { hasText: 'DocWB e2e' }).click()
    const panel = await openDetails(page, 'Preview')
    const preview = panel.locator('.preview-panel')

    // Pick draft-brief.md from the folded workspace files and set role -> Active Draft
    await preview.locator('.preview-picker-toggle').click()
    await preview.locator('.preview-file-choice', { hasText: 'draft-brief.md' }).click()
    await expect(preview.locator('.preview-toolbar-filename')).toHaveText('draft-brief.md')

    await preview.locator('.preview-toolbar .doc-role-pill').click()
    await page.getByRole('menuitemradio', { name: 'Set as Active Draft' }).click()
    await expect(preview.locator('.preview-toolbar .doc-role-pill')).toContainText('Active Draft')

    // Save baseline, edit draft, check redline diff, and restore baseline
    await preview.getByRole('tab', { name: 'Diff', exact: true }).click()
    await preview.getByRole('button', { name: 'Save baseline' }).click()
    await expect(preview.locator('.doc-diff-clean')).toBeVisible({ timeout: 10_000 })

    await preview.getByRole('tab', { name: 'Edit', exact: true }).click()
    const editor = preview.locator('.doc-editor-textarea')
    await editor.fill('# Project Brief\nInitial scope clause.\nPending signoff.\nAdded liquidated damages line.')
    await preview.getByRole('button', { name: 'Save', exact: true }).click()

    await preview.getByRole('tab', { name: 'Diff', exact: true }).click()
    await expect(preview.locator('.doc-diff-row.kind-insert')).toContainText('Added liquidated damages line.')
    await preview.getByRole('button', { name: 'Restore baseline' }).click()
    await expect(preview.locator('.doc-diff-clean')).toBeVisible({ timeout: 10_000 })

    // Paged reading preview
    await preview.getByRole('tab', { name: 'Paged', exact: true }).click()
    await expect(preview.locator('.paged-doc-sheet').first()).toContainText('Project Brief')

    // Open ref-source.md via context rail -> Reference (read-only) & verify compare + anchor cite
    await expect(preview.locator('.doc-context-rail')).toContainText('ref-source.md', { timeout: 10_000 })
    await preview.locator('.doc-context-rail button', { hasText: 'ref-source.md' }).first().click()
    await expect(preview.locator('.preview-toolbar .doc-role-pill')).toContainText('Reference')
    await preview.getByRole('tab', { name: 'Edit', exact: true }).click()
    await expect(preview.locator('.doc-readonly-banner')).toContainText('Reference material is read-only.')
    await expect(preview.locator('.doc-editor-textarea')).toHaveAttribute('readonly', '')

    // Switch back to draft and open Reference comparison + cite anchor
    await preview.locator('.doc-context-rail button', { hasText: 'draft-brief.md' }).first().click()
    await preview.locator('.doc-workbench-actions').getByRole('button', { name: 'Compare' }).click()
    const comparePane = preview.locator('.doc-compare-pane')
    await expect(comparePane).toContainText('Penalty cap is 5%.')
    await comparePane.locator('.doc-compare-cite-btn').first().click()
    await expect(page.locator('.composer:not(.thread-chat .composer) .composer-input')).toHaveAttribute('data-value', /ref-source\.md/)

    // Switch to locked DOCX template via context rail, verify overwrite lock, fill into new draft, run layout check & check export RPC
    await expect(preview.locator('.doc-context-rail')).toContainText('contract-template.docx', { timeout: 10_000 })
    await preview.locator('.doc-context-rail button', { hasText: 'contract-template.docx' }).first().click()
    await expect(preview.locator('.preview-toolbar .doc-role-pill')).toContainText('Locked template')

    await preview.getByRole('button', { name: /Template/ }).click()
    const sheet = page.locator('.sheet, [role="dialog"]').filter({ hasText: 'Fill DOCX template' })
    await expect(sheet).toBeVisible({ timeout: 10_000 })
    await sheet.getByPlaceholder('client').fill('Acme Solar Co.')
    await sheet.getByPlaceholder('amount').fill('98000 CNY')
    const outInput = sheet.locator('label', { hasText: 'Output file (.docx)' }).locator('input')
    await outInput.fill('templates/contract-template.docx')
    await expect(sheet).toContainText('Locked template cannot be overwritten')
    await outInput.fill('drafts/contract-filled.docx')
    await sheet.getByRole('button', { name: 'Generate filled DOCX' }).click()

    await expect(preview.locator('.preview-toolbar-filename')).toHaveText('contract-filled.docx', { timeout: 15_000 })
    await expect(preview.locator('.preview-toolbar .doc-role-pill')).toContainText('Active Draft')
    await preview.getByRole('tab', { name: 'Edit paragraphs', exact: true }).click()
    await expect(preview.locator('.docx-paragraph-list')).toContainText('Acme Solar Co.')
    await expect(preview.locator('.docx-paragraph-list')).toContainText('98000 CNY')

    await preview.locator('.doc-workbench-actions').getByRole('button', { name: 'Layout' }).click()
    await expect(preview.locator('.doc-layout-drawer')).toBeVisible({ timeout: 15_000 })
    await expect(preview.locator('section.codync-docx').first()).toBeVisible({ timeout: 15_000 })
    await expect(preview.locator('.doc-layout-drawer .doc-layout-summary')).toBeVisible({ timeout: 15_000 })
    await page.screenshot({ path: `${shotsDir}/e2e-01-doc-workbench.png` })

    // Verify Export menu items render and host DOCX export returns valid PK zip payload (avoiding native OS Save dialog block)
    await preview.locator('.doc-workbench-actions').getByRole('button', { name: 'Export' }).click()
    await expect(page.getByRole('menuitem', { name: 'Export as .docx' })).toBeVisible()
    await expect(page.getByRole('menuitem', { name: 'Export as .pdf' })).toBeVisible()
    await page.keyboard.press('Escape')

    const exported = await api<{ filename: string; data: string }>(page, 'previewExportDocx', {
      botId: bot.id,
      relativePath: 'drafts/contract-filled.docx',
    })
    expect(exported.filename).toContain('.docx')
    expect(Buffer.from(exported.data, 'base64').subarray(0, 2).toString('ascii')).toBe('PK')
  } finally {
    await page.keyboard.press('Escape').catch(() => undefined)
    await restore()
    for (const botId of createdBots.reverse()) await api(page, 'deleteBot', { botId }).catch(() => undefined)
    await browser.close()
  }
})

test('Visual Session MVP (1:1 bot): aggregates subagent trace steps, bot color turn card & workspace image context preview', async () => {
  test.setTimeout(120_000)
  const shotsDir = resolveShotsDir()
  const { browser, page } = await attach()
  const restore = await withPrefs(page, {
    listHidden: false,
    detailsPanelWidth: 540,
    panelLayout: [{ tabs: ['details'], shown: 'details' }],
  })
  let botId: string | undefined

  try {
    const name = `SessionBot ${Date.now()}`
    const { bot } = await api<{ bot: { id: string; cwd: string } }>(page, 'createBot', {
      name,
      backend: 'custom',
      command: fixtureCommand(subagentAgent),
      avatarColor: 'cyan',
      connectors: [],
      skills: [],
      notify: false,
    })
    botId = bot.id

    writeFileSync(join(bot.cwd, 'draft-plan.md'), '# Release Plan\nItem 1')
    writeFileSync(join(bot.cwd, 'ref-checklist.md'), 'Checklist baseline')
    mkdirSync(join(bot.cwd, 'shots'), { recursive: true })
    writeFileSync(join(bot.cwd, 'shots/wireframe.png'), buildSolidPng())
    await api(page, 'previewSetRole', { botId, relativePath: 'draft-plan.md', role: 'draft' })
    await api(page, 'previewSetRole', { botId, relativePath: 'ref-checklist.md', role: 'reference' })

    await page.locator('.roster-row', { hasText: name }).click()
    await api(page, 'send', { botId, text: 'go' })
    await expect(page.locator('.message.agent', { hasText: 'Both subagents are done.' }).last()).toBeVisible({ timeout: 25_000 })

    const panel = await openDetails(page, 'Tasks')
    const flow = panel.locator('[data-testid="session-flow-view"]')
    await expect(flow).toBeVisible()
    await expect(flow.getByTestId('session-flow-bot-status')).toBeVisible()

    const steps = flow.locator('[data-testid="session-flow-steps"]')
    await expect(steps).toContainText('Count files')
    await expect(steps).toContainText('Print working directory')
    await expect(steps).toContainText('Subagent:')
    await expect(steps.locator('.session-flow-turn-card.has-bot-accent').first()).toBeVisible()

    // The tasks tab shows the symmetric status stats; documents and draft/reference roles stay out of its top level.
    await expect(flow.locator('.session-flow-stats .session-flow-stat')).toHaveCount(5)
    await expect(flow.locator('[data-testid="session-flow-context"]')).toHaveCount(0)
    await expect(flow.locator('.doc-context-rail')).toHaveCount(0)
    await page.screenshot({ path: `${shotsDir}/e2e-02-session-map-1on1.png` })

    // Workspace files stay folded in the preview picker until expanded; the draft opens from there.
    const previewPanel = await openDetails(page, 'Preview')
    const preview = previewPanel.locator('.preview-panel')
    await expect(preview.locator('.preview-picker-toggle')).toBeVisible({ timeout: 10_000 })
    await preview.locator('.preview-picker-toggle').click()
    await preview.locator('.preview-file-choice', { hasText: 'draft-plan.md' }).click()
    await expect(preview.locator('.preview-toolbar-filename')).toHaveText('draft-plan.md', { timeout: 10_000 })
  } finally {
    await page.keyboard.press('Escape').catch(() => undefined)
    await restore()
    if (botId) await api(page, 'deleteBot', { botId }).catch(() => undefined)
    await browser.close()
  }
})

test('Visual Session MVP (group): per-bot colored reply bubbles (light & dark), non-idle active member status & inline @mentions', async () => {
  test.setTimeout(120_000)
  const shotsDir = resolveShotsDir()
  const { browser, page } = await attach()
  const cdp = await page.context().newCDPSession(page)
  const restore = await withPrefs(page, {
    listHidden: false,
    detailsPanelWidth: 540,
  })
  const made: string[] = []

  try {
    const stamp = String(Date.now()).slice(-7)
    const crew = await workBot(page, `Crew_${stamp}`)
    made.push(crew.id)
    await api(page, 'updateBot', { id: crew.id, avatarColor: 'orange' })
    const scout = await echoBot(page, `Scout_${stamp}`)
    made.push(scout.id)
    await api(page, 'updateBot', { id: scout.id, avatarColor: 'violet' })
    const groupName = `FlowRoom_${stamp}`
    const { bot: group } = await api<{ bot: { id: string } }>(page, 'createBot', {
      name: groupName,
      kind: 'group',
      members: [crew.id, scout.id],
    })
    made.push(group.id)

    await api(page, 'groupKanbanSave', {
      groupId: group.id,
      revision: 1,
      goal: 'Review and approve the complete documentation workbench handoff, validate all account and group controls, confirm client layout across platforms, and publish the final release readiness report before the scheduled launch window',
      announcement: '',
      checklist: [],
      tasks: [
        { id: 'c1', title: 'Draft contract body', description: '', status: 'done', owner: crew.id, priority: 'normal' },
        { id: 'c2', title: 'Audit compliance clauses', description: '', status: 'in_progress', owner: scout.id, priority: 'normal' },
      ],
    })

    await page.locator('.roster-row', { hasText: groupName }).click()
    // Each member's own reply is a bubble of its own: the task line below sits outside the bubble, so it carries none.
    await api(page, 'send', { botId: group.id, text: `@Crew_${stamp} say hello` })
    await expect(page.locator('.bubble.agent.has-bot-accent', { hasText: /reply: / }).last()).toBeVisible({ timeout: 25_000 })
    await api(page, 'send', { botId: group.id, text: `@Crew_${stamp}\nADD Review_${stamp}|HOLD:working` })
    await expect(page.locator('.chat-scroll, main').first().getByText(`Started: Review_${stamp}`)).toBeVisible({ timeout: 25_000 })
    await expect(page.locator('.message.agent', { hasText: `Started: Review_${stamp}` }).locator('.bubble')).toHaveCount(0)

    // Also get a second bot reply with a different avatar color so we verify distinct bubble accents in both themes.
    await api(page, 'send', { botId: group.id, text: `@Scout_${stamp} Please coordinate with @Crew_${stamp}` })
    await expect(page.locator('.bubble.agent', { hasText: `Scout_${stamp}` }).or(page.locator('.bubble.agent', { hasText: 'mode read-only' })).last()).toBeVisible({ timeout: 25_000 })

    // Check inline @bot mention pill rendered with avatar + accent styling.
    await expect(page.locator('.bubble.agent .md-bot-mention.has-bot-accent').first()).toBeVisible()

    // Verify per-bot colored reply bubbles have distinct computed backgrounds matching their avatar colors.
    const crewBubble = page.locator(`.message.agent[data-author="${crew.id}"] .bubble.agent`).last()
    const scoutBubble = page.locator(`.message.agent[data-author="${scout.id}"] .bubble.agent`).last()
    const crewBubbleBg = await crewBubble.evaluate((el) => getComputedStyle(el).backgroundColor)
    const scoutBubbleBg = await scoutBubble.evaluate((el) => getComputedStyle(el).backgroundColor)
    expect(crewBubbleBg).not.toBe(scoutBubbleBg)
    await page.screenshot({ path: `${shotsDir}/e2e-03-group-bot-colors-light.png` })

    await page.emulateMedia({ colorScheme: 'dark' })
    await frames(page, 2)
    const crewBubbleDarkBg = await crewBubble.evaluate((el) => getComputedStyle(el).backgroundColor)
    const scoutBubbleDarkBg = await scoutBubble.evaluate((el) => getComputedStyle(el).backgroundColor)
    expect(crewBubbleDarkBg).not.toBe(scoutBubbleDarkBg)
    await page.screenshot({ path: `${shotsDir}/e2e-04-group-bot-colors-dark.png` })
    await page.emulateMedia({ colorScheme: 'light' })
    await frames(page, 2)

    const details = page.locator('.details-panel')
    if (!(await details.isVisible())) await page.locator('.title-pill').click()
    await expect(details.locator('.group-details-flow')).toBeVisible()

    // Switch Group Details SegmentedChoice -> Tasks
    await details.getByRole('tab', { name: 'Tasks', exact: true }).click()

    const flow = details.locator('[data-testid="session-flow-view"]')
    await expect(flow).toBeVisible()
    await expect(flow.getByTestId('session-flow-bot-status')).not.toContainText('Idle')
    const goal = 'Review and approve the complete documentation workbench handoff, validate all account and group controls, confirm client layout across platforms, and publish the final release readiness report before the scheduled launch window'
    await expect(flow).toContainText(goal)
    const goalRow = flow.locator('.session-flow-goal')
    const goalLayout = await goalRow.evaluate((element) => {
      const label = element.querySelector('.value-row > :first-child')
      const value = element.querySelector('.session-flow-goal-value')
      if (!label || !value) throw new Error('group goal row is missing its label or value')
      const labelStyle = getComputedStyle(label)
      const valueStyle = getComputedStyle(value)
      return {
        labelWhiteSpace: labelStyle.whiteSpace,
        labelFlexShrink: labelStyle.flexShrink,
        valueWhiteSpace: valueStyle.whiteSpace,
        valueTextAlign: valueStyle.textAlign,
        valueOverflows: value.scrollWidth > value.clientWidth,
      }
    })
    expect(goalLayout).toEqual({
      labelWhiteSpace: 'nowrap',
      labelFlexShrink: '0',
      valueWhiteSpace: 'nowrap',
      valueTextAlign: 'left',
      valueOverflows: true,
    })
    const peers = flow.locator('[data-testid="session-flow-peers"]')
    await expect(peers).toContainText(`Crew_${stamp}`)
    await expect(peers).toContainText(`Scout_${stamp}`)
    // Crew holds an active HOLD task so Crew's peer row must NOT say Idle.
    const crewPeer = peers.locator('.session-flow-node', { hasText: `Crew_${stamp}` })
    await expect(crewPeer).not.toContainText('Idle')
    await expect(flow.locator('[data-testid="session-flow-tasks"]')).toContainText('Draft contract body')
    await expect(flow.locator('[data-testid="session-flow-tasks"]')).toContainText(`Review_${stamp}`)
    await page.screenshot({ path: `${shotsDir}/e2e-05-group-session-map.png` })
    const panelToken = () => page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--panel').trim())
    const lightPanel = await panelToken()
    await page.emulateMedia({ colorScheme: 'dark' })
    await expect.poll(panelToken).not.toBe(lightPanel)
    await frames(page, 2)
    await page.screenshot({ path: `${shotsDir}/e2e-05b-group-session-map-dark.png` })
    await page.emulateMedia({ colorScheme: 'light' })
    await expect.poll(panelToken).toBe(lightPanel)
    await frames(page, 2)
    await setViewport(cdp, 920, 640)
    await frames(page, 2)
    await page.screenshot({ path: `${shotsDir}/e2e-05c-group-session-map-narrow.png` })
    await cdp.send('Emulation.clearDeviceMetricsOverride')

    // Switch back to Overview and confirm group overview & limits container remain intact
    await details.getByRole('tab', { name: 'Overview', exact: true }).click()
    await expect(details.locator('.group-details-flow')).toBeVisible()
  } finally {
    await cdp.send('Emulation.clearDeviceMetricsOverride').catch(() => undefined)
    await page.emulateMedia({ colorScheme: null }).catch(() => undefined)
    await page.keyboard.press('Escape').catch(() => undefined)
    await restore()
    if (made[0]) await api(page, 'stopWork', { botId: made[0] }).catch(() => undefined)
    for (const botId of made.reverse()) await api(page, 'deleteBot', { botId }).catch(() => undefined)
    await browser.close()
  }
})

test('Image click opens in-app PreviewPanel without annotation mis-trigger and closing restores chat scroll position', async () => {
  test.setTimeout(120_000)
  const shotsDir = resolveShotsDir()
  const { browser, page } = await attach()
  const cdp = await page.context().newCDPSession(page)
  const restore = await withPrefs(page, {
    listHidden: false,
    detailsPanelWidth: 520,
    panelLayout: [{ tabs: ['details'], shown: 'details' }],
  })
  let botId: string | undefined

  try {
    await setViewport(cdp, 1280, 720)
    const bot = await echoBot(page, `ImgPreview ${Date.now()}`)
    botId = bot.id
    await page.locator('.roster-row', { hasText: 'ImgPreview' }).click()

    // Send a PNG image early in a long chat, then fill chat with 14 more messages so it scrolls far past the image.
    await dropComposerFile(page, 'photo.png', 'image/png', buildSolidPng())
    const composer = page.locator('.composer:not(.thread-chat .composer) .composer-input')
    await composer.fill('Here is photo.png for review')
    await composer.press('Enter')
    const imgBtn = page.locator('.attachment-image-button[aria-label="photo.png"]')
    await expect(imgBtn).toBeVisible({ timeout: 15_000 })

    for (let i = 1; i <= 14; i += 1) {
      await api(page, 'send', { botId, text: `Scrollable message paragraph #${i} with enough detail to wrap onto multiple lines.` })
    }
    await expect(page.locator('.message.agent').last()).toBeVisible({ timeout: 25_000 })

    // Scroll back up to find photo.png around the upper/middle part of history.
    const scroller = page.locator('.transcript')
    const targetTop = await scroller.evaluate(async (el) => {
      const btn = document.querySelector('.attachment-image-button[aria-label="photo.png"]') as HTMLElement | null
      if (!btn) throw new Error('photo button missing')
      btn.scrollIntoView({ block: 'center' })
      return el.scrollTop
    })
    await frames(page, 3)
    const beforeOpenTop = await scroller.evaluate((el) => el.scrollTop)
    expect(beforeOpenTop).toBeLessThan(await scroller.evaluate((el) => el.scrollHeight - el.clientHeight - 40))

    // Click image thumbnail -> must open directly inside in-app PreviewPanel, NOT AttachmentViewer dialog, with zero annotation popup.
    await imgBtn.click()
    const panel = sidePanel(page)
    await expect(panel.locator('.preview-panel')).toBeVisible({ timeout: 15_000 })
    await expect.poll(async () => panel.evaluate((el) => {
      const style = getComputedStyle(el)
      const rect = el.getBoundingClientRect()
      const parentRect = el.parentElement?.getBoundingClientRect()
      const maxRight = parentRect ? parentRect.right : window.innerWidth
      const sliding = el.getAnimations().some((a) => a.playState !== 'finished')
      return {
        right: style.right,
        inViewport: rect.left >= 0 && rect.right <= maxRight + 1 && Math.abs(rect.right - maxRight) <= 1,
        sliding,
      }
    }), { timeout: 10_000 }).toEqual({ right: '0px', inViewport: true, sliding: false })
    await frames(page, 2)
    const previewImg = panel.locator('.preview-image-stage img')
    await expect(previewImg).toBeVisible({ timeout: 15_000 })
    expect(await previewImg.getAttribute('src')).toMatch(/^data:image\/png;base64,/)
    await expect(page.locator('.sheet .attachment-viewer')).toHaveCount(0)
    await expect(panel.locator('.preview-comment-editor')).toHaveCount(0)
    await expect(page.locator('.preview-selection-popover')).toHaveCount(0)

    // Clicking blank area in image preview must NOT pop up any annotation dialog.
    const stageBox = (await panel.locator('.preview-image-stage').boundingBox())!
    await page.mouse.click(stageBox.x + stageBox.width / 2, stageBox.y + stageBox.height / 2)
    await frames(page, 2)
    await expect(panel.locator('.preview-comment-editor')).toHaveCount(0)
    await page.screenshot({ path: `${shotsDir}/e2e-06-image-in-app-preview.png` })

    // Close preview panel / return to chat -> exact reading scroll position is restored (not reset to 0 or bottom).
    await page.getByRole('button', { name: 'Conversation details' }).click()
    await expect(panel).toHaveCount(0)
    await frames(page, 4)
    const afterCloseTop = await scroller.evaluate((el) => el.scrollTop)
    expect(Math.abs(afterCloseTop - beforeOpenTop)).toBeLessThanOrEqual(40)
    expect(Math.abs(afterCloseTop - targetTop)).toBeLessThanOrEqual(60)
  } finally {
    await cdp.send('Emulation.clearDeviceMetricsOverride').catch(() => undefined)
    await restore()
    if (botId) await api(page, 'deleteBot', { botId }).catch(() => undefined)
    await browser.close()
  }
})

test('Selection-only compact annotation popover: plain clicks do not trigger, selection shows clamped/flipped bar, clear & tab switch dismiss', async () => {
  test.setTimeout(120_000)
  const shotsDir = resolveShotsDir()
  const { browser, page } = await attach()
  const cdp = await page.context().newCDPSession(page)
  const restore = await withPrefs(page, {
    listHidden: false,
    detailsPanelWidth: 420,
    panelLayout: [{ tabs: ['details'], shown: 'details' }],
  })
  let botId: string | undefined

  try {
    await setViewport(cdp, 1180, 740)
    const bot = await echoBot(page, `AnnotGuard ${Date.now()}`)
    botId = bot.id
    const lines = Array.from({ length: 24 }, (_, idx) => `Clause line ${idx + 1}: delivery milestone terms and solar tariff rate verification.`)
    writeFileSync(join(bot.cwd, 'notes.md'), lines.join('\n'))
    writeFileSync(join(bot.cwd, 'other.md'), 'Another document for tab switch check.')

    await page.locator('.roster-row', { hasText: 'AnnotGuard' }).click()
    const panel = await openDetails(page, 'Preview')
    const preview = panel.locator('.preview-panel')
    await preview.locator('.preview-picker-toggle').click()
    await preview.locator('.preview-file-choice', { hasText: 'notes.md' }).click()
    await expect(preview.locator('.preview-document')).toBeVisible({ timeout: 10_000 })

    // 1. Plain clicks on lines and whitespace must NEVER trigger annotation popover or comment editor.
    await preview.locator('[data-preview-line="2"]').click()
    await preview.locator('[data-preview-line="5"]').click()
    await frames(page, 2)
    await expect(preview.locator('.preview-comment-editor')).toHaveCount(0)
    await expect(page.locator('.preview-selection-popover')).toHaveCount(0)

    // 2. Real non-empty text selection displays compact contextual popover without overflowing narrow panel.
    const line3 = preview.locator('[data-preview-line="3"] .preview-line-text')
    const lineBox = (await line3.boundingBox())!
    const lineMidY = lineBox.y + Math.min(11, lineBox.height / 2)
    await page.mouse.move(lineBox.x + 8, lineMidY)
    await page.mouse.down()
    await page.mouse.move(lineBox.x + Math.min(200, lineBox.width - 8), lineMidY, { steps: 10 })
    await page.mouse.up()

    const selPopover = page.locator('.preview-selection-popover')
    await expect(selPopover).toBeVisible()
    const popBox = (await selPopover.boundingBox())!
    const panelBox = (await preview.boundingBox())!
    expect(popBox.x).toBeGreaterThanOrEqual(panelBox.x)
    expect(popBox.x + popBox.width).toBeLessThanOrEqual(panelBox.x + panelBox.width + 2)

    // Open compact annotation composer -> compact height & zero overflow inside 420px narrow panel.
    await selPopover.getByRole('button', { name: 'Annotation', exact: true }).click()
    const editor = preview.locator('.preview-comment-editor')
    await expect(editor).toBeVisible()
    await expect(editor.locator('.preview-popover-head')).toContainText('Line 3')
    const editorBox = (await editor.boundingBox())!
    expect(editorBox.width).toBeLessThanOrEqual(260)
    expect(editorBox.height).toBeLessThanOrEqual(165)
    expect(editorBox.x).toBeGreaterThanOrEqual(panelBox.x)
    expect(editorBox.x + editorBox.width).toBeLessThanOrEqual(panelBox.x + panelBox.width + 1)
    await page.screenshot({ path: `${shotsDir}/e2e-07-compact-annotation-light.png` })

    // Close and re-select -> clearing selection by clicking empty area immediately dismisses popover.
    await page.keyboard.press('Escape')
    await expect(editor).toHaveCount(0)
    await page.mouse.move(lineBox.x + 8, lineMidY)
    await page.mouse.down()
    await page.mouse.move(lineBox.x + 140, lineMidY, { steps: 8 })
    await page.mouse.up()
    await expect(selPopover).toBeVisible()
    await page.mouse.click(lineBox.x + 4, lineBox.y + lineBox.height + 6)
    await expect(selPopover).toHaveCount(0)

    // 3. Test bottom-edge flip on narrow viewport when opening compact composer near bottom line.
    await setViewport(cdp, 900, 560)
    const bottomLine = preview.locator('[data-preview-line="22"] .preview-line-text')
    await bottomLine.scrollIntoViewIfNeeded()
    const bottomBox = (await bottomLine.boundingBox())!
    const bottomMidY = bottomBox.y + Math.min(11, bottomBox.height / 2)
    await page.mouse.move(bottomBox.x + 8, bottomMidY)
    await page.mouse.down()
    await page.mouse.move(bottomBox.x + 150, bottomMidY, { steps: 8 })
    await page.mouse.up()
    await expect(selPopover).toBeVisible()
    await selPopover.getByRole('button', { name: 'Annotation', exact: true }).click()
    await expect(editor).toBeVisible()
    await expect(editor.locator('.preview-popover-head')).toContainText('Line 22')
    const flippedBox = (await editor.boundingBox())!
    const winPanelBox = (await preview.boundingBox())!
    expect(flippedBox.y + flippedBox.height).toBeLessThanOrEqual(winPanelBox.y + winPanelBox.height + 2)
    expect(await editor.getAttribute('data-placement')).toBe('above')
    await page.screenshot({ path: `${shotsDir}/e2e-08-annotation-narrow-flip.png` })

    // Switching document mode (Edit) or tab clears any lingering editor/selection state cleanly.
    await preview.getByRole('tab', { name: 'Edit', exact: true }).click()
    await expect(editor).toHaveCount(0)
    await expect(selPopover).toHaveCount(0)
  } finally {
    await cdp.send('Emulation.clearDeviceMetricsOverride').catch(() => undefined)
    await restore()
    if (botId) await api(page, 'deleteBot', { botId }).catch(() => undefined)
    await browser.close()
  }
})

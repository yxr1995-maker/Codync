import { test, expect, type Locator, type Page } from '@playwright/test'
import { mkdirSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { fixtureCommand } from './fixture-command.ts'
import { api, attach, frames, openPage, setViewport, shoot, withPrefs } from './sandbox.ts'

const echoAgent = join(resolve(__dirname, '../../..'), 'host/tests/fixtures/mode_agent.py')

async function shootBothThemes(page: Page, target: Locator, baseName: string, outDir?: string) {
  for (const scheme of ['light', 'dark'] as const) {
    await page.emulateMedia({ colorScheme: scheme })
    await frames(page, 2)
    const dest = outDir ? join(outDir, `${baseName}-${scheme}.png`) : test.info().outputPath(`${baseName}-${scheme}.png`)
    await shoot(target, dest)
  }
  await page.emulateMedia({ colorScheme: null })
}

test('approval card appears in chat, clears workflows rail dot bidirectionally, and hands off terminal outcome back to chat', async ({}, testInfo) => {
  test.setTimeout(90_000)
  const { browser, page } = await attach()
  const cdp = await page.context().newCDPSession(page)
  const shotDir = process.env.WORKFLOW_CHAT_SHOTS
  if (shotDir) mkdirSync(shotDir, { recursive: true })
  const stamp = Date.now()
  let botId: string | undefined
  let workflowId: string | undefined
  const restorePrefs = await withPrefs(page, { appLanguage: 'en', listHidden: false })
  try {
    await setViewport(cdp, 1100, 760)
    await expect(page.locator('.nav-rail [data-page="bots"]')).toHaveAttribute('title', 'Bots', { timeout: 10_000 })
    const botName = `Chat Approval E2E ${stamp}`
    const { bot } = await api<{ bot: { id: string } }>(page, 'createBot', {
      name: botName, backend: 'custom', command: fixtureCommand(echoAgent), connectors: [], skills: [], notify: false,
    })
    botId = bot.id

    const title = `Deploy Release Pipeline Check Long Title ${stamp} Truncation`
    const longQuestion = `Approve production deploy for release pipeline? ${'Confirm build, migrations, and rollback readiness before continuing. '.repeat(3)}`
    const { workflow } = await api<{ workflow: { id: string } }>(page, 'createWorkflow', { title })
    workflowId = workflow.id
    const graph = {
      nodes: [
        { id: 't', kind: 'trigger', at: { x: 40, y: 80 }, fields: { trigger: 'manual' } },
        { id: 'a1', kind: 'agent', at: { x: 300, y: 80 }, fields: { botId, task: 'Prepare release', label: 'Builder' } },
        { id: 'ap', kind: 'approval', at: { x: 580, y: 80 }, fields: { question: longQuestion } },
        { id: 'a2', kind: 'agent', at: { x: 840, y: 80 }, fields: { botId, task: 'Finish rollout' } },
      ],
      edges: [
        { id: 't>a1:text', from: 't', to: 'a1', type: 'text' },
        { id: 'a1>ap:text', from: 'a1', to: 'ap', type: 'text' },
        { id: 'ap>a2:text', from: 'ap', to: 'a2', type: 'text' },
      ],
    }
    await api(page, 'saveWorkflowGraph', { id: workflowId, baseRevision: 1, graph })

    // Open the bot chat before starting the workflow (never toggle the active Bots nav button).
    await openPage(page, 'Bots')
    await page.locator('.roster-row', { hasText: botName }).first().click({ timeout: 10_000 })

    const { run } = await api<{ run: { id: string } }>(page, 'startWorkflowRun', {
      id: workflowId,
      requestId: `chat-approval-${stamp}`,
      initiatorBotId: botId,
      input: 'Release v2.64',
    })

    // NavRail shows the needsYou dot on Workflows, and pending card renders PermissionCard-style options.
    const wfDot = page.locator('.nav-rail [data-page="workflows"] .nav-rail-dot')
    await expect(wfDot).toBeVisible({ timeout: 20_000 })
    const approvalCard = page.locator('.workflow-approval-card[data-status="pending"]')
    await expect(approvalCard).toContainText('Approve production deploy', { timeout: 20_000 })

    // Verify Details toggle reveals full clamped question text.
    const detailsBtn = approvalCard.locator('button.approval-card-details', { hasText: 'Details' })
    await expect(detailsBtn).toHaveAttribute('aria-expanded', 'false')
    await detailsBtn.click()
    await expect(detailsBtn).toHaveAttribute('aria-expanded', 'true')
    await detailsBtn.click()
    await expect(detailsBtn).toHaveAttribute('aria-expanded', 'false')

    // Verify numbered decision-option rows (no filled Button) and hover fill.
    const optionRows = approvalCard.locator('button.decision-option.approval-answer')
    await expect(optionRows).toHaveCount(2)
    await expect(optionRows.nth(0)).toContainText('Approve')
    await expect(optionRows.nth(1)).toContainText('Reject')
    await optionRows.nth(0).hover()
    await expect.poll(() => optionRows.nth(0).evaluate((el) => getComputedStyle(el).backgroundColor)).not.toBe('rgba(0, 0, 0, 0)')

    // Screenshot pending card in both light and dark themes.
    await shootBothThemes(page, approvalCard, 'workflow-approval-pending', shotDir ?? undefined)
    if (!shotDir) expect(testInfo.outputPath('workflow-approval-pending-light.png')).toBeTruthy()

    // Observe synchronous in-flight spinner + dimmed sibling + disabled controls during Approve click.
    await page.evaluate(() => {
      const card = document.querySelector('.workflow-approval-card[data-status="pending"]')
      if (!card) throw new Error('missing pending approval card')
      const win = window as unknown as { __wfApprovalFlight?: { spinner: boolean; dimmed: boolean; disabled: boolean } }
      win.__wfApprovalFlight = { spinner: false, dimmed: false, disabled: false }
      const captureFlight = () => {
        const rows = Array.from(card.querySelectorAll<HTMLButtonElement>('button.decision-option.approval-answer'))
        if (rows.length === 2) {
          if (rows[0]?.querySelector('.spinner')) win.__wfApprovalFlight!.spinner = true
          if (rows[1]?.classList.contains('dimmed')) win.__wfApprovalFlight!.dimmed = true
          if (rows.every((row) => row.disabled)) win.__wfApprovalFlight!.disabled = true
        }
      }
      const observer = new MutationObserver(captureFlight)
      observer.observe(card, { childList: true, subtree: true, attributes: true, attributeFilter: ['class', 'disabled'] })
      captureFlight()
      ;(window as unknown as { __wfApprovalObserver?: MutationObserver }).__wfApprovalObserver = observer
    })

    await optionRows.nth(0).click()

    // Settled approval collapses into a single gray request-line that expands with Reveal.
    const settledLine = page.locator('button.request-line.workflow-approval-card[data-status="approved"]')
    await expect(settledLine).toBeVisible({ timeout: 20_000 })
    const flight = await page.evaluate(() => {
      const win = window as unknown as { __wfApprovalFlight?: { spinner: boolean; dimmed: boolean; disabled: boolean }; __wfApprovalObserver?: MutationObserver }
      win.__wfApprovalObserver?.disconnect()
      return win.__wfApprovalFlight
    })
    expect(flight).toEqual({ spinner: true, dimmed: true, disabled: true })

    await expect(settledLine).toContainText('Approved')
    await expect(settledLine).toHaveAttribute('aria-expanded', 'false')
    await settledLine.click()
    await expect(settledLine).toHaveAttribute('aria-expanded', 'true')
    await expect(page.locator('.request-detail')).toContainText('Approve production deploy')
    await expect(wfDot).toHaveCount(0, { timeout: 20_000 })

    // Terminal handoff card shows Done + Run 1 + duration, no green chrome, and header Open workflow.
    const handoffCard = page.locator(`.workflow-handoff-card[data-run-id="${run.id}"][data-status="done"]`)
    await expect(handoffCard).toBeVisible({ timeout: 20_000 })
    await expect(handoffCard).toContainText('Done')
    await expect(handoffCard).toContainText('Run 1')
    await expect(handoffCard).toContainText(/\b\d+[smh]/)
    await expect(handoffCard).toContainText('Finish rollout')

    const noGreenChrome = await page.evaluate((runId) => {
      const probe = document.createElement('span')
      probe.style.color = 'var(--added)'
      document.body.appendChild(probe)
      const addedColor = getComputedStyle(probe).color
      probe.remove()
      const card = document.querySelector(`.workflow-handoff-card[data-run-id="${runId}"]`)
      const line = document.querySelector('button.request-line.workflow-approval-card[data-status="approved"]')
      const nodes = [...(card ? card.querySelectorAll('*') : []), ...(line ? line.querySelectorAll('*') : [])]
      return nodes.every((node) => {
        const s = getComputedStyle(node)
        return s.color !== addedColor && s.backgroundColor !== addedColor
      })
    }, run.id)
    expect(noGreenChrome).toBe(true)

    await shootBothThemes(page, handoffCard, 'workflow-handoff-done', shotDir ?? undefined)
    await shootBothThemes(page, settledLine.locator('..'), 'workflow-approval-settled', shotDir ?? undefined)

    // Verify 390px narrow layout truncates header title cleanly on one line without wrapping.
    await setViewport(cdp, 390, 800)
    await frames(page, 2)
    const headerCheck = await handoffCard.locator('.workflow-card-header').evaluate((header) => {
      const titleEl = header.querySelector('.truncate')
      const openBtn = header.querySelector('button.approval-card-details')
      if (!titleEl || !openBtn) return null
      const titleBox = titleEl.getBoundingClientRect()
      const openBox = openBtn.getBoundingClientRect()
      return {
        truncated: titleEl.scrollWidth > titleEl.clientWidth,
        titleSingleLine: titleBox.height <= 22,
        openSingleLine: openBox.height <= 26,
        sameRow: Math.abs(titleBox.top - openBox.top) < 10,
      }
    })
    expect(headerCheck).toEqual({ truncated: true, titleSingleLine: true, openSingleLine: true, sameRow: true })
    await shootBothThemes(page, handoffCard, 'workflow-handoff-narrow-390', shotDir ?? undefined)
    await setViewport(cdp, 1100, 760)
    await cdp.send('Emulation.clearDeviceMetricsOverride')

    // Clicking Open workflow in handoff header jumps to the workflow run outcome in HUD.
    await handoffCard.locator('button.approval-card-details', { hasText: 'Open workflow' }).click()
    await expect(page.locator(`.workflow-run-outcome[data-run-status="done"]`)).toBeVisible({ timeout: 20_000 })
  } finally {
    await page.emulateMedia({ colorScheme: null }).catch(() => {})
    await cdp.send('Emulation.clearDeviceMetricsOverride').catch(() => {})
    if (workflowId) await api(page, 'deleteWorkflow', { id: workflowId }).catch(() => {})
    if (botId) await api(page, 'deleteBot', { botId }).catch(() => {})
    await restorePrefs()
    await browser.close()
  }
})

test('reject settles approval as Stopped and failed handoff uses danger only on error text', async () => {
  test.setTimeout(90_000)
  const { browser, page } = await attach()
  const cdp = await page.context().newCDPSession(page)
  const shotDir = process.env.WORKFLOW_CHAT_SHOTS
  if (shotDir) mkdirSync(shotDir, { recursive: true })
  const stamp = Date.now()
  let echoBotId: string | undefined
  let failBotId: string | undefined
  let rejectWfId: string | undefined
  let failWfId: string | undefined
  const restorePrefs = await withPrefs(page, { appLanguage: 'en', listHidden: false })
  try {
    await setViewport(cdp, 1100, 760)
    await expect(page.locator('.nav-rail [data-page="bots"]')).toHaveAttribute('title', 'Bots', { timeout: 10_000 })

    const echoName = `Reject E2E ${stamp}`
    echoBotId = (await api<{ bot: { id: string } }>(page, 'createBot', {
      name: echoName, backend: 'custom', command: fixtureCommand(echoAgent), connectors: [], skills: [], notify: false,
    })).bot.id
    rejectWfId = (await api<{ workflow: { id: string } }>(page, 'createWorkflow', { title: `Reject Run ${stamp}` })).workflow.id
    await api(page, 'saveWorkflowGraph', {
      id: rejectWfId,
      baseRevision: 1,
      graph: {
        nodes: [
          { id: 't', kind: 'trigger', at: { x: 40, y: 80 }, fields: { trigger: 'manual' } },
          { id: 'ap', kind: 'approval', at: { x: 300, y: 80 }, fields: { question: 'Proceed with deploy?' } },
        ],
        edges: [{ id: 't>ap:text', from: 't', to: 'ap', type: 'text' }],
      },
    })

    await openPage(page, 'Bots')
    await page.locator('.roster-row', { hasText: echoName }).first().click({ timeout: 10_000 })
    const { run: rejectRun } = await api<{ run: { id: string } }>(page, 'startWorkflowRun', {
      id: rejectWfId,
      requestId: `reject-${stamp}`,
      initiatorBotId: echoBotId,
    })
    const pendingReject = page.locator('.workflow-approval-card[data-status="pending"]')
    await expect(pendingReject).toBeVisible({ timeout: 20_000 })
    await pendingReject.locator('button.decision-option.approval-answer', { hasText: 'Reject' }).click()
    await expect(page.locator('button.request-line.workflow-approval-card[data-status="stopped"]')).toContainText('Stopped', { timeout: 20_000 })
    await expect(page.locator(`.workflow-handoff-card[data-run-id="${rejectRun.id}"][data-status="stopped"]`)).toBeVisible({ timeout: 20_000 })

    // Failed run handoff: icon remains secondary while status, failed step title, and error text use danger.
    const failName = `Fail E2E ${stamp}`
    failBotId = (await api<{ bot: { id: string } }>(page, 'createBot', {
      name: failName, backend: 'custom', command: '/usr/bin/false', connectors: [], skills: [], notify: false,
    })).bot.id
    failWfId = (await api<{ workflow: { id: string } }>(page, 'createWorkflow', { title: `Failed Build ${stamp}` })).workflow.id
    await api(page, 'saveWorkflowGraph', {
      id: failWfId,
      baseRevision: 1,
      graph: {
        nodes: [
          { id: 't', kind: 'trigger', at: { x: 40, y: 80 }, fields: { trigger: 'manual' } },
          { id: 'a1', kind: 'agent', at: { x: 300, y: 80 }, fields: { botId: failBotId, task: 'Run build', label: 'Verify Build' } },
        ],
        edges: [{ id: 't>a1:text', from: 't', to: 'a1', type: 'text' }],
      },
    })

    await page.locator('.roster-row', { hasText: failName }).first().click({ timeout: 10_000 })
    const { run: failRun } = await api<{ run: { id: string } }>(page, 'startWorkflowRun', {
      id: failWfId,
      requestId: `fail-${stamp}`,
      initiatorBotId: failBotId,
    })
    const failedCard = page.locator(`.workflow-handoff-card[data-run-id="${failRun.id}"][data-status="failed"]`)
    await expect(failedCard).toBeVisible({ timeout: 20_000 })
    await expect(failedCard).toContainText('Failed')
    await expect(failedCard).toContainText('Run 1')
    await expect(failedCard).toContainText('Verify Build')

    const colorsOk = await failedCard.evaluate((card) => {
      const resolveVar = (name: string) => {
        const probe = document.createElement('span')
        probe.style.color = `var(${name})`
        document.body.appendChild(probe)
        const val = getComputedStyle(probe).color
        probe.remove()
        return val
      }
      const secondary = resolveVar('--secondary')
      const danger = resolveVar('--danger')
      const iconEl = card.querySelector('.workflow-card-header [data-symbol], .workflow-card-header svg')
      const metaTexts = Array.from(card.querySelectorAll('.approval-card-meta > *'))
      const statusColor = metaTexts[0] ? getComputedStyle(metaTexts[0]).color : null
      const stepColor = metaTexts.at(-1) ? getComputedStyle(metaTexts.at(-1)!).color : null
      const iconStyle = iconEl ? getComputedStyle(iconEl) : null
      const iconPaint = iconStyle?.getPropertyValue('mask-image') !== 'none' || iconStyle?.getPropertyValue('-webkit-mask-image') !== 'none'
        ? iconStyle?.backgroundColor
        : iconStyle?.color
      const bodyEl = card.querySelector('.workflow-handoff-body-wrap .workflow-card-context')
      return {
        iconIsSecondary: iconPaint === secondary,
        statusIsDanger: statusColor === danger,
        stepIsDanger: stepColor === danger,
        bodyIsDanger: bodyEl ? getComputedStyle(bodyEl).color === danger : false,
      }
    })
    expect(colorsOk).toEqual({ iconIsSecondary: true, statusIsDanger: true, stepIsDanger: true, bodyIsDanger: true })
    await shootBothThemes(page, failedCard, 'workflow-handoff-failed', shotDir ?? undefined)
  } finally {
    await page.emulateMedia({ colorScheme: null }).catch(() => {})
    await cdp.send('Emulation.clearDeviceMetricsOverride').catch(() => {})
    if (rejectWfId) await api(page, 'deleteWorkflow', { id: rejectWfId }).catch(() => {})
    if (failWfId) await api(page, 'deleteWorkflow', { id: failWfId }).catch(() => {})
    if (echoBotId) await api(page, 'deleteBot', { botId: echoBotId }).catch(() => {})
    if (failBotId) await api(page, 'deleteBot', { botId: failBotId }).catch(() => {})
    await restorePrefs()
    await browser.close()
  }
})

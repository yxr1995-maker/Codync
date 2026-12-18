import { test, expect } from '@playwright/test'
import { join, resolve } from 'node:path'
import { fixtureCommand } from './fixture-command.ts'
import { api, attach } from './sandbox.ts'

const echoAgent = join(resolve(__dirname, '../../..'), 'host/tests/fixtures/mode_agent.py')

test('approval card appears in chat, clears workflows rail dot bidirectionally, and hands off terminal outcome back to chat', async () => {
  const { browser, page } = await attach()
  const stamp = Date.now()
  let botId: string | undefined
  let workflowId: string | undefined
  try {
    const botName = `Chat Approval E2E ${stamp}`
    const { bot } = await api<{ bot: { id: string } }>(page, 'createBot', {
      name: botName, backend: 'custom', command: fixtureCommand(echoAgent), connectors: [], skills: [], notify: false,
    })
    botId = bot.id

    const title = `Deploy Workflow ${stamp}`
    const { workflow } = await api<{ workflow: { id: string } }>(page, 'createWorkflow', { title })
    workflowId = workflow.id
    const graph = {
      nodes: [
        { id: 't', kind: 'trigger', at: { x: 40, y: 80 }, fields: { trigger: 'manual' } },
        { id: 'a1', kind: 'agent', at: { x: 300, y: 80 }, fields: { botId, task: 'Prepare release', label: 'Builder' } },
        { id: 'ap', kind: 'approval', at: { x: 580, y: 80 }, fields: { question: 'Approve production deploy?' } },
        { id: 'a2', kind: 'agent', at: { x: 840, y: 80 }, fields: { botId, task: 'Finish rollout' } },
      ],
      edges: [
        { id: 't>a1:text', from: 't', to: 'a1', type: 'text' },
        { id: 'a1>ap:text', from: 'a1', to: 'ap', type: 'text' },
        { id: 'ap>a2:text', from: 'ap', to: 'a2', type: 'text' },
      ],
    }
    await api(page, 'saveWorkflowGraph', { id: workflowId, baseRevision: 1, graph })

    // Open the bot chat before starting the workflow.
    await page.locator('.nav-rail [data-page="bots"]').click()
    await page.locator('aside.sidebar button.roster-row', { hasText: botName }).click()

    const { run } = await api<{ run: { id: string } }>(page, 'startWorkflowRun', {
      id: workflowId,
      requestId: `chat-approval-${stamp}`,
      initiatorBotId: botId,
      input: 'Release v2.64',
    })

    // NavRail shows the needsYou dot on Workflows, and the interactive approval card renders directly in chat.
    const wfDot = page.locator('.nav-rail [data-page="workflows"] .nav-rail-dot')
    await expect(wfDot).toBeVisible({ timeout: 20_000 })
    const approvalCard = page.locator('.workflow-approval-card[data-status="pending"]')
    await expect(approvalCard).toContainText('Approve production deploy?', { timeout: 20_000 })
    await approvalCard.getByRole('button', { name: 'Approve', exact: true }).click()

    // Card settles inline, rail dot clears, and terminal handoff card arrives in chat with run output.
    await expect(page.locator('.workflow-approval-card[data-status="approved"]')).toBeVisible({ timeout: 20_000 })
    await expect(wfDot).toHaveCount(0, { timeout: 20_000 })
    const handoffCard = page.locator(`.workflow-handoff-card[data-run-id="${run.id}"][data-status="done"]`)
    await expect(handoffCard).toBeVisible({ timeout: 20_000 })
    await expect(handoffCard).toContainText('Finish rollout')

    // Clicking Open workflow jumps to the workflow run outcome in HUD.
    await handoffCard.getByRole('button', { name: 'Open workflow', exact: true }).click()
    await expect(page.locator(`.workflow-run-outcome[data-run-status="done"]`)).toBeVisible({ timeout: 20_000 })
  } finally {
    if (workflowId) await api(page, 'deleteWorkflow', { id: workflowId }).catch(() => {})
    if (botId) await api(page, 'deleteBot', { botId }).catch(() => {})
    await browser.close()
  }
})

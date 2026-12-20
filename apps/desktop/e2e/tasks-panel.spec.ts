import { test, expect } from '@playwright/test'
import { api, attach, frames, hostStore, setViewport, shoot, useEnglish } from './sandbox.ts'

type Run = { id: string; status: string; taskId: string | null }

useEnglish()

test('global Tasks shows a linked workflow run and live events mark it awaiting review', async ({}, testInfo) => {
  test.setTimeout(90_000)
  const { browser, page } = await attach()
  const cdp = await page.context().newCDPSession(page)
  await setViewport(cdp, 1100, 760)
  const stamp = Date.now()
  const taskId = `task-link-${stamp}`
  let workflowId: string | undefined
  try {
    const title = `Tasks run e2e ${stamp}`
    const { workflow } = await api<{ workflow: { id: string } }>(page, 'createWorkflow', { title })
    workflowId = workflow.id
    const graph = {
      nodes: [
        { id: 't', kind: 'trigger', at: { x: 40, y: 40 }, fields: { trigger: 'manual' } },
        { id: 'p', kind: 'approval', at: { x: 400, y: 40 }, fields: { question: 'Ship it?' } },
      ],
      edges: [{ id: 't>p:text', from: 't', to: 'p', type: 'text' }],
    }
    await api(page, 'saveWorkflowGraph', { id: workflow.id, baseRevision: 1, graph })

    await page.locator('.nav-rail [data-page="threads"]').click()
    await expect(page.locator('[data-testid="global-tasks"]')).toBeVisible()
    const started = await api<{ run: Run }>(page, 'startWorkflowRun', {
      id: workflow.id, requestId: `e2e-${stamp}`, taskId,
    })
    expect(started.run.taskId).toBe(taskId)

    const row = page.locator(`[data-task-id="${taskId}"]`)
    await expect(row).toBeVisible({ timeout: 20_000 })
    await expect(row).toContainText(title)
    await expect(row).toContainText('Needs you')
    await expect.poll(async () => row.getAttribute('data-task-status'), { timeout: 20_000 }).toBe('approval')

    // The host's own run state is the trusted mapping; the UI must hear the live event without a manual refresh.
    const { run } = await api<{ run: Run & { steps: { id: string; nodeId: string; status: string }[] } }>(page, 'workflowRun', { runId: started.run.id })
    expect(run.taskId).toBe(taskId)
    const approval = run.steps.find((s) => s.nodeId === 'p')!
    await api(page, 'decideWorkflowStep', { stepId: approval.id, approved: false })
    await expect.poll(async () => row.getAttribute('data-task-status'), { timeout: 20_000 }).toBe('stopped')

    const screenshot = testInfo.outputPath('tasks-linked-run.png')
    await frames(page, 2)
    await shoot(page.locator('[data-testid="global-tasks"]'), screenshot)
    expect(hostStore((db) => (db.prepare('SELECT COUNT(*) AS n FROM workflow_runs WHERE task_id = ?').get(taskId) as { n: number }).n)).toBe(1)
  } finally {
    await cdp.send('Emulation.clearDeviceMetricsOverride').catch(() => {})
    if (workflowId) await api(page, 'deleteWorkflow', { id: workflowId }).catch(() => {})
    await browser.close()
  }
})

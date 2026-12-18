import { test, expect, type Page } from '@playwright/test'
import { mkdirSync } from 'node:fs'
import { join } from 'node:path'
import { api, attach, openDetails, openPage, shoot, useEnglish, workBot } from './sandbox.ts'

useEnglish()

const HOLD = 'HOLD:e2e'

interface BotState {
  status: string
  maxThreads: number | null
  work: { id: string; title: string; status: string }[]
}

interface GroupMetaResponse {
  meta: {
    revision: number
    replyPolicy: string
    adminId: string
    maxConcurrency?: number | null
    hostMaxConcurrency?: number | null
    effectiveConcurrency?: number | null
  }
}

const botState = async (page: Page, botId: string) =>
  (await api<{ bot: BotState }>(page, 'updateBot', { id: botId })).bot

async function addWork(page: Page, botId: string, title: string, brief: string) {
  await api(page, 'send', { botId, text: `ADD ${title}|${brief}` })
  await expect.poll(async () => {
    const bot = await botState(page, botId)
    return bot.status === 'idle' && bot.work.some((t) => t.title === title)
  }, { timeout: 25_000 }).toBe(true)
}

async function maybeShoot(target: Parameters<typeof shoot>[0], filename: string, testFallbackPath: string) {
  const shotDir = process.env.SHOT_DIR
  if (shotDir) {
    mkdirSync(shotDir, { recursive: true })
    await shoot(target, join(shotDir, filename))
  } else {
    await shoot(target, testFallbackPath)
  }
}

test('New bot sheet omits Threads at once, and Bot Settings restores Unlimited vs Specific number (1..16) with persistence', async () => {
  const { browser, page } = await attach()
  const name = `Manual threads e2e ${Date.now()}`
  let botId: string | undefined
  try {
    await openPage(page, 'Bots')
    await page.getByRole('button', { name: 'New', exact: true }).filter({ visible: true }).click()
    await page.getByRole('menuitem', { name: 'New bot' }).click()
    const sheet = page.locator('.create-sheet')
    await expect(sheet).toBeVisible()
    await expect(sheet.getByText('Threads at once')).toHaveCount(0)
    await sheet.getByLabel('Name').fill(name)
    await sheet.getByRole('button', { name: 'Create', exact: true }).click()
    await expect(sheet).toHaveCount(0)

    const botRow = page.locator('.roster-row', { hasText: name })
    await expect(botRow).toBeVisible()
    botId = (await botRow.getAttribute('data-roster-row'))?.split('/')[1]
    expect(botId).toBeTruthy()
    await botRow.click()
    await expect(page.locator('.title-pill')).toContainText(name)

    const details = await openDetails(page, 'Settings')
    const limits = details.locator('.card-section', { has: page.locator('h3', { hasText: /^Limits$/ }) })
    await expect(limits).toBeVisible()
    await expect(limits.getByText('Threads at once')).toHaveCount(1)
    await expect(limits.getByRole('tab', { name: 'Unlimited' })).toHaveAttribute('aria-selected', 'true')
    await expect(limits.getByRole('textbox', { name: 'At most' })).toHaveCount(0)
    await expect.poll(async () => (await botState(page, botId!)).maxThreads).toBe(null)

    await limits.getByRole('tab', { name: 'Specific number' }).click()
    const threadsInput = limits.getByRole('textbox', { name: 'At most' })
    await expect(threadsInput).toBeVisible()
    await expect(threadsInput).toHaveValue('3')
    await expect.poll(async () => (await botState(page, botId!)).maxThreads).toBe(3)

    await threadsInput.fill('16')
    await threadsInput.press('Enter')
    await expect.poll(async () => (await botState(page, botId!)).maxThreads).toBe(16)
    await maybeShoot(limits, 'bot-threads-at-once.png', test.info().outputPath('bot-threads-at-once.png'))

    // Zero is rejected and restores the last accepted number.
    await threadsInput.fill('0')
    await threadsInput.press('Enter')
    await expect(threadsInput).toHaveValue('16')
    await expect.poll(async () => (await botState(page, botId!)).maxThreads).toBe(16)

    // Switching back to Unlimited clears the ceiling and persists across view toggles.
    await limits.getByRole('tab', { name: 'Unlimited' }).click()
    await expect.poll(async () => (await botState(page, botId!)).maxThreads).toBe(null)
    await openDetails(page, 'Details')
    const reloaded = (await openDetails(page, 'Settings')).locator('.card-section', { has: page.locator('h3', { hasText: /^Limits$/ }) })
    await expect(reloaded.getByRole('tab', { name: 'Unlimited' })).toHaveAttribute('aria-selected', 'true')
  } finally {
    if (botId) await api(page, 'deleteBot', { botId }).catch(() => {})
    await browser.close()
  }
})

test('Threads at once holds excess tasks waiting and releases them when switched back to Unlimited', async () => {
  const { browser, page } = await attach()
  const name = `Threads gate e2e ${Date.now()}`
  let botId: string | undefined
  try {
    const bot = await workBot(page, name)
    botId = bot.id
    await api(page, 'updateBot', { id: botId, maxThreads: 2 })
    await page.locator('.roster-row', { hasText: name }).click()
    await expect(page.locator('.title-pill')).toContainText(name)

    for (const title of ['Job A', 'Job B', 'Job C']) {
      await addWork(page, botId, title, HOLD)
    }

    await expect.poll(async () => {
      const work = (await botState(page, botId!)).work
      return {
        working: work.filter((t) => t.status === 'working').length,
        waiting: work.filter((t) => t.status === 'waiting').length,
      }
    }, { timeout: 25_000 }).toEqual({ working: 2, waiting: 1 })

    const details = await openDetails(page, 'Settings')
    const limits = details.locator('.card-section', { has: page.locator('h3', { hasText: /^Limits$/ }) })
    await expect(limits.getByRole('textbox', { name: 'At most' })).toHaveValue('2')
    await limits.getByRole('tab', { name: 'Unlimited' }).click()

    await expect.poll(async () => {
      const work = (await botState(page, botId!)).work
      return work.filter((t) => t.status === 'working').length
    }, { timeout: 25_000 }).toBe(3)
  } finally {
    if (botId) {
      await api(page, 'stopWork', { botId }).catch(() => {})
      await api(page, 'deleteBot', { botId }).catch(() => {})
    }
    await browser.close()
  }
})

test('Group concurrency limit defaults to Auto (up to 16) in Details -> Members, persists 4/16/Auto, and is absent from Group Settings', async () => {
  const { browser, page } = await attach()
  const stamp = String(Date.now()).slice(-8)
  const made: string[] = []
  try {
    const member = await workBot(page, `Member ${stamp}`)
    made.push(member.id)
    const groupName = `Concurrency Group ${stamp}`
    const { bot: group } = await api<{ bot: { id: string } }>(page, 'createBot', {
      name: groupName,
      kind: 'group',
      members: [member.id],
    })
    made.push(group.id)

    await page.locator('.roster-row', { hasText: groupName }).click()
    await expect(page.locator('.title-pill')).toContainText(groupName)
    const details = page.locator('.details-panel')
    if (!(await details.isVisible())) await page.locator('.title-pill').click()
    const membersSection = details.locator('.card-section', { has: page.locator('h3', { hasText: /^Members$/ }) })
    await expect(membersSection).toBeVisible()

    const limitRow = membersSection.locator('.value-row', { hasText: 'Group concurrency limit' })
    await expect(limitRow).toHaveCount(1)
    await expect(membersSection.locator('.value-row', { hasText: 'Auto concurrency' })).toHaveCount(1)

    const picker = limitRow.locator('.choice-picker')
    await expect(picker).toHaveText('Auto (up to 16)')

    const initial = await api<GroupMetaResponse>(page, 'groupMetaGet', { groupId: group.id })
    expect(initial.meta.hostMaxConcurrency).toBe(16)
    expect(initial.meta.effectiveConcurrency).toBe(16)
    expect(initial.meta.maxConcurrency ?? null).toBe(null)

    await picker.click()
    await page.getByRole('menuitemradio', { name: '4', exact: true }).click()
    await expect(picker).toHaveText('4')
    await expect.poll(async () => {
      const m = (await api<GroupMetaResponse>(page, 'groupMetaGet', { groupId: group.id })).meta
      return { max: m.maxConcurrency ?? null, effective: m.effectiveConcurrency }
    }).toEqual({ max: 4, effective: 4 })

    await picker.click()
    await page.getByRole('menuitemradio', { name: '16', exact: true }).click()
    await expect(picker).toHaveText('16')
    await expect.poll(async () => {
      const m = (await api<GroupMetaResponse>(page, 'groupMetaGet', { groupId: group.id })).meta
      return { max: m.maxConcurrency ?? null, effective: m.effectiveConcurrency }
    }).toEqual({ max: 16, effective: 16 })
    await maybeShoot(membersSection, 'group-concurrency-limit.png', test.info().outputPath('group-concurrency-limit.png'))

    await picker.click()
    await page.getByRole('menuitemradio', { name: 'Auto (up to 16)', exact: true }).click()
    await expect(picker).toHaveText('Auto (up to 16)')
    await expect.poll(async () => {
      const m = (await api<GroupMetaResponse>(page, 'groupMetaGet', { groupId: group.id })).meta
      return { max: m.maxConcurrency ?? null, effective: m.effectiveConcurrency }
    }).toEqual({ max: null, effective: 16 })

    // GroupEditorView (opened via Add Member) stays free of a duplicate Group concurrency limit picker.
    await details.locator('.member-row', { hasText: 'Add Member' }).click()
    const editorSheet = page.getByRole('dialog')
    await expect(editorSheet).toBeVisible()
    await expect(editorSheet.getByText('Group concurrency limit')).toHaveCount(0)
    await page.keyboard.press('Escape')
  } finally {
    for (const botId of made.reverse()) {
      await api(page, 'deleteBot', { botId }).catch(() => {})
    }
    await browser.close()
  }
})

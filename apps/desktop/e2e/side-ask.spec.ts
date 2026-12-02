import { test, expect } from '@playwright/test'
import { join, resolve } from 'node:path'
import { fixtureCommand } from './fixture-command.ts'
import { api, attach, setPref } from './sandbox.ts'

const agent = join(resolve(__dirname, '../../..'), 'host/tests/fixtures/team_agent.py')

test('a side question keeps its own turns, brings a conclusion to the draft, clears, and opens in a group', async () => {
  const { browser, page } = await attach()
  let botId: string | undefined
  let groupId: string | undefined
  try {
    await setPref(page, 'appLanguage', 'en')
    await page.reload()
    const name = `Side ask e2e ${Date.now()}`
    const { bot } = await api<{ bot: { id: string } }>(page, 'createBot', {
      name, backend: 'custom', command: fixtureCommand(agent), connectors: [], skills: [], notify: false,
    })
    botId = bot.id
    await page.locator('.roster-row', { hasText: name }).click()

    const transcript = page.locator('.transcript')
    const mainMessages = transcript.locator('.bubble.user')
    const before = await mainMessages.count()
    await page.locator('.window-bar-end').getByRole('button', { name: 'Side question' }).click()
    const panel = page.locator('.side-panel').filter({ has: page.locator('.side-ask') })
    await expect(panel.locator('.side-ask-title')).toHaveText('Side question')
    await expect(panel.locator('.side-ask-subtitle')).toHaveText('Based on the current context · Not written to the main chat')

    await panel.locator('.side-ask-input').fill('TRY_ECHO first?')
    await panel.locator('.side-ask-send').click()
    await expect(panel.locator('.side-ask-bubble.answer').first()).toContainText('Question: TRY_ECHO first?')

    await panel.locator('.side-ask-input').fill('TRY_ECHO second?')
    await panel.locator('.side-ask-send').click()
    await expect(panel.locator('.side-ask-bubble.answer').last()).toContainText('Q: TRY_ECHO first?')

    await panel.locator('.side-ask-input').fill('TRY_ECHO third?')
    await panel.locator('.side-ask-send').click()
    await expect(panel.locator('.side-ask-bubble.answer').last()).toContainText('Q: TRY_ECHO second?')
    await expect(transcript).not.toContainText('TRY_ECHO')
    expect(await mainMessages.count()).toBe(before)

    await panel.getByRole('button', { name: 'Bring conclusion to chat' }).click()
    const draft = page.locator('.composer textarea')
    await expect(draft).toHaveValue(/Question: TRY_ECHO second\?/)
    expect(await mainMessages.count()).toBe(before)

    await panel.getByRole('button', { name: 'Clear', exact: true }).click()
    await expect(panel.locator('.side-ask-bubble')).toHaveCount(0)

    const { bot: group } = await api<{ bot: { id: string } }>(page, 'createBot', { name: `${name} group`, kind: 'group', members: [botId] })
    groupId = group.id
    await page.locator('.roster-row', { hasText: `${name} group` }).click()
    await page.locator('.window-bar-end').getByRole('button', { name: 'Side question' }).click()
    await expect(page.locator('.side-ask-bubble.error')).toContainText("Side questions work in a bot's own chat, not in a group.")
  } finally {
    if (groupId) await api(page, 'deleteBot', { botId: groupId }).catch(() => {})
    if (botId) await api(page, 'deleteBot', { botId }).catch(() => {})
    await page.evaluate(() => localStorage.removeItem('appLanguage'))
    await page.reload()
    await browser.close()
  }
})

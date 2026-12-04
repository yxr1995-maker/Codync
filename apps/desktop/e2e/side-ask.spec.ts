import { test, expect } from '@playwright/test'
import { join, resolve } from 'node:path'
import { fixtureCommand } from './fixture-command.ts'
import { api, attach, setPref } from './sandbox.ts'

const agent = join(resolve(__dirname, '../../..'), 'host/tests/fixtures/team_agent.py')

test('a side question floats over the chat, moves and resizes, keeps its own turns, brings a conclusion to the draft, clears, and opens in a group', async () => {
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

    const bar = page.locator('.window-bar-end')
    await expect(bar.getByRole('button', { name: 'Side question' })).toHaveCount(0)
    await expect(bar.getByRole('button', { name: 'Preview and annotate' })).toHaveCount(0)

    const transcript = page.locator('.transcript')
    const mainMessages = transcript.locator('.bubble.user')
    const before = await mainMessages.count()
    const draft = page.locator('.composer .composer-input')
    await draft.fill('/side')
    await draft.press('Enter')
    await expect(draft).toHaveAttribute('data-value', '')

    const panel = page.locator('.floating-side-ask')
    await expect(panel).toBeVisible()
    await expect(panel.locator('.floating-side-ask-titlebar .floating-side-ask-title')).toHaveText('Side question')
    await expect(panel.locator('.floating-side-ask-titlebar .floating-side-ask-name')).toHaveText(`· ${name}`)
    await expect(panel.locator('.side-ask-subtitle')).toHaveCount(0)
    await expect(panel.locator('.side-ask-context-chip')).toHaveCount(0)
    await expect(panel.locator('.side-ask')).toBeVisible()

    // Drag the blank spacer of the top titlebar to move the floating window away from the right edge first.
    const spaceBox = (await panel.locator('.floating-side-ask-space').boundingBox())!
    const beforeMove = (await panel.boundingBox())!
    await page.mouse.move(spaceBox.x + spaceBox.width / 2, spaceBox.y + spaceBox.height / 2)
    await page.mouse.down()
    await page.mouse.move(spaceBox.x + spaceBox.width / 2 - 140, spaceBox.y + spaceBox.height / 2 - 80, { steps: 5 })
    await page.mouse.up()
    const afterMove = (await panel.boundingBox())!
    expect(afterMove.x).toBeLessThan(beforeMove.x - 100)
    expect(afterMove.y).toBeLessThan(beforeMove.y - 50)

    // Drag the bottom-right corner handle to resize both width and height cleanly.
    const handleBox = (await panel.locator('.floating-side-ask-resize').boundingBox())!
    await page.mouse.move(handleBox.x + handleBox.width / 2, handleBox.y + handleBox.height / 2)
    await page.mouse.down()
    await page.mouse.move(handleBox.x + handleBox.width / 2 + 80, handleBox.y + handleBox.height / 2 + 60, { steps: 5 })
    await page.mouse.up()
    const afterResize = (await panel.boundingBox())!
    expect(afterResize.width).toBeGreaterThan(afterMove.width + 50)
    expect(afterResize.height).toBeGreaterThan(afterMove.height + 40)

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
    await expect(draft).toHaveAttribute('data-value', /Question: TRY_ECHO second\?/)
    expect(await mainMessages.count()).toBe(before)

    await panel.getByRole('button', { name: 'Clear', exact: true }).click()
    await expect(panel.locator('.side-ask-bubble')).toHaveCount(0)

    await panel.getByRole('button', { name: 'Close side question' }).click()
    await expect(panel).toHaveCount(0)

    const { bot: group } = await api<{ bot: { id: string } }>(page, 'createBot', { name: `${name} group`, kind: 'group', members: [botId] })
    groupId = group.id
    await page.locator('.roster-row', { hasText: `${name} group` }).click()
    await expect(bar.getByRole('button', { name: 'Side question' })).toHaveCount(0)
    await draft.fill('/side')
    await draft.press('Enter')
    await expect(draft).toHaveAttribute('data-value', '')
    await expect(panel).toBeVisible()
    await expect(panel.locator('.floating-side-ask-title')).toHaveText('Side question')
    await expect(panel.locator('.floating-side-ask-name')).toHaveText(`· ${name} group`)
    await expect(panel.locator('.side-ask-input')).toBeEnabled()
  } finally {
    if (groupId) await api(page, 'deleteBot', { botId: groupId }).catch(() => {})
    if (botId) await api(page, 'deleteBot', { botId }).catch(() => {})
    await page.evaluate(() => localStorage.removeItem('appLanguage'))
    await page.reload()
    await browser.close()
  }
})

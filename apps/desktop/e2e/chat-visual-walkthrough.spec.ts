import { test, expect, type Page } from '@playwright/test'
import { appendFileSync, mkdirSync } from 'node:fs'
import { join } from 'node:path'
import { api, attach, echoBot, frames, setPref, setViewport, useEnglish, withPrefs, workBot } from './sandbox.ts'
import { leaveNetwork, secondComputer } from './second-computer.ts'

// Where this spec's screenshots and notes go: `CODYNC_E2E_SHOTS_DIR` when set, else the test's own output folder.
function shotsDir(): string {
  const dir = process.env.CODYNC_E2E_SHOTS_DIR?.trim() || test.info().outputPath('shots')
  mkdirSync(dir, { recursive: true })
  return dir
}
const note = (line: string) => appendFileSync(join(shotsDir(), 'walkthrough-notes.md'), `${line}\n`, 'utf8')

/** The whole window as it is, in both appearances; a later assertion or a failure leaves the appearance as it was. */
async function shootBoth(page: Page, baseName: string) {
  try {
    for (const scheme of ['light', 'dark'] as const) {
      await page.emulateMedia({ colorScheme: scheme })
      await frames(page, 2)
      await page.screenshot({ path: join(shotsDir(), `${baseName}-${scheme}.png`) })
    }
  } finally {
    await page.emulateMedia({ colorScheme: null })
    await frames(page, 2)
  }
}

test('walk item 1: the task status line is a secondary row outside the bubble, and opens its thread', async () => {
  test.setTimeout(120_000)
  const { browser, page } = await attach()
  const cdp = await page.context().newCDPSession(page)
  const made: string[] = []
  try {
    const stamp = String(Date.now()).slice(-8)
    const member = await workBot(page, `Crew ${stamp}`)
    made.push(member.id)
    const groupName = `Room ${stamp}`
    const { bot: group } = await api<{ bot: { id: string } }>(page, 'createBot', {
      name: groupName, kind: 'group', members: [member.id],
    })
    made.push(group.id)
    await setViewport(cdp, 1280, 860)
    await page.locator('.roster-row', { hasText: groupName }).click()

    const title = `Docs pass ${stamp}`
    await api(page, 'send', { botId: group.id, text: `@Crew ${stamp}\nADD ${title}|done` })
    const line = page.locator('.group-task-line', { hasText: `Started: ${title}` })
    await expect(line).toBeVisible({ timeout: 30_000 })
    await expect(page.locator('.chat-scroll, main').first().getByText(/^Relayed: /)).toBeVisible({ timeout: 30_000 })

    // The row holds no bubble; the style is a transparent secondary line on the 4pt grid.
    const row = page.locator('.message.agent', { has: line }).first()
    await expect(row.locator('.bubble')).toHaveCount(0)
    const style = await line.evaluate((el) => {
      const cs = getComputedStyle(el)
      return { background: cs.backgroundColor, color: cs.color, margin: cs.margin, padding: cs.padding, border: cs.borderTopWidth }
    })
    note(`item 1: row style ${JSON.stringify(style)}; bubbles in row: 0`)
    expect(style.background).toBe('rgba(0, 0, 0, 0)')
    expect(style.border).toBe('0px')

    // Whole-window screenshots: light and dark, the status line in context.
    await shootBoth(page, 'item1-task-status-window')

    // Hover actions still render on the row (Reply / More -> Show what it did).
    await row.hover()
    await frames(page, 2)
    const actions = row.locator('.message-actions')
    const actionTitles = await actions.locator('button').evaluateAll((all) => all.map((b) => b.getAttribute('title') ?? b.getAttribute('aria-label')))
    note(`item 1: hover action buttons on the task row: ${JSON.stringify(actionTitles)}`)
    await row.getByRole('button', { name: 'More message actions' }).click()
    const menu = page.getByRole('menu')
    await expect(menu).toBeVisible()
    const menuItems = await menu.getByRole('menuitem').allTextContents()
    note(`item 1: hover More menu items on the task row: ${JSON.stringify(menuItems)}`)
    await page.keyboard.press('Escape')
    await expect(page.getByRole('menu')).toHaveCount(0)

    // Right-click on the status line opens the message's own menu, as the bubble it moved out of did: Reply and
    // Show what it did must survive the move.
    await line.click({ button: 'right' })
    const lineMenu = page.getByRole('menu')
    await expect(lineMenu).toBeVisible()
    const lineMenuItems = await lineMenu.getByRole('menuitem').allTextContents()
    note(`item 1: right-click on the status line opened menu items: ${JSON.stringify(lineMenuItems)}`)
    expect(lineMenuItems).toContain('Reply')
    expect(lineMenuItems).toContain('Show what it did')
    await page.keyboard.press('Escape')
    await expect(page.getByRole('menu')).toHaveCount(0)

    // Right-click on an ordinary bubble still opens the menu with Reply / Show what it did.
    const bubble = page.locator('.message.agent .bubble.agent').last()
    await bubble.scrollIntoViewIfNeeded()
    await bubble.click({ button: 'right' })
    const bubbleMenu = page.getByRole('menu')
    await expect(bubbleMenu).toBeVisible()
    const bubbleItems = await bubbleMenu.getByRole('menuitem').allTextContents()
    note(`item 1: right-click on an ordinary bubble's menu items: ${JSON.stringify(bubbleItems)}`)
    await page.keyboard.press('Escape')

    // Clicking the line still opens the task's thread.
    await line.click()
    await expect(page.getByText(`From group ${groupName}`)).toBeVisible()
    note('item 1: clicking the status line opened the task thread (From group …)')
  } finally {
    if (made.length) await api(page, 'stopWork', { botId: made[0] }).catch(() => {})
    for (const botId of made.reverse()) await api(page, 'deleteBot', { botId }).catch(() => {})
    await cdp.send('Emulation.clearDeviceMetricsOverride').catch(() => {})
    await browser.close()
  }
})

test('walk item 4: plan A mention examples, and the same-name @ menu pick in a group', async () => {
  test.setTimeout(180_000)
  const { browser, page } = await attach()
  const cdp = await page.context().newCDPSession(page)
  const made: string[] = []
  const echo = page.locator('.bubble.agent', { hasText: /mode (agent|read-only|agent-full-access) · / })
  const badges = page.locator('.bubble.agent .md-bot-mention')
  try {
    await setViewport(cdp, 1280, 900)
    // A bot named for the product word would share its name with this sandbox's lead bot, and a name two bots share
    // is never a badge (`bot-mentions.ts`); the bare word is shown in a bot's own echo instead, and an explicit `@` on
    // a name only one bot has. Two bots share one name for the group's `@` menu.
    const codync = await echoBot(page, 'Codync')
    made.push(codync.id)
    const exec = await echoBot(page, '工程执行官')
    made.push(exec.id)
    const twinA = await echoBot(page, 'Twin Reviewer')
    made.push(twinA.id)
    const twinB = await echoBot(page, 'Twin Reviewer')
    made.push(twinB.id)

    await page.locator('.roster-row', { hasText: 'Codync' }).first().click()
    // Plan A: a name written without `@` stays text; an explicit `@name` is a badge; an email, a path and code are left alone.
    const examples = [
      'Codync 自己的设计语言',
      '派给 工程执行官',
      '@工程执行官 复核一下',
      '邮箱 a@b.com 不受影响; 代码 `@工程执行官` 保持原样',
    ]
    // A bot starts in its agent's mode, so the echo's marker is its mode and a separator, never one fixed mode. A name
    // that became a badge shows without the `@` the text had, and a code span without its backticks, so each echo is
    // awaited by its words with those stripped.
    for (const text of examples) {
      await api(page, 'send', { botId: codync.id, text })
      await expect(echo.last()).toContainText(text.replace(/^@/, '').replaceAll('`', ''), { timeout: 30_000 })
    }
    // The bare words and the email are no badge; the explicit `@` is one, drawn with its bot's avatar and no `@`.
    expect(await badges.count()).toBe(1)
    await expect(badges.first()).toHaveText('工程执行官')
    // The badge carries its bot's avatar (a canvas the app draws) and shows the name alone, without the `@`.
    await expect(badges.first().locator('canvas')).toHaveCount(1)
    const badge = await badges.first().evaluate((el) => {
      const cs = getComputedStyle(el)
      return { text: el.textContent, width: el.getBoundingClientRect().width, height: el.getBoundingClientRect().height, background: cs.backgroundColor }
    })
    note(`item 4: the explicit @name badge: ${JSON.stringify(badge)}; bare words, email and code left as text`)
    await echo.last().scrollIntoViewIfNeeded()
    await shootBoth(page, 'item4-mention-plan-a')

    // The same-name menu: in a group of two bots named alike, `@Twin Reviewer` offers both; one is picked and sent.
    const groupName = `Twins ${String(Date.now()).slice(-8)}`
    const { bot: group } = await api<{ bot: { id: string } }>(page, 'createBot', { name: groupName, kind: 'group', members: [twinA.id, twinB.id] })
    made.push(group.id)
    await page.locator('.roster-row', { hasText: groupName }).click()
    const field = page.locator('.composer:not(.thread-chat .composer) .composer-input')
    await field.fill('请 @Twin Reviewer')
    const list = page.getByRole('listbox', { name: 'Members' })
    await expect(list).toBeVisible({ timeout: 15_000 })
    const options = await list.getByRole('option').allTextContents()
    note(`item 4: same-name @ menu options: ${JSON.stringify(options)}`)
    await expect(list.getByRole('option')).toHaveCount(2)
    await shootBoth(page, 'item4-mention-samename-menu')
    await list.getByRole('option').last().click()
    await expect(field).toHaveAttribute('data-value', '请 @Twin Reviewer ')
    await field.press('Enter')
    // The sent row keeps the `@`: a name two members share is written as text there, not drawn as a badge.
    const sentRow = page.locator('.bubble.user', { hasText: '请 @Twin Reviewer' })
    await expect(sentRow.last()).toBeVisible({ timeout: 15_000 })
    await expect(sentRow.last().locator('.md-bot-mention')).toHaveCount(0)
    // The picked member answers in the room: the reply's author is one of the two who share the name.
    const reply = page.locator('.message.agent[data-author]', { hasText: /mode (agent|read-only|agent-full-access) · / })
    await expect(reply.last()).toBeVisible({ timeout: 30_000 })
    const authors = [...new Set(await reply.evaluateAll((all) => all.map((r) => r.getAttribute('data-author'))))]
    const history = (await api<{ entries: { kind: string; data: { mentions?: string[]; text?: string; author?: string } }[] }>(page, 'history', { botId: group.id, limit: 20 })).entries
    const mine = history.findLast((e) => e.kind === 'user' && e.data.text?.includes('Twin Reviewer'))
    note(`item 4: sent ${JSON.stringify(mine?.data.text)}; its mentions name ${JSON.stringify(mine?.data.mentions)}; reply authors ${JSON.stringify(authors)} (twinB ${twinB.id})`)
    // Who the host told: the member picked from the menu, by its id. A name two members share may reach the other too.
    expect(mine?.data.mentions ?? []).toContain(twinB.id)
    expect(authors).toContain(twinB.id)
    await shootBoth(page, 'item4-mention-samename-sent')
  } finally {
    for (const botId of made.reverse()) await api(page, 'deleteBot', { botId }).catch(() => {})
    await cdp.send('Emulation.clearDeviceMetricsOverride').catch(() => {})
    await browser.close()
  }
})

test('walk item 2: the node badge keeps its whole host at every roster width', async () => {
  test.setTimeout(240_000)
  const { browser, page } = await attach()
  const cdp = await page.context().newCDPSession(page)
  // A name long enough to be cut in a narrow list (under the 40 an address name may have).
  const other = await secondComputer(page, 'oracle-sj-node', ['cloud-research-executive-long-name'])
  const restore = await withPrefs(page, { desktopSidebarWidth: 196, listHidden: false })
  try {
    await setViewport(cdp, 1280, 900)
    const sidebar = page.locator('aside.sidebar')
    const section = page.locator('.remote-roster-section')
    await expect(section).toBeVisible({ timeout: 30_000 })
    await expect(page.locator('.remote-roster-heading')).toHaveText('Remote bots')
    const row = section.locator('.remote-roster-row').filter({ hasText: 'cloud-research-executive-long-name' })
    await expect(row).toHaveCount(1)
    const badge = row.locator('.bot-node-badge')
    await expect(badge).toHaveAttribute('title', `${other.name}.home`)

    for (const width of [196, 230, 266, 320, 420]) {
      await setPref(page, 'desktopSidebarWidth', width)
      await expect.poll(() => sidebar.evaluate((el) => Math.round(el.getBoundingClientRect().width))).toBe(width)
      await row.scrollIntoViewIfNeeded()
      await expect(badge.locator('.bot-node-badge-host')).toHaveText('oracle-sj-node')
      const m = await badge.evaluate((el) => {
        const host = el.querySelector('.bot-node-badge-host')!
        const net = el.querySelector('.bot-node-badge-network')!
        const box = el.getBoundingClientRect()
        const r = el.closest('.remote-roster-row')!.getBoundingClientRect()
        const nameEl = el.closest('.remote-roster-row')!.querySelector('.bot-row-name')!
        const nameBox = nameEl.getBoundingClientRect()
        const nameLine = nameBox.top
        const badgeLine = box.top
        return {
          clipped: el.scrollWidth > el.clientWidth + 1 || host.scrollWidth > host.clientWidth + 1,
          ellipsis: [el, host].some((part) => getComputedStyle(part).textOverflow === 'ellipsis'),
          inside: box.right <= r.right + 1 && box.left >= r.left - 1 && box.width > 0,
          nameWidth: Math.round(nameBox.width),
          nameEllipsis: getComputedStyle(nameEl).textOverflow === 'ellipsis',
          nameOverflow: nameEl.scrollWidth > nameEl.clientWidth + 1,
          suffixVisible: getComputedStyle(net).display !== 'none',
          wrapped: badgeLine > nameLine + 2,
        }
      })
      note(`item 2 @${width}: ${JSON.stringify(m)}`)
      expect(m.clipped).toBe(false)
      expect(m.ellipsis).toBe(false)
      expect(m.inside).toBe(true)
      expect(m.nameWidth).toBeGreaterThanOrEqual(30) // 2.5em readable floor
      // A name too long for its box is ellipsized; a short one is left whole.
      expect(m.nameOverflow ? m.nameEllipsis : true).toBe(true)
      expect(m.wrapped).toBe(width < 266)
      expect(m.suffixVisible).toBe(width >= 320)

      // The edit/delete buttons on hover must not cover the badge (they sit on the name line when it wraps).
      await row.hover()
      const overlap = await row.evaluate((r) => {
        const b = r.querySelector('.bot-node-badge')!.getBoundingClientRect()
        const a = r.querySelector('.remote-roster-actions')!.getBoundingClientRect()
        return !(b.right <= a.left || b.left >= a.right || b.bottom <= a.top || b.top >= a.bottom)
      })
      expect(overlap).toBe(false)
      await page.mouse.move(0, 0)
      await shootBoth(page, `item2-node-badge-${width}`)
    }
  } finally {
    await restore()
    await cdp.send('Emulation.clearDeviceMetricsOverride').catch(() => {})
    await other.stop()
    await leaveNetwork(page, other.network)
    await browser.close()
  }
})

test('walk item 3: a conversation with a bot on another computer has its peer avatar, opens, and shows its state without a local conversation', async () => {
  test.setTimeout(180_000)
  const { browser, page } = await attach()
  const cdp = await page.context().newCDPSession(page)
  const other = await secondComputer(page, 'oracle-sj-node', ['chief'])
  const made: string[] = []
  try {
    await setViewport(cdp, 1280, 900)
    // A bot here asks the other computer's bot something: its chat gets the row for their conversation, whose
    // other side is not a bot of this computer.
    const sender = await workBot(page, 'Research lead')
    made.push(sender.id)
    await page.locator('.roster-row', { hasText: 'Research lead' }).click()
    const peer = `chief@${other.name}`
    await api(page, 'send', { botId: sender.id, text: `MESSAGE ${peer}|review the login branch` })
    const row = page.locator('.transcript .conversation-link').filter({ hasText: 'Messaged' })
    await expect(row).toBeVisible({ timeout: 60_000 })
    note(`item 3: the row reads ${JSON.stringify(await row.allTextContents())}`)

    // The peer's avatar: this computer has no bot for the peer, so the row finds it by its address.
    const avatar = row.locator('canvas')
    await expect(avatar).toHaveCount(1)
    await expect(row).toContainText(`chief on ${other.name}`)
    // What the store knows: the conversation group is not one of this computer's bots, its peer is.
    const state = await page.evaluate(() => {
      const app = (window as unknown as { e2eApp?: () => { local: { bots: Map<string, { id: string; conversation?: { peer: { id: string } | null } | null }> } } }).e2eApp?.()
      const bots = app ? [...app.local.bots.values()] : []
      const talks = bots.filter((b) => b.conversation)
      return { conversations: talks.map((b) => ({ id: b.id, peer: b.conversation?.peer?.id ?? null })) }
    })
    note(`item 3: this computer's conversation groups: ${JSON.stringify(state.conversations)}`)
    await row.scrollIntoViewIfNeeded()
    await shootBoth(page, 'item3-remote-conversation-row')

    // Clicking the row opens their conversation beside the chat.
    await row.click()
    const panel = page.locator('.details-panel .side-chat')
    await expect(panel.locator('.transcript')).toContainText('review the login branch', { timeout: 20_000 })
    note('item 3: clicking the row opened the conversation beside the chat')
    await shootBoth(page, 'item3-remote-conversation-open')
    await page.keyboard.press('Escape')
  } finally {
    for (const botId of made.reverse()) await api(page, 'deleteBot', { botId }).catch(() => {})
    await cdp.send('Emulation.clearDeviceMetricsOverride').catch(() => {})
    await other.stop()
    await leaveNetwork(page, other.network)
    await browser.close()
  }
})

useEnglish()

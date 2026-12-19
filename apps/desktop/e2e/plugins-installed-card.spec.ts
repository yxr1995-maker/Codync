import { test, expect, type Locator, type Page } from '@playwright/test'
import { appPage, attach, frames, shoot, useEnglish } from './sandbox.ts'

useEnglish()

// The installed plugin card in Extensions → Plugins: the name, purpose and pills keep a copy column, and the switch
// and its two buttons sit at the row's end, inside the card. The shared `.switch` fills its parent, which here was the
// whole row: the copy column closed to nothing, the text wrapped a character a line and the buttons ran past the card.
const pluginRow = (page: Page) => appPage(page).locator('.market-plugin-entry .market-plugin-row').first()

type Box = { x: number; width: number; height: number }

async function measure(row: Locator) {
  const [copy, switchBox, buttons] = await Promise.all([
    row.locator('.market-plugin-copy').boundingBox(),
    row.locator('.switch').boundingBox(),
    Promise.all((await row.locator('.styled-button').all()).map((button) => button.boundingBox())),
  ])
  if (!copy || !switchBox || buttons.some((button) => !button)) throw new Error('Plugin controls were not laid out.')
  const parent = await row.boundingBox()
  if (!parent) throw new Error('Plugin row is not visible.')
  return {
    copyWidth: copy.width,
    switchWidth: switchBox.width,
    rowHeight: parent.height,
    buttonsInside: (buttons as Box[]).every((b) => b.x + b.width <= parent.x + parent.width + 0.5),
    switchInside: switchBox.x + switchBox.width <= parent.x + parent.width + 0.5,
  }
}

test('an installed plugin card keeps its copy beside its switch and buttons', async () => {
  const { browser, page } = await attach()
  try {
    for (const width of [1100, 760]) {
      await page.setViewportSize({ width, height: 760 })
      const extensions = page.locator('.nav-rail').getByRole('button', { name: 'Extensions', exact: true })
      if ((await extensions.getAttribute('aria-current')) !== 'page') await extensions.click()
      const tab = appPage(page).getByRole('tab', { name: 'Plugins', exact: true })
      if (!(await tab.getAttribute('aria-selected'))?.includes('true')) await tab.click()
      await expect(appPage(page).locator('.market-plugin-entry').first()).toBeVisible()
      await frames(page)
      const row = pluginRow(page)
      await row.scrollIntoViewIfNeeded()
      const m = await measure(row)
      console.info(`plugin-card ${width}px: ${JSON.stringify(m)}`)
      expect(m.switchWidth, `the switch is track-sized at ${width}`).toBeLessThan(60)
      expect(m.copyWidth, `the copy column has room at ${width}`).toBeGreaterThan(width === 1100 ? 200 : 120)
      expect(m.rowHeight, `the row stays one line tall at ${width}`).toBeLessThan(120)
      expect(m.buttonsInside, `the buttons stay inside the card at ${width}`).toBe(true)
      expect(m.switchInside, `the switch stays inside the card at ${width}`).toBe(true)
      await shoot(row, process.env.SHOT_DIR ? `${process.env.SHOT_DIR}/plugins-installed-card-${width}.png` : undefined)
    }
  } finally {
    await page.setViewportSize({ width: 1100, height: 760 })
    const bots = page.locator('.nav-rail').getByRole('button', { name: 'Bots', exact: true })
    if ((await bots.getAttribute('aria-current')) !== 'page') await bots.click()
    await browser.close()
  }
})

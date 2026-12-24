import { expect, test } from '@playwright/test'
import { mkdirSync } from 'node:fs'
import { resolve } from 'node:path'
import { chromium } from '@playwright/test'
import { shoot } from './sandbox'

const fixturePath = `/@fs${resolve(__dirname, 'pkg2-ui-merge-fixture.tsx')}`
const outDir = process.env.PKG2_UI_SHOTS_DIR ?? '/tmp/pkg2-logs/e2e-screenshots'

test('pkg2 merged group UI: live bubbles, fold, presence, notice dedupe, goal label, jump-to-latest', async () => {
  mkdirSync(outDir, { recursive: true })
  const browser = await chromium.connectOverCDP(process.env.PKG2_UI_CDP_URL ?? 'http://127.0.0.1:29300')
  const context = browser.contexts()[0]!
  const page = context.pages().find((p) => !p.url().startsWith('devtools://')) ?? context.pages()[0]!
  try {
    await page.setViewportSize({ width: 1100, height: 1000 })
    const data = await page.evaluate(async ([path]) => {
      const { mount } = await import(path) as typeof import('./pkg2-ui-merge-fixture')
      const { unmount, ...rest } = mount()
      ;(window as unknown as { __unmountPkg2?: () => void }).__unmountPkg2 = unmount
      return rest
    }, [fixturePath] as const)

    expect(data.foldCount).toBe(1)
    expect(data.foldEntryCount).toBe(3)
    // Background taskId + queued activities excluded from group flow scope
    expect(data.scopedMainIds).toEqual(['act-ada-1', 'act-ada-3', 'act-bob-1'])
    // #26 queued-only presence must not report working
    expect(data.presenceQueuedOnly.status).toBe('idle')
    expect(data.presenceQueuedOnly.activeTaskCount).toBe(0)
    expect(data.presenceMixed.status).toBe('working')
    expect(data.presenceMixed.activeTaskCount).toBe(1)
    // Error bar attribution & dedupe
    expect(data.dedupeKeptIds).toEqual(['n1', 'n3'])
    expect(data.dedupeSuppressedIds).toEqual(['n2'])
    expect(String(data.attr1)).toContain('Ada')
    expect(String(data.attr3)).toContain('Bob')

    const root = page.locator('.e2e-pkg2-ui-merge')
    const bubbles = root.locator('[data-group-live-bubble="true"]')
    await expect(bubbles).toHaveCount(3)
    await expect(root.locator('[data-group-live-header]')).toHaveCount(3)
    await expect(root.locator('[data-group-live-header="ada"]').first()).toBeVisible()
    // Avatar + accent name header, no "Ada:" prefix in bubble body
    await expect(root.locator('[data-group-live-header="ada"]').first().locator('.bot-accent-ink')).toContainText('Ada')
    await expect(root.locator('[data-group-live-header="ada"]').first().locator('canvas, svg, img').first()).toBeVisible()
    await expect(bubbles.first()).toContainText('drafting the spec')
    await expect(bubbles.first()).not.toContainText('Ada:')
    await expect(bubbles.nth(1)).toContainText('writing tests')
    await expect(bubbles.nth(2)).toContainText('reviewing code')

    // #25 expand toggle on live bubble
    const toggle0 = bubbles.first().locator('.working-toggle')
    await expect(toggle0).toHaveAttribute('aria-expanded', 'false')
    await toggle0.click()
    await expect(toggle0).toHaveAttribute('aria-expanded', 'true')
    await expect(bubbles.first()).toHaveClass(/expanded/)

    // #41 consecutive groupTask fold expand
    const foldSummary = root.locator('.group-task-fold-summary')
    await expect(foldSummary).toHaveAttribute('aria-expanded', 'false')
    await expect(root.locator('.group-task-fold-details .group-task-line-content').first()).toBeHidden()
    await foldSummary.click()
    await expect(foldSummary).toHaveAttribute('aria-expanded', 'true')
    await expect(root.locator('.group-task-fold-details .group-task-line-content')).toHaveCount(3)
    await expect(root.locator('.group-task-fold-details .group-task-line-content').first()).toBeVisible()

    // #24 goal label CSS & #25 jump-to-latest placement
    const label = root.locator('.session-flow-goal .value-row > :first-child')
    await expect(label).toHaveCSS('white-space', 'nowrap')
    await expect(label).toHaveCSS('flex-shrink', '0')
    const jump = root.getByTestId('jump-to-latest')
    await expect(jump).toHaveCSS('right', '16px')
    await expect(jump).toHaveCSS('opacity', '1')

    await shoot(root, `${outDir}/pkg2-ui-merge.png`)
  } finally {
    await page.evaluate(() => (window as unknown as { __unmountPkg2?: () => void }).__unmountPkg2?.())
    await browser.close()
  }
})

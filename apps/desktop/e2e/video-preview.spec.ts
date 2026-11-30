import { test, expect, type Page } from '@playwright/test'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { fixtureCommand } from './fixture-command.ts'
import { api, attach, setPref } from './sandbox.ts'

const root = resolve(__dirname, '../../..')
const agent = resolve(__dirname, '../../../host/tests/fixtures/file_agent.py')
const realMp4 = resolve(root, 'apps/ios/Kit/Sources/CodyncUI/Resources/Announcements/cloud.mp4')
const shotPath = (name: string, testInfo: { outputPath: (...parts: string[]) => string }) =>
  process.env.SHOT_DIR ? resolve(process.env.SHOT_DIR, name) : testInfo.outputPath(name)

async function shareVideo(page: Page, name: string, mode: 'share-video' | 'share-video-broken' | 'share-video-oversized') {
  const { bot } = await api<{ bot: { id: string } }>(page, 'createBot', {
    name, backend: 'custom', command: fixtureCommand(agent), connectors: [], notify: false,
  })
  await page.locator('.roster-row', { hasText: name }).click()
  await api(page, 'send', { botId: bot.id, text: mode })
  return bot.id
}

test('a small video loads on demand, really plays, seeks, stays downloadable and fits both 688px themes', async ({}, testInfo) => {
  const { browser, page } = await attach()
  const name = `Video preview e2e ${Date.now()}`
  let botId: string | undefined
  try {
    await setPref(page, 'appLanguage', 'en')
    botId = await shareVideo(page, name, 'share-video')
    await page.setViewportSize({ width: 688, height: 720 })
    const card = page.locator('.video-file-card').last()
    await expect(card).toBeVisible()
    // Opening the chat fetches nothing: the user gets an explicit Play button first.
    await expect(card.getByRole('button', { name: 'Play' })).toBeVisible()
    await card.getByRole('button', { name: 'Play' }).click()
    await expect(card.locator('video')).toHaveCount(1)
    await expect.poll(async () => readFileSync(realMp4).byteLength).toBeGreaterThan(100_000)

    const player = card.locator('video')
    await expect.poll(async () => player.evaluate((el: HTMLVideoElement) => el.readyState), { timeout: 30_000 }).toBeGreaterThanOrEqual(2)
    const decoded = await player.evaluate((el: HTMLVideoElement) => ({ width: el.videoWidth, height: el.videoHeight }))
    expect(decoded.width).toBeGreaterThan(0)
    expect(decoded.height).toBeGreaterThan(0)
    await expect(card.locator('button[title="Download"]')).toHaveCount(1)

    // Pause at a visible frame: the screenshot must show decoded video, not Chromium's loading spinner.
    await player.evaluate(async (el: HTMLVideoElement) => {
      el.muted = true
      await el.play()
      await new Promise<void>((done) => {
        const tick = () => (el.currentTime >= 0.25 ? done() : requestAnimationFrame(tick))
        tick()
      })
      el.pause()
    })
    await expect.poll(() => player.evaluate((el: HTMLVideoElement) => el.paused)).toBe(true)
    await expect.poll(() => player.evaluate((el: HTMLVideoElement) => el.currentTime)).toBeGreaterThanOrEqual(0.25)

    for (const scheme of ['light', 'dark'] as const) {
      await page.emulateMedia({ colorScheme: scheme, reducedMotion: 'reduce' })
      await expect(player).toHaveAttribute('preload', 'metadata')
      const box = (await player.boundingBox())!
      expect(box.x).toBeGreaterThanOrEqual(0)
      expect(box.x + box.width).toBeLessThanOrEqual(688)
      await expect.poll(async () => player.evaluate((el: HTMLVideoElement) => el.readyState)).toBeGreaterThanOrEqual(2)
      await page.screenshot({ path: shotPath(`pr-v1-video-preview-${scheme}-688.png`, testInfo) })
      await card.screenshot({ path: shotPath(`pr-v1-video-card-${scheme}-688.png`, testInfo) })
    }

    await player.evaluate((el: HTMLVideoElement) => { el.muted = true; return el.play() })
    await expect.poll(() => player.evaluate((el: HTMLVideoElement) => el.currentTime), { timeout: 15_000 }).toBeGreaterThan(0)
    await player.evaluate((el: HTMLVideoElement) => el.pause())
    const pausedAt = await player.evaluate((el: HTMLVideoElement) => el.currentTime)
    await expect.poll(() => player.evaluate((el: HTMLVideoElement) => el.paused)).toBe(true)
    await player.evaluate((el: HTMLVideoElement) => { el.currentTime = 0 })
    await expect.poll(() => player.evaluate((el: HTMLVideoElement) => el.currentTime)).toBeLessThan(pausedAt)
    await expect.poll(() => player.evaluate((el: HTMLVideoElement) => el.readyState)).toBeGreaterThanOrEqual(2)
    await page.emulateMedia({ colorScheme: null })
  } finally {
    if (botId) await api(page, 'deleteBot', { botId }).catch(() => {})
    await browser.close()
  }
})

test('a corrupt video shows a retry and stays downloadable', async () => {
  const { browser, page } = await attach()
  const name = `Video fallback e2e ${Date.now()}`
  let botId: string | undefined
  try {
    await setPref(page, 'appLanguage', 'en')
    botId = await shareVideo(page, name, 'share-video-broken')
    const card = page.locator('.video-file-card').last()
    await expect(card).toBeVisible()
    await card.getByRole('button', { name: 'Play' }).click()
    const player = card.locator('video')
    await expect(player).toHaveCount(1)
    await player.evaluate((el: HTMLVideoElement) => el.dispatchEvent(new Event('error')))
    await expect(card.getByRole('alert')).toContainText("Couldn't play. Click to retry.")
    await card.getByRole('button', { name: 'Refresh' }).click()
    await expect(card.getByRole('alert')).toHaveCount(0)
    await expect(card.locator('video')).toHaveCount(1)
    await expect(card.locator('button[title="Download"]')).toHaveCount(1)

    const oversizedName = `Video oversized e2e ${Date.now()}`
    botId = await shareVideo(page, oversizedName, 'share-video-oversized')
    const plain = page.locator('.file-card').last()
    await expect(plain).toBeVisible()
    await expect(plain).toContainText('clip.mp4')
    await expect(page.locator('.video-file-card')).toHaveCount(0)
  } finally {
    if (botId) await api(page, 'deleteBot', { botId }).catch(() => {})
    await browser.close()
  }
})

import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { groupMetaForSave, isChatPaused, parseGroupMeta, type GroupMeta } from '../../../shared/group-meta.ts'

const here = new URL('.', import.meta.url)
const bannerTsx = readFileSync(new URL('./GroupTurnBanner.tsx', here), 'utf8')
const bannerCss = readFileSync(new URL('./group-turn-banner.css', here), 'utf8')
const chatView = readFileSync(new URL('./ChatView.tsx', here), 'utf8')
const queuedTsx = readFileSync(new URL('./QueuedMessages.tsx', here), 'utf8')
const botStore = readFileSync(new URL('../../store/bot-store.ts', here), 'utf8')
const languages = ['de', 'es', 'fr', 'it', 'ja', 'ko', 'pt-BR', 'ru', 'zh-Hans', 'zh-Hant']
const newKeys = [
  'Group chat in progress',
  'Pause chatter',
  'Chatter paused · Background tasks continue',
  'Resume chat',
]

function meta(row: Partial<GroupMeta> = {}): GroupMeta {
  return { revision: 4, replyPolicy: 'auto', adminId: '', maxConcurrency: null, ...row }
}

test('group-meta parses, defaults, and preserves chatPaused across partial saves', () => {
  assert.equal(isChatPaused(null), false)
  assert.equal(isChatPaused(meta()), false)
  assert.equal(isChatPaused(meta({ chatPaused: true })), true)

  const parsedDefault = parseGroupMeta({ revision: 2, replyPolicy: 'auto', adminId: '' })
  assert.equal('chatPaused' in parsedDefault, false)
  assert.equal('chatPaused' in groupMetaForSave(parsedDefault), false)

  const parsedPaused = parseGroupMeta({
    revision: 5,
    replyPolicy: 'admin',
    adminId: 'a1',
    maxConcurrency: 2,
    chatPaused: true,
    hostMaxConcurrency: 4,
  })
  assert.equal(parsedPaused.chatPaused, true)
  assert.deepEqual(groupMetaForSave(parsedPaused), {
    revision: 5,
    replyPolicy: 'admin',
    adminId: 'a1',
    maxConcurrency: 2,
    chatPaused: true,
  })

  const parsedResumed = parseGroupMeta({
    revision: 6,
    replyPolicy: 'auto',
    adminId: '',
    chatPaused: false,
  })
  assert.equal(parsedResumed.chatPaused, false)
  assert.deepEqual(groupMetaForSave(parsedResumed), {
    revision: 6,
    replyPolicy: 'auto',
    adminId: '',
    maxConcurrency: null,
    chatPaused: false,
  })
})

test('GroupTurnBanner mounts inside ChatView composer-dock and keeps QueuedMessages as sole steer entry', () => {
  assert.match(chatView, /import \{ GroupTurnBanner \} from '\.\/GroupTurnBanner'/)
  assert.match(chatView, /<WorkCapsule botId=\{botId\} open=\{openWork\} \/>\s*<GroupTurnBanner botId=\{botId\} \/>\s*<QueuedMessages botId=\{botId\}[^>]*\/>/)
  assert.match(bannerTsx, /isGroup\(bot\)/)
  assert.match(bannerTsx, /if \(!group \|\| !meta\) return null/)
  assert.match(bannerTsx, /isWorkingIn\(bot, botId\)/)
  assert.match(bannerTsx, /store\.setGroupChatPaused\(botId, true\)/)
  assert.match(bannerTsx, /store\.setGroupChatPaused\(botId, false\)/)
  assert.doesNotMatch(bannerTsx, /Steer now|steerNow|sendAndSteer/)
  assert.match(bannerTsx, /import \{ WorkDot \} from '\.\/WorkMark'/)
  assert.match(bannerTsx, /<WorkDot mark=\{paused \? 'waiting' : 'live'\} \/>/)
  assert.doesNotMatch(bannerTsx, /\bfetch\b|style=\{\{|\b(?:spin|spinner|pulse|loader)\b/i)
  assert.doesNotMatch(bannerCss, /margin[^;]*:-|\bborder\s*:|\bborder-(?:top|right|bottom|left|width|color|style)\s*:/)
  assert.doesNotMatch(bannerCss, /group-turn-banner-dot|var\(--bubble-agent\)|opacity:\s*0\.45\b/)
  assert.match(botStore, /setGroupChatPaused\(/)
  assert.doesNotMatch(botStore, /sendAndSteer\(/)
  assert.match(queuedTsx, /title="Send now"[^>]*onClick=\{\(\) => store\.steer\(entry\)\}/)
  const loadMetaFn = botStore.slice(botStore.indexOf('loadGroupMeta('), botStore.indexOf('async setGroupChatPaused('))
  assert.doesNotMatch(loadMetaFn, /lastError|setError/)
})

test('all ten language catalogs carry real translations for every GroupTurnBanner phrase', () => {
  const catalogs = languages.map((language) => {
    const raw = readFileSync(new URL(`../../../../../ios/Kit/Sources/CodyncKit/Resources/Languages/${language}.json`, import.meta.url), 'utf8')
    return JSON.parse(raw) as Record<string, string>
  })
  const keySets = catalogs.map((catalog) => Object.keys(catalog).sort().join('\n'))
  assert.equal(new Set(keySets).size, 1)
  for (const catalog of catalogs) {
    for (const key of newKeys) {
      assert.equal(typeof catalog[key], 'string', key)
      assert.ok(catalog[key].trim().length > 0, key)
      assert.notEqual(catalog[key], key)
    }
  }
})

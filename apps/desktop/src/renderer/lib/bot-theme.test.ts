import assert from 'node:assert/strict'
import { test } from 'node:test'
import { draftOf, normalizeBot } from '../../shared/models.ts'
import { botAccentClass, botAccentStyle, resolveBotAccentColors, resolveEntrySpeakerBot } from './bot-theme.ts'

test('resolveBotAccentColors derives accessible light/dark hexes for any bot color generically', () => {
  const orangeBot = normalizeBot({ id: 'bot-a', name: 'Alpha', avatarColor: 'orange' })
  const blueBot = normalizeBot({ id: 'bot-b', name: 'Beta', avatarColor: 'blue' })
  const blackBot = normalizeBot({ id: 'bot-k', name: 'Ink', avatarColor: 'black' })

  assert.deepEqual(resolveBotAccentColors(orangeBot), { light: '#FF6700', dark: '#FF6700' })
  assert.deepEqual(resolveBotAccentColors(blueBot), { light: '#1084FE', dark: '#1084FE' })
  assert.deepEqual(resolveBotAccentColors(blackBot), { light: '#2B2B2B', dark: '#a3a3a3' })
  assert.equal(resolveBotAccentColors(null), null)
  assert.equal(resolveBotAccentColors(''), null)

  assert.deepEqual(botAccentStyle(orangeBot), {
    '--bot-accent-light': '#FF6700',
    '--bot-accent-dark': '#FF6700',
  })
  assert.equal(botAccentClass(orangeBot, 'bubble agent'), 'bubble agent has-bot-accent')
  assert.equal(botAccentClass(undefined, 'bubble agent'), 'bubble agent')
  assert.ok(draftOf(orangeBot))
})

test('resolveEntrySpeakerBot resolves author in group chats, direct chats, remote members and threads', () => {
  const alpha = normalizeBot({ id: 'alpha', name: 'Alpha', avatarColor: 'green' })
  const beta = normalizeBot({ id: 'beta', name: 'Beta', avatarColor: 'violet' })
  const group = normalizeBot({ id: 'group-1', name: 'Room', kind: 'group', members: ['alpha', 'beta'] })
  const remoteBot = normalizeBot({ id: 'gamma@mac', name: 'Gamma', avatarColor: 'cyan' })
  const bots = new Map([
    [alpha.id, alpha],
    [beta.id, beta],
    [group.id, group],
  ])
  const remote = (id: string) => (id === 'gamma@mac' ? { bot: remoteBot } : null)

  assert.equal(
    resolveEntrySpeakerBot(bots, remote, { botId: 'group-1', data: { author: 'beta' } }, group)?.id,
    'beta',
  )
  assert.equal(
    resolveEntrySpeakerBot(bots, remote, { botId: 'alpha', data: {} }, alpha)?.id,
    'alpha',
  )
  assert.equal(
    resolveEntrySpeakerBot(bots, remote, { botId: 'group-1', data: { author: 'gamma@mac' } }, group)?.id,
    'gamma@mac',
  )
  assert.equal(
    resolveEntrySpeakerBot(bots, remote, { botId: 'thread-123', data: {} }, null, 'alpha')?.id,
    'alpha',
  )
  assert.equal(
    resolveEntrySpeakerBot(bots, remote, { botId: 'group-1', data: {} }, group),
    null,
  )
})

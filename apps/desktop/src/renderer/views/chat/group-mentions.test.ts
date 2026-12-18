import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { normalizeBot } from '../../../shared/models.ts'
import {
  extractMentions,
  removeMemberMention,
  resolveGroupMentionState,
} from './mentions.ts'

const localBot = (id: string, name: string, avatarColor = 'blue') =>
  normalizeBot({ id, name, avatarColor })

const remoteBot = (agent: string, host: string, name: string) =>
  normalizeBot({ id: `${agent}@${host}`, name, avatarColor: 'cyan' })

test('resolves and deduplicates explicit @Bot chips in mention order', () => {
  const ada = localBot('bot-ada', 'Ada', 'orange')
  const bo = localBot('bot-bo', 'Bo Lin', 'green')
  const claire = localBot('bot-claire', 'Claire', 'violet')
  const members = [ada, bo, claire]

  const state = resolveGroupMentionState('Hi @Bo Lin, please ask @Ada and @Bo Lin again', members)
  assert.deepEqual(
    state.chips.map((c) => ({ id: c.member.id, handle: c.handle })),
    [
      { id: 'bot-bo', handle: 'Bo Lin' },
      { id: 'bot-ada', handle: 'Ada' },
    ],
  )
  assert.deepEqual(state.mentions, ['bot-bo', 'bot-ada'])
  assert.equal(state.directed, true)
  assert.deepEqual(extractMentions('Hi @Bo Lin, please ask @Ada and @Bo Lin again', members), {
    mentions: ['bot-bo', 'bot-ada'],
    directed: true,
  })
})

test('removing chips keeps remaining targets synced and falls back to undirected room send when last chip is removed', () => {
  const ada = localBot('bot-ada', 'Ada')
  const bo = localBot('bot-bo', 'Bo Lin')
  const members = [ada, bo]

  const initial = '@Ada please pair with @Bo Lin on this, @Ada'
  assert.equal(resolveGroupMentionState(initial, members).mentions.length, 2)

  const afterRemoveAda = removeMemberMention(initial, ada, members)
  assert.equal(afterRemoveAda, 'please pair with @Bo Lin on this,')
  assert.deepEqual(resolveGroupMentionState(afterRemoveAda, members), {
    chips: [{ member: bo, handle: 'Bo Lin' }],
    mentions: ['bot-bo'],
    directed: true,
  })

  const afterRemoveBo = removeMemberMention(afterRemoveAda, bo, members)
  assert.equal(afterRemoveBo, 'please pair with on this,')
  assert.deepEqual(resolveGroupMentionState(afterRemoveBo, members), {
    chips: [],
    mentions: [],
    directed: false,
  })
  assert.deepEqual(extractMentions(afterRemoveBo, members), {
    mentions: [],
    directed: false,
  })
})

test('disambiguates remote @agent@host handles without misclassifying workspace @file references', () => {
  const localChief = localBot('local-chief', 'Chief')
  const remoteChief = remoteBot('chief', 'oracle-sj-node', 'Chief (SJ)')
  const ada = localBot('bot-ada', 'Ada')
  const members = [localChief, remoteChief, ada]

  // Remote agent explicit handle only selects remoteChief, while workspace @file tokens remain untouched.
  const draft = '@chief@oracle-sj-node review @ada.md @ada/notes.ts @"ada notes.md" with @Ada'
  const state = resolveGroupMentionState(draft, members)
  assert.deepEqual(
    state.chips.map((c) => ({ id: c.member.id, handle: c.handle })),
    [
      { id: 'chief@oracle-sj-node', handle: 'chief@oracle-sj-node' },
      { id: 'bot-ada', handle: 'Ada' },
    ],
  )
  assert.deepEqual(state.mentions, ['chief@oracle-sj-node', 'bot-ada'])

  const withoutRemote = removeMemberMention(draft, remoteChief, members)
  assert.equal(withoutRemote, 'review @ada.md @ada/notes.ts @"ada notes.md" with @Ada')
  const withoutAda = removeMemberMention(withoutRemote, ada, members)
  assert.equal(withoutAda, 'review @ada.md @ada/notes.ts @"ada notes.md" with')
  assert.equal(resolveGroupMentionState(withoutAda, members).directed, false)
})

test('plain drafts and @all / @everyone yield no chips and stay undirected', () => {
  const members = [localBot('bot-ada', 'Ada'), localBot('bot-bo', 'Bo')]
  for (const draft of ['', '   ', 'hello @ada.txt', '@all check build', 'hey @everyone please look']) {
    const state = resolveGroupMentionState(draft, members)
    assert.deepEqual(state.chips, [])
    assert.deepEqual(state.mentions, [])
    assert.equal(state.directed, false)
  }
})

test('Composer renders explicit group mention chips only for non-thread group chats using catalog keys', () => {
  const composer = readFileSync(new URL('./Composer.tsx', import.meta.url), 'utf8')
  assert.match(composer, /const isGroupComposer = !!bot && isGroup\(bot\) && !thread/)
  assert.match(composer, /<ComposerGroupMentions chips=\{mentionState\.chips\} onRemove=\{removeMention\} \/>/)
  assert.match(composer, /tr\('Selected bots'\)/)
  assert.match(composer, /tr\('Only sent to selected bots'\)/)
})

test('prefix-overlapping English and CJK member names do not misattribute or delete longer mentions', () => {
  const bo = localBot('bot-bo', 'Bo')
  const boLin = localBot('bot-bo-lin', 'Bo Lin')
  const englishMembers = [bo, boLin]

  const boLinState = resolveGroupMentionState('@Bo Lin check', englishMembers)
  assert.deepEqual(boLinState.mentions, ['bot-bo-lin'])
  assert.equal(boLinState.directed, true)
  assert.equal(removeMemberMention('@Bo Lin check', bo, englishMembers), '@Bo Lin check')
  assert.equal(removeMemberMention('@Bo Lin check', boLin, englishMembers), 'check')

  const bothDraft = '@Bo Lin and @Bo check'
  assert.deepEqual(resolveGroupMentionState(bothDraft, englishMembers).mentions, ['bot-bo-lin', 'bot-bo'])
  assert.equal(removeMemberMention(bothDraft, bo, englishMembers), '@Bo Lin and check')
  assert.equal(removeMemberMention(bothDraft, boLin, englishMembers), 'and @Bo check')

  const devShort = localBot('bot-dev-short', '开发')
  const devHelper = localBot('bot-dev-helper', '开发助手')
  const cjkMembers = [devShort, devHelper]

  const cjkState = resolveGroupMentionState('@开发助手 看看', cjkMembers)
  assert.deepEqual(cjkState.mentions, ['bot-dev-helper'])
  assert.equal(cjkState.directed, true)
  assert.equal(removeMemberMention('@开发助手 看看', devShort, cjkMembers), '@开发助手 看看')
  assert.equal(removeMemberMention('@开发助手 看看', devHelper, cjkMembers), '看看')
})

test('hyphenated identifiers, remote host suffixes, and hyphenated @file names do not false-trigger mentions or @all', () => {
  const dev = localBot('bot-dev', 'dev')
  const macChief = remoteBot('chief', 'mac', 'Chief')
  const ada = localBot('bot-ada', 'Ada')
  const members = [dev, macChief, ada]

  // @dev-ops check must not match bot `dev`.
  assert.deepEqual(resolveGroupMentionState('@dev-ops check', members), {
    chips: [],
    mentions: [],
    directed: false,
  })
  assert.equal(removeMemberMention('@dev-ops check', dev, members), '@dev-ops check')

  // @chief@mac-pro check must not match remote bot `chief@mac`.
  assert.deepEqual(resolveGroupMentionState('@chief@mac-pro check', members), {
    chips: [],
    mentions: [],
    directed: false,
  })
  assert.equal(removeMemberMention('@chief@mac-pro check', macChief, members), '@chief@mac-pro check')

  // review @ada-notes.md must not match `Ada`.
  assert.deepEqual(resolveGroupMentionState('review @ada-notes.md', members), {
    chips: [],
    mentions: [],
    directed: false,
  })
  assert.equal(removeMemberMention('review @ada-notes.md', ada, members), 'review @ada-notes.md')

  // check @all-docs.md @Ada must not treat @all-docs.md as @all broadcast; still selects Ada.
  const mixed = resolveGroupMentionState('check @all-docs.md @Ada', members)
  assert.deepEqual(mixed.mentions, ['bot-ada'])
  assert.equal(mixed.directed, true)
  assert.equal(removeMemberMention('check @all-docs.md @Ada', ada, members), 'check @all-docs.md')
})

import assert from 'node:assert/strict'
import { test } from 'node:test'
import { normalizeBot } from '../../../shared/models.ts'
import { splitInlineBotMentions } from './bot-mentions.ts'

test('splitInlineBotMentions matches bots with distinct handles, prefix overlap safety, and ignores emails or paths', () => {
  const alpha = normalizeBot({ id: 'b1', name: 'Engineer', avatarColor: 'orange' })
  const alphaPro = normalizeBot({ id: 'b2', name: 'EngineerPro', avatarColor: 'blue' })
  const cjk = normalizeBot({ id: 'b3', name: '审计官', avatarColor: 'green' })
  const group = normalizeBot({ id: 'g1', kind: 'group', name: 'Team', members: ['b1', 'b2'] })
  const bots = [alpha, alphaPro, cjk, group]

  const mixed = splitInlineBotMentions('Ask @EngineerPro and @Engineer, then ping @审计官。mail a@Engineer.com @src/foo.ts @Team', bots)
  assert.deepEqual(
    mixed.map((seg) => (seg.kind === 'text' ? seg.text : `mention:${seg.bot.id}:${seg.label}`)),
    [
      'Ask ',
      'mention:b2:EngineerPro',
      ' and ',
      'mention:b1:Engineer',
      ', then ping ',
      'mention:b3:审计官',
      '。mail a@Engineer.com @src/foo.ts @Team',
    ],
  )
})

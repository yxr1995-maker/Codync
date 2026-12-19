import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

const source = readFileSync(new URL('./ConversationLinkRow.tsx', import.meta.url), 'utf8')

test('a conversation row resolves its peer from members and opens the conversation id', () => {
  assert.match(source, /const peerId = conversation\?\.members\.find\(\(member\) => member !== entries\[0\]!\.botId\)/)
  assert.match(source, /peerId \? conversationPeer\(store, peerId\) : null/)
  assert.match(source, /return store\.remoteMember\(peerId\)\?\.bot \?\? null/)
  assert.match(source, /open\(id\)/)
  assert.doesNotMatch(source, /if \(conversation\) open\(conversation\.id\)/)
})

import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import type { Bot } from '../../../shared/models.ts'
import { conversationPeer, type PeerLookup } from './conversation-peer.ts'

const bot = (id: string, name = id): Bot => ({ id, name } as Bot)

/** A store as the row sees it: this computer's bots, and the remote members it was told of. */
function lookup(local: Bot[], remote: Bot[] = []): PeerLookup {
  const remoteById = new Map(remote.map((b) => [b.id, b]))
  return {
    bots: new Map(local.map((b) => [b.id, b])),
    remoteMember: (id) => {
      const found = remoteById.get(id)
      return found ? { bot: found } : null
    },
  }
}

test('a conversation peer on this computer is its own bot', () => {
  const local = bot('chief')
  assert.equal(conversationPeer(lookup([local]), 'chief'), local)
})

test("a remote conversation falls back to its stored peer when the remote id isn't in members", () => {
  const remote = bot('chief@oracle-sj-node', 'Chief')
  assert.equal(conversationPeer(lookup([], [remote]), 'chief@oracle-sj-node'), remote)
})

test("this computer's bot wins over a remote entry of the same id", () => {
  const local = bot('dex', 'Dex here')
  const remote = bot('dex', 'Dex elsewhere')
  assert.equal(conversationPeer(lookup([local], [remote]), 'dex'), local)
})

test('a peer nobody knows is no bot, and the row still shows the conversation name', () => {
  assert.equal(conversationPeer(lookup([]), 'gone@somewhere'), null)
})

// A row's click cannot be exercised without a DOM here (the renderer has no DOM test environment), so the wiring
// that opens the conversation by the id it names is held by its source: the row used to open it only when this
// computer had the group, which is never true for a peer on another computer.
test('the row opens the conversation it names, found locally or not', () => {
  const source = readFileSync(new URL('./ConversationLinkRow.tsx', import.meta.url), 'utf8')
  assert.match(source, /const \{ id, name \} = links\.at\(-1\)!/)
  assert.match(source, /conversationPeer\(store, peerId\)/)
  assert.match(source, /conversation\?\.conversation\?\.peer \? conversationPeer\(store, conversation\.conversation\.peer\.id\)/)
  assert.match(source, /open\(id\)/)
  assert.doesNotMatch(source, /if \(conversation\) open\(conversation\.id\)/)
})

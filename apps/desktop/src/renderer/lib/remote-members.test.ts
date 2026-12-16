import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { NetworkView } from '../../shared/network.ts'
import { parseRemoteAddress, remoteAddress, remoteAvatarStyle, remoteDirectory, resolveRemoteMember } from './remote-members.ts'

function networkView(multi = false): NetworkView {
  return {
    joined: true,
    assistants: false,
    assistantsAvailable: false,
    networks: [
      {
        id: 'home',
        name: 'home',
        computer: 'macbook-pro',
        role: 'owner',
        canInvite: true,
        canRecover: false,
        connector: 'private',
        rules: [],
        computers: [
          {
            name: 'macbook-pro',
            role: 'owner',
            me: true,
            online: true,
            agents: [{ id: 'local', name: 'Local', kind: 'codync' }],
            canRemove: false,
            canPromote: false,
          },
          {
            name: 'oracle-sj-node',
            role: 'member',
            me: false,
            online: true,
            agents: [
              { id: 'chief', name: 'Chief', kind: 'codync' },
              { id: 'codex-t1', name: 'Codex Session', kind: 'codex' },
            ],
            canRemove: true,
            canPromote: true,
          },
        ],
      },
      ...(multi
        ? [
            {
              id: 'work',
              name: 'work',
              computer: 'macbook-pro',
              role: 'member' as const,
              canInvite: false,
              canRecover: true,
              connector: 'private',
              rules: [],
              computers: [
                {
                  name: 'build-box',
                  role: 'owner' as const,
                  me: false,
                  online: false,
                  agents: [{ id: 'qa', name: 'QA Bot' }],
                  canRemove: false,
                  canPromote: false,
                },
              ],
            },
          ]
        : []),
    ],
  }
}

test('parseRemoteAddress accepts peer addresses and rejects bare @cloud or invalid tokens', () => {
  assert.deepEqual(parseRemoteAddress('chief@oracle-sj-node'), { agent: 'chief', computer: 'oracle-sj-node', network: undefined })
  assert.deepEqual(parseRemoteAddress('qa@cloud.work'), { agent: 'qa', computer: 'cloud', network: 'work' })
  assert.equal(parseRemoteAddress('assistant@cloud'), null)
  assert.equal(parseRemoteAddress('local-uuid'), null)
  assert.equal(parseRemoteAddress('bad address@desk'), null)
  assert.equal(parseRemoteAddress('agent@desk.'), null)
  assert.equal(parseRemoteAddress('foo@bar@desk'), null)
  assert.equal(parseRemoteAddress('foo@@desk'), null)
})

test('remoteAddress qualifies with network when multiple networks exist or computer is named cloud', () => {
  assert.equal(remoteAddress('chief', 'oracle-sj-node', 'home', false), 'chief@oracle-sj-node')
  assert.equal(remoteAddress('chief', 'oracle-sj-node', 'home', true), 'chief@oracle-sj-node.home')
  assert.equal(remoteAddress('lead', 'cloud', 'home', false), 'lead@cloud.home')
})

test('remoteDirectory excludes local machine and non-codync sessions', () => {
  const single = remoteDirectory(networkView(false))
  assert.deepEqual(
    single.map((r) => ({ id: r.id, name: r.name, computer: r.computer, online: r.online })),
    [{ id: 'chief@oracle-sj-node', name: 'Chief', computer: 'oracle-sj-node', online: true }],
  )

  const multi = remoteDirectory(networkView(true))
  assert.deepEqual(
    multi.map((r) => ({ id: r.id, computer: r.computer, online: r.online })),
    [
      { id: 'chief@oracle-sj-node.home', computer: 'oracle-sj-node.home', online: true },
      { id: 'qa@build-box.work', computer: 'build-box.work', online: false },
    ],
  )
})

test('resolveRemoteMember resolves directory display name and falls back when offline', () => {
  const net = networkView(false)
  const hit = resolveRemoteMember('Chief@Oracle-Sj-Node', net)
  assert.ok(hit)
  assert.equal(hit.name, 'Chief')
  assert.equal(hit.computer, 'oracle-sj-node')
  assert.equal(hit.online, true)
  assert.equal(hit.bot.fastModeSupport, 'unsupported')

  const fallback = resolveRemoteMember('worker@offline-box', net)
  assert.ok(fallback)
  assert.equal(fallback.name, 'worker')
  assert.equal(fallback.computer, 'offline-box')
  assert.equal(fallback.online, false)
  assert.deepEqual(remoteAvatarStyle('Chief@Oracle-Sj-Node'), remoteAvatarStyle('chief@oracle-sj-node'))
})

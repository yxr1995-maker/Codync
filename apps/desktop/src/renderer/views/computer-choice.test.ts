import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { NetworkView } from '../../shared/network.ts'
import { computerChoice, deploymentChoice, firstAmong, type DeploymentTarget } from './computer-choice.ts'

const a = { computer: { id: 'a' }, hostName: 'A' }
const b = { computer: { id: 'b' }, hostName: 'B' }
const c = { computer: { id: 'c' }, hostName: 'C' }

const networkView: NetworkView = {
  joined: true,
  assistants: false,
  assistantsAvailable: false,
  networks: [
    {
      id: 'net-1',
      name: 'home',
      computer: 'A',
      role: 'owner',
      canInvite: true,
      canRecover: true,
      connector: 'private',
      computers: [
        { name: 'A', role: 'owner', me: true, online: true, agents: [], canRemove: false, canPromote: false },
        { name: 'sj-node', role: 'member', me: false, online: true, agents: [], canRemove: false, canPromote: false },
        { name: 'sleepy', role: 'member', me: false, online: false, agents: [], canRemove: false, canPromote: false },
      ],
      rules: [],
    },
  ],
}

test('one computer has no menu; two list both, the shown one picked', () => {
  assert.equal(computerChoice([a], 'a', () => {}), null)
  const choice = computerChoice([a, b], 'b', () => {})
  assert.deepEqual(choice?.options, [{ id: 'a', label: 'A' }, { id: 'b', label: 'B' }])
  assert.equal(choice?.selection, 'b')
})

test('the computer asked for shows while it is offered, else the next preferred, else any', () => {
  assert.equal(firstAmong([a, b], [b, a]), b)
  assert.equal(firstAmong([a], [b, null, a]), a)
  assert.equal(firstAmong([a, b], [c, undefined]), a)
  assert.equal(firstAmong([], [a]), null)
})

test('deploymentChoice hides when only local host exists and lists online network peers when available', () => {
  assert.equal(deploymentChoice([a], null, 'store:a', () => {}), null)

  const picked: DeploymentTarget[] = []
  const choice = deploymentChoice([a], networkView, 'store:a', (t) => picked.push(t))
  assert.ok(choice)
  assert.deepEqual(
    choice.options.map((o) => ({ id: o.id, label: o.label })),
    [
      { id: 'store:a', label: 'A' },
      { id: 'network:sj-node', label: 'sj-node' },
    ],
  )
  assert.equal(choice.selection, 'store:a')
  assert.deepEqual(choice.selectedTarget, { kind: 'store', computerId: 'a' })

  choice.onChange('network:sj-node')
  assert.deepEqual(picked, [{ kind: 'network', targetHost: 'sj-node' }])
})

test('deploymentChoice qualifies multi-network peers and distinguishes SSH store name collisions', () => {
  const multiNet: NetworkView = {
    ...networkView,
    networks: [
      networkView.networks[0]!,
      {
        ...networkView.networks[0]!,
        id: 'net-2',
        name: 'work',
        computers: [
          { name: 'sj-node', role: 'member', me: false, online: true, agents: [], canRemove: false, canPromote: false },
        ],
      },
    ],
  }
  const choice = deploymentChoice([a, { computer: { id: 'sj' }, hostName: 'sj-node.home' }], multiNet, 'network:sj-node.work', () => {})
  assert.ok(choice)
  assert.deepEqual(
    choice.options.map((o) => ({ id: o.id, label: o.label })),
    [
      { id: 'store:a', label: 'A' },
      { id: 'store:sj', label: 'sj-node.home' },
      { id: 'network:sj-node.home', label: 'sj-node.home (Network)' },
      { id: 'network:sj-node.work', label: 'sj-node.work' },
    ],
  )
  assert.deepEqual(choice.selectedTarget, { kind: 'network', targetHost: 'sj-node.work' })
})

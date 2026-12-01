import assert from 'node:assert/strict'
import { test } from 'node:test'
import { normalizeBot } from '../../../shared/models.ts'
import {
  REMOTE_WORKSPACE_ACCESS_OPTIONS,
  REMOTE_WORKSPACE_WRITE_WARNING,
  buildGroupWorkspaceDraftFields,
  initialGroupWorkspace,
  nextAccessForPickedWorkspace,
} from './group-workspace.ts'

test('group workspace initial state reflects saved folder and access level', () => {
  const empty = normalizeBot({ id: 'g1', kind: 'group', members: ['a', 'b'] })
  assert.deepEqual(initialGroupWorkspace(empty), { workspace: null, access: 'off' })

  const boundDefault = normalizeBot({ id: 'g2', kind: 'group', members: ['a', 'b@mac'], projects: ['/tmp/repo'] })
  assert.deepEqual(initialGroupWorkspace(boundDefault), { workspace: '/tmp/repo', access: 'readOnly' })

  const boundReadWrite = normalizeBot({
    id: 'g3',
    kind: 'group',
    members: ['a', 'b@mac'],
    projects: ['/tmp/repo'],
    remoteWorkspaceAccess: 'readWrite',
  })
  assert.deepEqual(initialGroupWorkspace(boundReadWrite), { workspace: '/tmp/repo', access: 'readWrite' })
})

test('picking a folder promotes off to readOnly and preserves explicit modes', () => {
  assert.equal(nextAccessForPickedWorkspace('off'), 'readOnly')
  assert.equal(nextAccessForPickedWorkspace('readOnly'), 'readOnly')
  assert.equal(nextAccessForPickedWorkspace('readWrite'), 'readWrite')
})

test('clearing the group workspace resets projects to empty and access to off', () => {
  assert.deepEqual(buildGroupWorkspaceDraftFields(null, 'readWrite'), {
    projects: [],
    remoteWorkspaceAccess: 'off',
  })
  assert.deepEqual(buildGroupWorkspaceDraftFields('/tmp/repo', 'readWrite'), {
    projects: ['/tmp/repo'],
    remoteWorkspaceAccess: 'readWrite',
  })
})

test('remote workspace access exposes 3-way options and write warning', () => {
  assert.deepEqual(
    REMOTE_WORKSPACE_ACCESS_OPTIONS.map((o) => o.id),
    ['off', 'readOnly', 'readWrite'],
  )
  assert.match(REMOTE_WORKSPACE_WRITE_WARNING, /modify and delete files/i)
})

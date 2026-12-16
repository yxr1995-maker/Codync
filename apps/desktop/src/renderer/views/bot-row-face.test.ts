import assert from 'node:assert/strict'
import { test } from 'node:test'
import { normalizeBot } from '../../shared/models.ts'
import { rowFace } from './bot-row-face.ts'

const registryOf = (backend: string) => `${backend}-reg`

test('group custom avatar overrides agent-portrait cluster and falls back cleanly when unset or invalid', () => {
  const m1 = normalizeBot({ id: 'm1', name: 'Alice', backend: 'claude' })
  const m2 = normalizeBot({ id: 'm2', name: 'Bob', backend: 'codex' })
  const members = [m1, m2]

  const baseGroup = normalizeBot({ id: 'g1', kind: 'group', name: 'Squad', members: ['m1', 'm2'] })
  assert.deepEqual(rowFace(baseGroup, members, registryOf, null, false), { kind: 'character' })
  assert.deepEqual(rowFace(baseGroup, members, registryOf, null, true), {
    kind: 'groupPictures',
    registries: ['claude-reg', 'codex-reg'],
  })

  const withCustom = {
    ...baseGroup,
    customIcon: { dataUrl: 'data:image/png;base64,iVBORw0KGgo=', tinted: false },
  }
  assert.deepEqual(rowFace(withCustom, members, registryOf, null, true), { kind: 'character' })
  assert.deepEqual(rowFace(withCustom, members, registryOf, null, false), { kind: 'character' })

  const withUnsafeCustom = {
    ...baseGroup,
    customIcon: { dataUrl: 'data:image/svg+xml,<svg/>', tinted: false },
  }
  assert.deepEqual(rowFace(withUnsafeCustom, members, registryOf, null, true), {
    kind: 'groupPictures',
    registries: ['claude-reg', 'codex-reg'],
  })
})

test('single bot rowFace keeps portrait, badge, and character modes unchanged', () => {
  const bot = normalizeBot({ id: 'b1', name: 'Solo', backend: 'claude' })
  assert.deepEqual(rowFace(bot, [], registryOf, null, false), { kind: 'character' })
  assert.deepEqual(rowFace(bot, [], registryOf, 'claude', false), { kind: 'badge', registry: 'claude-reg' })
  assert.deepEqual(rowFace(bot, [], registryOf, 'claude', true), { kind: 'picture', registry: 'claude-reg' })
})

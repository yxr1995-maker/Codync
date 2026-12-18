import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'
import { registerHooks } from 'node:module'
import { test } from 'node:test'
import ts from 'typescript'
import { isUnknownMethodError } from './host-error.ts'
import {
  DEFAULT_ROTATION_COOLDOWN_MS,
  activeRotationTarget,
  addRotationProfile,
  cooldownPickerOptions,
  defaultRotationConfig,
  effectiveRotationOrder,
  formatRemainingCooldown,
  moveRotationProfile,
  parseBotRotationStatus,
  removeRotationProfile,
  rotationReasonLabel,
  sameEngineSteps,
  shouldShowRotationControls,
  statusMatchesTarget,
  unavailableRotationProfiles,
  unselectedRotationProfiles,
  type BotRotationStatus,
} from './rotation.ts'
import type { HostTransport } from '../renderer/client/host-client.ts'

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@shared/')) {
      return nextResolve(new URL(`./${specifier.slice(8)}.ts`, import.meta.url).href, context)
    }
    if (specifier.startsWith('.') && context.parentURL && !/\.[a-z]+$/.test(specifier)) {
      const url = new URL(`${specifier}.ts`, context.parentURL)
      if (existsSync(url)) return nextResolve(url.href, context)
    }
    return nextResolve(specifier, context)
  },
  load(url, context, nextLoad) {
    if (url.endsWith('.ts')) {
      return {
        format: 'module',
        shortCircuit: true,
        source: ts.transpileModule(readFileSync(new URL(url), 'utf8'), {
          compilerOptions: { target: ts.ScriptTarget.ESNext, module: ts.ModuleKind.ESNext },
        }).outputText,
      }
    }
    return nextLoad(url, context)
  },
})

function sampleStatus(overrides: Partial<BotRotationStatus> = {}): BotRotationStatus {
  return {
    botId: 'b1',
    backend: 'claude',
    loginProfile: 'p1',
    config: defaultRotationConfig(),
    availableProfiles: [
      { id: '', name: 'Default', kind: 'default', signedIn: true, delegated: false, usable: true },
      { id: 'p1', name: 'Work', kind: 'account', signedIn: true, delegated: false, usable: true },
      { id: 'p2', name: 'Personal', kind: 'account', signedIn: false, delegated: false, usable: false },
      { id: 'p3', name: 'Cloud OAuth', kind: 'account', signedIn: true, delegated: true, usable: false },
      { id: 'k1', name: 'Anthropic Key', kind: 'apiKey', signedIn: true, delegated: false, usable: true },
    ],
    steps: [
      { step: 0, agent: 'claude', loginProfile: 'p1', label: 'Claude Code (Work)', sameEngine: true, resting: false, reason: null, until: null, resetsAt: null },
      { step: 1, agent: 'claude', loginProfile: 'k1', label: 'Claude Code (Anthropic Key)', sameEngine: true, resting: true, reason: 'usageLimit', until: 200_000, resetsAt: 200_000 },
      { step: 2, agent: 'codex', loginProfile: null, label: 'Codex', sameEngine: false, resting: false, reason: null, until: null, resetsAt: null },
    ],
    ...overrides,
  }
}

test('defaultRotationConfig and parseBotRotationStatus validate and normalize host payloads', () => {
  assert.deepEqual(defaultRotationConfig(), {
    enabled: true,
    profiles: [],
    cooldownMs: DEFAULT_ROTATION_COOLDOWN_MS,
    explicit: false,
  })

  const raw = {
    botId: 'b1',
    backend: 'claude',
    loginProfile: null,
    config: { enabled: true, profiles: ['p1', '', 'p1'], cooldownMs: 1_800_000, explicit: true },
    availableProfiles: [
      { id: '', name: 'Default', kind: 'default', signedIn: true, delegated: false, usable: true },
      { id: 'p1', name: 'Work', kind: 'account', signedIn: true, delegated: false, usable: true },
    ],
    steps: [
      { step: 0, agent: 'claude', loginProfile: null, label: 'Claude Code', sameEngine: true, resting: false, reason: null, until: null, resetsAt: null },
    ],
  }
  const parsed = parseBotRotationStatus(raw)
  assert.ok(parsed)
  assert.deepEqual(parsed.config.profiles, ['p1', ''])
  assert.equal(parsed.loginProfile, null)

  assert.equal(parseBotRotationStatus(null), null)
  assert.equal(parseBotRotationStatus({ ...raw, config: { enabled: 'yes', profiles: [], cooldownMs: 60_000, explicit: false } }), null)
  assert.equal(parseBotRotationStatus({ ...raw, availableProfiles: [{ id: 'x', name: 'X', kind: 'bogus', signedIn: true, delegated: false, usable: true }] }), null)
  assert.equal(parseBotRotationStatus({ ...raw, steps: [{ step: '0' }] }), null)
})

test('profile order list helpers move, add, remove, and resolve auto/custom order', () => {
  assert.deepEqual(moveRotationProfile(['a', 'b', 'c'], 0, 1), ['b', 'a', 'c'])
  assert.deepEqual(moveRotationProfile(['a', 'b', 'c'], 2, -1), ['a', 'c', 'b'])
  assert.deepEqual(moveRotationProfile(['a', 'b', 'c'], 0, -1), ['a', 'b', 'c'])
  assert.deepEqual(moveRotationProfile(['a', 'b', 'c'], 5, 1), ['a', 'b', 'c'])
  assert.deepEqual(addRotationProfile(['a', 'b'], 'c'), ['a', 'b', 'c'])
  assert.deepEqual(addRotationProfile(['a', 'b'], 'a'), ['a', 'b'])
  assert.deepEqual(removeRotationProfile(['a', 'b', 'c'], 'b'), ['a', 'c'])

  const auto = sampleStatus()
  assert.deepEqual(effectiveRotationOrder(auto), ['p1', 'k1'])
  assert.deepEqual(unavailableRotationProfiles(auto).map((p) => p.id), ['p2', 'p3'])
  assert.deepEqual(unselectedRotationProfiles(auto), [])

  const autoDefaultPrimary = sampleStatus({
    loginProfile: null,
    steps: [
      { step: 0, agent: 'claude', loginProfile: null, label: 'Claude Code', sameEngine: true, resting: false, reason: null, until: null, resetsAt: null },
      { step: 1, agent: 'claude', loginProfile: 'p1', label: 'Claude Code (Work)', sameEngine: true, resting: false, reason: null, until: null, resetsAt: null },
      { step: 2, agent: 'claude', loginProfile: 'k1', label: 'Claude Code (Anthropic Key)', sameEngine: true, resting: false, reason: null, until: null, resetsAt: null },
      { step: 3, agent: 'codex', loginProfile: null, label: 'Codex', sameEngine: false, resting: false, reason: null, until: null, resetsAt: null },
    ],
  })
  assert.deepEqual(effectiveRotationOrder(autoDefaultPrimary), ['', 'p1', 'k1'])

  const custom = sampleStatus({
    config: { enabled: true, profiles: ['k1', 'missing', 'p3', 'k1', ''], cooldownMs: 900_000, explicit: true },
  })
  assert.deepEqual(effectiveRotationOrder(custom), ['k1', 'p3', ''])
  assert.deepEqual(unavailableRotationProfiles(custom).map((p) => p.id), ['p2'])
  assert.deepEqual(unselectedRotationProfiles(custom).map((p) => p.id), ['p1', 'p2'])
})

test('activeRotationTarget and statusMatchesTarget isolate bot switches and unsaved draft edits', () => {
  const b1 = { id: 'b1', backend: 'claude', loginProfile: 'p1', kind: 'agent' }
  const b2 = { id: 'b2', backend: 'claude', loginProfile: 'p1', kind: 'agent' }
  const b1Status = sampleStatus({ botId: 'b1', backend: 'claude', loginProfile: 'p1' })

  const targetB1 = activeRotationTarget(b1, 'claude', 'p1')
  assert.deepEqual(targetB1, { botId: 'b1', backend: 'claude', loginProfile: 'p1' })
  assert.equal(statusMatchesTarget(b1Status, targetB1), true)

  // Switching to another bot immediately rejects stale b1 status.
  const targetB2 = activeRotationTarget(b2, 'claude', 'p1')
  assert.deepEqual(targetB2, { botId: 'b2', backend: 'claude', loginProfile: 'p1' })
  assert.equal(statusMatchesTarget(b1Status, targetB2), false)

  // Unsaved draft backend or loginProfile change produces an inactive target and hides stale status.
  const changedBackend = activeRotationTarget(b1, 'codex', 'p1')
  assert.deepEqual(changedBackend, { botId: null, backend: null, loginProfile: null })
  assert.equal(statusMatchesTarget(b1Status, changedBackend), false)

  const changedProfile = activeRotationTarget(b1, 'claude', 'p2')
  assert.deepEqual(changedProfile, { botId: null, backend: null, loginProfile: null })
  assert.equal(statusMatchesTarget(b1Status, changedProfile), false)

  const changedToDefault = activeRotationTarget(b1, 'claude', null)
  assert.deepEqual(changedToDefault, { botId: null, backend: null, loginProfile: null })
  assert.equal(statusMatchesTarget(b1Status, changedToDefault), false)

  // Group bots never activate rotation controls.
  const groupTarget = activeRotationTarget({ id: 'g1', backend: '', loginProfile: null, kind: 'group' }, '', null)
  assert.deepEqual(groupTarget, { botId: null, backend: null, loginProfile: null })
})

test('shouldShowRotationControls and sameEngineSteps follow profile counts and explicit state', () => {
  assert.equal(shouldShowRotationControls(null), 'hidden')
  assert.equal(shouldShowRotationControls(sampleStatus({ availableProfiles: [] })), 'hidden')
  assert.equal(
    shouldShowRotationControls(sampleStatus({
      availableProfiles: [{ id: '', name: 'Default', kind: 'default', signedIn: true, delegated: false, usable: true }],
    })),
    'compact',
  )
  assert.equal(
    shouldShowRotationControls(sampleStatus({
      availableProfiles: [{ id: '', name: 'Default', kind: 'default', signedIn: true, delegated: false, usable: true }],
      config: { enabled: false, profiles: [], cooldownMs: DEFAULT_ROTATION_COOLDOWN_MS, explicit: true },
    })),
    'full',
  )
  assert.equal(shouldShowRotationControls(sampleStatus()), 'full')
  assert.deepEqual(sameEngineSteps(sampleStatus()).map((s) => s.loginProfile), ['p1', 'k1'])
})

test('cooldown formatting, reason labels, and picker options handle rollovers and custom durations', () => {
  const now = 1_000_000
  assert.deepEqual(formatRemainingCooldown(now + 10_000, now), { key: 'Under 1 min left', values: {} })
  assert.deepEqual(formatRemainingCooldown(now - 5_000, now), { key: 'Under 1 min left', values: {} })
  assert.deepEqual(formatRemainingCooldown(now + 15 * 60_000, now), { key: '{minutes}m left', values: { minutes: '15' } })
  assert.deepEqual(formatRemainingCooldown(now + 59 * 60_000 + 30_000, now), { key: '{hours}h left', values: { hours: '1' } })
  assert.deepEqual(formatRemainingCooldown(now + 60 * 60_000, now), { key: '{hours}h left', values: { hours: '1' } })
  assert.deepEqual(formatRemainingCooldown(now + 119 * 60_000 + 30_000, now), { key: '{hours}h left', values: { hours: '2' } })
  assert.deepEqual(formatRemainingCooldown(now + 95 * 60_000, now), { key: '{hours}h {minutes}m left', values: { hours: '1', minutes: '35' } })

  assert.equal(rotationReasonLabel('usageLimit'), 'Usage limit')
  assert.equal(rotationReasonLabel('rateLimited'), 'Rate limited')
  assert.equal(rotationReasonLabel('overloaded'), 'Overloaded')
  assert.equal(rotationReasonLabel('outOfCredits'), 'Out of credits')
  assert.equal(rotationReasonLabel('signedOut'), 'Signed out')
  assert.equal(rotationReasonLabel('notStarting'), 'Not starting')
  assert.equal(rotationReasonLabel('modelMissing'), 'Model missing')
  assert.equal(rotationReasonLabel('modeMissing'), 'Mode missing')
  assert.equal(rotationReasonLabel('emptyReply'), 'Empty reply')
  assert.equal(rotationReasonLabel(null), 'Cooling down')

  const presetOpts = cooldownPickerOptions(3_600_000, (m) => `${m} min`)
  assert.deepEqual(presetOpts.map((o) => o.id), [900_000, 1_800_000, 3_600_000, 7_200_000])

  const customOpts = cooldownPickerOptions(2_700_000, (m) => `${m} min`)
  assert.deepEqual(customOpts.map((o) => [o.id, o.label]), [
    [900_000, '15 min'],
    [1_800_000, '30 min'],
    [2_700_000, '45 min'],
    [3_600_000, '1 hour'],
    [7_200_000, '2 hours'],
  ])
})

test('HostClient.botRotationStatus and setBotRotation invoke expected RPCs and degrade cleanly on unknown method', async () => {
  const { HostClient, HostError } = await import('../renderer/client/host-client.ts')
  const calls: { method: string; body: unknown }[] = []
  const transport: HostTransport = {
    async call(method, body) {
      calls.push({ method, body })
      if (method === 'botRotationStatus') return sampleStatus()
      if (method === 'setBotRotation') {
        const payload = body as { botId: string; enabled: boolean; profiles?: string[]; cooldownMs?: number }
        return sampleStatus({
          config: {
            enabled: payload.enabled,
            profiles: payload.profiles ?? [],
            cooldownMs: payload.cooldownMs ?? DEFAULT_ROTATION_COOLDOWN_MS,
            explicit: true,
          },
        })
      }
      throw new HostError(404, 'unknown method')
    },
    stream() {
      return () => {}
    },
  }
  const client = new HostClient(transport)
  const loaded = await client.botRotationStatus('b1')
  assert.equal(loaded?.botId, 'b1')
  const saved = await client.setBotRotation({ botId: 'b1', enabled: false, cooldownMs: 900_000 })
  assert.equal(saved?.config.enabled, false)
  assert.equal(saved?.config.cooldownMs, 900_000)
  assert.deepEqual(calls, [
    { method: 'botRotationStatus', body: { botId: 'b1' } },
    { method: 'setBotRotation', body: { botId: 'b1', enabled: false, cooldownMs: 900_000 } },
  ])

  const oldTransport: HostTransport = {
    async call() {
      throw new HostError(404, 'unknown method')
    },
    stream() {
      return () => {}
    },
  }
  const oldClient = new HostClient(oldTransport)
  await assert.rejects(
    () => oldClient.botRotationStatus('b1'),
    (error: unknown) => isUnknownMethodError(error),
  )
})

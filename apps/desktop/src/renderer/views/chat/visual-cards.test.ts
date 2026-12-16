import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { MAX_CARD_JSON_BYTES } from '../../../shared/visuals.ts'
import {
  extractVisualsFromMarkdown,
  formatPickResponse,
  layoutDiagram,
  parseAndValidateVisualCard,
  pickCardKey,
  resolveEntryVisuals,
  sanitizeVisualUrl,
  submitPickReply,
  visualToPlainText,
  type VisualPickCard,
} from './visual-cards.ts'

test('validates compare card and strips unsafe URL schemes', () => {
  const raw = JSON.stringify({
    version: 1,
    type: 'compare',
    title: 'Runtime Comparison',
    verdict: 'Node 24 starts fastest',
    winner: 0,
    columns: [
      { label: 'Node 24', sub: 'LTS', url: 'https://nodejs.org' },
      { label: 'Unsafe', url: 'javascript:alert(1)' },
      { label: 'Workspace', url: 'codync-preview:docs/bench.md' },
    ],
    rows: [
      { label: 'Cold start', values: ['18 ms', '44 ms', '29 ms'], best: 0, amounts: [18, 44, 29] },
    ],
    note: 'Averaged over 10 runs',
  })
  const card = parseAndValidateVisualCard(raw)
  assert.ok(card && card.type === 'compare')
  assert.equal(card.columns[0]?.url, 'https://nodejs.org')
  assert.equal(card.columns[1]?.url, undefined)
  assert.equal(card.columns[2]?.url, 'codync-preview:docs/bench.md')

  const plain = visualToPlainText(card)
  assert.match(plain, /\*\*Runtime Comparison\*\*/)
  assert.match(plain, /\|  \| Node 24 \(LTS\) ★ \| Unsafe \| Workspace \|/)
  assert.match(plain, /\| Cold start \| 18 ms ★ \| 44 ms \| 29 ms \|/)
})

test('rejects invalid schema, >24 KiB payloads, and diagram dangling edges', () => {
  assert.equal(parseAndValidateVisualCard('{bad json'), null)
  assert.equal(parseAndValidateVisualCard(JSON.stringify({ version: 2, type: 'metrics', title: 'X', stats: [{ label: 'a', value: '1' }] })), null)

  const hugeNote = 'a'.repeat(MAX_CARD_JSON_BYTES + 64)
  assert.equal(
    parseAndValidateVisualCard(JSON.stringify({ version: 1, type: 'metrics', title: 'Big', note: hugeNote, stats: [{ label: 'a', value: '1' }] })),
    null,
  )

  // Dangling edge in diagram
  assert.equal(
    parseAndValidateVisualCard(JSON.stringify({
      version: 1,
      type: 'diagram',
      title: 'Dangling',
      nodes: [{ id: 'a', label: 'A' }],
      edges: [{ from: 'a', to: 'ghost' }],
    })),
    null,
  )

  // Duplicate node ids in diagram
  assert.equal(
    parseAndValidateVisualCard(JSON.stringify({
      version: 1,
      type: 'diagram',
      title: 'Dup',
      nodes: [{ id: 'a', label: 'A' }, { id: 'a', label: 'A2' }],
      edges: [],
    })),
    null,
  )

  // Dangerous URL schemes
  assert.equal(sanitizeVisualUrl('javascript:alert(1)'), undefined)
  assert.equal(sanitizeVisualUrl('data:text/html,<svg onload=alert(1)>'), undefined)
  assert.equal(sanitizeVisualUrl('file:///etc/passwd'), undefined)
  assert.equal(sanitizeVisualUrl('https://codync.dev/docs'), 'https://codync.dev/docs')
})

test('resolveEntryVisuals supports both host-populated visuals and legacy markdown fallback', () => {
  const hostVisual = parseAndValidateVisualCard(JSON.stringify({
    version: 1,
    type: 'metrics',
    title: 'Tests',
    status: { label: 'Green', tone: 'good' },
    stats: [{ label: 'Pass', value: '957' }],
  }))!
  const plain = visualToPlainText(hostVisual)

  // Host visual-only message hides redundant fallback text
  const onlyRes = resolveEntryVisuals({
    data: { text: plain, visuals: [hostVisual], visualFallbackOnly: true },
  })
  assert.equal(onlyRes.cards.length, 1)
  assert.equal(onlyRes.displayText, '')

  // Host mixed prose + visual strips duplicated plain-text fallback
  const mixedHostRes = resolveEntryVisuals({
    data: { text: `All good:\n\n${plain}\n\nNext step ready.`, visuals: [hostVisual] },
  })
  assert.equal(mixedHostRes.cards.length, 1)
  assert.equal(mixedHostRes.displayText, 'All good:\n\nNext step ready.')

  // Legacy 2.55 host message without entry.data.visuals extracts closed codync-visual block
  const legacyText = [
    'Please pick one:',
    '',
    '```codync-visual',
    JSON.stringify({
      version: 1,
      type: 'pick',
      title: 'Target',
      options: [{ id: '1', label: 'Staging' }, { id: '2', label: 'Prod' }],
    }),
    '```',
    '',
    '```codync-visual',
    '{not valid json',
    '```',
  ].join('\n')
  const legacyRes = resolveEntryVisuals({ data: { text: legacyText } })
  assert.equal(legacyRes.cards.length, 1)
  assert.equal(legacyRes.cards[0]?.type, 'pick')
  assert.match(legacyRes.displayText, /Please pick one:/)
  assert.match(legacyRes.displayText, /\{not valid json/)

  // Unclosed fence while streaming stays as markdown text
  const streaming = extractVisualsFromMarkdown('```codync-visual\n{"version":1,"type":"metrics","title":"S"}')
  assert.equal(streaming.visuals.length, 0)
  assert.match(streaming.text, /codync-visual/)
})

test('formatPickResponse assembles single, multi-select, value override, and custom text', () => {
  const card: VisualPickCard = {
    version: 1,
    type: 'pick',
    title: 'Rollout plan',
    multiple: true,
    allowCustom: true,
    options: [
      { id: 'canary', label: 'Canary 10%', value: 'Deploy to canary (10%)' },
      { id: 'metrics', label: 'Watch metrics' },
      { id: 'notify', label: 'Notify team' },
    ],
  }
  assert.equal(formatPickResponse(card, []), '')
  assert.equal(formatPickResponse(card, ['canary']), 'Deploy to canary (10%)')
  assert.equal(
    formatPickResponse(card, ['canary', 'metrics'], 'Hold production until morning'),
    '- Deploy to canary (10%)\n- Watch metrics\n- Hold production until morning',
  )
  assert.equal(formatPickResponse(card, [], 'Custom only'), 'Custom only')
  assert.equal(pickCardKey('e1', 0), 'e1#0')
})

test('layoutDiagram assigns topological layers and routes cycle back-edges via right rail', () => {
  const layout = layoutDiagram(
    [
      { id: 'start', label: 'Start', detail: 'Init' },
      { id: 'check', label: 'Check' },
      { id: 'ship', label: 'Ship' },
    ],
    [
      { from: 'start', to: 'check' },
      { from: 'check', to: 'ship', label: 'pass' },
      { from: 'check', to: 'start', label: 'retry' },
      { from: 'ship', to: 'ship', label: 'loop' },
    ],
    460,
  )
  const byId = new Map(layout.nodes.map((n) => [n.id, n]))
  assert.equal(byId.get('start')?.layer, 0)
  assert.equal(byId.get('check')?.layer, 1)
  assert.equal(byId.get('ship')?.layer, 2)

  const backEdges = layout.edges.filter((e) => e.isBackEdge)
  assert.equal(backEdges.length, 2)
  assert.ok(backEdges[0]!.labelX > byId.get('check')!.x + byId.get('check')!.w)
  assert.ok(layout.width >= 460)
})

test('VisualCard component uses zero dangerouslySetInnerHTML', () => {
  const src = readFileSync(new URL('./VisualCard.tsx', import.meta.url), 'utf8')
  assert.doesNotMatch(src, /dangerouslySetInnerHTML/)
})

test('submitPickReply leaves pick unlocked on send failure/rejection so user can retry, and avoids state updates after unmount', async () => {
  const sendingStates: boolean[] = []
  let locked = false
  let attempt = 0

  // Attempt 1 returns false -> must clear sending without locking
  const first = await submitPickReply(
    'Deploy canary',
    async () => {
      attempt += 1
      return false
    },
    {
      setSending: (next) => sendingStates.push(next),
      markSent: () => {
        locked = true
      },
    },
  )
  assert.equal(first, false)
  assert.equal(attempt, 1)
  assert.equal(locked, false)
  assert.deepEqual(sendingStates, [true, false])

  // Attempt 2 throws -> still unlocked & retryable
  const second = await submitPickReply(
    'Deploy canary',
    async () => {
      attempt += 1
      throw new Error('network down')
    },
    {
      setSending: (next) => sendingStates.push(next),
      markSent: () => {
        locked = true
      },
    },
  )
  assert.equal(second, false)
  assert.equal(attempt, 2)
  assert.equal(locked, false)
  assert.deepEqual(sendingStates, [true, false, true, false])

  // Attempt 3 succeeds -> locks card
  const third = await submitPickReply(
    'Deploy canary',
    async () => {
      attempt += 1
      return true
    },
    {
      setSending: (next) => sendingStates.push(next),
      markSent: () => {
        locked = true
      },
    },
  )
  assert.equal(third, true)
  assert.equal(attempt, 3)
  assert.equal(locked, true)
  assert.deepEqual(sendingStates, [true, false, true, false, true, false])

  // Unmounted before resolution -> does not leak state updates
  let mounted = true
  const unmountedStates: boolean[] = []
  let unmountedLocked = false
  const fourth = await submitPickReply(
    'Deploy canary',
    async () => {
      mounted = false
      return true
    },
    {
      isMounted: () => mounted,
      setSending: (next) => unmountedStates.push(next),
      markSent: () => {
        unmountedLocked = true
      },
    },
  )
  assert.equal(fourth, true)
  assert.deepEqual(unmountedStates, [true])
  assert.equal(unmountedLocked, false)
})

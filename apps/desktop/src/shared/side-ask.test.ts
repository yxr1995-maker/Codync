import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  EMPTY_SIDE_ASK,
  expandSideQuote,
  latestConclusion,
  SIDE_CONTEXT_CHARS,
  SIDE_QUOTE_CHARS,
  sideAskBody,
  sideAskReducer,
  sideContext,
  sideErrorDetail,
  sideErrorKind,
  sideHistory,
  sideQuoteLine,
  sideQuoteOf,
  sideQuoteParam,
  type SideAskState,
} from './side-ask.ts'
import type { Entry } from './models.ts'

function entry(id: string, kind: string, text: string, data: Entry['data'] = {}): Entry {
  return { id, seq: Number(id), botId: 'b1', rev: 1, kind, turn: 1, data: { text, ...data }, createdAt: Number(id), updatedAt: Number(id) }
}

const run = (state: SideAskState, ...actions: Parameters<typeof sideAskReducer>[1][]): SideAskState =>
  actions.reduce((current, action) => sideAskReducer(current, action), state)

test('a side question sees the deliberate conversation, not steps, notices, calls or asides', () => {
  const entries = [
    entry('1', 'user', 'start the release'),
    entry('2', 'tool', 'cargo test'),
    entry('3', 'notice', 'a previous side answer', { side: true }),
    entry('4', 'agent', 'the build is green'),
    entry('5', 'agent', 'said in a call', { call: 'call-1' }),
    entry('6', 'agent', 'a side answer kept apart', { side: true }),
    entry('7', 'user', 'and then?'),
  ]
  assert.deepEqual(sideContext(entries, 'Tester'), [
    { who: 'User', text: 'start the release' },
    { who: 'Tester', text: 'the build is green' },
    { who: 'User', text: 'and then?' },
  ])
  assert.deepEqual(sideContext(entries, 'Tester', 2).map((line) => line.text), ['the build is green', 'and then?'], 'the newest lines')
  assert.deepEqual(sideContext([entry('1', 'user', 'x'.repeat(20))], 'Tester', 24, 8)[0]?.text, 'x'.repeat(8))
})

test('a follow-up carries this side conversation and the main chat snapshot, while the chat entries stay untouched', () => {
  const entries = [entry('1', 'user', 'first request'), entry('2', 'agent', 'first answer')]
  const before = entries.map((item) => ({ ...item, data: { ...item.data } }))
  const state = run(
    EMPTY_SIDE_ASK,
    { type: 'draft', draft: 'what changed?' },
    { type: 'ask', id: 'a', question: 'what changed?' },
    { type: 'answer', id: 'a', answer: 'the build is green' },
    { type: 'draft', draft: 'and the tests?' },
    { type: 'ask', id: 'b', question: 'and the tests?' },
    { type: 'answer', id: 'b', answer: 'they pass' },
  )
  assert.deepEqual(sideHistory(state.turns), [
    { question: 'what changed?', answer: 'the build is green' },
    { question: 'and the tests?', answer: 'they pass' },
  ])
  assert.equal(latestConclusion(state.turns), 'they pass')
  const body = sideAskBody('b1', 'ship it?', sideContext(entries, 'Tester'), state.turns)
  assert.equal(body.question, 'ship it?')
  assert.deepEqual(body.context, [
    { who: 'User', text: 'first request' },
    { who: 'Tester', text: 'first answer' },
  ])
  assert.deepEqual(body.history, sideHistory(state.turns))
  assert.deepEqual(entries, before, 'asking beside the chat leaves the main conversation exactly as it was')
})

test('clear resets the side conversation', () => {
  const state = run(
    EMPTY_SIDE_ASK,
    { type: 'draft', draft: 'why?' },
    { type: 'ask', id: 'a', question: 'why?' },
    { type: 'answer', id: 'a', answer: 'because' },
    { type: 'clear' },
  )
  assert.deepEqual(state, EMPTY_SIDE_ASK)
  assert.equal(latestConclusion(state.turns), null)
})

test('a failed side question classifies host, agent, timeout, unreachable, and HTTP errors cleanly', () => {
  assert.equal(sideErrorKind({ status: 404 }), 'unsupported-host')
  assert.equal(sideErrorKind(new Error("this agent can't run without tools")), 'unsupported-agent')
  assert.equal(sideErrorKind(new Error('Codex has no mode that holds it read only')), 'unsupported-agent')
  assert.equal(sideErrorKind(new Error('Side fallback timed out after 30s')), 'timeout')
  assert.equal(sideErrorKind(new Error('Side fallback endpoint unreachable')), 'unreachable')
  assert.deepEqual(
    sideErrorDetail(new Error('Side fallback returned HTTP 429 (rate_limit_exceeded)')),
    { failure: 'http-error', detail: 'HTTP 429 (rate_limit_exceeded)' },
  )
  assert.equal(sideErrorKind(new Error('offline')), 'failed')
})

test('drop-asking clears stuck in-flight turns without touching finished ones', () => {
  const state = run(
    EMPTY_SIDE_ASK,
    { type: 'ask', id: '1', question: 'done?' },
    { type: 'answer', id: '1', answer: 'yes' },
    { type: 'ask', id: '2', question: 'stuck?' },
    { type: 'drop-asking' },
  )
  assert.equal(state.asking, false)
  assert.deepEqual(state.turns, [{ id: '1', question: 'done?', status: 'done', answer: 'yes' }])
})

test('three follow-ups keep all answers and the newest conclusion, as a multi-turn conversation does', () => {
  const state = run(
    EMPTY_SIDE_ASK,
    { type: 'draft', draft: 'first' },
    { type: 'ask', id: '1', question: 'first' },
    { type: 'answer', id: '1', answer: 'one' },
    { type: 'draft', draft: 'second' },
    { type: 'ask', id: '2', question: 'second' },
    { type: 'answer', id: '2', answer: 'two' },
    { type: 'draft', draft: 'third' },
    { type: 'ask', id: '3', question: 'third' },
    { type: 'answer', id: '3', answer: 'three' },
  )
  assert.deepEqual(state.turns.filter((turn) => turn.status === 'done').map((turn) => (turn.status === 'done' ? turn.answer : '')), ['one', 'two', 'three'])
  assert.equal(state.asking, false)
  assert.equal(latestConclusion(state.turns), 'three')
})

test('a quoted message keeps long multiline errors, expands from entries, and forwards structured params', () => {
  assert.deepEqual(sideQuoteLine({ author: 'user', text: '  why is\nthis slow?  ' }), { who: 'User', text: 'why is this slow?' })
  assert.deepEqual(sideQuoteLine({ author: 'Chief', text: 'the build failed' }), { who: 'Chief', text: 'the build failed' })
  assert.deepEqual(sideQuoteLine({ author: '', text: 'anon' }), { who: 'User', text: 'anon' })
  assert.equal(sideQuoteLine({ author: 'Chief', text: 'x'.repeat(5_000) }).text.length, SIDE_CONTEXT_CHARS)

  const longError = `line 1\n${'detail '.repeat(500)}\nline end`
  const longEntry = entry('9', 'agent', longError, { final: true })
  const built = sideQuoteOf(longEntry)
  assert.equal(built.text.length, Math.min(longError.length, SIDE_QUOTE_CHARS))

  const truncated = { id: '9', author: 'b1', text: longError.slice(0, 500) }
  const expanded = expandSideQuote(truncated, [longEntry])
  assert.ok(expanded && expanded.text.length > 500)
  assert.equal(expandSideQuote({ id: '9', author: 'b1', text: 'line 1', part: true }, [longEntry])?.text, 'line 1')

  const param = sideQuoteParam({ id: '9', author: 'user', text: '  first\nsecond  ' })
  assert.deepEqual(param, { id: '9', author: 'User', text: 'first\nsecond' })
  assert.equal(sideQuoteParam({ id: '9', author: 'user', text: '   ' }), null)

  const withQuote = sideAskBody('b1', 'why?', [], [], param)
  assert.deepEqual(withQuote.quote, param)
})

test('expandSideQuote only expands visible non-removed non-side formal messages', () => {
  const longText = `prefix ${'detail '.repeat(100)}`
  const callerQuote = (id: string) => ({ id, author: 'b1', text: 'prefix' })

  assert.ok(expandSideQuote(callerQuote('1'), [entry('1', 'user', longText)])!.text.length > 'prefix'.length)
  assert.ok(expandSideQuote(callerQuote('2'), [entry('2', 'agent', longText, { final: true })])!.text.length > 'prefix'.length)

  const hiddenOrNonFormal: Entry[] = [
    entry('3', 'thought', longText),
    entry('4', 'notice', longText),
    entry('5', 'agent', longText, { final: false }),
    entry('6', 'agent', longText),
    entry('7', 'user', longText, { removed: true }),
    entry('8', 'agent', longText, { final: true, removed: true }),
    entry('9', 'user', longText, { side: true }),
    entry('10', 'agent', longText, { final: true, side: true }),
  ]
  for (const item of hiddenOrNonFormal) {
    assert.equal(expandSideQuote(callerQuote(item.id), [item])?.text, 'prefix', `${item.kind}:${item.id} must not expand`)
  }
})

import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Entry } from '@shared/models'
import { dedupeFailureNotice, failureNoticeAttribution, failureNoticeText, FAILURE_NOTICE_DEDUPE_MS, hasStructuredGroupTaskFailure } from './failure-notice.ts'


const notice = (id: string, reason: string | undefined, text: string, createdAt: number, data: Record<string, unknown> = {}, seq = createdAt) =>
  ({ id, seq, kind: 'notice', botId: 'bot', createdAt, data: { text, stopReason: reason, ...data } }) as unknown as Entry

test('recognized stop reasons normalize display text; unknown reasons and details stay untouched', () => {
  for (const [reason, text] of Object.entries({
    cancelled: 'The run is over (not Stopped.).',
    max_tokens: 'Output limit happened',
    max_turn_requests: 'Step limit happened',
    refusal: 'It said no',
    error: 'The agent failed: a long provider error',
  })) {
    assert.equal(failureNoticeText(notice('n', reason, text, 0)), {
      cancelled: 'Stopped.',
      max_tokens: 'The agent hit its output limit.',
      max_turn_requests: 'The agent hit its step limit for this turn.',
      refusal: 'The agent declined to continue.',
      error: 'The agent failed.',
    }[reason])
  }
  assert.equal(failureNoticeText(notice('n', 'mystery', 'Original detail', 0)), undefined)
  assert.equal(failureNoticeText({ id: 'n', seq: 0, kind: 'agent', botId: 'bot', createdAt: 0, data: { text: 'x', stopReason: 'error' } } as unknown as Entry), undefined)
})

test('equivalent recognized notices inside two seconds collapse; a different action or later notice stays', () => {
  const first = notice('first', 'error', 'The agent failed: provider A', 1000)
  const duplicate = notice('dup', 'error', 'The agent failed: provider B', 1000 + FAILURE_NOTICE_DEDUPE_MS - 2)
  const withAction = notice('action', 'error', 'The agent failed again', 1000 + 500, { addFallback: true })
  const unknown = notice('unknown', 'mystery', 'Keep me', 1000 + 100)
  const result = dedupeFailureNotice([first, duplicate, withAction, unknown], 1000 + FAILURE_NOTICE_DEDUPE_MS - 1)
  assert.deepEqual(result.entries.map((e) => e.id), ['first', 'action', 'unknown'])
  assert.deepEqual([...result.suppressed], ['dup'])

  const later = notice('later', 'error', 'The agent failed again', 1000 + FAILURE_NOTICE_DEDUPE_MS)
  const afterWindow = dedupeFailureNotice([first, later], 1000 + FAILURE_NOTICE_DEDUPE_MS)
  assert.deepEqual(afterWindow.entries.map((e) => e.id), ['first', 'later'])
  assert.equal(afterWindow.suppressed.size, 0)
})

test('a recognized stop reason without a failure style is still a recognized notice', () => {
  const first = notice('first', 'cancelled', 'Stopped.', 500, { style: 'info' })
  const duplicate = notice('dup', 'cancelled', 'Stopped.', 1200, { style: 'info' })
  const result = dedupeFailureNotice([first, duplicate], 2000)
  assert.deepEqual(result.entries.map((e) => e.id), ['first'])
  assert.deepEqual([...result.suppressed], ['dup'])
})

test('a group failure notice names its bot and task title', () => {
  const tr = (text: string) => text
  const failed = notice('n', 'error', 'The agent failed', 1000, { style: 'error', author: 'ada', task: 't1' })
  const unnamed = notice('u', 'error', 'The agent failed', 1000, { style: 'error' })
  assert.equal(failureNoticeAttribution(failed, tr, 'Ada'), 'Ada · t1')
  assert.equal(failureNoticeAttribution(failed, tr), 'ada · t1')
  const localized: Record<string, string> = { '{name} · {detail}': '{name} — {detail}' }
  assert.equal(failureNoticeAttribution(failed, (text) => localized[text] ?? text, 'Ada'), 'Ada — t1')
  assert.equal(failureNoticeAttribution(unnamed, tr), null)
  assert.equal(failureNoticeAttribution(notice('c', 'cancelled', 'Stopped.', 1000, { style: 'info', author: 'ada' }), tr), null)
})

test('a structured Couldn.t finish card deduplicates the generic group failure notice', () => {
  const card = { id: 'card', seq: 1, kind: 'agent', botId: 'room', createdAt: 1000, data: {
    text: "Couldn't finish: Audit auth", author: 'ada', final: true,
    groupTask: { bot: 'ada', task: 't1', title: 'Audit auth', status: 'failed' },
  } } as unknown as Entry
  const generic = notice('generic', 'error', 'The agent failed: provider error', 1100, { style: 'error', author: 'ada', task: 't1' })
  const otherBot = notice('other', 'error', 'The agent failed', 1100, { style: 'error', author: 'bob', task: 't1' })
  assert.equal(hasStructuredGroupTaskFailure(generic, [card, generic, otherBot]), true)
  assert.equal(hasStructuredGroupTaskFailure(otherBot, [card, generic, otherBot]), false)
  assert.equal(hasStructuredGroupTaskFailure(generic, [generic]), false)
})

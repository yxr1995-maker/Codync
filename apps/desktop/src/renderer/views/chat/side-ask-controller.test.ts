import assert from 'node:assert/strict'
import { test } from 'node:test'
import { createSideAskController, type SideAskExecutePayload } from './side-ask-controller.ts'
import type { SideAskState } from '../../../shared/side-ask.ts'

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

test('controller forwards structured quote anchor on turn 1 and preserves it across follow-up turns', async () => {
  const controller = createSideAskController('comp1:bot1')
  const states: SideAskState[] = []
  controller.attach((s) => states.push(s))

  const calls: SideAskExecutePayload[] = []
  const quote = { id: 'e1', author: 'BotA', text: 'first line\nerror detail', part: false }

  assert.equal(
    controller.ask({
      sessionKey: 'comp1:bot1',
      botId: 'bot1',
      overrideQuestion: 'why did this fail?',
      quote,
      context: [{ who: 'User', text: 'earlier chat' }],
      execute: async (payload) => {
        calls.push(payload)
        return 'Because line 2 threw.'
      },
    }),
    true,
  )

  await new Promise((resolve) => setTimeout(resolve, 0))
  assert.equal(calls.length, 1)
  assert.deepEqual(calls[0]!.quote, quote)
  assert.deepEqual(calls[0]!.history, [])

  // Follow-up inside the panel carries no new quote prop, yet keeps the active anchor and prior turn.
  assert.equal(
    controller.ask({
      sessionKey: 'comp1:bot1',
      botId: 'bot1',
      overrideQuestion: 'how to fix?',
      quote: null,
      context: [{ who: 'User', text: 'earlier chat' }],
      execute: async (payload) => {
        calls.push(payload)
        return 'Add a null check.'
      },
    }),
    true,
  )

  await new Promise((resolve) => setTimeout(resolve, 0))
  assert.equal(calls.length, 2)
  assert.deepEqual(calls[1]!.quote, quote)
  assert.deepEqual(calls[1]!.history, [{ question: 'why did this fail?', answer: 'Because line 2 threw.' }])
  assert.equal(controller.snapshot().turns.length, 2)
  assert.equal(controller.snapshot().asking, false)
})

test('switching bot/session mid-flight bumps seq, drops stale response, and immediately unlocks new chat', async () => {
  const controller = createSideAskController('comp1:botA')
  let latest: SideAskState = controller.snapshot()
  controller.attach((s) => {
    latest = s
  })

  const first = deferred<string>()
  const second = deferred<string>()

  assert.equal(
    controller.ask({
      sessionKey: 'comp1:botA',
      botId: 'botA',
      overrideQuestion: 'question for A',
      quote: { id: 'mA', author: 'BotA', text: 'quote A', part: false },
      context: [{ who: 'User', text: 'chat A' }],
      execute: () => first.promise,
    }),
    true,
  )
  assert.equal(latest.asking, true)

  // Switch to botB while botA is still running.
  controller.switchSession('comp1:botB')
  assert.equal(latest.asking, false)
  assert.equal(latest.turns.length, 0)

  const seenB: SideAskExecutePayload[] = []
  assert.equal(
    controller.ask({
      sessionKey: 'comp1:botB',
      botId: 'botB',
      overrideQuestion: 'question for B',
      context: [{ who: 'User', text: 'chat B' }],
      execute: (payload) => {
        seenB.push(payload)
        return second.promise
      },
    }),
    true,
  )
  assert.equal(seenB.length, 1)
  assert.equal(seenB[0]!.quote, null, 'previous bot quote anchor must never leak into botB')

  // Late response from botA must be completely discarded.
  first.resolve('stale answer from A')
  await new Promise((resolve) => setTimeout(resolve, 0))
  assert.equal(latest.turns.length, 1)
  assert.equal(latest.turns[0]!.question, 'question for B')
  assert.equal(latest.turns[0]!.status, 'asking')

  second.resolve('fresh answer from B')
  await new Promise((resolve) => setTimeout(resolve, 0))
  const finalState = controller.snapshot()
  assert.equal(finalState.asking, false)
  assert.equal(finalState.turns.length, 1)
  const finalTurn = finalState.turns[0]!
  assert.equal(finalTurn.status, 'done')
  if (finalTurn.status === 'done') {
    assert.equal(finalTurn.answer, 'fresh answer from B')
  }
})

test('consecutive failures classify errors cleanly, exclude failed turns from history, and recover on retry', async () => {
  const controller = createSideAskController('comp1:bot1')
  let latest: SideAskState = controller.snapshot()
  controller.attach((s) => {
    latest = s
  })

  const quote = { id: 'e9', author: 'Tester', text: 'stack trace', part: false }
  const seenPayloads: SideAskExecutePayload[] = []
  let attempt = 0
  const execute = async (payload: SideAskExecutePayload) => {
    seenPayloads.push(payload)
    attempt += 1
    if (attempt === 1) throw new Error('Side fallback timed out after 30s')
    if (attempt === 2) throw new Error('Side fallback returned HTTP 429 (rate_limit_exceeded)')
    if (attempt === 3) return '   '
    return 'Recovered after three failures.'
  }

  for (let i = 0; i < 4; i += 1) {
    assert.equal(
      controller.ask({
        sessionKey: 'comp1:bot1',
        botId: 'bot1',
        overrideQuestion: 'explain stack trace',
        quote: i === 0 ? quote : null,
        context: [{ who: 'User', text: 'ctx' }],
        execute,
      }),
      true,
    )
    await new Promise((resolve) => setTimeout(resolve, 0))
    assert.equal(latest.asking, false, `must never remain stuck asking after attempt ${i + 1}`)
  }

  assert.equal(latest.turns.length, 4)
  assert.equal(latest.turns[0]!.status, 'error')
  if (latest.turns[0]!.status === 'error') assert.equal(latest.turns[0]!.error, 'timeout')
  assert.equal(latest.turns[1]!.status, 'error')
  if (latest.turns[1]!.status === 'error') {
    assert.equal(latest.turns[1]!.error, 'http-error')
    assert.equal(latest.turns[1]!.detail, 'HTTP 429 (rate_limit_exceeded)')
  }
  assert.equal(latest.turns[2]!.status, 'error')
  if (latest.turns[2]!.status === 'error') assert.equal(latest.turns[2]!.error, 'failed')
  assert.equal(latest.turns[3]!.status, 'done')
  if (latest.turns[3]!.status === 'done') assert.equal(latest.turns[3]!.answer, 'Recovered after three failures.')

  assert.deepEqual(seenPayloads[3]!.quote, quote, 'quote anchor survives across retries')
  assert.deepEqual(seenPayloads[3]!.history, [], 'failed turns are omitted from follow-up history')
})

test('superseding a stuck in-flight request replaces its spinner and completes cleanly', async () => {
  const controller = createSideAskController('comp1:bot1')
  let latest: SideAskState = controller.snapshot()
  controller.attach((s) => {
    latest = s
  })

  const stuck = deferred<string>()
  const outcomes: string[] = []

  assert.equal(
    controller.ask({
      sessionKey: 'comp1:bot1',
      botId: 'bot1',
      overrideQuestion: 'stuck question',
      context: [],
      execute: () => stuck.promise,
      onTrackAnswered: (o) => outcomes.push(o),
    }),
    true,
  )
  assert.equal(latest.asking, true)

  // Normal concurrent submit while busy is rejected unless supersede is set.
  assert.equal(
    controller.ask({
      sessionKey: 'comp1:bot1',
      botId: 'bot1',
      overrideQuestion: 'blocked',
      context: [],
      execute: async () => 'no',
    }),
    false,
  )

  // Supersede replaces the stuck turn cleanly.
  assert.equal(
    controller.ask({
      sessionKey: 'comp1:bot1',
      botId: 'bot1',
      overrideQuestion: 'fresh question',
      context: [],
      supersede: true,
      execute: async () => 'fresh answer',
      onTrackAnswered: (o) => outcomes.push(o),
    }),
    true,
  )
  await new Promise((resolve) => setTimeout(resolve, 0))
  stuck.resolve('too late')
  await new Promise((resolve) => setTimeout(resolve, 0))

  assert.equal(latest.asking, false)
  assert.equal(latest.turns.length, 1)
  assert.equal(latest.turns[0]!.question, 'fresh question')
  assert.deepEqual(outcomes, ['answered'])
})

test('StrictMode detach then re-attach remains functional while discarding pre-detach responses', async () => {
  const controller = createSideAskController('comp1:bot1')
  let latest: SideAskState = controller.snapshot()
  controller.attach((s) => {
    latest = s
  })
  const stale = deferred<string>()
  controller.ask({
    sessionKey: 'comp1:bot1',
    botId: 'bot1',
    overrideQuestion: 'before remount',
    context: [],
    execute: () => stale.promise,
  })
  controller.detach()
  controller.attach((s) => {
    latest = s
  })
  stale.resolve('late')
  await new Promise((resolve) => setTimeout(resolve, 0))
  assert.equal(latest.asking, false)

  assert.equal(
    controller.ask({
      sessionKey: 'comp1:bot1',
      botId: 'bot1',
      overrideQuestion: 'after remount',
      context: [],
      execute: async () => 'works after remount',
    }),
    true,
  )
  await new Promise((resolve) => setTimeout(resolve, 0))
  assert.equal(latest.turns.at(-1)?.status, 'done')
})

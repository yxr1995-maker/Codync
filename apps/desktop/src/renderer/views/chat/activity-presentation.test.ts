import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { GroupActivity } from '@shared/models.ts'
import { advancePresentation, applySnapshot, emptyPresentation, exitGraceMs, nextWake, scopeActivities } from './activity-presentation.ts'

const activity = (id: string, phrase: string, rest: Partial<GroupActivity> = {}): GroupActivity => ({
  id,
  botId: 'member',
  groupId: 'room',
  status: 'working',
  activity: phrase,
  ...rest,
})

test('same id holds its old phrase for a fixed 800 ms, and only the latest phrase wins', () => {
  let state = applySnapshot([activity('a', 'A')], emptyPresentation, 0)
  state = applySnapshot([activity('a', 'B')], state, 100)
  assert.equal(state.shown[0].activity, 'A')
  state = applySnapshot([activity('a', 'C')], state, 400)
  assert.equal(state.shown[0].activity, 'A')
  state = applySnapshot([activity('a', 'C')], state, 500)
  assert.equal(state.shown[0].activity, 'A', 'the deadline is not restarted')
  state = advancePresentation(state, 899)
  assert.equal(state.shown[0].activity, 'A')
  state = advancePresentation(state, 900)
  assert.equal(state.shown[0].activity, 'C')
  assert.equal(state.pending.size, 0)
})

test('missing rows leave after 600 ms, and a reappearance cancels their exit', () => {
  let state = applySnapshot([activity('a', 'A'), activity('b', 'B')], emptyPresentation, 0)
  state = applySnapshot([activity('a', 'A')], state, 100)
  assert.deepEqual(state.shown.map((x) => x.id), ['a', 'b'])
  state = applySnapshot([activity('a', 'A'), activity('b', 'B')], state, 200)
  assert.equal(state.leaving.size, 0, 'reappearing cancels the exit')
  state = applySnapshot([activity('a', 'A')], state, 300)
  state = advancePresentation(state, 300 + exitGraceMs - 1)
  assert.deepEqual(state.shown.map((x) => x.id), ['a', 'b'])
  state = advancePresentation(state, 300 + exitGraceMs)
  assert.deepEqual(state.shown.map((x) => x.id), ['a'])
})

test('an authoritative empty snapshot exits rows; an absent snapshot clears to legacy', () => {
  let state = applySnapshot([activity('a', 'A')], emptyPresentation, 0)
  state = applySnapshot([], state, 100)
  assert.equal(state.shown.length, 1, 'empty still gives the row its exit grace')
  assert.equal(applySnapshot(null, state, 100), emptyPresentation)
  state = advancePresentation(state, 700)
  assert.equal(state.shown.length, 0)
  assert.equal(state.pending.size, 0)
})

test('only the active task and member rows are presented', () => {
  const rows = [
    activity('a', 'A', { taskId: 't1' }),
    activity('b', 'B', { taskId: 't2' }),
    activity('c', 'C', { botId: 'other', taskId: 't1' }),
    activity('d', 'D', { groupId: 'elsewhere' }),
  ]
  assert.deepEqual(scopeActivities(rows, { groupId: 'room', taskId: 't1', memberId: 'member' })?.map((x) => x.id), ['a'])
  assert.deepEqual(scopeActivities(rows, { groupId: 'room', memberId: 'member' })?.map((x) => x.id), ['a', 'b'], 'a member side chat keeps its own rows')
  assert.deepEqual(scopeActivities(rows, { groupId: 'room', memberId: 'other' })?.map((x) => x.id), ['c'], 'member scope excludes taskless rows from other members')
  assert.equal(scopeActivities(null, { groupId: 'room' }), null)
  assert.deepEqual(scopeActivities([], { groupId: 'room' }), [])
})

test('group chat keeps member turns but hides queued and background task activity', () => {
  const rows = [
    activity('turn', 'Ada: replying in the room'),
    activity('queued', 'Queued · Check login', { status: 'queued', taskId: 't1', title: 'Check login' }),
    activity('worker', 'Read auth.rs', { taskId: 't2', title: 'Review auth' }),
    activity('placeholder', 'Working…'),
    activity('needsYou', 'Needs you', { status: 'needsYou' }),
  ]
  assert.deepEqual(scopeActivities(rows, { groupId: 'room' })?.map((item) => item.id), ['turn', 'needsYou'])
})

test('next wake follows the nearest pending phrase or exit deadline', () => {
  let state = applySnapshot([activity('a', 'A')], emptyPresentation, 0)
  state = applySnapshot([activity('a', 'B')], state, 100)
  state = applySnapshot([], state, 200)
  assert.equal(nextWake(state), 200 + exitGraceMs, 'the exit deadline arrives before the phrase deadline')
})

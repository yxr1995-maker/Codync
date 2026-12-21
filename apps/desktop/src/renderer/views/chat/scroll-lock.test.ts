import assert from 'node:assert/strict'
import { test } from 'node:test'
import { applyScrollEvent, beginProgrammaticScroll, beginUserFollowing, beginUserReading, finishProgrammaticScroll, shouldPassivePin } from './scroll-lock.ts'

test('upward intent wins before the delayed scroll event and remains reading during rerenders', () => {
  let state = beginUserReading({ following: true, reading: false, programmatic: false, downwardIntent: false })

  // The layout/ResizeObserver work can run repeatedly before the browser delivers onScroll.
  for (let i = 0; i < 20; i += 1) state = applyScrollEvent(state, { atEnd: false, movedUp: false, movedDown: false })

  assert.deepEqual(state, { following: false, reading: true, programmatic: false, downwardIntent: false })
})

test('passive layout and resize pinning stop immediately once the reader starts reading', () => {
  let state = beginUserReading({ following: true, reading: false, programmatic: false, downwardIntent: false })

  for (let i = 0; i < 20; i += 1) {
    assert.equal(shouldPassivePin(state), false)
    state = applyScrollEvent(state, { atEnd: true, movedUp: false, movedDown: true })
  }
  assert.equal(shouldPassivePin(state), false)
})

test('programmatic scroll events cannot release a reading lock', () => {
  const reading = beginUserReading({ following: true, reading: false, programmatic: false, downwardIntent: false })
  const pinned = beginProgrammaticScroll(reading)

  assert.deepEqual(applyScrollEvent(pinned, { atEnd: true, movedUp: false, movedDown: true }), pinned)
  assert.deepEqual(finishProgrammaticScroll(pinned), reading)
})

test('a real reader scroll to the end resumes following after downward intent', () => {
  const reading = beginUserFollowing({ following: false, reading: true, programmatic: false, downwardIntent: false })
  assert.deepEqual(applyScrollEvent(reading, { atEnd: true, movedUp: false, movedDown: false }), {
    following: true,
    reading: false,
    programmatic: false,
    downwardIntent: false,
  })
})

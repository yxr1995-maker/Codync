export interface ScrollLockState {
  following: boolean
  reading: boolean
  programmatic: boolean
  downwardIntent: boolean
}

export interface ScrollEventState {
  atEnd: boolean
  movedUp: boolean
  movedDown: boolean
}

export function beginProgrammaticScroll(state: ScrollLockState): ScrollLockState {
  return { ...state, programmatic: true }
}

export function finishProgrammaticScroll(state: ScrollLockState): ScrollLockState {
  return { ...state, programmatic: false }
}

/** Passive layout work owns the end only while the reader is explicitly following. */
export function shouldPassivePin(state: ScrollLockState): boolean {
  return state.following && !state.reading && !state.programmatic
}

/** Capture an upward gesture before the browser delivers its scroll event. */
export function beginUserReading(state: ScrollLockState): ScrollLockState {
  return { ...state, following: false, reading: true, programmatic: false, downwardIntent: false }
}

export function beginUserFollowing(state: ScrollLockState): ScrollLockState {
  return { ...state, following: false, reading: true, programmatic: false, downwardIntent: true }
}

/** Apply a scroll event only when it belongs to the reader, not a passive pin/restore. */
export function applyScrollEvent(state: ScrollLockState, event: ScrollEventState): ScrollLockState {
  if (state.programmatic) return state
  if (event.atEnd) {
    return state.downwardIntent
      ? { following: true, reading: false, programmatic: false, downwardIntent: false }
      : state
  }
  if (state.reading || event.movedUp) return { ...state, following: false, reading: true, downwardIntent: false }
  if (event.movedDown && state.downwardIntent) return { ...state, following: false, reading: true }
  return state
}

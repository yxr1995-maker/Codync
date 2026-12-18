/** Line change kind when transforming current content into the selected target version. */
export type DiffLineKind = 'context' | 'add' | 'remove'

export interface DiffLine {
  readonly kind: DiffLineKind
  /** 1-based line number in the current content, or null for added lines. */
  readonly oldLine: number | null
  /** 1-based line number in the target version, or null for removed lines. */
  readonly newLine: number | null
  readonly text: string
}

export interface DiffHunk {
  readonly oldStart: number
  readonly oldCount: number
  readonly newStart: number
  readonly newCount: number
  /** Number of unchanged lines collapsed immediately before this hunk. */
  readonly omittedBefore: number
  readonly lines: readonly DiffLine[]
}

export interface LineDiffOptions {
  /** Number of unchanged context lines around each change block (default: 3). */
  readonly contextLines?: number
  /** Maximum character length per input before skipping line-by-line diff (default: 400,000). */
  readonly maxChars?: number
  /** Maximum normalized line count per input before skipping diff (default: 4,000). */
  readonly maxLines?: number
  /** Maximum Myers edit distance D on trimmed middle slices (default: 1,000). */
  readonly maxEditDistance?: number
  /** Maximum rendered diff lines across hunks (default: 1,200). */
  readonly maxDisplayLines?: number
}

export type LineDiffResult =
  | {
      readonly kind: 'identical'
      readonly currentLines: number
      readonly targetLines: number
      readonly lineEndingDiffOnly: boolean
    }
  | {
      readonly kind: 'diff'
      readonly currentLines: number
      readonly targetLines: number
      readonly added: number
      readonly removed: number
      readonly hunks: readonly DiffHunk[]
      /** Unchanged lines collapsed after the final hunk when not truncated by display cap. */
      readonly omittedAfter: number
      readonly truncated: boolean
      readonly omittedDisplayLines: number
    }
  | {
      readonly kind: 'too-large'
      readonly reason: 'chars' | 'lines' | 'complexity'
      readonly currentLines: number
      readonly targetLines: number
      readonly currentChars: number
      readonly targetChars: number
    }

const DEFAULT_CONTEXT_LINES = 3
const DEFAULT_MAX_CHARS = 400_000
const DEFAULT_MAX_LINES = 4_000
const DEFAULT_MAX_EDIT_DISTANCE = 1_000
const DEFAULT_MAX_DISPLAY_LINES = 1_200

type RawOp =
  | { readonly kind: 'context'; readonly oldIdx: number; readonly newIdx: number }
  | { readonly kind: 'remove'; readonly oldIdx: number }
  | { readonly kind: 'add'; readonly newIdx: number }

type PrevStep =
  | { readonly kind: 'add'; readonly prevK: number }
  | { readonly kind: 'remove'; readonly prevK: number }

/**
 * Counts normalized lines in O(N) time without allocating intermediate line arrays.
 * Matches `splitNormalizedLines(text).length` for all inputs.
 */
export function countNormalizedLines(text: string): number {
  if (text.length === 0) return 0
  let breaks = 0
  for (let i = 0; i < text.length; i++) {
    const ch = text.charCodeAt(i)
    if (ch === 13) {
      breaks++
      if (i + 1 < text.length && text.charCodeAt(i + 1) === 10) i++
    } else if (ch === 10) {
      breaks++
    }
  }
  const last = text.charCodeAt(text.length - 1)
  const endsWithBreak = last === 10 || last === 13
  return endsWithBreak ? breaks : breaks + 1
}

/**
 * Splits text into lines after normalizing CRLF and standalone CR line endings.
 * Drops only the single trailing empty slot produced by a terminating newline.
 */
export function splitNormalizedLines(text: string): string[] {
  if (text.length === 0) return []
  const parts = text.replace(/\r\n?/g, '\n').split('\n')
  if (parts.length > 1 && parts[parts.length - 1] === '') parts.pop()
  return parts
}

/**
 * Computes a line-by-line diff transforming `current` (live file on disk) into
 * `target` (selected historical version to restore).
 */
export function computeLineDiff(input: {
  readonly current: string
  readonly target: string
  readonly options?: LineDiffOptions
}): LineDiffResult {
  const { current, target, options } = input
  const contextLines = Math.max(0, Math.floor(options?.contextLines ?? DEFAULT_CONTEXT_LINES))
  const maxChars = Math.max(0, Math.floor(options?.maxChars ?? DEFAULT_MAX_CHARS))
  const maxLines = Math.max(0, Math.floor(options?.maxLines ?? DEFAULT_MAX_LINES))
  const maxEditDistance = Math.max(0, Math.floor(options?.maxEditDistance ?? DEFAULT_MAX_EDIT_DISTANCE))
  const maxDisplayLines = Math.max(1, Math.floor(options?.maxDisplayLines ?? DEFAULT_MAX_DISPLAY_LINES))

  if (current.length > maxChars || target.length > maxChars) {
    return {
      kind: 'too-large',
      reason: 'chars',
      currentLines: countNormalizedLines(current),
      targetLines: countNormalizedLines(target),
      currentChars: current.length,
      targetChars: target.length,
    }
  }

  const oldLines = splitNormalizedLines(current)
  const newLines = splitNormalizedLines(target)

  if (oldLines.length > maxLines || newLines.length > maxLines) {
    return {
      kind: 'too-large',
      reason: 'lines',
      currentLines: oldLines.length,
      targetLines: newLines.length,
      currentChars: current.length,
      targetChars: target.length,
    }
  }

  let prefix = 0
  const minLen = Math.min(oldLines.length, newLines.length)
  while (prefix < minLen && oldLines[prefix] === newLines[prefix]) {
    prefix++
  }

  let suffix = 0
  const remainingMin = minLen - prefix
  while (
    suffix < remainingMin &&
    oldLines[oldLines.length - 1 - suffix] === newLines[newLines.length - 1 - suffix]
  ) {
    suffix++
  }

  const midOldLen = oldLines.length - prefix - suffix
  const midNewLen = newLines.length - prefix - suffix

  if (midOldLen === 0 && midNewLen === 0) {
    return {
      kind: 'identical',
      currentLines: oldLines.length,
      targetLines: newLines.length,
      lineEndingDiffOnly: current !== target,
    }
  }

  let midOps: RawOp[] | null
  if (midOldLen === 0) {
    midOps = []
    for (let j = 0; j < midNewLen; j++) {
      midOps.push({ kind: 'add', newIdx: prefix + j })
    }
  } else if (midNewLen === 0) {
    midOps = []
    for (let i = 0; i < midOldLen; i++) {
      midOps.push({ kind: 'remove', oldIdx: prefix + i })
    }
  } else {
    midOps = myersMiddle(oldLines, prefix, midOldLen, newLines, prefix, midNewLen, maxEditDistance)
  }

  if (midOps === null) {
    return {
      kind: 'too-large',
      reason: 'complexity',
      currentLines: oldLines.length,
      targetLines: newLines.length,
      currentChars: current.length,
      targetChars: target.length,
    }
  }

  const rawOps: RawOp[] = []
  for (let i = 0; i < prefix; i++) {
    rawOps.push({ kind: 'context', oldIdx: i, newIdx: i })
  }
  for (const op of midOps) {
    rawOps.push(op)
  }
  for (let s = 0; s < suffix; s++) {
    rawOps.push({
      kind: 'context',
      oldIdx: oldLines.length - suffix + s,
      newIdx: newLines.length - suffix + s,
    })
  }

  const normalizedOps = normalizeChangeBlocks(rawOps)
  const numberedLines = assignLineNumbers(normalizedOps, oldLines, newLines)

  return foldIntoHunks(numberedLines, oldLines.length, newLines.length, contextLines, maxDisplayLines)
}

/** Shared step selection used in both forward Myers search and backtracking. */
function choosePrev(
  prev: Int32Array,
  d: number,
  k: number,
  m: number,
  n: number,
): PrevStep | null {
  const prevOffset = d - 1
  const canDown = k + 1 <= prevOffset
  const downPrevX = canDown ? prev[k + 1 + prevOffset] : -1
  const downOk = downPrevX >= 0 && downPrevX <= m && downPrevX - k <= n

  const canRight = k - 1 >= -prevOffset
  const rightPrevX = canRight ? prev[k - 1 + prevOffset] : -1
  const rightX = rightPrevX + 1
  const rightOk = rightPrevX >= 0 && rightX <= m && rightX - k <= n

  if (!downOk && !rightOk) return null
  if (downOk && (!rightOk || rightX <= downPrevX)) {
    return { kind: 'add', prevK: k + 1 }
  }
  return { kind: 'remove', prevK: k - 1 }
}

/** Bounded Myers SES on trimmed middle slices (`O((m + n) * D)` worst case). */
function myersMiddle(
  a: readonly string[],
  aStart: number,
  m: number,
  b: readonly string[],
  bStart: number,
  n: number,
  maxEditDistance: number,
): RawOp[] | null {
  const maxD = Math.min(m + n, maxEditDistance)
  const trace: Int32Array[] = []

  let initX = 0
  let initY = 0
  while (initX < m && initY < n && a[aStart + initX] === b[bStart + initY]) {
    initX++
    initY++
  }
  const v0 = new Int32Array(1)
  v0[0] = initX
  trace.push(v0)

  if (initX === m && initY === n) {
    return backtrack(trace, 0, m, n, aStart, bStart)
  }

  for (let d = 1; d <= maxD; d++) {
    const prev = trace[d - 1]!
    const curr = new Int32Array(2 * d + 1).fill(-1)
    let solved = false

    for (let k = -d; k <= d; k += 2) {
      const step = choosePrev(prev, d, k, m, n)
      if (!step) continue

      const prevX = prev[step.prevK + (d - 1)]!
      let x = step.kind === 'remove' ? prevX + 1 : prevX
      let y = x - k

      while (x < m && y < n && a[aStart + x] === b[bStart + y]) {
        x++
        y++
      }

      curr[k + d] = x
      if (x === m && y === n) {
        solved = true
        break
      }
    }

    trace.push(curr)
    if (solved) {
      return backtrack(trace, d, m, n, aStart, bStart)
    }
  }

  return null
}

function backtrack(
  trace: readonly Int32Array[],
  finalD: number,
  m: number,
  n: number,
  aStart: number,
  bStart: number,
): RawOp[] {
  const reversed: RawOp[] = []
  let x = m
  let y = n

  for (let d = finalD; d >= 1; d--) {
    const prev = trace[d - 1]!
    const k = x - y
    const step = choosePrev(prev, d, k, m, n)
    if (!step) {
      throw new Error(`Invalid Myers backtrack state at d=${d}, k=${k}`)
    }

    const prevX = prev[step.prevK + (d - 1)]!
    const prevY = prevX - step.prevK
    const startX = step.kind === 'remove' ? prevX + 1 : prevX
    const startY = step.kind === 'add' ? prevY + 1 : prevY

    while (x > startX && y > startY) {
      x--
      y--
      reversed.push({ kind: 'context', oldIdx: aStart + x, newIdx: bStart + y })
    }

    if (step.kind === 'add') {
      reversed.push({ kind: 'add', newIdx: bStart + prevY })
    } else {
      reversed.push({ kind: 'remove', oldIdx: aStart + prevX })
    }

    x = prevX
    y = prevY
  }

  while (x > 0 && y > 0) {
    x--
    y--
    reversed.push({ kind: 'context', oldIdx: aStart + x, newIdx: bStart + y })
  }

  reversed.reverse()
  return reversed
}

/** Emits removals before additions within every contiguous non-context block. */
function normalizeChangeBlocks(ops: readonly RawOp[]): RawOp[] {
  const out: RawOp[] = []
  let removes: RawOp[] = []
  let adds: RawOp[] = []

  const flush = () => {
    for (const op of removes) out.push(op)
    for (const op of adds) out.push(op)
    removes = []
    adds = []
  }

  for (const op of ops) {
    if (op.kind === 'context') {
      flush()
      out.push(op)
    } else if (op.kind === 'remove') {
      removes.push(op)
    } else {
      adds.push(op)
    }
  }
  flush()
  return out
}

function assignLineNumbers(
  ops: readonly RawOp[],
  oldLines: readonly string[],
  newLines: readonly string[],
): DiffLine[] {
  let oldLine = 1
  let newLine = 1
  const out: DiffLine[] = []

  for (const op of ops) {
    switch (op.kind) {
      case 'context':
        out.push({ kind: 'context', oldLine, newLine, text: oldLines[op.oldIdx]! })
        oldLine++
        newLine++
        break
      case 'remove':
        out.push({ kind: 'remove', oldLine, newLine: null, text: oldLines[op.oldIdx]! })
        oldLine++
        break
      case 'add':
        out.push({ kind: 'add', oldLine: null, newLine, text: newLines[op.newIdx]! })
        newLine++
        break
    }
  }
  return out
}

function foldIntoHunks(
  lines: readonly DiffLine[],
  currentLines: number,
  targetLines: number,
  contextLines: number,
  maxDisplayLines: number,
): LineDiffResult {
  let added = 0
  let removed = 0
  const intervals: { start: number; end: number }[] = []

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!
    if (line.kind === 'add') added++
    else if (line.kind === 'remove') removed++
    if (line.kind === 'context') continue

    const start = Math.max(0, i - contextLines)
    const end = Math.min(lines.length - 1, i + contextLines)
    const last = intervals[intervals.length - 1]
    if (last && start <= last.end + 1) {
      last.end = Math.max(last.end, end)
    } else {
      intervals.push({ start, end })
    }
  }

  let totalVisibleLines = 0
  for (const interval of intervals) {
    totalVisibleLines += interval.end - interval.start + 1
  }

  const hunks: DiffHunk[] = []
  let prevEnd = -1
  let displayed = 0
  let truncated = false

  for (const interval of intervals) {
    if (displayed >= maxDisplayLines) {
      truncated = true
      break
    }

    const available = interval.end - interval.start + 1
    const take = Math.min(available, maxDisplayLines - displayed)
    if (take < available) truncated = true

    const slice = lines.slice(interval.start, interval.start + take)
    let firstOld: number | null = null
    let oldCount = 0
    let firstNew: number | null = null
    let newCount = 0

    for (const item of slice) {
      if (item.oldLine !== null) {
        if (firstOld === null) firstOld = item.oldLine
        oldCount++
      }
      if (item.newLine !== null) {
        if (firstNew === null) firstNew = item.newLine
        newCount++
      }
    }

    const anchorOld = findLastOldLineBefore(lines, interval.start)
    const anchorNew = findLastNewLineBefore(lines, interval.start)
    hunks.push({
      oldStart: firstOld ?? anchorOld,
      oldCount,
      newStart: firstNew ?? anchorNew,
      newCount,
      omittedBefore: interval.start - (prevEnd + 1),
      lines: slice,
    })

    prevEnd = interval.start + take - 1
    displayed += take
  }

  const omittedDisplayLines = truncated ? totalVisibleLines - displayed : 0
  const omittedAfter = truncated ? 0 : lines.length - 1 - prevEnd

  return {
    kind: 'diff',
    currentLines,
    targetLines,
    added,
    removed,
    hunks,
    omittedAfter,
    truncated,
    omittedDisplayLines,
  }
}

function findLastOldLineBefore(lines: readonly DiffLine[], index: number): number {
  for (let i = index - 1; i >= 0; i--) {
    const oldLine = lines[i]!.oldLine
    if (oldLine !== null) return oldLine
  }
  return 0
}

function findLastNewLineBefore(lines: readonly DiffLine[], index: number): number {
  for (let i = index - 1; i >= 0; i--) {
    const newLine = lines[i]!.newLine
    if (newLine !== null) return newLine
  }
  return 0
}

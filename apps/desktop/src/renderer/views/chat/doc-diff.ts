export type DiffSpanKind = 'equal' | 'insert' | 'delete'

export interface DiffSpan {
  kind: DiffSpanKind
  text: string
}

export type DiffLineKind = 'equal' | 'insert' | 'delete' | 'modify'

export interface DiffLine {
  kind: DiffLineKind
  oldLineNo: number | null
  newLineNo: number | null
  oldText: string
  newText: string
  oldSpans?: DiffSpan[]
  newSpans?: DiffSpan[]
}

export interface DiffStats {
  added: number
  removed: number
  changedLines: number
}

/** Tokenizes CJK characters individually and Latin/digit words together for crisp bilingual redlines. */
export function tokenizeForInlineDiff(text: string): string[] {
  const tokens: string[] = []
  let i = 0
  while (i < text.length) {
    const ch = text[i]!
    if (/\s/.test(ch)) {
      let j = i + 1
      while (j < text.length && /\s/.test(text[j]!)) j += 1
      tokens.push(text.slice(i, j))
      i = j
    } else if (/[\u4e00-\u9fff\u3040-\u30ff\uac00-\ud7af]/.test(ch)) {
      tokens.push(ch)
      i += 1
    } else if (/[A-Za-z0-9_']/.test(ch)) {
      let j = i + 1
      while (j < text.length && /[A-Za-z0-9_']/.test(text[j]!)) j += 1
      tokens.push(text.slice(i, j))
      i = j
    } else {
      tokens.push(ch)
      i += 1
    }
  }
  return tokens
}

function lcsOps<T>(a: readonly T[], b: readonly T[], equals: (x: T, y: T) => boolean): Array<{ kind: 'equal' | 'delete' | 'insert'; aIdx?: number; bIdx?: number }> {
  const n = a.length
  const m = b.length
  // Guard quadratic blowup on huge inputs by falling back to prefix/suffix trim + direct block replacement.
  if (n * m > 250_000) {
    let prefix = 0
    while (prefix < n && prefix < m && equals(a[prefix]!, b[prefix]!)) prefix += 1
    let suffix = 0
    while (suffix < n - prefix && suffix < m - prefix && equals(a[n - 1 - suffix]!, b[m - 1 - suffix]!)) suffix += 1
    const out: Array<{ kind: 'equal' | 'delete' | 'insert'; aIdx?: number; bIdx?: number }> = []
    for (let i = 0; i < prefix; i += 1) out.push({ kind: 'equal', aIdx: i, bIdx: i })
    for (let i = prefix; i < n - suffix; i += 1) out.push({ kind: 'delete', aIdx: i })
    for (let j = prefix; j < m - suffix; j += 1) out.push({ kind: 'insert', bIdx: j })
    for (let k = 0; k < suffix; k += 1) out.push({ kind: 'equal', aIdx: n - suffix + k, bIdx: m - suffix + k })
    return out
  }

  const dp = new Int32Array((n + 1) * (m + 1))
  const stride = m + 1
  for (let i = n - 1; i >= 0; i -= 1) {
    for (let j = m - 1; j >= 0; j -= 1) {
      if (equals(a[i]!, b[j]!)) {
        dp[i * stride + j] = 1 + dp[(i + 1) * stride + (j + 1)]!
      } else {
        const down = dp[(i + 1) * stride + j]!
        const right = dp[i * stride + (j + 1)]!
        dp[i * stride + j] = down >= right ? down : right
      }
    }
  }

  const ops: Array<{ kind: 'equal' | 'delete' | 'insert'; aIdx?: number; bIdx?: number }> = []
  let i = 0
  let j = 0
  while (i < n && j < m) {
    if (equals(a[i]!, b[j]!)) {
      ops.push({ kind: 'equal', aIdx: i, bIdx: j })
      i += 1
      j += 1
    } else if (dp[(i + 1) * stride + j]! >= dp[i * stride + (j + 1)]!) {
      ops.push({ kind: 'delete', aIdx: i })
      i += 1
    } else {
      ops.push({ kind: 'insert', bIdx: j })
      j += 1
    }
  }
  while (i < n) {
    ops.push({ kind: 'delete', aIdx: i })
    i += 1
  }
  while (j < m) {
    ops.push({ kind: 'insert', bIdx: j })
    j += 1
  }
  return ops
}

function mergeSpans(spans: DiffSpan[]): DiffSpan[] {
  const merged: DiffSpan[] = []
  for (const span of spans) {
    if (!span.text) continue
    const prev = merged.at(-1)
    if (prev && prev.kind === span.kind) {
      prev.text += span.text
    } else {
      merged.push({ ...span })
    }
  }
  return merged
}

export function diffInlineText(oldText: string, newText: string): { oldSpans: DiffSpan[]; newSpans: DiffSpan[] } {
  const a = tokenizeForInlineDiff(oldText)
  const b = tokenizeForInlineDiff(newText)
  const ops = lcsOps(a, b, (x, y) => x === y)
  const oldSpans: DiffSpan[] = []
  const newSpans: DiffSpan[] = []
  for (const op of ops) {
    if (op.kind === 'equal') {
      const txt = a[op.aIdx!]!
      oldSpans.push({ kind: 'equal', text: txt })
      newSpans.push({ kind: 'equal', text: txt })
    } else if (op.kind === 'delete') {
      oldSpans.push({ kind: 'delete', text: a[op.aIdx!]! })
    } else {
      newSpans.push({ kind: 'insert', text: b[op.bIdx!]! })
    }
  }
  return { oldSpans: mergeSpans(oldSpans), newSpans: mergeSpans(newSpans) }
}

/** Computes a redline line diff pairing adjacent delete+insert hunks into inline word diffs. */
export function diffLines(baseline: string, current: string): DiffLine[] {
  const oldLines = baseline.replace(/\r\n/g, '\n').split('\n')
  const newLines = current.replace(/\r\n/g, '\n').split('\n')
  const ops = lcsOps(oldLines, newLines, (x, y) => x === y)

  const out: DiffLine[] = []
  let idx = 0
  while (idx < ops.length) {
    const op = ops[idx]!
    if (op.kind === 'equal') {
      out.push({
        kind: 'equal',
        oldLineNo: op.aIdx! + 1,
        newLineNo: op.bIdx! + 1,
        oldText: oldLines[op.aIdx!]!,
        newText: newLines[op.bIdx!]!,
      })
      idx += 1
      continue
    }

    const deletes: number[] = []
    const inserts: number[] = []
    while (idx < ops.length && ops[idx]!.kind !== 'equal') {
      if (ops[idx]!.kind === 'delete') deletes.push(ops[idx]!.aIdx!)
      else inserts.push(ops[idx]!.bIdx!)
      idx += 1
    }

    const paired = Math.min(deletes.length, inserts.length)
    for (let k = 0; k < paired; k += 1) {
      const oldIdx = deletes[k]!
      const newIdx = inserts[k]!
      const oldText = oldLines[oldIdx]!
      const newText = newLines[newIdx]!
      const inline = diffInlineText(oldText, newText)
      out.push({
        kind: 'modify',
        oldLineNo: oldIdx + 1,
        newLineNo: newIdx + 1,
        oldText,
        newText,
        oldSpans: inline.oldSpans,
        newSpans: inline.newSpans,
      })
    }
    for (let k = paired; k < deletes.length; k += 1) {
      const oldIdx = deletes[k]!
      const oldText = oldLines[oldIdx]!
      out.push({
        kind: 'delete',
        oldLineNo: oldIdx + 1,
        newLineNo: null,
        oldText,
        newText: '',
      })
    }
    for (let k = paired; k < inserts.length; k += 1) {
      const newIdx = inserts[k]!
      const newText = newLines[newIdx]!
      out.push({
        kind: 'insert',
        oldLineNo: null,
        newLineNo: newIdx + 1,
        oldText: '',
        newText,
      })
    }
  }
  return out
}

export function diffStats(lines: readonly DiffLine[]): DiffStats {
  let added = 0
  let removed = 0
  let changedLines = 0
  for (const line of lines) {
    if (line.kind === 'insert') {
      added += 1
      changedLines += 1
    } else if (line.kind === 'delete') {
      removed += 1
      changedLines += 1
    } else if (line.kind === 'modify') {
      added += 1
      removed += 1
      changedLines += 1
    }
  }
  return { added, removed, changedLines }
}

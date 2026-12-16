import assert from 'node:assert/strict'
import { test } from 'node:test'
import { computeLineDiff, countNormalizedLines, splitNormalizedLines } from './line-diff.ts'

test('rollback direction transforms current -> target without inverting add/remove', () => {
  const current = ['line 1', 'current only', 'line 3'].join('\n')
  const target = ['line 1', 'target only', 'line 3'].join('\n')

  const res = computeLineDiff({ current, target })
  assert.equal(res.kind, 'diff')
  assert.equal(res.added, 1)
  assert.equal(res.removed, 1)
  assert.equal(res.hunks.length, 1)
  assert.deepEqual(res.hunks[0]?.lines, [
    { kind: 'context', oldLine: 1, newLine: 1, text: 'line 1' },
    { kind: 'remove', oldLine: 2, newLine: null, text: 'current only' },
    { kind: 'add', oldLine: null, newLine: 2, text: 'target only' },
    { kind: 'context', oldLine: 3, newLine: 3, text: 'line 3' },
  ])
})

test('identical, empty, empty-to-nonempty, and nonempty-to-empty files behave cleanly', () => {
  assert.deepEqual(computeLineDiff({ current: '', target: '' }), {
    kind: 'identical',
    currentLines: 0,
    targetLines: 0,
    lineEndingDiffOnly: false,
  })

  assert.deepEqual(computeLineDiff({ current: 'a\nb', target: 'a\nb' }), {
    kind: 'identical',
    currentLines: 2,
    targetLines: 2,
    lineEndingDiffOnly: false,
  })

  const emptyToText = computeLineDiff({ current: '', target: 'alpha\nbeta\n' })
  assert.equal(emptyToText.kind, 'diff')
  assert.equal(emptyToText.added, 2)
  assert.equal(emptyToText.removed, 0)
  assert.deepEqual(emptyToText.hunks[0]?.lines, [
    { kind: 'add', oldLine: null, newLine: 1, text: 'alpha' },
    { kind: 'add', oldLine: null, newLine: 2, text: 'beta' },
  ])

  const textToEmpty = computeLineDiff({ current: 'alpha\nbeta', target: '' })
  assert.equal(textToEmpty.kind, 'diff')
  assert.equal(textToEmpty.added, 0)
  assert.equal(textToEmpty.removed, 2)
  assert.deepEqual(textToEmpty.hunks[0]?.lines, [
    { kind: 'remove', oldLine: 1, newLine: null, text: 'alpha' },
    { kind: 'remove', oldLine: 2, newLine: null, text: 'beta' },
  ])
})

test('normalizes CRLF/LF/CR and preserves intentional trailing blank lines', () => {
  const lineEndingsOnly = computeLineDiff({ current: 'one\r\ntwo\r\n', target: 'one\ntwo\n' })
  assert.deepEqual(lineEndingsOnly, {
    kind: 'identical',
    currentLines: 2,
    targetLines: 2,
    lineEndingDiffOnly: true,
  })

  const addedAtEnd = computeLineDiff({ current: 'one\r\n', target: 'one\ntwo\n' })
  assert.equal(addedAtEnd.kind, 'diff')
  assert.equal(addedAtEnd.added, 1)
  assert.equal(addedAtEnd.removed, 0)
  assert.deepEqual(addedAtEnd.hunks[0]?.lines, [
    { kind: 'context', oldLine: 1, newLine: 1, text: 'one' },
    { kind: 'add', oldLine: null, newLine: 2, text: 'two' },
  ])

  assert.deepEqual(splitNormalizedLines('a\nb\n\n'), ['a', 'b', ''])
  assert.deepEqual(splitNormalizedLines('\r'), [''])
  for (const sample of ['', 'a', '\n', '\r\n', 'a\n', 'a\r\nb\rc\n\n', '中文\r\n🚀\n']) {
    assert.equal(countNormalizedLines(sample), splitNormalizedLines(sample).length)
  }
})

test('preserves multibyte CJK, full-width punctuation, surrogate pairs, and ZWJ emoji intact', () => {
  const current = ['## 偏好设置', '- 语言：简体中文（默认）', '- 表情：🚀 𠀀', '- 家庭：👨‍👩‍👧‍👦'].join('\n')
  const target = ['## 偏好设置', '- 语言：繁體中文（預設）', '- 表情：🚀 𠀀 ✨', '- 家庭：👨‍👩‍👧‍👦'].join('\n')

  const res = computeLineDiff({ current, target })
  assert.equal(res.kind, 'diff')
  assert.equal(res.removed, 2)
  assert.equal(res.added, 2)
  assert.deepEqual(res.hunks[0]?.lines, [
    { kind: 'context', oldLine: 1, newLine: 1, text: '## 偏好设置' },
    { kind: 'remove', oldLine: 2, newLine: null, text: '- 语言：简体中文（默认）' },
    { kind: 'remove', oldLine: 3, newLine: null, text: '- 表情：🚀 𠀀' },
    { kind: 'add', oldLine: null, newLine: 2, text: '- 语言：繁體中文（預設）' },
    { kind: 'add', oldLine: null, newLine: 3, text: '- 表情：🚀 𠀀 ✨' },
    { kind: 'context', oldLine: 4, newLine: 4, text: '- 家庭：👨‍👩‍👧‍👦' },
  ])
})

test('folds distant unchanged sections into omittedBefore and omittedAfter and merges adjacent contexts', () => {
  const currentLines = Array.from({ length: 20 }, (_, i) => `line ${i + 1}`)
  const targetLines = [...currentLines]
  targetLines[1] = 'line 2 updated'
  targetLines[17] = 'line 18 updated'

  const res = computeLineDiff({
    current: currentLines.join('\n'),
    target: targetLines.join('\n'),
    options: { contextLines: 2 },
  })
  assert.equal(res.kind, 'diff')
  assert.equal(res.hunks.length, 2)
  assert.equal(res.hunks[0]?.omittedBefore, 0)
  assert.deepEqual(
    res.hunks[0]?.lines.map((l) => [l.kind, l.oldLine, l.newLine]),
    [
      ['context', 1, 1],
      ['remove', 2, null],
      ['add', null, 2],
      ['context', 3, 3],
      ['context', 4, 4],
    ],
  )
  assert.equal(res.hunks[1]?.omittedBefore, 11)
  assert.equal(res.omittedAfter, 0)

  // contextLines: 0 emits only changed lines with exact omitted counts.
  const zeroContext = computeLineDiff({
    current: currentLines.join('\n'),
    target: targetLines.join('\n'),
    options: { contextLines: 0 },
  })
  assert.equal(zeroContext.kind, 'diff')
  assert.equal(zeroContext.hunks.length, 2)
  assert.equal(zeroContext.hunks[0]?.omittedBefore, 1)
  assert.equal(zeroContext.hunks[1]?.omittedBefore, 15)
  assert.equal(zeroContext.omittedAfter, 2)

  // Adjacent edits within context radius merge into one hunk.
  const nearTarget = [...currentLines]
  nearTarget[4] = 'line 5 updated'
  nearTarget[8] = 'line 9 updated'
  const merged = computeLineDiff({
    current: currentLines.join('\n'),
    target: nearTarget.join('\n'),
    options: { contextLines: 2 },
  })
  assert.equal(merged.kind, 'diff')
  assert.equal(merged.hunks.length, 1)
  assert.equal(merged.hunks[0]?.omittedBefore, 2)
  assert.equal(merged.omittedAfter, 9)
})

test('enforces chars, lines, complexity, and display-line limits while keeping small edits on large notes fast', () => {
  const overChars = computeLineDiff({
    current: 'x'.repeat(50),
    target: 'y',
    options: { maxChars: 20 },
  })
  assert.equal(overChars.kind, 'too-large')
  assert.equal(overChars.reason, 'chars')
  assert.equal(overChars.currentChars, 50)

  const overLines = computeLineDiff({
    current: Array.from({ length: 12 }, (_, i) => `l${i}`).join('\n'),
    target: 'l0',
    options: { maxLines: 10 },
  })
  assert.equal(overLines.kind, 'too-large')
  assert.equal(overLines.reason, 'lines')
  assert.equal(overLines.currentLines, 12)

  const overComplexity = computeLineDiff({
    current: Array.from({ length: 10 }, (_, i) => `a${i}`).join('\n'),
    target: Array.from({ length: 10 }, (_, i) => `b${i}`).join('\n'),
    options: { maxEditDistance: 6 },
  })
  assert.equal(overComplexity.kind, 'too-large')
  assert.equal(overComplexity.reason, 'complexity')

  // Large note (2,500 lines) with a 2-line edit in the middle succeeds quickly via prefix/suffix trim.
  const largeCurrent = Array.from({ length: 2500 }, (_, i) => `fact ${i}`)
  const largeTarget = [...largeCurrent]
  largeTarget[1250] = 'fact 1250 revised'
  largeTarget.splice(1252, 0, 'fact extra')
  const largeRes = computeLineDiff({
    current: largeCurrent.join('\n'),
    target: largeTarget.join('\n'),
  })
  assert.equal(largeRes.kind, 'diff')
  assert.equal(largeRes.removed, 1)
  assert.equal(largeRes.added, 2)

  // Display-line cap preserves exact total added/removed counts.
  const capCurrent = Array.from({ length: 30 }, (_, i) => `old ${i}`).join('\n')
  const capTarget = Array.from({ length: 30 }, (_, i) => `new ${i}`).join('\n')
  const capped = computeLineDiff({
    current: capCurrent,
    target: capTarget,
    options: { maxDisplayLines: 12 },
  })
  assert.equal(capped.kind, 'diff')
  assert.equal(capped.added, 30)
  assert.equal(capped.removed, 30)
  assert.equal(capped.truncated, true)
  assert.equal(capped.omittedDisplayLines, 48)
  assert.equal(capped.omittedAfter, 0)
  const shownCount = capped.hunks.reduce((sum, h) => sum + h.lines.length, 0)
  assert.equal(shownCount, 12)
})

test('property: diff ops always reconstruct both current and target with monotonic line numbers', () => {
  let seed = 0x9e3779b9
  const nextInt = (bound: number) => {
    seed = (seed * 1664525 + 1013904223) >>> 0
    return seed % bound
  }

  const vocab = ['alpha', 'beta', 'gamma', '', '中文行', 'delta 🚀', 'same']
  const gen = (len: number) => Array.from({ length: len }, () => vocab[nextInt(vocab.length)]!).join('\n')

  const cases: [string, string][] = [
    ['a', Array.from({ length: 40 }, (_, i) => (i === 20 ? 'a' : `r${i}`)).join('\n')],
    [Array.from({ length: 40 }, (_, i) => (i === 15 ? 'a' : `l${i}`)).join('\n'), 'a'],
    ['', gen(25)],
    [gen(25), ''],
  ]
  for (let i = 0; i < 80; i++) {
    cases.push([gen(nextInt(35)), gen(nextInt(35))])
  }

  for (const [current, target] of cases) {
    const res = computeLineDiff({
      current,
      target,
      options: { contextLines: 1000, maxDisplayLines: 10_000 },
    })
    const expectedOld = splitNormalizedLines(current)
    const expectedNew = splitNormalizedLines(target)

    if (res.kind === 'identical') {
      assert.deepEqual(expectedOld, expectedNew)
      continue
    }

    assert.equal(res.kind, 'diff')
    const allLines = res.hunks.flatMap((h) => h.lines)
    const rebuiltOld: string[] = []
    const rebuiltNew: string[] = []
    let expectedOldNo = 1
    let expectedNewNo = 1

    for (const line of allLines) {
      if (line.kind !== 'add') {
        assert.equal(line.oldLine, expectedOldNo++)
        rebuiltOld.push(line.text)
      } else {
        assert.equal(line.oldLine, null)
      }
      if (line.kind !== 'remove') {
        assert.equal(line.newLine, expectedNewNo++)
        rebuiltNew.push(line.text)
      } else {
        assert.equal(line.newLine, null)
      }
    }

    assert.deepEqual(rebuiltOld, expectedOld)
    assert.deepEqual(rebuiltNew, expectedNew)
  }
})

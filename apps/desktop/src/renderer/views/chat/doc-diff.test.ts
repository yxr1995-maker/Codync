import assert from 'node:assert/strict'
import { test } from 'node:test'
import { diffInlineText, diffLines, diffStats, tokenizeForInlineDiff } from './doc-diff.ts'

test('tokenizes bilingual Chinese and English text cleanly', () => {
  assert.deepEqual(tokenizeForInlineDiff('甲方支付 1000 元'), ['甲', '方', '支', '付', ' ', '1000', ' ', '元'])
})

test('pairs modified lines with inline word/character redline spans', () => {
  const diff = diffLines('第一条：交付日期为 10 天。\n第二条：违约金 5%。', '第一条：交付日期为 15 个工作日。\n第二条：违约金 5%。\n第三条：保密义务。')
  assert.equal(diff.length, 3)
  assert.equal(diff[0]?.kind, 'modify')
  assert.ok(diff[0]?.oldSpans?.some((s) => s.kind === 'delete' && s.text.includes('10')))
  assert.ok(diff[0]?.newSpans?.some((s) => s.kind === 'insert' && s.text.includes('15')))
  assert.equal(diff[1]?.kind, 'equal')
  assert.equal(diff[2]?.kind, 'insert')
  assert.deepEqual(diffStats(diff), { added: 2, removed: 1, changedLines: 2 })
})

test('inline diff handles empty strings and pure additions', () => {
  const res = diffInlineText('', '新增条款')
  assert.deepEqual(res.oldSpans, [])
  assert.deepEqual(res.newSpans, [{ kind: 'insert', text: '新增条款' }])
})

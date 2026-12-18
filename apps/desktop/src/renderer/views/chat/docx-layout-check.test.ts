import { describe, it } from 'node:test'
import assert from 'node:assert/strict'
import { evaluateRenderedPageMetrics } from './docx-layout-check.ts'

describe('docx-layout-check', () => {
  it('flags horizontal, vertical, blank, and sparse trailing page issues', () => {
    const issues = evaluateRenderedPageMetrics([
      {
        page: 1,
        clientWidth: 794,
        scrollWidth: 860,
        clientHeight: 1123,
        scrollHeight: 1180,
        textLength: 420,
        lineCount: 16,
        hasMedia: false,
        overflowingTables: 1,
      },
      {
        page: 2,
        clientWidth: 794,
        scrollWidth: 794,
        clientHeight: 1123,
        scrollHeight: 1123,
        textLength: 0,
        lineCount: 0,
        hasMedia: false,
        overflowingTables: 0,
      },
      {
        page: 3,
        clientWidth: 794,
        scrollWidth: 794,
        clientHeight: 1123,
        scrollHeight: 120,
        textLength: 18,
        lineCount: 1,
        hasMedia: false,
        overflowingTables: 0,
      },
    ])
    assert.deepEqual(
      issues.map((i) => i.code),
      ['horizontal_overflow', 'vertical_overflow', 'blank_page', 'sparse_trailing_page'],
    )
  })

  it('returns empty array when pages fit cleanly', () => {
    const issues = evaluateRenderedPageMetrics([
      {
        page: 1,
        clientWidth: 794,
        scrollWidth: 794,
        clientHeight: 1123,
        scrollHeight: 980,
        textLength: 900,
        lineCount: 28,
        hasMedia: false,
        overflowingTables: 0,
      },
    ])
    assert.deepEqual(issues, [])
  })
})

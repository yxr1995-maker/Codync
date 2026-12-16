import assert from 'node:assert/strict'
import { test } from 'node:test'
import { buildPagedDocumentPages, buildPrintableDocumentHtml } from './paged-document.ts'

test('builds escaped multi-page HTML from markdown and explicit pagebreaks', () => {
  const md = [
    '# 合作协议 <script>alert(1)</script>',
    '',
    '第一条：**核心条款**',
    '',
    '| 项目 | 金额 |',
    '| --- | --- |',
    '| 服务费 | 10000 |',
    '',
    '---pagebreak---',
    '',
    '## 签字页',
    '- 甲方签字',
  ].join('\n')

  const pages = buildPagedDocumentPages(md)
  assert.equal(pages.length, 2)
  assert.ok(pages[0]!.blocksHtml.includes('&lt;script&gt;alert(1)&lt;/script&gt;'))
  assert.ok(!pages[0]!.blocksHtml.includes('<script>'))
  assert.ok(pages[0]!.blocksHtml.includes('<strong>核心条款</strong>'))
  assert.ok(pages[0]!.blocksHtml.includes('<table class="paged-doc-table">'))
  assert.ok(pages[1]!.blocksHtml.includes('<h2>签字页</h2>'))

  const html = buildPrintableDocumentHtml({ title: '协议', pages })
  assert.ok(html.includes('2 / 2'))
  assert.ok(!html.includes('<script>'))
})

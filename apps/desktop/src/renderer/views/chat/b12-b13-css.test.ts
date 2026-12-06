import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

const CSS_FILES = ['file-chip.css', 'attachments.css', 'preview-stage.css'] as const

test('B12/B13 hotspot CSS uses 4px spacing, no negative margins, and no border plus fill', () => {
  for (const name of CSS_FILES) {
    const css = readFileSync(new URL(`./${name}`, import.meta.url), 'utf8')
    assert.doesNotMatch(css, /margin[^;]*:-/, name)
    for (const rule of css.match(/\{[^}]*\}/g) ?? []) {
      const hasFill = /(?:^|[;\s])background\s*:/.test(rule)
      const hasBorder = /\bborder(?:-(?!radius)[a-z]+)?\s*:/.test(rule)
      if (hasFill && hasBorder) {
        // Section dividers and selection affordances are not status chips.
        assert.match(rule, /border-(?:top|bottom)\s*:\s*1px solid var\(--(?:border|grid-line)\)|border:\s*2px dashed var\(--comment-marker\)|border:\s*0/, rule)
      }
    }
  }

  const fileChip = readFileSync(new URL('./file-chip.css', import.meta.url), 'utf8')
  assert.match(fileChip, /\.md-file-chip\s*\{[\s\S]*?gap:\s*4px/)
  assert.match(fileChip, /\.md-file-chip\s*\{[\s\S]*?padding:\s*4px 8px 4px 4px/)
  assert.doesNotMatch(fileChip, /\.md-file-chip\s*\{[\s\S]*?border\s*:/)

  const attachments = readFileSync(new URL('./attachments.css', import.meta.url), 'utf8')
  assert.match(attachments, /\.file-preview-card\s*\{[\s\S]*?background:\s*var\(--panel\)/)
  assert.doesNotMatch(attachments, /\.file-preview-card\s*\{[\s\S]*?border\s*:/)

  const stage = readFileSync(new URL('./preview-stage.css', import.meta.url), 'utf8')
  const card = stage.slice(stage.indexOf('.preview-annotation-card'))
  assert.match(card, /top:\s*calc\(100% \+ 8px\)/)
  assert.match(card, /padding:\s*8px 12px/)
  assert.doesNotMatch(card.slice(0, card.indexOf('}')), /border(?:-(?!radius)[a-z]+)?\s*:|outline\s*:|box-shadow\s*:\s*inset/)
})

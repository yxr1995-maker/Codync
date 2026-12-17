import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

const CSS_FILES = ['file-chip.css', 'attachments.css', 'preview-stage.css'] as const

test('B12/B13 hotspot CSS uses 4px spacing, no negative margins, and no border plus fill', () => {
  for (const name of CSS_FILES) {
    const css = readFileSync(new URL(`./${name}`, import.meta.url), 'utf8')
    assert.doesNotMatch(css, /margin(?:-[a-z]+)?\s*:[^;]*-\d/, name)
    for (const value of css.match(/\b(?:gap|padding|padding-[a-z]+|margin|margin-[a-z]+|top|right|bottom|left|width|height|max-width|max-height|min-width|min-height)\s*:[^;]*/g) ?? []) {
      for (const px of value.match(/\b\d+px\b/g) ?? []) {
        const number = Number.parseInt(px, 10)
        if (number === 0 || number === 1 || number === 2) continue
        assert.equal(number % 4, 0, `${name}: ${value}`)
      }
    }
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

  const visualCard = readFileSync(new URL('./visual-card.css', import.meta.url), 'utf8')
  assert.match(visualCard, /\.visual-card-header-actions\s*\{[^}]*display:\s*flex[^}]*align-items:\s*center[^}]*gap:\s*8px[^}]*flex:\s*none/)
  assert.match(visualCard, /\.visual-zoom-actions\s*\{[^}]*gap:\s*8px/)

  const composer = readFileSync(new URL('./Composer.tsx', import.meta.url), 'utf8')
  assert.match(composer, /const EMPTY_ENTRIES: readonly Entry\[\] = \[\]/)
  assert.match(composer, /thread \|\| about \|\| !onOpenGalleryItem \? EMPTY_ENTRIES : store\.allEntries\(botId\)/)
  assert.match(composer, /useMemo\(\(\) => collectComposerGallery\(entries, botId\), \[entries, botId, gallerySignature\]\)/)
  assert.match(composer, /\{onOpenGalleryItem \? \(\s*<AnchoredMenu/)
  assert.doesNotMatch(composer, /onOpenGalleryItem\?\.\(galleryItems\[0\]!\)/)

  const chatView = readFileSync(new URL('./ChatView.tsx', import.meta.url), 'utf8')
  assert.match(chatView, /const index = cards\.findIndex\(\(candidate\) => candidate\.title === item\.name\)/)
  assert.match(chatView, /openVisual\(cards\[index\]!, item\.entryId, index\)/)
  assert.doesNotMatch(chatView, /openVisual\(card, item\.entryId, 0\)/)
})

function assertDesignLanguageCss(label: string, css: string, { allowPaperContent = false } = {}) {
  assert.doesNotMatch(css, /margin(?:-[a-z]+)?\s*:[^;]*-\d/, label)
  assert.doesNotMatch(css, /--chart-\d/, `${label}: UI chrome must not use --chart-*`)
  assert.doesNotMatch(css, /#2563eb|#3b82f6|rgba?\(\s*59\s*,\s*130\s*,\s*246/i, `${label}: UI chrome must not use blue accent`)
  assert.doesNotMatch(css, /text-transform\s*:\s*uppercase/i, `${label}: sentence case only, no uppercase labels`)
  assert.doesNotMatch(css, /\bborder-color\s*:/i, `${label}: hover/active states must not shift border-color`)

  for (const value of css.match(/(?<![-\w])(?:gap|padding|padding-[a-z]+|margin|margin-[a-z]+|top|right|bottom|left|width|height|max-width|max-height|min-width|min-height|border-radius)\s*:[^;]*/g) ?? []) {
    for (const px of value.match(/\b\d+px\b/g) ?? []) {
      const number = Number.parseInt(px, 10)
      if (number === 0 || number === 1 || number === 2) continue
      assert.equal(number % 4, 0, `${label}: non-4px spacing in "${value.trim()}"`)
    }
  }

  for (const match of css.matchAll(/([^{}]*)\{([^}]*)\}/g)) {
    const selector = match[1]?.trim() ?? ''
    const rule = match[2] ?? ''
    if (allowPaperContent && selector.includes('.paged-doc-sheet-body')) continue
    const hasFill = /(?:^|[;\s])background\s*:(?!\s*(?:transparent|none)\b)/.test(rule)
    const hasBorder = /(?<![-\w])border(?:-(?!radius)[a-z]+)?\s*:(?!\s*(?:0\b|none\b))/.test(rule)
    if (hasFill && hasBorder) {
      // Single-side structural panel/section dividers are allowed; filled cards/pills must never carry borders.
      assert.match(
        rule,
        /^\s*[^}]*border-(?:top|bottom|left|right)\s*:\s*1px solid var\(--(?:border|grid-line)\)/,
        `${label} (${selector}): fill + border mixed in "${rule.trim()}"`,
      )
      assert.doesNotMatch(rule, /\bborder\s*:/, `${label} (${selector}): box border mixed with fill`)
      assert.doesNotMatch(rule, /\bborder-color\s*:/, `${label} (${selector}): border-color mixed with fill`)
    }
  }
}

test('SessionFlowView and Doc Workbench CSS enforce visual language gates and native control reuse', () => {
  const sessionFlowCss = readFileSync(new URL('./session-flow.css', import.meta.url), 'utf8')
  assertDesignLanguageCss('session-flow.css', sessionFlowCss)
  assert.doesNotMatch(sessionFlowCss, /\.session-flow-meter|\.session-flow-badge\.(?:reference|template|artifact)/)

  const previewPanelCss = readFileSync(new URL('./preview-panel.css', import.meta.url), 'utf8')
  const marker = '/* Compact contextual comment popover'
  const idx = previewPanelCss.indexOf(marker)
  assert.ok(idx >= 0, 'preview-panel.css Doc Workbench section marker missing')
  const docWorkbenchCss = previewPanelCss.slice(idx)
  assertDesignLanguageCss('preview-panel.css (doc-workbench)', docWorkbenchCss, { allowPaperContent: true })
  assert.doesNotMatch(docWorkbenchCss, /\.doc-wb-tab\b/)
  assert.doesNotMatch(docWorkbenchCss, /letter-spacing\s*:/)

  const sessionFlowTsx = readFileSync(new URL('./SessionFlowView.tsx', import.meta.url), 'utf8')
  assert.match(sessionFlowTsx, /\bCardSection\b/)
  assert.match(sessionFlowTsx, /\bProgressBar\b/)
  assert.match(sessionFlowTsx, /\bValueRow\b/)
  assert.doesNotMatch(sessionFlowTsx, /session-flow-meter-fill|session-flow-card/)

  const previewPanelTsx = readFileSync(new URL('./PreviewPanel.tsx', import.meta.url), 'utf8')
  assert.match(previewPanelTsx, /<TabChoice\b/)
  assert.doesNotMatch(previewPanelTsx, /doc-wb-tab/)

  const workbenchPanelsTsx = readFileSync(new URL('./DocWorkbenchPanels.tsx', import.meta.url), 'utf8')
  assert.match(workbenchPanelsTsx, /className="field-box doc-template-input"/)
})

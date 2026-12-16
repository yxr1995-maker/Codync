import { describe, it } from 'node:test'
import assert from 'node:assert/strict'
import {
  applyDocxSelectionReplacement,
  applyLocalTextRewrite,
  buildSourceAnchorLink,
  findMatchingDocxParagraphIndex,
  findReferenceComparePartner,
  isTemplateImportConflictError,
  sanitizeDocxLeafName,
  suggestUniqueTemplateName,
} from './doc-workbench-utils.ts'
import type { PreviewDocument } from './preview-workbench.ts'

describe('doc-workbench-utils', () => {
  it('matches selected DOCX text back to exact or unique enclosing paragraph', () => {
    const paragraphs = [
      { index: 0, text: 'Party A shall deliver the report.', inTable: false },
      { index: 1, text: 'Payment is due within 15 business days.', inTable: false },
      { index: 2, text: 'Payment is due within 30 business days after acceptance.', inTable: false },
    ]
    assert.equal(findMatchingDocxParagraphIndex(paragraphs, '15 business days'), 1)
    assert.equal(findMatchingDocxParagraphIndex(paragraphs, 'Payment is due within', 'after acceptance'), 2)
    assert.equal(findMatchingDocxParagraphIndex(paragraphs, 'non-existent clause'), null)
  })

  it('replaces selected DOCX substring with whitespace tolerance without clobbering surrounding clause', () => {
    const para = 'Party A   shall pay\n$100 within 10 days.'
    assert.equal(
      applyDocxSelectionReplacement(para, 'shall pay $100', 'must remit $250'),
      'Party A   must remit $250 within 10 days.',
    )
  })

  it('rewrites only the targeted line or exact excerpt without touching other lines', () => {
    const src = 'Line one\nAmount: $100 due Friday.\nLine three'
    const linePatched = applyLocalTextRewrite({
      content: src,
      lineNumber: 2,
      selectedText: '$100',
      replacement: '$250',
    })
    assert.equal(linePatched, 'Line one\nAmount: $250 due Friday.\nLine three')

    const excerptPatched = applyLocalTextRewrite({
      content: src,
      selectedText: 'Line three',
      replacement: 'Line three (final)',
    })
    assert.equal(excerptPatched, 'Line one\nAmount: $100 due Friday.\nLine three (final)')
  })

  it('selects opposite-role or explicitly chosen partner for Draft <-> Reference comparison', () => {
    const draft: PreviewDocument = { id: 'draft-1', source: 'workspace', path: 'draft.md' }
    const refA: PreviewDocument = { id: 'ref-1', source: 'workspace', path: 'spec.pdf' }
    const refB: PreviewDocument = { id: 'ref-2', source: 'workspace', path: 'memo.md' }
    const roles = new Map([
      [draft.id, 'draft' as const],
      [refA.id, 'reference' as const],
      [refB.id, 'reference' as const],
    ])
    const getRole = (id: string) => roles.get(id) ?? null
    assert.equal(findReferenceComparePartner([draft, refA, refB], draft.id, getRole)?.id, refA.id)
    assert.equal(findReferenceComparePartner([draft, refA, refB], draft.id, getRole, refB.id)?.id, refB.id)
    assert.equal(findReferenceComparePartner([draft, refA, refB], refA.id, getRole)?.id, draft.id)
  })

  it('formats clickable source anchor links for line and DOCX paragraph citations', () => {
    assert.equal(
      buildSourceAnchorLink({ relativePath: 'contracts/msa.docx', paragraph: 5, query: 'indemnity cap' }),
      '[msa.docx · P5](codync-preview:contracts%2Fmsa.docx?para=5&q=indemnity+cap)',
    )
    assert.equal(
      buildSourceAnchorLink({ relativePath: 'notes/brief.md', line: 12 }),
      '[brief.md · L12](codync-preview:notes%2Fbrief.md?line=12)',
    )
  })

  it('sanitizes .docx template leaf names and rejects empty or traversal inputs', () => {
    assert.equal(sanitizeDocxLeafName('  /tmp/my-template.docx  '), 'my-template.docx')
    assert.equal(sanitizeDocxLeafName('brief'), 'brief.docx')
    assert.equal(sanitizeDocxLeafName('C:\\docs\\Notice.DOCX'), 'Notice.DOCX')
    assert.equal(sanitizeDocxLeafName(''), null)
    assert.equal(sanitizeDocxLeafName('.'), null)
    assert.equal(sanitizeDocxLeafName('..'), null)
    assert.equal(sanitizeDocxLeafName('.docx'), null)
  })

  it('suggests collision-free template names case-insensitively without overwriting locked templates', () => {
    const existing = [
      'templates/official.docx',
      'templates/official-2.docx',
      'drafts/contract.docx',
    ]
    assert.equal(suggestUniqueTemplateName('contract.docx', existing), 'contract.docx')
    assert.equal(suggestUniqueTemplateName('Official.docx', existing), 'Official-3.docx')
    assert.equal(suggestUniqueTemplateName('official-2.docx', existing), 'official-3.docx')
    assert.equal(suggestUniqueTemplateName('fresh.docx', ['templates/other.docx']), 'fresh.docx')
  })

  it('detects template import conflict errors without swallowing unrelated host failures', () => {
    assert.equal(
      isTemplateImportConflictError({ status: 403, message: 'locked template already exists; import under a different filename' }),
      true,
    )
    assert.equal(
      isTemplateImportConflictError({ status: 409, message: 'document already exists; choose a different filename to avoid overwriting' }),
      true,
    )
    assert.equal(isTemplateImportConflictError(new Error('Locked template already exists')), true)
    assert.equal(isTemplateImportConflictError({ status: 403, message: 'path escapes workspace' }), false)
    assert.equal(isTemplateImportConflictError({ status: 500, message: 'internal error' }), false)
  })
})

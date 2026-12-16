import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  buildVerifiedFilePreviewTarget,
  canonicalAnnotationFileId,
  findVerifiedFileForToken,
  unrenderedVerifiedFiles,
} from './drag-out.ts'
import type { VerifiedWorkspaceFile } from '../../../shared/models.ts'

test('canonicalAnnotationFileId keeps safe ASCII ids and encodes spaces/CJK deterministically', () => {
  assert.equal(canonicalAnnotationFileId('src/app.ts'), 'src/app.ts')
  assert.equal(canonicalAnnotationFileId('docs/Q4-report_2026.pdf'), 'docs/Q4-report_2026.pdf')
  const cjk = canonicalAnnotationFileId('合同 目录/租吾顶合同 2026.docx')
  assert.match(cjk, /^[A-Za-z0-9._:/-]{1,256}$/)
  assert.equal(cjk, canonicalAnnotationFileId('合同 目录/租吾顶合同 2026.docx'))
  const huge = canonicalAnnotationFileId('中文文件名 '.repeat(60))
  assert.match(huge, /^[A-Za-z0-9._:/-]{1,256}$/)
  assert.ok(huge.length <= 256)
})

test('buildVerifiedFilePreviewTarget encodes line, page, and sheet anchors cleanly', () => {
  assert.equal(buildVerifiedFilePreviewTarget({ relativePath: 'src/app.ts' }), 'src/app.ts')
  assert.equal(
    buildVerifiedFilePreviewTarget({ relativePath: 'src/app.ts', line: 42 }),
    'codync-preview:src%2Fapp.ts?line=42',
  )
  assert.equal(
    buildVerifiedFilePreviewTarget({ relativePath: 'docs/plan.pdf', page: 3 }),
    'codync-preview:docs%2Fplan.pdf?page=3',
  )
  assert.equal(
    buildVerifiedFilePreviewTarget({ relativePath: 'data/q4.xlsx', sheet: 'Summary' }),
    'codync-preview:data%2Fq4.xlsx?sheet=Summary',
  )
})

test('findVerifiedFileForToken and unrenderedVerifiedFiles match inline chips and leave unmatched ones', () => {
  const files: VerifiedWorkspaceFile[] = [
    { raw: 'src/app.ts:42', relativePath: 'src/app.ts', name: 'app.ts', kind: 'code', size: 100, line: 42 },
    { raw: 'docs/report.pdf', relativePath: 'docs/report.pdf', name: 'report.pdf', kind: 'pdf', size: 2048 },
  ]
  const md = 'Updated `src/app.ts:42` and finished the check.'
  assert.equal(findVerifiedFileForToken('src/app.ts:42', files)?.relativePath, 'src/app.ts')
  const leftover = unrenderedVerifiedFiles(md, files)
  assert.deepEqual(leftover.map((f) => f.relativePath), ['docs/report.pdf'])
})

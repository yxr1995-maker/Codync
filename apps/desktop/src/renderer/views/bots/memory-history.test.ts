import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import type { MemoryFileVersion } from '../../store/memory-store'
import { buildRollbackPreview, defaultSelectedVersionId, isRestorableVersion } from './memory-history.ts'

const version = (id: number, content: string | null): MemoryFileVersion => ({
  id,
  content,
  author: 'user',
  authorBot: null,
  cause: content === null ? 'delete' : 'edit',
  at: 1_700_000_000_000 + id,
})

test('isRestorableVersion rejects deleted and identical versions', () => {
  assert.equal(isRestorableVersion(version(1, null), 'hello'), false)
  assert.equal(isRestorableVersion(version(2, 'hello'), 'hello'), false)
  assert.equal(isRestorableVersion(version(3, 'old'), 'hello'), true)
  assert.equal(isRestorableVersion(version(4, ''), null), true)
})

test('defaultSelectedVersionId prefers the first restorable version and falls back cleanly', () => {
  assert.equal(
    defaultSelectedVersionId({
      content: 'now',
      versions: [version(10, 'now'), version(9, null), version(8, 'earlier'), version(7, 'oldest')],
    }),
    8,
  )
  assert.equal(
    defaultSelectedVersionId({
      content: 'now',
      versions: [version(10, 'now'), version(9, null)],
    }),
    10,
  )
  assert.equal(defaultSelectedVersionId({ content: 'now', versions: [] }), null)
})

test('buildRollbackPreview handles deleted, identical, line-ending-only, normal diff, and deleted-current cases', () => {
  assert.deepEqual(buildRollbackPreview('now', null), { kind: 'none' })

  const deleted = version(1, null)
  assert.deepEqual(buildRollbackPreview('now', deleted), { kind: 'deleted', version: deleted })

  const identical = buildRollbackPreview('same\nline', version(2, 'same\nline'))
  assert.equal(identical.kind, 'ready')
  assert.equal(identical.canRestore, false)
  assert.deepEqual(identical.diff, {
    kind: 'identical',
    currentLines: 2,
    targetLines: 2,
    lineEndingDiffOnly: false,
  })

  const crlf = buildRollbackPreview('same\r\nline', version(3, 'same\nline'))
  assert.equal(crlf.kind, 'ready')
  assert.equal(crlf.canRestore, true)
  assert.deepEqual(crlf.diff, {
    kind: 'identical',
    currentLines: 2,
    targetLines: 2,
    lineEndingDiffOnly: true,
  })

  const rollback = buildRollbackPreview('keep\ncurrent bad line\n', version(4, 'keep\nrestored line\n'))
  assert.equal(rollback.kind, 'ready')
  assert.equal(rollback.canRestore, true)
  assert.equal(rollback.diff.kind, 'diff')
  assert.deepEqual(rollback.diff.hunks[0]?.lines, [
    { kind: 'context', oldLine: 1, newLine: 1, text: 'keep' },
    { kind: 'remove', oldLine: 2, newLine: null, text: 'current bad line' },
    { kind: 'add', oldLine: null, newLine: 2, text: 'restored line' },
  ])

  const fromDeleted = buildRollbackPreview(null, version(5, 'alpha\nbeta'))
  assert.equal(fromDeleted.kind, 'ready')
  assert.equal(fromDeleted.canRestore, true)
  assert.equal(fromDeleted.diff.kind, 'diff')
  assert.equal(fromDeleted.diff.added, 2)
  assert.equal(fromDeleted.diff.removed, 0)
})

test('NoteHistory UI invariants: safe text rendering, single History entry, race & reentry guards, 4px CSS grid', () => {
  const editors = readFileSync(new URL('./MemoryEditors.tsx', import.meta.url), 'utf8')
  const memoryView = readFileSync(new URL('./MemoryView.tsx', import.meta.url), 'utf8')
  const memoryCss = readFileSync(new URL('./memory.css', import.meta.url), 'utf8')

  assert.doesNotMatch(editors, /dangerouslySetInnerHTML|\.innerHTML\b/)
  assert.match(editors, /loadSeqRef/)
  assert.match(editors, /submittingRef/)
  assert.match(editors, /buildRollbackPreview/)
  assert.doesNotMatch(editors, /arrow\.uturn\.backward/)

  assert.equal((memoryView.match(/title:\s*'History'/g) ?? []).length, 1)
  assert.match(memoryView, /<NoteHistory\s+key=\{`\$\{editing\.shared\} \$\{editing\.name\}`\}/)

  const diffCss = memoryCss.slice(memoryCss.indexOf('.memory-version-list'))
  assert.ok(diffCss.includes('.memory-diff-box'))
  for (const match of diffCss.matchAll(/\b(?:padding|margin|gap|max-height|min-height|min-width)\s*:[^;{}]+/g)) {
    for (const px of match[0].matchAll(/(\d+(?:\.\d+)?)px\b/g)) {
      const value = Number(px[1])
      assert.equal(value % 4, 0, `expected 4px grid spacing in "${match[0]}", got ${value}px`)
    }
  }
})

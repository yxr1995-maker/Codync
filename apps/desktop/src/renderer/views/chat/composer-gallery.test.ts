import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import type { Entry } from '../../../shared/models.ts'
import { collectComposerGallery } from './composer-gallery.ts'

function entry(id: string, kind: string, createdAt: number, data: Entry['data']): Entry {
  return { id, seq: 1, botId: 'bot-1', rev: 1, kind, turn: 1, data, createdAt, updatedAt: createdAt }
}

test('collectComposerGallery maps chat entries into the gallery collector', () => {
  const items = collectComposerGallery([
    entry('u1', 'user', 300, { attachments: [{ id: 'att-1', name: 'plan.pdf', size: 12 }] }),
    entry('a1', 'agent', 200, { files: [{ id: 'sf-1', name: 'report.docx', size: 18, sha256: 'abc' }] }),
    entry('a2', 'agent', 100, { verifiedFiles: [{ raw: 'src/main.rs', relativePath: 'src/main.rs', name: 'main.rs', kind: 'code', size: 4, line: 12 }] }),
  ], 'bot-1')

  assert.deepEqual(items.map((item) => item.key), ['attachment:att-1', 'shared:abc', 'verified:src/main.rs'])
  assert.equal(items[2]!.line, 12)
  assert.equal(items[1]!.sha256, 'abc')
})

test('composer plus menu opens media picker and gallery without a top bar button', () => {
  const composer = readFileSync(new URL('./Composer.tsx', import.meta.url), 'utf8')
  const css = readFileSync(new URL('./composer.css', import.meta.url), 'utf8')

  assert.match(composer, /<AnchoredMenu/)
  assert.match(composer, /title: tr\('Media & files'\)/)
  assert.match(composer, /title: galleryItems\.length \? tr\('Gallery'\) : tr\('No media or files in this chat'\)/)
  assert.match(composer, /onOpenGalleryItem\(galleryItems\[0\]!\)/)
  assert.match(composer, /\{onOpenGalleryItem \? \(/)
  assert.doesNotMatch(composer, /topbar.*Gallery/i)
  assert.match(css, /\.composer-drop-overlay\s*\{/)
  assert.match(css, /background:\s*var\(--frosted\)/)
  assert.match(css, /pointer-events:\s*none/)
  assert.doesNotMatch(css, /\.composer-drop-overlay[^}]*border\s*:/)
})

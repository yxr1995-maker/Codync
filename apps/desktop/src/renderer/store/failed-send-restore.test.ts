import assert from 'node:assert/strict'
import ts from 'typescript'
import { existsSync, readFileSync } from 'node:fs'
import { registerHooks } from 'node:module'
import { test } from 'node:test'
import type { Entry, ReplyQuote } from '@shared/models'

registerHooks({ resolve(specifier, context, nextResolve) {
  if (specifier.startsWith('@shared/')) return nextResolve(new URL(`../../shared/${specifier.slice(8)}.ts`, import.meta.url).href, context)
  if (specifier.startsWith('.') && context.parentURL && !/\.[a-z]+$/.test(specifier)) {
    const url = new URL(`${specifier}.ts`, context.parentURL)
    if (existsSync(url)) return nextResolve(url.href, context)
  }
  return nextResolve(specifier, context)
}, load(url, context, nextLoad) {
  if (url.endsWith('.ts')) return { format: 'module', shortCircuit: true, source: ts.transpileModule(readFileSync(new URL(url), 'utf8'), { compilerOptions: { target: ts.ScriptTarget.ESNext, module: ts.ModuleKind.ESNext } }).outputText }
  return nextLoad(url, context)
} })

const storage = new Map<string, string>()
Object.assign(globalThis, {
  localStorage: { getItem: (k: string) => storage.get(k) ?? null, setItem: (k: string, v: string) => void storage.set(k, v), removeItem: (k: string) => void storage.delete(k) },
  window: { addEventListener() {}, removeEventListener() {}, matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }) },
})

const { HostClient } = await import('../client/host-client.ts')
const { BotStore } = await import('./bot-store.ts')
const { deliveryPhase } = await import('./delivery-phase.ts')

const quote: ReplyQuote = { id: 'q0', author: 'Other', text: 'older' }
const failed = (text: string, extra: Partial<Entry['data']> = {}): Entry => ({
  id: 'local-n1', seq: Number.MAX_SAFE_INTEGER, botId: 'b', rev: 0, kind: 'user', turn: 0,
  data: { text, status: 'failed', clientNonce: 'n1', ...extra }, createdAt: 1, updatedAt: 0,
})

function store() {
  const s = new BotStore({ id: 'c', name: 'c', signKey: '', urls: [] }, true, () => ({}) as never, '2.57.2')
  const client = new HostClient({ call: async () => ({}), stream: () => () => {} }, '2.57.2')
  Object.assign(s, { connection: { kind: 'online' }, client })
  ;(s as unknown as { ready: () => Promise<unknown> }).ready = async () => client
  return s
}

test('delivery phases preserve in-flight states and leave queued messages actionable', () => {
  assert.equal(deliveryPhase({ ...failed('x', { status: 'sending' }) }, false), 'sending')
  assert.equal(deliveryPhase({ ...failed('x', { status: 'waiting' }) }, false), 'unconfirmed')
  assert.equal(deliveryPhase({ ...failed('x', { status: 'held' }) }, false), 'unconfirmed')
  assert.equal(deliveryPhase({ ...failed('x', { status: 'delivering' }) }, false), 'unconfirmed')
  assert.equal(deliveryPhase({ ...failed('x', { status: 'queued' }) }, false), null)
  assert.equal(deliveryPhase(failed('x'), true), 'failed')
  assert.equal(deliveryPhase(failed('x', { attachments: [{ id: 'f', name: 'f', size: 1 }] }), false), 'missingAttachments')
})

test('restore puts failed content before a newer draft and removes only the local row', () => {
  const s = store()
  s.entries.set('b', [failed('failed text', { replyTo: quote, pasted: ['pasted'] })])
  s.composerDrafts.set('b', 'newer')
  s.recalledPasted.set('b', ['newer pasted'])
  let restoredQuote: ReplyQuote | null = null
  assert.equal(s.restoreFailed(s.entries.get('b')![0]!, { draftKey: 'b', restoreReply: (q) => { restoredQuote = q } }), true)
  assert.equal(s.composerDrafts.get('b'), 'failed text\n\nnewer')
  assert.deepEqual(s.takeRecalledPasted('b'), ['pasted', 'newer pasted'])
  assert.deepEqual(restoredQuote, quote)
  assert.equal(s.entries.get('b')?.length, 0)
  s.retire()
})

test('restore does not overwrite a newer quote, and misses a stale or host-confirmed row', () => {
  const s = store()
  const row = failed('failed text', { replyTo: quote })
  s.entries.set('b', [row])
  let calls = 0
  assert.equal(s.restoreFailed(row, { draftKey: 'b', restoreReply: () => { calls += 1 } }), true)
  assert.equal(calls, 1)
  assert.equal(s.restoreFailed(row, { draftKey: 'b' }), false, 'second restore is a no-op')
  const host = { ...row, id: 'e-real', rev: 4 }
  s.entries.set('b', [host])
  assert.equal(s.restoreFailed(host, { draftKey: 'b' }), false, 'host receipt survives')
  assert.equal(s.entries.get('b')?.length, 1)
  s.retire()
})

test('restore with missing attachment bytes recovers text and reports the gap', () => {
  const s = store()
  s.composerDrafts.clear()
  s.entries.set('b', [failed('failed text', { attachments: [{ id: 'f', name: 'f', size: 1 }] })])
  assert.equal(s.restoreFailed(s.entries.get('b')![0]!, { draftKey: 'b' }), true)
  assert.equal(s.composerDrafts.get('b'), 'failed text')
  assert.match(s.lastError ?? '', /attach them again/)
  s.retire()
})

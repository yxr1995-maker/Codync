import assert from 'node:assert/strict'
import ts from 'typescript'
import { existsSync, readFileSync } from 'node:fs'
import { registerHooks } from 'node:module'
import { test } from 'node:test'
import type { HostClient } from '../../client/host-client'
import type { BotStore } from '../../store/bot-store'
import {
  market,
  summarizeSkillImport,
  validateSkillImport,
  type ImportSkillsResponse,
  type SkillItem,
} from './market-models.ts'

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@shared/')) return nextResolve(new URL(`../../shared/${specifier.slice(8)}.ts`, import.meta.url).href, context)
    if (specifier.startsWith('.') && context.parentURL && !/\.[a-z]+$/.test(specifier)) {
      const url = new URL(`${specifier}.ts`, context.parentURL)
      if (existsSync(url)) return nextResolve(url.href, context)
    }
    return nextResolve(specifier, context)
  },
  load(url, context, nextLoad) {
    if (url.endsWith('.ts')) {
      return {
        format: 'module',
        shortCircuit: true,
        source: ts.transpileModule(readFileSync(new URL(url), 'utf8'), {
          compilerOptions: { target: ts.ScriptTarget.ESNext, module: ts.ModuleKind.ESNext },
        }).outputText,
      }
    }
    return nextLoad(url, context)
  },
})

const skill = (id: string): SkillItem => ({ id, name: id, description: '', source: 'pack', path: `/tmp/${id}` })

const answer: ImportSkillsResponse = {
  added: [skill('a')],
  skipped: [{ name: 'b', reason: 'already installed' }],
  errors: [{ path: 'broken/SKILL.md', error: 'no front matter' }],
  items: [skill('a')],
}

const fakeClient = (calls: Array<{ method: string; body: unknown; timeoutMs?: number }>, response: unknown) => ({
  call: async (method: string, body: unknown, timeoutMs?: number) => {
    calls.push({ method, body, timeoutMs })
    return response
  },
}) as unknown as HostClient

test('importSkills posts source and subpath without ever enabling bots', async () => {
  const calls: Array<{ method: string; body: unknown; timeoutMs?: number }> = []
  const result = await market.importSkills(fakeClient(calls, answer), 'https://github.com/o/r', 'skills')
  assert.deepEqual(calls, [{ method: 'importSkills', body: { source: 'https://github.com/o/r', subpath: 'skills' }, timeoutMs: 60_000 }])
  assert.equal(Object.hasOwn(calls[0]!.body as object, 'enableForBots'), false)
  assert.deepEqual(result, answer)
})

test('importSkills defaults subpath to an empty string and keeps the default parameter stable', async () => {
  const calls: Array<{ method: string; body: unknown }> = []
  await market.importSkills(fakeClient(calls, answer), '/tmp/skills')
  assert.deepEqual(calls[0]!.body, { source: '/tmp/skills', subpath: '' })
  assert.equal(Object.hasOwn(calls[0]!.body as object, 'enableForBots'), false)
})

test('skill import validation trims once and requires a source', () => {
  assert.deepEqual(validateSkillImport({ source: '  ', subpath: 'x' }), { ok: false, reason: 'sourceRequired' })
  assert.deepEqual(validateSkillImport({ source: '  https://github.com/o/r  ', subpath: '  skills  ' }), {
    ok: true, source: 'https://github.com/o/r', subpath: 'skills',
  })
  assert.deepEqual(validateSkillImport({ source: '/tmp/pack', subpath: '' }), {
    ok: true, source: '/tmp/pack', subpath: '',
  })
})

test('the result summary counts added, skipped and failed, never the full library', () => {
  assert.deepEqual(summarizeSkillImport(answer), { added: 1, skipped: 1, failed: 1 })
  assert.deepEqual(summarizeSkillImport({ added: [], skipped: [], errors: [] }), { added: 0, skipped: 0, failed: 0 })
})

test('skills imported into the library do not enable themselves for bots', async () => {
  const { Plugins } = await import('./plugins.ts')
  const calls: Array<{ method: string; body: unknown; timeoutMs?: number }> = []
  const client = fakeClient(calls, answer)
  const store = { ready: async () => client, client } as unknown as BotStore
  const plugins = new Plugins(store)
  let changes = 0
  plugins.subscribe(() => { changes += 1 })
  plugins.installedSkills = [skill('old')]

  const result = await plugins.importSkills('https://github.com/o/r', 'skills')

  assert.deepEqual(calls.map(({ method, body }) => ({ method, body })), [
    { method: 'importSkills', body: { source: 'https://github.com/o/r', subpath: 'skills' } },
  ])
  assert.deepEqual(plugins.installedSkills, answer.items)
  assert.deepEqual(plugins.installedSkills.map((s) => s.id), ['a'])
  assert.equal(changes, 1)
  assert.deepEqual(result, answer)
})

test('import skill pack CSS stays neutral and on the 4px ruler', () => {
  const css = readFileSync(new URL('./marketplace.css', import.meta.url), 'utf8')
  const start = css.indexOf('/* Import skill pack:')
  assert.notEqual(start, -1)
  const block = css.slice(start)
  const sheet = readFileSync(new URL('./ConnectorSheets.tsx', import.meta.url), 'utf8')
  assert.match(sheet, /tabular/)
  assert.doesNotMatch(block, /border\s*:|box-shadow\s*:\s*inset/)
  assert.doesNotMatch(block, /margin[^;]*:-/)
  for (const match of block.matchAll(/(-?\d+)px/g)) {
    assert.equal(Number(match[1]) % 4, 0, `off-ruler pixel value: ${match[0]}`)
  }
})

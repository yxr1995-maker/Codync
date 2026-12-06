import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import type { HostClient } from '../../client/host-client'
import {
  canInstallBundle,
  installPluginBundle,
  normalizePluginInstallPreview,
  pluginUninstallSummary,
  previewPluginInstall,
  validatePluginInstall,
} from './plugin-install.ts'

type Call = { method: string; body: unknown; timeout: number }

function fakeClient(answer: unknown) {
  const calls: Call[] = []
  const client = {
    call: async (method: string, body: unknown, timeout: number) => {
      calls.push({ method, body, timeout })
      return answer
    },
  } as unknown as HostClient
  return { calls, client }
}

const source = readFileSync(new URL('./PluginInstallSheet.tsx', import.meta.url), 'utf8')
const manifest = readFileSync(new URL('./BundleManifestCard.tsx', import.meta.url), 'utf8')
const settings = readFileSync(new URL('./PluginsSettingsView.tsx', import.meta.url), 'utf8')
const css = readFileSync(new URL('./plugins-settings.css', import.meta.url), 'utf8')

test('a bundle source is required and both fields are trimmed', () => {
  assert.deepEqual(validatePluginInstall({ source: '  ', subpath: '  ' }), { ok: false, reason: 'sourceRequired' })
  assert.deepEqual(validatePluginInstall({ source: '  https://github.com/acme/bundle  ', subpath: '  plugins/one  ' }), {
    ok: true,
    source: 'https://github.com/acme/bundle',
    subpath: 'plugins/one',
  })
})

test('preview is a read-only request for the current source', async () => {
  const { calls, client } = fakeClient({
    preview: true,
    plugins: 1,
    skills: 2,
    skillItems: [{ id: 's1', name: 'Review', description: 'Reads a diff' }],
    mcpServers: [{ id: 'm1', name: 'Search', kind: 'remote', needsSignIn: true, token: 'should-not-leak' }],
  })
  const preview = await previewPluginInstall(client, 'https://github.com/acme/bundle', 'plugins/one')

  assert.deepEqual(calls, [{
    method: 'pluginInstall',
    body: { source: 'https://github.com/acme/bundle', subpath: 'plugins/one', action: 'preview' },
    timeout: 60_000,
  }])
  assert.equal(preview.mcpServers[0]?.needsSignIn, true)
  assert.doesNotMatch(JSON.stringify(preview), /should-not-leak|token/)
})

test('install sends the chosen options only after the user asks for them', async () => {
  const { calls, client } = fakeClient({ plugins: [] })
  await installPluginBundle(client, 'local/one', '', true, false)

  assert.deepEqual(calls, [{
    method: 'pluginInstall',
    body: { source: 'local/one', subpath: '', overwrite: true, enable: false, action: 'install' },
    timeout: 60_000,
  }])
})

test('preview normalization drops fields the card never shows', () => {
  const preview = normalizePluginInstallPreview({
    preview: true,
    plugins: 2,
    skills: 1,
    skillItems: [{ id: 's1', name: 'Review', description: 'Reads a diff', token: 'nope' }],
    mcpServers: [{ id: 'm1', name: 'Search', kind: 'remote', needsSignIn: false, apiKey: 'nope' }],
  } as never)

  assert.deepEqual(preview, {
    preview: true,
    plugins: 2,
    skills: 1,
    skillItems: [{ id: 's1', name: 'Review', description: 'Reads a diff' }],
    mcpServers: [{ id: 'm1', name: 'Search', kind: 'remote', needsSignIn: false }],
  })
  assert.doesNotMatch(JSON.stringify(preview), /nope|apiKey|token/)
})

test('installing is impossible before a preview answers for the current source', () => {
  const valid = validatePluginInstall({ source: 'local/one', subpath: '' })
  const preview = { preview: true as const, plugins: 1, skills: 0, mcpServers: [] }

  const target = { source: 'local/one', subpath: '' }
  assert.equal(canInstallBundle('idle', null, valid, target), false)
  assert.equal(canInstallBundle('previewing', null, valid, target), false)
  assert.equal(canInstallBundle('previewed', null, valid, target), false)
  assert.equal(canInstallBundle('previewed', preview, { ok: false, reason: 'sourceRequired' }, target), false)
  assert.equal(canInstallBundle('previewed', preview, valid, null), false)
  assert.equal(canInstallBundle('previewed', preview, valid, target), true)
  assert.equal(canInstallBundle('installing', preview, valid, target), false)
  assert.equal(canInstallBundle('previewed', preview, valid, { source: 'local/two', subpath: '' }), false)
  assert.equal(canInstallBundle('previewed', preview, valid, { source: 'local/one', subpath: 'plugins/two' }), false)
})

test('changing the source clears the old manifest and stale async answers', () => {
  assert.match(source, /requestIdRef\.current \+= 1[\s\S]*?setPreviewTarget\(null\)/)
  assert.match(source, /const requestId = \+\+requestIdRef\.current/)
  assert.match(source, /if \(requestId !== requestIdRef\.current\) return/)
  assert.match(source, /setPreviewTarget\(\{ source: validation\.source, subpath: validation\.subpath \}\)/)
  assert.match(source, /disabled=\{!canInstallBundle\(phase, preview, validation, previewTarget\)\}/)
  assert.match(source, /phase !== 'previewed' \? \(/)
  assert.match(source, /<SheetPage className="plugin-install-sheet">/)
  assert.doesNotMatch(source, /<DialogButton/)
})

test('the manifest shows names and sign-in needs, never credentials', () => {
  assert.match(manifest, /<CardSection title="Bundle contents" footer=/)
  assert.match(manifest, /<Text tabular>\{counts\}<\/Text>/)
  assert.match(manifest, /const counts = `[\s\S]*? · [\s\S]*? · [\s\S]*?`/)
  assert.match(manifest, /server\.needsSignIn/)
  assert.doesNotMatch(manifest, /server\.kind|token|secret|apiKey|password|credential/i)
})

test('disable and uninstall explain different outcomes; cancel sends nothing', () => {
  const disable = settings.match(/tr\('Disable \{name\}\?[^']*'\)/)?.[0]
  const uninstall = settings.match(/tr\('Uninstall \{name\}\?[^']*'\)/)?.[0]

  assert.ok(disable)
  assert.ok(uninstall)
  assert.notEqual(disable, uninstall)
  assert.match(disable, /stops running/)
  assert.match(uninstall, /Removes this bundle and its own data/)
  assert.match(settings, /onDisable=\{\(\) => ask\('disable', plugin\)\}/)
  assert.match(settings, /onUninstall=\{\(\) => ask\('uninstall', plugin\)\}/)
  assert.match(settings, /setNotice\(parts\.join\(' · '\)\)/)
  assert.doesNotMatch(settings, /parts\.push\(`[^`]*\.`\)/)
  assert.match(settings, /destructive: confirm\?\.kind === 'uninstall'/)
  assert.match(settings, /onClose=\{\(\) => setConfirm\(null\)\}/)
  assert.doesNotMatch(settings, /onCancel=\{/)
})

test('the bundle CSS keeps the 4px ruler and avoids border plus fill', () => {
  const bundle = css.slice(css.indexOf('.plugin-install-actions'))
  const pixels = [...bundle.matchAll(/(-?\d+)px/g)].map((match) => Number(match[1]))
  assert.ok(pixels.length > 0)
  for (const value of pixels) assert.equal(value % 4, 0, `${value}px is not a 4px multiple`)
  assert.doesNotMatch(bundle, /\bborder(?:-(?!radius)[a-z]+)?\s*:/)
  assert.doesNotMatch(bundle, /box-shadow\s*:\s*inset/)
  assert.doesNotMatch(bundle, /(?:dot|status-pill|left-bar)/)
})

test('the plugin settings CSS has no legacy non-4px spacing or colored status dots', () => {
  assert.doesNotMatch(css, /\b(?:6|10|14)px\b/)
  assert.doesNotMatch(css, /\.plugin-settings-dot|\.plugin-settings-status/)
  for (const rule of css.match(/\{[^}]*\}/g) ?? []) {
    assert.ok(!(/(?:^|[;\s])background\s*:/.test(rule) && /\bborder(?:-(?!radius)[a-z]+)?\s*:/.test(rule)), rule)
  }
})

test('uninstall summaries count retained skills and removed connectors', () => {
  assert.deepEqual(pluginUninstallSummary({
    bundle: {
      retainedSkills: ['one', 'two'],
      removedConnectors: ['search'],
      promptMcpCredentialCleanup: true,
    },
  }), { retainedSkills: 2, removedConnectors: 1, promptMcpCredentialCleanup: true })
  assert.deepEqual(pluginUninstallSummary({}), {
    retainedSkills: 0,
    removedConnectors: 0,
    promptMcpCredentialCleanup: false,
  })
})
